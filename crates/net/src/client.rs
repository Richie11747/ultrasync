use crate::{discovery, frame, tls, Stream};
use anyhow::{bail, Context, Result};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use usync_core::{
    protocol::{Open, OpenKind, Reply, PROTOCOL_VERSION},
    Home, Peer,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens an authenticated connection to a paired device.
///
/// Tries the last known address first. If the device moved, looks it up by
/// its fingerprint on the local network and remembers the new address.
pub async fn connect(home: &Home, peer: &Peer) -> Result<Stream> {
    let first = match connect_addr(home, peer, &peer.addr).await {
        Ok(s) => return Ok(s),
        Err(e) => e,
    };
    let found = discovery::find_agent(peer.fingerprint, Duration::from_secs(3)).await?;
    for addr in found.iter().filter(|a| a.to_string() != peer.addr) {
        if let Ok(s) = connect_addr(home, peer, &addr.to_string()).await {
            home.move_peer(peer.fingerprint, &addr.to_string())?;
            return Ok(s);
        }
    }
    Err(first.context(format!("cannot reach {} ({})", peer.name, peer.addr)))
}

async fn connect_addr(home: &Home, peer: &Peer, addr: &str) -> Result<Stream> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .context("no answer (is `usync agent` running and allowed by the firewall?)")??;
    tcp.set_nodelay(true)?;
    let connector = tls::connector(&home.identity()?, tls::Trust::Only(peer.fingerprint))?;
    timeout(HANDSHAKE_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .context("TLS handshake timed out")?
        .context("TLS handshake failed")
        .map(Stream::from)
}

/// Connects and starts a stream of the given kind.
pub async fn open(home: &Home, peer: &Peer, kind: OpenKind) -> Result<(Stream, Reply)> {
    start(connect(home, peer).await?, &peer.name, kind).await
}

pub(crate) async fn start(mut s: Stream, name: &str, kind: OpenKind) -> Result<(Stream, Reply)> {
    // Starting a worker may first download the engine on the other PC.
    let limit = match kind {
        OpenKind::Worker { .. } => Duration::from_secs(600),
        _ => Duration::from_secs(30),
    };
    frame::write(&mut s, &Open { version: PROTOCOL_VERSION, kind }).await?;
    // In TLS 1.3 the client only learns here whether the server accepted it.
    let reply = timeout(limit, frame::read::<Reply>(&mut s))
        .await
        .context("the peer did not reply")?
        .context("the peer closed the connection (is this device still paired there, and is usync up to date on both?)")?;
    if let Reply::Error(e) = reply {
        bail!("{name} refused: {e}");
    }
    Ok((s, reply))
}
