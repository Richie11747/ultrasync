//! A stream of data in compressed blocks. Source code and what builds make shrink to
//! a half or a quarter, and compressing them is quicker than sending them even over
//! a gigabit cable.
use anyhow::{ensure, Context, Result};
use serde::de::DeserializeOwned;
use std::{
    future::Future,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use usync_core::protocol::{HEARTBEAT_LIMIT, MAX_FRAME};
use zstd::bulk::{Compressor, Decompressor};

const BLOCK: usize = 1 << 20;
/// Sent at once, so that a slow network still shows that it moves.
const PART: usize = 256 * 1024;
/// A block that fills slowly goes earlier, because the other side is waiting.
const PATIENCE: Duration = Duration::from_secs(1);
/// Higher levels save little more and are slower than a gigabit cable.
const LEVEL: i32 = 1;

async fn moving<T>(work: impl Future<Output = std::io::Result<T>>) -> Result<T> {
    Ok(timeout(HEARTBEAT_LIMIT, work).await.context("the transfer stalled")??)
}

/// The sending side. Nothing may be written past it until [`Packer::finish`].
pub struct Packer<'a, W: ?Sized> {
    to: &'a mut W,
    zstd: Compressor<'static>,
    block: Vec<u8>,
    sent: Instant,
}

impl<'a, W: AsyncWrite + Unpin + ?Sized> Packer<'a, W> {
    pub fn new(to: &'a mut W) -> Result<Self> {
        Ok(Self { to, zstd: Compressor::new(LEVEL)?, block: Vec::with_capacity(BLOCK), sent: Instant::now() })
    }

    pub async fn write(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let (now, later) = data.split_at(data.len().min(BLOCK - self.block.len()));
            self.block.extend_from_slice(now);
            data = later;
            self.send_if_ready().await?;
        }
        Ok(())
    }

    /// Exactly so many bytes from `r`.
    pub async fn copy(&mut self, r: &mut (impl AsyncRead + Unpin), mut bytes: u64) -> Result<()> {
        while bytes > 0 {
            let want = bytes.min((BLOCK - self.block.len()) as u64);
            let n = moving((&mut *r).take(want).read_buf(&mut self.block)).await?;
            ensure!(n > 0, "the transfer ended early");
            bytes -= n as u64;
            self.send_if_ready().await?;
        }
        Ok(())
    }

    async fn send_if_ready(&mut self) -> Result<()> {
        if self.block.len() == BLOCK || self.sent.elapsed() > PATIENCE {
            self.send().await?;
        }
        Ok(())
    }

    async fn send(&mut self) -> Result<()> {
        let packed = self.zstd.compress(&self.block)?;
        // Pictures and archives do not get smaller, so they go as they are.
        let data = if packed.len() < self.block.len() { &packed } else { &self.block };
        let mut head = (self.block.len() as u32).to_be_bytes().to_vec();
        head.extend((data.len() as u32).to_be_bytes());
        moving(self.to.write_all(&head)).await?;
        for part in data.chunks(PART) {
            moving(self.to.write_all(part)).await?;
        }
        self.block.clear();
        self.sent = Instant::now();
        Ok(())
    }

    pub async fn finish(mut self) -> Result<()> {
        if !self.block.is_empty() {
            self.send().await?;
        }
        moving(self.to.flush()).await
    }
}

/// The receiving side.
pub struct Unpacker<'a, R: ?Sized> {
    from: &'a mut R,
    zstd: Decompressor<'static>,
    block: Vec<u8>,
    /// So much of the block was read.
    at: usize,
}

impl<'a, R: AsyncRead + Unpin + ?Sized> Unpacker<'a, R> {
    pub fn new(from: &'a mut R) -> Result<Self> {
        Ok(Self { from, zstd: Decompressor::new()?, block: vec![], at: 0 })
    }

