//! One command split into numbered parts, e.g. `jest --shard={part}/{parts}`.
//! Both PCs take the next part when they are free.
use crate::run::{self, Event, Running};
use anyhow::Result;
use std::{collections::VecDeque, io::Write, path::Path, sync::Mutex, time::Instant};
use tokio::sync::Notify;
use usync_core::{Home, Peer};

struct State {
    queue: VecDeque<u32>,
    /// The other PC may still hand its part back.
    remote_busy: bool,
    failed: Vec<u32>,
}

struct Split<'a> {
    line: &'a str,
    parts: u32,
    state: Mutex<State>,
    changed: Notify,
    start: Instant,
}

/// Returns 0 if every part returned 0. Outputs appear part by part.
pub async fn run(home: &Home, peer: Option<&Peer>, root: &Path, line: &str, parts: u32, get: &[String]) -> Result<i32> {
    let s = Split {
        line,
        parts,
        state: Mutex::new(State { queue: (1..=parts).collect(), remote_busy: peer.is_some(), failed: vec![] }),
        changed: Notify::new(),
        start: Instant::now(),
    };
    let (local, _) = tokio::join!(s.local(root), async {
        if let Some(p) = peer {
            s.remote(home, p, root, get).await;
            s.state.lock().unwrap().remote_busy = false;
            s.changed.notify_one();
        }
    });
    local?;
    let mut failed = s.state.into_inner().unwrap().failed;
    failed.sort();
    if failed.is_empty() {
        eprintln!("usync: all {parts} parts succeeded in {:.0} s", s.start.elapsed().as_secs_f64());
        return Ok(0);
    }
    let list: Vec<_> = failed.iter().map(|p| p.to_string()).collect();
    eprintln!("usync: failed parts: {} of {parts}", list.join(", "));
    Ok(1)
}

impl Split<'_> {
    fn next(&self) -> Option<u32> {
        self.state.lock().unwrap().queue.pop_front()
    }

    fn command(&self, part: u32) -> String {
        self.line.replace("{part}", &part.to_string()).replace("{parts}", &self.parts.to_string())
    }

    fn report(&self, part: u32, who: &str, code: i32, output: &[u8]) {
        let mut out = std::io::stdout().lock();
        let at = self.start.elapsed().as_secs_f64();
        let _ = writeln!(out, "----- part {part} of {} on {who}, code {code}, {at:.0} s -----", self.parts);
        let _ = out.write_all(output);
        let _ = out.flush();
        if code != 0 {
            self.state.lock().unwrap().failed.push(part);
        }
    }

    async fn local(&self, root: &Path) -> Result<()> {
        loop {
            let Some(part) = self.next() else {
                if !self.state.lock().unwrap().remote_busy {
                    // Handed back between the two checks.
                    match self.next() {
                        Some(p) => self.state.lock().unwrap().queue.push_front(p),
                        None => return Ok(()),
                    }
                    continue;
                }
                self.changed.notified().await;
                continue;
            };
            let mut command = Running::start(&self.command(part), root)?;
            let mut output = vec![];
            let code = loop {
                match command.next().await? {
                    Event::Output(b) => output.extend(b),
                    Event::Ended(code) => break code,
                }
            };
            self.report(part, "this PC", code, &output);
        }
    }

    async fn remote(&self, home: &Home, peer: &Peer, root: &Path, get: &[String]) {
        while let Some(part) = self.next() {
            let mut output = vec![];
            match run::remote_to(home, peer, root, &self.command(part), get, &mut output).await {
                Ok(code) => self.report(part, &peer.name, code, &output),
                Err(e) => {
                    eprintln!("usync: continuing without {}: {e:#}", peer.name);
                    self.state.lock().unwrap().queue.push_front(part);
                    return;
                }
            }
        }
    }
}
