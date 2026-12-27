//! Runs a command line in a copy of the current folder on the other PC. Its
//! output appears here, and files it created or changed come back.
use crate::{
    project::{self, Entry, Files, Stamps},
    task,
    worker::{shell, Event, Running, Work},
    Wire,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    future::Future,
    path::{Path, PathBuf},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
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
    frame::{self, copy},
    Stream,
};

/// Files up to this size pass through memory instead of being streamed.
const SMALL: u64 = 1 << 20;
/// Files written at the same time. Virus scanners make each one slow.
const WRITERS: usize = 16;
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

/// Receives one file and puts it in place only when complete.
async fn receive(s: &mut (impl AsyncRead + Unpin + ?Sized), to: &Path, size: u64) -> Result<()> {
    let dir = to.parent().context("no folder")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::Builder::new().prefix(".usync-").tempfile_in(dir)?;
    copy(s, &mut File::from_std(tmp.reopen()?), size).await?;
    tmp.persist(to).with_context(|| format!("writing {}", to.display()))?;
    Ok(())
}

/// Reads which files the client has.
pub(crate) async fn read_list(s: &mut dyn Wire, root: &Path, count: u32) -> Result<Files> {
    let mut wanted = Files::new();
    for _ in 0..count {
        let f: FileInfo = timeout(HEARTBEAT_LIMIT, frame::read(s)).await.context("the transfer stalled")??;
        project::inside(root, &f.path)?;
        wanted.insert(f.path, Entry { size: f.size, hash: f.hash });
    }
    Ok(wanted)
}

/// Asks for the files that differ from those in `root`, and receives them.
pub(crate) async fn fetch_missing(s: &mut dyn Wire, root: &Path, wanted: &Files) -> Result<()> {
    let (r, w) = (root.to_path_buf(), wanted.clone());
    let need = busy(s, blocking(move || {
        let differs = |(name, e): (&String, &Entry)| {
            let p = r.join(name);
            // The size is quicker to compare than the content.
            fs::metadata(&p).map_or(true, |m| m.len() != e.size) || project::entry(&p).map_or(true, |have| have != *e)
        };
        Ok(w.iter().enumerate().filter(|(_, f)| differs(*f)).map(|(i, _)| i as u32).collect::<Vec<_>>())
    }))
    .await?;
    for part in need.chunks(NEED_CHUNK) {
        frame::write(s, &Reply::Need(part.to_vec())).await?;
    }
    frame::write(s, &Reply::Need(vec![])).await?;
    let names: Vec<_> = wanted.iter().collect();
    let mut writes = JoinSet::new();
    for i in need {
        let (name, e) = names[i as usize];
        let to = project::inside(root, name)?;
        if e.size > SMALL {
            receive(s, &to, e.size).await?;
            continue;
        }
        let mut data = vec![0; e.size as usize];
        timeout(HEARTBEAT_LIMIT, s.read_exact(&mut data)).await.context("the transfer stalled")??;
        if writes.len() >= WRITERS {
            writes.join_next().await.context("no writer")???;
        }
        // Half a file after a crash is no problem here: the next run compares
        // the content and sends it again.
        writes.spawn_blocking(move || {
            fs::create_dir_all(to.parent().context("no folder")?)?;
            fs::write(&to, data).with_context(|| format!("writing {}", to.display()))
        });
    }
    while let Some(r) = writes.join_next().await {
        r??;
    }
    Ok(())
}

/// Agent side.
pub(crate) async fn serve(home: &Home, s: &mut dyn Wire, run: Run) -> Result<()> {
    ensure!(run.project.len() == 32 && run.project.bytes().all(|b| b.is_ascii_hexdigit()), "bad project id");
    ensure!(run.task.is_some() || !run.shift && !run.quiet && run.steps.is_empty(), "this goes on without the client");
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
    for old in known.iter().filter(|k| !wanted.contains_key(*k)) {
        let _ = fs::remove_file(project::inside(&root, old)?);
    }
    // Written before the files arrive, so that an interruption loses nothing.
    let all: BTreeSet<&String> = known.iter().chain(wanted.keys()).collect();
    fs::write(&known_file, serde_json::to_vec(&all)?)?;

    fetch_missing(s, &root, &wanted).await?;

    let (r, w) = (root.clone(), wanted.clone());
    let stamps = busy(s, blocking(move || Ok(project::stamps(&r, &w)))).await?;
    if let Some(id) = run.task.clone() {
        task::start(home, &base, lock, id, Run { task: None, ..run }, wanted, stamps)?;
        return frame::write(s, &Reply::Ok).await;
    }
    println!("running for a paired PC: {}", run.line);
    let code = execute(home, s, run.line, &root).await?;
    println!("  ended with code {code}");

    send_back(s, &base, &wanted, stamps, &run.get, Reply::Exit { code, steps: vec![] }, false).await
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
    let mut back: Files = after.into_iter().filter(|(n, e)| wanted.get(n) != Some(e)).collect();
    for g in get {
        let (p, r) = (project::inside(&root, g)?, root.clone());
        back.extend(busy(s, blocking(move || collect(&r, &p))).await?);
    }
    frame::write(s, &end).await?;
    for (name, e) in &back {
        frame::write(s, &Reply::File(info(name, e))).await?;
        copy(&mut File::open(root.join(name)).await?, s, e.size).await?;
    }
    frame::write(s, &Reply::Ok).await?;
    Ok(())
}

