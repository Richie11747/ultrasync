//! Projects that the other PC looks after by itself. When nobody has changed one
//! for a while, it goes through its long checks there: tests, a build, whatever
//! was chosen. And it keeps a copy of the project with its whole git history.
//!
//! A check runs as a task of the other PC, so this one may be closed meanwhile.
//! Any other work goes first, and then the check begins again later.
use crate::{checks, packages, tasks::{Looked, Tasks}};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::time::sleep;
use usync_agent::Hub;
use usync_core::{
    clock,
    config::{read_json, write_json},
    lang::t,
    paths,
    protocol::{Mode, Step},
    Peer,
};
use usync_jobs::{run::Look, secret, shift::Request, snapshot, task};

const FAST: bool = cfg!(debug_assertions);
/// Nobody has changed anything for this long, so the work is probably over.
const CALM: Duration = if FAST { Duration::from_secs(2) } else { Duration::from_secs(600) };
/// Between two looks whether something has changed.
const EVERY: Duration = if FAST { Duration::from_millis(500) } else { Duration::from_secs(30) };
/// After a failure that is not the fault of the project, and between two copies.
const HOUR: Duration = if FAST { Duration::from_secs(3) } else { Duration::from_secs(3600) };
/// Lines of output that are kept of each step.
const TAIL: usize = 200;
const MAX_STEPS: usize = 12;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    line: String,
    on: bool,
}

/// How one step has ended.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Done {
    line: String,
    /// `None` if it did not run, because one before it failed.
    code: Option<i32>,
    output: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Checked {
    /// What the files were like, see `Sent::key`.
    key: String,
    at: u64,
    steps: Vec<Done>,
    /// Files that stayed here, because they look like passwords.
    left_out: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Running {
    id: String,
    lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backed {
    key: String,
    /// When the last change was written.
    at: u64,
    left_out: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Project {
    dir: PathBuf,
    steps: Vec<Choice>,
    /// Whether it is checked without being asked.
    auto: bool,
    running: Option<Running>,
    checked: Option<Checked>,
    /// Why there is no newer result.
    error: Option<String>,
    backup: bool,
    /// Name of the file with the copy.
    file: String,
    backed: Option<Backed>,
    backup_error: Option<String>,
}

/// What is known only as long as the program runs.
struct Now {
    look: Look,
    key: String,
    since: Instant,
    not_before: Option<Instant>,
    /// Someone wants the check at once.
    asked: bool,
    backup_tried: Option<Instant>,
}

pub struct Review {
    hub: Arc<Hub>,
    tasks: Arc<Tasks>,
    list: Mutex<Vec<Project>>,
    now: Mutex<HashMap<PathBuf, Now>>,
    /// Someone has just changed what should be done, so look without a pause.
    soon: AtomicBool,
}

/// The folder with copies of projects. The other PC gets it as a shared one.
fn backups() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("USYNC_BACKUPS") {
        return Ok(p.into());
    }
    Ok(paths::profile().context("no profile")?.join("UltraSync backup"))
}

/// Puts a finished file in place of an old one, which stays whole until then, also
/// when the disk is full.
fn replace(new: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(new, to).is_err() {
        // It is on another disk. Files with this ending are never shared.
        let tmp = to.with_extension("tmp");
        let done = std::fs::copy(new, &tmp).and_then(|_| std::fs::rename(&tmp, to));
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done?;
        std::fs::remove_file(new)?;
    }
    Ok(())
}

fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b)
}

/// Files with passwords usually are in `.gitignore`, so they are not even among
/// those that could be sent. A build may still need them.
fn private(dir: &Path, look: &Look) -> Vec<String> {
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().is_file());
    let mut names: Vec<String> = names.filter_map(|e| e.file_name().into_string().ok()).filter(|n| secret(n) && look.hash(n).is_none()).collect();
    names.sort();
    names
}

