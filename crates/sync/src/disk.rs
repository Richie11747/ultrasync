//! Changes in a shared folder. Nothing is ever overwritten or deleted: the old
//! file moves to the versions, from where the user can take it back.
use crate::index::{self, hash_file, mtime, Item, OWN};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use usync_core::{clock, paths::inside};

pub const KEEP_VERSIONS: Duration = Duration::from_secs(30 * 86_400);
/// A folder that was deleted on one side got new files on the other. The next
/// session sorts that out.
pub const NOT_EMPTY: &str = "the folder is not empty";
const CHANGED: &str = "the file was changed during synchronization";

/// Fails if the file is not as it was when we looked last.
fn check(path: &Path, expected: Option<&Item>) -> Result<()> {
    match (fs::symlink_metadata(path), expected) {
        (Err(e), None) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        (Err(e), Some(_)) if e.kind() == io::ErrorKind::NotFound => bail!(CHANGED),
        (Err(e), _) => Err(e.into()),
        (Ok(_), None) => bail!(CHANGED),
        (Ok(m), Some(i)) => {
            ensure!(m.is_dir() == i.is_dir() && (m.is_dir() || (m.len() == i.size && mtime(&m) == i.mtime)), CHANGED);
            Ok(())
        }
    }
}

/// Moves a file or folder to the versions and returns where it is now.
fn retire(root: &Path, rel: &str) -> Result<PathBuf> {
    let from = inside(root, rel)?;
    let rel = Path::new(rel);
    let stem = rel.file_stem().unwrap_or_default().to_string_lossy();
    let ext = rel.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = root.join(OWN).join("versions").join(rel.parent().unwrap_or(Path::new("")));
    fs::create_dir_all(&dir)?;
    let now = clock::local();
    for n in 0..1000 {
        let more = if n == 0 { String::new() } else { format!("-{n}") };
        let to = dir.join(format!("{stem}~{now}{more}{ext}"));
        if fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        fs::rename(&from, &to)?;
        return Ok(to);
    }
    bail!("too many versions of {}", rel.display())
}

/// Puts a finished file from `tmp` in place of `expected`.
pub fn place(root: &Path, item: &Item, tmp: &Path, expected: Option<&Item>) -> Result<Item> {
    let to = inside(root, &item.path)?;
    check(&to, expected)?;
    fs::create_dir_all(to.parent().context("no folder")?)?;
    fs::File::options().write(true).open(tmp)?.set_modified(index::time(item.mtime))?;
    let old = match expected {
        Some(e) if e.is_dir() => {
            // Works only for an empty folder; its files are deleted one by one.
            fs::remove_dir(&to)?;
            None
        }
        Some(e) => Some(retire(root, &e.path)?),
        None => None,
    };
    if let Err(e) = fs::rename(tmp, &to) {
        if let Some(old) = old {
            let _ = fs::rename(old, &to);
        }
        return Err(e.into());
    }
    let m = fs::metadata(&to)?;
    Ok(Item { mtime: mtime(&m), ..item.clone() })
}

/// Writes a small new file straight to its place. Moving a finished one there
/// from another folder is about eight times slower under Windows Defender.
pub fn create(root: &Path, item: &Item, data: &[u8]) -> Result<Item> {
    let to = inside(root, &item.path)?;
    fs::create_dir_all(to.parent().context("no folder")?)?;
    let mut f = match fs::File::create_new(&to) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => bail!(CHANGED),
        f => f?,
    };
    let mut write = || {
        f.set_modified(index::time(index::UNFINISHED))?;
        io::Write::write_all(&mut f, data)?;
        f.set_modified(index::time(item.mtime))?;
        f.metadata()
    };
    match write() {
        Ok(m) => Ok(Item { mtime: mtime(&m), ..item.clone() }),
        Err(e) => {
            drop(f);
            let _ = fs::remove_file(&to);
            Err(e.into())
        }
    }
}

pub fn make_dir(root: &Path, item: &Item, expected: Option<&Item>) -> Result<Item> {
    let to = inside(root, &item.path)?;
    if to.is_dir() {
        return Ok(item.clone());
    }
    check(&to, expected)?;
    if let Some(e) = expected {
        retire(root, &e.path)?;
    }
    fs::create_dir_all(&to)?;
    Ok(item.clone())
}

