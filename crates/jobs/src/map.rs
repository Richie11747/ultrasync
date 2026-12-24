//! Runs one program over many files on all PCs. Each PC takes the next file
//! when it is free, so a slower PC simply does fewer. A PC with nothing left
//! repeats a file the other one still works on, and the first result counts.
//! So a slow or vanished PC cannot hold up the end.
use crate::{program, remote};
use anyhow::{bail, ensure, Result};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use usync_core::{protocol::Job, Home, Peer};

pub struct Task {
    pub input: PathBuf,
    pub output: PathBuf,
}

/// How many results came from each PC.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub local: usize,
    pub remote: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    /// `local_only` after the other PC failed at it.
    Waiting { local_only: bool },
    Running { local: bool, remote: bool, local_only: bool },
    Done,
    Failed,
}

struct Board(Vec<Slot>);

impl Board {
    fn new(n: usize) -> Self {
        Self(vec![Slot::Waiting { local_only: false }; n])
    }

    fn take(&mut self, here: bool) -> Option<usize> {
        let fresh = self.0.iter().position(|s| matches!(s, Slot::Waiting { local_only } if here || !local_only));
        let i = fresh.or_else(|| {
            self.0.iter().position(|s| match *s {
                Slot::Running { local, remote, local_only } => if here { !local } else { !remote && !local_only },
                _ => false,
            })
        })?;
        self.0[i] = match self.0[i] {
            Slot::Running { local_only, .. } => Slot::Running { local: true, remote: true, local_only },
            Slot::Waiting { local_only } => Slot::Running { local: here, remote: !here, local_only },
            other => other,
        };
        Some(i)
    }

    /// The other PC gave up on this job.
    fn give_back(&mut self, i: usize) {
        if let Slot::Running { local, .. } = self.0[i] {
            self.0[i] = if local {
                Slot::Running { local, remote: false, local_only: true }
            } else {
                Slot::Waiting { local_only: true }
            };
        }
    }

    /// True for the first result of a job.
    fn finish(&mut self, i: usize, end: Slot) -> bool {
        let first = !self.finished(i);
        if first {
            self.0[i] = end;
        }
        first
    }

    fn finished(&self, i: usize) -> bool {
        matches!(self.0[i], Slot::Done | Slot::Failed)
    }

    fn all_finished(&self) -> bool {
        (0..self.0.len()).all(|i| self.finished(i))
    }
}

struct Run<'a> {
    home: &'a Home,
    program: &'a str,
    args: &'a [String],
    tasks: &'a [Task],
    board: watch::Sender<Board>,
    temp: PathBuf,
    start: Instant,
}

