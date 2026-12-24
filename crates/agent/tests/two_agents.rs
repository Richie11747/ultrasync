use tokio::{io::AsyncWriteExt, net::TcpListener};
use usync_core::{protocol::{OpenKind, Reply}, Home, Peer};
use usync_net::{client, probe};

struct Node {
    home: Home,
    peer: Peer,
    _dir: tempfile::TempDir,
}

async fn node(name: &str) -> (Node, tokio::task::JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().into())).unwrap();
    let mut c = home.config().unwrap();
    c.name = name.into();
    home.save_config(&c).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = Peer {
        name: name.into(),
        fingerprint: home.identity().unwrap().fingerprint(),
        addr: l.local_addr().unwrap().to_string(),
    };
    let h = home.clone();
    let task = tokio::spawn(async move { usync_agent::serve(h, l).await.unwrap() });
    (Node { home, peer, _dir: dir }, task)
}

#[tokio::test]
async fn paired_devices_talk_and_measure() {
    let ((a, _ta), (b, _tb)) = (node("A").await, node("B").await);
    b.home.save_peer(a.peer.clone()).unwrap();
    let (_, reply) = client::open(&a.home, &b.peer, OpenKind::Info).await.unwrap();
    let Reply::Info { name, system, .. } = reply else { panic!("wrong reply") };
    assert_eq!(name, "B");
    assert!(system.ram_total > 0);
    let link = probe::measure(&a.home, &b.peer).await.unwrap();
    assert!(link.rtt_p50_ms > 0.0 && link.up_mbps > 0.0 && link.down_mbps > 0.0);
}

#[tokio::test]
async fn unpaired_client_is_rejected_and_unpairing_is_immediate() {
    let ((a, _ta), (b, _tb)) = (node("A").await, node("B").await);
    assert!(client::open(&a.home, &b.peer, OpenKind::Info).await.is_err());
    b.home.save_peer(a.peer.clone()).unwrap();
    assert!(client::open(&a.home, &b.peer, OpenKind::Info).await.is_ok());
    b.home.remove_peer("A").unwrap();
    assert!(client::open(&a.home, &b.peer, OpenKind::Info).await.is_err());
}

#[tokio::test]
async fn impostor_server_is_rejected() {
    let ((a, _ta), (b, _tb), (evil, _te)) = (node("A").await, node("B").await, node("E").await);
    evil.home.save_peer(a.peer.clone()).unwrap();
    // The attacker answers on B's address, but has a different certificate.
    let fake = Peer { addr: evil.peer.addr.clone(), ..b.peer.clone() };
    assert!(client::open(&a.home, &fake, OpenKind::Info).await.is_err());
}

#[tokio::test]
async fn agent_survives_garbage_and_oversized_probe() {
    let ((a, _ta), (b, _tb)) = (node("A").await, node("B").await);
    b.home.save_peer(a.peer.clone()).unwrap();
    let mut raw = tokio::net::TcpStream::connect(&b.peer.addr).await.unwrap();
    raw.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    let e = client::open(&a.home, &b.peer, OpenKind::Download { bytes: u64::MAX }).await.unwrap_err();
    assert!(e.to_string().contains("too large"), "{e:#}");
    assert!(client::open(&a.home, &b.peer, OpenKind::Info).await.is_ok());
}
