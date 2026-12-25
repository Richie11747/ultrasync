//! Shared types: on-disk state, device identity and the wire protocol.
pub mod clock;
pub mod config;
pub mod identity;
pub mod job;
pub mod lang;
pub mod paths;
pub mod protocol;
pub mod sysinfo;

pub use config::{Config, Home, Peer};
pub use identity::{Fingerprint, Identity};