/// A requested file, or all files of a requested folder, even if ignored.
fn collect(root: &Path, path: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(p) = todo.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            for e in fs::read_dir(&p)? {
                todo.push(e?.path());
            }
        } else if m.is_file() {
            if let Some(name) = p.strip_prefix(root)?.to_str() {
                files.insert(name.replace('\\', "/"), project::entry(&p)?);
            }
        }
    }
    Ok(files)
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

/// Attached to errors that happened before the command could do anything.
#[derive(Debug)]
pub struct NotStarted;

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the command was not started on the other PC")
    }
}

/// Where the client shows what happens.
pub trait Screen: Send {
    fn output(&mut self, b: &[u8]) -> Result<()>;
    fn note(&mut self, n: Note);
    /// Whether files that the command has changed there are put into the project.
    fn keeps_files(&self) -> bool {
        true
    }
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

/// Lists files of `root` and sends those that the server asks for. `begin` gets
/// their number and size, `progress` the bytes sent so far.
pub(crate) async fn send_files(s: &mut Stream, root: &Path, files: &Files, begin: impl FnOnce(usize, u64), mut progress: impl FnMut(u64)) -> Result<()> {
    for (name, e) in files {
        frame::write(s, &info(name, e)).await?;
    }
    let names: Vec<_> = files.iter().collect();
    let mut need = vec![];
    loop {
        match next(s).await? {
            Reply::Need(part) if part.is_empty() => break,
            Reply::Need(part) => need.extend(part),
            _ => bail!("unexpected reply"),
        }
    }
    let total: u64 = need.iter().filter_map(|i| names.get(*i as usize)).map(|(_, e)| e.size).sum();
    begin(need.len(), total);
    // Small files are read ahead, because opening one often takes longer than
    // sending it.
    let mut queue = Vec::with_capacity(need.len());
    for i in need {
        let (name, e) = names.get(i as usize).context("unexpected file number")?;
        queue.push((root.join(name), e.size));
    }
    let (tx, mut ready) = mpsc::channel(256);
    tokio::task::spawn_blocking(move || {
        for (path, size) in queue {
            let small = if size > SMALL { Ok(None) } else { fs::read(&path).map(Some) };
            if tx.blocking_send((path, size, small)).is_err() {
                return;
            }
        }
    });
    let mut done = 0;
    while let Some((path, size, small)) = ready.recv().await {
        let changed = || format!("{} was changed during the transfer, try again", path.display());
        match small.with_context(|| format!("reading {}", path.display()))? {
            Some(data) => {
                ensure!(data.len() as u64 == size, changed());
                timeout(HEARTBEAT_LIMIT, s.write_all(&data)).await.context("the transfer stalled")??;
            }
            None => {
                let mut f = File::open(&path).await?;
                ensure!(f.metadata().await?.len() == size, changed());
                copy(&mut f, s, size).await?;
            }
        }
        done += size;
        progress(done);
    }
    s.flush().await?;
    Ok(())
}

pub(crate) async fn receive_back(s: &mut Stream, sent: &Sent, screen: &mut impl Screen) -> Result<i32> {
    let Sent { root, files, get, .. } = sent;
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
            Reply::Exit { code: c, steps } => {
                code = Some(c);
                if !steps.is_empty() {
                    screen.note(Note::Steps(&steps));
                }
            }
            Reply::File(f) if !screen.keeps_files() => {
                copy(s, &mut tokio::io::sink(), f.size).await?;
                received += 1;
            }
            Reply::File(f) => {
                let asked = get.iter().any(|g| f.path == *g || f.path.starts_with(&format!("{g}/")));
                let to = place(root, &f, files.get(&f.path), asked, screen)?;
                receive(s, &to, f.size).await?;
                received += 1;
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

/// Where a returned file goes. A file that was edited here in the meantime is
/// kept, and the other version is saved next to it.
fn place(root: &Path, f: &FileInfo, sent: Option<&Entry>, asked: bool, screen: &mut impl Screen) -> Result<PathBuf> {
    let to = project::inside(root, &f.path)?;
    if asked || !to.exists() {
        return Ok(to);
    }
    let have = project::entry(&to)?;
    if sent == Some(&have) || have.hash == f.hash {
        return Ok(to);
    }
    let mut name = to.file_name().context("no name")?.to_os_string();
    name.push(".from-other-pc");
    screen.note(Note::Kept { file: &f.path, other: &name.to_string_lossy() });
    Ok(to.with_file_name(name))
}

pub(crate) async fn next(s: &mut Stream) -> Result<Reply> {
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
