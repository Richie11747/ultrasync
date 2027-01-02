//! The command line. `UltraSync.exe` and `usync.exe` are the same program; the
//! first one opens a window, the second one belongs to a terminal.
mod browser;
mod check;
mod stand_in;
mod taskkill;

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use usync_core::{
    protocol::{OpenKind, Reply},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_jobs::run::{self, Note, Screen};
use usync_net::{
    client::{self, Way},
    links::Links,
    nearby::Place,
};

/// Joins two Windows PCs. Without a command, UltraSync.exe opens the window.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Directory with this device's identity and settings.
    #[arg(long, global = true, hide = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run a command in a copy of this folder on the other PC.
    ///
    /// Shows its output here and brings back the files it changed. Files in
    /// .gitignore are not copied. Example: usync run --auto -- cargo test
    Run {
        /// Use the other PC only when this one is short of power or memory.
        #[arg(long)]
        auto: bool,
        /// Project folder, instead of the current one.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Also bring back this ignored file or folder, e.g. target/release/app.exe
        #[arg(long)]
        get: Vec<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Run all checks of this project on both PCs at once.
    ///
    /// Types, lint, format and tests, or what is chosen for the project in the
    /// window. Shows what failed, and ends with 1 if anything did. With --browser it
    /// runs the browser tests (Playwright) instead, some files on each PC.
    Check {
        /// The browser tests. What follows after -- goes to Playwright.
        #[arg(long)]
        browser: bool,
        #[arg(last = true, requires = "browser")]
        words: Vec<String>,
        /// Project folder, instead of the current one.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Let Claude Code go on with this project on the other PC.
    ///
    /// It gets the project as it is now, works there without anyone watching,
    /// and the result comes back as a new git branch. Run by Claude Code, this
    /// hands over the current session. Example: usync handoff "finish the tests"
    Handoff {
        /// What to do. Not needed for a session that knows it.
        prompt: Vec<String>,
        /// Project folder, instead of the current one.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Number of the session to go on with.
        #[arg(long, env = "CLAUDE_CODE_SESSION_ID")]
        session: Option<String>,
        /// Start a new session.
        #[arg(long)]
        new: bool,
        /// Wait for the result and show it.
        #[arg(long)]
        wait: bool,
        /// Time at which whatever is done comes back, for example 6:30.
        #[arg(long, value_parser = until)]
        until: Option<u64>,
        #[arg(long)]
        model: Option<String>,
    },
    /// Show what the other PC is doing for this one, and what it has finished.
    Tasks,
    /// Does the work of a shift in the current folder.
    #[command(hide = true)]
    Shift {
        /// Folder with copies of projects.
        copies: PathBuf,
    },
    /// Send files or folders to the other PC.
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Let Claude Code on this PC use checks of the other one, or stop it.
    ///
    /// Adds one entry to the settings of Claude Code and one skill, and takes both
    /// back. With `guard` there is a second entry: before Claude Code stops working, it
    /// hears about checks that were fine before and are not any more. New sessions use it.
    Claude {
        #[arg(value_parser = ["on", "guard", "off"])]
        to: String,
    },
    /// Claude Code asks this before it stops working.
    #[command(hide = true)]
    News,
    /// Claude Code asks this when someone writes to it.
    #[command(hide = true)]
    Playing,
    /// Show the other PC and its free memory.
    Status,
    /// Let the other PC sleep, restart, shut down or wake up.
    Power {
        #[arg(value_parser = ["sleep", "restart", "shutdown", "wake"])]
        action: String,
    },
    /// Open the window.
    #[command(hide = true)]
    App {
        /// Only the icon next to the clock.
        #[arg(long)]
        hidden: bool,
        /// Print the address of the page instead, for tests.
        #[arg(long)]
        no_window: bool,
        /// Turn this PC into a silent one, or back.
        #[arg(long)]
        silent: Option<bool>,
    },
    /// Print what other PCs recognize this one by, for tests.
    #[command(hide = true)]
    Fingerprint,
    /// Allow incoming connections from the local subnet (as administrator).
    #[command(hide = true)]
    Firewall,
    /// The parts of a silent PC, which nobody uses and Windows starts by itself.
    #[command(hide = true)]
    Service {
        #[command(subcommand)]
        what: ServiceCommand,
        /// Another installation next to the real one, for tests.
        #[arg(long, global = true, default_value = "UltraSync")]
        id: String,
    },
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Turn this PC into a silent one (as administrator).
    Install {
        /// Leave the network card as it is, for tests.
        #[arg(long)]
        no_wake: bool,
    },
    /// Make it a usual PC again (as administrator). Received files stay.
    Remove,
    Receiver,
    Worker,
    Manager,
}

/// The next time the clock shows this, in milliseconds since 1970.
fn until(text: &str) -> Result<u64, String> {
    let parse = || {
        let (h, m) = text.split_once(':')?;
        let (h, m): (u64, u64) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    };
    let wanted = parse().ok_or("use a time like 6:30")?;
    let now = usync_core::clock::local();
    let part = |r: std::ops::Range<usize>| now[r].parse::<u64>().unwrap_or(0);
    let current = part(11..13) * 60 + part(14..16);
    let minutes = if wanted > current { wanted - current } else { wanted + 24 * 60 - current };
    Ok(usync_core::clock::now_ms() + minutes * 60_000)
}

/// Whether a double click made the console window we are in.
fn own_console() -> bool {
    let mut list = [0u32; 2];
    // SAFETY: the length matches the array.
    unsafe { windows_sys::Win32::System::Console::GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 }
}

/// `window` tells whether this program has no console of its own.
pub fn main(window: bool) -> Result<()> {
    let name = std::env::current_exe()?.file_stem().unwrap_or_default().to_ascii_lowercase();
    if name == usync_jobs::tools::TASKKILL {
        std::process::exit(taskkill::run(&std::env::args_os().skip(1).collect::<Vec<_>>()));
    }
    if let Some(program) = stand_in::program() {
        std::process::exit(stand_in::run(program)?);
    }
    let cli = Cli::parse();
    if let Some(Command::Service { what, id }) = cli.command {
        return service(cli.home, what, &id);
    }
    let home = Home::open(cli.home)?;
    let command = match cli.command {
        Some(c) => c,
        None if window => Command::App { hidden: false, no_window: false, silent: None },
        None if own_console() => {
            let app = std::env::current_exe()?.with_file_name("UltraSync.exe");
            if app.exists() {
                usync_core::job::detached(app).arg("--home").arg(home.path()).spawn()?;
                return Ok(());
            }
            // SAFETY: no arguments. Nothing was printed to the console yet.
            unsafe { windows_sys::Win32::System::Console::FreeConsole() };
            Command::App { hidden: false, no_window: false, silent: None }
        }
        None => return Ok(Cli::command().print_help()?),
    };
    match command {
        Command::App { hidden, no_window, silent } => {
            usync_core::job::end_children_with_us()?;
            if !no_window {
                usync_core::log::to_file(&home.path().join("logs"), "app")?;
            }
            usync_app::run(home, usync_app::Options { hidden, no_window, silent })
        }
        Command::Send { paths } => usync_app::send(&home, &paths),
        Command::Power { action } => {
            let name = usync_app::power(&home, &action)?;
            match action.as_str() {
                "wake" => println!("The signal for {name} was sent. Starting may take a minute."),
                "sleep" => println!("{name} goes to sleep."),
                _ => println!("{name} begins in 30 seconds."),
            }
            Ok(())
        }
        Command::Claude { to } => {
            usync_app::ensure_running(&home)?;
            usync_app::ask_running(&home, &json!({ "do": "set_claude", "on": to != "off", "guard": to == "guard" }), std::time::Duration::from_secs(60)).context("UltraSync does not answer")??;
            println!("{}", match to.as_str() {
                "on" => "New sessions of Claude Code use the other PC for checks.",
                "guard" => "New sessions of Claude Code use the other PC for checks, and hear about new mistakes before they stop working.",
                _ => "Claude Code is as it was before.",
            });
            Ok(())
        }
        Command::News => {
            if let Some(text) = news(&home) {
                println!("{}", json!({ "decision": "block", "reason": text }));
            }
            Ok(())
        }
        Command::Playing => {
            if playing(&home, None) {
                println!("{PLAYING}{}", if claude_there(&home) { MOVE } else { "" });
            }
            Ok(())
        }
        Command::Tasks => {
            let list = usync_app::tasks(&home)?;
            if list.is_empty() {
                println!("The other PC has nothing from this one.");
            }
            list.iter().for_each(show_task);
            Ok(())
        }
        Command::Handoff { prompt, dir, session, new, wait, until, model } => {
            let dir = std::path::absolute(dir)?;
            let work = usync_app::Handoff { dir, session: session.filter(|_| !new), prompt: prompt.join(" "), model, until };
            let (id, there) = usync_app::hand_over(&home, &work)?;
            if there {
                println!("The other PC has it. This one may sleep now.");
            } else {
                println!("The other PC is off or busy. It gets the work as soon as it is on; until then this one must stay awake.");
            }
            if wait {
                let task = usync_app::wait_for(&home, &id)?;
                show_task(&task);
                std::process::exit(i32::from(task["state"] == "failed" || task["shift"]["back"]["report"]["ended"] == "failed"));
            }
            Ok(())
        }
        Command::Shift { copies } => {
            use usync_jobs::shift;
            usync_core::job::end_children_with_us()?;
            if std::env::var_os(usync_jobs::claude::TOKEN).is_some() {
                usync_core::job::protect_us(true)?;
            }
            let dir = std::env::current_dir()?;
            // The words come from the other PC, so its language is the right one.
            std::env::set_var("USYNC_LANG", shift::order(&dir)?.lang);
            let ended = tokio::runtime::Runtime::new()?.block_on(shift::work(&dir, &copies, |line| println!("{line}")))?;
            std::process::exit(i32::from(ended == shift::Ended::Failed))
        }
        Command::Firewall => usync_app::tools::firewall(),
        Command::Service { .. } => unreachable!("has no home of its own"),
        Command::Fingerprint => {
            println!("{}", home.identity()?.fingerprint());
            Ok(())
        }
        Command::Status => tokio::runtime::Runtime::new()?.block_on(status(&home)),
        Command::Check { dir, browser, words } => {
            usync_core::job::end_children_with_us()?;
            let dir = std::path::absolute(dir)?;
            let fine = if browser { browser::run(&home, &dir, &words)? } else { check::run(&home, &dir)? };
            std::process::exit(i32::from(!fine))
        }
        Command::Run { auto, dir, get, command } => {
            usync_core::job::end_children_with_us()?;
            let line = command_line(&command);
            let code = tokio::runtime::Runtime::new()?.block_on(run_command(&home, auto, &std::path::absolute(dir)?, &get, &line))?;
            std::process::exit(code)
        }
    }
}

fn service(home: Option<PathBuf>, what: ServiceCommand, id: &str) -> Result<()> {
    use usync_service::{install, Part, Place};
    let place = Place::new(id)?;
    let part = match what {
        ServiceCommand::Receiver => Part::Receiver,
        ServiceCommand::Worker => Part::Worker,
        ServiceCommand::Manager => Part::Manager,
        ServiceCommand::Install { .. } | ServiceCommand::Remove => {
            let home = Home::open(home)?;
            let r = match what {
                ServiceCommand::Install { no_wake } => install::install(&place, home.path(), !no_wake),
                _ => install::remove(&place),
            };
            // The window that started this with administrator rights cannot see its output.
            usync_app::tools::note_silent(&home, &r);
            return r;
        }
    };
    usync_service::run(part, place)
}

/// One task in a few lines, for people and for Claude Code.
fn show_task(t: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let (back, report) = (&t["shift"]["back"], &t["shift"]["back"]["report"]);
    println!("{}: {} ({})", text(&t["state"]), text(&t["line"]), text(&t["dir"]));
    if let Some(e) = t["error"].as_str() {
        println!("  error: {e}");
    }
    for b in back["branches"].as_array().into_iter().flatten() {
        println!("  branch: {}", text(b));
    }
    if let Some(said) = report["said"].as_str().filter(|s| !s.is_empty()) {
        println!("  {}", said.replace('\n', "\n  "));
    } else if t["ended"].is_null() && !text(&t["last"]).is_empty() {
        println!("  last: {}", text(&t["last"]));
    }
}

struct Terminal<'a>(&'a str);

impl Screen for Terminal<'_> {
    fn output(&mut self, b: &[u8]) -> Result<()> {
        let mut out = std::io::stdout();
        out.write_all(b)?;
        Ok(out.flush()?)
    }

    fn note(&mut self, n: Note) {
        match n {
            Note::Sent { files, of, bytes } => eprintln!("usync: {} (sent {files} of {of} files, {:.1} MB)", self.0, bytes as f64 / 1e6),
            Note::Held(files) => eprintln!("usync: not sent, because it looks like a password: {}. You can allow it for this project in the window of UltraSync.", files.join(", ")),
            Note::Kept { file, other } => eprintln!("usync: {file} was also changed here, saving the other version as {other}"),
            Note::Steps(_) => {}
            Note::Received(n) => eprintln!("usync: {n} changed files received"),
        }
    }
}

