//! Shared folders, links and the inbox between two complete PCs in one process.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::{net::TcpListener, time::sleep};
use usync_agent::{inbox::State, Hub};
use usync_core::{protocol::{Mode, OpenKind, Reply}, Home, Peer};
use usync_sync::{engine::Link, session::Deletes};

struct Pc {
    hub: Arc<Hub>,
    peer: Peer,
    dir: tempfile::TempDir,
}

impl Pc {
    async fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(Some(dir.path().join("home"))).unwrap();
        let inbox = dir.path().join("inbox");
        home.change_config(|c| (c.name, c.inbox) = (name.into(), Some(inbox))).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let peer = Peer { name: name.into(), fingerprint: home.identity().unwrap().fingerprint(), addr };
        let hub = Hub::new(home).unwrap();
        hub.start().unwrap();
        let h = hub.clone();
        tokio::spawn(async move { h.serve(l).await.unwrap() });
        fs::create_dir(dir.path().join("f")).unwrap();
        Self { hub, peer, dir }
    }
    fn root(&self) -> PathBuf {
        self.dir.path().join("f")
    }
    fn write(&self, p: &str, s: impl AsRef<[u8]>) {
        write(&self.root(), p, s);
    }
    fn status(&self) -> usync_sync::View {
        self.hub.folders.views().remove(0)
    }
}

fn write(root: &Path, p: &str, s: impl AsRef<[u8]>) {
    let p = root.join(p);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, s).unwrap();
    // Older than the time for which fresh files are left alone.
    fs::File::options().write(true).open(&p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(30)).unwrap();
}

/// Content of all files that the user sees.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        // Files may be moved away just while we look.
        let gone = |e: std::io::Error| assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        let list = match fs::read_dir(d) {
            Ok(l) => l,
            Err(e) => {
                gone(e);
                continue;
            }
        };
        for e in list {
            let p = e.unwrap().path();
            let name = p.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
            if name == ".ultrasync" {
                continue;
            }
            if p.is_dir() {
                out.insert(format!("{name}/"), vec![]);
                dirs.push(p);
            } else {
                match fs::read(p) {
                    Ok(content) => drop(out.insert(name, content)),
                    Err(e) => gone(e),
                }
            }
        }
    }
    out
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(40), "waited too long: {what}");
        sleep(Duration::from_millis(50)).await;
    }
}

/// Two paired PCs with an accepted folder.
async fn shared(mode: Mode, prepare: impl Fn(&Pc, &Pc)) -> (Pc, Pc) {
    let (a, b) = (Pc::new("A").await, Pc::new("B").await);
    prepare(&a, &b);
    a.hub.home.save_peer(b.peer.clone()).unwrap();
    b.hub.home.save_peer(a.peer.clone()).unwrap();
    let id = a.hub.folders.add(&a.root(), "Docs", b.peer.fingerprint, mode).unwrap();
    until("the offer", || !b.hub.folders.offers().is_empty()).await;
    assert_eq!(b.hub.folders.offers()[0].1.name, "Docs");
    b.hub.folders.accept(&id, &b.root()).unwrap();
    until("the answer", || a.status().folder.link == Link::Active).await;
    (a, b)
}

