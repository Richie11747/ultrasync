//! Commands on the other PC. A task belongs to that PC, so it goes on when this
//! one sleeps, restarts or closes UltraSync. Here we only remember it, follow
//! its output, and bring back the result as soon as the other PC is reachable.
use crate::{ahead::Ahead, care::Care};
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
    protocol::Step,
    Fingerprint, Peer,
};
use usync_jobs::{
    run::{self, Note, Screen, Sent},
    shift::{self, Back, Request},
    snapshot, task,
};
use usync_net::client::Way;
use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};

const MAX_LINES: usize = 2000;
const MAX_LINE: usize = 4000;
/// Finished tasks that stay in the list.
const HISTORY: usize = 20;
/// Commands offered to be run again.
const RECENT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The other PC has confirmed that it has it.
    started: bool,
    stopped: bool,
    /// Work for Claude Code instead of a command.
    #[serde(default)]
    shift: Option<Request>,
    /// A look at the project in steps, for [`crate::review`].
    #[serde(default)]
    steps: Vec<Step>,
}

/// How a look at a project has ended.
pub struct Looked {
    /// What the files were like, see [`Sent::key`].
    pub key: Option<String>,
    pub codes: Vec<i32>,
    pub lines: Vec<String>,
    pub left_out: Vec<String>,
    pub error: Option<String>,
}

/// A shift, as people see it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Shift {
    request: Request,
    /// Claude has said or done something there.
    answers: bool,
    /// It was asked to end and send what it has.
    ending: bool,
    back: Option<Back>,
    /// The commit from which the work went on.
    start: String,
    /// The changes are already in the project.
    adopted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// The other PC has it, so this one may go to sleep.
    handed: bool,
    /// Files that stayed here, because they look like passwords.
    #[serde(default)]
    left_out: Vec<String>,
    shift: Option<Shift>,
}

struct Task {
    saved: Saved,
    view: View,
    lines: VecDeque<String>,
    codes: Vec<i32>,
    changed: Arc<Notify>,
}

impl Task {
    /// One from an earlier start of the program.
    fn finished(view: View) -> Self {
        let saved = Saved {
            id: view.id.clone(),
            // Nothing asks the other PC about it any more.
            peer: Fingerprint::of(&[]),
            dir: view.dir.clone(),
            line: view.line.clone(),
            created: view.created,
            sent: None,
            started: true,
            stopped: false,
            shift: None,
            steps: vec![],
        };
        Self { saved, view, lines: VecDeque::new(), codes: vec![], changed: Default::default() }
    }

    fn add(&mut self, line: String) {
        // The first step may be the one that failed.
        let most = if self.saved.steps.is_empty() { MAX_LINES } else { MAX_LINES * 10 };
        if self.lines.len() >= most {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }
}

pub struct Tasks {
    hub: Arc<Hub>,
    care: Arc<Care>,
    ahead: Arc<Ahead>,
    list: Mutex<Vec<Task>>,
}

enum End {
    Code(i32),
    Stopped,
}

/// The result of a shift is here, and the other PC may have forgotten it.
const FETCHED: &str = "fetched";
/// A finished shift.
const DONE: &str = "done.json";

fn new_id() -> Result<String> {
    let mut id = [0; 8];
    getrandom::fill(&mut id).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(id.iter().map(|b| format!("{b:02x}")).collect())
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
pub(crate) fn plain(s: &str) -> String {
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
            Note::Held(files) => {
                self.tasks.with(self.id, |t| t.view.left_out = files.to_vec());
                format!("{}: {}", t("Not sent, because it looks like a password", "Neposlalo sa, lebo to vyzerá ako heslo"), files.join(", "))
            }
            Note::Kept { file, other } => format!("{file}: {} {other}", t("changed here too, the other version is", "zmenený aj tu, druhá verzia je")),
            Note::Steps(codes) => return self.tasks.with(self.id, |t| t.codes = codes.to_vec()),
            Note::Received(n) => format!("{}: {n}", t("Changed files that came back", "Zmenené súbory, ktoré sa vrátili")),
        };
        self.lines.end(|line, replace| self.tasks.push(self.id, line, replace));
        self.lines = Lines::default();
        self.tasks.with(self.id, |t| t.add(format!("» {text}")));
    }
}

