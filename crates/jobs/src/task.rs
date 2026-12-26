//! Commands and shifts that go on without the client, one after the other. Each
//! project has at most one, whose result waits in the project's workspace until
//! it is fetched or dropped. After a restart, those that can go on do so.
use crate::{
    project::{Files, Stamps},
    run::{busy, receive_back, send_back, send_output, Screen, Sent},
    shift,
    worker::{Event, Running, Work},
    Wire,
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
    sync::{Notify, Semaphore},
    time::{sleep, timeout},
};
use usync_core::{
    protocol::{OpenKind, Reply, TaskInfo, TaskState, HEARTBEAT_LIMIT},
    Home, Peer,
};
use usync_net::{client::Way, frame};

/// A command that prints without end must not fill the disk.
const MAX_LOG: u64 = 50_000_000;
/// Nothing useful takes longer, and the ones after it want their turn.
const MAX_TIME: Duration = Duration::from_secs(24 * 3600);
/// Copies of git projects for shifts, inside the folder with the workspaces.
const COPIES: &str = "c";

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    line: String,
    get: Vec<String>,
    files: Files,
    stamps: Stamps,
    /// When it came.
    started: u64,
    /// It had its turn. Tasks of older versions all had.
    #[serde(default = "yes")]
    begun: bool,
    #[serde(default)]
    shift: bool,
    code: Option<i32>,
}

fn yes() -> bool {
    true
}

/// Tasks of this process, to end them on request.
static RUNNING: LazyLock<Mutex<HashMap<String, Arc<Notify>>>> = LazyLock::new(Default::default);

fn running(id: &str) -> Option<Arc<Notify>> {
    RUNNING.lock().unwrap().get(id).cloned()
}

