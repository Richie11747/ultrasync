//! The background part: serves paired PCs, and keeps folders, clipboard and
//! links to them up to date.
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use usync_core::{
    protocol::{Open, OpenKind, Reply, MAX_PROBE_BYTES},
    sysinfo::SystemInfo,
    Fingerprint, Home,
};
use usync_net::{
    client::HANDSHAKE_TIMEOUT,
    frame,
    links::{check, Links},
    probe, tls, Stream,
};
use usync_sync::Engine;

pub mod clipboard;
pub mod firewall;
pub mod inbox;
pub mod pair;
pub mod power;

pub use clipboard::Clipboard;
pub use inbox::Inbox;

const MAX_CONNECTIONS: usize = 128;

/// Local ports of the running workers.
type Workers = Arc<Mutex<HashMap<u64, u16>>>;

/// Everything that runs in the background on one PC.
pub struct Hub {
    pub home: Home,
    pub links: Arc<Links>,
    pub folders: Arc<Engine>,
    pub inbox: Arc<Inbox>,
    pub clipboard: Arc<Clipboard>,
    workers: Workers,
}

impl Hub {
    /// Must be called inside the tokio runtime.
    pub fn new(home: Home) -> Result<Arc<Self>> {
        let links = Links::new(home.clone());
        let hub = Arc::new(Self {
            folders: Engine::new(home.clone(), links.clone())?,
            inbox: Inbox::new(home.clone(), links.clone()),
            clipboard: Clipboard::new(home.clone(), links.clone()),
            workers: Workers::default(),
            links,
            home,
        });
        let weak = Arc::downgrade(&hub);
        hub.links.on_stream(Box::new(move |s, who| {
            let hub = weak.upgrade();
            Box::pin(async move {
                if let Some(Err(e)) = async { Some(hub?.serve_stream(s, who).await) }.await {
                    eprintln!("{e:#}");
                }
            })
        }));
        tokio::spawn(hub.folders.clone().run());
        tokio::spawn(hub.links.clone().run());
        hub.clipboard.clone().start();
        Ok(hub)
    }

    /// Serves until the listener fails.
    pub async fn serve(self: &Arc<Self>, listener: TcpListener) -> Result<()> {
        let acceptor = tls::acceptor(&self.home.identity()?, tls::Trust::Paired(self.home.clone()))?;
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let slot = slots.clone().acquire_owned().await?;
            let (tcp, from) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    // Resets of half-open connections surface here and are harmless.
                    eprintln!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let (hub, acceptor) = (self.clone(), acceptor.clone());
            tokio::spawn(async move {
                if let Err(e) = hub.handle(acceptor, tcp).await {
                    eprintln!("{from}: {e:#}");
                }
                drop(slot);
            });
        }
    }

    async fn handle(self: &Arc<Self>, acceptor: TlsAcceptor, tcp: TcpStream) -> Result<()> {
        tcp.set_nodelay(true)?;
        let s = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
            .await
            .context("TLS handshake timed out")?
            .context("rejected, not a paired device")?;
        let who = tls::peer_fingerprint(s.get_ref().1)?;
        self.serve_stream(s.into(), who).await
    }

    /// Serves one request of a paired PC.
    async fn serve_stream(self: &Arc<Self>, mut s: Stream, who: Fingerprint) -> Result<()> {
        let open: Open = timeout(HANDSHAKE_TIMEOUT, frame::read(&mut s)).await.context("no request")??;
        let result = match check(open) {
            // These two keep the connection for themselves.
            Ok(OpenKind::Link) => return self.links.accept_link(s, who).await,
            Ok(OpenKind::Reverse { token }) => return self.links.accept_reverse(s, who, token).await,
            Ok(OpenKind::Sync { folder }) => self.folders.serve(&mut s, who, &folder).await,
            Ok(OpenKind::Files { name, count, bytes }) => self.inbox.serve(&mut s, who, name, count, bytes).await,
            Ok(OpenKind::Clip { kind, bytes }) => self.clipboard.serve(&mut s, kind, bytes).await,
            Ok(kind) => dispatch(&self.home, &self.workers, &mut s, kind).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let _ = frame::write(&mut s, &Reply::Error(format!("{e:#}"))).await;
            return Err(e);
        }
        let _ = s.shutdown().await;
        Ok(())
    }
}