impl Tasks {
    pub fn new(hub: Arc<Hub>, care: Arc<Care>, ahead: Arc<Ahead>) -> Arc<Self> {
        Arc::new(Self { hub, care, ahead, list: Default::default() })
    }

    /// Continues with the tasks from the last time. Must be called inside the
    /// tokio runtime.
    pub fn resume(self: &Arc<Self>) {
        let me = self;
        fn all<T: serde::de::DeserializeOwned>(files: impl Iterator<Item = PathBuf>) -> Vec<T> {
            files.filter_map(|f| read_json(&f).inspect_err(|e| eprintln!("task: {e:#}")).ok()?).collect()
        }
        let inside = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
        let mut done: Vec<View> = all(inside(me.shifts()).map(|d| d.join(DONE)));
        done.sort_by_key(|v| v.created);
        me.list.lock().unwrap().extend(done.into_iter().map(Task::finished));
        let mut old: Vec<Saved> = all(inside(me.folder()).filter(|f| f.extension().is_some_and(|x| x == "json")));
        old.sort_by_key(|s| s.created);
        old.into_iter().for_each(|s| me.begin(s));
    }

    fn shifts(&self) -> PathBuf {
        self.hub.home.path().join("shifts")
    }

    /// What travels with a shift, and later only its result.
    fn parcel(&self, id: &str) -> PathBuf {
        self.shifts().join(id)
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
        let same = |v: &View| v.shift.is_none() && v.state.open() && v.dir.as_os_str().eq_ignore_ascii_case(dir);
        ensure!(!self.views().iter().any(same), "PROJECT_BUSY");
        let id = new_id()?;
        let saved = Saved {
            id: id.clone(),
            peer: peer.fingerprint,
            dir: dir.into(),
            line: line.into(),
            created: clock::now_ms(),
            sent: None,
            started: false,
            stopped: false,
            shift: None,
            steps: vec![],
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

    /// Only looks at a project, step by step. Nothing comes back but the output,
    /// and people do not see it among their tasks.
    pub fn look(self: &Arc<Self>, peer: &Peer, dir: &Path, steps: Vec<Step>) -> Result<String> {
        ensure!(dir.is_absolute() && dir.is_dir(), "FOLDER_GONE: {} is not a folder", dir.display());
        ensure!(!steps.is_empty(), "NO_COMMAND");
        let same = |v: &View| v.shift.is_none() && v.state.open() && v.dir.as_os_str().eq_ignore_ascii_case(dir);
        ensure!(!self.views().iter().any(same), "PROJECT_BUSY");
        let id = new_id()?;
        let saved = Saved {
            id: id.clone(),
            peer: peer.fingerprint,
            dir: dir.into(),
            line: "check".into(),
            created: clock::now_ms(),
            sent: None,
            started: false,
            stopped: false,
            shift: None,
            steps,
        };
        std::fs::create_dir_all(self.folder())?;
        write_json(&self.file(&id), &saved)?;
        self.begin(saved);
        Ok(id)
    }

    /// Whether the other PC has it, so that this one may go to sleep.
    pub fn handed(&self, id: &str) -> bool {
        self.list.lock().unwrap().iter().any(|t| t.saved.id == id && t.view.handed)
    }

    /// The end of such a look, once. `Err` with something in it means that there
    /// is none yet, and an empty one that nobody knows about it.
    pub fn looked(&self, id: &str) -> Result<Looked, Option<()>> {
        let out = {
            let list = self.list.lock().unwrap();
            let t = list.iter().find(|t| t.saved.id == id).ok_or(None)?;
            if t.view.state.open() {
                return Err(Some(()));
            }
            Looked {
                key: t.saved.sent.as_ref().map(Sent::key),
                codes: t.codes.clone(),
                lines: t.lines.iter().cloned().collect(),
                left_out: t.view.left_out.clone(),
                error: t.view.error.clone().or_else(|| (t.view.state == State::Stopped).then(|| "CANCELLED".into())),
            }
        };
        self.forget(id);
        Ok(out)
    }

    /// Hands work over to Claude Code on the other PC. It is packed as it is now,
    /// and what happens in the project later does not matter. Blocking.
    pub fn start_shift(self: &Arc<Self>, peer: &Peer, mut request: Request) -> Result<String> {
        ensure!(request.dir.is_absolute() && request.dir.is_dir(), "FOLDER_GONE: {} is not a folder", request.dir.display());
        ensure!(request.session.is_some() || !request.prompt.trim().is_empty(), "NO_COMMAND");
        request.secrets = self.hub.home.config()?.may_send_secrets(&snapshot::root(&request.dir)?);
        let id = new_id()?;
        let parcel = self.parcel(&id);
        std::fs::create_dir_all(&parcel)?;
        let owner = self.hub.home.identity()?.fingerprint().to_string();
        if let Err(e) = shift::pack(&parcel, &owner, &request) {
            let _ = std::fs::remove_dir_all(&parcel);
            return Err(e);
        }
        let saved = Saved {
            id: id.clone(),
            peer: peer.fingerprint,
            dir: request.dir.clone(),
            line: request.title.clone(),
            created: clock::now_ms(),
            sent: None,
            started: false,
            stopped: false,
            shift: Some(request),
            steps: vec![],
        };
        std::fs::create_dir_all(self.folder())?;
        write_json(&self.file(&id), &saved)?;
        self.begin(saved);
        Ok(id)
    }

    fn begin(self: &Arc<Self>, saved: Saved) {
        let (id, changed) = (saved.id.clone(), Arc::new(Notify::new()));
        let snapshot = saved.shift.as_ref().and_then(|_| Some(shift::order(&self.parcel(&id)).ok()?.snapshot));
        let start = snapshot.as_ref().map(|s| s.commit.clone()).unwrap_or_default();
        let shift = saved.shift.as_ref().map(|r| Shift { request: r.clone(), start, ..Default::default() });
        let held = saved.sent.as_ref().map(|s| s.held.clone());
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
            handed: saved.started,
            left_out: snapshot.map(|s| s.left_out).or(held).unwrap_or_default(),
            shift,
        };
        {
            let mut list = self.list.lock().unwrap();
            list.retain(|t| t.saved.id != id);
            if let (true, Some(i)) = (list.len() >= HISTORY, list.iter().position(|t| !t.view.state.open() && t.saved.steps.is_empty())) {
                list.remove(i);
            }
            list.push(Task { saved, view, lines: VecDeque::new(), codes: vec![], changed: changed.clone() });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let is_shift = me.saved(&id).is_ok_and(|s| s.shift.is_some());
            let fetched = me.parcel(&id).join(FETCHED);
            let mut end = if fetched.exists() { Ok(End::Code(0)) } else { me.follow(&id, &changed).await };
            if let (true, Ok(End::Code(_))) = (is_shift, &end) {
                end = me.bring(&id).await;
            }
            // A failure can leave the result on the other PC. The file stays
            // too then, and the user can try again.
            let keep = match &end {
                Ok(_) => false,
                Err(_) if fetched.exists() => true,
                Err(_) => me.saved(&id).and_then(|s| me.peer(s.peer)).is_ok() && me.is_there(&id).await.unwrap_or(true),
            };
            if let (true, Ok(End::Stopped)) = (is_shift, &end) {
                let _ = std::fs::remove_dir_all(me.parcel(&id));
            }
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
            if is_shift && !keep {
                me.keep_result(&id);
            }
        });
    }

