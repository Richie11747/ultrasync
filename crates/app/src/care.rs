//! Looks after silent PCs, because nobody else does: wakes them up together with
//! this one, and brings them new versions of UltraSync and the programs that
//! commands need. All of it without being asked and without anyone there.
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::AsyncWriteExt,
    time::{sleep, timeout},
};
use usync_agent::{power, Hub};
use usync_core::{
    protocol::{OpenKind, Reply, Stats, TaskState},
    Fingerprint, Home, Peer,
};
use usync_jobs::{task, tools::{self, Tool}};
use usync_net::{client::{self, Way}, frame, sign};

const EVERY: Duration = Duration::from_secs(5);
/// How long after our own start or sleep others are woken up.
const WAKE: Duration = Duration::from_secs(120);
/// Programs here seldom change, and looking at all their files takes a while.
const LOOK_AGAIN: Duration = Duration::from_secs(3600);
/// After a failure.
const PAUSE: Duration = Duration::from_secs(300);

/// What is just being brought to a PC, or why it could not be.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    /// `update`, `node`, `git` or `claude`.
    what: String,
    done: u64,
    total: u64,
    error: Option<String>,
}

pub struct Care {
    hub: Arc<Hub>,
    steps: Mutex<HashMap<Fingerprint, Step>>,
    /// PCs that have all we could give them.
    ready: Mutex<HashSet<Fingerprint>>,
    /// Not before this time, after a failure.
    later: Mutex<HashMap<Fingerprint, Instant>>,
    tools: Mutex<Option<(Instant, Arc<Vec<Tool>>)>>,
    look: fn(&Home) -> Result<Vec<Tool>>,
}

fn number(version: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// Whether this is a version from before ours.
pub fn older(version: &str) -> bool {
    number(version).is_some_and(|v| Some(v) < number(env!("CARGO_PKG_VERSION")))
}

/// The program that a silent PC should run: ours, the one with the window.
fn program() -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    Ok(Some(me.with_file_name("UltraSync.exe")).filter(|p| p.exists()).unwrap_or(me))
}

impl Care {
    pub fn new(hub: Arc<Hub>, look: fn(&Home) -> Result<Vec<Tool>>) -> Arc<Self> {
        Arc::new(Self { hub, steps: Default::default(), ready: Default::default(), later: Default::default(), tools: Default::default(), look })
    }

    pub fn step(&self, who: Fingerprint) -> Option<Step> {
        self.steps.lock().unwrap().get(&who).cloned()
    }

    /// Whether work may go there now. A PC that people use looks after itself.
    pub fn ready(&self, who: Fingerprint) -> bool {
        self.known(who).is_none_or(|s| !s.silent) || self.ready.lock().unwrap().contains(&who)
    }

    fn known(&self, who: Fingerprint) -> Option<Stats> {
        self.hub.links.stats(who).or_else(|| self.hub.links.last_seen(who))
    }

    /// Never returns.
    pub async fn run(self: Arc<Self>) {
        let mut before = SystemTime::now();
        let mut wake = Some(Instant::now());
        loop {
            sleep(EVERY).await;
            // A jump of the clock means that this PC was asleep.
            let now = SystemTime::now();
            if now.duration_since(std::mem::replace(&mut before, now)).is_ok_and(|d| d > EVERY * 4) {
                wake = Some(Instant::now());
                self.hub.links.retry_now();
            }
            if wake.is_some_and(|w| w.elapsed() > WAKE) {
                wake = None;
            }
            for peer in self.hub.home.peers().unwrap_or_default() {
                let Some(s) = self.known(peer.fingerprint).filter(|s| s.silent) else { continue };
                if let Err(e) = self.one(&peer, &s, wake.is_some()).await {
                    eprintln!("{}: {e:#}", peer.name);
                    // Work that waits for it should rather fail with a clear reason.
                    self.ready.lock().unwrap().insert(peer.fingerprint);
                    self.later.lock().unwrap().insert(peer.fingerprint, Instant::now() + PAUSE);
                    let mut steps = self.steps.lock().unwrap();
                    let step = steps.entry(peer.fingerprint).or_insert(Step { what: "update".into(), done: 0, total: 0, error: None });
                    step.error = Some(format!("{e:#}"));
                }
            }
        }
    }

