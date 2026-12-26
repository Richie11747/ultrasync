//! Where the parts of a silent PC live, and who they are.
use anyhow::{ensure, Context, Result};
use ring::digest;
use std::path::PathBuf;
use usync_core::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Network, keys, shared folders.
    Receiver,
    /// Commands and Claude Code.
    Worker,
    /// Sleep and new versions, with administrator rights.
    Manager,
}

pub const PARTS: [Part; 3] = [Part::Manager, Part::Worker, Part::Receiver];

/// One installation. Tests make another one next to the real one.
#[derive(Clone, Debug)]
pub struct Place(String);

impl Default for Place {
    fn default() -> Self {
        Self("UltraSync".into())
    }
}

impl Place {
    pub fn new(id: &str) -> Result<Self> {
        let fine = id.starts_with("UltraSync") && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric());
        ensure!(fine, "bad name of an installation");
        Ok(Self(id.into()))
    }

    pub fn id(&self) -> &str {
        &self.0
    }

    /// Name of the service, from which Windows also makes its account.
    pub fn service(&self, part: Part) -> String {
        match part {
            Part::Receiver => self.0.clone(),
            Part::Worker => format!("{}Work", self.0),
            Part::Manager => format!("{}Admin", self.0),
        }
    }

    pub fn account(&self, part: Part) -> String {
        account(&self.service(part))
    }

    /// Where a part listens. The name tells the other side which service it is.
    pub fn pipe(&self, part: Part) -> String {
        format!("UltraSync.{}", self.service(part))
    }

    /// Only administrators may change anything here.
    pub fn programs(&self) -> Result<PathBuf> {
        Ok(paths::program_files().context("no folder for programs")?.join(&self.0))
    }

    fn data(&self, name: &str) -> Result<PathBuf> {
        Ok(paths::program_data().context("no folder for data")?.join(&self.0).join(name))
    }

    pub fn root(&self) -> Result<PathBuf> {
        self.data("")
    }

    /// Keys and settings of the receiver.
    pub fn home(&self) -> Result<PathBuf> {
        self.data("home")
    }

    /// Settings of the worker, which it cannot change.
    pub fn worker(&self) -> Result<PathBuf> {
        self.data("worker")
    }

    /// The only place where commands may write.
    pub fn work(&self) -> Result<PathBuf> {
        self.data("work")
    }

    /// Programs that commands use but cannot change.
    pub fn tools(&self) -> Result<PathBuf> {
        self.data("tools")
    }

    /// Files and folders that other PCs send.
    pub fn files(&self) -> Result<PathBuf> {
        self.data("files")
    }
}

/// Windows derives the account of a service from its name, so it is known even
/// before the service exists.
fn account(service: &str) -> String {
    let name: Vec<u8> = service.to_uppercase().encode_utf16().flat_map(u16::to_le_bytes).collect();
    let hash = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &name);
    let parts = hash.as_ref().chunks_exact(4).map(|c| format!("-{}", u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    format!("S-1-5-80{}", parts.collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_those_that_windows_uses() {
        // From `sc showsid`.
        assert_eq!(account("EventLog"), "S-1-5-80-880578595-1860270145-482643319-2788375705-1540778122");
        assert_eq!(Place::default().account(Part::Worker), "S-1-5-80-3174783820-2874406228-886105376-3357129184-3794655333");
    }

    #[test]
    fn names_cannot_lead_elsewhere() {
        assert!(Place::new("UltraSyncTest").is_ok());
        for bad in ["", "UltraSync/../x", "Spooler", "UltraSync x", "UltraSync..", "UltraSync\\x"] {
            assert!(Place::new(bad).is_err(), "{bad}");
        }
    }
}
