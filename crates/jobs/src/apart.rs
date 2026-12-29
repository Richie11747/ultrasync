//! Work under another account. That process alone touches projects, their
//! results and the commands, and it may write nowhere else. The one with the
//! keys and the network only passes connections on through a pipe.
use crate::{task, worker, Wire};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};
use tokio::{
    io::{copy, split, AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::NamedPipeServer,
    sync::Notify,
    time::sleep,
};
use usync_core::{
    protocol::{OpenKind, Reply},
    secret, Home,
};
use usync_net::{
    frame,
    pipe::{self, Listener},
};

#[derive(Serialize, Deserialize)]
enum Ask {
    /// Open as long as the other process lives. Work begins only after it,
    /// because it brings the login for Claude Code, which is not kept there.
    Hello { token: Option<String> },
    /// From now on the pipe is the connection of a paired PC.
    Serve(OpenKind),
}

static NEW_TOKEN: Notify = Notify::const_new();

/// Tells the other process, if there is one, that the login has changed.
pub fn token_changed() {
    NEW_TOKEN.notify_one();
}

/// Stays in touch with the process behind the pipe. Never returns.
pub async fn attend(home: Home, name: String) {
    loop {
        let greet = async {
            let token = secret::load(&home.token_file())?;
            let mut pipe = pipe::part(&name).await?;
            frame::write(&mut pipe, &Ask::Hello { token }).await?;
            ensure!(matches!(frame::read(&mut pipe).await?, Reply::Ok), "unexpected reply");
            tokio::select! {
                _ = pipe.read_u8() => {}
                _ = NEW_TOKEN.notified() => {}
            }
            anyhow::Ok(())
        };
        if let Err(e) = greet.await {
            eprintln!("{e:#}");
        }
        sleep(Duration::from_secs(1)).await;
    }
}

/// Lets the process behind the pipe serve this connection.
pub async fn forward(name: &str, s: &mut dyn Wire, kind: OpenKind) -> Result<()> {
    let mut pipe = pipe::part(name).await?;
    frame::write(&mut pipe, &Ask::Serve(kind)).await?;
    let ((mut from_pipe, mut to_pipe), (mut from, mut to)) = (split(pipe), split(s));
    tokio::select! {
        // It closes the pipe when everything is done.
        r = copy(&mut from_pipe, &mut to) => {
            // Windows calls a closed pipe an error.
            if let Err(e) = r.map(drop).or_else(|e| if e.kind() == std::io::ErrorKind::BrokenPipe { Ok(()) } else { Err(e) }) {
                return Err(e).context("PART_MISSING: the part that runs commands has ended");
            }
            to.flush().await?;
        }
        // The other PC has left, and dropping the pipe tells it there.
        _ = copy(&mut from, &mut to_pipe) => {}
    }
    Ok(())
}

static SERVING: AtomicU32 = AtomicU32::new(0);

/// Whether a paired PC sends a project here or takes back a result now.
pub fn serving() -> bool {
    SERVING.load(Ordering::SeqCst) > 0
}

struct Serving;

impl Drop for Serving {
    fn drop(&mut self) {
        SERVING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The process behind the pipe. `from` is the account of the one in front of it.
pub async fn serve(home: Home, name: &str, from: Option<&str>) -> Result<()> {
    let mut listener = Listener::new(name, from)?;
    loop {
        let mut s = listener.accept().await?;
        let (home, from) = (home.clone(), from.map(String::from));
        tokio::spawn(async move {
            if let Err(e) = answer(&home, &mut s, from.as_deref()).await {
                eprintln!("{e:#}");
            }
        });
    }
}

async fn answer(home: &Home, s: &mut NamedPipeServer, from: Option<&str>) -> Result<()> {
    match pipe::first(s, from).await? {
        Ask::Hello { token } => {
            worker::set_token(token);
            frame::write(s, &Reply::Ok).await?;
            task::resume(home)?;
            let _ = s.read_u8().await;
        }
        Ask::Serve(kind) => {
            SERVING.fetch_add(1, Ordering::SeqCst);
            let _one = Serving;
            if let Err(e) = crate::serve(home, s, kind).await {
                let _ = frame::write(s, &Reply::Error(format!("{e:#}"))).await;
                return Err(e);
            }
        }
    }
    Ok(())
}
