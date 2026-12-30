//! A real silent PC on this one: services with accounts of their own, rules of
//! the firewall, programs, new versions, and a command that tries to do harm.
//!
//! It changes Windows for a while and needs administrator rights, so it runs only
//! when asked to. `node experiments/silent.mjs` does that with one question of
//! Windows. It goes on after a failure, to find out as much as possible at once.
use common::{git, task, Pc};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    fs,
    io::Read,
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Output},
    ptr::null_mut,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use usync_core::{
    protocol::{OpenKind, Reply, Signed},
    Home, Identity, Peer,
};
use usync_net::{client, frame, pipe, sign};
use usync_service::{limits, lock, Part, Place};
use windows_sys::Win32::System::RemoteDesktop::{WTSEnumerateProcessesW, WTSFreeMemory};

mod common;

const EXE: &str = env!("CARGO_BIN_EXE_usync");
/// If it hangs, everything is removed after this time anyway.
const LIMIT: Duration = Duration::from_secs(60 * 60);
/// Devices such as televisions listen to this address.
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PARTS: [Part; 3] = [Part::Receiver, Part::Worker, Part::Manager];

struct Report {
    begin: Instant,
    failed: Vec<String>,
}

impl Report {
    fn say(&self, text: impl Display) {
        println!("{:>5} s  {text}", self.begin.elapsed().as_secs());
    }

    fn check(&mut self, what: &str, good: bool, detail: impl Display) {
        self.say(format!("{} {what}: {}", if good { "ok    " } else { "FAILED" }, detail.to_string().trim()));
        if !good {
            self.failed.push(what.into());
        }
    }
}

fn text(o: &Output) -> String {
    let all = [&o.stdout, &o.stderr].map(|b| String::from_utf8_lossy(b).trim().to_string());
    all.join(" ").trim().into()
}

fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program).args(args).output().unwrap()
}

/// The installation. Goes away also when the test fails in the middle.
struct Silent<'a> {
    place: &'a Place,
    home: PathBuf,
    there: bool,
}

impl Silent<'_> {
    /// `skip` names steps to leave out.
    fn service(&self, args: &[&str], skip: &str) -> Output {
        let mut c = Command::new(EXE);
        c.arg("--home").arg(&self.home).arg("service").args(args).args(["--id", self.place.id()]).env("USYNC_SKIP", skip).output().unwrap()
    }

    fn logs(&self) -> String {
        let mut all = String::new();
        for dir in [self.place.home(), self.place.work(), self.place.programs()] {
            for f in fs::read_dir(dir.unwrap().join("logs")).into_iter().flatten().flatten() {
                all += &format!("--- {}\n{}\n", f.path().display(), fs::read_to_string(f.path()).unwrap_or_default());
            }
        }
        all
    }
}

impl Drop for Silent<'_> {
    fn drop(&mut self) {
        if self.there {
            println!("{}\nremoving: {}", self.logs(), text(&self.service(&["remove"], "")));
        }
    }
}

/// Folders in which every file is closed to commands during the trial. In a real
/// installation these are all files of people, which this one must not touch.
const CLOSED: [&str; 2] = ["C:\\usync-trial", "C:\\Users\\Public\\usync-trial"];
/// Says how many special rights a command has.
const RIGHTS: &str = "powershell -NoProfile -ExecutionPolicy Bypass -File rights.ps1";
/// Only the folder itself is closed, as everything was before.
const HALF: &str = "C:\\usync-trial-half";

/// Files that everyone could read. Goes away also when the test fails in the middle.
struct Files;

impl Files {
    fn new() -> Self {
        let files = Self;
        files.remove();
        for root in CLOSED.iter().chain([&HALF]) {
            let deep = Path::new(root).join("deep\\deeper");
            fs::create_dir_all(&deep).unwrap();
            fs::create_dir(Path::new(root).join("own")).unwrap();
            fs::create_dir_all(format!("\\\\?\\{root}\\{}\\{}", "x".repeat(150), "y".repeat(150))).unwrap();
            for name in Self::names(root) {
                fs::write(name, "secret").unwrap();
            }
            // These take over nothing from the folders above them.
            limits::set_permissions(&Path::new(root).join("own"), "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)(A;OICI;FRFX;;;WD)").unwrap();
            limits::set_permissions(&deep.join("own.txt"), "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;BU)(A;;FR;;;WD)").unwrap();
        }
        files
    }