/// What Claude Code should know before it stops working. Whatever goes wrong here must
/// not keep it from that.
fn news(home: &Home) -> Option<String> {
    let input: Value = serde_json::from_reader(std::io::stdin()).ok()?;
    // It goes on only because of us, or of someone else.
    if input["stop_hook_active"] == true {
        return None;
    }
    let request = json!({ "do": "check_news", "dir": input["cwd"].as_str()? });
    let answer = usync_app::ask_running(home, &request, std::time::Duration::from_secs(20))?.ok()?;
    Some(format!("UltraSync has checked these files on the other PC.\n\n{}\n\nIf this comes from your changes, repair it before you stop. If not, only mention it in a sentence. You will not hear about it again.", answer.as_str()?))
}

/// What Claude Code should know while someone plays.
const PLAYING: &str = "UltraSync: someone is playing a game on this PC right now, and it should stay smooth. \
Start every command that may take longer than about 10 seconds (build, tests, install, scripts) in the Bash tool with \
usync run --auto -- <command>. It runs on the second PC if that one has the programs for it, and here otherwise. Changed \
files come back, but those in .gitignore only with --get <path>. Let what stays here use few threads, and open no windows.";

/// Added when Claude Code can work on the other PC.
const MOVE: &str = " You take memory and processor time from the game yourself. If more than a few minutes of work are left, \
offer once in one sentence to go on there: after a yes run usync handoff \"what is left to do\", then say that Claude Code and \
VS Code can be closed here and that the result comes back as a new branch.";

