//! Checks on the project directory before a session starts.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access, getuid};

use crate::error::IoContext;
use crate::session::{State, Store};
use crate::{Error, Result};

/// Something the user should know before the agent starts.
#[derive(Debug, PartialEq, Eq)]
pub enum Warning {
    /// Git keeps this project's data outside it, so commits are not captured.
    GitDataOutside(PathBuf),
    /// The agent cannot change this file, because another user owns it.
    OtherOwner(PathBuf),
    /// Another session works on the same files right now.
    AlreadyRunning(String),
    /// An earlier session for the project still waits for a decision.
    AlreadyPending(String),
}

/// Refuses directories that cannot be recorded, and returns the real path of
/// the others.
pub fn check(store: &Store, directory: &Path) -> Result<PathBuf> {
    let project = fs::canonicalize(directory).context("open", directory)?;
    if project.parent().is_none() {
        return Err(Error::ProjectIsRoot(project));
    }
    let state = fs::canonicalize(store.path()).context("open", store.path())?;
    if state.starts_with(&project) || project.starts_with(&state) {
        return Err(Error::ProjectOverlapsState { project, state });
    }
    if access(&project, AccessFlags::W_OK | AccessFlags::X_OK).is_err() {
        return Err(Error::ProjectNotWritable(project));
    }
    store.check_no_keep(&project)?;
    Ok(project)
}

/// Looks for things that limit a session in this project. Only the top level is
/// checked for other owners, because reading a large project would take long.
pub fn warnings(store: &Store, project: &Path) -> Result<Vec<Warning>> {
    let mut warnings = Vec::new();
    if let Some(Repository { data, .. }) = repository(project)?
        && !data.starts_with(project)
    {
        warnings.push(Warning::GitDataOutside(data));
    }
    let user = getuid().as_raw();
    for entry in fs::read_dir(project).context("read", project)? {
        let entry = entry.context("read", project)?;
        let path = entry.path();
        if entry.metadata().context("read", &path)?.uid() != user {
            warnings.push(Warning::OtherOwner(path));
            break;
        }
    }
    for session in store.list()?.into_iter().flatten() {
        if session.state() == State::Running && session.meta.overlaps(project) {
            warnings.push(Warning::AlreadyRunning(session.meta.id));
        } else if session.state() == State::Pending && Path::new(&session.meta.project.0) == project
        {
            warnings.push(Warning::AlreadyPending(session.meta.id));
        }
    }
    Ok(warnings)
}

/// A Git repository that contains the project.
pub(crate) struct Repository {
    /// The directory with `.git` in it.
    pub(crate) top: PathBuf,
    /// Where Git keeps its data.
    pub(crate) data: PathBuf,
}

/// Finds the repository the way Git does: the nearest `.git`, going upwards. In
/// worktrees and submodules it is a file that names the real directory.
pub(crate) fn repository(project: &Path) -> Result<Option<Repository>> {
    for top in project.ancestors() {
        let git = top.join(".git");
        let data = match fs::metadata(&git) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            // Not readable, so not usable by the agent either.
            Err(_) => return Ok(None),
            Ok(metadata) if metadata.is_dir() => git,
            Ok(_) => {
                let text = fs::read_to_string(&git).context("read", &git)?;
                let Some(target) = text.trim_end().strip_prefix("gitdir: ") else {
                    return Ok(None);
                };
                top.join(target)
            }
        };
        return Ok(Some(Repository {
            top: top.to_owned(),
            data: fs::canonicalize(&data).unwrap_or(data),
        }));
    }
    Ok(None)
}
