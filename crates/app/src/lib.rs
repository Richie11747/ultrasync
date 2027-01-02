//! UltraSync with a window: what people normally use.
mod ahead;
mod care;
pub mod checks;
mod claude_code;
mod doctor;
mod download;
mod packages;
mod review;
mod server;
mod tasks;
pub mod tools;
mod update;
mod window;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use serde_json::{json, Value};
use usync_agent::Hub;
use usync_core::{
    config::{read_json, write_json},
    Home,
};
use usync_service::{install, Place};

pub use ahead::{Plan, Said, Unit, Want};
pub use claude_code::{STAND_INS, STAND_INS_NOTE};
pub use server::App;
pub use tasks::plain;

pub struct Options {
    /// Start only the icon next to the clock.
    pub hidden: bool,
    /// Print the address instead of opening a window.
    pub no_window: bool,
    /// Turn this PC into a silent one, or back.
    pub silent: Option<bool>,
}

/// How to reach the running program. Only this user can read the file.
#[derive(Serialize, Deserialize)]
struct Running {
    port: u16,
    key: String,
}

fn running_file(home: &Home) -> PathBuf {
    home.path().join("app.json")
}

/// Gives a request to an already running UltraSync. `None` if there is none,
/// otherwise its answer or why it refused.
pub fn ask_running(home: &Home, request: &Value, patience: Duration) -> Option<Result<Value>> {
    let r = read_json::<Running>(&running_file(home)).ok()??;
    let ask = || -> std::io::Result<Vec<u8>> {
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], r.port).into(), Duration::from_secs(1))?;
        s.set_read_timeout(Some(patience))?;
        let body = request.to_string();
        write!(
            s,
            "POST /api HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-UltraSync: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            r.port,
            r.key,
            body.len()
        )?;
        let mut all = vec![];
        s.read_to_end(&mut all)?;
        Ok(all)
    };
    let all = ask().ok()?;
    let end = all.windows(4).position(|w| w == b"\r\n\r\n")?;
    let answer: Value = serde_json::from_slice(&all[end + 4..]).unwrap_or_default();
    match all.get(9..12)? {
        b"200" => Some(Ok(answer)),
        b"422" => Some(Err(anyhow::anyhow!(answer["error"].as_str().unwrap_or("refused").to_string()))),
        // Something else uses that port now.
        _ => None,
    }
}

fn tell_running(home: &Home, request: &Value) -> bool {
    matches!(ask_running(home, request, Duration::from_secs(3)), Some(Ok(_)))
}

/// Starts UltraSync without its window, unless it already runs.
pub fn ensure_running(home: &Home) -> Result<()> {
    let state = json!({ "do": "state" });
    if tell_running(home, &state) {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let app = Some(exe.with_file_name("UltraSync.exe")).filter(|p: &PathBuf| Path::exists(p)).unwrap_or(exe);
    usync_core::job::detached(app).arg("--home").arg(home.path()).args(["app", "--hidden"]).spawn()?;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(250));
        if tell_running(home, &state) {
            return Ok(());
        }
    }
    bail!("UltraSync does not start")
}

/// Work for Claude Code on the other PC, from the command line.
#[derive(Serialize)]
pub struct Handoff {
    pub dir: PathBuf,
    /// Number of the session to go on with.
    pub session: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    /// Milliseconds since 1970.
    pub until: Option<u64>,
}

/// All tasks of the running UltraSync, the newest one first.
pub fn tasks(home: &Home) -> Result<Vec<Value>> {
    ensure_running(home)?;
    let state = ask_running(home, &json!({ "do": "state" }), Duration::from_secs(10)).context("UltraSync does not answer")??;
    Ok(state["tasks"].as_array().cloned().unwrap_or_default())
}

