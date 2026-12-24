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

mod jobs {
    use super::*;
    use usync_jobs::{map, program};

    /// Copies its input; exists on every Windows.
    fn copy() -> Vec<String> {
        ["/d", "/c", "copy", "/b", "{in}", "{out}"].map(String::from).to_vec()
    }

    fn inputs(dir: &std::path::Path, n: usize) -> Vec<map::Task> {
        let files: Vec<_> = (0..n).map(|i| dir.join(format!("{i}.txt"))).collect();
        for (i, f) in files.iter().enumerate() {
            std::fs::write(f, vec![i as u8; 300_000]).unwrap();
        }
        map::tasks(&files, &dir.join("out"), "", "bin").unwrap()
    }

    fn check(tasks: &[map::Task]) {
        for (i, t) in tasks.iter().enumerate() {
            assert_eq!(std::fs::read(&t.output).unwrap(), vec![i as u8; 300_000]);
        }
        // No temporary files are left next to the results.
        assert_eq!(std::fs::read_dir(tasks[0].output.parent().unwrap()).unwrap().count(), tasks.len());
    }

    #[tokio::test]
    async fn both_pcs_do_the_work() {
        let ((a, _ta), (b, _tb)) = (node("A").await, node("B").await);
        b.home.save_peer(a.peer.clone()).unwrap();
        program::allow(&b.home, "cmd").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tasks = inputs(dir.path(), 30);
        let s = map::run(&a.home, &[b.peer.clone()], "cmd", &copy(), &tasks).await.unwrap();
        assert_eq!(s.local + s.remote, 30);
        assert!(s.local > 0 && s.remote > 0, "{s:?}");
        check(&tasks);
    }

    #[tokio::test]
    async fn programs_are_refused_until_allowed_and_the_work_still_ends() {
        let ((a, _ta), (b, _tb)) = (node("A").await, node("B").await);
        b.home.save_peer(a.peer.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tasks = inputs(dir.path(), 5);
        let s = map::run(&a.home, &[b.peer.clone()], "cmd", &copy(), &tasks).await.unwrap();
        assert_eq!(s, map::Summary { local: 5, remote: 0 });
        check(&tasks);
    }

    #[tokio::test]
    async fn a_failing_program_is_reported() {
        let (a, _ta) = node("A").await;
        let dir = tempfile::tempdir().unwrap();
        let tasks = inputs(dir.path(), 2);
        let fail = ["/d", "/c", "exit", "3"].map(String::from);
        let e = map::run(&a.home, &[], "cmd", &fail, &tasks).await.unwrap_err();
        assert!(e.to_string().contains("2 of 2"), "{e:#}");
    }
}