    async fn one(&self, peer: &Peer, s: &Stats, wake: bool) -> Result<()> {
        let who = peer.fingerprint;
        // After an update that worked, there is nothing to wait for.
        let settled = !older(&s.app_version) && self.step(who).is_none_or(|s| s.error.is_none());
        let paused = !settled && self.later.lock().unwrap().get(&who).is_some_and(|t| *t > Instant::now());
        if !self.hub.links.online(who) {
            self.ready.lock().unwrap().remove(&who);
            if wake && self.hub.home.config()?.wake {
                power::wake(&self.hub.home, &self.hub.links, who).await?;
                self.hub.links.retry_now();
            }
            // With another version of the protocol there is no link, but a new
            // version still gets through, and then there is one.
            let refused = self.hub.links.error(who).is_some_and(|e| e.contains("protocol "));
            if refused && older(&s.app_version) && !paused {
                self.update(peer).await?;
            }
            return Ok(());
        }
        if paused || self.ready.lock().unwrap().contains(&who) && !self.changed(s) {
            return Ok(());
        }
        self.look_after(peer, s).await
    }

    /// Whether something here is newer than there. Quick, because it only
    /// compares with what was found the last time.
    fn changed(&self, s: &Stats) -> bool {
        let tools = self.tools.lock().unwrap();
        let Some((since, tools)) = tools.as_ref() else { return true };
        older(&s.app_version) || since.elapsed() > LOOK_AGAIN || tools.iter().any(|t| !s.tools.contains(&t.key))
    }

    /// Brings one PC what it lacks.
    async fn look_after(&self, peer: &Peer, s: &Stats) -> Result<()> {
        let who = peer.fingerprint;
        if older(&s.app_version) {
            let there = timeout(Duration::from_secs(20), task::there(Way::Links(&self.hub.links), peer)).await??;
            // It would interrupt them. The next look comes soon.
            if there.iter().any(|t| matches!(t.state, TaskState::Running | TaskState::Queued)) {
                self.ready.lock().unwrap().insert(who);
                return Ok(());
            }
            return self.update(peer).await;
        }
        let mine = self.mine().await?;
        for tool in mine.iter().filter(|t| !s.tools.contains(&t.key)) {
            let what = tool.key.split('-').next().unwrap_or_default().to_string();
            println!("{}: bringing {}", peer.name, tool.key);
            let step = |done| Step { what: what.clone(), done, total: tool.bytes, error: None };
            self.steps.lock().unwrap().insert(who, step(0));
            tools::send(Way::Links(&self.hub.links), peer, tool, |done| drop(self.steps.lock().unwrap().insert(who, step(done)))).await?;
        }
        self.steps.lock().unwrap().remove(&who);
        self.ready.lock().unwrap().insert(who);
        Ok(())
    }

    async fn mine(&self) -> Result<Arc<Vec<Tool>>> {
        if let Some((since, tools)) = self.tools.lock().unwrap().as_ref() {
            if since.elapsed() < LOOK_AGAIN {
                return Ok(tools.clone());
            }
        }
        let (home, look) = (self.hub.home.clone(), self.look);
        let tools = Arc::new(tokio::task::spawn_blocking(move || look(&home)).await??);
        *self.tools.lock().unwrap() = Some((Instant::now(), tools.clone()));
        Ok(tools)
    }

