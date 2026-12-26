//! The background part: serves paired PCs, and keeps folders, clipboard and
//! links to them up to date.
use anyhow::{ensure, Context, Result};
use std::{
    sync::Arc,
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
    secret,
    sysinfo::SystemInfo,
    Config, Fingerprint, Home,
};
use usync_jobs::{apart, tools};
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
pub mod manager;
pub mod pair;
pub mod power;

pub use clipboard::Clipboard;
pub use inbox::Inbox;
pub use manager::Act;

const MAX_CONNECTIONS: usize = 128;

/// Everything that runs in the background on one PC.
pub struct Hub {
    pub home: Home,
    pub links: Arc<Links>,
    pub folders: Arc<Engine>,
    pub inbox: Arc<Inbox>,
    pub clipboard: Arc<Clipboard>,
}

impl Hub {
    pub fn new(home: Home) -> Result<Arc<Self>> {
        let links = Links::new(home.clone());
        let hub = Arc::new(Self {
            folders: Engine::new(home.clone(), links.clone())?,
            inbox: Inbox::new(home.clone(), links.clone()),
            clipboard: Clipboard::new(home.clone(), links.clone()),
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
        if let Some(all) = hub.home.config()?.tools {
            hub.links.on_tools(move || tools::ready(&all));
        }
        Ok(hub)
    }

    /// Begins to work. Must be called once, inside the tokio runtime.
    pub fn start(self: &Arc<Self>) -> Result<()> {
        let c = self.home.config()?;
        // A silent PC has nobody who would copy something.
        if c.worker.is_none() {
            self.clipboard.clone().start();
        }
        match c.worker {
            Some(name) => drop(tokio::spawn(apart::attend(self.home.clone(), name))),
            None => usync_jobs::task::resume(&self.home).unwrap_or_else(|e| eprintln!("tasks: {e:#}")),
        }
        tokio::spawn(self.folders.clone().run());
        tokio::spawn(self.links.clone().run());
        Ok(())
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
            Ok(kind) => dispatch(&self.home, &mut s, kind).await,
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

/// Runs a whole PC on one listener. For tests.
pub async fn serve(home: Home, listener: TcpListener) -> Result<()> {
    let hub = Hub::new(home)?;
    hub.start()?;
    hub.serve(listener).await
}

/// The settings, if other PCs may use this one.
fn helping(home: &Home) -> Result<Config> {
    let c = home.config()?;
    ensure!(c.helper, "HELPER_OFF: {} does not work for other PCs, turn it on there in Settings", c.name);
    Ok(c)
}

async fn dispatch(home: &Home, s: &mut Stream, kind: OpenKind) -> Result<()> {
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
        OpenKind::Run(_) | OpenKind::Tasks | OpenKind::Result { .. } | OpenKind::Cancel { .. } | OpenKind::Finish { .. } => {
            let c = home.config()?;
            // What was started before the permission was taken away may be fetched.
            ensure!(c.helper || !matches!(kind, OpenKind::Run(_)), "HELPER_OFF: {} does not work for other PCs, turn it on there in Settings", c.name);
            match &c.worker {
                Some(name) => apart::forward(name, s, kind).await?,
                None => usync_jobs::serve(home, s, kind).await?,
            }
        }
        OpenKind::Power(p) => {
            let c = helping(home)?;
            match &c.manager {
                Some(name) => manager::ask(name, &Act::Power(p)).await?,
                None => power::act(p)?,
            }
            frame::write(s, &Reply::Ok).await?;
        }
        OpenKind::Token { token } => {
            helping(home)?;
            secret::save(&home.token_file(), token.trim())?;
            apart::token_changed();
            frame::write(s, &Reply::Ok).await?;
        }
        OpenKind::Tool { key, files } => {
            helping(home)?;
            tools::serve(home, s, &key, files).await?;
        }
        OpenKind::Update { signed, bytes } => {
            let name = helping(home)?.manager.context("NOT_SILENT: this PC updates itself")?;
            manager::update(&name, signed, bytes, s).await?;
        }
        OpenKind::Link | OpenKind::Reverse { .. } | OpenKind::Sync { .. } | OpenKind::Files { .. } | OpenKind::Clip { .. } => {
            unreachable!("handled by the hub")
        }
    }
    Ok(())
}
