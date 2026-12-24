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

mod commands {
    use super::*;
    use std::fs;
    use usync_core::protocol::TaskState;
    use usync_jobs::{parts, run, task};

    async fn pair() -> (Node, Node, tempfile::TempDir) {
        let ((a, _), (b, _)) = (node("A").await, node("B").await);
        b.home.save_peer(a.peer.clone()).unwrap();
        let mut c = b.home.config().unwrap();
        c.commands = true;
        b.home.save_config(&c).unwrap();
        (a, b, tempfile::tempdir().unwrap())
    }

    #[tokio::test]
    async fn changes_come_back_and_deletions_go_over() {
        let (a, b, d) = pair().await;
        let p = |n: &str| d.path().join(n);
        fs::create_dir(p("sub")).unwrap();
        fs::write(p("sub/in.txt"), "one").unwrap();
        fs::write(p("gone.txt"), "x").unwrap();
        fs::write(p(".gitignore"), "*.bin\n").unwrap();
        fs::write(p("private.bin"), "x").unwrap();
        let go = |line: &'static str, get: Vec<String>| {
            let (home, peer, root) = (a.home.clone(), b.peer.clone(), d.path().to_path_buf());
            async move { run::remote(&home, &peer, &root, line, &get).await.unwrap() }
        };
        let line = "(if exist private.bin exit 9) & copy sub\\in.txt out.txt & echo two>sub\\in.txt & echo b>r.bin & exit 5";
        assert_eq!(go(line, vec!["r.bin".into()]).await, 5);
        assert_eq!(fs::read_to_string(p("out.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(p("sub/in.txt")).unwrap().trim(), "two");
        assert!(p("r.bin").exists());
        fs::remove_file(p("gone.txt")).unwrap();
        assert_eq!(go("if exist gone.txt (exit 1) else (exit 0)", vec![]).await, 0);
        // Ignored files of the other PC survive, so builds there stay quick.
        assert_eq!(go("if exist r.bin (exit 0) else (exit 1)", vec![]).await, 0);
    }

    #[tokio::test]
    async fn an_edit_made_meanwhile_is_kept() {
        let (a, b, d) = pair().await;
        let f = d.path().join("a.txt");
        fs::write(&f, "old").unwrap();
        let edit = async {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            fs::write(&f, "mine").unwrap();
        };
        let cmd = run::remote(&a.home, &b.peer, d.path(), "ping -n 4 127.0.0.1 >nul & echo theirs>a.txt", &[]);
        assert_eq!(tokio::join!(cmd, edit).0.unwrap(), 0);
        assert_eq!(fs::read_to_string(&f).unwrap(), "mine");
        assert_eq!(fs::read_to_string(d.path().join("a.txt.from-other-pc")).unwrap().trim(), "theirs");
    }

    #[tokio::test]
    async fn refused_unless_allowed() {
        let (a, b, d) = pair().await;
        b.home.save_config(&usync_core::Config { commands: false, ..b.home.config().unwrap() }).unwrap();
        let e = run::remote(&a.home, &b.peer, d.path(), "echo x>x", &[]).await.unwrap_err();
        assert!(e.downcast_ref::<run::NotStarted>().is_some() && format!("{e:#}").contains("not allowed"), "{e:#}");
    }

    async fn state(a: &Node, b: &Node, id: &str) -> Option<TaskState> {
        let (_, Reply::Tasks(t)) = client::open(&a.home, &b.peer, OpenKind::Tasks).await.unwrap() else { panic!() };
        t.into_iter().find(|t| t.id == id).map(|t| t.state)
    }

    #[tokio::test]
    async fn a_background_task_waits_for_its_owner() {
        let (a, b, d) = pair().await;
        let p = |n: &str| d.path().join(n);
        fs::write(p("in.txt"), "one").unwrap();
        let line = "echo hello & ping -n 3 127.0.0.1 >nul & echo two>in.txt & echo new>new.txt & exit 3";
        let id = run::background(&a.home, &b.peer, d.path(), line, &[]).await.unwrap();
        assert_eq!(state(&a, &b, &id).await, Some(TaskState::Running));
        let busy = run::remote(&a.home, &b.peer, d.path(), "echo x", &[]).await.unwrap_err();
        assert!(format!("{busy:#}").contains("still running"), "{busy:#}");
        while state(&a, &b, &id).await == Some(TaskState::Running) {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert_eq!(state(&a, &b, &id).await, Some(TaskState::Finished { code: 3 }));
        // A new command must not mix with the waiting result.
        let e = run::remote(&a.home, &b.peer, d.path(), "echo x", &[]).await.unwrap_err();
        assert!(format!("{e:#}").contains("usync result"), "{e:#}");
        // Edited here after the start, so both versions are kept.
        fs::write(p("in.txt"), "mine").unwrap();
        assert_eq!(task::fetch(&a.home, &b.peer, &id).await.unwrap(), 3);
        assert_eq!(fs::read_to_string(p("new.txt")).unwrap().trim(), "new");
        assert_eq!(fs::read_to_string(p("in.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(p("in.txt.from-other-pc")).unwrap().trim(), "two");
        assert_eq!(state(&a, &b, &id).await, None);
        assert_eq!(run::remote(&a.home, &b.peer, d.path(), "exit 0", &[]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_background_task_can_be_cancelled_and_followed() {
        let (a, b, d) = pair().await;
        let id = run::background(&a.home, &b.peer, d.path(), "ping -n 60 127.0.0.1", &[]).await.unwrap();
        let start = std::time::Instant::now();
        task::drop_task(&a.home, &b.peer, &id).await.unwrap();
        assert!(start.elapsed().as_secs() < 8);
        assert_eq!(state(&a, &b, &id).await, None);
        // Fetching at once follows the task to its end.
        let id = run::background(&a.home, &b.peer, d.path(), "ping -n 3 127.0.0.1 >nul & echo x>y.txt", &[]).await.unwrap();
        assert_eq!(task::fetch(&a.home, &b.peer, &id).await.unwrap(), 0);
        assert!(d.path().join("y.txt").exists());
    }

    #[tokio::test]
    async fn parts_are_shared_and_survive_a_missing_pc() {
        let (a, b, d) = pair().await;
        let line = "echo {part}of{parts}>p{part}.txt & ping -n 2 127.0.0.1 >nul";
        assert_eq!(parts::run(&a.home, Some(&b.peer), d.path(), line, 6, &[]).await.unwrap(), 0);
        for i in 1..=6 {
            assert_eq!(fs::read_to_string(d.path().join(format!("p{i}.txt"))).unwrap().trim(), format!("{i}of6"));
        }
        let fail = "if {part}==2 (exit 4) else (exit 0)";
        assert_eq!(parts::run(&a.home, Some(&b.peer), d.path(), fail, 3, &[]).await.unwrap(), 1);
        // Not allowed there any more, so everything runs here.
        b.home.save_config(&usync_core::Config { commands: false, ..b.home.config().unwrap() }).unwrap();
        assert_eq!(parts::run(&a.home, Some(&b.peer), d.path(), "echo x>q{part}.txt", 3, &[]).await.unwrap(), 0);
        assert!(d.path().join("q3.txt").exists());
    }
}