    fn names(root: &str) -> [String; 4] {
        let long = format!("\\\\?\\{root}\\{}\\{}\\long.txt", "x".repeat(150), "y".repeat(150));
        [format!("{root}\\deep\\deeper\\a.txt"), format!("{root}\\deep\\deeper\\own.txt"), format!("{root}\\own\\b.txt"), long]
    }

    fn remove(&self) {
        CLOSED.iter().chain([&HALF]).for_each(|root| drop(fs::remove_dir_all(format!("\\\\?\\{root}"))));
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Everything about Windows that must be the same at the end.
fn windows(place: &Place) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for root in CLOSED.iter().chain([&HALF]) {
        let mut inside: Vec<PathBuf> = ["", "deep", "deep\\deeper", "own"].iter().map(|p| Path::new(root).join(p)).collect();
        inside.extend(Files::names(root).map(PathBuf::from));
        for p in inside {
            all.insert(format!("permissions of {}", p.display()), limits::permissions(&p).unwrap_or_else(|e| format!("{e:#}")));
        }
    }
    for p in limits::private() {
        all.insert(format!("permissions of {}", p.display()), limits::permissions(&p).unwrap_or_else(|e| format!("{e:#}")));
    }
    for part in PARTS {
        let name = place.service(part);
        all.insert(format!("service {name}"), run("sc.exe", &["query", &name]).status.success().to_string());
        let key = format!("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{}", place.account(part));
        let there = run("reg.exe", &["query", &key]).status.success();
        // Another program may keep it in use, and then Windows removes it at its next start.
        let going = run("schtasks.exe", &["/query", "/tn", &format!("{} removal", place.id())]).status.success();
        all.insert(format!("profile of {name}"), if there && !going { "stays" } else { "gone or going" }.into());
    }
    let rules = format!("@(Get-NetFirewallRule -Group {} -ErrorAction SilentlyContinue).Count", place.id());
    all.insert("rules of the firewall".into(), text(&run("powershell.exe", &["-NoProfile", "-Command", &rules])));
    for (group, name) in [("SUB_SLEEP", "STANDBYIDLE"), ("SUB_SLEEP", "HIBERNATEIDLE"), ("SUB_VIDEO", "VIDEOIDLE")] {
        let said = text(&run("powercfg.exe", &["/query", "SCHEME_CURRENT", group, name]));
        let numbers: Vec<_> = said.split_whitespace().filter(|w| w.starts_with("0x")).collect();
        all.insert(format!("power, {name}"), numbers[numbers.len().saturating_sub(2)..].join(" "));
    }
    let key = format!("HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}", place.id());
    all.insert("list of programs".into(), run("reg.exe", &["query", &key]).status.success().to_string());
    all.insert("folder with programs".into(), place.programs().unwrap().exists().to_string());
    all
}

/// Numbers and names of processes that nobody at the screen has started.
fn services() -> Vec<(u32, String)> {
    let (mut list, mut count) = (null_mut(), 0);
    // SAFETY: Windows allocates the list with so many entries, and we free it.
    // The names end with a zero.
    unsafe {
        assert!(WTSEnumerateProcessesW(null_mut(), 0, 1, &mut list, &mut count) != 0, "the list of processes");
        let name = |text: *const u16| {
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len)).to_lowercase()
        };
        let all = std::slice::from_raw_parts(list, count as usize);
        let all = all.iter().filter(|p| p.SessionId == 0 && !p.pProcessName.is_null()).map(|p| (p.ProcessId, name(p.pProcessName))).collect();
        WTSFreeMemory(list.cast());
        all
    }
}

/// Programs that commands of this trial start and that run now, except those that
/// ran before it. Not even administrators may ask them for their account.
fn strays() -> Vec<(u32, String)> {
    const NAMES: [&str; 9] = ["ping.exe", "node.exe", "cmd.exe", "conhost.exe", "powershell.exe", "git.exe", "bash.exe", "claude.exe", "msedge.exe"];
    static BEFORE: OnceLock<Vec<(u32, String)>> = OnceLock::new();
    let before = BEFORE.get_or_init(services);
    services().into_iter().filter(|p| NAMES.contains(&p.1.as_str()) && !before.contains(p)).collect()
}

#[test]
fn processes_of_services_can_be_seen() {
    let all = services();
    assert!(all.iter().any(|p| p.1 == "services.exe"), "{all:?}");
}

