mod doctor;
mod menu;
mod serve;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::{
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use usync_core::{
    protocol::{OpenKind, Reply},
    Home, Peer,
};
use usync_jobs::{map, video};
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
    /// Serve the paired PC. Keep this running on both devices.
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
    /// Convert one video on both PCs. Needs ffmpeg on both.
    Video {
        input: PathBuf,
        /// Default: the input's name with "-converted.mp4".
        output: Option<PathBuf>,
        /// libx264, libx265 or another ffmpeg encoder with -crf and -preset.
        #[arg(long, default_value = "libx264")]
        codec: String,
        /// Quality, lower is better.
        #[arg(long, default_value_t = 20)]
        crf: u32,
        #[arg(long, default_value = "medium")]
        preset: String,
        /// Seconds per piece.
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
    /// Let paired PCs run a program on this PC, for example ffmpeg.
    Allow { program: String },
    /// Take that permission back.
    Disallow { program: String },
    /// Look for problems on this PC.
    Doctor,
    /// Allow incoming connections from the local subnet (as administrator).
    Firewall,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = Home::open(cli.home)?;
    usync_ai::job::end_children_with_us()?;
    let Some(command) = cli.command else {
        return menu::run(home.path()).await;
    };
    match command {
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
        Command::Video { input, output, codec, crf, preset, piece, alone } => {
            let output = output.unwrap_or_else(|| {
                let mut name = input.file_stem().unwrap_or_default().to_os_string();
                name.push("-converted.mp4");
                input.with_file_name(name)
            });
            let o = video::Options { codec, crf, preset, piece };
            let start = Instant::now();
            let s = video::convert(&home, &helpers(&home, alone)?, &input, &output, &o).await?;
            println!("Saved {}", output.display());
            report(&s, start);
            Ok(())
        }
        Command::Map { inputs, to, ext, alone, command } => {
            let tasks = map::tasks(&expand(inputs)?, &to, &ext)?;
            let start = Instant::now();
            let s = map::run(&home, &helpers(&home, alone)?, &command[0], &command[1..], &tasks).await?;
            report(&s, start);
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
        Command::Doctor => doctor::run(),
        Command::Firewall => menu::firewall(),
    }
}

fn helpers(home: &Home, alone: bool) -> Result<Vec<Peer>> {
    if alone { Ok(vec![]) } else { peers(home) }
}

fn report(s: &map::Summary, start: Instant) {
    println!("{:.0} s in total. This PC did {}, the other PC {}.", start.elapsed().as_secs_f64(), s.local, s.remote);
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
    println!("{} is ready on port {}", config.name, config.port);
    tokio::select! {
        r = usync_agent::serve(home, listener) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

async fn confirm(code: String) -> Result<bool> {
    println!("\n    Code: {code}\n");
    print!("Does the other PC show the same code? [y/N] ");
    std::io::stdout().flush()?;
    let line = tokio::task::spawn_blocking(|| {
        let mut l = String::new();
        std::io::stdin().read_line(&mut l).map(|_| l)
    })
    .await??;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes" | "a" | "ano" | "áno"))
}

async fn pair_listen(home: &Home) -> Result<()> {
    let config = home.config()?;
    let listener = TcpListener::bind(("0.0.0.0", config.pair_port)).await?;
    let fp = home.identity()?.fingerprint();
    let _announcement = discovery::announce_pairing(&config.name, fp, config.pair_port)
        .inspect_err(|e| eprintln!("automatic discovery is off: {e:#}"));
    println!("Waiting. Now run `usync pair` on the other PC.");
    let peer = pairing::respond(home, listener, confirm).await?;
    println!("Paired with {}.", peer.name);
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
            println!("Looking for a PC that runs `usync pair --listen`...");
            let mut found = discovery::find_pairing(Duration::from_secs(5)).await?;
            match found.len() {
                0 => bail!("none found; try `usync pair <ip address>`"),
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
    println!("Paired with {}.", peer.name);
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
    fn wildcards() {
        let m = |p: &str, n: &str| super::matches(p.as_bytes(), n.as_bytes());
        assert!(m("*.png", "a.b.png") && m("*", "x") && m("a?c*", "abcd"));
        assert!(!m("*.png", "a.jpg") && !m("a?c", "ac"));
    }
}
