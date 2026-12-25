//! Commands on the other PC. A task belongs to that PC, so it goes on when this
//! one sleeps, restarts or closes UltraSync. Here we only remember it, follow
//! its output, and bring back the result as soon as the other PC is reachable.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};
use usync_agent::{power, Hub};
use usync_core::{
    clock,
    config::{read_json, write_json},
    lang::t,
    Fingerprint, Peer,
};
use usync_jobs::{
    run::{self, Note, Screen, Sent},
    task,
};
use usync_net::client::Way;
use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};

const MAX_LINES: usize = 2000;
const MAX_LINE: usize = 4000;
/// Finished tasks that stay in the list.
const HISTORY: usize = 20;
/// Commands offered to be run again.
const RECENT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Until the other PC is reachable.
    Waiting,
    Running,
    Done,
    Failed,
    Stopped,
}

/// What is on the disk until the task is over.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    id: String,
    peer: Fingerprint,
    dir: PathBuf,
    line: String,
    created: u64,
    /// The project as it was sent the last time.
    sent: Option<Sent>,
    /// The other PC has confirmed that it runs.
    started: bool,
    stopped: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct View {
    id: String,
    line: String,
    dir: PathBuf,
    state: State,
    /// Stopped here, and the other PC will learn it once it is on.
    stopping: bool,
    /// Exit code, once there is one.
    code: Option<i32>,
    error: Option<String>,
    created: u64,
    ended: Option<u64>,
    last: String,
}

struct Task {
    saved: Saved,
    view: View,
    lines: VecDeque<String>,
    changed: Arc<Notify>,
}

impl Task {
    fn add(&mut self, line: String) {
        if self.lines.len() >= MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }
}

pub struct Tasks {
    hub: Arc<Hub>,
    list: Mutex<Vec<Task>>,
}

enum End {
    Code(i32),
    Stopped,
}

impl State {
    fn open(self) -> bool {
        matches!(self, Self::Waiting | Self::Running)
    }
}

/// Programs on the other PC may write in the old code page of Windows.
fn decode(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.into();
    }
    let mut wide = vec![0u16; b.len()];
    // SAFETY: one byte becomes at most one unit, and the lengths are right.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

/// Removes colors and other terminal commands.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next() == Some('[') {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
        if out.len() > MAX_LINE {
            break;
        }
    }
    out
}

/// Splits output into lines. Progress displays end theirs with a lone `\r` and
/// write over it, while `\r\n` is an ordinary end.
#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    returned: bool,
    /// The last line given out is unfinished and will be replaced.
    replace: bool,
}

impl Lines {
    fn add(&mut self, part: &[u8], mut push: impl FnMut(&[u8], bool)) {
        for &b in part {
            if std::mem::take(&mut self.returned) && b != b'\n' && b != b'\r' && !self.line.is_empty() {
                push(&self.line, self.replace);
                self.line.clear();
                self.replace = true;
            }
            match b {
                b'\n' => {
                    // Nothing after a progress display: it just becomes final.
                    if !(self.replace && self.line.is_empty()) {
                        push(&self.line, self.replace);
                    }
                    self.line.clear();
                    self.replace = false;
                }
                b'\r' => self.returned = true,
                _ if self.line.len() < MAX_LINE * 2 => self.line.push(b),
                _ => {}
            }
        }
        // Show progress at once; a following `\n` only confirms it.
        if self.returned && !self.line.is_empty() {
            push(&self.line, self.replace);
            self.line.clear();
            self.replace = true;
        }
    }

    fn end(&self, mut push: impl FnMut(&[u8], bool)) {
        if !self.line.is_empty() {
            push(&self.line, self.replace);
        }
    }
}

/// Shows a running task in the list.
struct Output<'a> {
    tasks: &'a Tasks,
    id: &'a str,
    lines: Lines,
}

impl Screen for Output<'_> {
    fn output(&mut self, b: &[u8]) -> Result<()> {
        self.lines.add(b, |line, replace| self.tasks.push(self.id, line, replace));
        Ok(())
    }

    fn note(&mut self, n: Note) {
        let text = match n {
            Note::Sent { of, .. } => format!("{}: {of}", t("Files of the project", "Súbory projektu")),
            Note::Kept { file, other } => format!("{file}: {} {other}", t("changed here too, the other version is", "zmenený aj tu, druhá verzia je")),
            Note::Received(n) => format!("{}: {n}", t("Changed files that came back", "Zmenené súbory, ktoré sa vrátili")),
        };
        self.lines.end(|line, replace| self.tasks.push(self.id, line, replace));
        self.lines = Lines::default();
        self.tasks.with(self.id, |t| t.add(format!("» {text}")));
    }
}