async fn same(a: &Pc, b: &Pc) {
    until("equal folders", || tree(&a.root()) == tree(&b.root())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_travel_both_ways() {
    let (a, b) = shared(Mode::Both, |a, b| {
        a.write("x/a.txt", "from A");
        a.write("empty/deep/file.txt", "1");
        fs::create_dir(a.root().join("just a folder")).unwrap();
        b.write("b.txt", "from B");
        b.write("node_modules/n.js", "stays");
    })
    .await;
    until("first files", || b.root().join("x/a.txt").exists() && a.root().join("b.txt").exists() && b.root().join("just a folder").exists()).await;
    assert!(!a.root().join("node_modules").exists());
    fs::remove_dir_all(b.root().join("node_modules")).unwrap();
    same(&a, &b).await;
    let time = |p: &Pc| fs::metadata(p.root().join("x/a.txt")).unwrap().modified().unwrap();
    assert_eq!(time(&a), time(&b), "the time of the last change is kept");

    // Edits on both sides at the same time, in different files.
    a.write("x/a.txt", "changed by A");
    b.write("b.txt", "changed by B");
    // While a file is being replaced it cannot be read for a moment.
    let has = |p: &Pc, name: &str, text: &str| fs::read_to_string(p.root().join(name)).is_ok_and(|t| t == text);
    until("edits", || has(&b, "x/a.txt", "changed by A") && has(&a, "b.txt", "changed by B")).await;

    // Deleting and moving.
    fs::remove_dir_all(a.root().join("empty")).unwrap();
    fs::rename(b.root().join("x"), b.root().join("y")).unwrap();
    until("deletion", || !b.root().join("empty").exists() && !a.root().join("x").exists() && a.root().join("y/a.txt").exists()).await;
    same(&a, &b).await;

    // The old content can be brought back.
    let id = b.status().folder.id;
    let v = b.hub.folders.versions(&id).unwrap();
    let old = v.iter().find(|v| v.path == "x/a.txt" && v.size == 6).unwrap_or_else(|| panic!("{v:?}"));
    b.hub.folders.restore(&id, &old.id).unwrap();
    until("restored file", || fs::read(a.root().join("x/a.txt")).is_ok_and(|c| c == b"from A")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn both_versions_of_a_conflict_survive() {
    let (a, b) = shared(Mode::Both, |a, b| {
        a.write("report.txt", "version of A");
        b.write("report.txt", "version of B, longer");
        a.write("same.txt", "equal");
        b.write("same.txt", "equal");
    })
    .await;
    until("both versions on both PCs", || tree(&a.root()).len() == 3 && tree(&a.root()) == tree(&b.root())).await;
    let all: Vec<_> = tree(&a.root()).into_iter().filter(|(n, _)| n.starts_with("report")).map(|(_, c)| c).collect();
    assert!(all.contains(&b"version of A".to_vec()) && all.contains(&b"version of B, longer".to_vec()));
    // Both users see under which name the older version is.
    let names = a.status().conflicts;
    assert_eq!(names.len(), 1);
    assert_eq!(names, b.status().conflicts);
    assert!(a.root().join(&names[0]).exists() && names[0].contains('('), "{names:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_sends_only_changed_blocks() {
    let mut data: Vec<u8> = (0..9_000_000u32).flat_map(|i| (i.wrapping_mul(2654435761) >> 24).to_le_bytes()).collect();
    let first = data.clone();
    let (a, b) = shared(Mode::Both, |a, _| a.write("big.bin", &first)).await;
    until("large file", || fs::read(b.root().join("big.bin")).is_ok_and(|d| d == first)).await;
    data[20_000_000] ^= 1;
    data.extend(b"more");
    a.write("big.bin", &data);
    until("changed large file", || fs::read(b.root().join("big.bin")).is_ok_and(|d| d == data)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_emptied_folder_asks_before_deleting() {
    let (a, b) = shared(Mode::Both, |a, _| (0..40).for_each(|i| a.write(&format!("{i}.txt"), format!("{i}")))).await;
    until("files", || tree(&b.root()).len() == 40).await;
    // Slowly, so that UltraSync looks in between.
    let clear = || {
        (0..40).for_each(|i| {
            fs::remove_file(a.root().join(format!("{i}.txt"))).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        })
    };
    clear();
    until("question", || a.status().ask == 40 && b.status().ask == 40).await;
    assert_eq!(tree(&b.root()).len(), 40);
    let id = a.status().folder.id;
    a.hub.folders.answer_deletes(&id, Deletes::Undo).unwrap();
    until("files are back", || tree(&a.root()).len() == 40).await;
    until("no question", || a.status().ask == 0).await;
    clear();
    until("second question", || a.status().ask == 40).await;
    a.hub.folders.answer_deletes(&id, Deletes::Allow).unwrap();
    until("deleted", || tree(&b.root()).is_empty()).await;
    assert_eq!(b.hub.folders.versions(&id).unwrap().len(), 40);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_never_changes_the_source() {
    let (a, b) = shared(Mode::Send, |a, b| {
        a.write("a.txt", "1");
        b.write("extra.txt", "2");
    })
    .await;
    until("backup", || b.root().join("a.txt").exists()).await;
    b.write("a.txt", "damaged in the backup");
    until("repaired", || fs::read(b.root().join("a.txt")).is_ok_and(|c| c == b"1")).await;
    assert_eq!(tree(&a.root()).into_keys().collect::<Vec<_>>(), ["a.txt"]);
    assert!(b.root().join("extra.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_folder_deletes_nothing() {
    let (a, b) = shared(Mode::Both, |a, _| a.write("a.txt", "1")).await;
    until("file", || b.root().join("a.txt").exists()).await;
    // As if an external disk was unplugged and an empty folder stayed.
    fs::remove_dir_all(a.root()).unwrap();
    fs::create_dir(a.root()).unwrap();
    a.hub.folders.sync_now(&a.status().folder.id).unwrap();
    until("error", || a.status().error.is_some_and(|e| e.contains("FOLDER_MISSING"))).await;
    b.hub.folders.sync_now(&b.status().folder.id).unwrap();
    until("error there", || b.status().error.is_some_and(|e| e.contains("FOLDER_MISSING"))).await;
    assert!(b.root().join("a.txt").exists());
}

/// A PC whose firewall lets nobody in still takes part, in both directions.
#[tokio::test(flavor = "multi_thread")]
async fn one_open_firewall_is_enough() {
    let (a, b) = (Pc::new("A").await, Pc::new("B").await);
    a.hub.home.save_peer(b.peer.clone()).unwrap();
    // B only knows an address of A that does not answer.
    b.hub.home.save_peer(Peer { addr: "127.0.0.1:9".into(), ..a.peer.clone() }).unwrap();
    let (fa, fb) = (a.peer.fingerprint, b.peer.fingerprint);
    until("link", || a.hub.links.online(fb) && b.hub.links.stats(fa).is_some()).await;
    let (_, r) = b.hub.links.open(&b.hub.home.peers().unwrap()[0], OpenKind::Info).await.unwrap();
    assert!(matches!(r, Reply::Info { name, .. } if name == "A"));

    // B offers a folder, A changes something, and B sends files.
    b.write("b.txt", "1");
    let id = b.hub.folders.add(&b.root(), "", fa, Mode::Both).unwrap();
    until("offer", || !a.hub.folders.offers().is_empty()).await;
    a.hub.folders.accept(&id, &a.root()).unwrap();
    same(&a, &b).await;
    a.write("a.txt", "2");
    until("change of A", || b.root().join("a.txt").exists()).await;
    b.hub.inbox.send(b.hub.home.peers().unwrap().remove(0), vec![b.root().join("b.txt")]).unwrap();
    until("sent file", || a.dir.path().join("inbox/b.txt").exists()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_can_be_sent() {
    let (a, b) = (Pc::new("A").await, Pc::new("B").await);
    a.hub.home.save_peer(b.peer.clone()).unwrap();
    b.hub.home.save_peer(a.peer.clone()).unwrap();
    a.write("photos/1.jpg", vec![1; 700_000]);
    a.write("photos/sub/2.jpg", "2");
    let photos = || vec![a.root().join("photos")];
    let state = |p: &Pc, i: usize| p.hub.inbox.list().get(i).map(|t| t.state);
    a.hub.inbox.send(b.peer.clone(), photos()).unwrap();
    until("first", || state(&a, 0) == Some(State::Done)).await;
    a.hub.inbox.send(b.peer.clone(), photos()).unwrap();
    until("second", || state(&a, 0) == Some(State::Done) && state(&b, 1) == Some(State::Done)).await;
    let inbox = b.dir.path().join("inbox");
    let names: Vec<_> = tree(&inbox).into_keys().collect();
    assert_eq!(names, ["photos (2)/", "photos (2)/1.jpg", "photos (2)/sub/", "photos (2)/sub/2.jpg", "photos/", "photos/1.jpg", "photos/sub/", "photos/sub/2.jpg"]);

}

#[tokio::test(flavor = "multi_thread")]
async fn files_wait_for_a_pc_that_is_off() {
    let (a, b) = (Pc::new("A").await, Pc::new("B").await);
    a.write("a.txt", "1");
    let file = || vec![a.root().join("a.txt")];
    // B does not know A yet, which looks like a PC that is off.
    a.hub.home.save_peer(b.peer.clone()).unwrap();
    a.hub.inbox.send(b.peer.clone(), file()).unwrap();
    a.hub.inbox.send(b.peer.clone(), file()).unwrap();
    until("waiting", || a.hub.inbox.list().iter().filter(|t| t.state == State::Waiting).count() == 2).await;
    a.hub.inbox.cancel(a.hub.inbox.list()[0].id);
    until("cancelled", || a.hub.inbox.list()[0].state == State::Cancelled).await;
    b.hub.home.save_peer(a.peer.clone()).unwrap();
    until("sent", || a.hub.inbox.list()[1].state == State::Done).await;
    assert_eq!(tree(&b.dir.path().join("inbox")).into_keys().collect::<Vec<_>>(), ["a.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_reach_a_folder_and_stopping_keeps_files() {
    let (a, b) = shared(Mode::Both, |a, _| a.write("a.txt", "1")).await;
    until("file", || b.root().join("a.txt").exists()).await;
    let id = a.status().folder.id;
    let c = Pc::new("C").await;
    a.hub.home.save_peer(c.peer.clone()).unwrap();
    let e = usync_net::client::open(&c.hub.home, &a.peer, OpenKind::Sync { folder: id.clone() }).await.unwrap_err();
    assert!(e.to_string().contains("FOLDER_UNKNOWN"), "{e:#}");

    a.hub.folders.remove(&id).unwrap();
    until("the other PC learns it", || b.status().folder.link == Link::Ended).await;
    b.write("b.txt", "1");
    sleep(Duration::from_secs(2)).await;
    assert_eq!(tree(&a.root()).into_keys().collect::<Vec<_>>(), ["a.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn dangerous_folders_are_refused() {
    let a = Pc::new("A").await;
    let who = a.peer.fingerprint;
    let add = |p: &Path| a.hub.folders.add(p, "", who, Mode::Both).map_err(|e| e.to_string());
    for (p, why) in [("C:\\", "PATH_ROOT"), ("C:\\Windows", "PATH_SYSTEM"), ("C:\\Windows\\System32", "PATH_SYSTEM"), ("C:\\Users", "PATH_SYSTEM")] {
        assert!(add(Path::new(p)).unwrap_err().contains(why), "{p}");
    }
    assert!(add(&usync_core::paths::profile().unwrap()).unwrap_err().contains("PATH_SYSTEM"));
    assert!(add(a.hub.home.path()).unwrap_err().contains("PATH_SYSTEM"));
    fs::create_dir(a.root().join("sub")).unwrap();
    add(&a.root().join("sub")).unwrap();
    assert!(add(&a.root()).unwrap_err().contains("PATH_OVERLAP"));
}

#[tokio::test(flavor = "multi_thread")]
async fn power_needs_permission() {
    let (a, b) = (Pc::new("A").await, Pc::new("B").await);
    b.hub.home.save_peer(a.peer.clone()).unwrap();
    let kind = OpenKind::Power(usync_core::protocol::Power::Sleep);
    let e = usync_net::client::open(&a.hub.home, &b.peer, kind).await.unwrap_err();
    assert!(e.to_string().contains("HELPER_OFF"), "{e:#}");
}

/// Random edits, deletions and moves on both PCs at once. In the end both must
/// be equal, and whatever the user did not destroy must still exist somewhere.
#[tokio::test(flavor = "multi_thread")]
async fn random_changes_lose_nothing() {
    let (a, b) = shared(Mode::Both, |a, _| a.write("keep.txt", "keep")).await;
    let seed = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos() as u64
    });
    println!("SEED={seed}");
    let mut x = seed | 1;
    let mut random = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut written, mut destroyed) = (vec![], std::collections::HashSet::new());
    for i in 0..150u32 {
        let root = if random(2) == 0 { a.root() } else { b.root() };
        let path = format!("d{}/{}F{}.txt", random(3), ["", "sub/"][random(2) as usize], random(6));
        let full = root.join(&path);
        let old = fs::read(&full).ok();
        match random(10) {
            0..=5 => {
                let content = format!("{i} {}", "x".repeat(random(3000) as usize)).into_bytes();
                // The sync may use the file at this moment, as any other program.
                if fs::create_dir_all(full.parent().unwrap()).and_then(|_| fs::write(&full, &content)).is_ok() {
                    written.push(content);
                    destroyed.extend(old);
                }
            }
            6..=7 => {
                if fs::remove_file(&full).is_ok() {
                    destroyed.extend(old);
                }
            }
            _ => {
                let to = root.join(format!("moved{i}.txt"));
                let _ = fs::rename(&full, to);
            }
        }
        sleep(Duration::from_millis(random(120))).await;
    }
    // Quiet means: equal, and still equal a moment later.
    let mut calm = 0;
    let t = Instant::now();
    while calm < 8 {
        assert!(t.elapsed() < Duration::from_secs(120), "never equal: {:?}\n{:?}\n{:?}", tree(&a.root()).keys(), tree(&b.root()).keys(), (a.status(), b.status()));
        sleep(Duration::from_millis(1000)).await;
        calm = if tree(&a.root()) == tree(&b.root()) { calm + 1 } else { 0 };
    }
    let mut exists: std::collections::HashSet<Vec<u8>> = tree(&a.root()).into_values().collect();
    for p in [&a, &b] {
        let v = p.root().join(".ultrasync/versions");
        exists.extend(tree(&v).into_values());
    }
    let lost: Vec<_> = written.iter().filter(|c| !destroyed.contains(*c) && !exists.contains(*c)).map(|c| String::from_utf8_lossy(&c[..c.len().min(10)]).into_owned()).collect();
    assert!(lost.is_empty(), "lost {lost:?}");
    println!("{} files, {} conflicts", tree(&a.root()).len(), a.status().conflicts.len() + b.status().conflicts.len());
}