/// Whether a step may have failed only because the other PC is slower.
fn slow(d: &Done) -> bool {
    let late = |l: &String| {
        let l = l.to_lowercase();
        ["timed out in", "timeout of", "exceeded timeout", "test timeout"].iter().any(|w| l.contains(w))
    };
    d.code.is_some_and(|c| c != 0) && d.output.iter().any(late)
}

/// Takes the output apart, one piece for each step.
fn done(lines: &[String], names: &[String], codes: &[i32]) -> Vec<Done> {
    let mut parts: Vec<Vec<String>> = vec![];
    for l in lines {
        if *l == task::heading(parts.len(), names.len()) {
            parts.push(vec![]);
        } else if let Some(p) = parts.last_mut() {
            p.push(l.clone());
        }
    }
    let one = |(i, line): (usize, &String)| {
        let mut output = parts.get(i).cloned().unwrap_or_default();
        while output.last().is_some_and(|l| l.is_empty()) {
            output.pop();
        }
        output.drain(..output.len().saturating_sub(TAIL));
        Done { line: line.clone(), code: codes.get(i).copied(), output }
    };
    names.iter().enumerate().map(one).collect()
}

impl Review {
    pub fn new(hub: Arc<Hub>, tasks: Arc<Tasks>) -> Arc<Self> {
        let list = read_json(&hub.home.path().join("review.json")).unwrap_or_else(|e| {
            eprintln!("{e:#}");
            None
        });
        Arc::new(Self { hub, tasks, list: Mutex::new(list.unwrap_or_default()), now: Default::default(), soon: Default::default() })
    }

    /// Changes one project and saves all of them.
    fn change<T>(&self, dir: &Path, f: impl FnOnce(&mut Project) -> T) -> Result<T> {
        let (out, all) = {
            let mut list = self.list.lock().unwrap();
            let p = list.iter_mut().find(|p| same(&p.dir, dir)).context("GONE: this project is not looked after")?;
            (f(p), list.clone())
        };
        write_json(&self.hub.home.path().join("review.json"), &all)?;
        Ok(out)
    }

    fn all(&self) -> Vec<Project> {
        self.list.lock().unwrap().clone()
    }