/// Waits for the end of a task, even if that takes all night. Returns the task.
pub fn wait_for(home: &Home, id: &str) -> Result<Value> {
    loop {
        // UltraSync itself may just be starting again after an update.
        if let Ok(list) = tasks(home) {
            let task = list.into_iter().find(|t| t["id"] == id).context("the task was removed")?;
            if !task["ended"].is_null() {
                return Ok(task);
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Hands work over through the running UltraSync and waits until the other PC
/// has it. Returns the number of the task, and false if that PC is off now: it
/// will get the work later.
pub fn hand_over(home: &Home, work: &Handoff) -> Result<(String, bool)> {
    ensure_running(home)?;
    let mut request = serde_json::to_value(work)?;
    request["do"] = "handoff".into();
    let id = ask_running(home, &request, Duration::from_secs(120)).context("UltraSync does not answer")??;
    let id = id.as_str().context("unexpected answer")?.to_string();
    for _ in 0..90 {
        std::thread::sleep(Duration::from_secs(1));
        let Some(Ok(state)) = ask_running(home, &json!({ "do": "state" }), Duration::from_secs(5)) else { continue };
        let Some(task) = state["tasks"].as_array().and_then(|l| l.iter().find(|t| t["id"] == id.as_str())) else { bail!("the work was removed") };
        if let Some(e) = task["error"].as_str() {
            bail!("{e}");
        }
        if task["handed"] == true {
            return Ok((id, true));
        }
    }
    Ok((id, false))
}

/// Lets the other PC sleep, restart, shut down or wake up, through the running
/// UltraSync. Returns its name.
pub fn power(home: &Home, action: &str) -> Result<String> {
    ensure_running(home)?;
    let state = ask_running(home, &json!({ "do": "state" }), Duration::from_secs(10)).context("UltraSync does not answer")??;
    let peers = state["peers"].as_array().context("SILENT_HERE: this PC only works for others")?;
    let on = |p: &&Value| p["online"] == true;
    // With more PCs, the one that this can concern.
    let peer = if action == "wake" { peers.iter().find(|p| !on(p)) } else { peers.iter().find(on) };
    let peer = peer.or(peers.first()).context("no paired PC yet, open UltraSync and connect one")?;
    let request = match action {
        "wake" => json!({ "do": "wake", "peer": peer["id"] }),
        _ => json!({ "do": "power_act", "peer": peer["id"], "action": action }),
    };
    ask_running(home, &request, Duration::from_secs(30)).context("UltraSync does not answer")??;
    Ok(peer["name"].as_str().unwrap_or_default().into())
}

/// Sends files through the running UltraSync, which is started if needed.
pub fn send(home: &Home, paths: &[PathBuf]) -> Result<()> {
    let paths = paths.iter().map(std::path::absolute).collect::<std::io::Result<Vec<_>>>()?;
    if let Some(p) = paths.iter().find(|p| !p.exists()) {
        bail!("{} does not exist", p.display());
    }
    ensure_running(home)?;
    ask_running(home, &json!({ "do": "send_here", "paths": paths }), Duration::from_secs(10)).context("UltraSync does not answer")??;
    Ok(())
}

impl App {
    /// The next start must not find us any more.
    fn closing(&self) {
        usync_core::game::stop();
        let _ = std::fs::remove_file(running_file(&self.hub.home));
    }
}

fn start_again(home: &Home, silent: Option<bool>) -> Result<()> {
    let mut c = usync_core::job::detached(std::env::current_exe()?);
    c.arg("--home").arg(home.path()).arg("app");
    if let Some(on) = silent {
        c.arg("--silent").arg(on.to_string());
    }
    c.spawn()?;
    Ok(())
}

/// Whether UltraSync already runs here, and then shows its window. An older one
/// makes way for us: whoever opens a new version wants to have it.
fn already_running(home: &Home) -> bool {
    let state = || ask_running(home, &json!({ "do": "state" }), Duration::from_secs(5));
    let Some(Ok(there)) = state() else { return false };
    if there["version"].as_str().is_some_and(care::older) {
        tell_running(home, &json!({ "do": "quit" }));
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(250));
            if state().is_none() {
                return false;
            }
        }
    }
    tell_running(home, &json!({ "do": "show" }))
}

/// Runs until the user quits. Must be called on the first thread, outside of
/// any tokio runtime.
pub fn run(home: Home, options: Options) -> Result<()> {
    if already_running(&home) {
        println!("UltraSync is already running.");
        return Ok(());
    }
    // An old computer may have only two cores.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    let (events, ask) = if options.no_window {
        (None, Default::default())
    } else {
        let (events, ask) = window::event_loop();
        (Some(events), ask)
    };
    let (app, url) = runtime.block_on(async {
        let installed = install::installed(&Place::default());
        let app = App::new(Hub::new(home.clone())?, ask.clone(), (installed || options.silent.is_some()).then_some(installed))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        write_json(&running_file(&home), &Running { port, key: app.key().into() })?;
        tokio::spawn(server::serve(app.clone(), listener));
        app.start(options.silent)?;
        tokio::spawn(watch(app.clone(), ask.clone()));
        anyhow::Ok((app.clone(), format!("http://127.0.0.1:{port}/#{}", app.key())))
    })?;
    usync_core::job::stay_awake_while({
        let app = app.clone();
        move || app.wants_awake()
    });
    match events {
        Some(events) => window::run(events, app, ask, url, options.hidden),
        None => {
            println!("{url}");
            runtime.block_on(tokio::signal::ctrl_c()).context("waiting")?;
            app.closing();
            Ok(())
        }
    }
}

/// Opens the window when the other PC asks for something.
async fn watch(app: Arc<App>, ask: window::Ask) {
    let mut before = app.waiting();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = app.waiting();
        if now > before {
            ask.show();
        }
        before = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Answers like a running UltraSync of some version, until it is asked to quit.
    fn running(home: &Home, version: &'static str) -> std::thread::JoinHandle<Vec<String>> {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        write_json(&running_file(home), &Running { port: l.local_addr().unwrap().port(), key: "k".into() }).unwrap();
        std::thread::spawn(move || {
            let mut asked = vec![];
            loop {
                let mut s = l.accept().unwrap().0;
                let mut buf = [0; 4096];
                let mut all = String::new();
                while !all.ends_with('}') {
                    let n = s.read(&mut buf).unwrap();
                    all += std::str::from_utf8(&buf[..n]).unwrap();
                }
                let request: Value = serde_json::from_str(all.split_once("\r\n\r\n").unwrap().1).unwrap();
                asked.push(request["do"].as_str().unwrap().to_string());
                write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}", json!({ "version": version })).unwrap();
                if ["quit", "show"].contains(&asked.last().unwrap().as_str()) {
                    return asked;
                }
            }
        })
    }

    #[test]
    fn an_older_version_makes_way_and_others_only_show_their_window() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(Some(d.path().into())).unwrap();
        assert!(!already_running(&home));
        for (version, stays, last) in [("0.6.0", false, "quit"), (env!("CARGO_PKG_VERSION"), true, "show"), ("999.0.0", true, "show")] {
            let there = running(&home, version);
            assert_eq!(already_running(&home), stays, "{version}");
            assert_eq!(there.join().unwrap(), ["state", last], "{version}");
        }
    }
}
