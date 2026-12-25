//! The command line. `UltraSync.exe` and `usync.exe` are the same program; the
//! first one opens a window, the second one belongs to a terminal.
mod menu;
mod serve;
mod setup;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::{
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use usync_app::tools;
use usync_core::{
    lang,
    protocol::{OpenKind, Reply, TaskInfo, TaskState},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_jobs::{map, parts, run, task, video};
use usync_net::{client, discovery, pairing, probe};

/// Joins two Windows PCs into one small cluster.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Directory with this device's identity and settings.
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the window. This is what happens without a command.
    App {
        /// Only the icon next to the clock.
        #[arg(long)]
        hidden: bool,
        /// Print the address of the page instead, for tests.
        #[arg(long)]
        no_window: bool,
    },
    /// The text menu for a terminal.
    Menu,
    /// Everything that runs in the background, without a window.
    Agent,
    /// Pair with another PC. Run with --listen on one and without on the other.
    Pair {
        /// Wait for the other device.
        #[arg(long, conflicts_with = "addr")]
        listen: bool,
        /// IP address, or ip:port, if the device is not found automatically.
        addr: Option<String>,
    },
    /// Forget a paired PC, by name or fingerprint.
    Unpair { peer: String },
    /// Show paired PCs and their hardware.
    Status,
    /// Measure the encrypted link to each paired PC.
    Bench,
    /// Download a model from Hugging Face. Without a file name, lists the files.
    Pull { repo: String, file: Option<String> },
    /// Explain where a model would run, without starting it.
    Plan(serve::Options),
    /// Run a model on one or both PCs, with an OpenAI-compatible API.
    Serve {
        #[command(flatten)]
        options: serve::Options,
        /// Local port of the API.
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    /// Prepare this PC: firewall, needed programs, start with Windows.
    Setup,
    /// Start `usync agent` with Windows, or stop doing so.
    Autostart {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Convert videos to MP4 on both PCs.
    ///
    /// Uses the graphics chip of each PC, one whole video at a time. With
    /// --quality, each video is cut into pieces for the processors of both PCs.
    Video {
        /// Video files or folders; * and ? work in the file name.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Folder for the results. Default: next to the first video.
        #[arg(long)]
        to: Option<PathBuf>,
        /// Slower, with slightly better quality.
        #[arg(long)]
        quality: bool,
        /// With --quality: libx264, libx265 or another ffmpeg encoder with -crf and -preset.
        #[arg(long, default_value = "libx264")]
        codec: String,
        /// With --quality: lower is better.
        #[arg(long, default_value_t = 20)]
        crf: u32,
        /// With --quality: a slower preset makes smaller files.
        #[arg(long, default_value = "medium")]
        preset: String,
        /// With --quality: seconds per piece.
        #[arg(long, default_value_t = 10)]
        piece: u32,
        /// Use only this PC, for comparison.
        #[arg(long)]
        alone: bool,
    },
    /// Run a program on many files, shared between both PCs.
    ///
    /// Example: usync map --to small --ext jpg photos\*.png -- ffmpeg -i {in} -vf scale=1920:-1 {out}
    Map {
        /// Input files; * and ? work in the file name.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Folder for the results.
        #[arg(long)]
        to: PathBuf,
        /// Extension of the results.
        #[arg(long)]
        ext: String,
        /// Use only this PC, for comparison.
        #[arg(long)]
        alone: bool,
        /// Program and its arguments, with {in} and {out} for the files.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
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
        /// Do not wait. The other PC goes on even if this one is turned off.
        /// Fetch the result later with `usync result`.
        #[arg(long, conflicts_with = "auto")]
        background: bool,
        /// Run the command this many times, shared between both PCs, with
        /// {part} and {parts} replaced: --parts 6 -- npx jest --shard={part}/{parts}
        #[arg(long, conflicts_with_all = ["auto", "background"], value_parser = clap::value_parser!(u32).range(1..=1000))]
        parts: Option<u32>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List the background tasks on the other PC.
    Tasks,
    /// Show the output of a background task, wait for its end and bring back
    /// the files it changed. Ctrl+C stops only the waiting.
    Result {
        /// Task number. Default: the newest one.
        task: Option<String>,
    },
    /// End a background task, or drop the result of a finished one.
    Cancel { task: String },
    /// Let paired PCs run any command on this PC, or stop that.
    Commands {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Let paired PCs run a program on this PC, for example ffmpeg.
    Allow { program: String },
    /// Take that permission back.
    Disallow { program: String },
    /// Install the newest version of UltraSync from GitHub.
    Update,
    /// Install a program that UltraSync needs, with winget.
    #[command(hide = true)]
    Install { id: String },
    /// Look for problems on this PC.
    Doctor,
    /// Allow incoming connections from the local subnet (as administrator).
    Firewall,
}

/// Whether a double click made the console window we are in.
fn own_console() -> bool {
    let mut list = [0u32; 2];
    // SAFETY: the length matches the array.
    unsafe { windows_sys::Win32::System::Console::GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 }
}

/// `window` tells whether this program has no console of its own.
pub fn main(window: bool) -> Result<()> {
    let mut cli = Cli::parse();
    let home = Home::open(cli.home.take())?;
    if cli.command.is_none() {
        let app = std::env::current_exe()?.with_file_name("UltraSync.exe");
        cli.command = Some(match (window, own_console()) {
            (true, _) => Command::App { hidden: false, no_window: false },
            (false, false) => Command::Menu,
            (false, true) if app.exists() => {
                usync_core::job::detached(app).arg("--home").arg(home.path()).spawn()?;
                return Ok(());
            }
            (false, true) => {
                // SAFETY: no arguments. Nothing was printed to the console yet.
                unsafe { windows_sys::Win32::System::Console::FreeConsole() };
                Command::App { hidden: false, no_window: false }
            }
        });
    }
    usync_core::job::end_children_with_us()?;
    match cli.command {
        Some(Command::App { hidden, no_window }) => {
            if !no_window {
                usync_app::log_to_file(&home)?;
            }
            usync_app::run(home, usync_app::Options { hidden, no_window })
        }
        Some(c) => tokio::runtime::Runtime::new()?.block_on(run_command_line(home, c)),
        None => unreachable!("set above"),
    }
}

async fn run_command_line(home: Home, command: Command) -> Result<()> {
    match command {
        Command::App { .. } => unreachable!("handled before"),
        Command::Menu => menu::run(home.path()).await,
        Command::Install { id } => tools::install(&id),
        Command::Agent => agent(home).await,
        Command::Pair { listen: true, .. } => pair_listen(&home).await,
        Command::Pair { addr, .. } => pair_connect(&home, addr).await,
        Command::Unpair { peer } => match home.remove_peer(&peer)? {
            0 => bail!("no paired device called {peer}"),
            _ => {
                println!("Forgot {peer}. Run the same on the other PC to remove this one there.");
                Ok(())
            }
        },
        Command::Status => status(&home).await,
        Command::Bench => bench(&home).await,
        Command::Pull { repo, file } => {
            let path = usync_ai::model::pull(&home, &repo, file.as_deref())?;
            println!("Saved {}", path.display());
            Ok(())
        }
        Command::Plan(o) => serve::explain(&home, o).await,
        Command::Serve { options, port } => serve::run(&home, options, port).await,
        Command::Setup => setup::run(&home),
        Command::Autostart { state } => setup::autostart(state == "on"),
        Command::Video { inputs, to, quality, codec, crf, preset, piece, alone } => {
            let inputs = expand(videos(inputs)?)?;
            let first = std::path::absolute(&inputs[0])?;
            let to = to.unwrap_or_else(|| first.parent().unwrap_or(&first).into());
            let tasks = map::tasks(&inputs, &to, "-converted", "mp4")?;
            if tasks.is_empty() {
                return Ok(());
            }
            let peers = if alone { vec![] } else { home.peers()? };
            let start = Instant::now();
            let done = if quality { None } else { video::fast(&home, &peers, &tasks).await? };
            let s = match done {
                Some(s) => s,
                None => {
                    // Without --quality we get here when there is no hardware encoder.
                    let preset = if quality { preset } else { "veryfast".into() };
                    let o = video::Options { codec, crf, preset, piece };
                    let mut sum = map::Summary::default();
                    for t in &tasks {
                        println!("{}", t.input.display());
                        let s = video::convert(&home, &peers, &t.input, &t.output, &o).await?;
                        sum.local += s.local;
                        sum.remote += s.remote;
                    }
                    sum
                }
            };
            println!("Saved in {}", to.display());
            report(&s, start);
            Ok(())
        }
        Command::Map { inputs, to, ext, alone, command } => {
            let tasks = map::tasks(&expand(inputs)?, &to, "", &ext)?;
            let start = Instant::now();
            let s = map::run(&home, &helpers(&home, alone)?, &command[0], &command[1..], &tasks).await?;
            report(&s, start);
            Ok(())
        }
        Command::Run { dir, get, command, background: true, .. } => {
            let peer = first_peer(&home)?;
            let id = run::background(&home, &peer, &dir, &command_line(&command), &get).await?;
            println!("Task {id} runs on {}. You can turn this PC off.", peer.name);
            println!("Its result: usync result {id}");
            Ok(())
        }
        Command::Run { dir, get, command, parts: Some(parts), .. } => {
            let line = command_line(&command);
            if !line.contains("{part}") {
                bail!("the command needs {{part}}, otherwise every part would do the same");
            }
            let peer = home.peers()?.into_iter().next();
            std::process::exit(parts::run(&home, peer.as_ref(), &dir, &line, parts, &get).await?)
        }
        Command::Update => usync_app::update::run(),
        Command::Tasks => {
            let tasks = tasks(&home, &first_peer(&home)?).await?;
            if tasks.is_empty() {
                println!("No tasks.");
            }
            for t in tasks {
                let state = match t.state {
                    TaskState::Running => "running".into(),
                    TaskState::Finished { code: 0 } => "finished".into(),
                    TaskState::Finished { code } => format!("failed with code {code}"),
                    TaskState::Interrupted => "interrupted".into(),
                };
                println!("{}  {state:<20}  started {:>9} ago  {}", t.id, duration(t.age), t.line);
            }
            Ok(())
        }
        Command::Result { task } => {
            let peer = first_peer(&home)?;
            let id = match task {
                Some(id) => id,
                None => tasks(&home, &peer).await?.into_iter().next().context("there are no tasks")?.id,
            };
            let code = task::fetch(&home, &peer, &id).await?;
            eprintln!("usync: task {id} ended with code {code}");
            std::process::exit(code)
        }
        Command::Cancel { task } => {
            task::drop_task(&home, &first_peer(&home)?, &task).await?;
            println!("Task {task} is gone.");
            Ok(())
        }
        Command::Run { auto, dir, get, command, .. } => {
            let code = run_command(&home, auto, &dir, &get, &command_line(&command)).await?;
            std::process::exit(code)
        }
        Command::Commands { state } => {
            let mut config = home.config()?;
            config.commands = state == "on";
            home.save_config(&config)?;
            println!("Paired PCs {} run commands here.", if config.commands { "may now" } else { "may not" });
            Ok(())
        }
        Command::Allow { program } => {
            let (name, path) = usync_jobs::program::allow(&home, &program)?;
            println!("Paired PCs may now run {name} here ({}).", path.display());
            Ok(())
        }
        Command::Disallow { program } => {
            let mut config = home.config()?;
            if config.programs.remove(&program.to_lowercase()).is_none() {
                bail!("{program} was not allowed");
            }
            home.save_config(&config)?;
            println!("Paired PCs may no longer run {program} here.");
            Ok(())
        }
        Command::Doctor => usync_app::doctor::run(),
        Command::Firewall => tools::firewall(),
    }
}

fn first_peer(home: &Home) -> Result<Peer> {
    Ok(peers(home)?.remove(0))
}

async fn tasks(home: &Home, peer: &Peer) -> Result<Vec<TaskInfo>> {
    match client::open(home, peer, OpenKind::Tasks).await? {
        (_, Reply::Tasks(t)) => Ok(t),
        _ => bail!("unexpected reply"),
    }
}

fn duration(s: u64) -> String {
    match s {
        0..=99 => format!("{s} s"),
        100..=5999 => format!("{} min", s / 60),
        6000..=172_799 => format!("{} h", s / 3600),
        _ => format!("{} days", s / 86_400),
    }
}

async fn run_command(home: &Home, auto: bool, dir: &Path, get: &[String], line: &str) -> Result<i32> {
    if !auto {
        return run::remote(home, &first_peer(home)?, dir, line, get).await;
    }
    let Some(peer) = home.peers()?.into_iter().next() else { return run::local(dir, line).await };
    let here = tokio::task::spawn_blocking(SystemInfo::collect).await?;
    // Asking the other PC takes time, so only when there is a reason to.
    if here.cpu_load <= 60.0 && here.ram_available >= 2_000_000_000 {
        return run::local(dir, line).await;
    }
    let reason = match client::open(home, &peer, OpenKind::Info).await {
        Ok((_, Reply::Info { system, .. })) => run::overloaded(&here, &system),
        Ok(_) => None,
        Err(e) => {
            eprintln!("usync: running here, {} is not available: {e:#}", peer.name);
            None
        }
    };
    let Some(reason) = reason else { return run::local(dir, line).await };
    eprintln!("usync: {reason}, using {}", peer.name);
    match run::remote(home, &peer, dir, line, get).await {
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

fn helpers(home: &Home, alone: bool) -> Result<Vec<Peer>> {
    if alone { Ok(vec![]) } else { peers(home) }
}

fn report(s: &map::Summary, start: Instant) {
    println!("{:.0} s in total. This PC did {}, the other PC {}.", start.elapsed().as_secs_f64(), s.local, s.remote);
}

/// Replaces folders by the videos in them.
fn videos(inputs: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    const TYPES: [&str; 12] = ["mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "mpg", "mpeg", "ts", "mts", "flv"];
    let mut files = vec![];
    for p in inputs {
        if !p.is_dir() {
            files.push(p);
            continue;
        }
        let mut found = vec![];
        for e in std::fs::read_dir(&p).with_context(|| format!("reading {}", p.display()))? {
            let f = e?.path();
            let ours = f.file_stem().is_some_and(|s| s.to_string_lossy().ends_with("-converted"));
            let video = f.extension().is_some_and(|x| TYPES.iter().any(|t| x.eq_ignore_ascii_case(t)));
            if f.is_file() && video && !ours {
                found.push(f);
            }
        }
        if found.is_empty() {
            bail!("no videos in {}", p.display());
        }
        found.sort();
        files.extend(found);
    }
    Ok(files)
}

/// Windows shells leave * and ? to the program.
fn expand(inputs: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    for p in inputs {
        let pattern = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if !pattern.contains(['*', '?']) {
            files.push(p);
            continue;
        }
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let before = files.len();
        for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            if e.file_type()?.is_file() && matches(pattern.as_bytes(), e.file_name().to_string_lossy().to_lowercase().as_bytes()) {
                files.push(e.path());
            }
        }
        if files.len() == before {
            bail!("no file matches {}", p.display());
        }
        files[before..].sort();
    }
    Ok(files)
}

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => (0..=name.len()).any(|i| matches(rest, &name[i..])),
        ([b'?', p @ ..], [_, n @ ..]) => matches(p, n),
        ([a, p @ ..], [b, n @ ..]) => a == b && matches(p, n),
        _ => false,
    }
}

async fn agent(home: Home) -> Result<()> {
    let config = home.config()?;
    let listener = TcpListener::bind(("0.0.0.0", config.port))
        .await
        .with_context(|| format!("port {} is taken, is the agent already running?", config.port))?;
    let fp = home.identity()?.fingerprint();
    let _announcement = discovery::announce_agent(&config.name, fp, config.port)
        .inspect_err(|e| eprintln!("automatic discovery is off: {e:#}"));
    usync_core::job::stay_awake();
    println!(
        "{} ({}, port {})",
        lang::t("Ready to help. Keep this window open.", "Pripravený pomáhať. Okno nechaj otvorené."),
        config.name,
        config.port
    );
    tokio::select! {
        r = usync_agent::serve(home, listener) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

async fn confirm(code: String) -> Result<bool> {
    println!("\n    {}: {code}\n", lang::t("Code", "Kód"));
    print!("{}", lang::t("Does the other PC show the same code? [y/N] ", "Ukazuje druhý PC rovnaký kód? [a/N] "));
    std::io::stdout().flush()?;
    let line = tokio::task::spawn_blocking(|| {
        let mut l = String::new();
        std::io::stdin().read_line(&mut l).map(|_| l)
    })
    .await??;
    Ok(lang::is_yes(&line))
}

async fn pair_listen(home: &Home) -> Result<()> {
    let config = home.config()?;
    let listener = TcpListener::bind(("0.0.0.0", config.pair_port)).await?;
    let fp = home.identity()?.fingerprint();
    let _announcement = discovery::announce_pairing(&config.name, fp, config.pair_port)
        .inspect_err(|e| eprintln!("automatic discovery is off: {e:#}"));
    println!("{}", lang::t("Waiting. Now start pairing on the other PC (menu 3).", "Čakám. Teraz spusti párovanie na druhom PC (voľba 3)."));
    let peer = pairing::respond(home, listener, confirm).await?;
    println!("{} {}.", lang::t("Paired with", "Spárované s"), peer.name);
    Ok(())
}

async fn pair_connect(home: &Home, addr: Option<String>) -> Result<()> {
    let candidates: Vec<SocketAddr> = match addr {
        Some(a) => {
            let port = home.config()?.pair_port;
            vec![a
                .parse()
                .or_else(|_| a.parse().map(|ip| SocketAddr::new(ip, port)))
                .context("expected an IP address, for example 192.168.0.20")?]
        }
        None => {
            println!("{}", lang::t("Looking for a PC that waits for pairing (menu 2 there)...", "Hľadám PC, ktorý čaká na spárovanie (tam voľba 2)..."));
            let mut found = discovery::find_pairing(Duration::from_secs(5)).await?;
            match found.len() {
                0 => bail!(lang::t(
                    "none found; is the other PC waiting (menu 2)? Otherwise give its IP address: usync pair <ip>",
                    "nič sa nenašlo; čaká druhý PC (voľba 2)? Ak áno, zadaj jeho IP adresu: usync pair <ip>",
                )),
                1 => found.remove(0).addrs,
                _ => {
                    let list: Vec<_> = found.iter().map(|f| format!("  {} {:?}", f.name, f.addrs)).collect();
                    bail!("several found, choose one with `usync pair <ip>`:\n{}", list.join("\n"));
                }
            }
        }
    };
    // A PC can have several addresses; use the first that accepts a connection.
    let mut chosen = *candidates.first().context("the device announced no address")?;
    if candidates.len() > 1 {
        for a in &candidates {
            if let Ok(Ok(_)) = tokio::time::timeout(client::CONNECT_TIMEOUT, tokio::net::TcpStream::connect(a)).await {
                chosen = *a;
                break;
            }
        }
    }
    let peer = pairing::initiate(home, chosen, confirm).await?;
    println!("{} {}.", lang::t("Paired with", "Spárované s"), peer.name);
    Ok(())
}

fn peers(home: &Home) -> Result<Vec<Peer>> {
    let peers = home.peers()?;
    if peers.is_empty() {
        bail!("no paired PC yet, start with `usync pair`");
    }
    Ok(peers)
}

async fn status(home: &Home) -> Result<()> {
    let gb = |b: u64| b as f64 / 1e9;
    let mut unreachable = 0;
    for peer in peers(home)? {
        match client::open(home, &peer, OpenKind::Info).await {
            Ok((_, Reply::Info { name, app_version, system: s })) => println!(
                "{name}: online, {}, {} threads, {:.1} of {:.1} GB RAM free, CPU load {:.0} %, usync {app_version}",
                s.cpu, s.threads, gb(s.ram_available), gb(s.ram_total), s.cpu_load
            ),
            Ok(_) => bail!("{} sent an unexpected reply", peer.name),
            Err(e) => {
                unreachable += 1;
                println!("{}: offline, {e:#}", peer.name);
            }
        }
    }
    if unreachable > 0 {
        bail!("{unreachable} device(s) unreachable");
    }
    Ok(())
}

async fn bench(home: &Home) -> Result<()> {
    for peer in peers(home)? {
        let l = probe::measure(home, &peer).await?;
        println!(
            "{}: round trip {:.2} ms (p99 {:.2} ms), up {:.0} Mbit/s, down {:.0} Mbit/s",
            peer.name, l.rtt_p50_ms, l.rtt_p99_ms, l.up_mbps, l.down_mbps
        );
        if l.up_mbps.min(l.down_mbps) < 120.0 {
            println!("  This is slow. Loading 9 GB of a model would take {:.0} min.", 72_000.0 / l.up_mbps / 60.0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands_are_joined_with_quotes_where_needed() {
        let line = |a: &[&str]| super::command_line(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["cargo test && echo ok"]), "cargo test && echo ok");
        assert_eq!(line(&["git", "commit", "-m", "a b"]), "git commit -m \"a b\"");
    }

    #[test]
    fn wildcards() {
        let m = |p: &str, n: &str| super::matches(p.as_bytes(), n.as_bytes());
        assert!(m("*.png", "a.b.png") && m("*", "x") && m("a?c*", "abcd"));
        assert!(!m("*.png", "a.jpg") && !m("a?c", "ac"));
    }
}
