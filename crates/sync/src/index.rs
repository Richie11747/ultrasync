//! What is in a folder, and what both PCs last agreed on.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Our own folder inside each shared folder: old versions and unfinished
/// transfers. If it is missing, the disk was probably exchanged or unplugged,
/// and an empty folder must not be taken for deleted files.
pub const OWN: &str = ".ultrasync";
/// Stands in for the hash of a folder.
pub const DIR: &str = "dir";
/// A file changed more recently than this is probably still being written.
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Relative, with forward slashes, in its original upper and lower case.
    pub path: String,
    pub size: u64,
    /// Nanoseconds since 1970.
    pub mtime: u64,
    /// BLAKE3 in hex, or [`DIR`].
    pub hash: String,
}

impl Item {
    pub fn is_dir(&self) -> bool {
        self.hash == DIR
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Known {
    /// What is on the disk, `None` if nothing.
    pub item: Option<Item>,
    /// Hash that both PCs had after the last synchronization.
    pub agreed: Option<String>,
}

impl Known {
    pub fn hash(&self) -> Option<&str> {
        self.item.as_ref().map(|i| i.hash.as_str())
    }
    pub fn changed(&self) -> bool {
        self.hash() != self.agreed.as_deref()
    }
}

/// Windows does not distinguish upper and lower case in names, so the keys are
/// in lower case.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub files: BTreeMap<String, Known>,
}

pub fn key(path: &str) -> String {
    path.to_lowercase()
}

pub fn under(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// Left out unless the user changes the list: temporary files, and folders that
/// tools fill with many files that belong to one PC.
pub fn default_skip() -> Vec<String> {
    ["~$*", "*.tmp", "*.crdownload", "*.part", "Thumbs.db", "desktop.ini", ".git", "node_modules", ".venv", "__pycache__"]
        .map(String::from)
        .to_vec()
}

/// Whether a name in the path matches one of the patterns.
pub fn skipped(patterns: &[String], key: &str) -> bool {
    key.split('/').any(|name| name == OWN || patterns.iter().any(|p| matches(p.to_lowercase().as_bytes(), name.as_bytes())))
}

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => (0..=name.len()).any(|i| matches(rest, &name[i..])),
        ([b'?', p @ ..], [_, n @ ..]) => matches(p, n),
        ([a, p @ ..], [b, n @ ..]) => a == b && matches(p, n),
        _ => false,
    }
}

const BIG: u64 = 1 << 20;

/// Date of a new file while we are still writing it: some moment in 1980 that
/// no real file has. If the PC goes off meanwhile, the next scan removes it.
pub const UNFINISHED: u64 = 318_398_706_765_432_100;

pub fn mtime(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64)
}

pub fn time(ns: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(ns)
}

pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut h = blake3::Hasher::new();
    let mut f = fs::File::open(path)?;
    let mut buf = vec![0; 256 * 1024];
    loop {
        match io::Read::read(&mut f, &mut buf)? {
            0 => return Ok(h.finalize().to_hex().to_string()),
            n => h.update(&buf[..n]),
        };
    }
}

/// Result of a [`scan`], besides the updated [`State`].
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// Keys of files and folders that must be left alone this time, with
    /// everything in them, because we could not read them or do not want them.
    pub blocked: Vec<String>,
    /// Files we could not read, with the reason.
    pub problems: Vec<(String, String)>,
    /// Some files are still being written, look again soon.
    pub unsettled: bool,
    /// Files disappeared since the last look. More may follow, so nothing is
    /// deleted on the other PC until their number stays the same.
    pub vanishing: bool,
}

pub fn prepare(root: &Path) -> Result<()> {
    let own = root.join(OWN);
    for d in ["versions", "tmp"] {
        fs::create_dir_all(own.join(d)).with_context(|| format!("creating {}", own.display()))?;
    }
    hide(&own);
    Ok(())
}

fn hide(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the string ends with zero. A failure only leaves the folder visible.
    unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
}

struct Unread {
    key: String,
    path: String,
    full: PathBuf,
    size: u64,
    mtime: u64,
}

