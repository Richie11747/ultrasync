//! Closes the files of people one by one, not only the folders above them.
//!
//! Programs such as Next.js ask Windows for the full path of their own files. It
//! tells that only to those who may pass through closed folders, and for them a
//! closed folder no longer protects what is in it. So commands get that right only
//! after every single file of people refuses them.
use crate::{limits, place::{Part, Place}, update::Versions};
use anyhow::{ensure, Result};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use usync_core::config::{read_json, write_json};
use usync_jobs::parallel;

/// Between two looks whether there are new folders or disks.
const EVERY: Duration = Duration::from_secs(20);
/// A file that was moved keeps its old permissions, so everything is looked through
/// again after this time.
const ANEW: Duration = Duration::from_secs(24 * 3600);
/// After something could not be closed, unless there are other disks or folders now.
const LATER: Duration = Duration::from_secs(3600);

fn denial(account: &str, dir: bool) -> String {
    // What is created in a folder later gets it from there.
    format!("(D;{};FA;;;{account})", if dir { "OICI" } else { "" })
}

/// Whether these permissions already refuse the account, also for what comes later.
/// Windows takes the first entry that fits, so one that allows something must not come
/// before: what a person allows to everyone stands before what a folder above refuses.
pub(crate) fn refuses(old: &str, account: &str, dir: bool) -> bool {
    for entry in old.split('(').skip(1) {
        let parts: Vec<&str> = entry.trim_end_matches(')').split(';').collect();
        let [kind, flags, rights, _, _, who, ..] = parts[..] else { continue };
        if flags.contains("IO") {
            continue;
        }
        if kind == "D" && rights == "FA" && who == account && (!dir || flags.contains("OI") && flags.contains("CI") && !flags.contains("NP")) {
            return true;
        }
        if kind != "D" {
            return false;
        }
    }
    false
}

/// Refuses nothing that is not refused anyway. On the top folder of a disk it says that
/// everything on it was closed, also when the disk comes back later.
fn seal(account: &str) -> String {
    format!("(D;;RC;;;{account})")
}

/// The same permissions without any entry for this account. Nobody but us makes some.
fn without(old: &str, account: &str) -> String {
    let (mut text, end) = (old.to_string(), format!(";;;{account})"));
    while let Some(at) = text.find(&end) {
        let begin = text[..at].rfind('(').unwrap_or(at);
        text.replace_range(begin..at + end.len(), "");
    }
    text
}

fn close(path: &Path, account: &str, dir: bool) -> Result<()> {
    let mut changed = false;
    limits::change_permissions(path, |old| {
        if refuses(old, account, dir) {
            return Ok(None);
        }
        changed = true;
        let mut old = without(old, account);
        // Without any list everyone may do everything. A list can say the same.
        if let Some(at) = old.find("NO_ACCESS_CONTROL") {
            old.replace_range(at.., &format!("(A;{};FA;;;WD)", if dir { "OICI" } else { "" }));
        }
        // The first entry that fits decides, so denials have to be at the start.
        let at = old.find('(').unwrap_or(old.len());
        Ok(Some(format!("{}{}{}", &old[..at], denial(account, dir), &old[at..])))
    })?;
    if !changed {
        return Ok(());
    }
    // A disk such as a USB stick may take permissions and forget them at once.
    limits::change_permissions(path, |now| {
        ensure!(refuses(now, account, dir), "it does not keep permissions");
        Ok(None)
    })
}

fn put_seal(disk: &Path, account: &str) -> Result<()> {
    limits::change_permissions(disk, |old| {
        let at = old.find('(').unwrap_or(old.len());
        Ok((!old.contains(&seal(account))).then(|| format!("{}{}{}", &old[..at], seal(account), &old[at..])))
    })
}

fn open(path: &Path, account: &str) -> Result<()> {
    limits::change_permissions(path, |old| Ok(old.contains(&format!(";;;{account})")).then(|| without(old, account))))
}

