//! Work for other PCs: commands in a copy of a project, and Claude Code.
mod project;
pub mod apart;
pub mod claude;
pub mod run;
pub mod sessions;
pub mod shift;
pub mod snapshot;
mod steps;
pub mod task;
pub mod tools;
pub mod worker;

pub use project::{parallel, secret};

use anyhow::{bail, Result};
use tokio::io::{AsyncRead, AsyncWrite};
use usync_core::{
    protocol::{OpenKind, Reply},
    Home,
};
use usync_net::frame;

/// With this variable, checks do not ask another PC.
pub const OFF: &str = "USYNC_OFF";

/// A connection to the one who wants something, over the network or a pipe.
pub trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}

/// Serves one request that has to do with work.
pub async fn serve(home: &Home, s: &mut dyn Wire, kind: OpenKind) -> Result<()> {
    match kind {
        OpenKind::Run(run) => run::serve(home, s, run).await,
        OpenKind::Tasks => frame::write(s, &Reply::Tasks(task::list(home)?)).await,
        OpenKind::Result { task } => task::result(home, s, &task).await,
        OpenKind::Cancel { task } => {
            task::cancel(home, &task).await?;
            frame::write(s, &Reply::Ok).await
        }
        OpenKind::Finish { task } => {
            task::finish(home, &task)?;
            frame::write(s, &Reply::Ok).await
        }
        _ => bail!("this is not work"),
    }
}
