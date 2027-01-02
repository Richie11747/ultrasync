//! Lets the other PC do checks such as `tsc --noEmit` ahead: as soon as something
//! in a project changes, it runs the checks that are used there. Whoever asks for
//! one then gets the answer at once, or from the PC that is done first.
//!
//! An answer of the other PC counts only after both said the same twice, and is
//! compared again from time to time. In doubt, this PC decides, as it always did.
//!
//! All tests are one of these checks too, but only a success of the other PC counts.
use crate::{
    care::Care,
    checks::{self, Kind},
    packages,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::AbortHandle, time::sleep};
use usync_agent::Hub;
use usync_core::{
    clock,
    config::{read_json, write_json},
    game,
    protocol::Step,
    Fingerprint, Peer,
};
use usync_jobs::run::{self, Ended, Look, Note, Screen};
use usync_net::client::Way;

/// Changes come in bursts, so a project has to stay the same for this long.
const EVERY: Duration = Duration::from_secs(2);
/// A project in which nobody asked for a check for this long is left alone.
const ACTIVE: u64 = 2 * 3600 * 1000;
/// What someone has asked for is kept for this long, even if nothing is done ahead.
const LEFT: Duration = Duration::from_secs(600);
/// So many times both PCs have to say the same.
const PROOFS: u32 = 2;
/// After so many differences the check stays here.
const DOUBTS: u32 = 3;
/// So many answers are given without comparing.
const UNSEEN: u32 = 10;
/// Checks that are remembered.
const MAX: usize = 100;
/// More output than this is not from a check that anyone reads.
const MAX_OUTPUT: usize = 1 << 20;
/// Another command there needs a moment to end.
const BUSY: Duration = Duration::from_millis(500);
/// Enough for another command to begin after we have left.
const AWAY: Duration = Duration::from_secs(5);
/// Fewer files with tests, or quicker ones, are not worth giving a half of them away.
const MANY: u32 = 6;
const LONG: u64 = 6000;
/// Sending files, starting, and bringing an answer back.
const WAY: u64 = 1200;
/// Whoever wants to stop working waits for the other PC at most this long.
const STOPPING: Duration = Duration::from_secs(15);
/// So much of an output is told without being asked for.
const TOLD: usize = 3000;
/// Exit code for: the packages of this project are not there yet.
const NO_PACKAGES: i32 = 97;

/// What one PC said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Said {
    pub code: i32,
    pub output: String,
    /// Milliseconds.
    pub ms: u64,
}

/// What is known about one check in one project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    dir: PathBuf,
    line: String,
    kind: Kind,
    /// The program that does it, see [`checks::tool`].
    tool: String,
    /// Files with tests.
    files: u32,
    /// It has run there and changed no files.
    clean: bool,
    /// It found nothing the last time, or nobody knows yet that it finds something now.
    fine: bool,
    /// So many times in a row both PCs said the same, and so many times not.
    same: u32,
    different: u32,
    /// Answers of the other PC since both were compared.
    unseen: u32,
    /// Milliseconds that it takes here and there.
    here: u64,
    there: u64,
    /// When someone asked for it the last time.
    used: u64,
    /// How often it was asked for, and how often the other PC had it ready or
    /// was done first.
    asked: u32,
    ready: u32,
    first: u32,
    /// Milliseconds that nobody had to wait.
    saved: u64,
}

/// Where a check runs now.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Where {
    /// Only what this PC says counts.
    Here,
    /// On both, and the first one counts.
    Both,
    /// Only there, because this PC has no power to spare, or would need longer.
    There,
    /// One half of the tests here, the other one there.
    Halves,
}

impl Known {
    fn trusted(&self) -> bool {
        self.same >= PROOFS && self.different < DOUBTS && self.unseen < UNSEEN
    }

    /// `strained` means that this PC runs on battery, has a game to run or too much to do.
    fn way(&self, strained: bool) -> Where {
        match self.trusted() {
            false => Where::Here,
            // Waiting much longer is worse than a warm laptop.
            true if strained && self.there <= self.here * 3 => Where::There,
            true => Where::Both,
        }
    }

    /// How to get the result of tests soonest, if the other PC needs `left` milliseconds
    /// more for all of them, and how long to wait for it at most.
    fn quickest(&self, left: Option<u64>) -> (Where, Option<u64>) {
        let halves = self.files >= MANY && self.here >= LONG;
        // One half never takes only half as long.
        let alone = if halves { self.here.max(self.there) * 7 / 10 } else { self.here };
        match left {
            Some(left) if left + WAY / 2 < alone => (Where::There, Some(left + self.here / 2)),
            _ if halves => (Where::Halves, None),
            _ => (Where::Here, None),
        }
    }

    /// Whether this answer of the other PC may be given to someone.
    fn counts(&self, said: &Said) -> bool {
        self.trusted() && (self.kind != Kind::Tests || said.code == 0)
    }