/// Brings `state` up to date with the disk. Reads only files whose size or time
/// changed. `progress` gets the number of files read and to read.
pub fn scan(root: &Path, skip: &[String], state: &mut State, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<Scan> {
    if !root.join(OWN).is_dir() {
        bail!("FOLDER_MISSING: {} is missing or was replaced", root.display());
    }
    let mut out = Scan::default();
    let mut seen: HashSet<String> = HashSet::with_capacity(state.files.len());
    let mut unread = vec![];
    let mut dirs = vec![(root.to_path_buf(), String::new())];
    let now = SystemTime::now();
    while let Some((dir, prefix)) = dirs.pop() {
        let list = match fs::read_dir(&dir).and_then(|r| r.collect::<io::Result<Vec<_>>>()) {
            Ok(l) => l,
            Err(e) if prefix.is_empty() => return Err(e).with_context(|| format!("reading {}", root.display())),
            Err(e) => {
                let p = prefix.trim_end_matches('/').to_string();
                out.blocked.push(key(&p));
                out.problems.push((p, e.to_string()));
                continue;
            }
        };
        // Build tools mark folders that can be made again with this file.
        if !prefix.is_empty() && list.iter().any(|e| e.file_name() == "CACHEDIR.TAG") {
            out.blocked.push(key(prefix.trim_end_matches('/')));
            continue;
        }
        for e in list {
            let Ok(name) = e.file_name().into_string() else {
                out.problems.push((format!("{prefix}{}", e.file_name().to_string_lossy()), "unusual characters in the name".into()));
                continue;
            };
            let path = format!("{prefix}{name}");
            let k = key(&path);
            if skipped(skip, &key(&name)) || usync_core::paths::inside(Path::new("C:\\"), &name).is_err() {
                out.blocked.push(k);
                continue;
            }
            let m = match (e.file_type(), e.metadata()) {
                // Links lead elsewhere, and copying them would be a surprise.
                (Ok(t), _) if t.is_symlink() => {
                    out.blocked.push(k);
                    continue;
                }
                (Ok(_), Ok(m)) => m,
                (Err(e), _) | (_, Err(e)) => {
                    out.blocked.push(k);
                    out.problems.push((path, e.to_string()));
                    continue;
                }
            };
            if !seen.insert(k.clone()) {
                out.problems.push((path, "another name differs only in upper and lower case".into()));
                continue;
            }
            let known = state.files.entry(k.clone()).or_default();
            if m.is_dir() {
                known.item = Some(Item { path: path.clone(), size: 0, mtime: 0, hash: DIR.into() });
                dirs.push((e.path(), format!("{path}/")));
                continue;
            }
            let (size, time) = (m.len(), mtime(&m));
            if time == UNFINISHED {
                let _ = fs::remove_file(e.path());
                out.blocked.push(k);
                out.unsettled = true;
                continue;
            }
            if let Some(i) = known.item.as_mut().filter(|i| i.size == size && i.mtime == time && !i.is_dir()) {
                i.path = path;
                continue;
            }
            if m.modified().is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d < SETTLE)) {
                out.unsettled = true;
                out.blocked.push(k);
                continue;
            }
            unread.push(Unread { key: k, path, full: e.path(), size, mtime: time });
        }
    }

    unread.sort_by_key(|u| u.size > BIG);
    let small = unread.partition_point(|u| u.size <= BIG);
    let results = Mutex::new(vec![]);
    let read = |next: &AtomicUsize, end: usize| {
        while let Some(u) = unread[..end].get(next.fetch_add(1, Ordering::Relaxed)) {
            let r = hash_file(&u.full).and_then(|h| {
                let m = fs::metadata(&u.full)?;
                Ok((m.len() == u.size && mtime(&m) == u.mtime).then_some(h))
            });
            let mut all = results.lock().unwrap();
            all.push((u, r));
            progress(all.len(), unread.len());
        }
    };
    // Small files mostly wait for the virus scanner. Several large ones at a
    // time would only make a hard disk slower.
    for (start, end, threads) in [(0, small, 16), (small, unread.len(), 3)] {
        let next = AtomicUsize::new(start);
        std::thread::scope(|s| {
            for _ in 0..(end - start).min(threads) {
                s.spawn(|| read(&next, end));
            }
        });
    }
    for (u, r) in results.into_inner().unwrap() {
        match r {
            Ok(Some(hash)) => {
                let item = Item { path: u.path.clone(), size: u.size, mtime: u.mtime, hash };
                state.files.entry(u.key.clone()).or_default().item = Some(item);
            }
            Ok(None) => {
                out.unsettled = true;
                out.blocked.push(u.key.clone());
            }
            Err(e) => {
                out.blocked.push(u.key.clone());
                // Gone again is normal, for example with temporary files.
                if e.kind() != io::ErrorKind::NotFound {
                    out.problems.push((u.path.clone(), e.to_string()));
                }
            }
        }
    }

    let list = std::mem::take(&mut out.blocked);
    let blocked: HashSet<&str> = list.iter().map(String::as_str).collect();
    state.files.retain(|k, known| {
        if seen.contains(k) {
            return known.item.is_some() || known.agreed.is_some();
        }
        if is_blocked(&blocked, k) {
            // Remember it if it is only unreadable now, forget it if unwanted.
            return !skipped(skip, k);
        }
        out.vanishing |= known.item.take().is_some();
        known.agreed.is_some()
    });
    out.unsettled |= out.vanishing;
    drop(blocked);
    out.blocked = list;
    Ok(out)
}