/// Runs all tasks. Outputs appear only when complete.
pub async fn run(home: &Home, peers: &[Peer], program: &str, args: &[String], tasks: &[Task]) -> Result<Summary> {
    let Some(first) = tasks.first() else { return Ok(Summary::default()) };
    // On the same drive as the outputs, so that renaming is enough.
    let dir = tempfile::Builder::new().prefix(".usync-").tempdir_in(first.output.parent().unwrap_or(&first.output))?;
    let r = Run {
        home,
        program,
        args,
        tasks,
        board: watch::channel(Board::new(tasks.len())).0,
        temp: dir.path().into(),
        start: Instant::now(),
    };
    let path = program::find(program)?;
    // Version 0.2 joins two PCs, so only the first peer is used.
    let (local, remote) = tokio::join!(r.worker(None, &path), async {
        match peers.first() {
            Some(p) => r.worker(Some(p), &path).await,
            None => Ok(0),
        }
    });
    let summary = Summary { local: local?, remote: remote? };
    let failed = r.board.borrow().0.iter().filter(|s| **s == Slot::Failed).count();
    // A program that was just ended may hold its file for a moment.
    for _ in 0..10 {
        if std::fs::remove_dir_all(dir.path()).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if failed > 0 {
        bail!("{failed} of {} files failed", tasks.len());
    }
    Ok(summary)
}

impl Run<'_> {
    async fn next(&self, here: bool) -> Option<usize> {
        let mut changes = self.board.subscribe();
        loop {
            changes.borrow_and_update();
            let mut got = None;
            self.board.send_if_modified(|b| {
                got = b.take(here);
                got.is_some()
            });
            if got.is_some() || self.board.borrow().all_finished() {
                return got;
            }
            let _ = changes.changed().await;
        }
    }

    /// Returns how many results this PC contributed.
    async fn worker(&self, peer: Option<&Peer>, path: &std::path::Path) -> Result<usize> {
        let who = peer.map_or("this PC", |p| p.name.as_str());
        let mut count = 0;
        while let Some(i) = self.next(peer.is_none()).await {
            let task = &self.tasks[i];
            let tag = if peer.is_some() { "r" } else { "l" };
            let mut output = self.temp.join(format!("{tag}{i}"));
            output.set_extension(task.output.extension().unwrap_or_default());
            let work = async {
                match peer {
                    None => {
                        let log = self.temp.join(format!("l{i}.log"));
                        Ok(program::run(path, self.args, &task.input, &output, &log).await)
                    }
                    Some(p) => remote::run(self.home, p, self.job(task)?, &task.input, &output).await,
                }
            };
            let mut changes = self.board.subscribe();
            let result = tokio::select! {
                r = work => r,
                _ = changes.wait_for(|b| b.finished(i)) => continue,
            };
            let name = task.input.file_name().unwrap_or_default().to_string_lossy();
            match result {
                Ok(Ok(())) => {
                    if self.finish(i, Slot::Done) {
                        std::fs::rename(&output, &task.output)?;
                        count += 1;
                        let b = self.board.borrow();
                        let done = (0..self.tasks.len()).filter(|&i| b.finished(i)).count();
                        println!("[{done}/{}] {:>5.0} s  {name}  ({who})", self.tasks.len(), self.start.elapsed().as_secs_f64());
                    }
                }
                Ok(Err(e)) if peer.is_none() => {
                    if self.finish(i, Slot::Failed) {
                        println!("{name} failed: {e:#}");
                    }
                }
                Ok(Err(e)) => {
                    println!("{name} failed on {who}, trying it here: {e:#}");
                    self.board.send_modify(|b| b.give_back(i));
                }
                Err(e) if peer.is_some() => {
                    println!("Continuing without {who}: {e:#}");
                    self.board.send_modify(|b| b.give_back(i));
                    return Ok(count);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(count)
    }

    fn finish(&self, i: usize, end: Slot) -> bool {
        self.board.send_if_modified(|b| b.finish(i, end))
    }

    fn job(&self, task: &Task) -> Result<Job> {
        let ext = |p: &PathBuf| p.extension().unwrap_or_default().to_string_lossy().into_owned();
        let name = std::path::Path::new(self.program).file_stem().unwrap_or_default();
        Ok(Job {
            program: name.to_string_lossy().to_lowercase(),
            args: self.args.to_vec(),
            input_bytes: std::fs::metadata(&task.input)?.len(),
            input_ext: ext(&task.input),
            output_ext: ext(&task.output),
        })
    }
}

/// Pairs each input with a file in `dir` named after it. Existing outputs are
/// skipped, so an interrupted run can be repeated.
pub fn tasks(inputs: &[PathBuf], dir: &std::path::Path, suffix: &str, ext: &str) -> Result<Vec<Task>> {
    std::fs::create_dir_all(dir)?;
    let mut tasks: Vec<Task> = vec![];
    for input in inputs {
        ensure!(input.is_file(), "{} is not a file", input.display());
        let mut name = input.file_stem().unwrap_or_default().to_os_string();
        name.push(suffix);
        name.push(".");
        name.push(ext.trim_start_matches('.'));
        let output = std::path::absolute(dir.join(name))?;
        ensure!(tasks.iter().all(|t| t.output != output), "two inputs would both create {}", output.display());
        if output.exists() {
            println!("Skipping {}, it already exists.", output.display());
            continue;
        }
        tasks.push(Task { input: std::path::absolute(input)?, output });
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_pc_repeats_only_what_the_other_one_runs() {
        let mut b = Board::new(2);
        assert_eq!(b.take(true), Some(0));
        assert_eq!(b.take(false), Some(1));
        assert_eq!(b.take(true), Some(1));
        assert_eq!(b.take(true), None);
        assert!(b.finish(1, Slot::Done));
        assert!(!b.finish(1, Slot::Done), "the second result is ignored");
        assert_eq!(b.take(false), Some(0));
        assert!(b.finish(0, Slot::Done) && b.all_finished());
    }

    #[test]
    fn a_job_the_peer_failed_at_stays_here() {
        let mut b = Board::new(1);
        assert_eq!(b.take(false), Some(0));
        b.give_back(0);
        assert_eq!(b.take(false), None);
        assert_eq!(b.take(true), Some(0));
        assert_eq!(b.take(false), None);
    }

    #[test]
    fn a_failure_there_does_not_disturb_the_same_job_here() {
        let mut b = Board::new(1);
        b.take(false);
        b.take(true);
        b.give_back(0);
        assert_eq!(b.take(true), None, "already running here");
        assert!(b.finish(0, Slot::Done));
    }
}
