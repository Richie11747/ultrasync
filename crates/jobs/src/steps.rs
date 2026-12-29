//! Several commands of one project. Those that only look at it, each busy with one
//! thread of the processor, run at the same time.
use crate::worker::{Event, Running, Work};
use anyhow::{Context, Result};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::task::JoinSet;
use usync_core::{protocol::Step, sysinfo, Home};

/// A check of types or of a whole project takes about so much memory.
const MEMORY: u64 = 1_500_000_000;
/// More output of one step is left out.
const MAX_OUTPUT: usize = 5_000_000;

pub(crate) struct Done {
    pub code: i32,
    /// Milliseconds.
    pub ms: u64,
    pub output: Vec<u8>,
    pub whole: bool,
}

/// Dropping it ends everything that still runs.
pub(crate) struct Steps {
    home: Home,
    dir: PathBuf,
    waiting: VecDeque<(usize, Step)>,
    running: JoinSet<Result<(usize, Step, Done)>>,
    /// What runs now lets others run beside it.
    shares: bool,
    most: usize,
}

impl Steps {
    pub fn new(home: &Home, dir: &Path, steps: &[Step]) -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        Self { home: home.clone(), dir: dir.into(), waiting: steps.iter().cloned().enumerate().collect(), running: JoinSet::new(), shares: false, most: (threads / 2).max(1) }
    }

    /// The next one that has ended, with its number. This can be dropped and called
    /// again without losing anything.
    pub async fn next(&mut self) -> Result<Option<(usize, Done)>> {
        self.fill();
        let Some(ended) = self.running.join_next().await else { return Ok(None) };
        let (i, step, done) = ended.context("a step has failed")??;
        if done.code != 0 && step.needed {
            self.waiting.clear();
        }
        Ok(Some((i, done)))
    }

    /// Starts what may run now.
    fn fill(&mut self) {
        while let Some((_, step)) = self.waiting.front() {
            let n = self.running.len();
            // Those that have just started have not taken their memory yet.
            let room = || n < self.most && sysinfo::ram_available() / MEMORY > n as u64;
            if n > 0 && !(self.shares && step.together && room()) {
                return;
            }
            self.shares = step.together;
            let Some((i, step)) = self.waiting.pop_front() else { return };
            let (home, dir) = (self.home.clone(), self.dir.clone());
            self.running.spawn(async move {
                let done = one(&home, &dir, &step.line).await?;
                Ok((i, step, done))
            });
        }
    }
}

async fn one(home: &Home, dir: &Path, line: &str) -> Result<Done> {
    let begin = Instant::now();
    let mut command = Running::start(home, Work::Line(line.into()), dir)?;
    let (mut output, mut whole) = (vec![], true);
    loop {
        match command.next().await? {
            Event::Output(b) if output.len() + b.len() <= MAX_OUTPUT => output.extend(b),
            Event::Output(_) => whole = false,
            Event::Ended(code) => return Ok(Done { code, ms: begin.elapsed().as_millis() as u64, output, whole }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(lines: &[(&str, bool, bool)]) -> (Vec<(usize, i32, String)>, u128) {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(Some(d.path().join("home"))).unwrap();
        let steps: Vec<Step> = lines.iter().map(|(l, needed, together)| Step { line: l.to_string(), needed: *needed, together: *together }).collect();
        let mut all = Steps::new(&home, d.path(), &steps);
        all.most = 2;
        let (mut ended, begin) = (vec![], Instant::now());
        while let Some((i, done)) = all.next().await.unwrap() {
            ended.push((i, done.code, String::from_utf8(done.output).unwrap().trim().to_string()));
        }
        (ended, begin.elapsed().as_millis())
    }

    const SLOW: &str = "ping -n 3 127.0.0.1 >nul & echo slow";

    #[tokio::test]
    async fn only_those_that_say_so_run_at_the_same_time() {
        let (ended, _) = run(&[(SLOW, false, true), ("echo quick& exit 3", false, true), ("echo last", false, false)]).await;
        assert_eq!(ended, [(1, 3, "quick".into()), (0, 0, "slow".into()), (2, 0, "last".into())]);
        let (ended, _) = run(&[(SLOW, false, true), ("echo quick", false, false)]).await;
        assert_eq!(ended.iter().map(|e| e.0).collect::<Vec<_>>(), [0, 1]);
    }

    #[tokio::test]
    async fn nothing_follows_a_needed_step_that_failed() {
        let (ended, _) = run(&[("exit 97", true, false), ("echo no", false, true)]).await;
        assert_eq!(ended, [(0, 97, String::new())]);
        assert!(run(&[]).await.0.is_empty());
    }
}
