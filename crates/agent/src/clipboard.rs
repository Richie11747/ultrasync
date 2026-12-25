//! One clipboard for both PCs: text and pictures. Off until the user turns it
//! on, on both PCs. What password managers mark as private is never sent.
use anyhow::{bail, ensure, Context, Result};
use std::{
    ptr::null_mut,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use usync_core::{
    protocol::{ClipKind, OpenKind, Reply},
    Home,
};
use usync_net::{frame, links::Links, Stream};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HANDLE},
    System::{
        DataExchange::*,
        Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE},
        Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT},
    },
};

const POLL: Duration = Duration::from_millis(300);
/// Compressed size that is still sent.
const MAX_SENT: u64 = 64 << 20;
const MAX_IMAGE: usize = 256 << 20;
const STALL: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub kind: ClipKind,
    /// As it is sent.
    pub data: Vec<u8>,
}

/// Closes the clipboard when dropped.
struct Opened;

impl Opened {
    fn new() -> Result<Self> {
        let mut error = std::io::Error::last_os_error();
        for _ in 0..20 {
            // SAFETY: no window is needed to read or replace the clipboard.
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Ok(Self);
            }
            error = std::io::Error::last_os_error();
            // Another program is using it.
            std::thread::sleep(Duration::from_millis(20));
        }
        bail!("the PC is locked, or another program keeps the clipboard: {error}")
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: we opened it.
        unsafe { CloseClipboard() };
    }
}

fn format(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the string ends with zero.
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

/// Content of one format. Needs the opened clipboard.
fn bytes(_: &Opened, format: u32) -> Option<Vec<u8>> {
    // SAFETY: Windows keeps the memory valid while the clipboard is open.
    unsafe {
        let h = GetClipboardData(format);
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h);
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p.cast::<u8>(), GlobalSize(h)).to_vec();
        GlobalUnlock(h);
        Some(v)
    }
}

fn has(format: u32) -> bool {
    // SAFETY: no pointers.
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

/// Whether the program that filled the clipboard asked to keep it private.
fn private(c: &Opened) -> bool {
    has(format("ExcludeClipboardContentFromMonitorProcessing"))
        || has(format("Clipboard Viewer Ignore"))
        || ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"]
            .iter()
            .any(|f| bytes(c, format(f)).is_some_and(|b| b.len() >= 4 && b[..4] == [0; 4]))
}

pub fn read() -> Result<Option<Clip>> {
    let c = Opened::new()?;
    // Copied files are only paths, which mean nothing on the other PC.
    if private(&c) || has(CF_HDROP.into()) {
        return Ok(None);
    }
    if let Some(b) = bytes(&c, CF_UNICODETEXT.into()) {
        let wide: Vec<u16> = b.chunks_exact(2).map(|p| u16::from_ne_bytes([p[0], p[1]])).take_while(|&u| u != 0).collect();
        let text = String::from_utf16_lossy(&wide);
        return Ok((!text.is_empty()).then(|| Clip { kind: ClipKind::Text, data: text.into_bytes() }));
    }
    let Some(b) = bytes(&c, CF_DIB.into()).filter(|b| b.len() <= MAX_IMAGE) else { return Ok(None) };
    drop(c);
    Ok(Some(Clip { kind: ClipKind::Image, data: lz4_flex::compress_prepend_size(&b) }))
}

fn decode(clip: &Clip) -> Result<(u32, Vec<u8>)> {
    match clip.kind {
        ClipKind::Text => {
            let text = std::str::from_utf8(&clip.data)?;
            let wide = text.encode_utf16().filter(|&u| u != 0).chain([0]);
            Ok((CF_UNICODETEXT.into(), wide.flat_map(u16::to_ne_bytes).collect()))
        }
        ClipKind::Image => {
            let size = clip.data.first_chunk().map_or(0, |b: &[u8; 4]| u32::from_le_bytes(*b)) as usize;
            ensure!((40..=MAX_IMAGE).contains(&size), "bad picture size");
            let b = lz4_flex::decompress_size_prepended(&clip.data)?;
            let header = u32::from_le_bytes(*b.first_chunk().context("bad picture")?);
            ensure!(matches!(header, 40 | 52 | 56 | 108 | 124) && b.len() >= header as usize, "bad picture");
            Ok((CF_DIB.into(), b))
        }
    }
}

pub fn write(clip: &Clip) -> Result<()> {
    let (format, data) = decode(clip)?;
    let _c = Opened::new()?;
    // SAFETY: the memory is as large as the data. Windows owns it after success.
    unsafe {
        ensure!(EmptyClipboard() != 0, "the clipboard cannot be emptied");
        let h = GlobalAlloc(GMEM_MOVEABLE, data.len());
        ensure!(!h.is_null(), "not enough memory");
        let p = GlobalLock(h);
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast(), data.len());
            GlobalUnlock(h);
        }
        if p.is_null() || SetClipboardData(format, h as HANDLE).is_null() {
            GlobalFree(h);
            bail!("the clipboard did not take the content");
        }
    }
    Ok(())
}

