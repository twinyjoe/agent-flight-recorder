use std::io;
use std::path::{Path, PathBuf};

use crate::session::State;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not {action} {}", crate::display::path(.path))]
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("neither XDG_STATE_HOME nor HOME is set to an absolute path")]
    NoStateDirectory,
    #[error("{} is not a valid session file", crate::display::path(.path))]
    Format {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error(
        "{} has format version {found}, but this recorder only reads version {supported}",
        crate::display::path(.path)
    )]
    Version {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("{} is not a session ID", crate::display::escape(.0.as_ref()))]
    InvalidId(String),
    #[error("there is no session {0}")]
    NotFound(String),
    #[error("session {0} is in use by another recorder")]
    InUse(String),
    #[error("could not find a free session ID")]
    NoFreeId,
    #[error("a session cannot change from {from} to {to}")]
    Transition { from: State, to: State },
}

/// Adds what was being done, and to which path, to an I/O error.
pub(crate) trait IoContext<T> {
    fn context(self, action: &'static str, path: &Path) -> Result<T>;
}

impl<T> IoContext<T> for io::Result<T> {
    fn context(self, action: &'static str, path: &Path) -> Result<T> {
        self.map_err(|source| Error::Io {
            action,
            path: path.to_owned(),
            source,
        })
    }
}
