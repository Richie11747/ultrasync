//! What a silent PC does with administrator rights: the three things below and
//! nothing else. A service without any network does them, and only the part
//! that talks to paired PCs may ask it to. None of them takes a command, a path
//! or any other text that would mean something to Windows.
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::{
    net::windows::named_pipe::NamedPipeClient,
    time::{sleep, timeout, Instant},
};
use usync_core::protocol::{Power, Reply, Signed};
use usync_jobs::Wire;
use usync_net::{
    frame::{self, copy},
    pipe,
};

/// Larger than any version of UltraSync, small enough for every disk.
pub const MAX_PROGRAM: u64 = 200 << 20;
const PATIENCE: Duration = Duration::from_secs(30);
/// Windows starts the manager again after a second.
const AGAIN: Duration = Duration::from_secs(20);

#[derive(Debug, Serialize, Deserialize)]
pub enum Act {
    Power(Power),
    /// Followed by the program, after `Ok`.
    Update { signed: Signed, bytes: u64 },
    /// The version that runs now talks to its owner, so the old one is no longer needed.
    Healthy,
}

/// The outer error means that nobody answered, the inner one that the manager
/// does not want to.
async fn answer(s: &mut (impl Wire + ?Sized)) -> Result<Result<()>> {
    Ok(match timeout(PATIENCE, frame::read(s)).await.context("the part with administrator rights does not answer")?? {
        Reply::Ok => Ok(()),
        Reply::Error(e) => Err(anyhow!(e)),
        _ => Err(anyhow!("unexpected reply")),
    })
}

/// Asks, and returns the connection after a good answer. After an update the
/// manager ends to start with the new version, and who comes just then has to
/// come again.
async fn begin(name: &str, act: &Act) -> Result<NamedPipeClient> {
    let until = Instant::now() + AGAIN;
    loop {
        let once = async {
            let mut pipe = pipe::part(name).await?;
            frame::write(&mut pipe, act).await?;
            anyhow::Ok((answer(&mut pipe).await?, pipe))
        };
        match once.await {
            Ok((answer, pipe)) => return answer.map(|()| pipe),
            // A PC that has just woken up must not fall asleep a second time.
            Err(e) if matches!(act, Act::Power(_)) || Instant::now() > until => return Err(e),
            Err(_) => sleep(Duration::from_millis(500)).await,
        }
    }
}

pub async fn ask(name: &str, act: &Act) -> Result<()> {
    begin(name, act).await.map(drop)
}

/// Passes a new version on. It is checked only there, where neither the network
/// nor commands can reach.
pub async fn update(name: &str, signed: Signed, bytes: u64, s: &mut dyn Wire) -> Result<()> {
    ensure!(bytes <= MAX_PROGRAM, "this is not UltraSync");
    let mut pipe = begin(name, &Act::Update { signed, bytes }).await?;
    frame::write(s, &Reply::Ok).await?;
    copy(s, &mut pipe, bytes).await?;
    answer(&mut pipe).await??;
    frame::write(s, &Reply::Ok).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use usync_net::pipe::Listener;

    #[tokio::test]
    async fn a_manager_that_starts_again_is_asked_again() {
        let name = format!("UltraSync.test.{}.manager", std::process::id());
        let mut l = Listener::new(&name, None).unwrap();
        for (act, second) in [(Act::Healthy, true), (Act::Power(Power::Sleep), false)] {
            let manager = async {
                // Ends without an answer, as it does after an update.
                drop(l.accept().await.unwrap());
                let mut s = timeout(Duration::from_secs(2), l.accept()).await.ok()?.unwrap();
                let _: Act = frame::read(&mut s).await.unwrap();
                frame::write(&mut s, &Reply::Error("no".into())).await.unwrap();
                Some(())
            };
            let (came, got) = tokio::join!(manager, ask(&name, &act));
            assert_eq!(came.is_some(), second, "{act:?}");
            // An answer is an answer, also when it is a bad one.
            assert_eq!(got.unwrap_err().to_string() == "no", second, "{act:?}");
        }
    }
}
