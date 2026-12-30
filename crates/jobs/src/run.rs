//! Runs a command line in a copy of the current folder on the other PC. Its
//! output appears here, and files it created or changed come back.
use crate::{
    project::{self, Entry, Files, Stamps},
    steps::Steps,
    task,
    worker::{shell, Event, Running, Work},
    Wire,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    task::JoinSet,
    time::{interval, timeout},
};
use usync_core::{
    protocol::{FileInfo, OpenKind, Reply, Run, Step, HEARTBEAT, HEARTBEAT_LIMIT},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_net::{
    client::Way,
    frame,
    packed::{Packer, Unpacker},
    Stream,
};

/// Files up to this size pass through memory instead of being streamed.
const SMALL: u64 = 1 << 20;
/// Files written at the same time. Virus scanners make each one slow.
const WRITERS: usize = 16;
/// Files read at once. Up to three times as many wait in memory, each at most 1 MiB.
const READERS: usize = 32;
/// Output of one step for someone who waits for it.
const MAX_STEP: usize = 1 << 20;
/// Keeps a `Need` message below the frame limit.
const NEED_CHUNK: usize = 5000;

fn info(path: &str, e: &Entry) -> FileInfo {
    FileInfo { path: path.into(), size: e.size, hash: e.hash.clone() }
}

/// Waits for `work` while telling the client that we are alive. Fails if the
/// client leaves, which ends the work.
pub(crate) async fn busy<T>(s: &mut dyn Wire, work: impl Future<Output = Result<T>>) -> Result<T> {
    let mut work = std::pin::pin!(work);
    let mut tick = interval(HEARTBEAT);
    loop {
        tokio::select! {
            r = &mut work => return r,
            _ = tick.tick() => frame::write(s, &Reply::Running).await?,
            _ = s.read_u8() => bail!("the other PC left"),
        }
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

/// Reads which files the other side has.
pub(crate) async fn read_list(s: &mut dyn Wire, root: &Path, count: u32) -> Result<Files> {
    let mut wanted = Files::new();
    let mut list = Unpacker::new(s)?;
    for _ in 0..count {
        let f: FileInfo = list.message().await?;
        project::inside(root, &f.path)?;
        wanted.insert(f.path, Entry { size: f.size, hash: f.hash });
    }
    list.finish()?;
    Ok(wanted)
}

/// Asks for these files of the list.
async fn ask_for(s: &mut dyn Wire, need: &[u32]) -> Result<()> {
    for part in need.chunks(NEED_CHUNK) {
        frame::write(s, &Reply::Need(part.to_vec())).await?;
    }
    frame::write(s, &Reply::Need(vec![])).await
}

/// A file that comes: where it goes, its size, and whether it may be seen there before
/// it is complete. That is much quicker, because virus scanners check a file again
/// when it gets another name.
type Coming = (PathBuf, u64, bool);

async fn receive_contents(s: &mut dyn Wire, files: Vec<Coming>) -> Result<()> {
    let mut from = Unpacker::new(s)?;
    let mut writes = JoinSet::new();
    let whole = |to: &Path| -> Result<tempfile::NamedTempFile> {
        let dir = to.parent().context("no folder")?;
        fs::create_dir_all(dir)?;
        Ok(tempfile::Builder::new().prefix(".usync-").tempfile_in(dir)?)
    };
    for (to, size, direct) in files {
        let failed = |to: &Path| format!("writing {}", to.display());
        if size > SMALL {
            let tmp = whole(&to)?;
            from.copy(&mut File::from_std(tmp.reopen()?), size).await?;
            tmp.persist(&to).with_context(|| failed(&to))?;
            continue;
        }
        let data = from.read(size as usize).await?;
        if writes.len() >= WRITERS {
            writes.join_next().await.context("no writer")???;
        }
        writes.spawn_blocking(move || {
            if direct {
                fs::create_dir_all(to.parent().context("no folder")?)?;
                return fs::write(&to, data).with_context(|| failed(&to));
            }
            let mut tmp = whole(&to)?;
            tmp.write_all(&data)?;
            tmp.persist(&to).map(drop).with_context(|| failed(&to))
        });
    }
    from.finish()?;
    while let Some(r) = writes.join_next().await {
        r??;
    }
    Ok(())
}

/// Asks for the files that differ from those in `root`, and receives them. `before`
/// is what was there the last time.
pub(crate) async fn fetch_missing(s: &mut dyn Wire, root: &Path, wanted: &Files, before: (Files, Stamps)) -> Result<()> {
    let (r, w) = (root.to_path_buf(), wanted.clone());
    let need = busy(s, blocking(move || {
        let differs = |(name, e): &(&String, &Entry)| {
            let p = r.join(name);
            // The size and the time are quicker to compare than the content.
            let Ok(m) = fs::metadata(&p) else { return true };
            if m.len() != e.size {
                return true;
            }
            let known = before.0.get(*name).filter(|b| b.size == e.size && before.1.get(*name) == Some(&project::stamp(&m)));
            known.map_or_else(|| project::entry(&p).map_or(true, |have| have != **e), |have| have != *e)
        };
        let all: Vec<_> = w.iter().collect();
        Ok(project::parallel(&all, differs).into_iter().enumerate().filter(|(_, d)| *d).map(|(i, _)| i as u32).collect::<Vec<_>>())
    }))
    .await?;
    ask_for(s, &need).await?;
    // Half a file after a crash is no problem here: the next run compares the content
    // and sends it again.
    let names: Vec<_> = wanted.iter().collect();
    let coming = need.into_iter().map(|i| names[i as usize]).map(|(name, e)| Ok((project::inside(root, name)?, e.size, true)));
    receive_contents(s, coming.collect::<Result<_>>()?).await
}

/// Agent side.
pub(crate) async fn serve(home: &Home, s: &mut dyn Wire, run: Run) -> Result<()> {
    ensure!(run.project.len() == 32 && run.project.bytes().all(|b| b.is_ascii_hexdigit()), "bad project id");
    ensure!(run.task.is_some() || !run.shift && !run.quiet, "this goes on without the client");
    let base = home.work()?.join(&run.project);
    let root = base.join("files");
    fs::create_dir_all(&root)?;
    // Only a task waits for its turn, and shifts have their own.
    task::make_way(home, &base, run.task.is_some() && !run.shift && !run.quiet).await?;
    let lock = task::lock(&base)?;
    task::ensure_collected(&base)?;
    frame::write(s, &Reply::Ok).await?;

    let wanted = read_list(s, &root, run.files).await?;
    // Remove what we once had from the project and what is gone there now.
    let known_file = base.join("known.json");
    let known: BTreeSet<String> = fs::read(&known_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let old = known.iter().filter(|k| !wanted.contains_key(*k)).map(|k| project::inside(&root, k)).collect::<Result<Vec<_>>>()?;
    busy(s, blocking(move || Ok(drop(project::parallel(&old, |p| fs::remove_file(p)))))).await?;
    // Written before the files arrive, so that an interruption loses nothing.
    let all: BTreeSet<&String> = known.iter().chain(wanted.keys()).collect();
    fs::write(&known_file, serde_json::to_vec(&all)?)?;

    // Only saves time. If it is missing or damaged, the files are read again.
    let seen_file = base.join("seen.json");
    let seen = fs::read(&seen_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    fetch_missing(s, &root, &wanted, seen).await?;

    let (r, w) = (root.clone(), wanted.clone());
    let stamps = busy(s, blocking(move || {
        let stamps = project::stamps(&r, &w);
        fs::write(&seen_file, serde_json::to_vec(&(&w, &stamps))?)?;
        Ok(stamps)
    }))
    .await?;
    if let Some(id) = run.task.clone() {
        task::start(home, &base, lock, id, Run { task: None, ..run }, wanted, stamps)?;
        return frame::write(s, &Reply::Ok).await;
    }
    println!("running for a paired PC: {}", run.line);
    let (code, steps) = if run.steps.is_empty() {
        (execute(home, s, run.line, &root).await?, vec![])
    } else {
        let ran = execute_steps(home, s, &run.steps, &root).await;
        if ran.is_err() {
            // What checks have left in the middle must not look like the work of the next.
            blocking(move || remember(&base, &wanted, &stamps)).await?;
            return ran.map(drop);
        }
        ran?
    };
    println!("  ended with code {code}");

    send_back(s, &base, &wanted, stamps, &run.get, Reply::Exit { code, steps }, false).await
}

/// Looks what a command has left in the project, and notes it: what the client
/// does not have the next time is removed then.
pub(crate) fn remember(base: &Path, wanted: &Files, stamps: &Stamps) -> Result<Files> {
    let after = project::scan_after(&base.join("files"), wanted, stamps)?;
    let all: BTreeSet<&String> = wanted.keys().chain(after.keys()).collect();
    fs::write(base.join("known.json"), serde_json::to_vec(&all)?)?;
    Ok(after)
}

/// Sends the exit code and, unless `quiet`, every file that differs from what was
/// received.
pub(crate) async fn send_back(
    s: &mut dyn Wire,
    base: &Path,
    wanted: &Files,
    stamps: Stamps,
    get: &[String],
    end: Reply,
    quiet: bool,
) -> Result<()> {
    let root = base.join("files");
    let (b, w) = (base.to_path_buf(), wanted.clone());
    let after = busy(s, blocking(move || remember(&b, &w, &stamps))).await?;
    if quiet {
        frame::write(s, &end).await?;
        return frame::write(s, &Reply::Ok).await;
    }
    let asked = get.iter().map(|g| project::inside(&root, g)).collect::<Result<Vec<_>>>()?;
    let (r, a) = (root.clone(), after.clone());
    let asked = busy(s, blocking(move || collect(&r, asked, &a))).await?;
    let mut back: Files = after.into_iter().filter(|(n, e)| wanted.get(n) != Some(e)).collect();
    back.extend(asked);
    frame::write(s, &end).await?;
    if !back.is_empty() {
        frame::write(s, &Reply::Files(back.len() as u32)).await?;
        send_files(s, &root, &back, |_, _| {}, |_| {}).await?;
    }
    frame::write(s, &Reply::Ok).await?;
    Ok(())
}

/// Requested files, and all files of requested folders, even if ignored. Those in
/// `known` were just read.
fn collect(root: &Path, mut todo: Vec<PathBuf>, known: &Files) -> Result<Files> {
    let mut found = vec![];
    while let Some(p) = todo.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            for e in fs::read_dir(&p)? {
                todo.push(e?.path());
            }
        } else if m.is_file() {
            if let Some(name) = p.strip_prefix(root)?.to_str() {
                found.push((name.replace('\\', "/"), p));
            }
        }
    }
    let read = project::parallel(&found, |(name, p)| known.get(name).map_or_else(|| project::entry(p), |e| Ok(e.clone())));
    found.into_iter().zip(read).map(|((name, _), e)| Ok((name, e?))).collect()
}

pub(crate) async fn send_output(s: &mut dyn Wire, b: &[u8]) -> Result<()> {
    frame::write(s, &Reply::Output { bytes: b.len() as u64 }).await?;
    s.write_all(b).await?;
    s.flush().await?;
    Ok(())
}

async fn execute(home: &Home, s: &mut dyn Wire, line: String, dir: &Path) -> Result<i32> {
    let mut running = Running::start(home, Work::Line(line), dir)?;
    let mut tick = interval(HEARTBEAT);
    loop {
        tokio::select! {
            e = running.next() => match e? {
                Event::Output(b) => send_output(s, &b).await?,
                Event::Ended(code) => return Ok(code),
            },
            _ = tick.tick() => frame::write(s, &Reply::Running).await?,
            _ = s.read_u8() => bail!("the other PC left, the command was ended"),
        }
    }
}

/// Runs steps, and tells about each as soon as it ends.
async fn execute_steps(home: &Home, s: &mut dyn Wire, steps: &[Step], dir: &Path) -> Result<(i32, Vec<i32>)> {
    let mut codes = std::collections::BTreeMap::new();
    let mut running = Steps::new(home, dir, steps);
    while let Some((i, done)) = busy(s, running.next()).await? {
        let bytes = done.output.len().min(MAX_STEP);
        let whole = done.whole && bytes == done.output.len();
        frame::write(s, &Reply::Step { step: i as u32, code: done.code, ms: done.ms, whole, bytes: bytes as u64 }).await?;
        s.write_all(&done.output[..bytes]).await?;
        s.flush().await?;
        codes.insert(i, done.code);
    }
    let codes: Vec<i32> = codes.into_values().collect();
    Ok((codes.iter().copied().find(|c| *c != 0).unwrap_or(0), codes))
}

/// Attached to errors that happened before the command could do anything.
#[derive(Debug)]
pub struct NotStarted;

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the command was not started on the other PC")
    }
}

/// Whether another command still runs in this project there, so nothing has begun.
pub fn is_busy(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("PROJECT_BUSY")
}

/// Before the next try, when a project is busy.
pub const PAUSE: Duration = Duration::from_millis(500);
/// So many tries are enough for something that has just been told to end.
pub const LEAVING: u32 = 20;
/// And so many for packages that are being installed.
pub const INSTALLING: u32 = 1200;

/// Where the client shows what happens.
pub trait Screen: Send {
    fn output(&mut self, b: &[u8]) -> Result<()>;
    fn note(&mut self, n: Note);
    /// One of several steps has ended.
    fn step(&mut self, _: Ended) -> Result<()> {
        Ok(())
    }
    /// Whether files that the command has changed there are put into the project.
    fn keeps_files(&self) -> bool {
        true
    }
}

/// How one step has ended, see [`Run`].
pub struct Ended {
    pub step: usize,
    pub code: i32,
    /// Milliseconds.
    pub ms: u64,
    pub output: Vec<u8>,
    /// Nothing of the output is missing.
    pub whole: bool,
}

pub enum Note<'a> {
    /// The project is there. Only changed files had to be sent.
    Sent { files: usize, of: usize, bytes: u64 },
    /// These files stayed here, because they look like passwords.
    Held(&'a [String]),
    /// This file was also changed here, so both versions are kept.
    Kept { file: &'a str, other: &'a str },
    /// So many changed files came back.
    Received(u32),
    /// Exit codes of the steps, see [`Run`].
    Steps(&'a [i32]),
}

/// A command and the project as it was sent, which is needed to place the
/// result later.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Sent {
    root: PathBuf,
    line: String,
    files: Files,
    get: Vec<String>,
    /// The folder is a packed shift, and the line its title.
    #[serde(default)]
    shift: bool,
    /// Files that stay here, because they look like passwords.
    #[serde(default)]
    pub held: Vec<String>,
    /// See [`Run`].
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    quiet: bool,
}

impl Sent {
    /// Steps that only look at the project, instead of its command.
    pub fn looking(self, steps: Vec<Step>) -> Self {
        Self { steps, quiet: true, ..self }
    }

    /// Steps instead of its command, about which the screen hears one by one.
    pub fn stepping(self, steps: Vec<Step>) -> Self {
        Self { steps, ..self }
    }

    /// The same for the same files.
    pub fn key(&self) -> String {
        key(&self.files)
    }
}

fn key(files: &Files) -> String {
    let mut h = blake3::Hasher::new();
    for (name, e) in files {
        h.update(format!("{name}\n{}\n", e.hash).as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// What a project looked like the last time, so that the next look is quick.
#[derive(Clone, Default)]
pub struct Look {
    files: Files,
    stamps: Stamps,
}

impl Look {
    /// Reads what has changed since then. Blocking.
    pub fn again(&self, root: &Path) -> Result<Self> {
        ensure!(root.is_dir(), "FOLDER_GONE: {} is not a folder", root.display());
        let (files, stamps) = project::look(root, &self.files, &self.stamps)?;
        Ok(Self { files, stamps })
    }

    /// Different whenever any file is.
    pub fn key(&self) -> String {
        key(&self.files)
    }

    /// The content of one file, as a hash.
    pub fn hash(&self, file: &str) -> Option<&str> {
        self.files.get(file).map(|e| e.hash.as_str())
    }

    /// A command for the project as it is now. `secrets` tells whether files that
    /// look like passwords may leave this PC.
    pub fn sent(&self, root: &Path, line: &str, secrets: bool) -> Sent {
        let (held, files): (Files, Files) = self.files.clone().into_iter().partition(|(f, _)| !secrets && project::secret(f));
        Sent { root: root.into(), line: line.into(), files, get: vec![], shift: false, held: held.into_keys().collect(), steps: vec![], quiet: false }
    }
}

/// Reads the project. See [`Look::sent`] for `secrets`.
pub async fn prepare(root: &Path, line: &str, get: &[String], secrets: bool) -> Result<Sent> {
    let root = std::path::absolute(root)?;
    let get: Vec<String> = get.iter().map(|g| g.replace('\\', "/").trim_end_matches('/').to_string()).collect();
    for g in &get {
        project::inside(&root, g)?;
    }
    let r = root.clone();
    let look = blocking(move || Look::default().again(&r)).await?;
    Ok(Sent { get, ..look.sent(&root, line, secrets) })
}

/// The same for a folder that [`crate::shift::pack`] has filled.
pub async fn prepare_shift(parcel: &Path, title: &str) -> Result<Sent> {
    Ok(Sent { shift: true, ..prepare(parcel, title, &[], true).await? })
}

/// Runs a command that ends with us. Returns its exit code.
pub async fn remote(way: Way<'_>, peer: &Peer, sent: &Sent, screen: &mut impl Screen) -> Result<i32> {
    let mut s = send(way, peer, sent, None, screen).await?;
    receive_back(&mut s, sent, screen).await
}

/// Starts a command that goes on without us. See [`task::fetch`] for its result.
pub async fn start(way: Way<'_>, peer: &Peer, sent: &Sent, id: &str, screen: &mut impl Screen) -> Result<()> {
    let mut s = send(way, peer, sent, Some(id.into()), screen).await?;
    ensure!(matches!(next(&mut s).await?, Reply::Ok), "unexpected reply");
    Ok(())
}

async fn send(way: Way<'_>, peer: &Peer, sent: &Sent, task: Option<String>, screen: &mut impl Screen) -> Result<Stream> {
    let Sent { root, line, files, get, shift, held, steps, quiet } = sent;
    let mut id = blake3::Hasher::new();
    id.update(way.home().identity()?.fingerprint().to_string().as_bytes());
    id.update(root.to_string_lossy().to_lowercase().as_bytes());
    let run = Run {
        project: id.finalize().to_hex()[..32].to_string(),
        line: line.clone(),
        files: files.len() as u32,
        get: get.clone(),
        task,
        shift: *shift,
        steps: steps.clone(),
        quiet: *quiet,
    };
    let (mut s, _) = way.open(peer, OpenKind::Run(run)).await.context(NotStarted)?;
    let begin = |need: usize, bytes| {
        screen.note(Note::Sent { files: need, of: files.len(), bytes });
        if !held.is_empty() {
            screen.note(Note::Held(held));
        }
    };
    send_files(&mut s, root, files, begin, |_| {}).await?;
    Ok(s)
}

/// Lists files of `root` and sends those that the other side asks for. `begin` gets
/// their number and size, `progress` the bytes sent so far.
pub(crate) async fn send_files(s: &mut dyn Wire, root: &Path, files: &Files, begin: impl FnOnce(usize, u64), mut progress: impl FnMut(u64)) -> Result<()> {
    let mut list = Packer::new(s)?;
    for (name, e) in files {
        list.write(&frame::encode(&info(name, e))?).await?;
    }
    list.finish().await?;
    let names: Vec<_> = files.iter().collect();
    let mut need = vec![];
    loop {
        match next(s).await? {
            Reply::Need(part) if part.is_empty() => break,
            Reply::Need(part) => need.extend(part),
            _ => bail!("unexpected reply"),
        }
    }
    let mut queue = Vec::with_capacity(need.len());
    for i in need {
        let (name, e) = names.get(i as usize).context("unexpected file number")?;
        queue.push((root.join(name), e.size));
    }
    begin(queue.len(), queue.iter().map(|(_, size)| size).sum());
    // Small files are read ahead, because opening one often takes longer than
    // sending it.
    let (tx, mut ready) = mpsc::channel(1);
    tokio::task::spawn_blocking(move || {
        for part in queue.chunks(READERS) {
            let read = project::parallel(part, |(path, size)| if *size > SMALL { Ok(None) } else { fs::read(path).map(Some) });
            if tx.blocking_send(part.iter().cloned().zip(read).collect::<Vec<_>>()).is_err() {
                return;
            }
        }
    });
    let mut to = Packer::new(s)?;
    let mut done = 0;
    while let Some(part) = ready.recv().await {
        for ((path, size), small) in part {
            let changed = || format!("{} was changed during the transfer, try again", path.display());
            match small.with_context(|| format!("reading {}", path.display()))? {
                Some(data) => {
                    ensure!(data.len() as u64 == size, changed());
                    to.write(&data).await?;
                }
                None => {
                    let mut f = File::open(&path).await?;
                    ensure!(f.metadata().await?.len() == size, changed());
                    to.copy(&mut f, size).await?;
                }
            }
            done += size;
            progress(done);
        }
    }
    to.finish().await
}

pub(crate) async fn receive_back(s: &mut Stream, sent: &Sent, screen: &mut impl Screen) -> Result<i32> {
    let root = &sent.root;
    let mut code = None;
    let mut received = 0;
    loop {
        match next(s).await? {
            Reply::Output { bytes } => {
                ensure!(bytes <= 1 << 20, "too much output at once");
                let mut buf = vec![0; bytes as usize];
                timeout(HEARTBEAT_LIMIT, s.read_exact(&mut buf)).await.context("the other PC went silent")??;
                screen.output(&buf)?;
            }
            Reply::Step { step, code, ms, whole, bytes } => {
                ensure!(bytes <= MAX_STEP as u64, "too much output at once");
                let mut output = vec![0; bytes as usize];
                timeout(HEARTBEAT_LIMIT, s.read_exact(&mut output)).await.context("the other PC went silent")??;
                screen.step(Ended { step: step as usize, code, ms, output, whole })?;
            }
            Reply::Exit { code: c, steps } => {
                code = Some(c);
                if !steps.is_empty() {
                    screen.note(Note::Steps(&steps));
                }
            }
            Reply::Files(count) => {
                let list = read_list(s, root, count).await?;
                if screen.keeps_files() {
                    received = receive_changed(s, sent, list, screen).await?;
                } else {
                    ask_for(s, &[]).await?;
                    received = count;
                }
            }
            Reply::Ok => break,
            _ => bail!("unexpected reply"),
        }
    }
    if received > 0 {
        screen.note(Note::Received(received));
    }
    code.context("the other PC did not report a result")
}

/// Receives files that a command has changed, except those that are the same here.
/// Returns their number.
async fn receive_changed(s: &mut dyn Wire, sent: &Sent, list: Files, screen: &mut impl Screen) -> Result<u32> {
    let Sent { root, files, get, .. } = sent;
    let asked = |f: &str| get.iter().any(|g| f == g || f.starts_with(&format!("{g}/")));
    let all: Vec<(String, Entry, bool)> = list.into_iter().map(|(name, e)| (name.clone(), e, asked(&name))).collect();
    let (r, look) = (root.clone(), all.clone());
    let have = busy(s, blocking(move || {
        let read = |(name, e, asked): &(String, Entry, bool)| {
            let p = project::inside(&r, name)?;
            match fs::metadata(&p) {
                Err(_) => Ok(None),
                // It is replaced anyway.
                Ok(m) if *asked && m.len() != e.size => Ok(Some(Entry { size: m.len(), hash: String::new() })),
                Ok(_) => project::entry(&p).map(Some),
            }
        };
        project::parallel(&look, read).into_iter().collect::<Result<Vec<_>>>()
    }))
    .await?;
    let (mut need, mut coming) = (vec![], vec![]);
    for (i, ((name, e, asked), have)) in all.iter().zip(have).enumerate() {
        if have.as_ref() == Some(e) {
            continue;
        }
        let to = project::inside(root, name)?;
        let edited = have.is_some() && !asked && have.as_ref() != files.get(name);
        // What was asked for can simply be asked for again after a crash.
        let direct = *asked && have.is_none();
        need.push(i as u32);
        coming.push((if edited { beside(&to, name, screen)? } else { to }, e.size, direct));
    }
    ask_for(s, &need).await?;
    receive_contents(s, coming).await?;
    Ok(need.len() as u32)
}

/// Where the other version of a file goes that was edited here in the meantime.
fn beside(to: &Path, name: &str, screen: &mut impl Screen) -> Result<PathBuf> {
    let mut other = to.file_name().context("no name")?.to_os_string();
    other.push(".from-other-pc");
    screen.note(Note::Kept { file: name, other: &other.to_string_lossy() });
    Ok(to.with_file_name(other))
}

pub(crate) async fn next(s: &mut dyn Wire) -> Result<Reply> {
    loop {
        let reply = timeout(HEARTBEAT_LIMIT, frame::read::<Reply>(s))
            .await
            .context("the other PC went silent")?
            .context("the other PC closed the connection")?;
        match reply {
            Reply::Running => {}
            Reply::Error(e) => bail!(e),
            r => return Ok(r),
        }
    }
}

/// Runs the command on this PC, as if usync were not there.
pub async fn local(root: &Path, line: &str) -> Result<i32> {
    Ok(shell(line, root).status().await?.code().unwrap_or(1))
}

/// Why a command should run on the other PC now, if it should.
pub fn overloaded(here: &SystemInfo, there: &SystemInfo) -> Option<String> {
    const LOW_RAM: u64 = 2_000_000_000;
    if here.ram_available < LOW_RAM && there.ram_available > here.ram_available + LOW_RAM / 2 {
        return Some(format!("only {:.1} GB of memory free here", here.ram_available as f64 / 1e9));
    }
    (here.cpu_load > 60.0 && there.cpu_load < here.cpu_load - 20.0 && there.ram_available > LOW_RAM / 2)
        .then(|| format!("the processor here is {:.0} % busy", here.cpu_load))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Notes(Vec<String>);

    impl Screen for Notes {
        fn output(&mut self, _: &[u8]) -> Result<()> {
            Ok(())
        }

        fn note(&mut self, n: Note) {
            if let Note::Kept { file, other } = n {
                self.0.push(format!("{file} -> {other}"));
            }
        }
    }

    fn put(root: &Path, files: &[(&str, &str)]) -> Files {
        for (name, text) in files {
            let p = root.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        files.iter().map(|(n, _)| (n.to_string(), project::entry(&root.join(n)).unwrap())).collect()
    }

    #[tokio::test]
    async fn only_changed_files_come_back_and_edited_ones_stay() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let read = |name: &str| fs::read_to_string(here.path().join(name)).unwrap();
        let big = "0123456789".repeat(300_000);
        let files = put(here.path(), &[("formatted.ts", "a"), ("edited.ts", "a")]);
        put(here.path(), &[("edited.ts", "mine"), ("dist/same.js", "same"), ("dist/old.js", "old"), ("dist/size.js", "longer")]);
        let back = put(there.path(), &[
            ("formatted.ts", "b"), ("edited.ts", "theirs"), ("new/file.ts", "new"),
            ("dist/same.js", "same"), ("dist/old.js", "new"), ("dist/size.js", ""), ("dist/big.js", &big),
        ]);
        let sent = Sent { root: here.path().into(), line: String::new(), files, get: vec!["dist".into()], shift: false, held: vec![], steps: vec![], quiet: false };
        let (mut a, mut b) = tokio::io::duplex(1000);
        let mut notes = Notes::default();
        let begin = |need, _| assert_eq!(need, 6);
        let (sending, received) = tokio::join!(send_files(&mut a, there.path(), &back, begin, |_| {}), async {
            let list = read_list(&mut b, here.path(), back.len() as u32).await?;
            receive_changed(&mut b, &sent, list, &mut notes).await
        });
        sending.unwrap();
        assert_eq!(received.unwrap(), 6);
        assert_eq!(["formatted.ts", "edited.ts", "edited.ts.from-other-pc", "new/file.ts", "dist/old.js", "dist/size.js"].map(read), ["b", "mine", "theirs", "new", "new", ""]);
        assert!(read("dist/big.js") == big);
        assert_eq!(notes.0, ["edited.ts -> edited.ts.from-other-pc"]);
        assert_eq!(fs::read_dir(here.path()).unwrap().count(), 5, "something temporary was left");
    }

    #[tokio::test]
    async fn a_project_is_sent_once_and_repaired_when_it_differs() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let files = put(here.path(), &[("a", "1"), ("b/c", "2"), ("d", "3")]);
        for expected in [3, 0, 1] {
            let seen = (files.clone(), project::stamps(there.path(), &files));
            if expected == 1 {
                // As after a command that has changed a file without its size.
                std::thread::sleep(std::time::Duration::from_millis(20));
                put(there.path(), &[("d", "x")]);
            }
            let (mut a, mut b) = tokio::io::duplex(1000);
            let begin = |need, _| assert_eq!(need, expected);
            let (sending, receiving) = tokio::join!(send_files(&mut a, here.path(), &files, begin, |_| {}), async {
                let list = read_list(&mut b, there.path(), 3).await?;
                fetch_missing(&mut b, there.path(), &list, seen).await
            });
            sending.unwrap();
            receiving.unwrap();
            assert_eq!(fs::read_to_string(there.path().join("d")).unwrap(), "3");
        }
    }

    #[test]
    fn work_moves_only_when_it_helps() {
        let pc = |load: f32, gb: u64| SystemInfo { cpu: "".into(), threads: 4, ram_total: 16 << 30, ram_available: gb << 30, cpu_load: load };
        assert!(overloaded(&pc(10.0, 8), &pc(5.0, 8)).is_none());
        assert!(overloaded(&pc(90.0, 8), &pc(5.0, 8)).is_some());
        assert!(overloaded(&pc(90.0, 8), &pc(85.0, 8)).is_none());
        assert!(overloaded(&pc(90.0, 8), &pc(5.0, 0)).is_none());
        assert!(overloaded(&pc(10.0, 1), &pc(5.0, 6)).is_some());
        assert!(overloaded(&pc(10.0, 1), &pc(5.0, 1)).is_none());
    }
}