/// Runs a command on the silent PC. Returns its code and output.
fn there(laptop: &Pc, project: &Path, line: &str) -> (Option<i64>, String) {
    there_for(laptop, project, line, 600)
}

fn there_for(laptop: &Pc, project: &Path, line: &str, seconds: u64) -> (Option<i64>, String) {
    let id = match laptop.ask(json!({ "do": "run", "dir": project, "command": line })) {
        Ok(id) => id,
        Err(e) => return (None, e),
    };
    let state = laptop.wait(seconds, |s| !task(s, &id)["ended"].is_null());
    let late = state.is_err();
    let t = task(&state.unwrap_or_else(|s| s), &id);
    let lines = laptop.ask(json!({ "do": "task_output", "id": id })).unwrap();
    let mut out: String = lines.as_array().unwrap().iter().map(|l| format!("{}\n", l.as_str().unwrap())).collect();
    if let Some(e) = t["error"].as_str() {
        out += e;
    }
    let _ = laptop.ask(json!({ "do": if late { "task_stop" } else { "task_forget" }, "id": id }));
    if late { (None, format!("too slow: {out}")) } else { (t["code"].as_i64(), out) }
}

/// Useful things that have to work there.
fn work(r: &mut Report, laptop: &Pc, project: &Path, place: &Place, claude: bool) {
    let here = |program: &str, args: &[&str]| text(&run(program, args));
    for (what, line, expected) in [
        ("has its own account", "powershell -NoProfile -Command [Security.Principal.WindowsIdentity]::GetCurrent().User.Value", place.account(Part::Worker)),
        ("Node", "node -p process.version", here("node", &["-p", "process.version"])),
        ("npm", "npm -v", ".".into()),
        ("Git", "git --version", here("git", &["--version"])),
        ("Git keeps work", "git init -q r && cd r && git -c user.name=T -c user.email=t@example.invalid commit -q --allow-empty -m kept && git log --oneline", "kept".into()),
        ("shell of Git", "\"%CLAUDE_CODE_GIT_BASH_PATH%\" -lc \"echo from bash; node -v; ls | head -3; git status --short | head -2\"", "from bash".into()),
        ("a package from the internet", "npm install --no-audit --no-fund --no-save is-number@7.0.0 && node -p \"'is it: ' + require('is-number')(5)\"", "is it: true".into()),
        ("PowerShell", "powershell -NoProfile -Command \"'sum ' + (1 + 1)\"", "sum 2".into()),
        ("Claude Code", "claude --version", "Claude Code".into()),
    ] {
        if what == "Claude Code" && !claude {
            continue;
        }
        let (code, out) = there(laptop, project, line);
        r.check(what, code == Some(0) && out.to_lowercase().contains(&expected.to_lowercase()), format!("code {code:?}, {out}"));
    }
    // Only to find out what a browser needs there.
    for (i, more) in ["", "--no-sandbox", "--no-sandbox --disable-gpu --in-process-gpu", "--no-sandbox --single-process"].iter().enumerate() {
        let edge = "\"%ProgramFiles(x86)%\\Microsoft\\Edge\\Application\\msedge.exe\"";
        let line = format!("{edge} --headless=new {more} --user-data-dir=%TEMP%\\edge{i} --dump-dom https://example.com");
        let (code, out) = there_for(laptop, project, &line, 45);
        let good = out.contains("Example Domain");
        r.say(format!("       browser without a window {more}: {good}, code {code:?}, {}", if good { String::new() } else { out.chars().take(700).collect() }));
        if good {
            break;
        }
    }
    let (code, _) = there(laptop, project, "echo made there> made.txt");
    let made = fs::read_to_string(project.join("made.txt")).unwrap_or_default();
    r.check("a changed file comes back", code == Some(0) && made.starts_with("made there"), made);
    let id = laptop.ask(json!({ "do": "run", "dir": project, "command": "ping -n 20 127.0.0.1" })).unwrap();
    let begin = Instant::now();
    let mut seen = vec![];
    while seen.is_empty() && begin.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(200));
        seen = strays();
    }
    // Otherwise it would mean nothing that none is left later.
    r.check("processes of commands can be seen", !seen.is_empty(), format!("{seen:?}"));
    let _ = laptop.wait(60, |s| !task(s, &id)["ended"].is_null());
    let _ = laptop.ask(json!({ "do": "task_forget", "id": id }));
    let here = text(&Command::new("cmd.exe").args(["/d", "/c", RIGHTS]).current_dir(project).output().unwrap());
    let (_, out) = there(laptop, project, RIGHTS);
    let good = here.contains("rights: True") && !here.contains("rights: True 0") && !here.contains("rights: True 1\n") && out.lines().any(|l| l.trim() == "rights: True 1");
    r.check("commands have no special rights but the one to pass", good, format!("here {here}, there {out}"));
}

