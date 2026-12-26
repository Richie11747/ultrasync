//! New versions of a silent PC. Nobody could repair it on the spot, so the old
//! version stays until the new one has talked to its owner.
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};
use usync_core::{config::read_json, protocol::Signed, Fingerprint};
use usync_net::sign;

/// The folder with the programs. Only administrators can write there.
pub struct Versions(PathBuf);

fn number(s: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = s.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// Windows cannot overwrite a running program, but it can rename it.
fn replace(exe: &Path, by: &Path, old: &Path) -> Result<()> {
    if old.exists() {
        fs::remove_file(old).with_context(|| format!("removing {}", old.display()))?;
    }
    fs::rename(exe, old).context("replacing the program")?;
    if let Err(e) = fs::rename(by, exe) {
        fs::rename(old, exe)?;
        return Err(e).context("replacing the program");
    }
    Ok(())
}

impl Versions {
    pub fn new(dir: PathBuf) -> Self {
        Self(dir)
    }

    /// What the receiver and the worker run.
    pub fn program(&self) -> PathBuf {
        self.0.join("UltraSync.exe")
    }

    /// The manager has its own copy. It stays the old one until the new version
    /// has proved itself, so that there is always someone who can go back.
    pub fn manager(&self) -> PathBuf {
        self.0.join("manager.exe")
    }

    /// PCs whose signature counts, one fingerprint each.
    pub fn owners(&self) -> PathBuf {
        self.0.join("owners.json")
    }

    /// Where a new version is written before it is checked.
    pub fn new_program(&self) -> PathBuf {
        self.0.join("new.exe")
    }

    fn old_program(&self) -> PathBuf {
        self.0.join("old.exe")
    }

    /// Whether the version that runs still has to prove itself.
    pub fn on_trial(&self) -> bool {
        self.old_program().exists()
    }

    /// Whether what is in `new.exe` may run here. `current` is our version.
    pub fn check(&self, signed: &Signed, current: &str) -> Result<()> {
        let file = fs::read(self.new_program())?;
        let owners: Vec<Fingerprint> = read_json(&self.owners())?.context("nobody owns this PC")?;
        let who = sign::signer(signed, &file)?;
        ensure!(owners.contains(&who), "UPDATE_FOREIGN: this version is not from a PC to which this one belongs");
        let (new, now) = (number(&signed.version).context("bad version")?, number(current).context("own version")?);
        ensure!(new >= now, "UPDATE_OLD: {} is older than {current}, which runs here", signed.version);
        Ok(())
    }

    /// Starts using `new.exe`. The services have to be started again.
    pub fn swap(&self) -> Result<()> {
        ensure!(!self.on_trial(), "UPDATE_RUNS: another version is just being tried");
        replace(&self.program(), &self.new_program(), &self.old_program())
    }

    /// The new version works: the manager takes it over too, and the old one goes.
    /// The manager then has to be started again.
    pub fn keep(&self) -> Result<()> {
        let copy = self.0.join("manager.new.exe");
        fs::copy(self.program(), &copy).context("copying the program")?;
        replace(&self.manager(), &copy, &self.0.join("manager.old.exe"))?;
        fs::remove_file(self.old_program()).context("removing the old version")
    }

    /// The new version does not work. The services must not run meanwhile.
    pub fn back(&self) -> Result<()> {
        let bad = self.0.join("bad.exe");
        replace(&self.program(), &self.old_program(), &bad)?;
        // Windows may be just trying to start it once more.
        let _ = fs::remove_file(bad);
        Ok(())
    }

    /// Removes what the last update could not remove while it ran.
    pub fn tidy(&self) {
        for name in ["manager.old.exe", "manager.new.exe", "new.exe", "bad.exe"] {
            let _ = fs::remove_file(self.0.join(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use usync_core::{config::write_json, Identity};

    fn versions(d: &tempfile::TempDir, owner: &Identity) -> Versions {
        let v = Versions::new(d.path().into());
        fs::write(v.program(), "1").unwrap();
        fs::write(v.manager(), "1").unwrap();
        write_json(&v.owners(), &[owner.fingerprint()]).unwrap();
        v
    }

    fn read(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn only_newer_versions_of_the_owner_are_taken() {
        let d = tempfile::tempdir().unwrap();
        let (me, other) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let v = versions(&d, &me);
        fs::write(v.new_program(), "2").unwrap();
        let sign = |who: &Identity, version: &str, file: &str| sign::sign(who, version, file.as_bytes()).unwrap();
        for (signed, why) in [
            (sign(&me, "0.8.0", "2"), None),
            (sign(&me, "0.10.0", "2"), None),
            (sign(&me, "0.7.9", "2"), Some("UPDATE_OLD")),
            (sign(&other, "0.9.0", "2"), Some("UPDATE_FOREIGN")),
            (sign(&me, "0.9.0", "something else"), Some("bad signature")),
            (sign(&me, "new", "2"), Some("bad version")),
        ] {
            let r = v.check(&signed, "0.8.0").map_err(|e| format!("{e:#}"));
            assert!(r.as_ref().err().map(|e| e.as_str()).unwrap_or_default().contains(why.unwrap_or_default()) && r.is_ok() == why.is_none(), "{r:?}");
        }
        // Without a list of owners nobody is one.
        fs::remove_file(v.owners()).unwrap();
        assert!(v.check(&sign(&me, "0.9.0", "2"), "0.8.0").is_err());
    }

    #[test]
    fn a_version_stays_only_if_it_proves_itself() {
        let d = tempfile::tempdir().unwrap();
        let v = versions(&d, &Identity::generate().unwrap());
        assert!(!v.on_trial());
        fs::write(v.new_program(), "2").unwrap();
        v.swap().unwrap();
        assert!(v.on_trial() && read(v.program()) == "2" && read(v.manager()) == "1");
        fs::write(v.new_program(), "3").unwrap();
        assert!(v.swap().unwrap_err().to_string().contains("UPDATE_RUNS"));
        v.back().unwrap();
        assert!(!v.on_trial() && read(v.program()) == "1");
        v.swap().unwrap();
        v.keep().unwrap();
        assert!(!v.on_trial() && read(v.program()) == "3" && read(v.manager()) == "3");
        v.tidy();
        let mut left: Vec<_> = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["UltraSync.exe", "manager.exe", "owners.json"]);
    }

    #[test]
    fn a_missing_file_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let v = versions(&d, &Identity::generate().unwrap());
        assert!(v.swap().is_err());
        assert!(!v.on_trial() && read(v.program()) == "1");
    }
}
