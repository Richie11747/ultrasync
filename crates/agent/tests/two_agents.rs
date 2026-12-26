use tokio::{io::AsyncWriteExt, net::TcpListener};
use usync_core::{protocol::{OpenKind, Reply}, Config, Home, Peer};
use usync_net::{client::{self, Way}, probe};

struct Node {
    home: Home,
    peer: Peer,
    _dir: tempfile::TempDir,
}

async fn node(name: &str) -> (Node, tokio::task::JoinHandle<()>) {
    node_with(name, |_| {}).await
}

async fn node_with(name: &str, change: impl FnOnce(&mut Config)) -> (Node, tokio::task::JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().into())).unwrap();
    let mut c = home.config().unwrap();
    c.name = name.into();
    change(&mut c);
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
    let link = probe::measure(Way::Direct(&a.home), &b.peer).await.unwrap();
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

mod commands {
    use super::*;
    use std::{fs, sync::atomic::{AtomicU32, Ordering}};
    use usync_core::protocol::TaskState;
    use usync_jobs::{
        run::{self, Note, Screen, Sent},
        task,
    };

    struct Quiet;

    impl Screen for Quiet {
        fn output(&mut self, _: &[u8]) -> anyhow::Result<()> {
            Ok(())
        }
        fn note(&mut self, _: Note) {}
    }

    async fn remote(a: &Node, b: &Node, dir: &std::path::Path, line: &str, get: &[String]) -> anyhow::Result<i32> {
        let sent = run::prepare(dir, line, get, false).await?;
        run::remote(Way::Direct(&a.home), &b.peer, &sent, &mut Quiet).await
    }

    async fn start(a: &Node, b: &Node, dir: &std::path::Path, id: &str, line: &str) -> Sent {
        let sent = run::prepare(dir, line, &[], false).await.unwrap();
        run::start(Way::Direct(&a.home), &b.peer, &sent, id, &mut Quiet).await.unwrap();
        sent
    }

    async fn fetch(a: &Node, b: &Node, id: &str, sent: &Sent) -> (i32, bool) {
        task::fetch(Way::Direct(&a.home), &b.peer, id, sent, &mut Quiet).await.unwrap()
    }

    static NUMBER: AtomicU32 = AtomicU32::new(0);

