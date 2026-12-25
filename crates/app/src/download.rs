//! Downloads through `curl.exe`, which is part of Windows and can resume.
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub fn system32(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(exe)
}

pub fn get_text(url: &str) -> Result<String> {
    let out = usync_core::job::command(system32("curl.exe"))
        .args(["-fsSL", "--proto", "=https", "--max-time", "60", url])
        .output()
        .context("starting curl")?;
    ensure!(out.status.success(), "{url}: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8(out.stdout)?)
}

/// Downloads to `target`. The file appears there only once its hash is right;
/// an interrupted download continues next time.
pub fn verified(url: &str, target: &Path, sha256: &str) -> Result<()> {
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    // Finished earlier, but not yet renamed.
    if !(part.exists() && hash(&part)? == sha256) {
        let ok = usync_core::job::command(system32("curl.exe"))
            .args(["-fL", "-#", "--proto", "=https", "--retry", "3", "-C", "-", "-o"])
            .arg(&part)
            .arg(url)
            .status()
            .context("starting curl")?
            .success();
        ensure!(ok, "download failed, run the command again to continue: {url}");
        let got = hash(&part)?;
        if got != sha256 {
            fs::remove_file(&part)?;
            bail!("{url} has the wrong hash (expected {sha256}, got {got})");
        }
    }
    fs::rename(&part, target)?;
    Ok(())
}

fn hash(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => h.update(&buf[..n]),
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_hash() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        std::fs::write(&p, "abc").unwrap();
        assert_eq!(
            super::hash(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
