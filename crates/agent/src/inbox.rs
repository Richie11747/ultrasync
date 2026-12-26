//! Sending files and folders to the other PC, where they land in one folder.
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use usync_core::{
    clock,
    protocol::{FileInfo, OpenKind, Reply},
    Fingerprint, Home, Peer,
};
use usync_net::{frame, links::Links, Stream};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

const STALL: Duration = Duration::from_secs(30);
const MAX_FILES: usize = 200_000;
/// Finished transfers that stay in the list.
const HISTORY: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The other PC is off.
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl State {
    /// Whether it is not finished yet.
    fn open(self) -> bool {
        matches!(self, Self::Waiting | Self::Running)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Transfer {
    pub id: u64,
    pub peer: String,
    pub incoming: bool,
    pub name: String,
    pub files: u64,
    pub bytes: u64,
    pub total: u64,
    pub state: State,
    pub error: Option<String>,
    /// What to show in Explorer.
    pub path: Option<PathBuf>,
    pub started: u64,
}

pub struct Inbox {
    home: Home,
    links: Arc<Links>,
    list: Mutex<Vec<(Transfer, Arc<AtomicBool>)>>,
    ids: AtomicU64,
}

/// A transfer as its own task sees it.
struct Handle {
    inbox: Arc<Inbox>,
    id: u64,
    cancelled: Arc<AtomicBool>,
}

impl Handle {
    fn update(&self, f: impl FnOnce(&mut Transfer)) {
        if let Some((t, _)) = self.inbox.list.lock().unwrap().iter_mut().find(|(t, _)| t.id == self.id) {
            f(t);
        }
    }

    fn progress(&self, bytes: u64) -> Result<()> {
        self.update(|t| t.bytes += bytes);
        ensure!(!self.cancelled.load(Ordering::Relaxed), "CANCELLED");
        Ok(())
    }

    fn end(&self, r: &Result<()>) {
        self.update(|t| match r {
            Ok(()) => t.state = State::Done,
            Err(e) => {
                let text = format!("{e:#}");
                t.state = if text.contains("CANCELLED") { State::Cancelled } else { State::Failed };
                t.error = Some(text);
            }
        });
    }
}

/// All files under the given paths, with the names they get on the other PC.
fn collect(paths: &[PathBuf]) -> Result<Vec<(String, PathBuf, u64)>> {
    let mut out = vec![];
    let mut todo: Vec<(String, PathBuf)> = vec![];
    for p in paths {
        let p = std::path::absolute(p)?;
        let name = p.file_name().context("a whole disk cannot be sent")?.to_string_lossy().into_owned();
        todo.push((name, p));
    }
    while let Some((name, p)) = todo.pop() {
        let m = fs::symlink_metadata(&p).with_context(|| format!("reading {}", p.display()))?;
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() {
            for e in fs::read_dir(&p)? {
                let e = e?;
                todo.push((format!("{name}/{}", e.file_name().to_string_lossy()), e.path()));
            }
        } else {
            out.push((name, p, m.len()));
            ensure!(out.len() <= MAX_FILES, "too many files at once; share the folder instead");
        }
    }
    ensure!(!out.is_empty(), "NOTHING_TO_SEND: there are no files in it");
    out.sort();
    Ok(out)
}

/// A name that is still free: `a.txt`, `a (2).txt`, ...
fn free_name(dir: &Path, name: &str) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|n| if n == 1 { name.to_string() } else { format!("{stem} ({n}){ext}") })
        .find(|n| fs::symlink_metadata(dir.join(n)).is_err())
        .expect("endless")
}

/// `name`, or `name (2)` if there is already something in it.
pub fn free_folder(base: &Path, name: &str) -> PathBuf {
    let clean: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let clean = match clean.trim().trim_end_matches('.') {
        "" => "folder",
        c => c,
    };
    let empty = |p: &PathBuf| fs::read_dir(p).map_or(!p.exists(), |mut d| d.next().is_none());
    (1..).map(|n| base.join(if n == 1 { clean.to_string() } else { format!("{clean} ({n})") })).find(empty).expect("endless")
}