    /// Puts the result of a shift into the project.
    async fn bring(&self, id: &str) -> Result<End> {
        let request = self.saved(id)?.shift.context("this is not a shift")?;
        let parcel = self.parcel(id);
        let back = tokio::task::spawn_blocking(move || {
            std::fs::write(parcel.join(FETCHED), "")?;
            shift::bring(&parcel, &request)
        })
        .await??;
        let code = i32::from(back.report.ended == shift::Ended::Failed);
        self.with(id, |t| {
            t.view.error = back.report.error.clone();
            if let Some(s) = &mut t.view.shift {
                s.back = Some(back);
            }
        });
        Ok(End::Code(code))
    }

    /// From a finished shift only what the user sees stays on the disk.
    fn keep_result(&self, id: &str) {
        let parcel = self.parcel(id);
        let Some(view) = self.views().into_iter().find(|v| v.id == id).filter(|v| v.shift.as_ref().is_some_and(|s| s.back.is_some())) else { return };
        let keep = || -> Result<()> {
            write_json(&parcel.join(DONE), &view)?;
            for e in std::fs::read_dir(&parcel)?.flatten().filter(|e| e.file_name() != DONE) {
                let p = e.path();
                if p.is_dir() { std::fs::remove_dir_all(p)? } else { std::fs::remove_file(p)? }
            }
            Ok(())
        };
        if let Err(e) = keep() {
            eprintln!("shift {id}: {e:#}");
        }
    }

