//! Sending files between the two sides of a session.
//!
//! Small files go whole, many at a time. Large ones go alone and in blocks:
//! blocks that the receiver has in its old version, or from a transfer that was
//! interrupted, are not sent again.
use crate::{
    disk,
    index::{hash_file, Item, Known, State, OWN},
    session::Msg,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    future::Future,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
    time::{interval, timeout},
};
use usync_core::{paths::inside, protocol::HEARTBEAT};
use usync_net::{frame, Stream};

pub const SMALL: u64 = 2 << 20;
const BLOCK: usize = 1 << 20;
const STALL: Duration = Duration::from_secs(30);
/// Virus scanners make opening and creating files slow, so do several at once.
const READERS: usize = 8;
const WRITERS: usize = 16;

/// What the user sees while a session runs.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Progress {
    pub phase: Phase,
    pub name: String,
    pub files: u64,
    pub files_total: u64,
    pub bytes: u64,
    pub bytes_total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Scanning,
    Comparing,
    Transferring,
}

pub type Shared<T> = Arc<Mutex<T>>;

/// One side of a session: a folder, what we know about it, and the display.
#[derive(Clone)]
pub struct Side {
    pub root: PathBuf,
    pub skip: Vec<String>,
    pub state: Shared<State>,
    pub progress: Shared<Progress>,
    /// Where each content is, to recognize moved files.
    pub places: Arc<HashMap<String, String>>,
    /// Name of this PC, for the second version of a file.
    pub pc: String,
}

impl Side {
    pub fn show(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap());
    }

    fn known(&self, path: &str) -> Option<Item> {
        self.state.lock().unwrap().files.get(&crate::index::key(path)).and_then(|k| k.item.clone())
    }

    fn agreed(&self, item: Item) {
        let k = Known { agreed: Some(item.hash.clone()), item: Some(item.clone()) };
        self.state.lock().unwrap().files.insert(crate::index::key(&item.path), k);
    }
}

pub async fn read(s: &mut Stream) -> Result<Msg> {
    loop {
        match timeout(STALL * 2, frame::read(s)).await.context("the other PC went silent")?? {
            Msg::Running => {}
            Msg::Fail(e) => bail!(e),
            m => return Ok(m),
        }
    }
}

pub async fn write(s: &mut Stream, m: &Msg) -> Result<()> {
    timeout(STALL, frame::write(s, m)).await.context("the other PC went silent")?
}

async fn write_raw(s: &mut Stream, data: &[u8]) -> Result<()> {
    timeout(STALL, s.write_all(data)).await.context("the transfer stalled")??;
    Ok(())
}

async fn read_raw(s: &mut Stream, data: &mut [u8]) -> Result<()> {
    for part in data.chunks_mut(256 * 1024) {
        timeout(STALL, s.read_exact(part)).await.context("the transfer stalled")??;
    }
    Ok(())
}

/// Does long work while telling the other side that we are alive. Only for
/// moments in which the other side has nothing to say.
pub async fn busy<T: Send + 'static>(s: &mut Stream, work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let mut work = std::pin::pin!(blocking(work));
    let mut tick = interval(HEARTBEAT);
    tick.tick().await;
    loop {
        tokio::select! {
            r = &mut work => return r,
            _ = tick.tick() => write(s, &Msg::Running).await?,
            _ = s.read_u8() => bail!("the other PC left"),
        }
    }
}

pub fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> impl Future<Output = Result<T>> {
    let h = tokio::task::spawn_blocking(f);
    async { h.await? }
}

/// Result for each file of a batch, `None` if it went well.
pub type Results = Vec<Option<String>>;

fn text(e: anyhow::Error) -> Option<String> {
    Some(format!("{e:#}"))
}