/// Runs a whole PC on one listener. For the command line and tests.
pub async fn serve(home: Home, listener: TcpListener) -> Result<()> {
    Hub::new(home)?.serve(listener).await
}

async fn dispatch(home: &Home, workers: &Workers, s: &mut Stream, kind: OpenKind) -> Result<()> {
    match kind {
        OpenKind::Info => {
            let system = tokio::task::spawn_blocking(SystemInfo::collect).await?;
            let app_version = env!("CARGO_PKG_VERSION").into();
            frame::write(s, &Reply::Info { name: home.config()?.name, app_version, system }).await?;
        }
        OpenKind::Echo => {
            frame::write(s, &Reply::Ok).await?;
            let mut buf = [0; probe::ECHO_SIZE];
            while s.read_exact(&mut buf).await.is_ok() {
                s.write_all(&buf).await?;
                s.flush().await?;
            }
        }
        OpenKind::Upload { bytes } => {
            ensure!(bytes <= MAX_PROBE_BYTES, "probe too large");
            frame::write(s, &Reply::Ok).await?;
            probe::receive(s, bytes).await?;
            s.write_u8(1).await?;
            s.flush().await?;
        }
        OpenKind::Download { bytes } => {
            ensure!(bytes <= MAX_PROBE_BYTES, "probe too large");
            frame::write(s, &Reply::Ok).await?;
            probe::send(s, bytes).await?;
        }
        OpenKind::Run(run) => usync_jobs::run::serve(home, s, run).await?,
        OpenKind::Tasks => frame::write(s, &Reply::Tasks(usync_jobs::task::list(home)?)).await?,
        OpenKind::Result { task } => usync_jobs::task::result(home, s, &task).await?,
        OpenKind::Cancel { task } => {
            usync_jobs::task::cancel(home, &task).await?;
            frame::write(s, &Reply::Ok).await?;
        }
        OpenKind::Job(job) => usync_jobs::remote::serve(home, s, job).await?,
        OpenKind::Power(p) => {
            let c = home.config()?;
            ensure!(c.commands, "COMMANDS_OFF: commands are not allowed on {}", c.name);
            frame::write(s, &Reply::Ok).await?;
            power::act(p)?;
        }
        OpenKind::Link | OpenKind::Reverse { .. } | OpenKind::Sync { .. } | OpenKind::Files { .. } | OpenKind::Clip { .. } => {
            unreachable!("handled by the hub")
        }
        OpenKind::Worker { engine } => worker(home, workers, s, &engine).await?,
        OpenKind::Tunnel { worker } => {
            let port = *workers.lock().unwrap().get(&worker).context("that worker is not running")?;
            let mut local = TcpStream::connect(("127.0.0.1", port)).await?;
            local.set_nodelay(true)?;
            frame::write(s, &Reply::Ok).await?;
            // Either side may reset the connection when it exits.
            let _ = tokio::io::copy_bidirectional(s, &mut local).await;
        }
    }
    Ok(())
}

/// Runs a worker until it exits or the client goes away.
async fn worker(
    home: &Home,
    workers: &Workers,
    s: &mut Stream,
    engine: &str,
) -> Result<()> {
    ensure!(
        engine == usync_ai::engine::BUILD,
        "engine {} here, {engine} there; install the same version on both",
        usync_ai::engine::BUILD
    );
    let mut worker = usync_ai::worker::start(home).await?;
    let mut id = [0; 8];
    getrandom::fill(&mut id).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let id = u64::from_le_bytes(id);
    workers.lock().unwrap().insert(id, worker.port);
    println!("worker started");
    let result = async {
        frame::write(s, &Reply::Worker { id }).await?;
        tokio::select! {
            r = usync_net::tunnel::heartbeat(s) => r,
            r = worker.child.wait() => Err(anyhow::anyhow!("the AI worker stopped: {}", r?)),
        }
    }
    .await;
    workers.lock().unwrap().remove(&id);
    let _ = worker.child.kill().await;
    println!("worker stopped");
    // The client leaving is the normal end, and there is nobody to tell.
    if let Err(e) = result {
        println!("  {e:#}");
    }
    Ok(())
}
