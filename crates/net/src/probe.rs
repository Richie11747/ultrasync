//! Measuring the encrypted link, i.e. what an application really gets.
use crate::{client, Stream};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use usync_core::{
    protocol::{OpenKind, Reply, MAX_PROBE_BYTES},
    Home, Peer,
};

pub const ECHO_SIZE: usize = 64;
const CHUNK: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Link {
    pub rtt_p50_ms: f64,
    pub rtt_p99_ms: f64,
    pub up_mbps: f64,
    pub down_mbps: f64,
}

pub async fn measure(home: &Home, peer: &Peer) -> Result<Link> {
    measure_with(|k| client::open(home, peer, k)).await
}

/// Measures over connections that `open` makes.
pub async fn measure_with<F>(open: impl Fn(OpenKind) -> F) -> Result<Link>
where
    F: Future<Output = Result<(Stream, Reply)>>,
{
    let (rtt_p50_ms, rtt_p99_ms) = rtt(&open, 300).await?;
    Ok(Link {
        rtt_p50_ms,
        rtt_p99_ms,
        up_mbps: throughput(&open, true).await?,
        down_mbps: throughput(&open, false).await?,
    })
}

async fn rtt<F: Future<Output = Result<(Stream, Reply)>>>(open: &impl Fn(OpenKind) -> F, count: usize) -> Result<(f64, f64)> {
    let (mut s, _) = open(OpenKind::Echo).await?;
    let mut buf = [7u8; ECHO_SIZE];
    let mut ms = Vec::with_capacity(count);
    for _ in 0..count {
        let t = Instant::now();
        s.write_all(&buf).await?;
        s.flush().await?;
        s.read_exact(&mut buf).await?;
        ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    ms.sort_by(f64::total_cmp);
    Ok((ms[count / 2], ms[count * 99 / 100]))
}

/// A short run estimates the speed, then a run of about two seconds measures it.
async fn throughput<F: Future<Output = Result<(Stream, Reply)>>>(open: &impl Fn(OpenKind) -> F, up: bool) -> Result<f64> {
    let first = transfer(open, up, 4 << 20).await?;
    let bytes = (first * 1e6 / 8.0 * 2.0) as u64;
    transfer(open, up, bytes.clamp(4 << 20, MAX_PROBE_BYTES)).await
}

async fn transfer<F: Future<Output = Result<(Stream, Reply)>>>(open: &impl Fn(OpenKind) -> F, up: bool, bytes: u64) -> Result<f64> {
    let kind = if up { OpenKind::Upload { bytes } } else { OpenKind::Download { bytes } };
    let (mut s, _) = open(kind).await?;
    let t = Instant::now();
    if up {
        send(&mut s, bytes).await?;
        s.read_u8().await?;
    } else {
        receive(&mut s, bytes).await?;
    }
    Ok(bytes as f64 * 8.0 / 1e6 / t.elapsed().max(Duration::from_micros(1)).as_secs_f64())
}

pub async fn send(w: &mut (impl AsyncWrite + Unpin), mut left: u64) -> Result<()> {
    let buf = vec![0x5a; CHUNK];
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        w.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    w.flush().await?;
    Ok(())
}

pub async fn receive(r: &mut (impl AsyncRead + Unpin), bytes: u64) -> Result<()> {
    let n = tokio::io::copy(&mut r.take(bytes), &mut tokio::io::sink()).await?;
    anyhow::ensure!(n == bytes, "connection closed after {n} of {bytes} bytes");
    Ok(())
}