/// Does everything that needs no data from the other side. Returns which files
/// have to be sent.
pub fn resolve(side: &Side, items: &[Item]) -> (Results, Vec<u32>) {
    let mut results = vec![None; items.len()];
    let mut need = vec![];
    for (i, item) in items.iter().enumerate() {
        let expected = side.known(&item.path);
        if item.is_dir() {
            match disk::make_dir(&side.root, item, expected.as_ref()) {
                Ok(done) => side.agreed(done),
                Err(e) => results[i] = text(e),
            }
            continue;
        }
        let from = side.places.get(&item.hash).and_then(|p| inside(&side.root, p).ok());
        let local = || -> Result<Option<Item>> {
            let tmp = disk::temporary(&side.root)?;
            let ready = match from {
                _ if item.size == 0 => fs::write(&tmp, "").is_ok(),
                Some(from) => disk::copy_existing(&from, item, &tmp),
                None => false,
            };
            if !ready {
                return Ok(None);
            }
            let placed = disk::place(&side.root, item, &tmp, expected.as_ref());
            let _ = fs::remove_file(&tmp);
            placed.map(Some)
        };
        match local() {
            Ok(Some(done)) => side.agreed(done),
            Ok(None) => need.push(i as u32),
            Err(e) => results[i] = text(e),
        }
    }
    (results, need)
}

/// Sends the listed files, in this order.
pub async fn send(s: &mut Stream, side: &Side, items: &[Item], need: &[u32]) -> Result<()> {
    let mut list = need.iter().map(|&i| items.get(i as usize).context("no such file")).collect::<Result<VecDeque<_>>>()?;
    if let [one] = list.make_contiguous() {
        if one.size > SMALL {
            return send_large(s, side, one).await;
        }
    }
    let mut reading = VecDeque::new();
    loop {
        while reading.len() < READERS {
            let Some(item) = list.pop_front() else { break };
            ensure!(item.size <= SMALL, "large files are sent alone");
            let (path, size) = (inside(&side.root, &item.path)?, item.size);
            let h = tokio::task::spawn_blocking(move || fs::read(path).ok().filter(|d| d.len() as u64 == size));
            reading.push_back((item, h));
        }
        let Some((item, h)) = reading.pop_front() else { break };
        side.show(|p| p.name = item.path.clone());
        match h.await? {
            Some(data) => {
                write(s, &Msg::File { ok: true }).await?;
                write_raw(s, &data).await?;
            }
            None => write(s, &Msg::File { ok: false }).await?,
        }
        side.show(|p| {
            p.files += 1;
            p.bytes += item.size;
        });
    }
    timeout(STALL, s.flush()).await.context("the transfer stalled")??;
    Ok(())
}

fn note(side: &Side, results: &mut Results, i: usize, r: Result<Item>) {
    match r {
        Ok(done) => side.agreed(done),
        Err(e) => results[i] = text(e),
    }
}

/// Receives the files that [`resolve`] did not find here.
pub async fn receive(s: &mut Stream, side: &Side, items: &[Item], need: &[u32], results: &mut Results) -> Result<()> {
    let mut writes: JoinSet<(usize, Result<Item>)> = JoinSet::new();
    for &i in need {
        let i = i as usize;
        let item = items[i].clone();
        let size = item.size;
        side.show(|p| p.name = item.path.clone());
        let Msg::File { ok } = read(s).await? else { bail!("unexpected message") };
        if !ok {
            note(side, results, i, Err(anyhow::anyhow!("the file cannot be read on the other PC")));
        } else if size > SMALL {
            ensure!(need.len() == 1, "large files are sent alone");
            let r = receive_large(s, side, item).await?;
            note(side, results, i, r);
        } else {
            let mut data = vec![0; size as usize];
            read_raw(s, &mut data).await?;
            if writes.len() >= WRITERS {
                let (i, r) = writes.join_next().await.context("no writer")??;
                note(side, results, i, r);
            }
            let side = side.clone();
            writes.spawn_blocking(move || (i, write_small(&side, &item, &data)));
        }
        side.show(|p| {
            p.files += 1;
            // Large files count their bytes while they arrive.
            p.bytes += if size > SMALL { 0 } else { size };
        });
    }
    while let Some(r) = writes.join_next().await {
        let (i, r) = r?;
        note(side, results, i, r);
    }
    Ok(())
}