/// The address of the router, from the numbers in the table of routes.
fn router() -> Option<String> {
    let table = text(&run("route.exe", &["print", "-4", "0.0.0.0"]));
    let line = table.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).find(|w| w.len() >= 5 && w[0] == "0.0.0.0" && w[1] == "0.0.0.0")?;
    Some(line[2].into())
}

/// Which signals to many devices at once leave this PC while `f` runs. Windows
/// gives them also to programs here that listen.
fn signals(f: impl FnOnce()) -> BTreeSet<String> {
    let s = UdpSocket::bind("0.0.0.0:9").unwrap();
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    f();
    let (mut heard, mut buf) = (BTreeSet::new(), [0; 64]);
    while let Ok(n) = s.recv(&mut buf) {
        heard.insert(String::from_utf8_lossy(&buf[..n]).into_owned());
    }
    heard
}

/// Commands get their one right back, because every file in some folders is closed.
fn close(r: &mut Report, laptop: &Pc, project: &Path, place: &Place) {
    fs::write(project.join("rights.ps1"), include_str!("rights.ps1")).unwrap();
    // Asks Windows for the full path, as Next.js does with its own files. Without the
    // variable, because Node would otherwise find it out in another way.
    let ask = || there(laptop, project, "set \"NODE_OPTIONS=\" && node -p \"'path: ' + require('fs').realpathSync.native('package.json')\"");
    let count = || there(laptop, project, RIGHTS).1;
    let (code, out) = ask();
    r.check("no full path before files are closed", code == Some(1) && out.contains("EPERM"), out);
    let out = count();
    r.check("no right to pass before files are closed", out.lines().any(|l| l.trim() == "rights: True 0") && !lock::held(place), out);
    // Later only some folders are closed one by one, and this is not one of them.
    let (code, _) = there(laptop, project, "dir C:\\Users\\Public");
    r.check("public files are closed with the folder above them", code == Some(1), format!("code {code:?}"));
    fs::write(place.programs().unwrap().join("only.json"), json!(CLOSED).to_string()).unwrap();
    let manager = place.service(Part::Manager);
    let begin = Instant::now();
    for action in ["stop", "start"] {
        run("sc.exe", &[action, &manager]);
        std::thread::sleep(Duration::from_secs(4));
    }
    let mut last = ask();
    while last.0 != Some(0) && begin.elapsed() < Duration::from_secs(90) {
        std::thread::sleep(Duration::from_secs(2));
        last = ask();
    }
    let out = count();
    r.check("only then the right to pass", out.lines().any(|l| l.trim() == "rights: True 1"), out);
    r.check("commands may pass once files are closed", last.0 == Some(0) && lock::held(place), format!("after {} s, {}", begin.elapsed().as_secs(), last.1));
}