    /// At most `max` bytes, at least one.
    async fn some(&mut self, max: usize) -> Result<&[u8]> {
        if self.at == self.block.len() {
            let size = moving(self.from.read_u32()).await? as usize;
            let packed = moving(self.from.read_u32()).await? as usize;
            ensure!((1..=BLOCK).contains(&size) && (1..=size).contains(&packed), "a damaged block");
            let mut data = vec![0; packed];
            for part in data.chunks_mut(PART) {
                moving(self.from.read_exact(part)).await?;
            }
            // The size is a limit, so a small block cannot fill the memory.
            self.block = if packed < size { self.zstd.decompress(&data, size).context("a damaged block")? } else { data };
            ensure!(self.block.len() == size, "a damaged block");
            self.at = 0;
        }
        let from = self.at;
        self.at = self.block.len().min(from + max);
        Ok(&self.block[from..self.at])
    }

    pub async fn read(&mut self, bytes: usize) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(bytes);
        while data.len() < bytes {
            let missing = bytes - data.len();
            data.extend_from_slice(self.some(missing).await?);
        }
        Ok(data)
    }

    pub async fn copy(&mut self, w: &mut (impl AsyncWrite + Unpin), mut bytes: u64) -> Result<()> {
        while bytes > 0 {
            let data = self.some(bytes.min(BLOCK as u64) as usize).await?;
            moving(w.write_all(data)).await?;
            bytes -= data.len() as u64;
        }
        moving(w.flush()).await
    }

    /// One message from [`crate::frame::encode`].
    pub async fn message<T: DeserializeOwned>(&mut self) -> Result<T> {
        let len = u32::from_be_bytes(self.read(4).await?.try_into().expect("four bytes"));
        ensure!(len <= MAX_FRAME, "peer sent a message of {len} bytes, limit is {MAX_FRAME}");
        Ok(serde_json::from_slice(&self.read(len as usize).await?)?)
    }

    /// Both sides have to agree on where the stream ends.
    pub fn finish(self) -> Result<()> {
        ensure!(self.at == self.block.len(), "more data than expected");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;

    /// Data that no method makes smaller.
    fn noise(n: usize) -> Vec<u8> {
        let mut data = vec![0; n];
        blake3::Hasher::new().finalize_xof().fill(&mut data);
        data
    }

    #[tokio::test]
    async fn everything_arrives_as_it_was() {
        let (text, noise) = (b"let a = 1;\n".repeat(300_000), noise(2_500_000));
        let mut wire = vec![];
        let mut p = Packer::new(&mut wire).unwrap();
        p.write(&frame::encode(&("a", 7)).unwrap()).await.unwrap();
        p.write(&text).await.unwrap();
        p.write(b"").await.unwrap();
        p.copy(&mut noise.as_slice(), noise.len() as u64).await.unwrap();
        assert!(p.copy(&mut &b"short"[..], 6).await.is_err());
        p.finish().await.unwrap();
        assert!(wire.len() < noise.len() + 50_000, "{}", wire.len());

        let mut from = wire.as_slice();
        let mut u = Unpacker::new(&mut from).unwrap();
        assert_eq!(u.message::<(String, i32)>().await.unwrap(), ("a".into(), 7));
        assert!(u.read(text.len()).await.unwrap() == text);
        let mut got = vec![];
        u.copy(&mut got, noise.len() as u64).await.unwrap();
        assert!(got == noise);
        assert_eq!(u.read(5).await.unwrap(), b"short");
        u.finish().unwrap();
        assert!(from.is_empty());
    }

    #[tokio::test]
    async fn a_block_cannot_take_more_memory_than_it_says() {
        let bomb = zstd::bulk::compress(&vec![0; 50 << 20], 1).unwrap();
        for (size, packed) in [(BLOCK as u32, bomb.len() as u32), (u32::MAX, 8), (0, 0), (8, 9)] {
            let mut wire = [size.to_be_bytes(), packed.to_be_bytes()].concat();
            wire.extend(&bomb);
            assert!(Unpacker::new(&mut wire.as_slice()).unwrap().read(1).await.is_err(), "{size}");
        }
    }
}