fn write_small(side: &Side, item: &Item, data: &[u8]) -> Result<Item> {
    ensure!(*blake3::hash(data).to_hex() == *item.hash, "the file was changed during synchronization");
    let expected = side.known(&item.path);
    if expected.is_none() {
        return disk::create(&side.root, item, data);
    }
    let tmp = disk::temporary(&side.root)?;
    fs::write(&tmp, data)?;
    let r = disk::place(&side.root, item, &tmp, expected.as_ref());
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

type Hash = [u8; 32];

fn block_len(size: u64, i: usize) -> usize {
    (size - i as u64 * BLOCK as u64).min(BLOCK as u64) as usize
}

fn block_count(size: u64) -> usize {
    size.div_ceil(BLOCK as u64) as usize
}

/// Reads as much as is there, up to one block.
fn read_block(f: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            more => n += more,
        }
    }
    Ok(n)
}

fn block_hashes(path: &Path) -> Result<Vec<Hash>> {
    let mut f = fs::File::open(path)?;
    let mut buf = vec![0; BLOCK];
    let mut out = vec![];
    loop {
        match read_block(&mut f, &mut buf)? {
            0 => return Ok(out),
            n => out.push(*blake3::hash(&buf[..n]).as_bytes()),
        }
    }
}

async fn send_large(s: &mut Stream, side: &Side, item: &Item) -> Result<()> {
    side.show(|p| p.name = item.path.clone());
    let path = inside(&side.root, &item.path)?;
    let p = path.clone();
    let hashes = busy(s, move || Ok(block_hashes(&p).ok())).await?;
    let Some(hashes) = hashes.filter(|h| h.len() == block_count(item.size)) else {
        return write(s, &Msg::File { ok: false }).await;
    };
    write(s, &Msg::File { ok: true }).await?;
    write_raw(s, &hashes.concat()).await?;
    timeout(STALL, s.flush()).await.context("the transfer stalled")??;
    let Msg::Missing = read(s).await? else { bail!("unexpected message") };
    let mut missing = vec![0; hashes.len().div_ceil(8)];
    read_raw(s, &mut missing).await?;

    let mut f = fs::File::open(&path)?;
    let mut buf = vec![0; BLOCK];
    for i in 0..hashes.len() {
        let len = block_len(item.size, i);
        if missing[i / 8] >> (i % 8) & 1 == 1 {
            let (file, data, r) = tokio::task::spawn_blocking(move || {
                let r = f.seek(SeekFrom::Start(i as u64 * BLOCK as u64)).and_then(|_| read_block(&mut f, &mut buf[..len]));
                (f, buf, r)
            })
            .await?;
            (f, buf) = (file, data);
            // If the file shrank, the receiver notices by the hash.
            r?;
            write_raw(s, &buf[..len]).await?;
        }
        side.show(|p| p.bytes += len as u64);
    }
    timeout(STALL, s.flush()).await.context("the transfer stalled")??;
    side.show(|p| p.files += 1);
    Ok(())
}