    /// A finished shift with its project and result.
    fn finished(&self, id: &str) -> Result<(View, Shift, Back)> {
        let view = self.views().into_iter().find(|v| v.id == id).context("the task was removed")?;
        let shift = view.shift.clone().context("this is not a shift")?;
        let back = shift.back.clone().context("there is no result yet")?;
        Ok((view, shift, back))
    }

    /// The changes of a shift as text. Blocking.
    pub fn changes(&self, id: &str) -> Result<String> {
        let (view, shift, back) = self.finished(id)?;
        let mut text = String::new();
        for b in &back.branches {
            if back.branches.len() > 1 {
                text += &format!("### {b}\n");
            }
            text += &snapshot::changes(&view.dir, b, &shift.start)?;
            text.push('\n');
        }
        Ok(text)
    }

    /// Takes the changes over into the project. Blocking.
    pub fn adopt(&self, id: &str) -> Result<()> {
        let (view, shift, back) = self.finished(id)?;
        let root = snapshot::root(&view.dir)?;
        snapshot::adopt(&root, back.branches.first().context("NO_CHANGES")?, &shift.start)?;
        self.with(id, |t| t.view.shift.as_mut().into_iter().for_each(|s| s.adopted = true));
        self.keep_result(id);
        Ok(())
    }

    /// Where to go on with a returned session: folder, number, and what to say.
    pub fn go_on(&self, id: &str) -> Result<(PathBuf, String, String)> {
        let (view, _, back) = self.finished(id)?;
        let session = back.session.context("SESSION_GONE")?;
        let work = match back.branches.first() {
            Some(b) => format!("{} {b}.", t("Your work is in the branch", "Tvoja práca je vo vetve")),
            None => t("You changed no files.", "Žiadne súbory si nezmenil.").into(),
        };
        let say = format!(
            "{} {}. {work} {}",
            t("This session is back on my laptop, the project is again in", "Táto relácia sa vrátila na môj laptop, projekt je znova v"),
            view.dir.display(),
            t(
                "My own branch and files have not changed. Do nothing yet, only sum up in a few sentences what I have to decide.",
                "Moja vetva ani súbory sa nezmenili. Zatiaľ nič nerob, iba mi v pár vetách zhrň, čo treba rozhodnúť.",
            )
        );
        Ok((view.dir, session, say))
    }

