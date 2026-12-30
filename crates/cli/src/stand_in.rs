//! `npm.exe` and `npx.exe` in the folder `bin` are this same program, and Claude
//! Code finds them before the real ones. They run the real program and change
//! nothing about it. Only when it is a check whose output nobody watches, the
//! other PC may have the answer already, see `usync_app::ahead`.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::{IsTerminal, Read, Write},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};
use usync_app::{checks, STAND_INS};
use usync_core::{job::Group, Home};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

/// Longer than any check that someone waits for.
pub const PATIENCE: Duration = Duration::from_secs(30 * 60);
const MAX_OUTPUT: usize = 1 << 20;
pub use usync_jobs::OFF;

/// The program for which this one stands in.
pub fn program() -> Option<&'static str> {
    let name = std::env::current_exe().ok()?.file_stem()?.to_str()?.to_lowercase();
    STAND_INS.into_iter().find(|n| *n == name)
}

/// The real program: the first one in PATH that is not another stand-in.
fn find(program: &str) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| !dir.join(usync_app::STAND_INS_NOTE).exists())
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|end| dir.join(format!("{program}.{end}"))))
        .find(|p| p.is_file())
        .with_context(|| format!("{program} is not installed"))
}

/// Runs the program as if we were not there.
fn plain(real: &Path, words: &[OsString]) -> Result<i32> {
    unsafe extern "system" fn ignore(_: u32) -> i32 {
        1
    }
    // Ctrl+C reaches the real program too, and we end when it does.
    // SAFETY: the function lives as long as the program.
    unsafe { SetConsoleCtrlHandler(Some(ignore), 1) };
    let status = Command::new(real).args(words).status().with_context(|| format!("starting {}", real.display()))?;
    Ok(status.code().unwrap_or(1))
}

/// Pieces of output, with those for errors marked.
type Pieces = Arc<Mutex<Vec<(bool, Vec<u8>)>>>;

fn show(error: bool, piece: &[u8]) {
    // Whoever reads this may have left already.
    let _ = if error { std::io::stderr().write_all(piece) } else { std::io::stdout().write_all(piece).and_then(|()| std::io::stdout().flush()) };
}

/// The check on this PC. Everything it starts ends with it.
pub struct Local {
    child: Child,
    _group: Group,
    pieces: Pieces,
    readers: Vec<std::thread::JoinHandle<()>>,
    begin: Instant,
}

impl Local {
    /// With `live`, its output is shown at once.
    pub fn start(mut command: Command, live: bool) -> Result<Self> {
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().with_context(|| format!("starting {}", command.get_program().display()))?;
        let group = Group::new()?;
        // Fails only if it has already ended.
        let _ = group.add(child.as_raw_handle());
        let pieces = Pieces::default();
        let read = |error: bool, mut from: Box<dyn Read + Send>| {
            let pieces = pieces.clone();
            std::thread::spawn(move || {
                let mut buf = [0; 16 * 1024];
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    if live {
                        show(error, &buf[..n]);
                    }
                    pieces.lock().unwrap().push((error, buf[..n].to_vec()));
                }
            })
        };
        let readers = vec![read(false, Box::new(child.stdout.take().context("no output")?)), read(true, Box::new(child.stderr.take().context("no output")?))];
        Ok(Self { child, _group: group, pieces, readers, begin: Instant::now() })
    }

    /// Whether it has ended by itself.
    pub fn ended(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    pub fn end(&mut self) -> Result<i32> {
        let code = self.child.wait()?.code().unwrap_or(1);
        self.readers.drain(..).for_each(|r| drop(r.join()));
        Ok(code)
    }

    /// What it said, for a comparison. `None` if it is too much.
    pub fn said(&self, code: i32) -> Option<Value> {
        let pieces = self.pieces.lock().unwrap();
        let output: Vec<u8> = pieces.iter().flat_map(|(_, p)| p.iter().copied()).collect();
        (output.len() <= MAX_OUTPUT).then(|| json!({ "code": code, "output": String::from_utf8_lossy(&output), "ms": self.begin.elapsed().as_millis() as u64 }))
    }
}

enum Event {
    Here(Result<i32>),
    There(Option<Value>),
}

