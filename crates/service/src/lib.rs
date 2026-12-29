//! UltraSync as Windows services, for a PC on which nobody is logged in.
//!
//! There are three, so that no part can do more than it needs. The receiver has
//! the network and the keys, but no rights on the PC. The worker runs commands
//! and may write only to one folder. The manager may do anything, but it has no
//! network and does only what is listed in [`usync_agent::Act`].
pub mod install;
pub mod limits;
pub mod place;
pub mod lock;
mod run;
mod update;

pub use place::{Part, Place};
pub use run::run;
