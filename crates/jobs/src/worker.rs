//! Starts commands and holds everything they start.
use crate::tools;
use anyhow::{Context, Result};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
};
use tokio::{process::Command, sync::mpsc};
use usync_core::{job::Group, secret, sysinfo, Home};

const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
const MAX_PROCESSES: u32 = 1000;

/// Everything that runs for other PCs, together. A quarter of the memory always
/// stays for Windows and for people, however many commands run.
fn together() -> Result<&'static Group> {
    static ALL: OnceLock<Group> = OnceLock::new();
    if ALL.get().is_none() {
        let _ = ALL.set(Group::limited((sysinfo::ram_total() / 4 * 3) as usize, MAX_PROCESSES * 4)?);
    }
    ALL.get().context("no group")
}

pub(crate) enum Work {
    /// For cmd.exe.
    Line(String),
    /// See [`crate::shift`]. Copies of projects live in `copies`.
    Shift { copies: PathBuf },
}

/// The login for Claude Code, if this process has it from another one.
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn set_token(token: Option<String>) {
    *TOKEN.lock().unwrap() = token;
}

/// What a service does around all work. Without it, work runs under the account
/// of a person, whose other programs are none of our business.
pub struct Around {
    /// Refuses all work while something is wrong with this PC.
    pub check: fn() -> Result<()>,
    /// Ends what commands have left behind. Called when nothing runs.
    pub clean: fn(),
}

static AROUND: OnceLock<Around> = OnceLock::new();
static ACTIVE: Mutex<u32> = Mutex::new(0);

pub fn around(a: Around) {
    let _ = AROUND.set(a);
}

/// Whether a command runs now.
pub fn busy() -> bool {
    *ACTIVE.lock().unwrap() > 0
}

/// Held as long as a command runs.
struct Active;

impl Active {
    fn begin() -> Result<Self> {
        let mut n = ACTIVE.lock().unwrap();
        if let Some(a) = AROUND.get() {
            (a.check)()?;
            if *n == 0 {
                (a.clean)();
            }
        }
        *n += 1;
        Ok(Self)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        let mut n = ACTIVE.lock().unwrap();
        *n -= 1;
        if let (0, Some(a)) = (*n, AROUND.get()) {
            (a.clean)();
        }
    }
}

pub(crate) fn shell(line: &str, dir: &Path) -> Command {
    let mut c = Command::from(usync_core::job::command("cmd.exe"));
    // With /s, cmd removes exactly the outer quotes and keeps the rest as typed.
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\"")).current_dir(dir).kill_on_drop(true);
    c
}

/// A running command with everything it starts.
pub(crate) struct Running {
    child: tokio::process::Child,
    group: Option<Group>,
    output: mpsc::Receiver<Vec<u8>>,
    // The last one, so that everything else has ended before it.
    _active: Active,
}

pub(crate) enum Event {
    Output(Vec<u8>),
    Ended(i32),
}

impl Running {
    pub(crate) fn start(home: &Home, work: Work, dir: &Path) -> Result<Self> {
        let active = Active::begin()?;
        let token = match work {
            Work::Shift { .. } => TOKEN.lock().unwrap().clone().map_or_else(|| secret::load(&home.token_file()), |t| Ok(Some(t)))?,
            Work::Line(_) => None,
        };
        let programs = home.config()?.tools.map(|t| tools::variables(&t)).unwrap_or_default();
        let (mut reader, writer) = std::io::pipe()?;
        let child = {
            let mut c = match work {
                Work::Line(line) => shell(&line, dir),
                Work::Shift { copies } => {
                    let program = std::env::var_os("USYNC_EXE").map_or_else(std::env::current_exe, |p| Ok(p.into()))?;
                    let mut c = Command::from(usync_core::job::command(program));
                    c.arg("shift").arg(copies).current_dir(dir).kill_on_drop(true);
                    c
                }
            };
            c.envs(token.map(|t| (crate::claude::TOKEN, t))).envs(programs);
            // It is already here because of another PC, and must not be sent on.
            c.env(crate::OFF, "1");
            c.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
            c.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | usync_core::job::no_window());
            c.spawn().context("starting the command")?
            // Dropping the command closes our copies of the pipe's writing end.
        };
        // Holds everything the command starts, so nothing outlives it.
        let group = Group::limited((sysinfo::ram_total() / 4 * 3) as usize, MAX_PROCESSES)?;
        let all = together()?;
        if let Some(h) = child.raw_handle() {
            // Fails only if the command has already ended. The larger group has to
            // be first, so that Windows puts the smaller one into it.
            let _ = all.add(h).and_then(|()| group.add(h));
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
        Ok(Self { child, group: Some(group), output, _active: active })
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
