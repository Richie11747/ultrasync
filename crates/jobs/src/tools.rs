//! Programs that work needs: Node, Git and Claude Code. A silent PC has none of
//! its own, so it gets those of this PC, in the same versions.
use crate::{
    project::{entry, stamp, Files, Stamps},
    run::{fetch_missing, read_list, send_files},
    Wire,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};
use usync_core::{
    config::{read_json, write_json},
    job::command,
    program,
    protocol::{OpenKind, Reply},
    Home, Peer,
};
use usync_net::{client::Way, frame};

const NAMES: [&str; 3] = ["node", "git", "claude"];
/// Large parts of Git that no command needs.
const SKIP: [&str; 6] = ["mingw64/share/doc", "mingw64/share/git-gui", "mingw64/share/gitk", "mingw64/share/gitweb", "mingw64/lib", "usr/share/vim"];
/// Programs of this kind that are really ours, see [`put_own`].
const OWN: &str = "own";
/// The one of Windows does not work for commands on a silent PC.
pub const TASKKILL: &str = "taskkill";
/// In a folder that has everything.
const WHOLE: &str = ".complete";

/// A program of this PC, ready to be sent.
pub struct Tool {
    /// For example `node-0123456789abcdef`. Another version has another number.
    pub key: String,
    pub bytes: u64,
    root: PathBuf,
    files: Files,
    stamps: Stamps,
}

impl Tool {
    /// Reads a program from its folder, or only one file of it. Files that have
    /// not changed since `before` are not read again.
    pub fn read(name: &str, root: &Path, only: Option<PathBuf>, before: Option<&(Files, Stamps)>) -> Result<Self> {
        let (files, stamps) = scan(root, only, before)?;
        let mut id = blake3::Hasher::new();
        for (path, e) in &files {
            id.update(path.as_bytes()).update(e.hash.as_bytes());
        }
        let key = format!("{name}-{}", &id.finalize().to_hex()[..16]);
        Ok(Self { key, bytes: files.values().map(|e| e.size).sum(), root: root.into(), files, stamps })
    }
}

/// What a program says about itself in one line.
fn says(program: &str, args: &[&str]) -> Option<String> {
    let out = command(program).args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// The folder of a program, and the files to take if not all.
fn find(name: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    match name {
        // It knows itself also behind a version manager.
        "node" => Some((PathBuf::from(says("node", &["-p", "process.execPath"])?).parent()?.into(), None)),
        "git" => {
            let core = PathBuf::from(says("git", &["--exec-path"])?);
            let root = core.ancestors().nth(3)?.to_path_buf();
            root.join("bin").join("bash.exe").exists().then_some((root, None))
        }
        _ => {
            let path = std::env::var_os("PATH")?;
            let exe = std::env::split_paths(&path).map(|d| d.join("claude.exe")).find(|p| p.exists())?;
            Some((exe.parent()?.into(), Some(exe)))
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Known(BTreeMap<String, (Files, Stamps)>);

/// The programs of this PC. Reads them whole for the first time, which takes a
/// while; later only what has changed. Blocking.
pub fn mine(home: &Home) -> Result<Vec<Tool>> {
    let cache = home.path().join("tools.json");
    let mut known: Known = read_json(&cache).ok().flatten().unwrap_or_default();
    let mut tools = vec![];
    for name in NAMES {
        let Some((root, only)) = find(name) else { continue };
        let tool = Tool::read(name, &root, only, known.0.get(name))?;
        known.0.insert(name.into(), (tool.files.clone(), tool.stamps.clone()));
        tools.push(tool);
    }
    write_json(&cache, &known)?;
    Ok(tools)
}

fn scan(root: &Path, only: Option<PathBuf>, before: Option<&(Files, Stamps)>) -> Result<(Files, Stamps)> {
    let (mut files, mut stamps) = (Files::new(), Stamps::new());
    let mut todo = vec![only.unwrap_or_else(|| root.into())];
    while let Some(p) = todo.pop() {
        let name = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let m = fs::metadata(&p).with_context(|| format!("reading {}", p.display()))?;
        if m.is_dir() {
            if !SKIP.contains(&name.as_str()) {
                todo.extend(fs::read_dir(&p)?.map(|e| Ok(e?.path())).collect::<std::io::Result<Vec<_>>>()?);
            }
            continue;
        }
        let time = stamp(&m);
        let same = before.and_then(|(f, s)| f.get(&name).filter(|e| e.size == m.len() && s.get(&name) == Some(&time)));
        files.insert(name.clone(), same.cloned().map_or_else(|| entry(&p), Ok)?);
        stamps.insert(name, time);
    }
    Ok((files, stamps))
}

/// Sends a program. `progress` gets the number of bytes sent so far.
pub async fn send(way: Way<'_>, peer: &Peer, tool: &Tool, progress: impl FnMut(u64) + Send) -> Result<()> {
    let kind = OpenKind::Tool { key: tool.key.clone(), files: tool.files.len() as u32 };
    let (mut s, _) = way.open(peer, kind).await?;
    send_files(&mut s, &tool.root, &tool.files, |_, _| {}, progress).await?;
    ensure!(matches!(crate::run::next(&mut s).await?, Reply::Ok), "unexpected reply");
    Ok(())
}

fn name_of(key: &str) -> Option<&'static str> {
    let (name, id) = key.split_once('-')?;
    let hex = id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
    NAMES.into_iter().find(|n| hex && *n == name)
}

/// Receives a program into the folder for them. A version in use stays there.
pub async fn serve(home: &Home, s: &mut dyn Wire, key: &str, count: u32) -> Result<()> {
    let all = home.config()?.tools.context("this PC has its own programs")?;
    let name = name_of(key).context("this program is not needed")?;
    let dir = all.join(key);
    fs::create_dir_all(&dir)?;
    frame::write(s, &Reply::Ok).await?;
    let files = read_list(s, &dir, count).await?;
    fetch_missing(s, &dir, &files, Default::default()).await?;
    fs::write(dir.join(WHOLE), "")?;
    for old in fs::read_dir(&all)?.flatten().filter(|e| e.file_name() != key) {
        let old_name = old.file_name().to_string_lossy().into_owned();
        // Renaming fails if anything in it is open, so nothing is half deleted.
        let gone = all.join(format!("{old_name}.gone"));
        if old_name.ends_with(".gone") {
            let _ = fs::remove_dir_all(old.path());
        } else if name_of(&old_name) == Some(name) && fs::rename(old.path(), &gone).is_ok() {
            let _ = fs::remove_dir_all(gone);
        }
    }
    frame::write(s, &Reply::Ok).await
}

/// Puts this program there under the names of those that do not work for commands on a
/// silent PC. Blocking.
pub fn put_own(all: &Path) -> Result<()> {
    let ours = program::for_terminal(fs::read(std::env::current_exe()?)?).context("this is not a program of Windows")?;
    let dir = all.join(OWN);
    fs::create_dir_all(&dir)?;
    for e in fs::read_dir(&dir)?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "old")) {
        let _ = fs::remove_file(e.path());
    }
    let file = dir.join(TASKKILL).with_extension("exe");
    if fs::read(&file).is_ok_and(|old| old == ours) {
        return Ok(());
    }
    program::clear(&file)?;
    fs::write(&file, ours).with_context(|| format!("writing {}", file.display()))
}

/// Which programs are ready in this folder.
pub fn ready(all: &Path) -> Vec<String> {
    let names = fs::read_dir(all).into_iter().flatten().flatten().filter(|e| e.path().join(WHOLE).exists());
    names.map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| name_of(n).is_some()).collect()
}