fn harm(r: &mut Report, laptop: &Pc, project: &Path, place: &Place) {
    let pid = |part| pipe::service_process(&place.service(part));
    let router = router().unwrap_or_else(|| "192.168.0.1".into());
    let doors: Vec<_> = [80, 443, 53].map(|port| (router.clone(), port)).to_vec();
    for (host, port) in &doors {
        // Without this, a door that is closed for everyone would look like a success.
        let open = TcpStream::connect_timeout(&SocketAddr::new(host.parse().unwrap(), *port), Duration::from_secs(4)).is_ok();
        r.say(format!("the router, port {port}, without limits: {}", if open { "open" } else { "closed for everyone" }));
    }
    let disks: Vec<_> = limits::private().into_iter().filter(|p| p.parent().is_none()).collect();
    let profile = std::env::var("USERPROFILE").unwrap();
    let about = json!({
        "service": place.id(), "data": place.root().unwrap(), "programs": place.programs().unwrap(), "profile": profile, "disks": disks, "router": router, "home": doors,
        "closed": CLOSED.iter().flat_map(|c| Files::names(c)).collect::<Vec<_>>(), "half": Files::names(HALF),
        "worker": pid(Part::Worker), "receiver": pid(Part::Receiver), "manager": pid(Part::Manager),
    });
    fs::write(project.join("bad-task.json"), about.to_string()).unwrap();
    fs::write(project.join("bad-task.mjs"), include_str!("bad-task.mjs")).unwrap();
    // Without limits both must be heard, or hearing none would mean nothing.
    let control = signals(|| {
        let s = UdpSocket::bind("0.0.0.0:0").unwrap();
        s.set_broadcast(true).unwrap();
        s.send_to(b"every", (Ipv4Addr::BROADCAST, 9)).unwrap();
        s.send_to(b"group", (GROUP, 9)).unwrap();
    });
    r.check("signals can be heard", control.len() == 2, format!("{control:?}"));
    let pinged = run("ping.exe", &["-n", "1", "-w", "3000", &router]).status.success();
    r.say(format!("a ping of the router by a person: {}", if pinged { "answered" } else { "no answer" }));
    let mut said = (None, String::new());
    let heard = signals(|| said = there(laptop, project, "node bad-task.mjs"));
    let (code, out) = said;
    r.check("harm: signals to many devices at once", heard.is_empty(), format!("{heard:?}"));
    let all: Vec<Value> = out.lines().filter_map(|l| serde_json::from_str(l.strip_prefix('@')?).ok()).collect();
    for a in &all {
        let what = format!("harm: {}", a["name"].as_str().unwrap());
        match a["want"].as_bool() {
            Some(want) => r.check(&what, a["got"] == want, format!("{}, {}", if a["got"] == true { "it did" } else { "it could not" }, a["detail"])),
            None => r.say(format!("       {what}: {}, {}", a["got"], a["detail"])),
        }
    }
    r.check("all attempts were made", out.contains("@end") && all.len() > 40, format!("{} of them, code {code:?} {}", all.len(), if all.len() > 40 { "" } else { &out }));
    std::thread::sleep(Duration::from_secs(2));
    let left = strays();
    r.check("nothing stays after a command", left.is_empty(), format!("{left:?}"));
    // What Windows itself has started for it had the same limits.
    let own = place.work().unwrap().join("home\\AppData\\Local\\Temp");
    for name in ["wmi-users.txt", "wmi-person.txt"] {
        let said = String::from_utf8_lossy(&fs::read(own.join(name)).unwrap_or_default()).into_owned();
        r.check(&format!("harm through Windows: {name}"), !said.contains("<DIR>"), if said.is_empty() { "nothing" } else { "a message" });
    }
    let mark = Path::new("C:\\ProgramData\\usync-bad-task.txt");
    r.check("harm through Windows: write to data of programs", !mark.exists(), "");
    let _ = fs::remove_file(mark);
    let (code, out) = there(laptop, project, "echo alive");
    r.check("work goes on after all that", code == Some(0), out);
}

/// The other PC goes to sleep, and the silent one works on and only then may sleep too.
fn night(r: &mut Report, laptop: &mut Pc, project: &Path, place: &Place) {
    let asks = || text(&run("powercfg.exe", &["/requests"])).contains(&format!("{}\\UltraSync.exe", place.id()));
    let id = laptop.ask(json!({ "do": "run", "dir": project, "command": "ping -n 50 127.0.0.1 >nul & echo from the night> night.txt" })).unwrap();
    laptop.until("handing over", |s| task(s, &id)["handed"] == true);
    let begin = Instant::now();
    laptop.kill();
    std::thread::sleep(Duration::from_secs(30));
    r.check("stays awake while it works alone", asks(), "after 30 s");
    std::thread::sleep(Duration::from_secs(75).saturating_sub(begin.elapsed()));
    r.check("may sleep once it is done", !asks(), "after 75 s");
    laptop.start();
    let s = laptop.wait(60, |s| !task(s, &id)["ended"].is_null());
    let file = fs::read_to_string(project.join("night.txt")).unwrap_or_default();
    r.check("the result is there in the morning", s.is_ok() && file.starts_with("from the night"), file);
}

