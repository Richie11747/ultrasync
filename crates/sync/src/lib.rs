//! Folders that stay the same on two PCs.
pub mod decide;
pub mod disk;
pub mod engine;
pub mod index;
pub mod session;
pub mod transfer;

pub use engine::{Engine, Folder, View};