/// Variables with which commands find these programs before others.
pub fn variables(all: &Path) -> Vec<(&'static str, OsString)> {
    let newest = |name: &str| {
        let of = ready(all).into_iter().filter(|k| name_of(k) == Some(name)).map(|k| all.join(k));
        of.max_by_key(|d| fs::metadata(d.join(WHOLE)).and_then(|m| m.modified()).ok())
    };
    let git = newest("git");
    let own = Some(all.join(OWN)).filter(|d| d.is_dir());
    let mut path: Vec<PathBuf> = [own, newest("node"), git.as_ref().map(|g| g.join("cmd")), newest("claude")].into_iter().flatten().collect();
    path.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths));
    let bash = git.map(|g| ("CLAUDE_CODE_GIT_BASH_PATH", g.join("bin").join("bash.exe").into_os_string()));
    std::env::join_paths(path).ok().map(|p| ("PATH", p)).into_iter().chain(bash).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_programs_are_used_and_the_newest_wins() {
        let d = tempfile::tempdir().unwrap();
        let (old, new, part) = ("node-0000000000000001", "node-0000000000000002", "git-0000000000000003");
        for key in [old, new, part, "evil-0000000000000004", "node-..\\..\\x"] {
            let _ = fs::create_dir_all(d.path().join(key));
        }
        fs::write(d.path().join(old).join(WHOLE), "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(d.path().join(new).join(WHOLE), "").unwrap();
        let mut all = ready(d.path());
        all.sort();
        assert_eq!(all, [old, new]);
        let vars = variables(d.path());
        assert!(vars.len() == 1 && std::env::split_paths(&vars[0].1).next().unwrap().ends_with(new));
        // Ours come before those of Windows, and a new one takes the place of an old one.
        put_own(d.path()).unwrap();
        let own = d.path().join(OWN).join("taskkill.exe");
        fs::write(&own, "old").unwrap();
        put_own(d.path()).unwrap();
        assert!(fs::metadata(own).unwrap().len() > 1000);
        assert!(std::env::split_paths(&variables(d.path())[0].1).next().unwrap().ends_with(OWN));
        assert_eq!(ready(d.path()).len(), 2);
    }

    #[test]
    fn unchanged_files_are_not_read_again() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("mingw64/lib")).unwrap();
        fs::create_dir_all(d.path().join("cmd")).unwrap();
        fs::write(d.path().join("mingw64/lib/x"), "x").unwrap();
        fs::write(d.path().join("cmd/git.exe"), "1").unwrap();
        let (files, mut stamps) = scan(d.path(), None, None).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["cmd/git.exe"]);
        // The remembered hash is used as long as size and time are the same.
        let mut fake = files.clone();
        fake.get_mut("cmd/git.exe").unwrap().hash = "remembered".into();
        assert_eq!(scan(d.path(), None, Some(&(fake.clone(), stamps.clone()))).unwrap().0, fake);
        stamps.values_mut().for_each(|t| *t += 1);
        assert_eq!(scan(d.path(), None, Some(&(fake, stamps))).unwrap().0, files);
    }
}
