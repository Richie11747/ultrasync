use crate::{discovery, frame, links::Links, tls, Stream};
use anyhow::{bail, Context, Result};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use usync_core::{
    protocol::{Open, OpenKind, Reply, PROTOCOL_VERSION},
    Home, Peer,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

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
        .context("no answer (is UltraSync open there and allowed in the firewall?)")??;
    tcp.set_nodelay(true)?;
    let connector = tls::connector(&home.identity()?, tls::Trust::Only(peer.fingerprint))?;
    timeout(HANDSHAKE_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .context("TLS handshake timed out")?
        .context("TLS handshake failed")
        .map(Stream::from)
}

/// How to reach a paired PC.
#[derive(Clone, Copy)]
pub enum Way<'a> {
    /// Only if its firewall lets us in. For the command line.
    Direct(&'a Home),
    /// Also over the lasting link, through which it can connect to us.
    Links(&'a Links),
}

impl Way<'_> {
    pub fn home(&self) -> &Home {
        match self {
            Self::Direct(h) => h,
            Self::Links(l) => l.home(),
        }
    }

    pub async fn open(&self, peer: &Peer, kind: OpenKind) -> Result<(Stream, Reply)> {
        match self {
            Self::Direct(h) => open(h, peer, kind).await,
            Self::Links(l) => l.open(peer, kind).await,
        }
    }
}

/// Connects and starts a stream of the given kind.
pub async fn open(home: &Home, peer: &Peer, kind: OpenKind) -> Result<(Stream, Reply)> {
    start(connect(home, peer).await?, &peer.name, kind).await
}

pub(crate) async fn start(mut s: Stream, name: &str, kind: OpenKind) -> Result<(Stream, Reply)> {
    frame::write(&mut s, &Open { version: PROTOCOL_VERSION, kind }).await?;
    // In TLS 1.3 the client only learns here whether the server accepted it.
    let reply = timeout(REPLY_TIMEOUT, frame::read::<Reply>(&mut s))
        .await
        .context("the peer did not reply")?
        .context("the peer closed the connection (is this PC still paired there, and is UltraSync up to date on both?)")?;
    if let Reply::Error(e) = reply {
        bail!("{name} refused: {e}");
    }
    Ok((s, reply))
}