fn hash(c: &Clip) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update(&[c.kind as u8]).update(&c.data);
    h.finalize()
}

pub struct Clipboard {
    home: Home,
    links: Arc<Links>,
    incoming: Mutex<Option<mpsc::Sender<Clip>>>,
}

impl Clipboard {
    pub fn new(home: Home, links: Arc<Links>) -> Arc<Self> {
        Arc::new(Self { home, links, incoming: Default::default() })
    }

    fn on(&self) -> bool {
        self.home.config().is_ok_and(|c| c.clipboard)
    }

    /// Watches the clipboard until the program ends.
    pub fn start(self: Arc<Self>) {
        let (tx, rx) = mpsc::channel::<Clip>();
        *self.incoming.lock().unwrap() = Some(tx);
        let runtime = tokio::runtime::Handle::current();
        let me = Arc::downgrade(&self);
        drop(self);
        std::thread::spawn(move || {
            // SAFETY: no arguments. What was copied before the start stays here.
            let mut seen = unsafe { GetClipboardSequenceNumber() };
            let mut last = None;
            // Windows gives nobody the clipboard while the PC is locked, so
            // what came meanwhile waits here until the user is back.
            let mut waiting: Option<Clip> = None;
            let mut failed = 0;
            loop {
                match rx.recv_timeout(if failed > 0 { POLL * 5 } else { POLL }) {
                    Ok(clip) => {
                        // Remembered, so that it is not sent back.
                        last = Some(hash(&clip));
                        (waiting, failed) = (Some(clip), 0);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let now = unsafe { GetClipboardSequenceNumber() };
                if let Some(clip) = &waiting {
                    // Something copied here in the meantime is newer.
                    if failed == 0 || now == seen {
                        match write(clip) {
                            Ok(()) => (waiting, failed) = (None, 0),
                            Err(e) => {
                                if failed == 0 {
                                    eprintln!("clipboard: {e:#}");
                                }
                                failed += 1;
                                seen = now;
                            }
                        }
                        continue;
                    }
                    (waiting, failed) = (None, 0);
                }
                if now == seen {
                    continue;
                }
                let Some(me) = me.upgrade() else { return };
                if !me.on() {
                    seen = now;
                    continue;
                }
                let content = read();
                if content.is_err() && failed < 5 {
                    failed += 1;
                    continue;
                }
                (seen, failed) = (now, 0);
                match content {
                    Ok(Some(c)) if last != Some(hash(&c)) => {
                        last = Some(hash(&c));
                        runtime.spawn(async move { me.send(Arc::new(c)).await });
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("clipboard: {e:#}"),
                }
            }
        });
    }

    async fn send(&self, c: Arc<Clip>) {
        let bytes = c.data.len() as u64;
        for peer in self.home.peers().unwrap_or_default() {
            if bytes > MAX_SENT || !self.links.stats(peer.fingerprint).is_some_and(|s| s.clipboard) {
                continue;
            }
            let one = async {
                let (mut s, _) = self.links.open(&peer, OpenKind::Clip { kind: c.kind, bytes }).await?;
                timeout(STALL, s.write_all(&c.data)).await??;
                s.flush().await?;
                // Wait until it is there, or the connection could end too early.
                timeout(STALL, frame::read::<Reply>(&mut s)).await??;
                anyhow::Ok(())
            };
            if let Err(e) = one.await {
                eprintln!("clipboard to {}: {e:#}", peer.name);
            }
        }
    }

    /// Server side of `OpenKind::Clip`.
    pub async fn serve(&self, s: &mut Stream, kind: ClipKind, bytes: u64) -> Result<()> {
        ensure!(self.on(), "the clipboard is not shared here");
        ensure!(bytes <= MAX_SENT, "too large for the clipboard");
        frame::write(s, &Reply::Ok).await?;
        let mut data = vec![0; bytes as usize];
        timeout(STALL, s.read_exact(&mut data)).await??;
        let clip = Clip { kind, data };
        decode(&clip)?;
        let tx = self.incoming.lock().unwrap().clone().context("not started")?;
        tx.send(clip).ok().context("not running")?;
        frame::write(s, &Reply::Ok).await
    }
}
