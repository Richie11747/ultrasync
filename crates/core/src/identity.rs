use crate::config::{read_json, write_json};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{fmt, path::Path, str::FromStr};

/// BLAKE3 hash of a device's certificate. This is what pairing pins.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of(cert_der: &[u8]) -> Self {
        Self(*blake3::hash(cert_der).as_bytes())
    }
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&blake3::Hash::from(self.0).to_hex())
    }
}
impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl From<Fingerprint> for String {
    fn from(f: Fingerprint) -> String {
        f.to_string()
    }
}
impl FromStr for Fingerprint {
    type Err = blake3::HexError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(*blake3::Hash::from_hex(s)?.as_bytes()))
    }
}
impl TryFrom<String> for Fingerprint {
    type Error = blake3::HexError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

/// This device's self-signed certificate and private key.
///
/// The key is protected by the ACL of the user's profile directory.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let c = rcgen::generate_simple_self_signed(vec!["usync".to_string()])?;
        Ok(Self { cert_der: c.cert.der().to_vec(), key_der: c.key_pair.serialize_der() })
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        if let Some(id) = read_json(path)? {
            return Ok(id);
        }
        let id = Self::generate()?;
        write_json(path, &id)?;
        Ok(id)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.cert_der)
    }
}