/// Paths of any length, for functions of Windows that otherwise end at 260 characters.
fn long(path: &Path) -> PathBuf {
    let text = path.to_string_lossy().replace('/', "\\");
    if text.starts_with(r"\\") { text.into() } else { format!(r"\\?\{text}").into() }
}

/// Calls `f` with everything in these folders and with themselves. Folders come
/// before what is in them. Links are not followed. Returns what did not work.
///
/// On top of a disk, what belongs to Windows is left out: it is always in use, and
/// commands could not open it anyway.
fn walk(roots: &[PathBuf], f: impl Fn(&Path, bool) -> Result<()> + Sync) -> Vec<(PathBuf, String)> {
    let mut failed = vec![];
    let one = |p: &Path, dir: bool| f(p, dir).err().map(|e| (p.to_path_buf(), format!("{e:#}")));
    let mut level: Vec<PathBuf> = roots.iter().map(|r| long(r)).collect();
    failed.extend(level.iter().filter_map(|r| one(r, true)));
    let of_windows = |p: &Path| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        p.parent().is_some_and(|d| d.parent().is_none()) && ["pagefile.sys", "swapfile.sys", "hiberfil.sys", "system volume information"].contains(&name.as_str())
    };
    while !level.is_empty() {
        let found = parallel(&level, |dir| {
            let (mut folders, mut failed) = (vec![], vec![]);
            let inside = match fs::read_dir(dir) {
                Ok(all) => all,
                Err(e) => return (folders, vec![(dir.clone(), e.to_string())]),
            };
            for e in inside {
                let Ok(e) = e.map_err(|e| failed.push((dir.clone(), e.to_string()))) else { continue };
                if of_windows(&e.path()) {
                    continue;
                }
                // A link is not a folder here, but it has permissions of a folder.
                let real = e.file_type().is_ok_and(|t| t.is_dir());
                let dir = e.metadata().is_ok_and(|m| m.file_attributes() & 0x10 != 0);
                failed.extend(one(&e.path(), dir));
                if real {
                    folders.push(e.path());
                }
            }
            (folders, failed)
        });
        level.clear();
        for (folders, bad) in found {
            level.extend(folders);
            failed.extend(bad);
        }
    }
    // Files come and go meanwhile.
    failed.retain(|(p, _)| fs::symlink_metadata(p).is_ok());
    failed
}

/// Closes everything in these folders to an account, and looks a second time
/// whether nothing was missed.
pub fn lock(roots: &[PathBuf], account: &str) -> Result<()> {
    limits::pass_everywhere()?;
    walk(roots, |p, dir| close(p, account, dir));
    let mut open = walk(roots, |p, dir| close(p, account, dir));
    if !open.is_empty() {
        // Something that is just being removed refuses everything for a moment.
        std::thread::sleep(Duration::from_secs(3));
        open.retain(|(p, _)| {
            let dir = fs::symlink_metadata(p).map(|m| m.file_attributes() & 0x10 != 0);
            dir.is_ok_and(|dir| close(p, account, dir).is_err() || dir && fs::read_dir(p).is_err())
        });
    }
    for (p, e) in open.iter().take(20) {
        eprintln!("{} cannot be closed: {e}", p.display());
    }
    ensure!(open.is_empty(), "{} files of people cannot be closed to commands", open.len());
    Ok(())
}

/// Takes back all that [`lock`] and [`limits::close_private`] have done.
pub fn unlock(roots: &[PathBuf], account: &str) -> Result<()> {
    limits::pass_everywhere()?;
    for (p, e) in walk(roots, |p, _| open(p, account)).iter().take(20) {
        eprintln!("{}: {e}", p.display());
    }
    Ok(())
}

/// What has to be closed. A trial next to the real installation must not touch all
/// files of this PC, so it names a few folders in a file that only administrators
/// can write.
fn roots(place: &Place) -> Result<Vec<PathBuf>> {
    if only_some(place) {
        return Ok(read_json(&place.programs()?.join("only.json"))?.unwrap_or_default());
    }
    Ok(limits::private())
}

