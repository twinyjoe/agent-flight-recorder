//! The journal of a keep: JSON Lines, written before the project is touched.
//!
//! It does not say which steps are done. That shows in the project and in the
//! staging directory, so it is right even after a power loss.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::IoContext;
use crate::session::Timestamp;
use crate::{Error, RawText, Result};

pub(crate) const JOURNAL: &str = "journal.jsonl";
const TEMPORARY: &str = "journal.jsonl.new";
const FORMAT_VERSION: u32 = 1;

/// One change to the project. A new or replaced entry waits in the staging
/// directory, under the number of its step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    Create {
        path: RawText,
    },
    Replace {
        path: RawText,
        old: Seen,
    },
    Delete {
        path: RawText,
        old: Seen,
    },
    /// Changes the mode of a directory that stays.
    Mode {
        path: RawText,
        inode: u64,
        from: u32,
        to: u32,
    },
}

impl Step {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Create { path }
            | Self::Replace { path, .. }
            | Self::Delete { path, .. }
            | Self::Mode { path, .. } => Path::new(&path.0),
        }
    }
}

/// What the project had at a path when the keep was planned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub(crate) inode: u64,
    pub(crate) mode: u32,
    /// Zero for directories.
    pub(crate) size: i64,
    pub(crate) modified: Timestamp,
    pub(crate) changed: Timestamp,
    pub(crate) links: u64,
    /// A checksum over the names and attributes of everything in a directory.
    pub(crate) tree: u64,
}

/// The state of an entry after a keep was undone. Moving an entry away and back
/// updates its change time, which must not look like a change by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Known {
    pub(crate) inode: u64,
    pub(crate) changed: Timestamp,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Entry {
    FormatVersion(u32),
    Known {
        path: RawText,
        known: Known,
    },
    /// A directory whose modification time an undo has to restore.
    Parent {
        path: RawText,
        modified: Timestamp,
    },
    Step(Step),
    /// Every new entry is complete in the staging directory, with these inode
    /// numbers, one per step. Only after this does anything else change.
    Staged {
        inodes: Vec<u64>,
    },
    /// The keep failed, and its steps are being undone.
    Undoing,
    /// All steps are undone. The staging directory may be deleted.
    Undone,
}

#[derive(Debug, Default)]
pub(crate) struct Journal {
    path: PathBuf,
    /// Length of the complete lines. A crash can leave part of another.
    length: u64,
    pub(crate) known: HashMap<PathBuf, Known>,
    pub(crate) parents: Vec<(PathBuf, Timestamp)>,
    pub(crate) steps: Vec<Step>,
    pub(crate) staged: Option<Vec<u64>>,
    pub(crate) undoing: bool,
    pub(crate) undone: bool,
}

impl Journal {
    /// Writes a new journal in one step, so a crash leaves the old or this one.
    pub(crate) fn create(
        session: &Path,
        known: HashMap<PathBuf, Known>,
        parents: Vec<(PathBuf, Timestamp)>,
        steps: Vec<Step>,
    ) -> Result<Self> {
        let path = session.join(JOURNAL);
        let temporary = session.join(TEMPORARY);
        let entries = [Entry::FormatVersion(FORMAT_VERSION)]
            .into_iter()
            .chain(known.iter().map(|(path, known)| Entry::Known {
                path: path.as_path().into(),
                known: *known,
            }))
            .chain(parents.iter().map(|(path, modified)| Entry::Parent {
                path: path.as_path().into(),
                modified: *modified,
            }))
            .chain(steps.iter().cloned().map(Entry::Step));
        let data = lines(entries, &path)?;
        // Not reused, in case the agent put something else under that name.
        match fs::remove_file(&temporary) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            result => result.context("remove", &temporary)?,
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&data).and_then(|()| file.sync_all()))
            .context("write", &temporary)?;
        fs::rename(&temporary, &path).context("replace", &path)?;
        File::open(session)
            .and_then(|directory| directory.sync_all())
            .context("flush", session)?;
        Ok(Self {
            path,
            length: data.len() as u64,
            known,
            parents,
            steps,
            ..Self::default()
        })
    }

    pub(crate) fn read(session: &Path) -> Result<Option<Self>> {
        let path = session.join(JOURNAL);
        let mut data = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result.context("read", &path)?,
        };
        let complete = data.iter().rposition(|byte| *byte == b'\n');
        data.truncate(complete.map_or(0, |end| end + 1));
        let mut journal = Self {
            path: path.clone(),
            length: data.len() as u64,
            ..Self::default()
        };
        let mut version = 0;
        for line in data.split(|byte| *byte == b'\n').filter(|l| !l.is_empty()) {
            let entry = serde_json::from_slice(line).map_err(|source| Error::Format {
                path: path.clone(),
                source,
            })?;
            match entry {
                Entry::FormatVersion(found) => version = found,
                entry => journal.add(entry),
            }
            if version != FORMAT_VERSION {
                break;
            }
        }
        if version != FORMAT_VERSION {
            return Err(Error::Version {
                path,
                found: version,
                supported: FORMAT_VERSION,
            });
        }
        Ok(Some(journal))
    }

    /// Adds entries, and returns once they are on disk.
    pub(crate) fn append(&mut self, entries: Vec<Entry>) -> Result<()> {
        let data = lines(entries.iter(), &self.path)?;
        OpenOptions::new()
            .append(true)
            .open(&self.path)
            .and_then(|mut file| {
                file.set_len(self.length)?;
                file.write_all(&data)?;
                file.sync_all()
            })
            .context("write", &self.path)?;
        self.length += data.len() as u64;
        entries.into_iter().for_each(|entry| self.add(entry));
        Ok(())
    }

    fn add(&mut self, entry: Entry) {
        match entry {
            Entry::FormatVersion(_) => {}
            Entry::Known { path, known } => {
                self.known.insert(PathBuf::from(path.0), known);
            }
            Entry::Parent { path, modified } => {
                self.parents.push((PathBuf::from(path.0), modified));
            }
            Entry::Step(step) => self.steps.push(step),
            Entry::Staged { inodes } => self.staged = Some(inodes),
            Entry::Undoing => self.undoing = true,
            Entry::Undone => self.undone = true,
        }
    }
}

fn lines(entries: impl IntoIterator<Item = impl Serialize>, path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut data, &entry).map_err(|source| Error::Format {
            path: path.to_owned(),
            source,
        })?;
        data.push(b'\n');
    }
    Ok(data)
}