/// Whether Claude Code is logged in on a PC that is on and helps.
fn claude_there(home: &Home) -> bool {
    let state = usync_app::ask_running(home, &json!({ "do": "state" }), std::time::Duration::from_secs(2));
    let Some(Ok(s)) = state else { return false };
    s["peers"].as_array().is_some_and(|all| all.iter().any(|p| p["online"] == true && p["stats"]["helper"] == true && p["stats"]["claude"] == true))
}

/// Whether someone plays here, however little this PC has to do. `took` is how long the
/// other PC has just worked for this one, in milliseconds.
fn playing(home: &Home, took: Option<u64>) -> bool {
    matches!(usync_app::ask_running(home, &json!({ "do": "playing", "took": took }), std::time::Duration::from_secs(2)), Some(Ok(v)) if v == true)
}

/// Programs in a command line that this PC has, but maybe not the other one. Words of the
/// shell itself and programs of the project are not among them.
fn programs(line: &str, installed: impl Fn(&str) -> bool) -> Vec<String> {
    // UltraSync brings these to every PC that helps.
    const THERE: [&str; 6] = ["node", "npm", "npx", "git", "claude", "cmd"];
    let mut found: Vec<String> = vec![];
    for part in line.split(['&', '|', '(', ')']) {
        let word = part.split_whitespace().next().unwrap_or_default().trim_matches('"').to_lowercase();
        let word = word.strip_suffix(".exe").unwrap_or(&word).to_string();
        let plain = !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || "-_.+".contains(c));
        if plain && !THERE.contains(&word.as_str()) && !found.contains(&word) && installed(&word) {
            found.push(word);
        }
    }
    found
}

