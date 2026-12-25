use crate::identity::{Fingerprint, Identity};
use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const DEFAULT_PORT: u16 = 47800;
pub const DEFAULT_PAIR_PORT: u16 = 47801;

/// Held while the peers file is changed.
static PEERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The directory holding this device's identity, configuration and peers.
#[derive(Clone, Debug)]
pub struct Home(PathBuf);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// Port of the agent. Only paired devices complete a handshake on it.
    pub port: u16,
    /// Port that is open only while `usync pair --listen` runs.
    pub pair_port: u16,
    /// Programs that paired PCs may run here, by name. Empty by default.
    pub programs: BTreeMap<String, PathBuf>,
    /// Whether paired PCs may run any command here. Off by default.
    pub commands: bool,
    /// Whether to share the clipboard with paired PCs. Off by default.
    pub clipboard: bool,
    /// Whether paired PCs may send files into `inbox`.
    pub receive: bool,
    /// Whether this PC stays awake while UltraSync runs, so that others can use it.
    pub awake: bool,
    /// Folder for received files, or none for `Downloads\\UltraSync`.
    pub inbox: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "pc".into()),
            port: DEFAULT_PORT,
            pair_port: DEFAULT_PAIR_PORT,
            programs: BTreeMap::new(),
            commands: false,
            clipboard: false,
            receive: true,
            awake: false,
            inbox: None,
        }
    }
}

impl Config {
    pub fn inbox(&self) -> Result<PathBuf> {
        match &self.inbox {
            Some(d) => Ok(d.clone()),
            None => Ok(crate::paths::downloads().context("no Downloads folder")?.join("UltraSync")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub fingerprint: Fingerprint,
    /// Last address (`ip:port`) at which the peer's agent was reached.
    pub addr: String,
}

impl Home {
    /// Opens `dir`, or `%USYNC_HOME%`, or `%LOCALAPPDATA%\usync`.
    pub fn open(dir: Option<PathBuf>) -> Result<Self> {
        let dir = match dir.or_else(|| std::env::var_os("USYNC_HOME").map(PathBuf::from)) {
            Some(d) => d,
            None => {
                PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
                    .join("usync")
            }
        };
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn config(&self) -> Result<Config> {
        let path = self.0.join("config.json");
        if let Some(c) = read_json(&path)? {
            return Ok(c);
        }
        let config = Config::default();
        write_json(&path, &config)?;
        Ok(config)
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        write_json(&self.0.join("config.json"), config)
    }

    pub fn identity(&self) -> Result<Identity> {
        Identity::load_or_create(&self.0.join("identity.json"))
    }

    pub fn peers(&self) -> Result<Vec<Peer>> {
        Ok(read_json(&self.0.join("peers.json"))?.unwrap_or_default())
    }

    /// Adds a peer, replacing any entry with the same fingerprint.
    pub fn save_peer(&self, peer: Peer) -> Result<()> {
        let _guard = PEERS.lock().unwrap();
        let mut peers = self.peers()?;
        peers.retain(|p| p.fingerprint != peer.fingerprint);
        peers.push(peer);
        write_json(&self.0.join("peers.json"), &peers)
    }

    /// Remembers a new address, unless the peer was removed in the meantime.
    pub fn move_peer(&self, who: Fingerprint, addr: &str) -> Result<()> {
        let _guard = PEERS.lock().unwrap();
        let mut peers = self.peers()?;
        match peers.iter_mut().find(|p| p.fingerprint == who) {
            Some(p) if p.addr != addr => p.addr = addr.into(),
            _ => return Ok(()),
        }
        write_json(&self.0.join("peers.json"), &peers)
    }

    /// Changes the settings and saves them.
    pub fn change_config(&self, change: impl FnOnce(&mut Config)) -> Result<Config> {
        // Several parts of the program change settings at the same time.
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap();
        let mut config = self.config()?;
        change(&mut config);
        self.save_config(&config)?;
        Ok(config)
    }

    /// Removes peers by name or fingerprint and returns how many were removed.
    pub fn remove_peer(&self, who: &str) -> Result<usize> {
        let _guard = PEERS.lock().unwrap();
        let mut peers = self.peers()?;
        let before = peers.len();
        peers.retain(|p| !p.name.eq_ignore_ascii_case(who) && p.fingerprint.to_string() != who);
        write_json(&self.0.join("peers.json"), &peers)?;
        Ok(before - peers.len())
    }
}

/// `None` if the file does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .with_context(|| format!("{} is damaged", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Writes through a temporary file so that a crash never leaves half a file.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_round_trip_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(Some(dir.path().into())).unwrap();
        let fp = home.identity().unwrap().fingerprint();
        let peer = |addr: &str| Peer { name: "B".into(), fingerprint: fp, addr: addr.into() };
        home.save_peer(peer("1.1.1.1:1")).unwrap();
        home.save_peer(peer("2.2.2.2:2")).unwrap();
        assert_eq!(home.peers().unwrap(), vec![peer("2.2.2.2:2")]);
        assert_eq!(home.remove_peer("b").unwrap(), 1);
        assert!(home.peers().unwrap().is_empty());
    }

    #[test]
    fn identity_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(Some(dir.path().into())).unwrap();
        assert_eq!(home.identity().unwrap().fingerprint(), home.identity().unwrap().fingerprint());
    }

    #[test]
    fn damaged_peers_file_is_an_error_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(Some(dir.path().into())).unwrap();
        std::fs::write(dir.path().join("peers.json"), "{").unwrap();
        assert!(home.peers().is_err());
    }
}
