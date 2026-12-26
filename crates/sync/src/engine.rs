//! Keeps all shared folders up to date: watches the disk, and starts or
//! answers sessions with the other PC.
use crate::{
    disk::{self, Version},
    index::{self, State},
    session::{answer, drive, look, Deletes, Msg, Outcome},
    transfer::{write, Phase, Progress, Shared, Side},
};
use anyhow::{bail, ensure, Context, Result};
use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};
use usync_core::{
    clock,
    config::{read_json, write_json},
    paths,
    protocol::{Mode, Note, Offer, OpenKind, Reply},
    Fingerprint, Home, Peer,
};
use usync_net::{frame, links::Event, links::Links, Stream};

/// Answer of a PC that is just starting a session itself.
const BUSY: &str = "FOLDER_BUSY";
/// Programs often write several files in a row.
const DEBOUNCE: Duration = Duration::from_millis(1200);
/// Looks at the disk even without a notification from Windows.
const LOOK_AGAIN: Duration = Duration::from_secs(600);
const SAVE_EVERY: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Link {
    /// The other PC has not accepted yet.
    Waiting,
    Active,
    /// The other PC declined or stopped sharing.
    Ended,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Folder {
    /// 32 hex digits, the same on both PCs.
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub peer: Fingerprint,
    pub mode: Mode,
    pub skip: Vec<String>,
    pub paused: bool,
    pub link: Link,
}

#[derive(Default)]
struct Status {
    last: Option<u64>,
    error: Option<String>,
    problems: Vec<(String, String)>,
    ask: u64,
    conflicts: Vec<String>,
    files: u64,
    bytes: u64,
}

struct Entry {
    folder: Mutex<Folder>,
    /// Held during a session, by whichever side of it we are.
    session: tokio::sync::Mutex<()>,
    state: Shared<State>,
    progress: Shared<Progress>,
    status: Mutex<Status>,
    wake: Notify,
    /// Talk to the other PC even if nothing changed here.
    force: AtomicBool,
    deletes: Mutex<Deletes>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    removed: AtomicBool,
}

/// What the user sees of a folder.
#[derive(Clone, Debug, Serialize)]
pub struct View {
    #[serde(flatten)]
    pub folder: Folder,
    pub online: bool,
    pub progress: Progress,
    pub last: Option<u64>,
    pub error: Option<String>,
    pub problems: Vec<(String, String)>,
    pub ask: u64,
    pub conflicts: Vec<String>,
    pub files: u64,
    pub bytes: u64,
}


pub struct Engine {
    home: Home,
    links: Arc<Links>,
    entries: Mutex<BTreeMap<String, Arc<Entry>>>,
    offers: Mutex<Vec<(Fingerprint, Offer)>>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn random() -> Result<[u8; 16]> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(b)
}

impl Engine {
    pub fn new(home: Home, links: Arc<Links>) -> Result<Arc<Self>> {
        let folders: Vec<Folder> = read_json(&home.path().join("folders.json"))?.unwrap_or_default();
        std::fs::create_dir_all(home.path().join("sync"))?;
        let me = Self { home, links, entries: Default::default(), offers: Default::default() };
        for f in folders.into_iter().filter(|f| valid_id(&f.id)) {
            me.insert(f)?;
        }
        Ok(Arc::new(me))
    }

    fn state_file(&self, id: &str) -> PathBuf {
        self.home.path().join("sync").join(format!("{id}.json"))
    }

    fn insert(&self, f: Folder) -> Result<Arc<Entry>> {
        // A damaged file costs only a new comparison of all files.
        let state = read_json(&self.state_file(&f.id)).unwrap_or_default().unwrap_or_default();
        let entry = Arc::new(Entry {
            folder: Mutex::new(f.clone()),
            session: Default::default(),
            state: Arc::new(Mutex::new(state)),
            progress: Default::default(),
            status: Default::default(),
            wake: Notify::new(),
            force: AtomicBool::new(true),
            deletes: Default::default(),
            watcher: Default::default(),
            removed: AtomicBool::new(false),
        });
        self.entries.lock().unwrap().insert(f.id, entry.clone());
        Ok(entry)
    }

    fn save_folders(&self) -> Result<()> {
        let entries = self.entries.lock().unwrap();
        let all: Vec<Folder> = entries.values().map(|e| e.folder.lock().unwrap().clone()).collect();
        write_json(&self.home.path().join("folders.json"), &all)
    }

    fn entry(&self, id: &str) -> Result<Arc<Entry>> {
        self.entries.lock().unwrap().get(id).cloned().context("no such folder")
    }

    /// Runs until the program ends.
    pub async fn run(self: Arc<Self>) {
        let mut events = self.links.subscribe();
        let all: Vec<_> = self.entries.lock().unwrap().values().cloned().collect();
        for e in all {
            self.spawn(e);
        }
        loop {
            match events.recv().await {
                Ok(Event::Up(who)) => self.wake_all(Some(who)),
                Ok(Event::Note(who, n)) => {
                    if let Err(e) = self.on_note(who, n) {
                        eprintln!("shared folder: {e:#}");
                    }
                }
                Ok(Event::Down(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => self.wake_all(None),
                Err(_) => return,
            }
        }
    }

    fn wake_all(&self, who: Option<Fingerprint>) {
        for e in self.entries.lock().unwrap().values() {
            if who.is_none_or(|w| e.folder.lock().unwrap().peer == w) {
                e.force.store(true, Ordering::Relaxed);
                e.wake.notify_one();
            }
        }
    }

    fn on_note(&self, who: Fingerprint, n: Note) -> Result<()> {
        match n {
            Note::Offer(o) => {
                ensure!(valid_id(&o.folder), "bad folder id");
                if let Ok(e) = self.entry(&o.folder) {
                    // Our earlier answer was lost.
                    if e.folder.lock().unwrap().peer == who {
                        self.links.note(who, Note::Answer { folder: o.folder, accepted: true });
                    }
                    return Ok(());
                }
                let mut offers = self.offers.lock().unwrap();
                offers.retain(|(_, x)| x.folder != o.folder);
                ensure!(offers.len() < 20, "too many offers");
                offers.push((who, o));
            }
            Note::Answer { folder, accepted } => self.set_link(who, &folder, if accepted { Link::Active } else { Link::Ended })?,
            Note::Gone { folder } => {
                self.offers.lock().unwrap().retain(|(w, o)| *w != who || o.folder != folder);
                if self.entry(&folder).is_ok() {
                    self.set_link(who, &folder, Link::Ended)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn set_link(&self, who: Fingerprint, id: &str, link: Link) -> Result<()> {
        let e = self.entry(id)?;
        {
            let mut f = e.folder.lock().unwrap();
            ensure!(f.peer == who, "not a folder of that PC");
            f.link = link;
        }
        e.force.store(true, Ordering::Relaxed);
        e.wake.notify_one();
        self.save_folders()
    }

    /// Refuses folders that would cause trouble.
    fn check_path(&self, path: &Path) -> Result<()> {
        ensure!(path.is_absolute(), "choose a folder");
        ensure!(path.parent().is_some_and(|p| p.parent().is_some() || path.components().count() > 2), "PATH_ROOT: a whole disk cannot be shared");
        ensure!(!path.components().any(|c| c == Component::ParentDir), "choose a folder");
        let lower = |p: &Path| index::key(&p.to_string_lossy().replace('\\', "/")).trim_end_matches('/').to_string();
        let me = lower(path);
        // A silent PC keeps what others send among data of programs.
        let inbox = self.home.config()?.inbox.map(|i| lower(&i));
        let received = inbox.is_some_and(|i| me != i && index::under(&me, &i));
        let system = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "APPDATA", "LOCALAPPDATA"];
        for s in system.iter().filter_map(std::env::var_os).map(PathBuf::from).chain([self.home.path().to_path_buf()]) {
            let s = lower(&s);
            // Tests keep their folders in the temporary one, inside LOCALAPPDATA.
            let temporary = index::under(&me, &lower(&std::env::temp_dir()));
            ensure!(!index::under(&s, &me) && (temporary || received || !index::under(&me, &s)), "PATH_SYSTEM: this folder belongs to Windows or to programs");
        }
        if let Some(p) = paths::profile() {
            ensure!(lower(&p) != me, "PATH_SYSTEM: choose a folder inside your profile, for example Documents");
        }
        for e in self.entries.lock().unwrap().values() {
            let other = lower(&e.folder.lock().unwrap().path);
            ensure!(!index::under(&me, &other) && !index::under(&other, &me), "PATH_OVERLAP: this folder is already shared, or contains a shared one");
        }
        Ok(())
    }

    /// Starts to share a folder. The other PC is asked first.
    pub fn add(self: &Arc<Self>, path: &Path, name: &str, peer: Fingerprint, mode: Mode) -> Result<String> {
        ensure!(path.is_dir(), "the folder does not exist");
        self.check_path(path)?;
        index::prepare(path)?;
        let id: String = random()?.iter().map(|b| format!("{b:02x}")).collect();
        let fallback = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let name = if name.trim().is_empty() { fallback } else { name.trim().chars().take(80).collect() };
        self.create(Folder {
            id: id.clone(),
            name,
            path: path.into(),
            peer,
            mode,
            skip: index::default_skip(),
            paused: false,
            link: Link::Waiting,
        })?;
        Ok(id)
    }

    fn create(self: &Arc<Self>, f: Folder) -> Result<()> {
        let e = self.insert(f)?;
        self.save_folders()?;
        self.spawn(e);
        Ok(())
    }

    pub fn offers(&self) -> Vec<(Fingerprint, Offer)> {
        self.offers.lock().unwrap().clone()
    }

    fn take_offer(&self, id: &str) -> Result<(Fingerprint, Offer)> {
        let mut offers = self.offers.lock().unwrap();
        let i = offers.iter().position(|(_, o)| o.folder == id).context("this offer is gone")?;
        Ok(offers.remove(i))
    }

    pub fn accept(self: &Arc<Self>, id: &str, path: &Path) -> Result<()> {
        self.check_path(path)?;
        std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
        index::prepare(path)?;
        let (peer, o) = self.take_offer(id)?;
        self.create(Folder {
            id: o.folder.clone(),
            name: o.name.chars().filter(|c| !c.is_control()).take(80).collect(),
            path: path.into(),
            peer,
            mode: o.mode.flip(),
            skip: index::default_skip(),
            paused: false,
            link: Link::Active,
        })?;
        self.links.note(peer, Note::Answer { folder: o.folder, accepted: true });
        Ok(())
    }

    pub fn decline(&self, id: &str) -> Result<()> {
        let (peer, o) = self.take_offer(id)?;
        self.links.note(peer, Note::Answer { folder: o.folder, accepted: false });
        Ok(())
    }

    /// Stops sharing. The files stay on both PCs.
    pub fn remove(&self, id: &str) -> Result<()> {
        let e = self.entries.lock().unwrap().remove(id).context("no such folder")?;
        e.removed.store(true, Ordering::Relaxed);
        e.watcher.lock().unwrap().take();
        e.wake.notify_one();
        let peer = e.folder.lock().unwrap().peer;
        self.links.note(peer, Note::Gone { folder: id.into() });
        self.save_folders()?;
        let _ = std::fs::remove_file(self.state_file(id));
        Ok(())
    }

    pub fn remove_peer(&self, who: Fingerprint) {
        let ids: Vec<String> = self.views().into_iter().filter(|v| v.folder.peer == who).map(|v| v.folder.id).collect();
        for id in ids {
            let _ = self.remove(&id);
        }
        self.offers.lock().unwrap().retain(|(w, _)| *w != who);
    }

    pub fn pause(&self, id: &str, paused: bool) -> Result<()> {
        self.entry(id)?.folder.lock().unwrap().paused = paused;
        self.save_folders()?;
        self.sync_now(id)
    }

    pub fn set_skip(&self, id: &str, skip: Vec<String>) -> Result<()> {
        ensure!(skip.len() <= 200 && skip.iter().all(|s| s.len() <= 200), "too many rules");
        self.entry(id)?.folder.lock().unwrap().skip = skip.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        self.save_folders()?;
        self.sync_now(id)
    }

    pub fn sync_now(&self, id: &str) -> Result<()> {
        let e = self.entry(id)?;
        if e.folder.lock().unwrap().link == Link::Ended {
            // Offer it again.
            e.folder.lock().unwrap().link = Link::Waiting;
            self.save_folders()?;
        }
        e.force.store(true, Ordering::Relaxed);
        e.wake.notify_one();
        Ok(())
    }

    /// The user's answer about many deleted files.
    pub fn answer_deletes(&self, id: &str, deletes: Deletes) -> Result<()> {
        *self.entry(id)?.deletes.lock().unwrap() = deletes;
        self.sync_now(id)
    }

    pub fn forget_conflicts(&self, id: &str) -> Result<()> {
        self.entry(id)?.status.lock().unwrap().conflicts.clear();
        Ok(())
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.entry(id)?.folder.lock().unwrap().path.clone())
    }

    pub fn versions(&self, id: &str) -> Result<Vec<Version>> {
        Ok(disk::versions(&self.path(id)?))
    }

    pub fn restore(&self, id: &str, version: &str) -> Result<String> {
        let path = disk::restore(&self.path(id)?, version)?;
        self.sync_now(id)?;
        Ok(path)
    }

    pub fn views(&self) -> Vec<View> {
        let entries: Vec<_> = self.entries.lock().unwrap().values().cloned().collect();
        let mut v: Vec<View> = entries
            .iter()
            .map(|e| {
                let folder = e.folder.lock().unwrap().clone();
                let s = e.status.lock().unwrap();
                View {
                    online: self.links.online(folder.peer),
                    progress: e.progress.lock().unwrap().clone(),
                    last: s.last,
                    error: s.error.clone(),
                    problems: s.problems.iter().take(50).cloned().collect(),
                    ask: s.ask,
                    conflicts: s.conflicts.clone(),
                    files: s.files,
                    bytes: s.bytes,
                    folder,
                }
            })
            .collect();
        v.sort_by_key(|v| v.folder.name.to_lowercase());
        v
    }

    fn spawn(self: &Arc<Self>, e: Arc<Entry>) {
        let me = self.clone();
        tokio::spawn(async move { me.keep(e).await });
    }

    /// Looks after one folder until it is removed.
    async fn keep(self: Arc<Self>, e: Arc<Entry>) {
        e.wake.notify_one();
        let mut wait = LOOK_AGAIN;
        let mut repeats = 0;
        let mut cleaned: Option<Instant> = None;
        loop {
            if timeout(wait, e.wake.notified()).await.is_ok() {
                // A change on this PC. A new folder starts at once.
                if !e.force.load(Ordering::Relaxed) {
                    sleep(DEBOUNCE).await;
                }
            }
            if e.removed.load(Ordering::Relaxed) {
                return;
            }
            let folder = e.folder.lock().unwrap().clone();
            if folder.paused || folder.link == Link::Ended {
                wait = LOOK_AGAIN;
                continue;
            }
            self.watch(&e, &folder);
            if cleaned.is_none_or(|t| t.elapsed() > Duration::from_secs(86_400)) {
                cleaned = Some(Instant::now());
                let root = folder.path.clone();
                let _ = tokio::task::spawn_blocking(move || disk::clean(&root)).await;
            }
            let guard = e.session.lock().await;
            let result = self.round(&e, &folder).await;
            e.progress.lock().unwrap().phase = Phase::Idle;
            drop(guard);
            wait = match result {
                Ok(again) => {
                    repeats = if again { repeats + 1 } else { 0 };
                    match repeats {
                        0 => LOOK_AGAIN,
                        1..=5 => Duration::from_millis(2500),
                        _ => Duration::from_secs(60),
                    }
                }
                Err(err) => {
                    let text = format!("{err:#}");
                    if text.contains(BUSY) {
                        // Both started at once. Wait for different times.
                        let n = random().map_or(100, |b| u16::from_le_bytes([b[0], b[1]]) as u64 % 2500);
                        Duration::from_millis(300 + n)
                    } else if text.contains("FOLDER_UNKNOWN") {
                        // Removed there while we were offline.
                        let _ = self.set_link(folder.peer, &folder.id, Link::Ended);
                        LOOK_AGAIN
                    } else {
                        eprintln!("{}: {text}", folder.name);
                        e.status.lock().unwrap().error = Some(text);
                        Duration::from_secs(30)
                    }
                }
            };
        }
    }

    fn watch(&self, e: &Arc<Entry>, f: &Folder) {
        let mut slot = e.watcher.lock().unwrap();
        if !f.path.is_dir() {
            *slot = None;
        }
        if slot.is_some() {
            return;
        }
        let (weak, own) = (Arc::downgrade(e), f.path.join(index::OWN));
        let on_event = move |r: notify::Result<notify::Event>| {
            // An error means that events were lost, so look at everything.
            let ours = r.is_ok_and(|ev| !ev.paths.is_empty() && ev.paths.iter().all(|p| p.starts_with(&own)));
            if let (false, Some(e)) = (ours, weak.upgrade()) {
                e.wake.notify_one();
            }
        };
        *slot = notify::recommended_watcher(on_event)
            .and_then(|mut w| w.watch(&f.path, RecursiveMode::Recursive).map(|()| w))
            .ok();
    }

    fn side(&self, e: &Entry, f: &Folder) -> Side {
        Side {
            pc: self.home.config().map(|c| c.name).unwrap_or_default(),
            root: f.path.clone(),
            skip: f.skip.clone(),
            state: e.state.clone(),
            progress: e.progress.clone(),
            places: Default::default(),
        }
    }

    fn save_state(&self, e: &Entry, id: &str) -> Result<()> {
        if e.removed.load(Ordering::Relaxed) {
            return Ok(());
        }
        // Compact, because it can be large.
        let bytes = serde_json::to_vec(&*e.state.lock().unwrap())?;
        let (file, tmp) = (self.state_file(id), self.state_file(id).with_extension("new"));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, file)?;
        Ok(())
    }

    /// For the middle of a session: saves now and then.
    fn saver<'a>(&'a self, e: &'a Entry, id: &'a str) -> impl Fn() -> Result<()> + 'a {
        let last = Mutex::new(Instant::now());
        move || {
            let mut last = last.lock().unwrap();
            if last.elapsed() > SAVE_EVERY {
                self.save_state(e, id)?;
                *last = Instant::now();
            }
            Ok(())
        }
    }

    fn count(&self, e: &Entry) {
        let state = e.state.lock().unwrap();
        let files = state.files.values().filter_map(|k| k.item.as_ref()).filter(|i| !i.is_dir());
        let (n, b) = files.fold((0, 0), |(n, b), i| (n + 1, b + i.size));
        drop(state);
        let mut s = e.status.lock().unwrap();
        (s.files, s.bytes) = (n, b);
    }

    /// Returns whether to look again soon.
    async fn round(&self, e: &Arc<Entry>, f: &Folder) -> Result<bool> {
        let force = e.force.swap(false, Ordering::Relaxed);
        let side = self.side(e, f);
        let scan = look(&side).await?;
        self.count(e);
        if !self.links.online(f.peer) {
            // The other PC coming online wakes us.
            return Ok(false);
        }
        if f.link == Link::Waiting {
            let s = e.status.lock().unwrap();
            let offer = Offer { folder: f.id.clone(), name: f.name.clone(), mode: f.mode, files: s.files, bytes: s.bytes };
            self.links.note(f.peer, Note::Offer(offer));
            return Ok(false);
        }
        let changed = e.state.lock().unwrap().files.values().any(|k| k.changed());
        if !force && !changed {
            let mut s = e.status.lock().unwrap();
            s.problems = scan.problems;
            s.error = None;
            return Ok(scan.unsettled);
        }
        let again = async {
            let peer = self.peer(f.peer)?;
            let (mut s, _) = self.links.open(&peer, OpenKind::Sync { folder: f.id.clone() }).await?;
            let deletes = *e.deletes.lock().unwrap();
            let out = drive(&mut s, side, scan, f.mode, deletes, self.saver(e, &f.id)).await?;
            if !out.held {
                *e.deletes.lock().unwrap() = Deletes::Ask;
            }
            anyhow::Ok(out)
        }
        .await;
        self.save_state(e, &f.id)?;
        if again.is_err() {
            e.force.store(force, Ordering::Relaxed);
        }
        Ok(self.finish(e, again?))
    }

    fn peer(&self, who: Fingerprint) -> Result<Peer> {
        self.home.peers()?.into_iter().find(|p| p.fingerprint == who).context("that PC is no longer paired")
    }

    fn finish(&self, e: &Entry, out: Outcome) -> bool {
        self.count(e);
        let mut s = e.status.lock().unwrap();
        s.last = Some(clock::now_ms());
        s.error = None;
        s.ask = out.ask;
        s.conflicts.extend(out.conflicts.iter().cloned());
        let more = s.conflicts.len().saturating_sub(100);
        s.conflicts.drain(..more);
        let again = out.again || !out.problems.is_empty();
        s.problems = out.problems;
        again
    }

    /// Server side of `OpenKind::Sync`.
    pub async fn serve(&self, s: &mut Stream, from: Fingerprint, id: &str) -> Result<()> {
        let e = self.entry(id).context("FOLDER_UNKNOWN")?;
        let f = e.folder.lock().unwrap().clone();
        ensure!(f.peer == from, "FOLDER_UNKNOWN");
        if f.link != Link::Active {
            // The other PC can only know this folder if it accepted it.
            self.set_link(from, id, Link::Active)?;
        }
        if f.paused {
            bail!("FOLDER_PAUSED");
        }
        let guard = timeout(Duration::from_secs(1), e.session.lock()).await.context(BUSY)?;
        frame::write(s, &Reply::Ok).await?;
        let result = answer(s, self.side(&e, &f), self.saver(&e, &f.id)).await;
        e.progress.lock().unwrap().phase = Phase::Idle;
        self.save_state(&e, &f.id)?;
        drop(guard);
        match result {
            Ok(out) => {
                self.finish(&e, out);
            }
            Err(err) => {
                let _ = write(s, &Msg::Fail(format!("{err:#}"))).await;
                e.status.lock().unwrap().error = Some(format!("{err:#}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_of_programs_are_not_shared_except_received_files() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(Some(d.path().into())).unwrap();
        let data = PathBuf::from(std::env::var_os("ProgramData").unwrap()).join("UltraSync");
        let engine = Engine::new(home.clone(), Links::new(home.clone())).unwrap();
        let fine = |p: &str| engine.check_path(&data.join(p)).is_ok();
        assert!(!fine("files/Docs"));
        home.change_config(|c| c.inbox = Some(data.join("files"))).unwrap();
        assert!(fine("files/Docs"));
        assert!(!fine("files") && !fine("work") && !fine("files/../work") && !fine("files2"));
    }
}