/// Fills `part` with blocks from an earlier attempt and from the old version.
/// Returns a bitmap of what is missing.
fn collect(part: &Path, old: Option<&Path>, size: u64, hashes: &[Hash]) -> Result<Vec<u8>> {
    let mut have = vec![false; hashes.len()];
    if let Ok(done) = block_hashes(part) {
        for (i, h) in done.iter().enumerate().take(hashes.len()) {
            have[i] = *h == hashes[i];
        }
    }
    let mut out = fs::File::options().create(true).truncate(false).write(true).open(part)?;
    out.set_len(size)?;
    if let Some(mut f) = old.and_then(|p| fs::File::open(p).ok()) {
        let mut wanted: HashMap<&Hash, Vec<usize>> = HashMap::new();
        for (i, h) in hashes.iter().enumerate().filter(|(i, _)| !have[*i]) {
            wanted.entry(h).or_default().push(i);
        }
        let mut buf = vec![0; BLOCK];
        while !wanted.is_empty() {
            let n = read_block(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            for i in wanted.remove(blake3::hash(&buf[..n]).as_bytes()).unwrap_or_default() {
                out.seek(SeekFrom::Start(i as u64 * BLOCK as u64))?;
                out.write_all(&buf[..n])?;
                have[i] = true;
            }
        }
    }
    let mut missing = vec![0; hashes.len().div_ceil(8)];
    for (i, _) in have.iter().enumerate().filter(|(_, h)| !**h) {
        missing[i / 8] |= 1 << (i % 8);
    }
    Ok(missing)
}

/// The outer error means that the connection is of no more use.
async fn receive_large(s: &mut Stream, side: &Side, item: Item) -> Result<Result<Item>> {
    let count = block_count(item.size);
    ensure!(count <= 1 << 24, "the file is too large");
    let mut raw = vec![0; count * 32];
    read_raw(s, &mut raw).await?;
    let hashes: Arc<Vec<Hash>> = Arc::new(raw.chunks_exact(32).map(|c| c.try_into().expect("32 bytes")).collect());
    ensure!(item.hash.len() == 64 && item.hash.bytes().all(|b| b.is_ascii_hexdigit()), "bad hash");
    let part = side.root.join(OWN).join("tmp").join(format!("{}.part", item.hash));
    let old = side.known(&item.path).and_then(|i| inside(&side.root, &i.path).ok());

    let (p, h, size) = (part.clone(), hashes.clone(), item.size);
    let missing = busy(s, move || collect(&p, old.as_deref(), size, &h)).await?;
    write(s, &Msg::Missing).await?;
    write_raw(s, &missing).await?;
    timeout(STALL, s.flush()).await.context("the transfer stalled")??;

    let mut f = fs::File::options().write(true).open(&part)?;
    let mut buf = vec![0; BLOCK];
    let mut intact = true;
    for i in 0..count {
        let len = block_len(size, i);
        if missing[i / 8] >> (i % 8) & 1 == 1 {
            read_raw(s, &mut buf[..len]).await?;
            let want = hashes[i];
            let (file, data, ok) = tokio::task::spawn_blocking(move || {
                let r = f.seek(SeekFrom::Start(i as u64 * BLOCK as u64)).and_then(|_| f.write_all(&buf[..len]));
                let ok = blake3::hash(&buf[..len]).as_bytes() == &want;
                (f, buf, r.map(|()| ok))
            })
            .await?;
            (f, buf) = (file, data);
            // For example a full disk.
            intact &= ok?;
        }
        side.show(|p| p.bytes += len as u64);
    }
    drop(f);
    let side = side.clone();
    let finish = move || -> Result<Result<Item>> {
        if !intact || hash_file(&part)? != item.hash {
            let _ = fs::remove_file(&part);
            return Ok(Err(anyhow::anyhow!("the file was changed during synchronization")));
        }
        Ok(disk::place(&side.root, &item, &part, side.known(&item.path).as_ref()))
    };
    busy(s, finish).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_from_an_old_version_and_an_earlier_attempt_are_reused() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        let block = |b: u8| vec![b; BLOCK];
        let end = vec![9u8; 1000];
        // New file: 1 2 3 4 end. Old one: 3 7 1. Earlier attempt: 1 2.
        let new = [block(1), block(2), block(3), block(4), end].concat();
        fs::write(p("new"), &new).unwrap();
        fs::write(p("old"), [block(3), block(7), block(1)].concat()).unwrap();
        fs::write(p("part"), [block(1), block(2)].concat()).unwrap();
        let hashes = block_hashes(&p("new")).unwrap();
        assert_eq!((hashes.len(), block_count(new.len() as u64)), (5, 5));
        let missing = collect(&p("part"), Some(&p("old")), new.len() as u64, &hashes).unwrap();
        assert_eq!(missing, [0b11000]);
        let got = fs::read(p("part")).unwrap();
        assert_eq!(got.len(), new.len());
        assert!(got[..3 * BLOCK] == new[..3 * BLOCK]);
    }
}