    /// Both PCs have looked at the same files.
    fn compare(&mut self, here: &Said, there: &Said) {
        self.unseen = 0;
        self.files = checks::files(&here.output);
        let same = match self.kind {
            Kind::Tests => {
                let counts = checks::counts(&here.output);
                !counts.is_empty() && counts == checks::counts(&there.output)
            }
            _ => checks::essence(&here.output) == checks::essence(&there.output),
        };
        if here.code == there.code && same {
            self.same += 1;
            // Someone who has been right for long may be wrong once.
            if self.same >= PROOFS * 5 {
                self.different = 0;
            }
        } else {
            self.same = 0;
            self.different += 1;
        }
    }
}

/// The answer to someone who wants to run a check.
#[derive(Debug, Serialize, Deserialize)]
pub struct Answer {
    /// What the files were like, to be given back with the result.
    pub key: String,
    pub run: Where,
    /// The other PC is already done.
    pub said: Option<Said>,
    /// Milliseconds after which it is better not to wait any longer.
    pub patience: Option<u64>,
}

impl Answer {
    fn new(key: String, run: Where) -> Self {
        Self { key, run, said: None, patience: None }
    }
}

type Outcome = Option<Result<Said, String>>;

/// One check on the other PC, which may still run.
struct Attempt {
    result: watch::Receiver<Outcome>,
    /// When it will probably be done, if it has begun.
    due: Option<Instant>,
}

impl Attempt {
    /// Whether it has a result, or somebody still works on one.
    fn counts(&self) -> bool {
        self.result.borrow().is_some() || self.result.has_changed().is_ok()
    }
}

/// A command that the other PC should run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Want {
    pub line: String,
    pub kind: Kind,
}

struct Waiting {
    want: Want,
    out: watch::Sender<Outcome>,
}

#[derive(Default)]
struct Project {
    look: Look,
    key: String,
    /// The same at the last two looks.
    calm: bool,
    attempts: HashMap<String, Attempt>,
    queue: Vec<Waiting>,
    /// Takes what is in the queue to the other PC, which can do only one thing at a
    /// time in a project, but in several steps.
    runner: Option<AbortHandle>,
    /// Grows when a runner is ended. It may go on for a moment, and must not take what
    /// belongs to the next one.
    turn: u64,
    /// When somebody has asked for something here.
    touched: Option<Instant>,
    /// Somebody needs the other PC for this project, so nothing begins ahead until then.
    away: Option<Instant>,
    /// The list of packages that is being installed there. This takes minutes, so it
    /// goes on when files change, and nobody waits for it.
    installing: Option<String>,
    /// Lists of packages that could not be installed there.
    broken: Option<String>,
    /// One of the commands changes files, and it is not known yet which one.
    alone: bool,
    /// Both PCs have run the tests of these files together, so nobody needs them again.
    halved: bool,
}

impl Project {
    /// Ends what runs there, except an installation that is still needed. The other PC
    /// does that as soon as we leave.
    fn stop(&mut self) {
        if self.installing.is_none() || self.installing != packages::mark(&self.look) {
            self.end();
        }
        self.queue.clear();
        self.attempts.retain(|_, a| a.result.borrow().is_some());
    }

    fn end(&mut self) {
        if let Some(r) = self.runner.take() {
            r.abort();
        }
        self.turn += 1;
        self.installing = None;
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.end();
    }
}

/// What someone needs to know who wants to run all checks of a project.
#[derive(Debug, Serialize, Deserialize)]
pub struct Plan {
    pub key: String,
    /// Name of the PC that can help now.
    pub helper: Option<String>,
    /// It is still installing the packages of this project.
    pub installing: bool,
    /// Someone plays here, so the other PC should do whatever it can.
    #[serde(default)]
    pub playing: bool,
    pub units: Vec<Unit>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Unit {
    pub line: String,
    pub kind: Kind,
    /// Milliseconds here and there, or 0.
    pub here: u64,
    pub there: u64,
    /// An answer of the other PC counts.
    pub trusted: bool,
    /// The other PC is already done.
    pub said: Option<Said>,
}

/// Whether we have made this line ourselves, see [`checks::half`].
fn is_half(line: &str) -> bool {
    line.contains("--shard=")
}

pub struct Ahead {
    hub: Arc<Hub>,
    care: Arc<Care>,
    known: Mutex<Vec<Known>>,
    projects: Mutex<HashMap<PathBuf, Project>>,
    looking: Mutex<()>,
    battery: fn() -> bool,
}

/// Collects what a command says.
#[derive(Default)]
struct Listener {
    output: Vec<u8>,
}

impl Screen for Listener {
    fn output(&mut self, b: &[u8]) -> Result<()> {
        ensure!(self.output.len() + b.len() <= MAX_OUTPUT, "too much output");
        self.output.extend_from_slice(b);
        Ok(())
    }

