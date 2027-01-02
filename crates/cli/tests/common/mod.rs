//! Real UltraSync programs for tests, each with a home of its own.
#![allow(dead_code)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use usync_core::{Config, Home, Peer};

pub struct Pc {
    pub home: Home,
    dir: PathBuf,
    running: Option<(Child, String, String)>,
}

impl Pc {
    pub fn new(dir: &Path, name: &str, port: u16) -> Self {
        let home = Home::open(Some(dir.join(name))).unwrap();
        home.save_config(&Config { name: name.into(), port, pair_port: port + 1, helper: true, ..Default::default() }).unwrap();
        Self { home, dir: dir.into(), running: None }
    }

    pub fn peer(&self) -> Peer {
        let c = self.home.config().unwrap();
        Peer { name: c.name, fingerprint: self.home.identity().unwrap().fingerprint(), addr: format!("127.0.0.1:{}", c.port) }
    }

    pub fn start(&mut self) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_usync"))
            .arg("--home")
            .arg(self.home.path())
            .args(["app", "--no-window"])
            .env("USYNC_CLAUDE", self.dir.join("fake.cmd"))
            .env("CLAUDE_CONFIG_DIR", self.dir.join("claude"))
            .env("USYNC_BACKUPS", self.home.path().with_extension("backups"))
            .env("USYNC_LANG", "en")
            // Counts only once somebody has chosen that games go first.
            .env("USYNC_PLAYING", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let url = lines.by_ref().map(|l| l.unwrap()).find(|l| l.starts_with("http")).unwrap();
        // The rest must be read, or the program would stop at a full pipe.
        std::thread::spawn(move || lines.for_each(drop));
        let (host, key) = url.trim_start_matches("http://").split_once("/#").unwrap();
        self.running = Some((child, host.into(), key.into()));
    }

    /// Like a power cut.
    pub fn kill(&mut self) {
        if let Some((mut child, ..)) = self.running.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    pub fn ask(&self, request: Value) -> Result<Value, String> {
        let (_, host, key) = self.running.as_ref().unwrap();
        let body = request.to_string();
        let mut s = TcpStream::connect(host).unwrap();
        write!(s, "POST /api HTTP/1.1\r\nHost: {host}\r\nX-UltraSync: {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        let answer: Value = serde_json::from_str(body).unwrap_or_default();
        if head.contains(" 200 ") { Ok(answer) } else { Err(answer["error"].to_string()) }
    }

    pub fn until(&self, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let state = self.wait(90, ready);
        state.unwrap_or_else(|state| panic!("waited too long for {what}: {:#}", state["tasks"]))
    }

    /// The first state that is `ready`, or the last one after so many seconds.
    pub fn wait(&self, seconds: u64, ready: impl Fn(&Value) -> bool) -> Result<Value, Value> {
        let begin = Instant::now();
        loop {
            let state = self.ask(json!({ "do": "state" })).unwrap();
            if ready(&state) {
                return Ok(state);
            }
            if begin.elapsed() > Duration::from_secs(seconds) {
                return Err(state);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        self.kill();
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().into()
}

/// One task from the state of the program.
pub fn task(state: &Value, id: &Value) -> Value {
    state["tasks"].as_array().unwrap().iter().find(|t| t["id"] == *id).cloned().unwrap()
}