/// Whether the key or a folder above it is in the set.
pub fn is_blocked(blocked: &HashSet<&str>, key: &str) -> bool {
    blocked.contains(key) || key.match_indices('/').any(|(i, _)| blocked.contains(&key[..i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(tempfile::TempDir);
    impl Dir {
        fn new() -> Self {
            let d = tempfile::tempdir().unwrap();
            prepare(d.path()).unwrap();
            Self(d)
        }
        fn write(&self, p: &str, s: &str) {
            let p = self.0.path().join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, s).unwrap();
            let f = fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
        }
        fn scan(&self, state: &mut State) -> Scan {
            scan(self.0.path(), &default_skip(), state, &|_, _| {}).unwrap()
        }
    }

    fn here(s: &State) -> Vec<&str> {
        s.files.iter().filter(|(_, k)| k.item.is_some()).map(|(k, _)| k.as_str()).collect()
    }

    #[test]
    fn a_half_written_file_is_removed() {
        let d = Dir::new();
        d.write("half.txt", "1");
        d.write("whole.txt", "1");
        let f = |n: &str| d.0.path().join(n);
        fs::File::options().write(true).open(f("half.txt")).unwrap().set_modified(time(UNFINISHED)).unwrap();
        let mut s = State::default();
        assert!(d.scan(&mut s).unsettled);
        assert!(!f("half.txt").exists() && f("whole.txt").exists());
        assert!(!d.scan(&mut s).unsettled);
        assert_eq!(here(&s), ["whole.txt"]);
    }

    #[test]
    fn scan_finds_changes_and_leaves_out_unwanted_files() {
        let d = Dir::new();
        for p in ["A/b.TXT", "x.txt", "~$x.docx", "node_modules/m.js", "cache/CACHEDIR.TAG", "cache/big"] {
            d.write(p, "1");
        }
        let mut s = State::default();
        d.scan(&mut s);
        // The folder "cache" is known, but blocked with everything in it.
        assert_eq!(here(&s), ["a", "a/b.txt", "cache", "x.txt"]);
        assert!(d.scan(&mut s).blocked.contains(&"cache".into()));
        assert_eq!(s.files["a/b.txt"].item.as_ref().unwrap().path, "A/b.TXT");
        for k in s.files.values_mut() {
            k.agreed = k.hash().map(String::from);
        }
        fs::remove_file(d.0.path().join("x.txt")).unwrap();
        d.write("A/b.TXT", "22");
        d.scan(&mut s);
        assert!(s.files["x.txt"].item.is_none() && s.files["x.txt"].changed());
        assert!(s.files["a/b.txt"].changed() && !s.files["a"].changed());
    }

    #[test]
    fn a_file_opened_by_another_program_is_not_deleted() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = Dir::new();
        d.write("x.txt", "1");
        let mut s = State::default();
        d.scan(&mut s);
        let agreed = s.files["x.txt"].hash().map(String::from);
        s.files.get_mut("x.txt").unwrap().agreed = agreed;
        d.write("x.txt", "22");
        let _lock = fs::File::options().read(true).share_mode(0).open(d.0.path().join("x.txt")).unwrap();
        let r = d.scan(&mut s);
        assert_eq!(r.problems.len(), 1);
        assert!(s.files["x.txt"].item.is_some() && r.blocked.contains(&"x.txt".to_string()));
    }

    #[test]
    fn a_missing_disk_is_an_error() {
        let d = Dir::new();
        fs::remove_dir_all(d.0.path().join(OWN)).unwrap();
        assert!(scan(d.0.path(), &[], &mut State::default(), &|_, _| {}).unwrap_err().to_string().contains("FOLDER_MISSING"));
    }

    #[test]
    fn fresh_files_wait() {
        let d = Dir::new();
        fs::write(d.0.path().join("new.txt"), "1").unwrap();
        let mut s = State::default();
        assert!(d.scan(&mut s).unsettled);
        assert!(here(&s).is_empty());
    }

    #[test]
    fn a_new_skip_rule_forgets_files_instead_of_deleting_them() {
        let d = Dir::new();
        d.write("a.log", "1");
        let mut s = State::default();
        d.scan(&mut s);
        s.files.get_mut("a.log").unwrap().agreed = Some("x".into());
        scan(d.0.path(), &["*.log".into()], &mut s, &|_, _| {}).unwrap();
        assert!(s.files.is_empty());
    }
}
