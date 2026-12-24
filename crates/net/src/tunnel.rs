use crate::client;
use anyhow::{bail, Context, Result};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    time::{interval, timeout},
};
use usync_core::{
    protocol::{OpenKind, HEARTBEAT, HEARTBEAT_LIMIT},
    Home, Peer,
};

/// Forwards each connection to `listener` through its own TLS connection.
/// The listener must be bound to loopback.
pub async fn forward(home: Home, peer: Peer, worker: u64, listener: TcpListener) -> Result<()> {
    loop {
        let (mut local, _) = listener.accept().await?;
        local.set_nodelay(true)?;
        let (home, peer) = (home.clone(), peer.clone());
        tokio::spawn(async move {
            match client::open(&home, &peer, OpenKind::Tunnel { worker }).await {
                Ok((mut remote, _)) => {
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
                }
                Err(e) => eprintln!("tunnel: {e:#}"),
            }
        });
    }
}

/// Keeps a connection alive. Returns only when the other side is gone, which
/// also covers a pulled cable or a sleeping PC, where TCP itself stays silent.
pub async fn heartbeat(s: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<()> {
    let (mut r, mut w) = tokio::io::split(s);
    let send = async {
        let mut tick = interval(HEARTBEAT);
        loop {
            tick.tick().await;
            w.write_u8(0).await?;
            w.flush().await?;
        }
    };
    let receive = async {
        loop {
            timeout(HEARTBEAT_LIMIT, r.read_u8())
                .await
                .context("the other PC went silent")?
                .context("the other PC closed the connection")?;
        }
    };
    let result: Result<()> = tokio::select! { r = send => r, r = receive => r };
    match result {
        Ok(()) => bail!("heartbeat ended"),
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn silence_is_detected() {
        let (mut a, _b) = tokio::io::duplex(1024);
        let e = heartbeat(&mut a).await.unwrap_err();
        assert!(e.to_string().contains("silent"));
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_link_stays_up() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let both = async { tokio::join!(heartbeat(&mut a), heartbeat(&mut b)) };
        assert!(timeout(HEARTBEAT_LIMIT * 20, both).await.is_err());
    }
}
