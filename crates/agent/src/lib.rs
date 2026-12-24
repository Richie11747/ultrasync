//! The background process that serves requests of paired devices.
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
use tokio_rustls::{server::TlsStream, TlsAcceptor};
use usync_core::{
    protocol::{Open, OpenKind, Reply, MAX_PROBE_BYTES, PROTOCOL_VERSION},
    sysinfo::SystemInfo,
    Home,
};
use usync_net::{client::HANDSHAKE_TIMEOUT, frame, probe, tls};

const MAX_CONNECTIONS: usize = 128;

/// Local ports of the running workers.
type Workers = Arc<Mutex<HashMap<u64, u16>>>;

/// Serves until the listener fails.
pub async fn serve(home: Home, listener: TcpListener) -> Result<()> {
    let acceptor = tls::acceptor(&home.identity()?, tls::Trust::Paired(home.clone()))?;
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let workers = Workers::default();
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
        let (home, acceptor, workers) = (home.clone(), acceptor.clone(), workers.clone());
        tokio::spawn(async move {
            if let Err(e) = handle(home, workers, acceptor, tcp).await {
                eprintln!("{from}: {e:#}");
            }
            drop(slot);
        });
    }
}

async fn handle(home: Home, workers: Workers, acceptor: TlsAcceptor, tcp: TcpStream) -> Result<()> {
    tcp.set_nodelay(true)?;
    let mut s = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
        .await
        .context("TLS handshake timed out")?
        .context("rejected, not a paired device")?;
    let open: Open = timeout(HANDSHAKE_TIMEOUT, frame::read(&mut s)).await.context("no request")??;
    if let Err(e) = dispatch(&home, &workers, &mut s, open).await {
        let _ = frame::write(&mut s, &Reply::Error(format!("{e:#}"))).await;
        return Err(e);
    }
    let _ = s.shutdown().await;
    Ok(())
}

async fn dispatch(home: &Home, workers: &Workers, s: &mut TlsStream<TcpStream>, open: Open) -> Result<()> {
    ensure!(
        open.version == PROTOCOL_VERSION,
        "protocol {} here, {} there; run `usync update` on both PCs",
        PROTOCOL_VERSION,
        open.version
    );
    match open.kind {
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
    s: &mut TlsStream<TcpStream>,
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
