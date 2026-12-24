//! One job on the other PC: send the input, wait, fetch the output.
use crate::program;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::{interval, timeout},
};
use tokio_rustls::server::TlsStream;
use usync_core::{
    protocol::{Job, OpenKind, Reply, HEARTBEAT, HEARTBEAT_LIMIT},
    Home, Peer,
};
use usync_net::{client, frame};

/// Copies exactly `bytes`, and fails when the other side stops moving.
pub(crate) async fn copy(r: &mut (impl AsyncRead + Unpin), w: &mut (impl AsyncWrite + Unpin), mut bytes: u64) -> Result<()> {
    let mut buf = vec![0; 256 * 1024];
    while bytes > 0 {
        let want = bytes.min(buf.len() as u64) as usize;
        let step = async {
            let n = r.read(&mut buf[..want]).await?;
            ensure!(n > 0, "the transfer ended early");
            w.write_all(&buf[..n]).await?;
            Ok(n as u64)
        };
        bytes -= timeout(HEARTBEAT_LIMIT, step).await.context("the transfer stalled")??;
    }
    w.flush().await?;
    Ok(())
}

/// The extension is all we take from the other PC's file names.
fn check_extension(e: &str) -> Result<()> {
    ensure!((1..=10).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()), "unusual file extension {e:?}");
    Ok(())
}

/// Agent side.
pub async fn serve(home: &Home, s: &mut TlsStream<TcpStream>, job: Job) -> Result<()> {
    let config = home.config()?;
    let program = config.programs.get(&job.program).with_context(|| {
        format!("{0} is not allowed there; run `usync allow {0}` on {1}", job.program, config.name)
    })?;
    // An update may have moved the program since it was allowed.
    let program = &if program.exists() { program.clone() } else { program::find(&job.program)? };
    check_extension(&job.input_ext)?;
    check_extension(&job.output_ext)?;
    let work = home.path().join("jobs");
    std::fs::create_dir_all(&work)?;
    let dir = tempfile::tempdir_in(&work)?;
    let input = dir.path().join(format!("input.{}", job.input_ext));
    let output = dir.path().join(format!("output.{}", job.output_ext));
    frame::write(s, &Reply::Ok).await?;
    copy(s, &mut File::create(&input).await?, job.input_bytes).await?;

    println!("running {} for a paired PC", job.program);
    let result = {
        let log = dir.path().join("log.txt");
        let mut run = std::pin::pin!(program::run(program, &job.args, &input, &output, &log));
        let mut tick = interval(HEARTBEAT);
        loop {
            tokio::select! {
                r = &mut run => break r,
                _ = tick.tick() => frame::write(s, &Reply::Running).await?,
                // The client sends nothing more, so this means it left.
                _ = s.read_u8() => {
                    println!("  no longer needed");
                    return Ok(());
                }
            }
        }
    };
    match result {
        Ok(()) => {
            let mut f = File::open(&output).await?;
            let bytes = f.metadata().await?.len();
            frame::write(s, &Reply::Done { bytes }).await?;
            copy(&mut f, s, bytes).await?;
            println!("  done");
        }
        Err(e) => {
            println!("  failed");
            frame::write(s, &Reply::Failed(format!("{e:#}"))).await?;
        }
    }
    Ok(())
}

/// Client side. The outer error means that the other PC is of no more use, the
/// inner one that only this job failed there.
pub async fn run(home: &Home, peer: &Peer, job: Job, input: &Path, output: &Path) -> Result<Result<()>> {
    let bytes = job.input_bytes;
    let (mut s, _) = client::open(home, peer, OpenKind::Job(job)).await?;
    copy(&mut File::open(input).await?, &mut s, bytes).await?;
    loop {
        let reply = timeout(HEARTBEAT_LIMIT, frame::read::<Reply>(&mut s))
            .await
            .context("the other PC went silent")?
            .context("the other PC closed the connection")?;
        match reply {
            Reply::Running => {}
            Reply::Done { bytes } => {
                copy(&mut s, &mut File::create(output).await?, bytes).await?;
                return Ok(Ok(()));
            }
            Reply::Failed(e) => return Ok(Err(anyhow::anyhow!(e))),
            Reply::Error(e) => bail!(e),
            _ => bail!("unexpected reply"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn extensions_cannot_carry_a_path() {
        for bad in ["", "a/b", "..\\x", "mp4:s", "a b", "averylongextension"] {
            assert!(super::check_extension(bad).is_err(), "{bad}");
        }
        super::check_extension("mp4").unwrap();
    }
}
