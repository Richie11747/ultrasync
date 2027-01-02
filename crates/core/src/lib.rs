//! Shared types: on-disk state, device identity and the wire protocol.
pub mod account;
pub mod clock;
pub mod config;
pub mod game;
pub mod identity;
pub mod job;
pub mod lang;
pub mod log;
pub mod paths;
pub mod program;
pub mod protocol;
pub mod secret;
pub mod sysinfo;

pub use config::{Config, Home, Peer};
pub use identity::{Fingerprint, Identity};
