//! The background process that serves requests of paired devices.
use anyhow::{ensure, Context, Result};
use std::{sync::Arc, time::Duration};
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

/// Serves until the listener fails.
pub async fn serve(home: Home, listener: TcpListener) -> Result<()> {
    let acceptor = tls::acceptor(&home.identity()?, tls::Trust::Paired(home.clone()))?;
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
        let (home, acceptor) = (home.clone(), acceptor.clone());
        tokio::spawn(async move {
            if let Err(e) = handle(home, acceptor, tcp).await {
                eprintln!("{from}: {e:#}");
            }
            drop(slot);
        });
    }
}

async fn handle(home: Home, acceptor: TlsAcceptor, tcp: TcpStream) -> Result<()> {
    tcp.set_nodelay(true)?;
    let mut s = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
        .await
        .context("TLS handshake timed out")?
        .context("rejected, not a paired device")?;
    let open: Open = timeout(HANDSHAKE_TIMEOUT, frame::read(&mut s)).await.context("no request")??;
    if let Err(e) = dispatch(&home, &mut s, open).await {
        let _ = frame::write(&mut s, &Reply::Error(format!("{e:#}"))).await;
        return Err(e);
    }
    let _ = s.shutdown().await;
    Ok(())
}

async fn dispatch(home: &Home, s: &mut TlsStream<TcpStream>, open: Open) -> Result<()> {
    ensure!(
        open.version == PROTOCOL_VERSION,
        "protocol {} here, {} there; install the same version on both",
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
    }
    Ok(())
}