    /// Sends our own version. The other PC checks our signature, tries it, and
    /// goes back by itself if it cannot reach us with it.
    async fn update(&self, peer: &Peer) -> Result<()> {
        let who = peer.fingerprint;
        println!("{}: bringing version {}", peer.name, env!("CARGO_PKG_VERSION"));
        let home = self.hub.home.clone();
        let (file, signed) = tokio::task::spawn_blocking(move || {
            let path = program()?;
            let file = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let signed = sign::sign(&home.identity()?, env!("CARGO_PKG_VERSION"), &file)?;
            anyhow::Ok((file, signed))
        })
        .await??;
        let total = file.len() as u64;
        let kind = OpenKind::Update { signed, bytes: total };
        let online = self.hub.links.online(who);
        let (mut s, _) = if online { self.hub.links.open(peer, kind).await? } else { client::open(&self.hub.home, peer, kind).await? };
        let mut done = 0;
        for part in file.chunks(1 << 20) {
            self.steps.lock().unwrap().insert(who, Step { what: "update".into(), done, total, error: None });
            timeout(Duration::from_secs(12), s.write_all(part)).await.context("the transfer stalled")??;
            done += part.len() as u64;
        }
        s.flush().await?;
        match timeout(Duration::from_secs(60), frame::read::<Reply>(&mut s)).await.context("the other PC went silent")?? {
            Reply::Ok => {}
            Reply::Error(e) => bail!(e),
            _ => bail!("unexpected reply"),
        }
        // It starts again now. If it went back to the old version, asking again
        // at once would only repeat that.
        self.later.lock().unwrap().insert(who, Instant::now() + PAUSE);
        self.steps.lock().unwrap().remove(&who);
        Ok(())
    }