    /// With `apart`, everything that B does for A happens behind a pipe, as in the
    /// service, where another account is there.
    async fn pair(apart: bool) -> (Node, Node, tempfile::TempDir) {
        let pipe = format!("UltraSync.test.{}.{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let d = tempfile::tempdir().unwrap();
        if apart {
            let home = Home::open(Some(d.path().join("worker"))).unwrap();
            let pipe = pipe.clone();
            tokio::spawn(async move { usync_jobs::apart::serve(home, &pipe, None).await.unwrap() });
        }
        let helping = |c: &mut Config| (c.helper, c.worker) = (true, apart.then_some(pipe));
        let ((a, _), (b, _)) = (node("A").await, node_with("B", helping).await);
        b.home.save_peer(a.peer.clone()).unwrap();
        (a, b, d)
    }

    fn project(d: &tempfile::TempDir) -> std::path::PathBuf {
        let p = d.path().join("project");
        fs::create_dir(&p).unwrap();
        p
    }

    macro_rules! both_ways {
        ($($name:ident)*) => {$(
            mod $name {
                #[tokio::test]
                async fn in_one_process() {
                    super::$name(false).await
                }
                #[tokio::test]
                async fn apart() {
                    super::$name(true).await
                }
            }
        )*};
    }
    both_ways! {
        changes_come_back_and_deletions_go_over
        an_edit_made_meanwhile_is_kept
        refused_unless_allowed
        a_background_task_waits_for_its_owner
        a_background_task_can_be_cancelled_and_followed
        much_output_arrives_whole
    }

    async fn changes_come_back_and_deletions_go_over(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        let p = |n: &str| dir.join(n);
        fs::create_dir(p("sub")).unwrap();
        fs::write(p("sub/in.txt"), "one").unwrap();
        fs::write(p("gone.txt"), "x").unwrap();
        fs::write(p(".gitignore"), "*.bin\n").unwrap();
        fs::write(p("private.bin"), "x").unwrap();
        fs::write(p("sub/.env"), "KEY=1").unwrap();
        let go = async |line: &str, get: Vec<String>| remote(&a, &b, &dir, line, &get).await.unwrap();
        let line = "(if exist private.bin exit 9) & (if exist sub\\.env exit 8) & copy sub\\in.txt out.txt & echo two>sub\\in.txt & echo b>r.bin & exit 5";
        assert_eq!(go(line, vec!["r.bin".into()]).await, 5);
        assert_eq!(fs::read_to_string(p("out.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(p("sub/in.txt")).unwrap().trim(), "two");
        assert!(p("r.bin").exists());
        fs::remove_file(p("gone.txt")).unwrap();
        assert_eq!(go("if exist gone.txt (exit 1) else (exit 0)", vec![]).await, 0);
        // Ignored files of the other PC survive, so builds there stay quick.
        assert_eq!(go("if exist r.bin (exit 0) else (exit 1)", vec![]).await, 0);
        // The process with the keys never touches what commands can change.
        assert_eq!(b.home.path().join("workspaces").exists(), !apart);
        assert_eq!(d.path().join("worker/workspaces").exists(), apart);
    }

    struct Count(usize);

    impl Screen for Count {
        fn output(&mut self, b: &[u8]) -> anyhow::Result<()> {
            self.0 += b.len();
            Ok(())
        }
        fn note(&mut self, _: Note) {}
    }

    async fn much_output_arrives_whole(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        fs::write(dir.join("big.txt"), "0123456789".repeat(300_000)).unwrap();
        let sent = run::prepare(&dir, "type big.txt& copy big.txt back.txt >nul", &[], false).await.unwrap();
        let mut count = Count(0);
        assert_eq!(run::remote(Way::Direct(&a.home), &b.peer, &sent, &mut count).await.unwrap(), 0);
        assert_eq!(count.0, 3_000_000);
        assert_eq!(fs::metadata(dir.join("back.txt")).unwrap().len(), 3_000_000);
    }

    async fn an_edit_made_meanwhile_is_kept(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        let f = dir.join("a.txt");
        fs::write(&f, "old").unwrap();
        let edit = async {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            fs::write(&f, "mine").unwrap();
        };
        let cmd = remote(&a, &b, &dir, "ping -n 4 127.0.0.1 >nul & echo theirs>a.txt", &[]);
        assert_eq!(tokio::join!(cmd, edit).0.unwrap(), 0);
        assert_eq!(fs::read_to_string(&f).unwrap(), "mine");
        assert_eq!(fs::read_to_string(dir.join("a.txt.from-other-pc")).unwrap().trim(), "theirs");
    }

    async fn refused_unless_allowed(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        b.home.save_config(&usync_core::Config { helper: false, ..b.home.config().unwrap() }).unwrap();
        let e = remote(&a, &b, &dir, "echo x>x", &[]).await.unwrap_err();
        assert!(e.downcast_ref::<run::NotStarted>().is_some() && format!("{e:#}").contains("HELPER_OFF"), "{e:#}");
    }

    async fn state(a: &Node, b: &Node, id: &str) -> Option<TaskState> {
        task::there(Way::Direct(&a.home), &b.peer).await.unwrap().into_iter().find(|t| t.id == id).map(|t| t.state)
    }

    async fn a_background_task_waits_for_its_owner(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        let p = |n: &str| dir.join(n);
        fs::write(p("in.txt"), "one").unwrap();
        let line = "echo hello & ping -n 3 127.0.0.1 >nul & echo two>in.txt & echo new>new.txt & exit 3";
        // Tests run in one process, and the numbers must differ there.
        let id = &format!("{:016x}", NUMBER.fetch_add(1, Ordering::Relaxed));
        let sent = start(&a, &b, &dir, id, line).await;
        assert_eq!(state(&a, &b, id).await, Some(TaskState::Running));
        let busy = remote(&a, &b, &dir, "echo x", &[]).await.unwrap_err();
        assert!(format!("{busy:#}").contains("PROJECT_BUSY"), "{busy:#}");
        while state(&a, &b, id).await == Some(TaskState::Running) {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert_eq!(state(&a, &b, id).await, Some(TaskState::Finished { code: 3 }));
        // A new command must not mix with the waiting result.
        let e = remote(&a, &b, &dir, "echo x", &[]).await.unwrap_err();
        assert!(format!("{e:#}").contains("RESULT_WAITING"), "{e:#}");
        // Edited here after the start, so both versions are kept.
        fs::write(p("in.txt"), "mine").unwrap();
        assert_eq!(fetch(&a, &b, id, &sent).await, (3, true));
        assert_eq!(fs::read_to_string(p("new.txt")).unwrap().trim(), "new");
        assert_eq!(fs::read_to_string(p("in.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(p("in.txt.from-other-pc")).unwrap().trim(), "two");
        assert_eq!(state(&a, &b, id).await, None);
        assert_eq!(remote(&a, &b, &dir, "exit 0", &[]).await.unwrap(), 0);
    }

    async fn a_background_task_can_be_cancelled_and_followed(apart: bool) {
        let (a, b, d) = pair(apart).await;
        let dir = project(&d);
        // Tests run in one process, and the numbers must differ there.
        let id = &format!("{:016x}", NUMBER.fetch_add(1, Ordering::Relaxed));
        start(&a, &b, &dir, id, "ping -n 60 127.0.0.1").await;
        let begin = std::time::Instant::now();
        task::cancel_there(Way::Direct(&a.home), &b.peer, id).await.unwrap();
        assert!(begin.elapsed().as_secs() < 8);
        assert_eq!(state(&a, &b, id).await, None);
        // Fetching at once follows the task to its end.
        let sent = start(&a, &b, &dir, id, "ping -n 3 127.0.0.1 >nul & echo x>y.txt").await;
        assert_eq!(fetch(&a, &b, id, &sent).await, (0, true));
        assert!(dir.join("y.txt").exists());
    }
}
