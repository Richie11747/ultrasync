//! Lets the other PC do checks such as `tsc --noEmit` ahead: as soon as something
//! in a project changes, it runs the checks that are used there. Whoever asks for
//! one then gets the answer at once, or from the PC that is done first.
//!
//! An answer of the other PC counts only after both said the same twice, and is
//! compared again from time to time. In doubt, this PC decides, as it always did.
use crate::{care::Care, checks};
use anyhow::{bail, ensure, Context, Result};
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
    Fingerprint, Peer,
};
use usync_jobs::run::{self, Look, Note, Screen};
use usync_net::client::Way;

/// Changes come in bursts, so a project has to stay the same for this long.
const EVERY: Duration = Duration::from_secs(2);
/// A project in which nobody asked for a check for this long is left alone.
const ACTIVE: u64 = 2 * 3600 * 1000;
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
    /// Only there, because this PC has no power to spare.
    There,
}

impl Known {
    fn trusted(&self) -> bool {
        self.same >= PROOFS && self.different < DOUBTS && self.unseen < UNSEEN
    }

    /// `strained` means that this PC runs on battery or has too much to do.
    fn way(&self, strained: bool) -> Where {
        match self.trusted() {
            false => Where::Here,
            // Waiting much longer is worse than a warm laptop.
            true if strained && self.there <= self.here * 3 => Where::There,
            true => Where::Both,
        }
    }

    /// Both PCs have looked at the same files.
    fn compare(&mut self, here: &Said, there: &Said) {
        self.unseen = 0;
        if here.code == there.code && checks::essence(&here.output) == checks::essence(&there.output) {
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
}

type Outcome = Option<Result<Said, String>>;

/// One check on the other PC, which may still run.
struct Attempt {
    key: String,
    result: watch::Receiver<Outcome>,
    task: AbortHandle,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        // The other PC ends the command when we leave.
        self.task.abort();
    }
}

#[derive(Default)]
struct Project {
    look: Look,
    key: String,
    /// The same at the last two looks.
    calm: bool,
    attempts: HashMap<String, Attempt>,
    /// Lists of packages that could not be installed there.
    broken: Option<String>,
    /// The other PC can do only one thing at a time in a project.
    turn: Arc<tokio::sync::Mutex<()>>,
}

pub struct Ahead {
    hub: Arc<Hub>,
    care: Arc<Care>,
    known: Mutex<Vec<Known>>,
    projects: Mutex<HashMap<PathBuf, Project>>,
    battery: fn() -> bool,
}

/// Collects what a command says.
#[derive(Default)]
struct Listener {
    output: Vec<u8>,
    changed: u32,
}

impl Screen for Listener {
    fn output(&mut self, b: &[u8]) -> Result<()> {
        ensure!(self.output.len() + b.len() <= MAX_OUTPUT, "too much output");
        self.output.extend_from_slice(b);
        Ok(())
    }

    fn note(&mut self, n: Note) {
        if let Note::Received(n) = n {
            self.changed = n;
        }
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
        Arc::new(Self { hub, care, known: Mutex::new(known.unwrap_or_default()), projects: Default::default(), battery })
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
        (self.battery)() || here.zip(there).is_some_and(|(here, there)| run::overloaded(&here, &there).is_some())
    }

    /// Looks what the project is like now. Blocking.
    fn look(&self, dir: &Path) -> Result<String> {
        let before = self.projects.lock().unwrap().entry(dir.into()).or_default().look.clone();
        let now = before.again(dir)?;
        let key = now.key();
        let mut projects = self.projects.lock().unwrap();
        let p = projects.entry(dir.into()).or_default();
        p.calm = p.key == key;
        if !p.calm {
            // Nobody wants to know any more what they were like before.
            p.attempts.retain(|_, a| a.key == key);
        }
        (p.look, p.key) = (now, key.clone());
        Ok(key)
    }

    /// Someone wants to run this check now.
    pub async fn ask(self: &Arc<Self>, dir: &Path, line: &str) -> Result<Answer> {
        let (me, d) = (self.clone(), dir.to_path_buf());
        let key = tokio::task::spawn_blocking(move || me.look(&d)).await??;
        let known = self.change(dir, line, |k| {
            k.used = clock::now_ms();
            k.asked += 1;
            k.clone()
        });
        let peer = self.helper().filter(|_| known.different < DOUBTS);
        let Some(peer) = peer else { return Ok(Answer { key, run: Where::Here, said: None }) };
        let result = self.attempt(&peer, dir, line, &key);
        let run = known.way(self.strained(&peer));
        let said = if known.trusted() { result.borrow().clone().and_then(|r| r.ok()) } else { None };
        Ok(Answer { key, run, said })
    }

