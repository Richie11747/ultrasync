//! Commands and shifts that go on without the client: one command and one shift
//! at a time, because a shift mostly waits for answers of Claude. Each
//! project has at most one, whose result waits in the project's workspace until
//! it is fetched or dropped. After a restart, those that can go on do so.
use crate::{
    project::{Files, Stamps},
    run::{busy, receive_back, remember, send_back, send_output, Screen, Sent},
    shift,
    steps::Steps,
    worker::{Event, Running, Work},
    Wire,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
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
    config::write_json,
    protocol::{OpenKind, Reply, Run, Step, TaskInfo, TaskState, HEARTBEAT_LIMIT},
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
    /// See [`Run`].
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    quiet: bool,
    /// Exit codes of the steps that have ended.
    #[serde(default)]
    codes: Vec<i32>,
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

type Turns = HashMap<(PathBuf, bool), Arc<Semaphore>>;

/// Who may run now on this PC. The one who asks first gets it first. Shifts have
/// a turn of their own; two at once would share one copy of a project.
fn turns(home: &Home, shift: bool) -> Arc<Semaphore> {
    static TURNS: LazyLock<Mutex<Turns>> = LazyLock::new(Default::default);
    TURNS.lock().unwrap().entry((home.path().into(), shift)).or_insert_with(|| Arc::new(Semaphore::new(1))).clone()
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

/// A damaged file is put aside: one lost task must not stop all the others on a
/// PC where nobody sits.
fn load(base: &Path) -> Result<Option<Task>> {
    let file = base.join("task.json");
    let data = match fs::read(&file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_slice(&data) {
        Ok(t) => Ok(Some(t)),
        Err(e) => {
            eprintln!("{} is damaged and was put aside: {e}", file.display());
            fs::rename(&file, base.join("task.damaged"))?;
            Ok(None)
        }
    }
}

fn save(base: &Path, task: &Task) -> Result<()> {
    write_json(&base.join("task.json"), task)
}

/// A new command would mix its changes with those of a waiting result.
pub(crate) fn ensure_collected(base: &Path) -> Result<()> {
    if let Some(t) = load(base)? {
        bail!("RESULT_WAITING: open UltraSync first, so that the result of `{}` comes back", t.line);
    }
    Ok(())
}

pub(crate) fn start(home: &Home, base: &Path, lock: fs::File, id: String, run: Run, files: Files, stamps: Stamps) -> Result<()> {
    ensure!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && find(home, &id).is_err(), "bad task number");
    let Run { line, get, shift, steps, quiet, .. } = run;
    let task = Task { id, line, get, files, stamps, started: now(), begun: false, shift, steps, quiet, codes: vec![], code: None };
    fs::File::create(base.join("task.log"))?;
    save(base, &task)?;
    begin(home.clone(), base.to_path_buf(), lock, task);
    Ok(())
}

/// Goes on with the tasks that a restart has interrupted: those that waited for
/// their turn, and shifts, which know what they have done. A quiet task starts
/// again. Another command could do harm when run twice, so it stays interrupted.
pub fn resume(home: &Home) -> Result<()> {
    let mut old = all(home)?;
    old.reverse();
    for (base, task) in old {
        if task.code.is_none() && (task.shift || task.quiet || !task.begun) && running(&task.id).is_none() {
            match lock(&base) {
                Ok(l) => begin(home.clone(), base.clone(), l, task),
                Err(e) => eprintln!("task {}: {e:#}", task.id),
            }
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
            let _turn = turns(&home, task.shift).acquire_owned().await?;
            if task.quiet {
                // Whatever an earlier start has said comes again.
                fs::File::create(base.join("task.log"))?;
                task.codes.clear();
            }
            task.begun = true;
            save(&base, &task)?;
            run(&home, &base, &mut task).await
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

/// Stands in the output before each step, so that the client can take it apart.
pub fn heading(step: usize, of: usize) -> String {
    format!("» usync {}/{of}", step + 1)
}

/// Returns the exit code, the first bad one if there are steps.
async fn run(home: &Home, base: &Path, task: &mut Task) -> Result<i32> {
    if task.steps.is_empty() {
        let work = if task.shift { Work::Shift { copies: home.work()?.join(COPIES) } } else { Work::Line(task.line.clone()) };
        return one(home, base, work).await;
    }
    let work = async {
        let mut log = log(base)?;
        let mut steps = Steps::new(home, &base.join("files"), &task.steps);
        // One that ends early waits for those before it, so that the output stays in order.
        let mut early = BTreeMap::new();
        while let Some((i, done)) = steps.next().await? {
            early.insert(i, done);
            while let Some(done) = early.remove(&task.codes.len()) {
                writeln!(log, "\n{}", heading(task.codes.len(), task.steps.len()))?;
                log.write_all(&done.output)?;
                if !done.whole {
                    log.write_all(b"\n[usync: too much output, the rest is left out]\n")?;
                }
                task.codes.push(done.code);
            }
        }
        anyhow::Ok(())
    };
    tokio::select! {
        r = work => r?,
        _ = sleep(MAX_TIME) => bail!("it ran for a whole day and was ended"),
    }
    Ok(task.codes.iter().copied().find(|c| *c != 0).unwrap_or(0))
}

async fn one(home: &Home, base: &Path, work: Work) -> Result<i32> {
    let mut log = log(base)?;
    let mut written = log.metadata()?.len();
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
    if task.quiet {
        // What it has made in the project must not look like the work of the next
        // command. It is removed before that one.
        if let Err(e) = remember(base, &task.files, &task.stamps) {
            eprintln!("task {}: {e:#}", task.id);
        }
    }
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
    end(&base, id).await
}

/// Quiet tasks leave when other work comes: always the one in the same project,
/// and with `all` also those elsewhere, which would make it wait for its turn.
pub(crate) async fn make_way(home: &Home, base: &Path, all: bool) -> Result<()> {
    for (b, t) in self::all(home)? {
        if t.quiet && (b == base || all && t.code.is_none()) {
            println!("task {} makes way", t.id);
            end(&b, &t.id).await?;
        }
    }
    Ok(())
}

async fn end(base: &Path, id: &str) -> Result<()> {
    if let Some(stop) = running(id) {
        stop.notify_one();
        for _ in 0..100 {
            if running(id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // Someone who followed it may still hold it for a moment.
    let mut held = lock(base);
    for _ in 0..50 {
        if held.is_ok() {
            break;
        }
        sleep(Duration::from_millis(100)).await;
        held = lock(base);
    }
    let _lock = held?;
    // It may have ended by itself just before.
    if let Some(t) = load(base)?.filter(|t| t.id == id) {
        forget(base, &t)?;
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
    let end = Reply::Exit { code: task.code.unwrap_or(1), steps: task.codes.clone() };
    send_back(s, &base, &task.files, task.stamps.clone(), &task.get, end, task.quiet).await?;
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
/// The codes of steps go to the screen.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_task_does_not_stop_the_others() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(Some(d.path().into())).unwrap();
        let place = |name: &str| {
            let base = home.work().unwrap().join(name);
            fs::create_dir_all(&base).unwrap();
            base
        };
        let (good, bad) = (place("good"), place("bad"));
        let task = Task {
            id: "0123456789abcdef".into(),
            line: "x".into(),
            get: vec![],
            files: Files::new(),
            stamps: Stamps::new(),
            started: 1,
            begun: true,
            shift: false,
            steps: vec![],
            quiet: false,
            codes: vec![],
            code: Some(0),
        };
        save(&good, &task).unwrap();
        // What Windows leaves of a new file when the power goes off.
        fs::write(bad.join("task.json"), [0; 200]).unwrap();
        assert_eq!(list(&home).unwrap().len(), 1);
        ensure_collected(&bad).unwrap();
        assert!(bad.join("task.damaged").exists() && ensure_collected(&good).is_err());
    }
}
