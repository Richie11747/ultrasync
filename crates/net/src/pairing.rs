//! Pairing: both screens show a six-digit code and the user compares them.
//!
//! The code covers both certificates and a random nonce from each side. The
//! initiator commits to its nonce before it sees the other one, so an attacker
//! in the middle cannot search for nonces that make both codes match. They are
//! left with a single guess, one in a million, per attempt.
use crate::{client, frame, tls};
use anyhow::{bail, ensure, Context, Result};
use std::{future::Future, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use usync_core::{
    protocol::{PairMessage, PROTOCOL_VERSION},
    Fingerprint, Home, Peer,
};

const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
const DECISION_TIMEOUT: Duration = Duration::from_secs(120);

fn commitment(cert: Fingerprint, nonce: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("usync pairing commitment v1");
    h.update(cert.as_bytes()).update(nonce);
    *h.finalize().as_bytes()
}

fn code(initiator: Fingerprint, responder: Fingerprint, ni: &[u8; 32], nr: &[u8; 32]) -> String {
    let mut h = blake3::Hasher::new_derive_key("usync pairing code v1");
    h.update(initiator.as_bytes()).update(responder.as_bytes()).update(ni).update(nr);
    let n = u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap()) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

fn nonce() -> Result<[u8; 32]> {
    let mut n = [0; 32];
    getrandom::fill(&mut n).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(n)
}

async fn recv(s: &mut (impl AsyncRead + Unpin)) -> Result<PairMessage> {
    timeout(EXCHANGE_TIMEOUT, frame::read(s)).await.context("the other device went silent")?
}

fn check_version(v: u32) -> Result<()> {
    ensure!(v == PROTOCOL_VERSION, "the other device uses protocol {v}, this one {PROTOCOL_VERSION}; install the same version on both");
    Ok(())
}

async fn exchange_initiator(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    me: Fingerprint,
    them: Fingerprint,
) -> Result<String> {
    let ni = nonce()?;
    let commitment = commitment(me, &ni);
    frame::write(s, &PairMessage::Commit { version: PROTOCOL_VERSION, commitment }).await?;
    let PairMessage::Nonce { version, nonce: nr } = recv(s).await? else {
        bail!("unexpected pairing message")
    };
    check_version(version)?;
    frame::write(s, &PairMessage::Reveal { nonce: ni }).await?;
    Ok(code(me, them, &ni, &nr))
}

async fn exchange_responder(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    me: Fingerprint,
    them: Fingerprint,
) -> Result<String> {
    let PairMessage::Commit { version, commitment: committed } = recv(s).await? else {
        bail!("unexpected pairing message")
    };
    check_version(version)?;
    let nr = nonce()?;
    frame::write(s, &PairMessage::Nonce { version: PROTOCOL_VERSION, nonce: nr }).await?;
    let PairMessage::Reveal { nonce: ni } = recv(s).await? else {
        bail!("unexpected pairing message")
    };
    ensure!(commitment(them, &ni) == committed, "the other device broke its commitment, someone may be interfering");
    Ok(code(them, me, &ni, &nr))
}

/// Exchanges decisions and stores the peer only if both users accepted.
async fn decide<F: Future<Output = Result<bool>>>(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    home: &Home,
    them: Fingerprint,
    ip: std::net::IpAddr,
    code: String,
    confirm: impl FnOnce(String) -> F,
) -> Result<Peer> {
    let config = home.config()?;
    let accept = confirm(code).await?;
    frame::write(s, &PairMessage::Decision { accept, name: config.name, port: config.port }).await?;
    ensure!(accept, "pairing rejected on this device");
    let reply = timeout(DECISION_TIMEOUT, frame::read(s))
        .await
        .context("the other device did not confirm in time")??;
    let PairMessage::Decision { accept, name, port } = reply else {
        bail!("unexpected pairing message")
    };
    ensure!(accept, "pairing rejected on the other device");
    let name = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let peer = Peer { name, fingerprint: them, addr: SocketAddr::new(ip, port).to_string() };
    home.save_peer(peer.clone())?;
    let _ = s.shutdown().await;
    Ok(peer)
}

pub async fn initiate<F: Future<Output = Result<bool>>>(
    home: &Home,
    addr: SocketAddr,
    confirm: impl FnOnce(String) -> F,
) -> Result<Peer> {
    let id = home.identity()?;
    let tcp = timeout(client::CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .context("no answer (is `usync pair --listen` running there?)")??;
    let connector = tls::connector(&id, tls::Trust::AnyoneForPairing)?;
    let mut s = timeout(client::HANDSHAKE_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .context("TLS handshake timed out")??;
    let them = tls::peer_fingerprint(s.get_ref().1)?;
    let code = exchange_initiator(&mut s, id.fingerprint(), them).await?;
    decide(&mut s, home, them, addr.ip(), code, confirm).await
}

/// Waits for one pairing attempt. Connections that never get as far as a code
/// (port scanners, for example) are ignored; the first code ends the wait.
pub async fn respond<F: Future<Output = Result<bool>>>(
    home: &Home,
    listener: TcpListener,
    confirm: impl FnOnce(String) -> F,
) -> Result<Peer> {
    let id = home.identity()?;
    let acceptor = tls::acceptor(&id, tls::Trust::AnyoneForPairing)?;
    loop {
        let (tcp, from) = listener.accept().await?;
        let Ok(Ok(mut s)) = timeout(client::HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await else {
            continue;
        };
        let them = tls::peer_fingerprint(s.get_ref().1)?;
        match exchange_responder(&mut s, id.fingerprint(), them).await {
            Ok(code) => return decide(&mut s, home, them, from.ip(), code, confirm).await,
            Err(e) => eprintln!("ignored a failed attempt from {}: {e:#}", from.ip()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let d = tempfile::tempdir().unwrap();
        let h = Home::open(Some(d.path().into())).unwrap();
        (d, h)
    }

    async fn run(accept_a: bool, accept_b: bool) -> (Home, Home, Vec<String>, [tempfile::TempDir; 2]) {
        let ((da, a), (db, b)) = (home(), home());
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx2 = tx.clone();
        let _ = tokio::join!(
            initiate(&a, addr, |c| async move { tx.send(c)?; Ok(accept_a) }),
            respond(&b, l, |c| async move { tx2.send(c)?; Ok(accept_b) }),
        );
        let mut codes = vec![];
        while let Some(c) = rx.recv().await {
            codes.push(c);
        }
        (a, b, codes, [da, db])
    }

    #[tokio::test]
    async fn both_see_same_code_and_pin_each_other() {
        let (a, b, codes, _d) = run(true, true).await;
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0], codes[1]);
        assert_eq!(a.peers().unwrap()[0].fingerprint, b.identity().unwrap().fingerprint());
        assert_eq!(b.peers().unwrap()[0].fingerprint, a.identity().unwrap().fingerprint());
    }

    #[tokio::test]
    async fn one_rejection_pairs_nobody() {
        for (x, y) in [(true, false), (false, true)] {
            let (a, b, _, _d) = run(x, y).await;
            assert!(a.peers().unwrap().is_empty());
            assert!(b.peers().unwrap().is_empty());
        }
    }

    /// An attacker relaying between two devices has to use its own certificate
    /// on each side, which changes the code.
    #[test]
    fn swapped_certificate_changes_code() {
        let fp = |b: u8| Fingerprint::of(&[b]);
        let (ni, nr) = ([1; 32], [2; 32]);
        assert_ne!(code(fp(1), fp(9), &ni, &nr), code(fp(9), fp(2), &ni, &nr));
    }

    #[tokio::test]
    async fn broken_commitment_is_detected() {
        let (mut x, mut y) = tokio::io::duplex(4096);
        let (me, them) = (Fingerprint::of(b"r"), Fingerprint::of(b"i"));
        let attacker = async {
            let commitment = commitment(them, &[1; 32]);
            frame::write(&mut x, &PairMessage::Commit { version: PROTOCOL_VERSION, commitment }).await.unwrap();
            recv(&mut x).await.unwrap();
            frame::write(&mut x, &PairMessage::Reveal { nonce: [3; 32] }).await.unwrap();
        };
        let (_, r) = tokio::join!(attacker, exchange_responder(&mut y, me, them));
        assert!(r.unwrap_err().to_string().contains("commitment"));
    }
}
