use crate::engine;
use anyhow::{bail, Context, Result};
use std::{fs::File, process::Stdio, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    time::sleep,
};
use usync_core::Home;

pub struct Worker {
    pub port: u16,
    pub child: Child,
}

/// Picks a free loopback port for a program that cannot report its own.
pub async fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port())
}

pub fn log_file(home: &Home, name: &str) -> Result<File> {
    let dir = home.path().join("logs");
    std::fs::create_dir_all(&dir)?;
    File::create(dir.join(name)).with_context(|| format!("creating the log {name}"))
}

/// Starts llama.cpp's RPC server on loopback. It has no authentication, so it
/// must never listen on the network; peers reach it only through the tunnel.
pub async fn start(home: &Home) -> Result<Worker> {
    let h = home.clone();
    let dir = tokio::task::spawn_blocking(move || engine::ensure(&h)).await??;
    let port = free_port().await?;
    let log = log_file(home, &format!("worker-{port}.log"))?;
    let mut child = Command::from(usync_core::job::command(dir.join("ggml-rpc-server.exe")))
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--cache"])
        .env("LLAMA_CACHE", home.path().join("cache"))
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .context("starting the AI worker")?;
    for _ in 0..100 {
        if let Some(status) = child.try_wait()? {
            bail!("the AI worker did not start ({status}), see logs\\worker-{port}.log");
        }
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return Ok(Worker { port, child });
        }
        sleep(Duration::from_millis(100)).await;
    }
    bail!("the AI worker did not start in time")
}