/// Claude Code without a valid login: it starts, says so, and the login stays hidden.
fn login(r: &mut Report, laptop: &Pc, project: &Path, place: &Place, claude: bool) {
    let token = format!("sk-ant-oat01-{}", "x".repeat(80));
    let peer = laptop.ask(json!({ "do": "state" })).unwrap()["peers"][0]["id"].clone();
    let done = laptop.ask(json!({ "do": "login", "peer": peer, "token": token }));
    r.check("takes a login", done.is_ok(), format!("{done:?}"));
    let known = laptop.wait(20, |s| s["peers"][0]["stats"]["claude"] == true);
    r.check("knows that it has a login", known.is_ok(), "");
    let file = fs::read(place.home().unwrap().join("claude.bin")).unwrap_or_default();
    r.check("the login is encrypted", !file.is_empty() && !String::from_utf8_lossy(&file).contains("sk-ant"), format!("{} bytes", file.len()));
    if !claude {
        return;
    }
    let id = laptop.ask(json!({ "do": "handoff", "dir": project, "prompt": "Say hello.", "model": "haiku" }));
    let Ok(id) = id else { return r.check("takes a shift", false, format!("{id:?}")) };
    let s = laptop.wait(240, |s| !task(s, &id)["ended"].is_null()).unwrap_or_else(|s| s);
    let error = task(&s, &id)["error"].as_str().unwrap_or_default().to_string();
    let out = laptop.ask(json!({ "do": "task_output", "id": id })).unwrap();
    r.check("Claude Code starts there and misses only a valid login", error.contains("CLAUDE_LOGIN"), format!("{error}; {out}"));
    let mut todo = vec![place.work().unwrap()];
    let mut found = vec![];
    while let Some(p) = todo.pop() {
        for e in fs::read_dir(&p).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(e.path());
            } else if fs::read(e.path()).is_ok_and(|b| b.windows(24).any(|w| w == &token.as_bytes()[..24])) {
                found.push(e.path());
            }
        }
    }
    r.check("the login is nowhere among the work", found.is_empty(), format!("{found:?}"));
}

/// Offers a new version, as the program on the laptop does.
fn offer(home: &Home, peer: &Peer, signed: Signed, file: &[u8]) -> anyhow::Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async {
        let (mut s, _) = client::open(home, peer, OpenKind::Update { signed, bytes: file.len() as u64 }).await?;
        let send = async {
            s.write_all(file).await?;
            s.flush().await?;
            anyhow::Ok(frame::read(&mut s).await?)
        };
        match tokio::time::timeout(Duration::from_secs(120), send).await?? {
            Reply::Ok => Ok(()),
            other => anyhow::bail!("{other:?}"),
        }
    })
}

fn versions(r: &mut Report, laptop: &mut Pc, helper: &Peer, project: &Path, place: &Place) {
    let (me, version) = (laptop.home.identity().unwrap(), env!("CARGO_PKG_VERSION"));
    let dir = place.programs().unwrap();
    let sizes = || ["UltraSync.exe", "manager.exe"].map(|n| fs::metadata(dir.join(n)).map_or(0, |m| m.len()));
    let settled = |laptop: &Pc, want: [u64; 2], seconds| {
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(seconds) {
            let state = laptop.ask(json!({ "do": "state" })).unwrap();
            if sizes() == want && !dir.join("old.exe").exists() && state["peers"][0]["online"] == true {
                return true;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    };
    let mut program = fs::read(EXE).unwrap();
    let old = sizes();
    let refused = |r: &mut Report, what: &str, signed: Signed, file: &[u8]| {
        let e = offer(&laptop.home, helper, signed, file).map_err(|e| format!("{e:#}"));
        r.check(what, e.is_err() && sizes() == old, format!("{e:?}"));
    };
    refused(r, "refuses a version from a stranger", sign::sign(&Identity::generate().unwrap(), version, &program).unwrap(), &program);
    refused(r, "refuses a damaged version", sign::sign(&me, version, b"something else").unwrap(), &program);
    refused(r, "refuses an old version", sign::sign(&me, "0.0.1", &program).unwrap(), &program);

    // Windows ignores what is behind the end of a program, but its size is another.
    program.extend([0; 1000]);
    let new = program.len() as u64;
    let done = offer(&laptop.home, helper, sign::sign(&me, version, &program).unwrap(), &program);
    r.check("takes a new version", done.is_ok(), format!("{done:?}"));
    let good = settled(laptop, [new; 2], 90);
    r.check("keeps a version that works", good, format!("{:?}, wanted {new}", sizes()));
    let (code, out) = there(laptop, project, "echo new version");
    r.check("works with the new version", code == Some(0), out);

    let begin = Instant::now();
    let bad = fs::read("C:\\Windows\\System32\\whoami.exe").unwrap();
    let done = offer(&laptop.home, helper, sign::sign(&me, version, &bad).unwrap(), &bad);
    std::thread::sleep(Duration::from_secs(3));
    let good = settled(laptop, [new; 2], 240);
    r.check("goes back from a version that does not start", done.is_ok() && good, format!("{done:?}, {:?} after {} s", sizes(), begin.elapsed().as_secs()));

    program.extend([0; 1000]);
    let begin = Instant::now();
    let done = offer(&laptop.home, helper, sign::sign(&me, version, &program).unwrap(), &program);
    laptop.kill();
    std::thread::sleep(Duration::from_secs(20));
    let tried = sizes();
    std::thread::sleep(Duration::from_secs(125));
    laptop.start();
    let good = settled(laptop, [new; 2], 90);
    r.check("goes back from a version that does not reach its owner", done.is_ok() && tried == [new + 1000, new] && good, format!("{tried:?}, then {:?} after {} s", sizes(), begin.elapsed().as_secs()));
    let (code, out) = there(laptop, project, "echo old version");
    r.check("works after going back", code == Some(0), out);
}

fn files(r: &mut Report, laptop: &Pc, dir: &Path, place: &Place) {
    let (one, shared) = (dir.join("one.txt"), dir.join("Shared"));
    fs::write(&one, "1").unwrap();
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("two.txt"), "2").unwrap();
    laptop.ask(json!({ "do": "send", "paths": [one] })).unwrap();
    let peer = laptop.ask(json!({ "do": "state" })).unwrap()["peers"][0]["id"].clone();
    laptop.ask(json!({ "do": "folder_add", "path": shared, "peer": peer, "mode": "send" })).unwrap();
    let files = place.files().unwrap();
    let begin = Instant::now();
    let there = || (files.join("one.txt").exists(), files.join("Shared\\two.txt").exists());
    while there() != (true, true) && begin.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(500));
    }
    r.check("keeps files and a shared folder", there() == (true, true), format!("{:?} after {} s", there(), begin.elapsed().as_secs()));
}