    fn note(&mut self, _: Note) {}

    fn keeps_files(&self) -> bool {
        false
    }
}

/// Several checks that run there as steps of one command. The first step only looks
/// whether the packages are there.
struct Batch<'a> {
    ahead: &'a Ahead,
    dir: &'a Path,
    turn: u64,
    waiting: Vec<Option<Waiting>>,
    /// Answers of those that may have changed files, until that is known.
    held: Vec<(Waiting, Said)>,
    /// Those that have never changed any, so their answers went out at once.
    given: Vec<Waiting>,
    changed: u32,
    codes: Vec<i32>,
}

impl Screen for Batch<'_> {
    fn output(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn note(&mut self, n: Note) {
        match n {
            Note::Received(n) => self.changed = n,
            Note::Steps(codes) => self.codes = codes.to_vec(),
            _ => {}
        }
    }

    fn step(&mut self, e: Ended) -> Result<()> {
        if let Some(w) = e.step.checked_sub(1).and_then(|i| self.waiting.get_mut(i)?.take()) {
            // The first line of the output tells where the project is on that PC.
            let text = String::from_utf8_lossy(&e.output);
            match text.split_once('\n').filter(|_| e.whole) {
                None => _ = w.out.send(Some(Err("too much output, or none".into()))),
                Some((place, output)) => {
                    let said = Said { code: e.code, output: checks::moved(output, place.trim(), &self.dir.to_string_lossy()), ms: e.ms };
                    if w.want.kind == Kind::Other {
                        let _ = w.out.send(Some(Ok(said)));
                    } else if self.ahead.change(self.dir, &w.want.line, |k| {
                        k.fine |= said.code == 0;
                        k.clean
                    }) {
                        let _ = w.out.send(Some(Ok(said)));
                        self.given.push(w);
                    } else {
                        self.held.push((w, said));
                    }
                }
            }
        }
        Ok(())
    }

    fn keeps_files(&self) -> bool {
        false
    }
}

impl Ahead {
    pub fn new(hub: Arc<Hub>, care: Arc<Care>, battery: fn() -> bool) -> Arc<Self> {
        let known = read_json(&hub.home.path().join("checks.json")).unwrap_or_else(|e| {
            // Only experience, which comes back by itself.
            eprintln!("{e:#}");
            None
        });
        Arc::new(Self { hub, care, known: Mutex::new(known.unwrap_or_default()), projects: Default::default(), looking: Default::default(), battery })
    }

    fn save(&self) {
        let known = self.known.lock().unwrap().clone();
        if let Err(e) = write_json(&self.hub.home.path().join("checks.json"), &known) {
            eprintln!("{e:#}");
        }
    }

    /// What people see: checks that were used, the last one first.
    pub fn views(&self) -> Vec<Known> {
        let mut all = self.known.lock().unwrap().clone();
        all.sort_by_key(|k| std::cmp::Reverse(k.used));
        all
    }

    /// Starts from the beginning with everything.
    pub fn forget(&self) {
        self.known.lock().unwrap().clear();
        self.projects.lock().unwrap().clear();
        self.save();
    }

    fn change<T>(&self, dir: &Path, line: &str, f: impl FnOnce(&mut Known) -> T) -> T {
        if is_half(line) {
            // Nobody asks for it by itself, and all of the tests have proven themselves.
            return f(&mut Known { clean: true, ..Default::default() });
        }
        let mut known = self.known.lock().unwrap();
        let i = known.iter().position(|k| k.dir == dir && k.line == line).unwrap_or_else(|| {
            if known.len() >= MAX {
                known.sort_by_key(|k| std::cmp::Reverse(k.used));
                known.truncate(MAX - 1);
            }
            known.push(Known { dir: dir.into(), line: line.into(), ..Default::default() });
            known.len() - 1
        });
        f(&mut known[i])
    }

    /// The PC that can help now.
    fn helper(&self) -> Option<Peer> {
        let can = |who: Fingerprint| self.hub.links.stats(who).is_some_and(|s| s.helper) && self.care.ready(who);
        self.hub.home.peers().ok()?.into_iter().find(|p| can(p.fingerprint))
    }

    /// Whether this PC would rather not do it.
    fn strained(&self, peer: &Peer) -> bool {
        let (here, there) = (self.hub.links.system(), self.hub.links.stats(peer.fingerprint).map(|s| s.system));
        (self.battery)() || game::playing() || here.zip(there).is_some_and(|(here, there)| run::overloaded(&here, &there).is_some())
    }

