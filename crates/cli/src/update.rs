//! Replaces usync.exe by the newest release from GitHub.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{fs, path::Path, process::Command};
use usync_ai::download::{get_text, verified};

const REPO: &str = "Richie11747/ultrasync";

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
        println!("usync {} is the newest version.", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let tag = newest.1;
    println!("Updating {} to {tag}...", env!("CARGO_PKG_VERSION"));
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let sums = get_text(&format!("{base}/SHA256SUMS.txt"))?;
    let hash = sums
        .lines()
        .find_map(|l| l.split_once(' ').filter(|(_, f)| f.trim_start_matches([' ', '*']) == "usync.exe"))
        .context("the release has no hash for usync.exe")?
        .0;
    let exe = std::env::current_exe()?;
    let new = exe.with_file_name("usync.new.exe");
    verified(&format!("{base}/usync.exe"), &new, hash)?;
    let out = Command::new(&new).arg("--version").output().context("the new version does not start")?;
    ensure!(out.status.success(), "the new version does not start");
    swap(&exe, &new)?;
    println!("Updated to {tag}. Close all usync windows and open usync again. Update the other PC too.");
    Ok(())
}

/// Windows cannot overwrite a running program, but it can rename it.
fn swap(exe: &Path, new: &Path) -> Result<()> {
    let old = exe.with_file_name("usync.old.exe");
    if old.exists() {
        fs::remove_file(&old).context("an old usync is still running, close all usync windows first")?;
    }
    fs::rename(exe, &old).context("replacing usync.exe")?;
    if let Err(e) = fs::rename(new, exe) {
        fs::rename(&old, exe)?;
        return Err(e).context("replacing usync.exe");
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
