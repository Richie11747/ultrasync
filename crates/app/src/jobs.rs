//! Longer work started from the window. Each job is this program itself with
//! a command, in its own process, so that it can be stopped at any time.
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::VecDeque,
    ffi::OsString,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tokio::{io::AsyncReadExt, process::Command, sync::{mpsc, Notify}};
use usync_core::clock;
use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};

const MAX_LINES: usize = 2000;
const MAX_LINE: usize = 4000;
const HISTORY: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Running,
    Done,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, Serialize)]
pub struct View {
    pub id: u64,
    /// What it does, for example `video` or `serve`.
    pub kind: String,
    pub title: String,
    pub state: State,
    pub started: u64,
    pub ended: Option<u64>,
    pub last: String,
    /// Number of all lines so far.
    pub lines: u64,
}

struct Job {
    view: View,
    lines: VecDeque<String>,
    stop: Arc<Notify>,
}

#[derive(Default)]
pub struct Jobs {
    list: Mutex<Vec<Job>>,
    ids: AtomicU64,
}

/// Programs on the other PC may write in the old code page of Windows.
fn decode(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.into();
    }
    let mut wide = vec![0u16; b.len()];
    // SAFETY: one byte becomes at most one unit, and the lengths are right.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

/// Removes colors and other terminal commands.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next() == Some('[') {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
        if out.len() > MAX_LINE {
            break;
        }
    }
    out
}

/// Splits output into lines. Progress displays end theirs with a lone `\r` and
/// write over it, while `\r\n` is an ordinary end.
#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    returned: bool,
    /// The last line given out is unfinished and will be replaced.
    replace: bool,
}

impl Lines {
    fn add(&mut self, part: &[u8], mut push: impl FnMut(&[u8], bool)) {
        for &b in part {
            if std::mem::take(&mut self.returned) && b != b'\n' && b != b'\r' && !self.line.is_empty() {
                push(&self.line, self.replace);
                self.line.clear();
                self.replace = true;
            }
            match b {
                b'\n' => {
                    // Nothing after a progress display: it just becomes final.
                    if !(self.replace && self.line.is_empty()) {
                        push(&self.line, self.replace);
                    }
                    self.line.clear();
                    self.replace = false;
                }
                b'\r' => self.returned = true,
                _ if self.line.len() < MAX_LINE * 2 => self.line.push(b),
                _ => {}
            }
        }
        // Show progress at once; a following `\n` only confirms it.
        if self.returned && !self.line.is_empty() {
            push(&self.line, self.replace);
            self.line.clear();
            self.replace = true;
        }
    }

    fn end(&self, mut push: impl FnMut(&[u8], bool)) {
        if !self.line.is_empty() {
            push(&self.line, self.replace);
        }
    }
}

impl Jobs {
    pub fn start(self: &Arc<Self>, kind: &str, title: String, args: Vec<OsString>) -> Result<u64> {
        ensure!(self.list.lock().unwrap().iter().filter(|j| j.view.state == State::Running).count() < 20, "too many jobs at once");
        let (tx, mut output) = mpsc::channel::<Vec<u8>>(16);
        let mut child = Command::from(usync_core::job::command(std::env::current_exe()?))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("starting the job")?;
        // Both outputs in one stream, in the order in which they come.
        let pipes: [Box<dyn tokio::io::AsyncRead + Send + Unpin>; 2] =
            [Box::new(child.stdout.take().context("no output")?), Box::new(child.stderr.take().context("no output")?)];
        for mut p in pipes {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = vec![0; 8192];
                while let Ok(n @ 1..) = p.read(&mut buf).await {
                    if tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let id = self.ids.fetch_add(1, Ordering::Relaxed) + 1;
        let stop = Arc::new(Notify::new());
        {
            let mut list = self.list.lock().unwrap();
            if let (true, Some(i)) = (list.len() >= HISTORY, list.iter().position(|j| j.view.state != State::Running)) {
                list.remove(i);
            }
            let view = View {
                id,
                kind: kind.into(),
                title,
                state: State::Running,
                started: clock::now_ms(),
                ended: None,
                last: String::new(),
                lines: 0,
            };
            list.push(Job { view, lines: VecDeque::new(), stop: stop.clone() });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let read = async {
                let mut lines = Lines::default();
                while let Some(part) = output.recv().await {
                    lines.add(&part, |line, replace| me.push(id, line, replace));
                }
                lines.end(|line, replace| me.push(id, line, replace));
            };
            let state = tokio::select! {
                _ = stop.notified() => {
                    let _ = child.kill().await;
                    State::Stopped
                }
                s = async { read.await; child.wait().await } => match s {
                    Ok(s) if s.success() => State::Done,
                    _ => State::Failed,
                }
            };
            me.with(id, |j| (j.view.state, j.view.ended) = (state, Some(clock::now_ms())));
        });
        Ok(id)
    }

    fn with(&self, id: u64, f: impl FnOnce(&mut Job)) {
        if let Some(j) = self.list.lock().unwrap().iter_mut().find(|j| j.view.id == id) {
            f(j);
        }
    }

    fn push(&self, id: u64, line: &[u8], replace: bool) {
        let text = plain(decode(line).trim_end());
        self.with(id, |j| {
            if replace {
                j.lines.pop_back();
            } else {
                j.view.lines += 1;
            }
            if j.lines.len() >= MAX_LINES {
                j.lines.pop_front();
            }
            if !text.is_empty() {
                j.view.last = text.clone();
            }
            j.lines.push_back(text);
        });
    }

    pub fn views(&self) -> Vec<View> {
        self.list.lock().unwrap().iter().rev().map(|j| j.view.clone()).collect()
    }

    pub fn output(&self, id: u64) -> Vec<String> {
        let mut out = vec![];
        self.with(id, |j| out = j.lines.iter().cloned().collect());
        out
    }

    pub fn stop(&self, id: u64) {
        self.with(id, |j| j.stop.notify_one());
    }

    /// Removes a finished job from the list.
    pub fn forget(&self, id: u64) {
        self.list.lock().unwrap().retain(|j| j.view.id != id || j.view.state == State::Running);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ends_of_windows_and_progress() {
        let run = |parts: &[&str]| {
            let mut out: Vec<String> = vec![];
            let mut push = |l: &[u8], replace: bool| {
                if replace {
                    out.pop();
                }
                out.push(String::from_utf8(l.to_vec()).unwrap());
            };
            let mut l = Lines::default();
            parts.iter().for_each(|p| l.add(p.as_bytes(), &mut push));
            l.end(&mut push);
            out
        };
        assert_eq!(run(&["a\r\n\r\nb\r\n"]), ["a", "", "b"]);
        assert_eq!(run(&["a\r", "\nb\r", "\n", "c"]), ["a", "b", "c"]);
        assert_eq!(run(&["1 %\r2 %\r", "3 %\rdone\r\nnext\n"]), ["done", "next"]);
        assert_eq!(run(&["\r1 %", "\r2 %", "\r\nx"]), ["2 %", "x"]);
    }

    #[test]
    fn output_becomes_readable() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m\ta\u{7}"), "ok    a");
        assert_eq!(decode("žaba".as_bytes()), "žaba");
        assert!(!decode(&[b'a', 0x82]).contains('\u{fffd}'));
    }
}
