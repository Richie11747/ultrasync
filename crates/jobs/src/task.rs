//! Commands that go on without the client. Each project has at most one, whose
//! result waits in the project's workspace until it is fetched or dropped.
use crate::{
    project::{Files, Stamps},
    run::{busy, next, receive_back, send_back, send_output, Event, Running, Sent},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    time::timeout,
};
use tokio_rustls::server::TlsStream;
use usync_core::{
    protocol::{OpenKind, Reply, Run, TaskInfo, TaskState, HEARTBEAT_LIMIT},
    Home, Peer,
};
use usync_net::{client, frame};

/// A command that prints without end must not fill the disk.
const MAX_LOG: u64 = 50_000_000;

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    line: String,
    get: Vec<String>,
    files: Files,
    stamps: Stamps,
    started: u64,
    code: Option<i32>,
}

/// Tasks of this process, to end them on request.
static RUNNING: LazyLock<Mutex<HashMap<String, Arc<Notify>>>> = LazyLock::new(Default::default);

fn running(id: &str) -> Option<Arc<Notify>> {
    RUNNING.lock().unwrap().get(id).cloned()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Held while anything uses a workspace.
pub(crate) fn lock(base: &Path) -> Result<fs::File> {
    let lock = fs::File::create(base.join("lock"))?;
    ensure!(lock.try_lock().is_ok(), "another command is still running in this project there");
    Ok(lock)
}

fn load(base: &Path) -> Result<Option<Task>> {
    match fs::read(base.join("task.json")) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b).context("a task file is damaged")?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save(base: &Path, task: &Task) -> Result<()> {
    let tmp = base.join("task.tmp");
    fs::write(&tmp, serde_json::to_vec(task)?)?;
    fs::rename(tmp, base.join("task.json"))?;
    Ok(())
}

/// A new command would mix its changes with those of a waiting result.
pub(crate) fn ensure_collected(base: &Path) -> Result<()> {
    if let Some(t) = load(base)? {
        bail!("task {0} of this project has a result waiting; fetch it with `usync result {0}` or drop it with `usync cancel {0}`", t.id);
    }
    Ok(())
}

pub(crate) fn start(base: &Path, lock: fs::File, run: Run, files: Files, stamps: Stamps) -> Result<String> {
    let mut id = [0; 4];
    getrandom::fill(&mut id).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let mut task = Task { id: id.clone(), line: run.line, get: run.get, files, stamps, started: now(), code: None };
    let mut log = fs::File::create(base.join("task.log"))?;
    let mut command = Running::start(&task.line, &base.join("files"))?;
    save(base, &task)?;
    let stop = Arc::new(Notify::new());
    RUNNING.lock().unwrap().insert(id.clone(), stop.clone());
    println!("task {id} started: {}", task.line);
    let base = base.to_path_buf();
    tokio::spawn(async move {
        let mut written = 0;
        let code = loop {
            tokio::select! {
                e = command.next() => match e {
                    Ok(Event::Output(b)) if written < MAX_LOG => {
                        written += b.len() as u64;
                        let _ = log.write_all(&b);
                        if written >= MAX_LOG {
                            let _ = log.write_all(b"\n[usync: too much output, the rest is left out]\n");
                        }
                    }
                    Ok(Event::Output(_)) => {}
                    Ok(Event::Ended(code)) => break Some(code),
                    Err(e) => {
                        eprintln!("task {}: {e:#}", task.id);
                        break Some(1);
                    }
                },
                _ = stop.notified() => break None,
            }
        };
        // Ends what is still running before the result can be seen.
        drop(command);
        drop(log);
        let saved = match code {
            Some(_) => {
                task.code = code;
                save(&base, &task)
            }
            None => forget(&base),
        };
        if let Err(e) = saved {
            eprintln!("task {}: {e:#}", task.id);
        }
        println!("task {} {}", task.id, code.map_or("cancelled".into(), |c| format!("ended with code {c}")));
        drop(lock);
        RUNNING.lock().unwrap().remove(&task.id);
    });
    Ok(id)
}

fn forget(base: &Path) -> Result<()> {
    fs::remove_file(base.join("task.json"))?;
    let _ = fs::remove_file(base.join("task.log"));
    Ok(())
}

/// All tasks with their workspaces, newest first.
fn all(home: &Home) -> Result<Vec<(PathBuf, Task)>> {
    let dir = home.path().join("workspaces");
    let mut tasks = vec![];
    if dir.exists() {
        for e in fs::read_dir(dir)? {
            let base = e?.path();
            if let Some(t) = load(&base)? {
                tasks.push((base, t));
            }
        }
    }
    tasks.sort_by_key(|(_, t)| std::cmp::Reverse(t.started));
    Ok(tasks)
}

fn find(home: &Home, id: &str) -> Result<(PathBuf, Task)> {
    all(home)?.into_iter().find(|(_, t)| t.id == id).with_context(|| format!("there is no task {id}, see `usync tasks`"))
}

fn state(t: &Task) -> TaskState {
    match t.code {
        Some(code) => TaskState::Finished { code },
        None if running(&t.id).is_some() => TaskState::Running,
        None => TaskState::Interrupted,
    }
}

pub fn list(home: &Home) -> Result<Vec<TaskInfo>> {
    // The limits keep the list below the size of one message.
    let info = |(_, t): (PathBuf, Task)| TaskInfo {
        state: state(&t),
        line: t.line.chars().take(200).collect(),
        age: now().saturating_sub(t.started),
        id: t.id,
    };
    Ok(all(home)?.into_iter().take(50).map(info).collect())
}

pub async fn cancel(home: &Home, id: &str) -> Result<()> {
    let (base, _) = find(home, id)?;
    if let Some(stop) = running(id) {
        stop.notify_one();
        for _ in 0..100 {
            if running(id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let _lock = lock(&base)?;
    // It may have ended by itself just before.
    if load(&base)?.is_some_and(|t| t.id == id) {
        forget(&base)?;
    }
    Ok(())
}

/// Agent side of fetching: output from the start, live until the end, then files.
pub async fn result(home: &Home, s: &mut TlsStream<TcpStream>, id: &str) -> Result<()> {
    let (base, _) = find(home, id)?;
    frame::write(s, &Reply::Ok).await?;
    let mut log = fs::File::open(base.join("task.log"))?;
    let mut buf = vec![0; 32 * 1024];
    loop {
        // Asked before reading, so that the last output is not missed.
        let ended = running(id).is_none();
        loop {
            let n = log.read(&mut buf)?;
            if n == 0 {
                break;
            }
            send_output(s, &buf[..n]).await?;
        }
        if ended {
            break;
        }
        // Leaving here only ends the following, not the task.
        busy(s, async { Ok(tokio::time::sleep(Duration::from_millis(300)).await) }).await?;
    }
    drop(log);
    let _lock = lock(&base)?;
    let task = load(&base)?.filter(|t| t.id == id).context("the task was cancelled")?;
    if task.code.is_none() {
        send_output(s, b"\n[usync: interrupted, because usync or the PC was stopped]\n").await?;
    }
    send_back(s, &base, &task.files, task.stamps, &task.get, task.code.unwrap_or(1)).await?;
    // Only now is the result safe on the other PC.
    timeout(HEARTBEAT_LIMIT * 5, s.read_u8()).await.context("the result was not confirmed")??;
    forget(&base)?;
    println!("task {id} was fetched");
    Ok(())
}

fn note(home: &Home, id: &str) -> Result<PathBuf> {
    ensure!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()), "{id:?} is not a task number");
    Ok(home.path().join("tasks").join(format!("{id}.json")))
}

/// Client side: keeps what is needed to place the result later.
pub(crate) fn remember(home: &Home, id: &str, sent: &Sent) -> Result<()> {
    let path = note(home, id)?;
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, serde_json::to_vec(sent)?)?;
    Ok(())
}

/// Waits for a task and brings back its files. Returns its exit code.
pub async fn fetch(home: &Home, peer: &Peer, id: &str) -> Result<i32> {
    let path = note(home, id)?;
    let sent: Sent = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("task {id} was not started from this PC"))?,
    )?;
    let (mut s, _) = client::open(home, peer, OpenKind::Result { task: id.into() }).await?;
    let code = receive_back(&mut s, &sent, &mut std::io::stdout()).await?;
    s.write_u8(1).await?;
    s.flush().await?;
    // The agent closes the connection when it has noted this.
    let _ = next(&mut s).await;
    let _ = fs::remove_file(path);
    Ok(code)
}

pub async fn drop_task(home: &Home, peer: &Peer, id: &str) -> Result<()> {
    client::open(home, peer, OpenKind::Cancel { task: id.into() }).await?;
    let _ = fs::remove_file(note(home, id)?);
    Ok(())
}
