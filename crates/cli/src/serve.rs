use anyhow::{bail, Context, Result};
use clap::Args;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
};
use usync_ai::{engine, gguf, model, worker};
use usync_core::{
    protocol::{OpenKind, Reply},
    sysinfo::SystemInfo,
    Home, Peer,
};
use usync_net::{client, tunnel};
use usync_planner::{plan, Plan};

#[derive(Args)]
pub struct Options {
    /// Path of a GGUF file, or the name of a downloaded model.
    model: String,
    /// Context length in tokens.
    #[arg(long, default_value_t = 4096)]
    context: u32,
    /// Run this many layers on the other PC instead of deciding automatically.
    #[arg(long)]
    peer_layers: Option<u32>,
    /// Small model of the same family that guesses ahead on this PC. The large
    /// one then checks several words in one trip over the network.
    #[arg(long)]
    draft: Option<String>,
    /// How many tokens to guess at a time.
    #[arg(long, default_value_t = 3)]
    draft_max: u32,
}

struct Decision {
    plan: Plan,
    peer: Option<Peer>,
}

async fn decide(home: &Home, o: &Options, path: &Path) -> Result<Decision> {
    let gb = |b: u64| b as f64 / 1e9;
    let m = gguf::read(path)?;
    let mut local = tokio::task::spawn_blocking(SystemInfo::collect).await?;
    if let Some(d) = &o.draft {
        let need = gguf::read(&model::find(home, d)?)?.need(o.context);
        println!("The small model needs {:.1} GB here.", gb(need));
        local.ram_available = local.ram_available.saturating_sub(need);
    }
    println!("Model needs {:.1} GB with {} tokens of context.", gb(m.need(o.context)), o.context);
    println!("This PC has {:.1} GB free.", gb(local.ram_available));
    // Version 0.1 joins two PCs, so the first reachable one is used.
    let mut remote = None;
    for p in home.peers()? {
        match client::open(home, &p, OpenKind::Info).await {
            Ok((_, Reply::Info { system, .. })) => {
                println!("{} has {:.1} GB free.", p.name, gb(system.ram_available));
                remote = Some((p, system.ram_available));
                break;
            }
            Ok(_) => bail!("{} sent an unexpected reply", p.name),
            Err(e) => println!("{} is not available: {e:#}", p.name),
        }
    }
    let plan = match o.peer_layers {
        Some(0) => Plan::Local,
        Some(n) => Plan::Split { peer_layers: n.min(m.layers + 1) },
        None => plan(m, o.context, local.ram_available, remote.as_ref().map(|r| r.1)),
    };
    let peer = remote.map(|r| r.0);
    match (&plan, &peer) {
        (Plan::Local, _) => println!("Plan: only this PC. The model fits, and splitting it would not make it faster."),
        (Plan::Split { peer_layers }, Some(p)) => println!(
            "Plan: {} of {} layers on {}, the rest here. This adds memory, not speed.",
            peer_layers, m.layers + 1, p.name
        ),
        (Plan::Split { .. }, None) => bail!("the other PC is not available"),
        (Plan::TooBig { missing }, _) => println!(
            "Plan: not possible, about {:.1} GB of memory is missing. Close programs, or use a smaller model or a shorter --context.",
            gb(*missing)
        ),
    }
    Ok(Decision { plan, peer })
}

pub async fn explain(home: &Home, o: Options) -> Result<()> {
    decide(home, &o, &model::find(home, &o.model)?).await.map(|_| ())
}

pub async fn run(home: &Home, o: Options, port: u16) -> Result<()> {
    let path = model::find(home, &o.model)?;
    let d = decide(home, &o, &path).await?;
    // Otherwise the health check could be answered by another program.
    drop(TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("port {port} is taken, choose another with --port"))?);
    let h = home.clone();
    let dir = tokio::task::spawn_blocking(move || engine::ensure(&h)).await??;
    let log = worker::log_file(home, "llama-server.log")?;
    let mut cmd = Command::from(usync_core::job::command(dir.join("llama-server.exe")));
    cmd.arg("--model").arg(&path);
    cmd.args(["--host", "127.0.0.1", "--port", &port.to_string(), "--ctx-size", &o.context.to_string()]);
    if let Some(d) = &o.draft {
        cmd.arg("--model-draft").arg(model::find(home, d)?);
        // Always here: a guess that has to cross the network gains nothing.
        cmd.args(["--spec-type", "draft-simple", "--spec-draft-ngl", "0"]);
        cmd.args(["--spec-draft-n-max", &o.draft_max.to_string()]);
    }
    cmd.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).kill_on_drop(true);

    match (d.plan, d.peer) {
        (Plan::Local, _) => supervise(cmd, port, std::future::pending()).await,
        (Plan::Split { peer_layers }, Some(peer)) => {
            println!("Starting the worker on {}...", peer.name);
            let kind = OpenKind::Worker { engine: engine::BUILD.into() };
            let (mut control, reply) = client::open(home, &peer, kind).await?;
            let Reply::Worker { id } = reply else { bail!("{} sent an unexpected reply", peer.name) };
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            cmd.args(["--rpc", &listener.local_addr()?.to_string(), "--n-gpu-layers", &peer_layers.to_string()]);
            let name = peer.name.clone();
            let lost = async {
                let e = tokio::select! {
                    r = tunnel::heartbeat(&mut control) => r,
                    r = tunnel::forward(home.clone(), peer.clone(), id, listener) => r,
                };
                e.err().unwrap_or_else(|| anyhow::anyhow!("connection ended"))
                    .context(format!("lost {name}, which holds a part of the model"))
            };
            supervise(cmd, port, lost).await
        }
        _ => bail!("not enough memory"),
    }
}

/// Runs the server until it stops, Ctrl+C, or `lost` reports a failure.
async fn supervise(mut cmd: Command, port: u16, lost: impl std::future::Future<Output = anyhow::Error>) -> Result<()> {
    let mut child = cmd.spawn().context("starting llama-server")?;
    println!("Loading the model...");
    let ready = async {
        while !healthy(port).await {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        println!("Ready. OpenAI-compatible API: http://127.0.0.1:{port}/v1   Chat: http://127.0.0.1:{port}");
        println!("Press Ctrl+C to stop.");
        std::future::pending::<()>().await
    };
    let mut lost = std::pin::pin!(lost);
    let result = tokio::select! {
        status = child.wait() => {
            let status = status?;
            // The engine aborts as soon as the worker is gone, often before we
            // notice the loss ourselves. Give the real cause a moment to show.
            match tokio::time::timeout(Duration::from_secs(2), &mut lost).await {
                Ok(e) => Err(e),
                Err(_) => bail!("the AI engine stopped ({status}), see logs\\llama-server.log"),
            }
        }
        e = &mut lost => Err(e),
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = ready => unreachable!(),
    };
    let _ = child.kill().await;
    result
}

async fn healthy(port: u16) -> bool {
    let check = async {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await?;
        s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await?;
        let mut head = [0; 12];
        s.read_exact(&mut head).await?;
        std::io::Result::Ok(&head[9..] == b"200")
    };
    matches!(tokio::time::timeout(Duration::from_secs(2), check).await, Ok(Ok(true)))
}