/// Deletes what is still as `expected`. Files must go before their folder.
pub fn delete(root: &Path, expected: &Item, skip: &[String]) -> Result<()> {
    let path = inside(root, &expected.path)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        _ => check(&path, Some(expected))?,
    }
    if !expected.is_dir() {
        retire(root, &expected.path)?;
        return Ok(());
    }
    if fs::remove_dir(&path).is_ok() {
        return Ok(());
    }
    // Files that are not synchronized may remain. Anything else is new.
    let mut dirs = vec![(path, index::key(&expected.path))];
    while let Some((dir, name)) = dirs.pop() {
        for e in fs::read_dir(&dir)? {
            let e = e?;
            let k = format!("{name}/{}", index::key(&e.file_name().to_string_lossy()));
            if index::skipped(skip, &k) {
                continue;
            }
            ensure!(e.file_type()?.is_dir(), NOT_EMPTY);
            dirs.push((e.path(), k));
        }
    }
    retire(root, &expected.path)?;
    Ok(())
}

/// Gives our copy another name, so that both versions of a conflict survive.
pub fn set_aside(root: &Path, expected: &Item, pc: &str) -> Result<String> {
    let from = inside(root, &expected.path)?;
    check(&from, Some(expected))?;
    ensure!(!expected.is_dir(), "a file and a folder have the same name");
    let pc: String = pc.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' ')).collect();
    let (dir, file) = expected.path.rsplit_once('/').map_or(("", expected.path.as_str()), |(d, f)| (d, f));
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (file, String::new()),
    };
    let slash = if dir.is_empty() { "" } else { "/" };
    let name = format!("{dir}{slash}{stem} ({} {}){ext}", pc.trim(), clock::local());
    let to = inside(root, &name)?;
    ensure!(fs::symlink_metadata(&to).is_err(), "{name} already exists");
    fs::rename(from, to)?;
    Ok(name)
}

/// A new, empty file in our own folder.
pub fn temporary(root: &Path) -> Result<PathBuf> {
    let mut b = [0; 8];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(root.join(OWN).join("tmp").join(format!("{:016x}.new", u64::from_le_bytes(b))))
}

/// Copies a file we already have elsewhere in the folder, for example because
/// it was moved. False if none has this content any more.
pub fn copy_existing(from: &Path, item: &Item, tmp: &Path) -> bool {
    let ok = fs::copy(from, tmp).is_ok_and(|n| n == item.size)
        // A copy of a read-only file is read-only too.
        && fs::metadata(tmp).is_ok_and(|m| !m.permissions().readonly())
        && hash_file(tmp).is_ok_and(|h| h == item.hash);
    if !ok {
        let _ = fs::remove_file(tmp);
    }
    ok
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Version {
    /// Where the file was, relative to the folder.
    pub path: String,
    /// When it was replaced or deleted, in local time.
    pub time: String,
    pub size: u64,
    /// Name to pass to [`restore`].
    pub id: String,
    pub dir: bool,
}

/// Old versions, newest first.
pub fn versions(root: &Path) -> Vec<Version> {
    let base = root.join(OWN).join("versions");
    let mut out = vec![];
    let mut dirs = vec![base.clone()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let (Ok(m), Ok(rel)) = (e.metadata(), e.path().strip_prefix(&base).map(Path::to_path_buf)) else { continue };
            let id = rel.to_string_lossy().replace('\\', "/");
            match parse(&id) {
                Some((path, time)) => out.push(Version { path, time, size: m.len(), id, dir: m.is_dir() }),
                None if m.is_dir() => dirs.push(e.path()),
                None => {}
            }
        }
    }
    out.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.path.cmp(&b.path)));
    out
}

/// Splits `a/x~2026-12-25 14-05-03.txt` into `a/x.txt` and the time.
fn parse(id: &str) -> Option<(String, String)> {
    let at = id.rfind('~')?;
    let time = id.get(at + 1..at + 20)?;
    let digits = time.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 | 13 | 16 => b == b'-',
        10 => b == b' ',
        _ => b.is_ascii_digit(),
    });
    let mut rest = &id[at + 20..];
    if let Some(r) = rest.strip_prefix('-') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    (digits && !rest.contains('/')).then(|| (format!("{}{rest}", &id[..at]), time.to_string()))
}

/// Brings an old version back. What is there now becomes a version itself.
pub fn restore(root: &Path, id: &str) -> Result<String> {
    let (path, _) = parse(id).context("not a version")?;
    let from = inside(&root.join(OWN).join("versions"), id)?;
    let to = inside(root, &path)?;
    ensure!(from.exists(), "this version no longer exists");
    if to.exists() {
        retire(root, &path)?;
    }
    fs::create_dir_all(to.parent().context("no folder")?)?;
    fs::rename(&from, &to)?;
    Ok(path)
}