    /// What the other PC says about these files, as soon as it is done.
    pub async fn wait(&self, dir: &Path, line: &str, key: &str) -> Result<Said> {
        let mut result = {
            let projects = self.projects.lock().unwrap();
            let attempt = projects.get(dir).and_then(|p| p.attempts.get(line)).filter(|a| a.key == key);
            attempt.context("nobody runs this")?.result.clone()
        };
        let r = result.wait_for(|r| r.is_some()).await.context("the files have changed")?.clone();
        r.context("no result")?.map_err(|e| anyhow::anyhow!(e))
    }

    /// Someone got an answer. `here` is what this PC said, if it was done, and
    /// `waited` how long it took in all.
    pub fn done(self: &Arc<Self>, dir: PathBuf, line: String, key: String, here: Option<Said>, waited: u64, ready: bool) {
        let Some(here) = here else {
            self.change(&dir, &line, |k| {
                k.unseen += 1;
                k.saved += k.here.saturating_sub(waited);
                if ready { k.ready += 1 } else { k.first += 1 }
            });
            return self.save();
        };
        self.change(&dir, &line, |k| k.here = here.ms);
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

    /// Runs a check there, unless it has already run with these files.
    fn attempt(self: &Arc<Self>, peer: &Peer, dir: &Path, line: &str, key: &str) -> watch::Receiver<Outcome> {
        let mut projects = self.projects.lock().unwrap();
        let p = projects.entry(dir.into()).or_default();
        if let Some(a) = p.attempts.get(line).filter(|a| a.key == key) {
            return a.result.clone();
        }
        let (tx, result) = watch::channel(None);
        let (me, peer, look, turn) = (self.clone(), peer.clone(), p.look.clone(), p.turn.clone());
        let (d, l) = (dir.to_path_buf(), line.to_string());
        let task = tokio::spawn(async move {
            let _turn = turn.lock().await;
            let r = me.there(&peer, &d, &l, &look).await;
            if let Err(e) = &r {
                println!("check ahead, {l}: {e:#}");
            }
            let _ = tx.send(Some(r.map_err(|e| format!("{e:#}"))));
        });
        p.attempts.insert(line.into(), Attempt { key: key.into(), result: result.clone(), task: task.abort_handle() });
        result
    }

    async fn there(&self, peer: &Peer, dir: &Path, line: &str, look: &Look) -> Result<Said> {
        let packages = look.hash("package-lock.json").context("no list of packages")?[..16].to_string();
        let broken = || self.projects.lock().unwrap().get(dir).and_then(|p| p.broken.clone()) == Some(packages.clone());
        ensure!(!broken(), "its packages cannot be installed there");
        let mark = format!("node_modules\\.usync-{packages}");
        // The first line of the output tells where the project is on that PC.
        let whole = format!("(if not exist {mark} exit {NO_PACKAGES}) & cd & {line}");
        let secrets = self.hub.home.config()?.may_send_secrets(dir);
        let run = |line: String| async move {
            let mut out = Listener::default();
            let begin = Instant::now();
            let code = run::remote(Way::Links(&self.hub.links), peer, &look.sent(dir, &line, secrets), &mut out).await?;
            anyhow::Ok((code, out, begin.elapsed().as_millis() as u64))
        };
        let (mut code, mut out, mut ms) = run(whole.clone()).await?;
        if code == NO_PACKAGES {
            println!("installing packages of {} on {}", dir.display(), peer.name);
            let (failed, said, _) = run(format!("npm ci --no-audit --no-fund --loglevel=error && type nul > {mark}")).await?;
            if failed != 0 {
                self.projects.lock().unwrap().entry(dir.into()).or_default().broken = Some(packages);
                bail!("installing packages ended with {failed}: {}", String::from_utf8_lossy(&said.output).trim());
            }
            (code, out, ms) = run(whole).await?;
        }
        // Whoever changes files does more than look, and nobody would get them.
        if out.changed > 0 {
            self.change(dir, line, |k| k.different = DOUBTS);
            self.save();
            bail!("it changes files");
        }
        let text = String::from_utf8_lossy(&out.output);
        let (place, output) = text.split_once('\n').context("no output")?;
        Ok(Said { code, output: checks::moved(output, place.trim(), &dir.to_string_lossy()), ms })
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
            self.projects.lock().unwrap().retain(|dir, _| known.iter().any(|k| k.dir == *dir));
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
                if self.projects.lock().unwrap().get(&dir).is_some_and(|p| p.calm) {
                    known.iter().filter(|k| k.dir == dir).for_each(|k| drop(self.attempt(&peer, &dir, &k.line, &key)));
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