    /// Looks what the project is like now. Blocking.
    fn look(&self, dir: &Path) -> Result<String> {
        // One that began earlier must not end later and bring old files back.
        let _one = self.looking.lock().unwrap();
        let before = self.projects.lock().unwrap().entry(dir.into()).or_default().look.clone();
        let now = before.again(dir)?;
        let key = now.key();
        let mut projects = self.projects.lock().unwrap();
        let p = projects.entry(dir.into()).or_default();
        p.calm = p.key == key;
        (p.look, p.key) = (now, key.clone());
        if !p.calm {
            // Nobody wants to know any more what they were like before.
            p.stop();
            p.attempts.clear();
            p.halved = false;
        }
        Ok(key)
    }

    async fn look_now(self: &Arc<Self>, dir: &Path) -> Result<String> {
        let (me, d) = (self.clone(), dir.to_path_buf());
        tokio::task::spawn_blocking(move || me.look(&d)).await?
    }

    fn with<T>(&self, dir: &Path, f: impl FnOnce(&mut Project) -> T) -> T {
        f(self.projects.lock().unwrap().entry(dir.into()).or_default())
    }

    /// The same for a runner, but only while it is not ended.
    fn mine<T>(&self, dir: &Path, turn: u64, f: impl FnOnce(&mut Project) -> T) -> Option<T> {
        self.projects.lock().unwrap().get_mut(dir).filter(|p| p.turn == turn).map(f)
    }

    /// Someone asks for this check, so it is worth doing it ahead.
    fn used(&self, dir: &Path, line: &str, kind: Kind) -> Known {
        let tool = checks::tool(dir, line).unwrap_or_default();
        // The same program with other words does not have to prove itself from the start,
        // but is compared soon.
        let proven = !tool.is_empty() && self.known.lock().unwrap().iter().any(|k| k.dir == dir && k.tool == tool && k.kind == kind && k.clean && k.trusted());
        self.change(dir, line, |k| {
            if k.asked == 0 && proven {
                (k.same, k.unseen, k.clean) = (PROOFS, UNSEEN - PROOFS, true);
            }
            (k.kind, k.tool) = (kind, tool);
            k.used = clock::now_ms();
            k.asked += 1;
            k.clone()
        })
    }

    /// What people ask for in this project after this check, in their order, and then
    /// the rest. Whoever changes a file and checks it at once leaves no time to do
    /// anything ahead, but the next check is known while this one runs.
    fn followers(&self, dir: &Path, line: &str) -> Vec<Want> {
        let before = self.known.lock().unwrap().iter().find(|k| k.dir == dir && k.line == line).map_or(0, |k| k.used);
        let now = clock::now_ms();
        let known = self.views().into_iter().filter(|k| k.dir == dir && k.line != line && k.used + ACTIVE > now && k.different < DOUBTS);
        let (mut after, rest): (Vec<Known>, Vec<Known>) = known.partition(|k| k.used > before);
        after.reverse();
        after.into_iter().chain(rest).map(|k| Want { line: k.line, kind: k.kind }).collect()
    }

