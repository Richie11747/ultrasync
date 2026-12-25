//! The command line. `UltraSync.exe` and `usync.exe` are the same program; the
//! first one opens a window, the second one belongs to a terminal.
use anyhow::{bail, Result};
use clap::{CommandFactory, Parser, Subcommand};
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
use usync_net::client::{self, Way};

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
    /// Send files or folders to the other PC.
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Show the other PC and its free memory.
    Status,
    /// Open the window.
    #[command(hide = true)]
    App {
        /// Only the icon next to the clock.
        #[arg(long)]
        hidden: bool,
        /// Print the address of the page instead, for tests.
        #[arg(long)]
        no_window: bool,
    },
    /// Allow incoming connections from the local subnet (as administrator).
    #[command(hide = true)]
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
    let cli = Cli::parse();
    let home = Home::open(cli.home)?;
    let command = match cli.command {
        Some(c) => c,
        None if window => Command::App { hidden: false, no_window: false },
        None if own_console() => {
            let app = std::env::current_exe()?.with_file_name("UltraSync.exe");
            if app.exists() {
                usync_core::job::detached(app).arg("--home").arg(home.path()).spawn()?;
                return Ok(());
            }
            // SAFETY: no arguments. Nothing was printed to the console yet.
            unsafe { windows_sys::Win32::System::Console::FreeConsole() };
            Command::App { hidden: false, no_window: false }
        }
        None => return Ok(Cli::command().print_help()?),
    };
    match command {
        Command::App { hidden, no_window } => {
            usync_core::job::end_children_with_us()?;
            if !no_window {
                usync_app::log_to_file(&home)?;
            }
            usync_app::run(home, usync_app::Options { hidden, no_window })
        }
        Command::Send { paths } => usync_app::send(&home, &paths),
        Command::Firewall => usync_app::tools::firewall(),
        Command::Status => tokio::runtime::Runtime::new()?.block_on(status(&home)),
        Command::Run { auto, dir, get, command } => {
            usync_core::job::end_children_with_us()?;
            let line = command_line(&command);
            let code = tokio::runtime::Runtime::new()?.block_on(run_command(&home, auto, &dir, &get, &line))?;
            std::process::exit(code)
        }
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
            Note::Kept { file, other } => eprintln!("usync: {file} was also changed here, saving the other version as {other}"),
            Note::Received(n) => eprintln!("usync: {n} changed files received"),
        }
    }
}

async fn run_command(home: &Home, auto: bool, dir: &Path, get: &[String], line: &str) -> Result<i32> {
    let there = |peer: Peer| async move {
        let sent = run::prepare(dir, line, get).await?;
        run::remote(Way::Direct(home), &peer, &sent, &mut Terminal(&peer.name)).await
    };
    if !auto {
        return there(peers(home)?.remove(0)).await;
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
    match there(peer).await {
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
    fn commands_are_joined_with_quotes_where_needed() {
        let line = |a: &[&str]| super::command_line(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["cargo test && echo ok"]), "cargo test && echo ok");
        assert_eq!(line(&["git", "commit", "-m", "a b"]), "git commit -m \"a b\"");
    }
}