fn only_some(place: &Place) -> bool {
    cfg!(debug_assertions) && place.id() != Place::default().id()
}

/// The manager writes it once everything is closed. The worker can only read it.
fn mark(place: &Place) -> Result<PathBuf> {
    Ok(place.worker()?.join("closed.json"))
}

/// Whether all files of people refuse commands one by one. A disk that has just been
/// connected does not yet, so commands lose their right until it is closed too.
pub fn held(place: &Place) -> bool {
    let closed = mark(place).and_then(|m| read_json::<Vec<PathBuf>>(&m)).ok().flatten();
    closed.is_some_and(|closed| only_some(place) || limits::own_disks().iter().all(|d| closed.contains(d)) && limits::open_disk().is_none())
}

/// Must come before anything is closed. On a disk that is not sealed only the top
/// folder may be closed soon, which would look the same to the worker as all of it.
pub fn before(place: &Place) {
    if only_some(place) {
        return;
    }
    let seal = seal(&place.account(Part::Worker));
    if limits::own_disks().iter().any(|d| !limits::permissions(d).is_ok_and(|p| p.contains(&seal))) {
        let _ = mark(place).map(fs::remove_file);
    }
}

/// Keeps everything closed, also what is added later. For the manager. Never returns.
pub fn keep(place: &Place) {
    let worker = place.account(Part::Worker);
    // What is closed, and since when. Then what could not be closed, and since when.
    let mut done: (Vec<PathBuf>, Instant) = (vec![], Instant::now());
    let mut failed: Option<(Vec<PathBuf>, Instant)> = None;
    loop {
        let mut again = || -> Result<()> {
            let roots = roots(place)?;
            // A disk that went away may come back with other files. The worker must know
            // that it was gone, or it would trust the letter.
            if done.0.iter().any(|d| !roots.contains(d)) {
                done.0.retain(|d| roots.contains(d));
                write_json(&mark(place)?, &done.0)?;
            }
            if roots.is_empty() || failed.as_ref().is_some_and(|(r, at)| *r == roots && at.elapsed() < LATER) {
                return Ok(());
            }
            if done.1.elapsed() > ANEW {
                done.0.clear();
            }
            // Another disk may have got the letter of the one before.
            done.0.retain(|r| limits::permissions(r).is_ok_and(|p| refuses(&p, &worker, true)));
            let new: Vec<_> = roots.iter().filter(|r| !done.0.contains(r)).cloned().collect();
            if new.is_empty() {
                return Ok(());
            }
            before(place);
            let begin = Instant::now();
            lock(&new, &worker).inspect_err(|_| failed = Some((roots.clone(), begin)))?;
            for disk in limits::own_disks().iter().filter(|d| new.contains(d)) {
                put_seal(disk, &worker)?;
            }
            println!("{} places with files of people are closed to commands, {} s", new.len(), begin.elapsed().as_secs());
            write_json(&mark(place)?, &roots)?;
            if done.0.is_empty() {
                done.1 = begin;
            }
            (done.0, failed) = (roots, None);
            Ok(())
        };
        if let Err(e) = again() {
            eprintln!("{e:#}");
            // The worker then gives its right up again.
            let _ = mark(place).map(fs::remove_file);
            done.0.clear();
        }
        std::thread::sleep(EVERY);
    }
}