/// Whether a program is in PATH.
fn installed(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| ["exe", "cmd", "bat", "com"].iter().any(|end| dir.join(format!("{program}.{end}")).is_file()))
}

/// The first of these programs that the other PC does not have.
async fn missing(home: &Home, peer: &Peer, programs: &[String]) -> Result<Option<String>> {
    // An empty folder, so that nothing has to be sent.
    let dir = home.path().join("ask");
    std::fs::create_dir_all(&dir)?;
    for p in programs {
        let sent = run::prepare(&dir, &format!("where /q {p}"), &[], false).await?;
        if run::remote(Way::Direct(home), peer, &sent, &mut Silence).await? != 0 {
            return Ok(Some(p.clone()));
        }
    }
    Ok(None)
}

struct Silence;

impl Screen for Silence {
    fn output(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn note(&mut self, _: Note) {}
}

async fn run_command(home: &Home, auto: bool, dir: &Path, get: &[String], line: &str) -> Result<i32> {
    let there = |peer: Peer| async move {
        let sent = run::prepare(dir, line, get, home.config()?.may_send_secrets(dir)).await?;
        let mut tries = 0;
        loop {
            let r = run::remote(Way::Direct(home), &peer, &sent, &mut Terminal(&peer.name)).await;
            if !r.as_ref().is_err_and(|e| e.is::<run::NotStarted>() && run::is_busy(e)) {
                return r;
            }
            // What our own UltraSync does ahead there makes way.
            let request = json!({ "do": "check_leave", "dir": dir });
            let installing = match usync_app::ask_running(home, &request, std::time::Duration::from_secs(5)) {
                Some(Ok(v)) => v == true,
                _ => return r,
            };
            // Whoever would also run it here does not wait for minutes.
            if tries >= if installing && !auto { run::INSTALLING } else { run::LEAVING } {
                return r;
            }
            if tries == 0 && installing {
                eprintln!("usync: {} still installs the packages of this project, waiting", peer.name);
            }
            tries += 1;
            tokio::time::sleep(run::PAUSE).await;
        }
    };
    if !auto {
        return there(peers(home)?.remove(0)).await;
    }
    let Some(peer) = home.peers()?.into_iter().next() else { return run::local(dir, line).await };
    let playing = playing(home, None);
    let here = tokio::task::spawn_blocking(SystemInfo::collect).await?;
    // Asking the other PC takes time, so only when there is a reason to.
    if !playing && here.cpu_load <= 60.0 && here.ram_available >= 2_000_000_000 {
        return run::local(dir, line).await;
    }
    let reason = match client::open(home, &peer, OpenKind::Info).await {
        Ok((_, Reply::Info { .. })) if playing => Some("someone plays here".into()),
        Ok((_, Reply::Info { system, .. })) => run::overloaded(&here, &system),
        Ok(_) => None,
        Err(e) => {
            eprintln!("usync: running here, {} is not available: {e:#}", peer.name);
            None
        }
    };
    let Some(reason) = reason else { return run::local(dir, line).await };
    match missing(home, &peer, &programs(line, installed)).await {
        Ok(Some(p)) => {
            eprintln!("usync: {reason}, but {} has no {p}, running here", peer.name);
            return run::local(dir, line).await;
        }
        // Then the command itself shows it.
        Err(e) => eprintln!("usync: {e:#}"),
        Ok(None) => {}
    }
    eprintln!("usync: {reason}, using {}", peer.name);
    let begin = std::time::Instant::now();
    match there(peer).await {
        Ok(code) => {
            self::playing(home, Some(begin.elapsed().as_millis() as u64));
            Ok(code)
        }
        Err(e) if e.downcast_ref::<run::NotStarted>().is_some() => {
            eprintln!("usync: running here instead, {e:#}");
            run::local(dir, line).await
        }
        r => r,
    }
}

/// One argument is taken as a whole command line, several are joined again.
fn command_line(args: &[String]) -> String {
    if let [line] = args {
        return line.clone();
    }
    let quote = |a: &String| {
        if a.is_empty() || a.contains([' ', '\t', '&', '|', '<', '>', '^', '(', ')', '"']) {
            format!("\"{}\"", a.replace('"', "\\\""))
        } else {
            a.clone()
        }
    };
    args.iter().map(quote).collect::<Vec<_>>().join(" ")
}

fn peers(home: &Home) -> Result<Vec<Peer>> {
    let peers = home.peers()?;
    if peers.is_empty() {
        bail!("no paired PC yet, open UltraSync and connect one");
    }
    Ok(peers)
}

async fn status(home: &Home) -> Result<()> {
    let gb = |b: u64| b as f64 / 1e9;
    let mut unreachable = 0;
    for peer in peers(home)? {
        match client::open(home, &peer, OpenKind::Info).await {
            Ok((_, Reply::Info { name, app_version, system: s })) => println!(
                "{name}: online, {}, {} threads, {:.1} of {:.1} GB RAM free, CPU load {:.0} %, UltraSync {app_version}",
                s.cpu, s.threads, gb(s.ram_available), gb(s.ram_total), s.cpu_load
            ),
            Ok(_) => bail!("{} sent an unexpected reply", peer.name),
            Err(e) => {
                unreachable += 1;
                println!("{}: offline, {e:#}", peer.name);
                let refused = format!("{e:#}").contains(" refused: ");
                // Whoever says no is neither asleep nor closed.
                match if refused { None } else { Links::new(home.clone()).look(&peer, true).await } {
                    Some(Place::Here(ip)) => println!("  Its network card answers at {ip}, so it is asleep or UltraSync is closed there."),
                    Some(Place::Gone) => println!("  Its network card does not answer in this network: it is off or asleep, without a cable, or in another network."),
                    None => {}
                }
            }
        }
    }
    if unreachable > 0 {
        bail!("{unreachable} PC(s) unreachable");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn programs_that_the_other_pc_may_not_have() {
        let find = |line: &str| super::programs(line, |p| ["cargo", "python", "npm", "git"].contains(&p));
        assert_eq!(find("cargo test"), ["cargo"]);
        assert_eq!(find("cd app && Cargo.exe build & python x.py | find \"a\" && cargo run"), ["cargo", "python"]);
        assert!(find("npm test && git status").is_empty(), "every helper has these");
        assert!(find("echo cargo & .\\cargo.exe").is_empty() && find("").is_empty());
    }

    #[test]
    fn times_of_day_are_in_the_next_24_hours() {
        for t in ["0:00", "6:30", "23:59"] {
            let ahead = super::until(t).unwrap() - usync_core::clock::now_ms();
            assert!(ahead <= 24 * 3600 * 1000 && ahead > 0, "{t}: {ahead}");
        }
        for bad in ["6", "24:00", "6:60", "x:y"] {
            assert!(super::until(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commands_are_joined_with_quotes_where_needed() {
        let line = |a: &[&str]| super::command_line(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["cargo test && echo ok"]), "cargo test && echo ok");
        assert_eq!(line(&["git", "commit", "-m", "a b"]), "git commit -m \"a b\"");
    }
}
