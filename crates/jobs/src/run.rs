//! Runs a command line in a copy of the current folder on the other PC. Its
//! output appears here, and files it created or changed come back.
use crate::{
    project::{self, Entry, Files, Stamps},
    task,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::Command,
    sync::mpsc,
    task::JoinSet,
    time::{interval, timeout},
};
use usync_core::{
    job::Group,
    protocol::{FileInfo, OpenKind, Reply, Run, HEARTBEAT, HEARTBEAT_LIMIT},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_net::{client::Way, frame, Stream};

const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
/// Files up to this size pass through memory instead of being streamed.
const SMALL: u64 = 1 << 20;
/// Files written at the same time. Virus scanners make each one slow.
const WRITERS: usize = 16;
/// Keeps a `Need` message below the frame limit.
const NEED_CHUNK: usize = 5000;

fn info(path: &str, e: &Entry) -> FileInfo {
    FileInfo { path: path.into(), size: e.size, hash: e.hash.clone() }
}

fn shell(line: &str, dir: &Path) -> Command {
    let mut c = Command::from(usync_core::job::command("cmd.exe"));
    // With /s, cmd removes exactly the outer quotes and keeps the rest as typed.
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\"")).current_dir(dir).kill_on_drop(true);
    c
}

/// Waits for `work` while telling the client that we are alive. Fails if the
/// client leaves, which ends the work.
pub(crate) async fn busy<T>(s: &mut Stream, work: impl Future<Output = Result<T>>) -> Result<T> {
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

/// Copies exactly `bytes`, and fails when the other side stops moving.
async fn copy(r: &mut (impl AsyncRead + Unpin), w: &mut (impl AsyncWrite + Unpin), mut bytes: u64) -> Result<()> {
    let mut buf = vec![0; 256 * 1024];
    while bytes > 0 {
        let want = bytes.min(buf.len() as u64) as usize;
        let step = async {
            let n = r.read(&mut buf[..want]).await?;
            ensure!(n > 0, "the transfer ended early");
            w.write_all(&buf[..n]).await?;
            Ok(n as u64)
        };
        bytes -= timeout(HEARTBEAT_LIMIT, step).await.context("the transfer stalled")??;
    }
    w.flush().await?;
    Ok(())
}

/// Receives one file and puts it in place only when complete.
async fn receive(s: &mut (impl AsyncRead + Unpin), to: &Path, size: u64) -> Result<()> {
    let dir = to.parent().context("no folder")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::Builder::new().prefix(".usync-").tempfile_in(dir)?;
    copy(s, &mut File::from_std(tmp.reopen()?), size).await?;
    tmp.persist(to).with_context(|| format!("writing {}", to.display()))?;
    Ok(())
}

/// Agent side.
pub async fn serve(home: &Home, s: &mut Stream, run: Run) -> Result<()> {
    let config = home.config()?;
    ensure!(config.helper, "HELPER_OFF: {} does not work for other PCs, turn it on there in Settings", config.name);
    ensure!(run.project.len() == 32 && run.project.bytes().all(|b| b.is_ascii_hexdigit()), "bad project id");
    let base = home.path().join("workspaces").join(&run.project);
    let root = base.join("files");
    fs::create_dir_all(&root)?;
    let lock = task::lock(&base)?;
    task::ensure_collected(&base)?;
    frame::write(s, &Reply::Ok).await?;

    let mut wanted = Files::new();
    for _ in 0..run.files {
        let f: FileInfo = timeout(HEARTBEAT_LIMIT, frame::read(s)).await.context("the transfer stalled")??;
        project::inside(&root, &f.path)?;
        wanted.insert(f.path, Entry { size: f.size, hash: f.hash });
    }
    // Remove what we once had from the project and what is gone there now.
    let known_file = base.join("known.json");
    let known: BTreeSet<String> = fs::read(&known_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for old in known.iter().filter(|k| !wanted.contains_key(*k)) {
        let _ = fs::remove_file(project::inside(&root, old)?);
    }
    // Written before the files arrive, so that an interruption loses nothing.
    let all: BTreeSet<&String> = known.iter().chain(wanted.keys()).collect();
    fs::write(&known_file, serde_json::to_vec(&all)?)?;

    let (r, w) = (root.clone(), wanted.clone());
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
        let to = project::inside(&root, name)?;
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

    let (r, w) = (root.clone(), wanted.clone());
    let stamps = busy(s, blocking(move || Ok(project::stamps(&r, &w)))).await?;
    if let Some(id) = run.task {
        task::start(home, &base, lock, id, run.line, run.get, wanted, stamps)?;
        return frame::write(s, &Reply::Ok).await;
    }
    println!("running for a paired PC: {}", run.line);
    let code = execute(s, &run.line, &root).await?;
    println!("  ended with code {code}");

    send_back(s, &base, &wanted, stamps, &run.get, code).await
}

/// Sends the exit code and every file that differs from what was received.
pub(crate) async fn send_back(
    s: &mut Stream,
    base: &Path,
    wanted: &Files,
    stamps: Stamps,
    get: &[String],
    code: i32,
) -> Result<()> {
    let root = base.join("files");
    let (r, w) = (root.clone(), wanted.clone());
    let after = busy(s, blocking(move || project::scan_after(&r, &w, &stamps))).await?;
    let all: BTreeSet<&String> = wanted.keys().chain(after.keys()).collect();
    fs::write(base.join("known.json"), serde_json::to_vec(&all)?)?;
    let mut back: Files = after.into_iter().filter(|(n, e)| wanted.get(n) != Some(e)).collect();
    for g in get {
        let (p, r) = (project::inside(&root, g)?, root.clone());
        back.extend(busy(s, blocking(move || collect(&r, &p))).await?);
    }
    frame::write(s, &Reply::Exit { code }).await?;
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

/// A running command line with everything it starts.
pub(crate) struct Running {
    child: tokio::process::Child,
    group: Option<Group>,
    output: mpsc::Receiver<Vec<u8>>,
}

pub(crate) enum Event {
    Output(Vec<u8>),
    Ended(i32),
}

impl Running {
    pub(crate) fn start(line: &str, dir: &Path) -> Result<Self> {
        let (mut reader, writer) = std::io::pipe()?;
        let child = {
            let mut c = shell(line, dir);
            c.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
            c.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | usync_core::job::no_window());
            c.spawn().context("starting cmd.exe")?
            // Dropping the command closes our copies of the pipe's writing end.
        };
        // Holds everything the command starts, so nothing outlives it.
        let group = Group::new()?;
        if let Some(h) = child.raw_handle() {
            // Fails only if the command has already ended.
            let _ = group.add(h);
        }
        let (tx, output) = mpsc::channel::<Vec<u8>>(16);
        std::thread::spawn(move || {
            let mut buf = vec![0; 32 * 1024];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                if tx.blocking_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, group: Some(group), output })
    }

    /// The next output or the end. This can be dropped and called again without losing anything.
    pub(crate) async fn next(&mut self) -> Result<Event> {
        loop {
            tokio::select! {
                biased;
                out = self.output.recv() => return Ok(match out {
                    Some(b) => Event::Output(b),
                    None => Event::Ended(self.child.wait().await?.code().unwrap_or(1)),
                }),
                // Whatever the command left running would keep the output open.
                r = self.child.wait(), if self.group.is_some() => {
                    r?;
                    self.group.take();
                }
            }
        }
    }
}

pub(crate) async fn send_output(s: &mut Stream, b: &[u8]) -> Result<()> {
    frame::write(s, &Reply::Output { bytes: b.len() as u64 }).await?;
    s.write_all(b).await?;
    s.flush().await?;
    Ok(())
}

async fn execute(s: &mut Stream, line: &str, dir: &Path) -> Result<i32> {
    let mut running = Running::start(line, dir)?;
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
}

pub enum Note<'a> {
    /// The project is there. Only changed files had to be sent.
    Sent { files: usize, of: usize, bytes: u64 },
    /// This file was also changed here, so both versions are kept.
    Kept { file: &'a str, other: &'a str },
    /// So many changed files came back.
    Received(u32),
}

/// A command and the project as it was sent, which is needed to place the
/// result later.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Sent {
    root: PathBuf,
    line: String,
    files: Files,
    get: Vec<String>,
}