pub fn free_space(dir: &Path) -> Option<u64> {
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: the string ends with zero, and unwanted results may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

impl Inbox {
    pub fn new(home: Home, links: Arc<Links>) -> Arc<Self> {
        Arc::new(Self { home, links, list: Default::default(), ids: AtomicU64::new(1) })
    }

    pub fn list(&self) -> Vec<Transfer> {
        self.list.lock().unwrap().iter().rev().map(|(t, _)| t.clone()).collect()
    }

    pub fn cancel(&self, id: u64) {
        if let Some((_, c)) = self.list.lock().unwrap().iter().find(|(t, _)| t.id == id) {
            c.store(true, Ordering::Relaxed);
        }
    }

    /// Removes finished transfers from the list, not the files.
    pub fn clear(&self) {
        self.list.lock().unwrap().retain(|(t, _)| t.state.open());
    }

    fn begin(self: &Arc<Self>, peer: String, incoming: bool, name: String, files: u64, total: u64) -> Handle {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let cancelled = Arc::new(AtomicBool::new(false));
        let t = Transfer {
            id,
            peer,
            incoming,
            name,
            files,
            bytes: 0,
            total,
            state: State::Running,
            error: None,
            path: None,
            started: clock::now_ms(),
        };
        let mut list = self.list.lock().unwrap();
        if let (true, Some(i)) = (list.len() >= HISTORY, list.iter().position(|(t, _)| !t.state.open())) {
            list.remove(i);
        }
        list.push((t, cancelled.clone()));
        Handle { inbox: self.clone(), id, cancelled }
    }

    /// Sends files and folders in the background, once the other PC is on. The result shows in [`Inbox::list`].
    pub fn send(self: &Arc<Self>, peer: Peer, paths: Vec<PathBuf>) -> Result<()> {
        let first = paths.first().and_then(|p| p.file_name()).context("nothing to send")?.to_string_lossy().into_owned();
        let name = if paths.len() > 1 { format!("{first} + {}", paths.len() - 1) } else { first };
        let me = self.clone();
        tokio::spawn(async move {
            let h = me.begin(peer.name.clone(), false, name.clone(), 0, 0);
            let r = async {
                me.wait(&h, &peer).await?;
                me.send_all(&h, &peer, name, paths).await
            }
            .await;
            h.end(&r);
        });
        Ok(())
    }

    async fn wait(&self, h: &Handle, peer: &Peer) -> Result<()> {
        if self.links.online(peer.fingerprint) {
            return Ok(());
        }
        h.update(|t| t.state = State::Waiting);
        while !self.links.online(peer.fingerprint) {
            h.progress(0)?;
            ensure!(self.home.peers()?.iter().any(|p| p.fingerprint == peer.fingerprint), "no longer paired");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        h.update(|t| t.state = State::Running);
        Ok(())
    }

    async fn send_all(&self, h: &Handle, peer: &Peer, name: String, paths: Vec<PathBuf>) -> Result<()> {
        let files = tokio::task::spawn_blocking(move || collect(&paths)).await??;
        let bytes = files.iter().map(|f| f.2).sum();
        h.update(|t| (t.files, t.total) = (files.len() as u64, bytes));
        let kind = OpenKind::Files { name, count: files.len() as u32, bytes };
        let (mut s, _) = self.links.open(peer, kind).await?;
        let mut buf = vec![0; 256 * 1024];
        for (path, full, size) in files {
            let mut f = File::open(&full).await.with_context(|| format!("opening {}", full.display()))?;
            frame::write(&mut s, &FileInfo { path, size, hash: String::new() }).await?;
            let mut hash = blake3::Hasher::new();
            let mut left = size;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = f.read(&mut buf[..want]).await?;
                ensure!(n > 0, "{} changed while it was sent", full.display());
                hash.update(&buf[..n]);
                timeout(STALL, s.write_all(&buf[..n])).await.context("the transfer stalled")??;
                left -= n as u64;
                h.progress(n as u64)?;
            }
            frame::write(&mut s, &hash.finalize().to_hex().to_string()).await?;
        }
        match timeout(STALL * 2, frame::read::<Reply>(&mut s)).await.context("the other PC went silent")?? {
            Reply::Ok => Ok(()),
            Reply::Error(e) => bail!(e),
            _ => bail!("unexpected reply"),
        }
    }

    /// Server side of `OpenKind::Files`.
    pub async fn serve(self: &Arc<Self>, s: &mut Stream, from: Fingerprint, name: String, count: u32, bytes: u64) -> Result<()> {
        let c = self.home.config()?;
        let dir = c.inbox()?;
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        ensure!(free_space(&dir).is_none_or(|f| f > bytes.saturating_add(100 << 20)), "DISK_FULL: not enough space on {}", c.name);
        let peer = self.home.peers()?.into_iter().find(|p| p.fingerprint == from).map(|p| p.name).unwrap_or_default();
        frame::write(s, &Reply::Ok).await?;
        let name = name.chars().filter(|c| !c.is_control()).take(120).collect();
        let h = self.begin(peer, true, name, count as u64, bytes);
        let r = self.receive_all(&h, s, &dir, count, bytes).await;
        h.end(&r);
        r?;
        frame::write(s, &Reply::Ok).await
    }

    async fn receive_all(&self, h: &Handle, s: &mut Stream, dir: &Path, count: u32, mut left_total: u64) -> Result<()> {
        // A file or folder that already exists there keeps its content.
        let mut names: HashMap<String, String> = HashMap::new();
        for _ in 0..count {
            let info: FileInfo = timeout(STALL * 2, frame::read(s)).await.context("the transfer stalled")??;
            let (top, rest) = info.path.split_once('/').map_or((info.path.as_str(), ""), |(a, b)| (a, b));
            let top = names.entry(top.to_lowercase()).or_insert_with(|| free_name(dir, top)).clone();
            let rel = if rest.is_empty() { top.clone() } else { format!("{top}/{rest}") };
            let to = usync_core::paths::inside(dir, &rel)?;
            left_total = left_total.checked_sub(info.size).context("more data than announced")?;
            let parent = to.parent().context("no folder")?;
            fs::create_dir_all(parent)?;
            let tmp = tempfile::Builder::new().prefix(".usync-").tempfile_in(parent)?;
            let mut f = File::from_std(tmp.reopen()?);
            let mut hash = blake3::Hasher::new();
            let mut buf = vec![0; 256 * 1024];
            let mut left = info.size;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = timeout(STALL, s.read(&mut buf[..want])).await.context("the transfer stalled")??;
                ensure!(n > 0, "the other PC ended the transfer");
                hash.update(&buf[..n]);
                f.write_all(&buf[..n]).await?;
                left -= n as u64;
                h.progress(n as u64)?;
            }
            f.flush().await?;
            drop(f);
            let want: String = timeout(STALL, frame::read(s)).await.context("the transfer stalled")??;
            ensure!(*hash.finalize().to_hex() == *want, "{rel} arrived damaged");
            tmp.persist_noclobber(&to).with_context(|| format!("writing {}", to.display()))?;
            h.update(|t| t.path = Some(dir.join(&top)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_files_are_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(free_name(d.path(), "a.txt"), "a.txt");
        fs::write(d.path().join("a.txt"), "").unwrap();
        fs::write(d.path().join("a (2).txt"), "").unwrap();
        assert_eq!(free_name(d.path(), "a.txt"), "a (3).txt");
        fs::create_dir(d.path().join("photos")).unwrap();
        assert_eq!(free_name(d.path(), "photos"), "photos (2)");
    }

    #[test]
    fn folder_names_from_the_other_pc_are_made_safe() {
        let d = tempfile::tempdir().unwrap();
        let name = |n: &str| free_folder(d.path(), n).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name("a/b:c"), "a_b_c");
        assert_eq!(name(".."), "folder");
        fs::create_dir(d.path().join("Docs")).unwrap();
        assert_eq!(name("Docs"), "Docs", "an empty folder can be used");
        fs::write(d.path().join("Docs/x"), "").unwrap();
        assert_eq!(name("Docs"), "Docs (2)");
    }

    #[test]
    fn folders_keep_their_structure() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("p/q")).unwrap();
        fs::write(d.path().join("p/q/x"), "12").unwrap();
        fs::write(d.path().join("y"), "1").unwrap();
        let got = collect(&[d.path().join("p"), d.path().join("y")]).unwrap();
        assert_eq!(got.iter().map(|f| (f.0.as_str(), f.2)).collect::<Vec<_>>(), [("p/q/x", 2), ("y", 1)]);
        assert!(free_space(d.path()).unwrap() > 0);
    }
}