    /// Someone wants to run this check now.
    pub async fn ask(self: &Arc<Self>, dir: &Path, line: &str) -> Result<Answer> {
        let key = self.look_now(dir).await?;
        let others = self.followers(dir, line);
        let known = self.used(dir, line, checks::kind_of_line(dir, line).unwrap_or_default());
        let peer = self.helper().filter(|_| known.different < DOUBTS);
        let Some(peer) = peer else { return Ok(Answer::new(key, Where::Here)) };
        let ready = self.result(dir, line);
        if let Some(r) = &ready {
            let said = r.as_ref().ok().filter(|s| known.counts(s)).cloned();
            // Something failed there, and only this PC can say what it means.
            let run = if said.is_none() { Where::Here } else { Where::There };
            self.told(dir, line, said.as_ref());
            return Ok(Answer { said, ..Answer::new(key, run) });
        }
        // Then the other PC has no time for minutes.
        let (installing, due) = self.with(dir, |p| (p.installing.is_some(), p.attempts.get(line).and_then(|a| a.due)));
        let mut patience = None;
        let run = match known.way(self.strained(&peer)) {
            _ if installing => Where::Here,
            // Whoever loses is ended at once, and tests may have something to tidy up. So
            // only one PC runs them, or each of them a half.
            Where::Both if known.kind == Kind::Tests => {
                let left = due.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64);
                let (way, most) = known.quickest(left);
                patience = most;
                way
            }
            way => way,
        };
        let mine = Want { line: line.into(), kind: known.kind };
        if run == Where::Halves {
            let half = checks::half_of_line(line, 2);
            self.with(dir, |p| {
                if p.key == key {
                    p.stop();
                    p.halved = true;
                }
            });
            self.want(&peer, dir, &key, vec![Want { line: half, kind: Kind::Tests }]);
        } else {
            self.want(&peer, dir, &key, std::iter::once(mine).chain(others).collect());
        }
        Ok(Answer { patience, ..Answer::new(key, run) })
    }

    /// Someone gets this answer, so it is no news any more.
    fn told(&self, dir: &Path, line: &str, said: Option<&Said>) {
        if let Some(s) = said {
            self.change(dir, line, |k| k.fine = s.code == 0);
        }
    }

    /// What was fine before and is wrong now, for someone who wants to stop working in
    /// this folder. Everything is told only once.
    pub async fn news(self: &Arc<Self>, folder: &Path) -> Result<Option<String>> {
        let known: Vec<Known> = self.views().into_iter().filter(|k| k.used + ACTIVE > clock::now_ms()).collect();
        let small = |d: &Path| d.to_string_lossy().to_lowercase();
        let Some(dir) = folder.ancestors().find_map(|a| known.iter().find(|k| small(&k.dir) == small(a))).map(|k| k.dir.clone()) else { return Ok(None) };
        let Some(peer) = self.helper() else { return Ok(None) };
        // The same program with other words mostly says the same again.
        let mut mine: Vec<Known> = vec![];
        for k in known {
            if k.dir == dir && k.fine && k.kind != Kind::Other && k.trusted() && !mine.iter().any(|m| m.tool == k.tool) {
                mine.push(k);
            }
        }
        if mine.is_empty() {
            return Ok(None);
        }
        let end = Instant::now() + STOPPING;
        let key = self.look_now(&dir).await?;
        self.want(&peer, &dir, &key, mine.iter().map(|k| Want { line: k.line.clone(), kind: k.kind }).collect());
        let mut news = vec![];
        for k in mine {
            let Ok(Ok(said)) = tokio::time::timeout_at(end.into(), self.wait(&dir, &k.line, &key)).await else { continue };
            if said.code == 0 {
                continue;
            }
            self.told(&dir, &k.line, Some(&said));
            let text = crate::plain(&said.output);
            let from = text.char_indices().rev().nth(TOLD).map_or(0, |(i, _)| i);
            let maybe = if k.kind == Kind::Tests { " That PC is slower, so run it here before you change anything." } else { "" };
            news.push(format!("`{}` was fine before and ends with {} now.{maybe}\n{}", k.line, said.code, text[from..].trim()));
        }
        self.save();
        Ok((!news.is_empty()).then(|| news.join("\n\n")))
    }

    /// The end of a check there, if it has ended.
    fn result(&self, dir: &Path, line: &str) -> Outcome {
        self.projects.lock().unwrap().get(dir)?.attempts.get(line)?.result.borrow().clone()
    }

    /// Someone wants to run all of these now.
    pub async fn plan(self: &Arc<Self>, dir: &Path, lines: Vec<String>) -> Result<Plan> {
        let key = self.look_now(dir).await?;
        let helper = self.helper();
        let unit = |line: String| {
            let Some(kind) = checks::kind_of_line(dir, &line) else {
                return Unit { line, kind: Kind::Other, here: 0, there: 0, trusted: false, said: None };
            };
            let k = self.used(dir, &line, kind);
            let said = self.result(dir, &line).and_then(|r| r.ok()).filter(|s| helper.is_some() && k.counts(s));
            self.told(dir, &line, said.as_ref());
            Unit { line, kind, here: k.here, there: k.there, trusted: k.trusted(), said }
        };
        let units = lines.into_iter().map(unit).collect();
        let installing = self.with(dir, |p| {
            p.touched = Some(Instant::now());
            p.installing.is_some()
        });
        Ok(Plan { installing, playing: game::playing(), key, helper: helper.map(|p| p.name), units })
    }

    /// Lets the other PC run these at once, before anything it does ahead.
    pub fn now(self: &Arc<Self>, dir: &Path, key: &str, wants: Vec<Want>) -> Result<()> {
        let peer = self.helper().context("HELPER_OFF")?;
        self.with(dir, |p| {
            ensure!(p.key == key, "the files have changed");
            p.touched = Some(Instant::now());
            // What runs there already goes on, if that is all.
            if !wants.iter().all(|w| p.attempts.get(&w.line).is_some_and(Attempt::counts)) {
                p.stop();
            }
            Ok(())
        })?;
        self.want(&peer, dir, key, wants);
        Ok(())
    }

    /// Somebody wants to run something else in this project there, which can do only one
    /// thing at a time. Returns true if it still installs packages, which nobody would
    /// want to be half done.
    pub fn leave(&self, dir: &Path) -> bool {
        let same = |d: &Path| d.to_string_lossy().to_lowercase() == dir.to_string_lossy().to_lowercase();
        let mut projects = self.projects.lock().unwrap();
        let Some((_, p)) = projects.iter_mut().find(|(d, _)| same(d)) else { return false };
        p.stop();
        p.away = Some(Instant::now() + AWAY);
        p.installing.is_some()
    }

    /// What the other PC says about these files, as soon as it is done.
    async fn wait(&self, dir: &Path, line: &str, key: &str) -> Result<Said> {
        let mut result = {
            let projects = self.projects.lock().unwrap();
            let attempt = projects.get(dir).filter(|p| p.key == key).and_then(|p| p.attempts.get(line));
            attempt.context("nobody runs this")?.result.clone()
        };
        let r = result.wait_for(|r| r.is_some()).await.context("the files have changed")?.clone();
        r.context("no result")?.map_err(|e| anyhow::anyhow!(e))
    }

    /// The same for someone who takes it for the result.
    pub async fn answer(&self, dir: &Path, line: &str, key: &str) -> Result<Said> {
        let said = self.wait(dir, line, key).await?;
        let looks = checks::kind_of_line(dir, line) == Some(Kind::Looks);
        ensure!(said.code == 0 || looks, "it failed there, which may only mean that the PC is slower or has no passwords");
        self.told(dir, line, Some(&said));
        Ok(said)
    }

    /// Someone got an answer. `here` is what this PC said, if it was done, and
    /// `waited` how long it took in all. A `rough` time was measured while this PC did
    /// other things too.
    #[allow(clippy::too_many_arguments)]
    pub fn done(self: &Arc<Self>, dir: PathBuf, line: String, key: String, here: Option<Said>, waited: u64, ready: bool, rough: bool) {
        let Some(here) = here else {
            self.change(&dir, &line, |k| {
                k.unseen += 1;
                k.saved += k.here.saturating_sub(waited);
                if ready { k.ready += 1 } else { k.first += 1 }
                game::took(k.there);
            });
            return self.save();
        };
        self.change(&dir, &line, |k| {
            k.fine = here.code == 0;
            if !rough || k.here == 0 {
                k.here = here.ms;
            }
        });
        self.save();
        let me = self.clone();
        // The other PC has nothing better to do, so let it finish.
        tokio::spawn(async move {
            let Ok(there) = me.wait(&dir, &line, &key).await else { return };
            me.change(&dir, &line, |k| {
                k.there = there.ms;
                k.compare(&here, &there);
            });
            me.save();
        });
    }

    /// Runs checks there, except those that have already run with these files.
    fn want(self: &Arc<Self>, peer: &Peer, dir: &Path, key: &str, wants: Vec<Want>) {
        self.with(dir, |p| {
            if p.key != key {
                return;
            }
            for want in wants {
                if p.halved && want.kind == Kind::Tests && !is_half(&want.line) {
                    continue;
                }
                if !p.attempts.get(&want.line).is_some_and(Attempt::counts) {
                    let (out, result) = watch::channel(None);
                    p.attempts.insert(want.line.clone(), Attempt { result, due: None });
                    p.queue.push(Waiting { want, out });
                }
            }
            if p.runner.is_none() && !p.queue.is_empty() {
                let (me, peer, dir, turn) = (self.clone(), peer.clone(), dir.to_path_buf(), p.turn);
                p.runner = Some(tokio::spawn(async move { me.work(&peer, &dir, turn).await }).abort_handle());
            }
        });
    }

    /// Empties the queue of a project.
    async fn work(&self, peer: &Peer, dir: &Path, turn: u64) {
        loop {
            let next = self.mine(dir, turn, |p| {
                // What is quick goes first, and the rest in its order.
                p.queue.sort_by_key(|w| w.want.kind);
                let n = if p.alone { p.queue.len().min(1) } else { p.queue.len() };
                if n == 0 {
                    (p.runner, p.alone) = (None, false);
                }
                (p.look.clone(), p.queue.drain(..n).collect::<Vec<_>>())
            });
            let Some((look, waiting)) = next.filter(|(_, w)| !w.is_empty()) else { return };
            self.expect(dir, turn, &waiting);
            self.batch(peer, dir, turn, &look, waiting).await;
        }
    }

    /// Remembers when these will probably be done, as far as that is known.
    fn expect(&self, dir: &Path, turn: u64, waiting: &[Waiting]) {
        let times = |line: &str| self.known.lock().unwrap().iter().find(|k| k.dir == dir && k.line == line).map_or(0, |k| k.there);
        let begin = Instant::now() + Duration::from_millis(WAY);
        let (mut looks, mut after, mut due) = (0, 0, vec![]);
        for w in waiting {
            let ms = times(&w.want.line);
            if ms == 0 {
                // Nobody knows how long the ones after it have to wait.
                break;
            }
            // Those that only look run at the same time, and everything else after them.
            let end = if w.want.kind == Kind::Looks {
                looks = looks.max(ms);
                ms
            } else {
                after += ms;
                looks + after
            };
            due.push((w.want.line.clone(), begin + Duration::from_millis(end)));
        }
        self.mine(dir, turn, |p| {
            for (line, at) in due {
                if let Some(a) = p.attempts.get_mut(&line) {
                    a.due = Some(at);
                }
            }
        });
    }

    async fn batch(&self, peer: &Peer, dir: &Path, turn: u64, look: &Look, waiting: Vec<Waiting>) {
        // It may change files, and then nobody can tell whether others did too.
        let other = waiting.iter().any(|w| w.want.kind == Kind::Other);
        let mut b = Batch { ahead: self, dir, turn, given: vec![], waiting: waiting.into_iter().map(Some).collect(), held: vec![], changed: 0, codes: vec![] };
        let r = self.there(peer, look, &mut b).await;
        if let Err(e) = &r {
            println!("check ahead: {e:#}");
        }
        let why = r.err().map_or("no result".into(), |e| format!("{e:#}"));
        // Those without an answer, and those whose answer cannot be trusted now.
        let failed = b.waiting.into_iter().flatten().collect::<Vec<_>>();
        let complete = failed.is_empty() && !b.codes.is_empty();
        failed.into_iter().for_each(|w| _ = w.out.send(Some(Err(why.clone()))));
        if complete && (b.changed == 0 || other) {
            for (w, said) in b.held {
                self.change(dir, &w.want.line, |k| k.clean |= b.changed == 0);
                let _ = w.out.send(Some(Ok(said)));
            }
        } else if b.held.len() + b.given.len() > 1 && b.changed > 0 {
            // One after another, to see which one it was. Even one that has never changed
            // anything may do so now, and what it has said no longer counts.
            let all: Vec<_> = b.held.into_iter().map(|(w, _)| w).chain(b.given).collect();
            for w in &all {
                self.change(dir, &w.want.line, |k| k.clean = false);
                let _ = w.out.send(None);
            }
            self.mine(dir, turn, |p| {
                p.alone = true;
                p.queue.extend(all);
            });
        } else if let (Some(w), true) = (b.given.first(), b.changed > 0) {
            self.change(dir, &w.want.line, |k| (k.clean, k.different) = (false, DOUBTS));
            let _ = w.out.send(Some(Err("it changes files".into())));
        } else {
            for (w, _) in b.held {
                // Whoever changes files does more than look, and nobody would get them.
                if b.changed > 0 {
                    self.change(dir, &w.want.line, |k| k.different = DOUBTS);
                }
                let _ = w.out.send(Some(Err(if b.changed > 0 { "it changes files".into() } else { why.clone() })));
            }
        }
        self.save();
    }

    async fn there(&self, peer: &Peer, look: &Look, b: &mut Batch<'_>) -> Result<()> {
        let mark = packages::mark(look).context("no list of packages")?;
        let broken = || self.with(b.dir, |p| p.broken.clone()) == Some(mark.clone());
        ensure!(!broken(), "its packages cannot be installed there");
        let mut steps = vec![Step { line: format!("if not exist {mark} exit {NO_PACKAGES}"), needed: true, together: false }];
        steps.extend(b.waiting.iter().flatten().map(|w| Step {
            // Tests then do not wait for someone to press a key, and write no snapshots.
            line: format!("{}cd & {}", if w.want.kind == Kind::Looks { "" } else { "set CI=true&& " }, w.want.line),
            needed: false,
            together: w.want.kind == Kind::Looks,
        }));
        let secrets = self.hub.home.config()?.may_send_secrets(b.dir);
        let checks = look.sent(b.dir, "checks", secrets).stepping(steps);
        self.patiently(peer, &checks, b).await?;
        if b.codes.first() == Some(&NO_PACKAGES) {
            println!("installing packages of {} on {}", b.dir.display(), peer.name);
            let mut said = Listener::default();
            self.mine(b.dir, b.turn, |p| p.installing = Some(mark.clone()));
            // This takes minutes, so whoever waits does it alone.
            b.waiting.drain(..).flatten().for_each(|w| _ = w.out.send(Some(Err("the packages of this project are just being installed there".into()))));
            let ended = self.patiently(peer, &look.sent(b.dir, &packages::install(look, &mark), secrets), &mut said).await;
            self.mine(b.dir, b.turn, |p| p.installing = None);
            let failed = ended?;
            if failed != 0 {
                self.with(b.dir, |p| p.broken = Some(mark));
                anyhow::bail!("installing packages ended with {failed}: {}", String::from_utf8_lossy(&said.output).trim());
            }
            // From now on they can be done ahead.
            self.mine(b.dir, b.turn, |p| p.attempts.retain(|_, a| !matches!(*a.result.borrow(), Some(Err(_)))));
            (b.codes, b.changed) = (vec![], 0);
        }
        Ok(())
    }

    /// What we have just ended there may still hold the project for a moment.
    async fn patiently(&self, peer: &Peer, sent: &run::Sent, screen: &mut impl Screen) -> Result<i32> {
        let mut tries = 0;
        loop {
            let r = run::remote(Way::Links(&self.hub.links), peer, sent, screen).await;
            tries += 1;
            if tries > 20 || !r.as_ref().is_err_and(|e| format!("{e:#}").contains("PROJECT_BUSY")) {
                return r;
            }
            sleep(BUSY).await;
        }
    }

    /// Keeps the answers for active projects ready. Never returns.
    pub async fn run(self: Arc<Self>) {
        let mut pause = EVERY;
        loop {
            sleep(pause).await;
            let begin = Instant::now();
            let now = clock::now_ms();
            // The last one that was asked for goes first.
            let known: Vec<Known> = self.views().into_iter().filter(|k| k.used + ACTIVE > now && k.different < DOUBTS).collect();
            self.projects.lock().unwrap().retain(|dir, p| p.runner.is_some() || p.touched.is_some_and(|t| t.elapsed() < LEFT) || known.iter().any(|k| k.dir == *dir));
            let Some(peer) = self.helper() else { continue };
            let mut dirs: Vec<PathBuf> = vec![];
            for k in &known {
                if !dirs.contains(&k.dir) {
                    dirs.push(k.dir.clone());
                }
            }
            for dir in dirs {
                let (me, d) = (self.clone(), dir.clone());
                let Ok(Ok(key)) = tokio::task::spawn_blocking(move || me.look(&d)).await else { continue };
                if self.projects.lock().unwrap().get(&dir).is_some_and(|p| p.calm && p.away.is_none_or(|a| a < Instant::now())) {
                    let want = |k: &Known| Want { line: k.line.clone(), kind: k.kind };
                    self.want(&peer, &dir, &key, known.iter().filter(|k| k.dir == dir).map(want).collect());
                }
            }
            // Looking may cost at most a twentieth of one processor.
            pause = EVERY.max(begin.elapsed() * 20);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(code: i32, output: &str) -> Said {
        Said { code, output: output.into(), ms: 1000 }
    }

    #[test]
    fn an_answer_counts_only_after_it_was_right_twice() {
        let mut k = Known { here: 10_000, there: 15_000, ..Default::default() };
        assert_eq!(k.way(true), Where::Here);
        k.compare(&said(0, "ok in 2 s"), &said(0, "ok in 5 s"));
        assert_eq!(k.way(true), Where::Here);
        k.compare(&said(2, "a.ts: error"), &said(2, "a.ts: error"));
        assert_eq!((k.way(false), k.way(true)), (Where::Both, Where::There));
        // Much slower there: then rather a warm laptop.
        k.there = 31_000;
        assert_eq!(k.way(true), Where::Both);
        // After some answers nobody has checked, this PC looks for itself.
        k.unseen = UNSEEN;
        assert_eq!(k.way(true), Where::Here);
        k.compare(&said(0, ""), &said(0, ""));
        assert_eq!(k.way(false), Where::Both);
        // One difference, and it starts from the beginning.
        k.compare(&said(2, "a.ts: error"), &said(0, ""));
        assert_eq!((k.same, k.way(false)), (0, Where::Here));
    }

    #[test]
    fn failed_tests_of_the_other_pc_do_not_count() {
        let out = |n: u32| said(0, &format!("a.test.ts {n} ms\n Test Files  2 passed (2)\n      Tests  {n} passed ({n})\n"));
        let mut k = Known { kind: Kind::Tests, here: 20_000, there: 25_000, ..Default::default() };
        k.compare(&said(0, "nothing"), &said(0, "nothing"));
        assert_eq!((k.same, k.different), (0, 1), "without numbers there is nothing to compare");
        k.compare(&out(5), &Said { output: format!("another line\n{}", out(5).output), ..out(5) });
        k.compare(&out(5), &out(5));
        assert!(k.trusted() && k.counts(&out(5)) && !k.counts(&Said { code: 1, ..out(5) }));
        k.compare(&out(5), &out(4));
        assert!(!k.trusted());
    }

    #[test]
    fn tests_run_where_they_are_done_first() {
        let k = Known { kind: Kind::Tests, files: 42, here: 20_000, there: 26_000, ..Default::default() };
        assert_eq!(k.quickest(None).0, Where::Halves);
        assert_eq!(k.quickest(Some(25_000)).0, Where::Halves);
        assert_eq!(k.quickest(Some(3000)), (Where::There, Some(13_000)));
        // Too few to share.
        let k = Known { files: 2, ..k };
        assert_eq!((k.quickest(None).0, k.quickest(Some(21_000)).0, k.quickest(Some(17_000)).0), (Where::Here, Where::Here, Where::There));
    }

    #[test]
    fn whoever_is_often_wrong_is_not_asked_again() {
        let mut k = Known::default();
        for _ in 0..DOUBTS {
            k.compare(&said(0, "a"), &said(0, "b"));
        }
        for _ in 0..PROOFS {
            k.compare(&said(0, "a"), &said(0, "a"));
        }
        assert!(!k.trusted());
    }
}