    /// Lets a shift end now and send what it has.
    pub async fn finish(&self, id: &str) -> Result<()> {
        let saved = self.saved(id)?;
        ensure!(saved.shift.is_some() && saved.started, "it has not begun yet");
        let peer = self.peer(saved.peer)?;
        ensure!(self.hub.links.online(peer.fingerprint), "OFFLINE");
        task::finish_there(Way::Links(&self.hub.links), &peer, id).await?;
        self.with(id, |t| t.view.shift.as_mut().into_iter().for_each(|s| s.ending = true));
        Ok(())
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
            // A silent PC first gets the programs that the work may need.
            if !there && !saved.started && !self.care.ready(peer.fingerprint) {
                self.with(id, |t| t.view.state = State::Waiting);
                let _ = timeout(Duration::from_millis(500), changed.notified()).await;
                continue;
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
                    let sent = match saved.shift {
                        Some(_) => run::prepare_shift(&self.parcel(id), &saved.line).await?,
                        None => {
                            let secrets = self.hub.home.config()?.may_send_secrets(&saved.dir);
                            let sent = run::prepare(&saved.dir, &saved.line, &[], secrets).await?;
                            if saved.steps.is_empty() { sent } else { sent.looking(saved.steps.clone()) }
                        }
                    };
                    // Before it starts: the answer could get lost.
                    self.save(id, |s| s.sent = Some(sent.clone()))?;
                    let mut tries = 0;
                    while let Err(e) = run::start(way, &peer, &sent, id, &mut out).await {
                        // What was done ahead there makes way.
                        let patience = if self.ahead.leave(&saved.dir) { run::INSTALLING } else { run::LEAVING };
                        ensure!(run::is_busy(&e) && tries < patience, e);
                        tries += 1;
                        sleep(run::PAUSE).await;
                    }
                    self.save(id, |s| s.started = true)?;
                    self.with(id, |t| t.view.handed = true);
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
                if let Some(s) = &mut t.view.shift {
                    s.answers |= !shift::is_own(&text);
                }
            }
            t.add(text);
        });
    }

    /// What people have started, newest first.
    pub fn views(&self) -> Vec<View> {
        self.list.lock().unwrap().iter().rev().filter(|t| t.saved.steps.is_empty()).map(|t| t.view.clone()).collect()
    }

    pub fn output(&self, id: &str) -> Vec<String> {
        let mut out = vec![];
        self.with(id, |t| out = t.lines.iter().cloned().collect());
        out
    }

    /// Ends the command, also on the other PC, even if that one is off now.
    pub fn stop(&self, id: &str) -> Result<()> {
        let open = self.list.lock().unwrap().iter().any(|t| t.saved.id == id && t.view.state.open());
        if open {
            self.save(id, |s| s.stopped = true)?;
            self.with(id, |t| {
                t.view.stopping = true;
                t.changed.notify_one();
            });
        }
        Ok(())
    }

    /// Runs the same again, or gets a result that did not come back whole.
    /// `peer` is used if the one from the last time is not known. Blocking.
    pub fn again(self: &Arc<Self>, id: &str, peer: &Peer) -> Result<String> {
        let saved = self.saved(id)?;
        let view = self.views().into_iter().find(|v| v.id == id).context("the task was removed")?;
        if view.state.open() {
            bail!("PROJECT_BUSY");
        }
        if self.file(id).exists() {
            self.begin(saved);
            return Ok(id.into());
        }
        let peer = self.peer(saved.peer).unwrap_or(peer.clone());
        let Some(shift) = view.shift else { return self.start(&peer, &saved.dir, &saved.line) };
        let mut request = shift.request;
        // The same time of day, but the next one.
        while request.until.is_some_and(|u| u <= clock::now_ms()) {
            request.until = request.until.map(|u| u + 24 * 3600 * 1000);
        }
        self.start_shift(&peer, request)
    }

    /// Removes a finished task from the list.
    pub fn forget(&self, id: &str) {
        let mut list = self.list.lock().unwrap();
        if list.iter().any(|t| t.saved.id == id && !t.view.state.open()) {
            list.retain(|t| t.saved.id != id);
            let _ = std::fs::remove_dir_all(self.parcel(id));
            let _ = std::fs::remove_file(self.file(id));
        }
    }

    /// Removes a finished shift together with its branches. Blocking.
    pub fn discard(&self, id: &str) -> Result<()> {
        let (view, _, back) = self.finished(id)?;
        if let Ok(root) = snapshot::root(&view.dir) {
            snapshot::discard(&root, &back.branches)?;
        }
        self.forget(id);
        Ok(())
    }

    /// Something is on its way to a PC that is on.
    pub fn handing_over(&self) -> bool {
        self.list.lock().unwrap().iter().any(|t| t.view.state.open() && !t.view.handed && self.hub.links.online(t.saved.peer))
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
        hub.start().unwrap();
        let h = hub.clone();
        tokio::spawn(async move { h.serve(l).await.unwrap() });
        (hub, peer)
    }

    fn list(hub: &Arc<Hub>) -> Arc<Tasks> {
        let tasks = {
            let care = Care::new(hub.clone(), |_| Ok(vec![]));
            Tasks::new(hub.clone(), care.clone(), Ahead::new(hub.clone(), care, || false))
        };
        tasks.resume();
        tasks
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
            list(&a)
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
        let second = list(&a);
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
        let tasks = list(&a);
        let id = tasks.start(&pb, &project, "ping -n 60 127.0.0.1").unwrap();
        until("start", || tasks.saved(&id).unwrap().started).await;
        tasks.stop(&id).unwrap();
        until("stop", || tasks.views()[0].state == State::Stopped).await;
        assert!(task::there(Way::Links(&a.links), &pb).await.unwrap().is_empty());
        b.home.change_config(|c| c.helper = false).unwrap();
        let again = tasks.again(&id, &pb).unwrap();
        until("refusal", || tasks.views()[0].state == State::Failed).await;
        assert!(tasks.views()[0].error.as_ref().unwrap().contains("HELPER_OFF"));
        assert!(!tasks.file(&again).exists());
    }
}