    /// Gives a silent PC the login for Claude Code, or takes it away.
    pub async fn login(&self, peer: &Peer, token: &str) -> Result<()> {
        let token: String = token.split_whitespace().collect();
        ensure!(token.is_empty() || token.starts_with("sk-ant-") && token.len() > 40 && token.is_ascii(), "TOKEN_WRONG");
        self.hub.links.open(peer, OpenKind::Token { token }).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::Tasks;
    use std::{fs, path::Path};
    use usync_agent::Act;
    use usync_core::{secret, Config};
    use usync_jobs::apart;
    use usync_net::pipe::{self, Listener};

    async fn pc(dir: &Path, name: &str, change: impl FnOnce(&mut Config)) -> (Arc<Hub>, Peer) {
        let home = Home::open(Some(dir.join(name))).unwrap();
        home.change_config(|c| {
            (c.name, c.helper) = (name.into(), true);
            change(c);
        })
        .unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = Peer { name: name.into(), fingerprint: home.identity().unwrap().fingerprint(), addr: l.local_addr().unwrap().to_string() };
        let hub = Hub::new(home).unwrap();
        hub.start().unwrap();
        let h = hub.clone();
        tokio::spawn(async move { h.serve(l).await.unwrap() });
        (hub, peer)
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        let begin = Instant::now();
        while !f() {
            assert!(begin.elapsed() < Duration::from_secs(40), "waited too long: {what}");
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Two small programs instead of the real ones, which are large.
    fn few(home: &Home) -> Result<Vec<Tool>> {
        let programs = home.path().join("programs");
        ["node", "git"].into_iter().map(|n| Tool::read(n, &programs.join(n), None, None)).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_silent_pc_gets_what_it_needs() {
        let d = tempfile::tempdir().unwrap();
        let name = |part: &str| format!("UltraSync.test.{}.{part}", std::process::id());
        let (work, manage, all) = (name("work"), name("manage"), d.path().join("tools"));
        let worker = Home::open(Some(d.path().join("worker"))).unwrap();
        worker.change_config(|c| c.tools = Some(all.clone())).unwrap();
        let w = work.clone();
        tokio::spawn(async move { apart::serve(worker, &w, None).await.unwrap() });
        // Stands in for the manager, which would need administrator rights.
        let mut l = Listener::new(&manage, None).unwrap();
        let (tx, mut acts) = tokio::sync::mpsc::channel(9);
        tokio::spawn(async move {
            loop {
                let mut s = l.accept().await.unwrap();
                let act = pipe::first::<Act>(&mut s, None).await.unwrap();
                let mut file = vec![];
                if let Act::Update { bytes, .. } = &act {
                    frame::write(&mut s, &Reply::Ok).await.unwrap();
                    frame::copy(&mut s, &mut file, *bytes).await.unwrap();
                }
                frame::write(&mut s, &Reply::Ok).await.unwrap();
                tx.send((act, file)).await.unwrap();
            }
        });
        let (a, pa) = pc(d.path(), "A", |_| {}).await;
        let t = all.clone();
        let (b, pb) = pc(d.path(), "B", |c| (c.tools, c.worker, c.manager) = (Some(t), Some(work), Some(manage))).await;
        for (path, text) in [("node/node.exe", "1"), ("node/node_modules/npm/x.js", "2"), ("git/cmd/git.exe", "3")] {
            let p = a.home.path().join("programs").join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        a.home.save_peer(pb.clone()).unwrap();
        b.home.save_peer(pa).unwrap();
        until("the link", || a.links.stats(pb.fingerprint).is_some()).await;

        let care = Care::new(a.clone(), few);
        assert!(!care.ready(pb.fingerprint), "it is silent and has nothing yet");
        let project = d.path().join("project");
        fs::create_dir(&project).unwrap();
        let work = Tasks::new(a.clone(), care.clone(), crate::ahead::Ahead::new(a.clone(), care.clone(), || false));
        work.start(&pb, &project, "where node").unwrap();
        let state = || serde_json::to_value(work.views()).unwrap()[0]["state"].as_str().unwrap().to_string();
        sleep(Duration::from_secs(2)).await;
        assert_eq!(state(), "waiting", "first it needs the programs");
        care.look_after(&pb, &a.links.stats(pb.fingerprint).unwrap()).await.unwrap();
        assert!(care.ready(pb.fingerprint) && care.step(pb.fingerprint).is_none());
        until("the work", || state() == "done").await;
        until("the list of programs", || a.links.stats(pb.fingerprint).is_some_and(|s| s.tools.len() == 2)).await;
        assert!(!care.changed(&a.links.stats(pb.fingerprint).unwrap()));

        // A new version of a program replaces the old one, which nobody uses.
        fs::write(a.home.path().join("programs/node/node.exe"), "new").unwrap();
        *care.tools.lock().unwrap() = None;
        care.look_after(&pb, &a.links.stats(pb.fingerprint).unwrap()).await.unwrap();
        let node: Vec<_> = tools::ready(&all).into_iter().filter(|k| k.starts_with("node-")).collect();
        assert_eq!(node.len(), 1);
        assert_eq!(fs::read_to_string(all.join(&node[0]).join("node.exe")).unwrap(), "new");
        assert_eq!(fs::read_to_string(all.join(&node[0]).join("node_modules/npm/x.js")).unwrap(), "2");

        // Its commands find these programs first.
        struct Text(Vec<u8>);
        impl usync_jobs::run::Screen for Text {
            fn output(&mut self, b: &[u8]) -> Result<()> {
                self.0.extend(b);
                Ok(())
            }
            fn note(&mut self, _: usync_jobs::run::Note) {}
        }
        let mut out = Text(vec![]);
        let sent = usync_jobs::run::prepare(&project, "where node", &[], false).await.unwrap();
        usync_jobs::run::remote(Way::Links(&a.links), &pb, &sent, &mut out).await.unwrap();
        // Windows may write a folder in a short way, like `RUNNER~1`.
        let first = fs::canonicalize(String::from_utf8_lossy(&out.0).lines().next().unwrap()).unwrap();
        assert!(first.starts_with(fs::canonicalize(all.join(&node[0])).unwrap()), "{first:?}");

        // The login is kept there encrypted, and the other PC knows only that it is there.
        let token = format!("sk-ant-oat01-{}", "x".repeat(60));
        assert!(care.login(&pb, "password").await.unwrap_err().to_string().contains("TOKEN_WRONG"));
        care.login(&pb, &format!("  {}\n{}  ", &token[..30], &token[30..])).await.unwrap();
        assert_eq!(secret::load(&b.home.token_file()).unwrap().unwrap(), token);
        care.login(&pb, "").await.unwrap();
        assert!(!b.home.token_file().exists());

        // Sleep and a new version go to the part with administrator rights, with our signature.
        a.links.open(&pb, OpenKind::Power(usync_core::protocol::Power::Sleep)).await.unwrap();
        assert!(matches!(acts.recv().await.unwrap().0, Act::Power(usync_core::protocol::Power::Sleep)));
        care.update(&pb).await.unwrap();
        let (Act::Update { signed, bytes }, file) = acts.recv().await.unwrap() else { panic!("no update") };
        assert_eq!((bytes, sign::signer(&signed, &file).unwrap()), (file.len() as u64, a.home.identity().unwrap().fingerprint()));
        assert_eq!(signed.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(older("0.0.9") && !older(env!("CARGO_PKG_VERSION")) && !older("999.0.0") && !older("nonsense"));
    }
}