    pub fn add(&self, dir: &Path) -> Result<()> {
        ensure!(dir.is_absolute() && dir.is_dir(), "FOLDER_GONE: {} is not a folder", dir.display());
        let git = snapshot::root(dir).is_ok();
        let steps: Vec<Choice> = checks::offered(dir).into_iter().map(|line| Choice { line, on: true }).collect();
        ensure!(git || !steps.is_empty(), "NOT_PROJECT: there is neither git nor package.json in this folder");
        let all = {
            let mut list = self.list.lock().unwrap();
            ensure!(!list.iter().any(|p| same(&p.dir, dir)), "ALREADY_ADDED: this project is already here");
            let base = dir.file_name().context("NOT_PROJECT: this is a whole disk")?.to_string_lossy().into_owned();
            // Also by a project of the same name that is no longer here, but its copy is.
            let folder = backups()?;
            let left = |f: &str| folder.join(f).exists() && !snapshot::is_copy_of(dir, &folder.join(f));
            let taken = |f: &str| list.iter().any(|p| p.file.eq_ignore_ascii_case(f)) || left(f);
            let file = (1..).map(|i| if i == 1 { format!("{base}.bundle") } else { format!("{base}-{i}.bundle") }).find(|f| !taken(f)).context("no name")?;
            let new = Project { dir: dir.into(), auto: !steps.is_empty(), steps, running: None, checked: None, error: None, backup: git, file, backed: None, backup_error: None };
            list.push(new);
            list.clone()
        };
        write_json(&self.hub.home.path().join("review.json"), &all)?;
        self.soon.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Tries at once what was refused in this folder, because something was allowed or changed.
    pub fn again(&self, dir: &Path) {
        for (_, n) in self.now.lock().unwrap().iter_mut().filter(|(d, _)| d.starts_with(dir) || dir.starts_with(d)) {
            (n.not_before, n.backup_tried) = (None, None);
        }
        self.soon.store(true, Ordering::Relaxed);
    }

    /// Copies that are already on the other PC stay there.
    pub fn remove(&self, dir: &Path) -> Result<()> {
        if let Some(r) = self.change(dir, |p| p.running.take())? {
            self.tasks.stop(&r.id)?;
        }
        let all = {
            let mut list = self.list.lock().unwrap();
            list.retain(|p| !same(&p.dir, dir));
            list.clone()
        };
        write_json(&self.hub.home.path().join("review.json"), &all)
    }

    pub fn set(&self, dir: &Path, auto: bool, backup: bool, steps: Vec<Choice>) -> Result<()> {
        ensure!(steps.len() <= MAX_STEPS, "TOO_MANY: too many steps");
        let steps: Vec<Choice> = steps.into_iter().map(|s| Choice { line: s.line.trim().into(), on: s.on }).filter(|s| !s.line.is_empty()).collect();
        ensure!(steps.iter().all(|s| !s.line.contains(['\n', '\r'])), "NO_COMMAND");
        self.change(dir, |p| {
            if p.steps != steps {
                // The last result was of something else.
                p.checked = None;
                p.error = None;
            }
            (p.steps, p.auto, p.backup) = (steps, auto, backup);
            p.backup_error = None;
        })?;
        self.again(dir);
        Ok(())
    }

    /// What is chosen for a project, if it is looked after.
    pub fn chosen(&self, dir: &Path) -> Option<Vec<String>> {
        let p = self.all().into_iter().find(|p| same(&p.dir, dir))?;
        Some(p.steps.into_iter().filter(|s| s.on).map(|s| s.line).collect())
    }

    /// Checks a project at once.
    pub async fn check(self: &Arc<Self>, dir: &Path) -> Result<()> {
        ensure!(self.helper().is_some(), "HELPER_OFF: no other PC works for this one");
        let (me, d) = (self.clone(), dir.to_path_buf());
        tokio::task::spawn_blocking(move || me.look(&d)).await??;
        self.now.lock().unwrap().get_mut(dir).context("GONE: this project is not looked after")?.asked = true;
        self.begin(dir)
    }

    /// What people see. The output comes only when they ask for it.
    pub fn views(&self) -> Vec<Value> {
        let now = self.now.lock().unwrap();
        let folder = backups().ok();
        let shared = self.hub.folders.views().into_iter().find(|f| folder.as_ref().is_some_and(|b| same(&f.folder.path, b)));
        let view = |p: Project| {
            let n = now.get(&p.dir);
            let steps = |c: &Checked| c.steps.iter().map(|s| json!({ "line": s.line, "code": s.code, "slow": slow(s) })).collect::<Vec<_>>();
            let checked = p.checked.as_ref().map(|c| {
                json!({ "at": c.at, "steps": steps(c), "left_out": c.left_out, "old": n.is_some_and(|n| n.key != c.key) })
            });
            // It is over there once a session after the last change has ended.
            let there = |b: &Backed| shared.as_ref().is_some_and(|f| f.error.is_none() && f.problems.is_empty() && f.last.is_some_and(|l| l > b.at));
            json!({
                "dir": p.dir, "steps": p.steps, "auto": p.auto, "checked": checked, "error": p.error,
                "running": p.running.as_ref().map(|r| json!({ "handed": self.tasks.handed(&r.id) })),
                "backup": p.backup, "backed": p.backed.as_ref().map(|b| json!({ "at": b.at, "left_out": b.left_out, "there": there(b) })),
                "backup_error": p.backup_error,
            })
        };
        self.all().into_iter().map(view).collect()
    }

    /// The end of what one step has said.
    pub fn output(&self, dir: &Path, step: usize) -> Result<Vec<String>> {
        let p = self.all().into_iter().find(|p| same(&p.dir, dir)).context("GONE")?;
        Ok(p.checked.and_then(|c| c.steps.into_iter().nth(step)).context("GONE")?.output)
    }

    /// Lets Claude Code repair on the other PC what has failed. Only when asked:
    /// it uses up the limit of the user. Blocking.
    pub fn fix(&self, dir: &Path) -> Result<String> {
        let p = self.all().into_iter().find(|p| same(&p.dir, dir)).context("GONE")?;
        let c = p.checked.context("NO_COMMAND")?;
        let failed: Vec<&Done> = c.steps.iter().filter(|s| s.code.is_some_and(|c| c != 0)).collect();
        let first = failed.first().context("NO_COMMAND")?;
        let mut prompt = t(
            "These checks of the project have failed. Find the cause, repair it, and run them again to be sure. Repair the program, do not switch off or weaken the checks. If the cause is only on this PC, for example a file with passwords that is missing here on purpose, change nothing and explain it.",
            "Tieto kontroly projektu zlyhali. Nájdi príčinu, oprav ju a kontroly spusti znova, aby bolo isté, že prejdú. Oprav program, kontroly nevypínaj ani nezmierňuj. Ak je príčina iba na tomto počítači, napríklad tu zámerne chýba súbor s heslami, nič nemeň a vysvetli to.",
        )
        .to_string();
        for s in &failed {
            let output = s.output.join("\n").replace("```", "'''");
            prompt += &format!("\n\n`{}` ({} {})\n```\n{output}\n```", s.line, t("exit code", "návratový kód"), s.code.unwrap_or(1));
        }
        if failed.iter().any(|s| slow(s)) {
            prompt += "\n\n";
            prompt += t(
                "This PC is slower than mine, so a test may only have run out of time. Find that out first, and in that case change nothing.",
                "Tento počítač je pomalší než môj, takže testu mohol iba vypršať čas. Najprv to zisti a v takom prípade nič nemeň.",
            );
        }
        if !c.left_out.is_empty() {
            prompt += &format!("\n\n{}: {}", t("Files that are missing here on purpose", "Súbory, ktoré tu zámerne chýbajú"), c.left_out.join(", "));
        }
        let peer = self.helper().context("HELPER_OFF")?;
        let title = format!("{} {}", t("Repair", "Oprava:"), first.line);
        let request = Request { dir: p.dir, session: None, title, prompt, model: None, until: None, secrets: false };
        self.tasks.start_shift(&peer, request)
    }

    /// A PC that works for us. It may sleep now: a check wakes it up.
    fn helper(&self) -> Option<Peer> {
        let stats = |p: &Peer| self.hub.links.stats(p.fingerprint).or_else(|| self.hub.links.last_seen(p.fingerprint));
        self.hub.home.peers().ok()?.into_iter().find(|p| stats(p).is_some_and(|s| s.helper))
    }

    /// Looks what the project is like now. Blocking.
    fn look(&self, dir: &Path) -> Result<()> {
        let before = self.now.lock().unwrap().get(dir).map(|n| n.look.clone()).unwrap_or_default();
        let look = before.again(dir)?;
        let secrets = self.hub.home.config()?.may_send_secrets(dir);
        let key = look.sent(dir, "", secrets).key();
        let mut now = self.now.lock().unwrap();
        let new = || Now { look: Look::default(), key: String::new(), since: Instant::now(), not_before: None, asked: false, backup_tried: None };
        let n = now.entry(dir.into()).or_insert_with(new);
        n.look = look;
        if n.key != key {
            (n.key, n.since) = (key, Instant::now());
        }
        Ok(())
    }

    fn due(&self, p: &Project) -> bool {
        let now = self.now.lock().unwrap();
        let Some(n) = now.get(&p.dir).filter(|_| p.running.is_none() && p.steps.iter().any(|s| s.on)) else { return false };
        let checked = p.checked.as_ref().is_some_and(|c| c.key == n.key);
        n.asked || p.auto && !checked && n.since.elapsed() >= CALM && n.not_before.is_none_or(|t| t <= Instant::now())
    }

    /// Starts a check, if one is due.
    fn begin(&self, dir: &Path) -> Result<()> {
        let Some(p) = self.all().into_iter().find(|p| same(&p.dir, dir)).filter(|p| self.due(p)) else { return Ok(()) };
        let Some(peer) = self.helper() else { return Ok(()) };
        let mut lines: Vec<String> = p.steps.iter().filter(|s| s.on).map(|s| s.line.clone()).collect();
        // Tests then do not wait for someone to press a key.
        let mut steps: Vec<Step> = lines.iter().map(|l| Step { line: format!("set CI=true&& {l}"), needed: false, together: checks::kind_of_line(&p.dir, l) == Some(checks::Kind::Looks) }).collect();
        {
            let mut now = self.now.lock().unwrap();
            let n = now.get_mut(&p.dir).context("GONE")?;
            n.asked = false;
            // Without this, a refusal would come back every time.
            n.not_before = Some(Instant::now() + CALM);
            if let Some(mark) = packages::mark(&n.look) {
                let install = packages::install(&n.look, &mark);
                steps.insert(0, Step { line: format!("if not exist {mark} ({install})"), needed: true, together: false });
                lines.insert(0, "npm ci".into());
            }
        }
        let started = self.tasks.look(&peer, &p.dir, steps);
        self.change(&p.dir, |p| match started {
            Ok(id) => (p.running, p.error) = (Some(Running { id, lines }), None),
            Err(e) => p.error = Some(format!("{e:#}")),
        })
    }

    /// Takes the results that have come.
    fn collect(&self) -> Result<()> {
        for p in self.all() {
            let Some(r) = p.running else { continue };
            let end = match self.tasks.looked(&r.id) {
                Err(Some(())) => continue,
                Err(None) => None,
                Ok(l) => Some(l),
            };
            let missing = self.now.lock().unwrap().get(&p.dir).map(|n| private(&p.dir, &n.look)).unwrap_or_default();
            let again = self.change(&p.dir, |p| {
                p.running = None;
                match end {
                    Some(Looked { key: Some(key), codes, lines, mut left_out, error: None }) if !codes.is_empty() => {
                        left_out.extend(missing);
                        p.checked = Some(Checked { key, at: clock::now_ms(), steps: done(&lines, &r.lines, &codes), left_out });
                        p.error = None;
                        None
                    }
                    end => {
                        let e = end.and_then(|l| l.error).unwrap_or_default();
                        // The task is no longer there, because it was the least important one.
                        let away = ["TASK_GONE", "cancelled", "CANCELLED", "there is no task"].iter().any(|w| e.contains(w)) || e.is_empty();
                        p.error = Some(if away { "MADE_WAY".into() } else { e });
                        Some(if away { CALM } else { HOUR })
                    }
                }
            })?;
            if let (Some(pause), Some(n)) = (again, self.now.lock().unwrap().get_mut(&p.dir)) {
                n.not_before = Some(Instant::now() + pause);
            }
        }
        Ok(())
    }

    /// Writes a new copy of the project, if it has changed. Blocking.
    fn back_up(&self, p: &Project) -> Result<()> {
        let folder = backups()?;
        std::fs::create_dir_all(&folder)?;
        let secrets = self.hub.home.config()?.may_send_secrets(&snapshot::root(&p.dir)?);
        // Written elsewhere first, so that half a file never travels.
        let new = self.hub.home.path().join("new.bundle");
        let _ = std::fs::remove_file(&new);
        let to = folder.join(&p.file);
        let last = p.backed.as_ref().filter(|_| to.exists()).map(|b| b.key.as_str());
        let copy = snapshot::backup(&p.dir, &new, secrets, last)?;
        let mut at = p.backed.as_ref().map_or(0, |b| b.at);
        if new.exists() {
            replace(&new, &to).with_context(|| format!("writing {}", to.display()))?;
            at = clock::now_ms();
        }
        self.change(&p.dir, |p| {
            p.backed = Some(Backed { key: copy.key, at, left_out: copy.left_out });
            p.backup_error = None;
        })?;
        if !self.hub.folders.views().iter().any(|f| same(&f.folder.path, &folder)) {
            let peer = self.helper().or_else(|| self.hub.home.peers().ok()?.into_iter().next()).context("NOT_PAIRED")?;
            let name = format!("{} {}", t("Projects of", "Projekty z"), self.hub.home.config()?.name);
            self.hub.folders.add(&folder, &name, peer.fingerprint, Mode::Send)?;
        }
        Ok(())
    }

    /// Never returns.
    pub async fn run(self: Arc<Self>) {
        let mut next = Instant::now();
        loop {
            sleep(EVERY.min(Duration::from_secs(1))).await;
            if let Err(e) = self.collect() {
                eprintln!("checks: {e:#}");
            }
            if !self.soon.swap(false, Ordering::Relaxed) && Instant::now() < next {
                continue;
            }
            let mut looking = Duration::ZERO;
            for p in self.all() {
                let (me, project) = (self.clone(), p.clone());
                let work = move || {
                    let (first, begin) = (!me.now.lock().unwrap().contains_key(&project.dir), Instant::now());
                    me.look(&project.dir)?;
                    // The first look reads every file, the later ones only what has changed.
                    let took = if first { Duration::ZERO } else { begin.elapsed() };
                    if project.error.as_ref().is_some_and(|e| e.contains("FOLDER_GONE")) {
                        me.change(&project.dir, |p| p.error = None)?;
                    }
                    let old = |n: &Now| n.backup_tried.is_none_or(|t| t.elapsed() >= HOUR);
                    let due = project.backup && me.now.lock().unwrap().get_mut(&project.dir).filter(|n| old(n)).map(|n| n.backup_tried = Some(Instant::now())).is_some();
                    if due {
                        if let Err(e) = me.back_up(&project) {
                            me.change(&project.dir, |p| p.backup_error = Some(format!("{e:#}")))?;
                        }
                    }
                    me.begin(&project.dir)?;
                    Ok::<_, anyhow::Error>(took)
                };
                let r = tokio::task::spawn_blocking(work).await.map_err(Into::into).and_then(|r| r);
                match r {
                    Ok(took) => looking += took,
                    Err(e) => drop(self.change(&p.dir, |p| p.error = Some(format!("{e:#}")))),
                }
            }
            // Looking may cost at most a twentieth of one processor.
            next = Instant::now() + EVERY.max(looking * 20);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_that_are_not_mistakes_of_the_project_are_known() {
        let d = tempfile::tempdir().unwrap();
        for (name, text) in [(".gitignore", ".env*\n"), (".env.local", "x"), (".env.example", "x"), ("a.txt", "x")] {
            std::fs::write(d.path().join(name), text).unwrap();
        }
        let look = Look::default().again(d.path()).unwrap();
        assert_eq!(private(d.path(), &look), [".env.local"]);
        let step = |code, text: &str| Done { line: "npm test".into(), code: Some(code), output: vec![text.into()] };
        assert!(slow(&step(1, "Error: Test timed out in 30000ms.")) && slow(&step(1, "Test timeout of 30000ms exceeded.")));
        assert!(!slow(&step(0, "Test timed out in 30000ms.")) && !slow(&step(1, "expected 1 to be 2")));
    }

    #[test]
    fn output_is_taken_apart_by_steps() {
        let text = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
        let names: Vec<String> = ["npm ci", "npm test", "npm run build"].map(String::from).into();
        let lines = text("» Files\n\n» usync 1/3\ninstalled\n\n» usync 2/3\n» usync 2/3\nbad\n");
        let d = done(&lines, &names, &[0, 1]);
        assert_eq!(d.iter().map(|d| d.code).collect::<Vec<_>>(), [Some(0), Some(1), None]);
        assert_eq!((&d[0].output, &d[1].output, d[2].output.len()), (&text("installed"), &text("» usync 2/3\nbad"), 0));
        let many: Vec<String> = [task::heading(0, 1)].into_iter().chain((0..1000).map(|i| i.to_string())).collect();
        let d = done(&many, &names[..1], &[1]);
        assert_eq!((d[0].output.len(), d[0].output.last().unwrap().as_str()), (TAIL, "999"));
    }
}