/// Everything as it was before. For the removal.
pub fn undo(place: &Place) -> Result<()> {
    if Versions::new(place.programs()?).manager().exists() {
        unlock(&roots(place)?, &place.account(Part::Worker))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use usync_core::account;

    const OTHER: &str = "S-1-5-80-1-2-3-4-5";

    #[test]
    fn entries_are_recognized_and_removed() {
        let old = "D:PAI(A;OICI;FA;;;SY)(XA;;FX;;;BU;(Exists x))";
        let new = format!("D:PAI{}(A;OICI;FA;;;SY)(XA;;FX;;;BU;(Exists x))", denial(OTHER, true));
        assert!(!refuses(old, OTHER, true) && refuses(&new, OTHER, true) && refuses(&new, OTHER, false));
        assert_eq!(without(&new, OTHER), old);
        // The old way closed only the folder itself.
        assert!(!refuses(&format!("D:(D;;FA;;;{OTHER})"), OTHER, true) && refuses(&format!("D:(D;ID;FA;;;{OTHER})"), OTHER, false));
        assert!(!refuses(&format!("D:(D;OICIIO;FA;;;{OTHER})"), OTHER, true) && !refuses(&format!("D:(A;OICI;FA;;;{OTHER})"), OTHER, true));
        assert_eq!(without(&format!("D:(D;;FA;;;{OTHER})(D;OICIID;FA;;;{OTHER})"), OTHER), "D:");
        // What someone allows to everyone comes before what is refused from above.
        assert!(!refuses(&format!("D:AI(A;;FR;;;WD)(D;ID;FA;;;{OTHER})"), OTHER, false));
        assert!(refuses(&format!("D:AI(D;;FR;;;BG)(A;OICIIO;FA;;;WD)(D;ID;FA;;;{OTHER})(A;ID;FA;;;WD)"), OTHER, false));
        assert_eq!(without(&format!("D:{}(A;;FA;;;SY)", seal(OTHER)), OTHER), "D:(A;;FA;;;SY)");
    }

    #[test]
    fn every_file_is_closed_and_opened_again() {
        let d = tempfile::tempdir().unwrap();
        let me = account::own().unwrap();
        let root = d.path().join("root");
        // Deeper than 260 characters.
        let deep = (0..6).fold(root.clone(), |p, i| p.join(format!("{i}{}", "x".repeat(50))));
        fs::create_dir_all(long(&deep)).unwrap();
        fs::create_dir_all(root.join("own")).unwrap();
        let files = [deep.join("a.txt"), root.join("own/b.txt"), root.join("own/c.txt")];
        files.iter().for_each(|f| fs::write(long(f), "1").unwrap());
        // These take over nothing from above.
        limits::set_permissions(&root.join("own"), &format!("D:(A;OICI;FA;;;{me})")).unwrap();
        limits::set_permissions(&files[2], &format!("D:(A;;FA;;;{me})")).unwrap();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let made = usync_core::job::command("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(root.join("link")).arg(&outside).output().unwrap();
        assert!(made.status.success());

        let mut all = vec![root.clone(), deep.clone(), root.join("own")];
        all.extend(files.iter().cloned());
        let state = || all.iter().map(|p| limits::permissions(&long(p)).unwrap()).collect::<Vec<_>>();
        let (before, beside) = (state(), limits::permissions(&outside).unwrap());
        let roots = [root.clone()];
        lock(&roots, OTHER).unwrap();
        for (p, now) in all.iter().zip(state()) {
            assert!(refuses(&now, OTHER, p.is_dir()), "{}: {now}", p.display());
        }
        assert_eq!(limits::permissions(&outside).unwrap(), beside, "a link was followed");
        // What comes later is closed from its first moment.
        fs::write(root.join("own/new.txt"), "1").unwrap();
        assert!(refuses(&limits::permissions(&root.join("own/new.txt")).unwrap(), OTHER, false));
        // Someone shares a file with everyone, and the next look closes it again.
        let shared = root.join("own/new.txt");
        let done = usync_core::job::command("icacls.exe").arg(&shared).args(["/grant", "*S-1-1-0:R"]).output().unwrap();
        assert!(done.status.success() && !refuses(&limits::permissions(&shared).unwrap(), OTHER, false));
        lock(&roots, OTHER).unwrap();
        assert!(refuses(&limits::permissions(&shared).unwrap(), OTHER, false));
        // The second time there is nothing to do.
        let closed = state();
        lock(&roots, OTHER).unwrap();
        assert_eq!(state(), closed);
        unlock(&roots, OTHER).unwrap();
        assert_eq!(state(), before);
        assert!(!limits::permissions(&root.join("own/new.txt")).unwrap().contains(OTHER));
    }
}