impl Tasks {
    /// Continues with the tasks from the last time. Must be called inside the
    /// tokio runtime.
    pub fn new(hub: Arc<Hub>) -> Arc<Self> {
        let me = Arc::new(Self { hub, list: Default::default() });
        let mut old: Vec<Saved> = std::fs::read_dir(me.folder())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| read_json(&e.path()).inspect_err(|e| eprintln!("task: {e:#}")).ok()?)
            .collect();
        old.sort_by_key(|s| s.created);
        old.into_iter().for_each(|s| me.begin(s));
        me
    }

    fn folder(&self) -> PathBuf {
        self.hub.home.path().join("tasks")
    }

    fn file(&self, id: &str) -> PathBuf {
        self.folder().join(format!("{id}.json"))
    }

    pub fn start(self: &Arc<Self>, peer: &Peer, dir: &Path, line: &str) -> Result<String> {
        let line = line.trim();
        ensure!(!line.is_empty(), "NO_COMMAND");
        ensure!(dir.is_absolute() && dir.is_dir(), "FOLDER_GONE: {} is not a folder", dir.display());
        let same = |v: &View| v.state.open() && v.dir.as_os_str().eq_ignore_ascii_case(dir);
        ensure!(!self.views().iter().any(same), "PROJECT_BUSY");
        let mut id = [0; 8];
        getrandom::fill(&mut id).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let saved = Saved {
            id: id.clone(),
            peer: peer.fingerprint,
            dir: dir.into(),
            line: line.into(),
            created: clock::now_ms(),
            sent: None,
            started: false,
            stopped: false,
        };
        std::fs::create_dir_all(self.folder())?;
        write_json(&self.file(&id), &saved)?;
        self.hub.home.change_config(|c| {
            let new = (dir.to_path_buf(), line.to_string());
            c.recent.retain(|r| *r != new);
            c.recent.insert(0, new);
            c.recent.truncate(RECENT);
        })?;
        self.begin(saved);
        Ok(id)
    }

    fn begin(self: &Arc<Self>, saved: Saved) {
        let (id, changed) = (saved.id.clone(), Arc::new(Notify::new()));
        let view = View {
            id: id.clone(),
            line: saved.line.clone(),
            dir: saved.dir.clone(),
            state: State::Waiting,
            stopping: saved.stopped,
            code: None,
            error: None,
            created: saved.created,
            ended: None,
            last: String::new(),
        };
        {
            let mut list = self.list.lock().unwrap();
            list.retain(|t| t.saved.id != id);
            if let (true, Some(i)) = (list.len() >= HISTORY, list.iter().position(|t| !t.view.state.open())) {
                list.remove(i);
            }
            list.push(Task { saved, view, lines: VecDeque::new(), changed: changed.clone() });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let end = me.follow(&id, &changed).await;
            // A failure can leave the result on the other PC. The file stays
            // too then, and the user can try again.
            let keep = match &end {
                Ok(_) => false,
                Err(_) => me.saved(&id).and_then(|s| me.peer(s.peer)).is_ok() && me.is_there(&id).await.unwrap_or(true),
            };
            if !keep {
                let _ = std::fs::remove_file(me.file(&id));
            }
            me.with(&id, |t| {
                let v = &mut t.view;
                v.ended = Some(clock::now_ms());
                match end {
                    Ok(End::Code(code)) => (v.state, v.code) = (if code == 0 { State::Done } else { State::Failed }, Some(code)),
                    Ok(End::Stopped) => v.state = State::Stopped,
                    Err(e) => (v.state, v.error) = (State::Failed, Some(format!("{e:#}"))),
                }
            });
        });
    }

    fn saved(&self, id: &str) -> Result<Saved> {
        self.list.lock().unwrap().iter().find(|t| t.saved.id == id).map(|t| t.saved.clone()).context("the task was removed")
    }

    /// Changes what is on the disk.
    fn save(&self, id: &str, f: impl FnOnce(&mut Saved)) -> Result<()> {
        let mut saved = None;
        self.with(id, |t| {
            f(&mut t.saved);
            saved = Some(t.saved.clone());
        });
        write_json(&self.file(id), &saved.context("the task was removed")?)
    }

    fn peer(&self, who: Fingerprint) -> Result<Peer> {
        self.hub.home.peers()?.into_iter().find(|p| p.fingerprint == who).context("NOT_PAIRED: that PC was removed")
    }

    async fn is_there(&self, id: &str) -> Result<bool> {
        let peer = self.peer(self.saved(id)?.peer)?;
        let list = timeout(Duration::from_secs(20), task::there(Way::Links(&self.hub.links), &peer)).await??;
        Ok(list.iter().any(|t| t.id == id))
    }

    /// Takes a task to its end, over any number of lost connections.
    async fn follow(&self, id: &str, changed: &Notify) -> Result<End> {
        let way = Way::Links(&self.hub.links);
        let mut failed = 0;
        let mut woken = false;
        loop {
            let saved = self.saved(id)?;
            let peer = self.peer(saved.peer)?;
            if !self.hub.links.online(peer.fingerprint) {
                if saved.stopped && saved.sent.is_none() {
                    return Ok(End::Stopped);
                }
                self.with(id, |t| t.view.state = State::Waiting);
                // Only for new work: a result can wait until that PC is on.
                if !std::mem::replace(&mut woken, true) && saved.sent.is_none() {
                    let _ = power::wake(&self.hub.home, &self.hub.links, peer.fingerprint).await;
                }
                tokio::select! {
                    _ = sleep(Duration::from_millis(500)) => {}
                    _ = changed.notified() => {}
                }
                continue;
            }
            let Ok(there) = self.is_there(id).await else {
                sleep(Duration::from_secs(2)).await;
                continue;
            };
            if saved.stopped {
                if there {
                    task::cancel_there(way, &peer, id).await?;
                }
                return Ok(End::Stopped);
            }
            self.with(id, |t| {
                t.view.state = State::Running;
                // The output comes again from the start.
                t.lines.clear();
            });
            let since = Instant::now();
            let work = async {
                let mut out = Output { tasks: self, id, lines: Lines::default() };
                if !there {
                    ensure!(!saved.started, "TASK_GONE: the other PC no longer has this task");
                    let sent = run::prepare(&saved.dir, &saved.line, &[]).await?;
                    // Before it starts: the answer could get lost.
                    self.save(id, |s| s.sent = Some(sent.clone()))?;
                    run::start(way, &peer, &sent, id, &mut out).await?;
                    self.save(id, |s| s.started = true)?;
                }
                let sent = self.saved(id)?.sent.context("the task file is incomplete")?;
                let (code, confirmed) = task::fetch(way, &peer, id, &sent, &mut out).await?;
                out.lines.end(|line, replace| self.push(id, line, replace));
                if !confirmed {
                    let _ = task::cancel_there(way, &peer, id).await;
                }
                Ok(code)
            };
            let result = tokio::select! {
                r = work => r,
                _ = changed.notified() => continue,
            };
            let e = match result {
                Ok(code) => return Ok(End::Code(code)),
                Err(e) => e,
            };
            if since.elapsed() > Duration::from_secs(60) {
                failed = 0;
            }
            failed += 1;
            // Without a connection this was not the fault of the task.
            match self.is_there(id).await {
                Ok(there) if !there || failed >= 3 => return Err(e),
                _ => sleep(Duration::from_secs(1)).await,
            }
        }
    }

    fn with(&self, id: &str, f: impl FnOnce(&mut Task)) {
        if let Some(t) = self.list.lock().unwrap().iter_mut().find(|t| t.saved.id == id) {
            f(t);
        }
    }

    fn push(&self, id: &str, line: &[u8], replace: bool) {
        let text = plain(decode(line).trim_end());
        self.with(id, |t| {
            if replace {
                t.lines.pop_back();
            }
            if !text.is_empty() {
                t.view.last = text.clone();
            }
            t.add(text);
        });
    }

    /// Newest first.
    pub fn views(&self) -> Vec<View> {
        self.list.lock().unwrap().iter().rev().map(|t| t.view.clone()).collect()
    }

    pub fn output(&self, id: &str) -> Vec<String> {
        let mut out = vec![];
        self.with(id, |t| out = t.lines.iter().cloned().collect());
        out
    }

    /// Ends the command, also on the other PC, even if that one is off now.
    pub fn stop(&self, id: &str) -> Result<()> {
        if self.views().iter().any(|v| v.id == id && v.state.open()) {
            self.save(id, |s| s.stopped = true)?;
            self.with(id, |t| {
                t.view.stopping = true;
                t.changed.notify_one();
            });
        }
        Ok(())
    }

    /// Runs the same again, or gets a result that did not come back whole.
    pub fn again(self: &Arc<Self>, id: &str) -> Result<String> {
        let saved = self.saved(id)?;
        if self.views().iter().any(|v| v.id == id && v.state.open()) {
            bail!("PROJECT_BUSY");
        }
        if self.file(id).exists() {
            self.begin(saved);
            return Ok(id.into());
        }
        self.start(&self.peer(saved.peer)?, &saved.dir, &saved.line)
    }

    /// Removes a finished task from the list.
    pub fn forget(&self, id: &str) {
        self.list.lock().unwrap().retain(|t| t.saved.id != id || t.view.state.open());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ends_of_windows_and_progress() {
        let run = |parts: &[&str]| {
            let mut out: Vec<String> = vec![];
            let mut push = |l: &[u8], replace: bool| {
                if replace {
                    out.pop();
                }
                out.push(String::from_utf8(l.to_vec()).unwrap());
            };
            let mut l = Lines::default();
            parts.iter().for_each(|p| l.add(p.as_bytes(), &mut push));
            l.end(&mut push);
            out
        };
        assert_eq!(run(&["a\r\n\r\nb\r\n"]), ["a", "", "b"]);
        assert_eq!(run(&["a\r", "\nb\r", "\n", "c"]), ["a", "b", "c"]);
        assert_eq!(run(&["1 %\r2 %\r", "3 %\rdone\r\nnext\n"]), ["done", "next"]);
        assert_eq!(run(&["\r1 %", "\r2 %", "\r\nx"]), ["2 %", "x"]);
    }

    #[test]
    fn output_becomes_readable() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m\ta\u{7}"), "ok    a");
        assert_eq!(decode("žaba".as_bytes()), "žaba");
        assert!(!decode(&[b'a', 0x82]).contains('\u{fffd}'));
    }

    async fn pc(dir: &Path, name: &str) -> (Arc<Hub>, Peer) {
        let home = usync_core::Home::open(Some(dir.join(name))).unwrap();
        home.change_config(|c| (c.name, c.helper) = (name.into(), true)).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = Peer { name: name.into(), fingerprint: home.identity().unwrap().fingerprint(), addr: l.local_addr().unwrap().to_string() };
        let hub = Hub::new(home).unwrap();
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

    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_waits_for_the_other_pc_and_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let ((a, pa), (b, pb)) = (pc(d.path(), "A").await, pc(d.path(), "B").await);
        let project = d.path().join("project");
        std::fs::create_dir(&project).unwrap();
        a.home.save_peer(pb.clone()).unwrap();
        // Ends with its own runtime, as when UltraSync is closed.
        let closing = tokio::runtime::Runtime::new().unwrap();
        let first = {
            let _inside = closing.enter();
            Tasks::new(a.clone())
        };
        let line = "echo hello & ping -n 5 127.0.0.1 >nul & echo x>new.txt & exit 3";
        let id = {
            let _inside = closing.enter();
            first.start(&pb, &project, line).unwrap()
        };
        assert!(first.start(&pb, &project, line).unwrap_err().to_string().contains("PROJECT_BUSY"));
        sleep(Duration::from_secs(1)).await;
        assert_eq!(first.views()[0].state, State::Waiting);
        // Now the other PC lets us in.
        b.home.save_peer(pa).unwrap();
        until("output", || first.output(&id).iter().any(|l| l.trim() == "hello")).await;
        until("start", || first.saved(&id).unwrap().started).await;

        closing.shutdown_background();
        sleep(Duration::from_millis(300)).await;
        assert!(first.file(&id).exists());
        let second = Tasks::new(a.clone());
        until("result", || second.views()[0].ended.is_some()).await;
        assert_eq!((second.views()[0].code, &second.views()[0].error), (Some(3), &None));
        assert_eq!(second.views()[0].state, State::Failed);
        assert!(project.join("new.txt").exists());
        assert!(!second.file(&id).exists());
        assert_eq!(a.home.config().unwrap().recent, [(project.clone(), line.to_string())]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_ends_the_command_there_and_frees_the_project() {
        let d = tempfile::tempdir().unwrap();
        let ((a, pa), (b, pb)) = (pc(d.path(), "A").await, pc(d.path(), "B").await);
        a.home.save_peer(pb.clone()).unwrap();
        b.home.save_peer(pa).unwrap();
        let project = d.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let tasks = Tasks::new(a.clone());
        let id = tasks.start(&pb, &project, "ping -n 60 127.0.0.1").unwrap();
        until("start", || tasks.saved(&id).unwrap().started).await;
        tasks.stop(&id).unwrap();
        until("stop", || tasks.views()[0].state == State::Stopped).await;
        assert!(task::there(Way::Links(&a.links), &pb).await.unwrap().is_empty());
        b.home.change_config(|c| c.helper = false).unwrap();
        let again = tasks.again(&id).unwrap();
        until("refusal", || tasks.views()[0].state == State::Failed).await;
        assert!(tasks.views()[0].error.as_ref().unwrap().contains("HELPER_OFF"));
        assert!(!tasks.file(&again).exists());
    }
}
