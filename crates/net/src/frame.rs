use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use usync_core::protocol::MAX_FRAME;

/// Writes one length-prefixed JSON message.
pub async fn write<T: Serialize>(w: &mut (impl AsyncWrite + Unpin), msg: &T) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    ensure!(body.len() <= MAX_FRAME as usize, "message too large");
    let mut buf = (body.len() as u32).to_be_bytes().to_vec();
    buf.extend_from_slice(&body);
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let len = r.read_u32().await?;
    ensure!(len <= MAX_FRAME, "peer sent a message of {len} bytes, limit is {MAX_FRAME}");
    let mut body = vec![0; len as usize];
    r.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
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