/// Who may run now on this PC. The one who asks first gets it first.
fn turns(home: &Home) -> Arc<Semaphore> {
    static TURNS: LazyLock<Mutex<HashMap<PathBuf, Arc<Semaphore>>>> = LazyLock::new(Default::default);
    TURNS.lock().unwrap().entry(home.path().into()).or_insert_with(|| Arc::new(Semaphore::new(1))).clone()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Held while anything uses a workspace.
pub(crate) fn lock(base: &Path) -> Result<fs::File> {
    let lock = fs::File::create(base.join("lock"))?;
    ensure!(lock.try_lock().is_ok(), "PROJECT_BUSY: another command is still running in this project there");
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
        bail!("RESULT_WAITING: open UltraSync first, so that the result of `{}` comes back", t.line);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn start(home: &Home, base: &Path, lock: fs::File, id: String, line: String, shift: bool, get: Vec<String>, files: Files, stamps: Stamps) -> Result<()> {
    ensure!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && find(home, &id).is_err(), "bad task number");
    let task = Task { id, line, get, files, stamps, started: now(), begun: false, shift, code: None };
    fs::File::create(base.join("task.log"))?;
    save(base, &task)?;
    begin(home.clone(), base.to_path_buf(), lock, task);
    Ok(())
}

/// Goes on with the tasks that a restart has interrupted: those that waited for
/// their turn, and shifts, which know what they have done. A command could do
/// harm when run twice, so it stays interrupted.
pub fn resume(home: &Home) -> Result<()> {
    let mut old = all(home)?;
    old.reverse();
    for (base, task) in old {
        if task.code.is_none() && (task.shift || !task.begun) && running(&task.id).is_none() {
            begin(home.clone(), base.clone(), lock(&base)?, task);
        }
    }
    Ok(())
}

/// Waits for its turn and runs to the end.
fn begin(home: Home, base: PathBuf, lock: fs::File, mut task: Task) {
    let stop = Arc::new(Notify::new());
    RUNNING.lock().unwrap().insert(task.id.clone(), stop.clone());
    println!("task {} came: {}", task.id, task.line);
    tokio::spawn(async move {
        let work = async {
            let _turn = turns(&home).acquire_owned().await?;
            task.begun = true;
            save(&base, &task)?;
            run(&home, &base, &task).await
        };
        let code = tokio::select! {
            r = work => Some(r.unwrap_or_else(|e| {
                eprintln!("task {}: {e:#}", task.id);
                let _ = log(&base).and_then(|mut l| Ok(writeln!(l, "[usync: {e:#}]")?));
                1
            })),
            _ = stop.notified() => None,
        };
        let saved = match code {
            Some(_) => {
                task.code = code;
                save(&base, &task)
            }
            None => forget(&base, &task),
        };
        if let Err(e) = saved {
            eprintln!("task {}: {e:#}", task.id);
        }
        println!("task {} {}", task.id, code.map_or("cancelled".into(), |c| format!("ended with code {c}")));
        drop(lock);
        RUNNING.lock().unwrap().remove(&task.id);
    });
}

fn log(base: &Path) -> Result<fs::File> {
    Ok(fs::File::options().create(true).append(true).open(base.join("task.log"))?)
}

async fn run(home: &Home, base: &Path, task: &Task) -> Result<i32> {
    let mut log = log(base)?;
    let mut written = log.metadata()?.len();
    let work = if task.shift { Work::Shift { copies: home.work()?.join(COPIES) } } else { Work::Line(task.line.clone()) };
    let mut command = Running::start(home, work, &base.join("files"))?;
    let read = async {
        loop {
            match command.next().await? {
                Event::Output(b) if written < MAX_LOG => {
                    written += b.len() as u64;
                    log.write_all(&b)?;
                    if written >= MAX_LOG {
                        log.write_all(b"\n[usync: too much output, the rest is left out]\n")?;
                    }
                }
                Event::Output(_) => {}
                Event::Ended(code) => return Ok(code),
            }
        }
    };
    tokio::select! {
        r = read => r,
        _ = sleep(MAX_TIME) => bail!("it ran for a whole day and was ended"),
    }
}

fn forget(base: &Path, task: &Task) -> Result<()> {
    fs::remove_file(base.join("task.json"))?;
    let _ = fs::remove_file(base.join("task.log"));
    if task.shift {
        // It holds the project and the session, and is never used again.
        let _ = fs::remove_dir_all(base.join("files"));
    }
    Ok(())
}

/// All tasks with their workspaces, newest first.
fn all(home: &Home) -> Result<Vec<(PathBuf, Task)>> {
    let dir = home.work()?;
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
    all(home)?.into_iter().find(|(_, t)| t.id == id).with_context(|| format!("there is no task {id}"))
}

fn state(t: &Task) -> TaskState {
    match t.code {
        Some(code) => TaskState::Finished { code },
        None if running(&t.id).is_some() => if t.begun { TaskState::Running } else { TaskState::Queued },
        None => TaskState::Interrupted,
    }
}

pub(crate) fn list(home: &Home) -> Result<Vec<TaskInfo>> {
    // The limits keep the list below the size of one message.
    let info = |(_, t): (PathBuf, Task)| TaskInfo {
        state: state(&t),
        line: t.line.chars().take(200).collect(),
        age: now().saturating_sub(t.started),
        id: t.id,
    };
    Ok(all(home)?.into_iter().take(50).map(info).collect())
}

pub(crate) async fn cancel(home: &Home, id: &str) -> Result<()> {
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
    if let Some(t) = load(&base)?.filter(|t| t.id == id) {
        forget(&base, &t)?;
    }
    Ok(())
}

/// Lets a shift pack what it has and end.
pub(crate) fn finish(home: &Home, id: &str) -> Result<()> {
    let (base, task) = find(home, id)?;
    ensure!(task.shift, "only a shift can end early with a result");
    shift::stop(&base.join("files"))
}

/// Agent side of fetching: output from the start, live until the end, then files.
pub(crate) async fn result(home: &Home, s: &mut dyn Wire, id: &str) -> Result<()> {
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
    send_back(s, &base, &task.files, task.stamps.clone(), &task.get, task.code.unwrap_or(1)).await?;
    // Only now is the result safe on the other PC.
    timeout(HEARTBEAT_LIMIT * 5, s.read_u8()).await.context("the result was not confirmed")??;
    forget(&base, &task)?;
    println!("task {id} was fetched");
    Ok(())
}

/// Client side: the tasks on the other PC.
pub async fn there(way: Way<'_>, peer: &Peer) -> Result<Vec<TaskInfo>> {
    match way.open(peer, OpenKind::Tasks).await? {
        (_, Reply::Tasks(t)) => Ok(t),
        _ => bail!("unexpected reply"),
    }
}

/// Follows a task from its first output to the end and brings back its files.
/// Returns the exit code, and whether the other PC knows that we have it all.
pub async fn fetch(way: Way<'_>, peer: &Peer, id: &str, sent: &Sent, screen: &mut impl Screen) -> Result<(i32, bool)> {
    let (mut s, _) = way.open(peer, OpenKind::Result { task: id.into() }).await?;
    let code = receive_back(&mut s, sent, screen).await?;
    let confirm = async {
        s.write_u8(1).await?;
        s.flush().await?;
        // The other PC closes the connection when it has noted this.
        let mut end = [0];
        timeout(HEARTBEAT_LIMIT, s.read(&mut end)).await??;
        anyhow::Ok(())
    };
    Ok((code, confirm.await.is_ok()))
}

/// Ends a task, or drops the result of a finished one.
pub async fn cancel_there(way: Way<'_>, peer: &Peer, id: &str) -> Result<()> {
    way.open(peer, OpenKind::Cancel { task: id.into() }).await.map(drop)
}

/// Asks a shift to pack what it has and end. Its result comes as usual.
pub async fn finish_there(way: Way<'_>, peer: &Peer, id: &str) -> Result<()> {
    way.open(peer, OpenKind::Finish { task: id.into() }).await.map(drop)
}