pub fn run(program: &str) -> Result<i32> {
    let begin = Instant::now();
    let real = find(program)?;
    let words: Vec<OsString> = std::env::args_os().skip(1).collect();
    let dir = std::env::current_dir()?;
    let text: Option<Vec<String>> = words.iter().map(|w| w.to_str().map(String::from)).collect();
    // Someone who watches a terminal wants to see everything as it comes.
    let watched = std::io::stdout().is_terminal() || std::env::var_os(OFF).is_some();
    let Some(text) = text.filter(|t| !watched && checks::kind(&dir, program, t).is_some()) else { return plain(&real, &words) };

    // We are in the folder `bin` of the home.
    let home = std::env::current_exe()?.parent().and_then(|p| p.parent()).map(Into::into);
    let home = Home::open(home)?;
    let line = crate::command_line(&[vec![program.to_string()], checks::usual(program, text.clone())].concat());
    let ask = |what: &str, more: Value, patience| {
        let mut request = json!({ "do": what, "dir": dir, "line": line });
        request.as_object_mut()?.extend(more.as_object().cloned()?);
        usync_app::ask_running(&home, &request, patience)?.ok()
    };
    let Some(answer) = ask("check", json!({}), Duration::from_secs(3)) else { return plain(&real, &words) };
    let key = &answer["key"];
    let done = |here: Option<Value>, ready: bool| {
        ask("check_done", json!({ "key": key, "here": here, "waited": begin.elapsed().as_millis() as u64, "ready": ready }), Duration::from_secs(2));
    };
    let from_there = |said: &Value, ready: bool| {
        show(false, said["output"].as_str().unwrap_or_default().as_bytes());
        eprintln!("usync: the other PC has checked exactly these files{}", if ready { " ahead" } else { "" });
        done(None, ready);
        said["code"].as_i64().unwrap_or(1) as i32
    };
    if !answer["said"].is_null() {
        return Ok(from_there(&answer["said"], true));
    }
    let way = answer["run"].as_str().unwrap_or("here");
    if way == "halves" {
        // They are the same words with one more, so nothing else changes.
        let part = |n: u32| {
            let mut c = Command::new(&real);
            c.args(&words).args(&checks::half(program, &text, n)[text.len()..]);
            c
        };
        let mut local = Local::start(part(1), true)?;
        let other = json!({ "key": key, "line": checks::half_of_line(&line, 2) });
        let (code, there) = std::thread::scope(|s| {
            let there = s.spawn(|| ask("check_wait", other, PATIENCE));
            (local.end(), there.join().expect("a thread has failed"))
        });
        let mut code = code?;
        let output = |said: Option<&Value>| said.and_then(|s| s["output"].as_str()).unwrap_or_default().to_string();
        let first = output(local.said(code).as_ref());
        let second = output(match there {
            Some(said) => {
                show(false, output(Some(&said)).as_bytes());
                done(None, false);
                Some(said)
            }
            None => {
                eprintln!("usync: the other PC has no good result for its half, running it here");
                let mut local = Local::start(part(2), true)?;
                let last = local.end()?;
                code = if code == 0 { last } else { code };
                local.said(last)
            }
        }.as_ref());
        // Whoever reads only the end wants to know about all of them.
        if let Some(sum) = checks::sum([&first, &second]) {
            println!("\nusync: the tests ran in two halves, together:\n{sum}");
        }
        return Ok(code);
    }
    if way == "there" {
        let patience = answer["patience"].as_u64().map_or(PATIENCE, Duration::from_millis);
        if let Some(said) = ask("check_wait", json!({ "key": key }), patience) {
            return Ok(from_there(&said, false));
        }
        eprintln!("usync: the other PC has not finished, running here");
    }
    let race = way == "both";
    let mut command = Command::new(&real);
    command.args(&words);
    let mut local = Local::start(command, !race)?;
    if !race {
        let code = local.end()?;
        if let Some(said) = local.said(code) {
            done(Some(said), false);
        }
        return Ok(code);
    }
    let (tx, events) = mpsc::channel();
    let local = Arc::new(Mutex::new(local));
    std::thread::scope(|s| {
        let (l, t) = (local.clone(), tx.clone());
        s.spawn(move || {
            // Looks again and again, so that the winner can end it.
            loop {
                let mut l = l.lock().unwrap();
                match l.child.try_wait() {
                    Ok(None) => {}
                    _ => break drop(t.send(Event::Here(l.end()))),
                }
                drop(l);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let ask = &ask;
        s.spawn(move || tx.send(Event::There(ask("check_wait", json!({ "key": key }), PATIENCE))));
        for e in events {
            let code = match e {
                // The other PC has not made it, so this one goes on alone.
                Event::There(None) => continue,
                Event::There(Some(said)) => from_there(&said, false),
                Event::Here(code) => {
                    let (code, local) = (code?, local.lock().unwrap());
                    local.pieces.lock().unwrap().iter().for_each(|(error, p)| show(*error, p));
                    if let Some(said) = local.said(code) {
                        done(Some(said), false);
                    }
                    code
                }
            };
            // The one that is still running ends with us.
            std::process::exit(code);
        }
        anyhow::bail!("neither PC has finished")
    })
}
