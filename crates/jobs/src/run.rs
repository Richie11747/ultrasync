//! Runs a command line in a copy of the current folder on the other PC. Its
//! output appears here, and files it created or changed come back.
use crate::{
    project::{self, Entry, Files},
    remote::copy,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    future::Future,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    sync::mpsc,
    time::{interval, timeout},
};
use tokio_rustls::server::TlsStream;
use usync_core::{
    job::Group,
    protocol::{FileInfo, OpenKind, Reply, Run, HEARTBEAT, HEARTBEAT_LIMIT},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_net::{client, frame};

const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
/// Keeps a `Need` message below the frame limit.
const NEED_CHUNK: usize = 5000;

fn info(path: &str, e: &Entry) -> FileInfo {
    FileInfo { path: path.into(), size: e.size, hash: e.hash.clone() }
}

fn shell(line: &str, dir: &Path) -> Command {
    let mut c = Command::new("cmd.exe");
    // With /s, cmd removes exactly the outer quotes and keeps the rest as typed.
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\"")).current_dir(dir).kill_on_drop(true);
    c
}

/// Waits for `work` while telling the client that we are alive. Fails if the
/// client leaves, which ends the work.
async fn busy<T>(s: &mut TlsStream<TcpStream>, work: impl Future<Output = Result<T>>) -> Result<T> {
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

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

/// Receives one file and puts it in place only when complete.
async fn receive(s: &mut (impl tokio::io::AsyncRead + Unpin), to: &Path, size: u64) -> Result<()> {
    let dir = to.parent().context("no folder")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::Builder::new().prefix(".usync-").tempfile_in(dir)?;
    copy(s, &mut File::from_std(tmp.reopen()?), size).await?;
    tmp.persist(to).with_context(|| format!("writing {}", to.display()))?;
    Ok(())
}

/// Agent side.
pub async fn serve(home: &Home, s: &mut TlsStream<TcpStream>, run: Run) -> Result<()> {
    let config = home.config()?;
    ensure!(config.commands, "commands are not allowed there; run `usync commands on` on {}", config.name);
    ensure!(run.project.len() == 32 && run.project.bytes().all(|b| b.is_ascii_hexdigit()), "bad project id");
    let base = home.path().join("workspaces").join(&run.project);
    let root = base.join("files");
    fs::create_dir_all(&root)?;
    let lock = fs::File::create(base.join("lock"))?;
    ensure!(lock.try_lock().is_ok(), "another command is still running in this project there");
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
    for i in need {
        let (name, e) = names[i as usize];
        receive(s, &project::inside(&root, name)?, e.size).await?;
    }

    println!("running for a paired PC: {}", run.line);
    let code = execute(s, &run.line, &root).await?;
    println!("  ended with code {code}");

    let r = root.clone();
    let after = busy(s, blocking(move || project::scan(&r))).await?;
    let all: BTreeSet<&String> = wanted.keys().chain(after.keys()).collect();
    fs::write(&known_file, serde_json::to_vec(&all)?)?;
    let mut back: Files = after.into_iter().filter(|(n, e)| wanted.get(n) != Some(e)).collect();
    for g in &run.get {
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

async fn execute(s: &mut TlsStream<TcpStream>, line: &str, dir: &Path) -> Result<i32> {
    let (mut reader, writer) = std::io::pipe()?;
    let mut child = {
        let mut c = shell(line, dir);
        c.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
        c.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
        c.spawn().context("starting cmd.exe")?
        // Dropping the command closes our copies of the pipe's writing end.
    };
    // Holds everything the command starts, so nothing outlives it.
    let mut group = Some(Group::new()?);
    if let (Some(g), Some(h)) = (&group, child.raw_handle()) {
        // Fails only if the command has already ended.
        let _ = g.add(h);
    }
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut buf = vec![0; 32 * 1024];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            if tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut tick = interval(HEARTBEAT);
    let mut code = None;
    let mut open = true;
    while open || code.is_none() {
        tokio::select! {
            out = rx.recv(), if open => match out {
                Some(b) => {
                    frame::write(s, &Reply::Output { bytes: b.len() as u64 }).await?;
                    s.write_all(&b).await?;
                    s.flush().await?;
                }
                None => open = false,
            },
            status = child.wait(), if code.is_none() => {
                code = Some(status?.code().unwrap_or(1));
                group.take();
            }
            _ = tick.tick() => frame::write(s, &Reply::Running).await?,
            _ = s.read_u8() => bail!("the other PC left, the command was ended"),
        }
    }
    Ok(code.unwrap_or(1))
}

/// Attached to errors that happened before the command could do anything.
#[derive(Debug)]
pub struct NotStarted;

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the command was not started on the other PC")
    }
}

/// Client side. Returns the exit code of the command.
pub async fn remote(home: &Home, peer: &Peer, root: &Path, line: &str, get: &[String]) -> Result<i32> {
    let root = std::path::absolute(root)?;
    let r = root.clone();
    let files = blocking(move || project::scan(&r)).await?;
    let mut id = blake3::Hasher::new();
    id.update(home.identity()?.fingerprint().to_string().as_bytes());
    id.update(root.to_string_lossy().to_lowercase().as_bytes());
    let get: Vec<String> = get.iter().map(|g| g.replace('\\', "/").trim_end_matches('/').to_string()).collect();
    for g in &get {
        project::inside(&root, g)?;
    }
    let run = Run {
        project: id.finalize().to_hex()[..32].to_string(),
        line: line.into(),
        files: files.len() as u32,
        get: get.clone(),
    };
    let (mut s, _) = client::open(home, peer, OpenKind::Run(run)).await.context(NotStarted)?;
    for (name, e) in &files {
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
    eprintln!("usync: {} (sent {} of {} files, {:.1} MB)", peer.name, need.len(), files.len(), total as f64 / 1e6);
    for i in need {
        let (name, e) = names.get(i as usize).context("unexpected file number")?;
        let mut f = File::open(root.join(name)).await?;
        ensure!(f.metadata().await?.len() == e.size, "{name} was changed during the transfer, try again");
        copy(&mut f, &mut s, e.size).await?;
    }
    let mut code = None;
    let mut received = 0;
    loop {
        match next(&mut s).await? {
            Reply::Output { bytes } => {
                ensure!(bytes <= 1 << 20, "too much output at once");
                let mut buf = vec![0; bytes as usize];
                timeout(HEARTBEAT_LIMIT, s.read_exact(&mut buf)).await.context("the other PC went silent")??;
                let mut out = std::io::stdout().lock();
                out.write_all(&buf)?;
                out.flush()?;
            }
            Reply::Exit { code: c } => code = Some(c),
            Reply::File(f) => {
                let asked = get.iter().any(|g| f.path == *g || f.path.starts_with(&format!("{g}/")));
                let to = place(&root, &f, files.get(&f.path), asked)?;
                receive(&mut s, &to, f.size).await?;
                received += 1;
            }
            Reply::Ok => break,
            _ => bail!("unexpected reply"),
        }
    }
    if received > 0 {
        eprintln!("usync: {received} changed files received");
    }
    code.context("the other PC did not report a result")
}

/// Where a returned file goes. A file that was edited here in the meantime is
/// kept, and the other version is saved next to it.
fn place(root: &Path, f: &FileInfo, sent: Option<&Entry>, asked: bool) -> Result<PathBuf> {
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
    eprintln!("usync: {} was also changed here, saving the other version as {}", f.path, name.to_string_lossy());
    Ok(to.with_file_name(name))
}

async fn next(s: &mut client::Stream) -> Result<Reply> {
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
