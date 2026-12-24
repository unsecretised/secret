//! Runs commands and Python: on this machine for those who may, and in a
//! virtual machine without a network for everyone else.
//!
//! This crate decides nothing about permission. Callers say where to run.

mod address;
mod hide;
mod host;
mod output;
mod run;
mod sandbox;

pub use address::is_public;
pub use host::Host;
pub use output::{Excerpt, excerpt, page, tail};
pub use run::{Exit, Io, Job, Reply, Services, Talk, older};
pub use sandbox::{BUILT_IN, Limits, SandboxState, Sandboxes};

/// The Python module that commands can import to use Secret's tools.
pub const SDK: &str = include_str!("../python/secret.py");
const RUNNER: &str = include_str!("../python/runner.py");

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// Never a reason to run somewhere else instead.
    #[error("{0}")]
    Unavailable(String),
    #[error("could not run the command: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, ExecError>;
