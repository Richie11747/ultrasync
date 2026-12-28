use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;
use usync_core::protocol::{HEARTBEAT_LIMIT, MAX_FRAME};

/// One length-prefixed JSON message.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    ensure!(body.len() <= MAX_FRAME as usize, "message too large");
    let mut buf = (body.len() as u32).to_be_bytes().to_vec();
    buf.extend_from_slice(&body);
    Ok(buf)
}

pub async fn write<T: Serialize>(w: &mut (impl AsyncWrite + Unpin + ?Sized), msg: &T) -> Result<()> {
    w.write_all(&encode(msg)?).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin + ?Sized)) -> Result<T> {
    let len = r.read_u32().await?;
    ensure!(len <= MAX_FRAME, "peer sent a message of {len} bytes, limit is {MAX_FRAME}");
    let mut body = vec![0; len as usize];
    r.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

/// Copies exactly `bytes`, and fails when the other side stops moving.
pub async fn copy(r: &mut (impl AsyncRead + Unpin + ?Sized), w: &mut (impl AsyncWrite + Unpin + ?Sized), mut bytes: u64) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip() {
        let mut buf = Vec::new();
        write(&mut buf, &("a", 7)).await.unwrap();
        let got: (String, i32) = read(&mut buf.as_slice()).await.unwrap();
        assert_eq!(got, ("a".into(), 7));
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected_before_allocation() {
        let mut bytes: &[u8] = &u32::MAX.to_be_bytes();
        assert!(read::<String>(&mut bytes).await.is_err());
    }
}