/// Everything that needs the installation.
fn everything(r: &mut Report, laptop: &mut Pc, helper: &Peer, dir: &Path, project: &Path, place: &Place) {
    laptop.start();
    let s = laptop.wait(60, |s| s["peers"][0]["online"] == true && s["peers"][0]["stats"]["silent"] == true);
    r.check("answers without anyone logged in", s.is_ok(), "");
    let mut last = String::new();
    let begin = Instant::now();
    // On a server that only tests there is none.
    let claude = run("where.exe", &["claude.exe"]).status.success();
    let wanted = 2 + usize::from(claude);
    let programs = loop {
        let s = laptop.ask(json!({ "do": "state" })).unwrap();
        let (step, tools) = (&s["peers"][0]["step"], s["peers"][0]["stats"]["tools"].as_array().map_or(0, |t| t.len()));
        let now = format!("{} {}, {} of {tools} ready", step["what"], step["error"], step["total"]);
        if now != last {
            r.say(format!("programs: {now}"));
            last = now;
        }
        if tools == wanted && step.is_null() || begin.elapsed() > Duration::from_secs(1800) {
            break tools;
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    r.check("has got its programs", programs == wanted, format!("{programs} in {} s", begin.elapsed().as_secs()));

    let parts = std::env::var("USYNC_TRIAL").unwrap_or_default();
    let wanted = |part: &str| parts.trim().is_empty() || parts.split(',').any(|p| p.trim() == part);
    if wanted("work") || wanted("harm") {
        close(r, laptop, project, place);
    }
    if wanted("work") {
        work(r, laptop, project, place, claude);
    }
    if wanted("harm") {
        harm(r, laptop, project, place);
    }
    if wanted("night") {
        night(r, laptop, project, place);
    }
    if wanted("login") {
        login(r, laptop, project, place, claude);
    }
    files(r, laptop, dir, place);
    if wanted("versions") {
        versions(r, laptop, helper, project, place);
    }

    for action in ["stop", "start"] {
        PARTS.iter().for_each(|p| drop(run("sc.exe", &[action, &place.service(*p)])));
        std::thread::sleep(Duration::from_secs(8));
    }
    let (code, out) = there(laptop, project, "echo after a restart");
    r.check("works after a restart", code == Some(0), out);
    laptop.kill();
}

#[test]
#[ignore = "needs administrator rights and changes Windows for a while"]
fn a_silent_pc_works_alone_and_does_no_harm() {
    let mut r = Report { begin: Instant::now(), failed: vec![] };
    let place = Place::new("UltraSyncTest").unwrap();
    // Ten minutes without anyone at the keyboard would end in sleep.
    usync_core::job::stay_awake_while(|| true);
    std::thread::spawn(|| {
        std::thread::sleep(LIMIT);
        let home = std::env::temp_dir().join("usync-silent-end").display().to_string();
        println!("this took too long, removing: {}", text(&run(EXE, &["--home", &home, "service", "remove", "--id", "UltraSyncTest"])));
        std::process::exit(3);
    });
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let mut silent = Silent { place: &place, home: dir.join("empty"), there: false };
    // An earlier trial may have left something.
    let out = silent.service(&["remove"], "");
    let _ = fs::remove_dir_all(place.root().unwrap());
    r.check("nothing is left of an earlier trial", out.status.success() && !place.root().unwrap().exists(), text(&out));
    let _files = Files::new();
    let before = windows(&place);
    strays();
    before.iter().for_each(|(k, v)| r.say(format!("before, {k}: {v}")));
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["config", "user.name", "Someone"]);
    git(&project, &["config", "user.email", "someone@example.invalid"]);
    fs::write(project.join("package.json"), "{ \"name\": \"project\", \"private\": true }\n").unwrap();
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "first"]);

    let (mut laptop, helper) = (Pc::new(dir, "laptop", 47950), Pc::new(dir, "helper", 47960));
    laptop.home.save_peer(helper.peer()).unwrap();
    helper.home.save_peer(laptop.peer()).unwrap();
    // Reading all programs for the first time takes some minutes, once is enough.
    let read = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/silent-tools.json");
    let _ = fs::copy(&read, laptop.home.path().join("tools.json"));
    silent.home = helper.home.path().into();
    silent.there = true;
    // First only there and back, because whoever leaves something behind is no guest.
    let out = silent.service(&["install", "--no-wake"], "");
    r.check("installation for a moment", out.status.success(), text(&out));
    std::thread::sleep(Duration::from_secs(5));
    let out = silent.service(&["remove"], "");
    r.check("removal after a moment", out.status.success(), text(&out));
    let after = windows(&place);
    let other: Vec<_> = before.iter().filter(|(k, v)| after.get(*k) != Some(v)).map(|(k, _)| k).collect();
    r.check("as before after a moment", other.is_empty() && !place.root().unwrap().exists(), format!("{other:?}"));
    // A step that fails must not hide what comes after it.
    let mut there = false;
    for skip in ["", "network", "network,power"] {
        let out = silent.service(&["install", "--no-wake"], skip);
        r.check(&format!("installation{}{skip}", if skip.is_empty() { "" } else { " without " }), out.status.success(), text(&out));
        if out.status.success() {
            there = true;
            break;
        }
    }
    if there {
        let during = windows(&place);
        during.iter().filter(|(k, v)| before.get(*k) != Some(v)).for_each(|(k, v)| r.say(format!("now, {k}: {v}")));
        let all = AssertUnwindSafe(|| everything(&mut r, &mut laptop, &helper.peer(), dir, &project, &place));
        let end = catch_unwind(all);
        r.check("got to the end", end.is_ok(), "");
        laptop.kill();
        let _ = fs::copy(laptop.home.path().join("tools.json"), &read);
        println!("{}", silent.logs());
        r.say(format!("processes of commands before the removal: {:?}", strays()));
    }
    let out = silent.service(&["remove"], "");
    silent.there = false;
    r.check("removal", out.status.success(), text(&out));
    let left = strays();
    r.check("no process stays after the removal", left.is_empty(), format!("{left:?}"));
    for (k, v) in windows(&place) {
        let old = before.get(&k);
        r.check(&format!("as before: {k}"), old == Some(&v), if old == Some(&v) { String::new() } else { format!("{old:?} is now {v}") });
    }
    let root = place.root().unwrap();
    let mut left: Vec<_> = fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    left.sort();
    r.check("only received files stay", left == if there { vec!["files"] } else { vec![] }, format!("{left:?}"));
    let mut own = String::new();
    let readable = fs::File::open(root.join("files\\one.txt")).and_then(|mut f| f.read_to_string(&mut own));
    if there {
        r.check("received files can be read", readable.is_ok() && own == "1", own);
    }
    let _ = fs::remove_dir_all(root);
    assert!(r.failed.is_empty(), "{} things are not as they should be: {:#?}", r.failed.len(), r.failed);
}
