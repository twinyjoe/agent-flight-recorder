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
    #[error(
        "session {id} still has {} running processes; end them first: PID {}",
        .processes.len(),
        .processes.iter().map(i32::to_string).collect::<Vec<_>>().join(", ")
    )]
    StillRunning { id: String, processes: Vec<i32> },
    #[error(
        "{} could not be read, so keep cannot know everything that changed; nothing was kept, \
         and your files have not changed",
        crate::display::path(.0)
    )]
    Unreadable(PathBuf),
    #[error("{} is in the way; nothing was kept, and your files have not changed", crate::display::path(.0))]
    StageTaken(PathBuf),
    #[error("could not keep the changes, so your files were put back as they were")]
    KeepUndone { source: Box<Error> },
    #[error(
        "session {id} is only partly kept, and could neither be finished nor put back; solve the \
         problem and run `recorder review {id}` again"
    )]
    KeepStuck { id: String, source: Box<Error> },
    #[error(
        "{} also changed outside the session; both versions are safe, the other one is {}. Move \
         one of them somewhere else",
        crate::display::path(.path),
        crate::display::path(.other)
    )]
    TwoVersions { path: PathBuf, other: PathBuf },
    #[error("keeping session {0} was interrupted; run `recorder review {0}` before a new session")]
    KeepInterrupted(String),
    #[error(
        "session {0} is still working on the same files; nothing was kept, and your files have \
         not changed. Keep this session after that one has ended"
    )]
    ProjectInUse(String),
    #[error("could not find a free session ID")]
    NoFreeId,
    #[error("{} is the root of the file system, which cannot be recorded", crate::display::path(.0))]
    ProjectIsRoot(PathBuf),
    #[error(
        "{} contains the recorder's own data in {}; start it in a project directory instead",
        crate::display::path(.project),
        crate::display::path(.state)
    )]
    ProjectOverlapsState { project: PathBuf, state: PathBuf },
    #[error("you cannot write to {}", crate::display::path(.0))]
    ProjectNotWritable(PathBuf),
    #[error("the paths of the project and the session are too long to mount")]
    PathsTooLong,
    #[error("could not {step}{}", .hint.map(|hint| format!(" ({hint})")).unwrap_or_default())]
    Overlay {
        step: &'static str,
        hint: Option<&'static str>,
        source: io::Error,
    },
    #[error("could not start {}", crate::display::escape(.program))]
    Start {
        program: std::ffi::OsString,
        source: io::Error,
    },
    #[error("could not {action}")]
    Process {
        action: &'static str,
        source: nix::Error,
    },
    #[error("the helper that records commands is not installed at {}", crate::display::path(.0))]
    HelperMissing(PathBuf),
    #[error("the installed helper that records commands does not fit this recorder")]
    HelperOutdated,
    #[error("the installed helper that records commands has lost its capabilities")]
    HelperUnprivileged,
    #[error("commands cannot be recorded: {}", crate::display::escape(.0.as_ref()))]
    HelperFailed(String),
    #[error("could not {action} the helper that records commands")]
    Helper {
        action: &'static str,
        source: io::Error,
    },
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