/// Removes versions older than [`KEEP_VERSIONS`] and transfers that nobody
/// continued for a week.
pub fn clean(root: &Path) {
    let limit = |age: Duration| SystemTime::now().checked_sub(age);
    let tmp = root.join(OWN).join("tmp");
    for e in fs::read_dir(tmp).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| limit(Duration::from_secs(7 * 86_400)).is_some_and(|l| t < l));
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
    // The file time is that of the content, so the time in the name counts.
    let Some(oldest) = limit(KEEP_VERSIONS) else { return };
    let oldest = clock::local_of(oldest);
    let base = root.join(OWN).join("versions");
    for v in versions(root).into_iter().filter(|v| v.time < oldest) {
        let Ok(p) = inside(&base, &v.id) else { continue };
        let _ = if v.dir { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
        let mut dir = p;
        while dir.pop() && dir != base && fs::remove_dir(&dir).is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        index::prepare(d.path()).unwrap();
        d
    }

    fn dir_item(path: &str) -> Item {
        Item { path: path.into(), size: 0, mtime: 0, hash: index::DIR.into() }
    }

    fn item(root: &Path, p: &str) -> Item {
        let m = fs::metadata(root.join(p)).unwrap();
        Item { path: p.into(), size: m.len(), mtime: mtime(&m), hash: "h".into() }
    }

    #[test]
    fn a_replaced_file_can_be_restored() {
        let d = folder();
        let r = d.path();
        fs::create_dir(r.join("a")).unwrap();
        fs::write(r.join("a/x.txt"), "old").unwrap();
        let old = item(r, "a/x.txt");
        let new = || {
            let t = temporary(r).unwrap();
            fs::write(&t, "new!").unwrap();
            t
        };
        let want = Item { path: "a/x.txt".into(), size: 4, mtime: 1_700_000_000_000_000_000, hash: "n".into() };
        assert!(place(r, &want, &new(), None).is_err(), "must not replace a file it does not know");
        let got = place(r, &want, &new(), Some(&old)).unwrap();
        assert_eq!(got.mtime, want.mtime);
        let v = versions(r);
        assert_eq!((v.len(), v[0].path.as_str()), (1, "a/x.txt"));
        restore(r, &v[0].id).unwrap();
        assert_eq!(fs::read_to_string(r.join("a/x.txt")).unwrap(), "old");
        assert_eq!(versions(r)[0].size, 4);
    }

    #[test]
    fn a_new_file_is_written_in_place() {
        let d = folder();
        let want = Item { path: "a/x.txt".into(), size: 3, mtime: 1_700_000_000_000_000_000, hash: "h".into() };
        assert_eq!(create(d.path(), &want, b"abc").unwrap(), want);
        assert_eq!(item(d.path(), "a/x.txt"), want);
        assert!(create(d.path(), &want, b"xyz").is_err(), "must not replace a file");
        assert_eq!(fs::read(d.path().join("a/x.txt")).unwrap(), b"abc");
    }

    #[test]
    fn a_folder_with_new_files_is_not_deleted() {
        let d = folder();
        let r = d.path();
        fs::create_dir_all(r.join("a/node_modules")).unwrap();
        fs::write(r.join("a/node_modules/x"), "1").unwrap();
        fs::write(r.join("a/new"), "1").unwrap();
        let skip = index::default_skip();
        assert!(delete(r, &dir_item("a"), &skip).is_err());
        fs::remove_file(r.join("a/new")).unwrap();
        delete(r, &dir_item("a"), &skip).unwrap();
        assert!(!r.join("a").exists());
        assert!(versions(r)[0].dir);
    }

    #[test]
    fn version_names() {
        assert_eq!(parse("a/x~2026-12-25 14-05-03.txt"), Some(("a/x.txt".into(), "2026-12-25 14-05-03".into())));
        assert_eq!(parse("x~2026-12-25 14-05-03-2"), Some(("x".into(), "2026-12-25 14-05-03".into())));
        assert_eq!(parse("a~b/x.txt"), None);
        assert_eq!(parse("é~2026-12-2é 14-05-03"), None);
    }

    #[test]
    fn old_versions_are_removed_and_new_ones_kept() {
        let d = folder();
        let v = d.path().join(OWN).join("versions");
        fs::create_dir(v.join("a")).unwrap();
        fs::write(v.join("a/x~2020-01-01 00-00-00.txt"), "1").unwrap();
        fs::write(v.join(format!("y~{}.txt", clock::local())), "1").unwrap();
        clean(d.path());
        assert_eq!(versions(d.path()).len(), 1);
        assert!(!v.join("a").exists() && v.exists());
    }
}
