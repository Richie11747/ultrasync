//! Replaces the programs by the newest release from GitHub.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{fs, path::Path};
use usync_ai::download::{get_text, verified};

const REPO: &str = "Richie11747/ultrasync";
const PROGRAMS: [&str; 2] = ["UltraSync.exe", "usync.exe"];
/// The window looks for this text.
pub const DONE: &str = "Updated to";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

fn version(s: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = s.trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

pub fn run() -> Result<()> {
    // "latest" would leave out pre-releases, and so far there is nothing else.
    let list: Vec<Release> = serde_json::from_str(&get_text(&format!("https://api.github.com/repos/{REPO}/releases?per_page=20"))?)?;
    let current = version(env!("CARGO_PKG_VERSION")).context("own version")?;
    let newest = list.iter().filter_map(|r| Some((version(&r.tag_name)?, &r.tag_name))).max().context("no release found")?;
    if newest.0 <= current {
        println!("UltraSync {} is the newest version.", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let tag = newest.1;
    println!("Updating {} to {tag}...", env!("CARGO_PKG_VERSION"));
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let sums = get_text(&format!("{base}/SHA256SUMS.txt"))?;
    let hash = |file: &str| {
        let line = sums.lines().find_map(|l| l.split_once(' ').filter(|(_, f)| f.trim_start_matches([' ', '*']) == file));
        line.map(|(h, _)| h).with_context(|| format!("the release has no hash for {file}"))
    };
    let exe = std::env::current_exe()?;
    // The window and the terminal program must stay the same version.
    let files: Vec<_> = PROGRAMS.iter().map(|n| exe.with_file_name(n)).filter(|p| p.exists()).collect();
    ensure!(!files.is_empty(), "neither {} nor {} is in this folder", PROGRAMS[0], PROGRAMS[1]);
    let mut ready = vec![];
    for (file, name) in files.iter().map(|f| (f, f.file_name().unwrap_or_default().to_string_lossy())) {
        let name = PROGRAMS.iter().find(|p| p.eq_ignore_ascii_case(&name)).context("unknown program")?;
        let new = file.with_extension("new.exe");
        verified(&format!("{base}/{name}"), &new, hash(name)?)?;
        let out = usync_core::job::command(&new).arg("--version").output().context("the new version does not start")?;
        ensure!(out.status.success(), "the new version does not start");
        ready.push((file, new));
    }
    for (file, new) in ready {
        swap(file, &new)?;
    }
    println!("{DONE} {tag}. Now restart UltraSync, and update the other PC too.");
    Ok(())
}

/// Windows cannot overwrite a running program, but it can rename it.
fn swap(exe: &Path, new: &Path) -> Result<()> {
    let old = exe.with_extension("old.exe");
    if old.exists() {
        fs::remove_file(&old).context("an old UltraSync is still running, close it first")?;
    }
    fs::rename(exe, &old).context("replacing the program")?;
    if let Err(e) = fs::rename(new, exe) {
        fs::rename(&old, exe)?;
        return Err(e).context("replacing the program");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(version("v0.10.0") > version("0.9.3"));
        assert_eq!(version("v1.2"), None);
        assert_eq!(version("nightly"), None);
    }

    #[test]
    fn swap_keeps_the_old_program() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        fs::write(p("usync.exe"), "1").unwrap();
        fs::write(p("new"), "2").unwrap();
        swap(&p("usync.exe"), &p("new")).unwrap();
        assert_eq!(fs::read_to_string(p("usync.exe")).unwrap(), "2");
        assert_eq!(fs::read_to_string(p("usync.old.exe")).unwrap(), "1");
        assert!(swap(&p("usync.exe"), &p("missing")).is_err());
        assert_eq!(fs::read_to_string(p("usync.exe")).unwrap(), "2");
    }
}