/// Reads the project.
pub async fn prepare(root: &Path, line: &str, get: &[String]) -> Result<Sent> {
    let root = std::path::absolute(root)?;
    ensure!(root.is_dir(), "FOLDER_GONE: {} is not a folder", root.display());
    let get: Vec<String> = get.iter().map(|g| g.replace('\\', "/").trim_end_matches('/').to_string()).collect();
    for g in &get {
        project::inside(&root, g)?;
    }
    let r = root.clone();
    let files = blocking(move || project::scan(&r)).await?;
    Ok(Sent { root, line: line.into(), files, get })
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
    let Sent { root, line, files, get } = sent;
    let mut id = blake3::Hasher::new();
    id.update(way.home().identity()?.fingerprint().to_string().as_bytes());
    id.update(root.to_string_lossy().to_lowercase().as_bytes());
    let run = Run {
        project: id.finalize().to_hex()[..32].to_string(),
        line: line.clone(),
        files: files.len() as u32,
        get: get.clone(),
        task,
    };
    let (mut s, _) = way.open(peer, OpenKind::Run(run)).await.context(NotStarted)?;
    for (name, e) in files {
        frame::write(&mut s, &info(name, e)).await?;
    }
    let names: Vec<_> = files.iter().collect();
    let mut need = vec![];
    loop {
        match next(&mut s).await? {
            Reply::Need(part) if part.is_empty() => break,
            Reply::Need(part) => need.extend(part),
            _ => bail!("unexpected reply"),
        }
    }
    let total: u64 = need.iter().filter_map(|i| names.get(*i as usize)).map(|(_, e)| e.size).sum();
    screen.note(Note::Sent { files: need.len(), of: files.len(), bytes: total });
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
                copy(&mut f, &mut s, size).await?;
            }
        }
    }
    s.flush().await?;
    Ok(s)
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
            Reply::Exit { code: c } => code = Some(c),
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

async fn next(s: &mut Stream) -> Result<Reply> {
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
