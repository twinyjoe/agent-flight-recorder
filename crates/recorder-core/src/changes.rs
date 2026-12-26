//! Turns an overlay's upper directory into a list of changes. Only reads, and
//! never follows a link: the agent chose every name in there.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, FileType, Metadata, OpenOptions};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::libc;

use crate::error::IoContext;
use crate::{Error, Result, sys};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    File,
    Directory,
    /// With its target.
    Symlink(PathBuf),
    /// A pipe, socket or device.
    Special,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// Relative to the project. Empty for the project directory itself.
    pub path: PathBuf,
    pub kind: Kind,
    /// What it is now, or what it was if it is deleted.
    pub node: Node,
    /// What it was before, if that was something else.
    pub was: Option<Node>,
    /// The old and new mode, if they differ.
    pub mode: Option<(u32, u32)>,
    /// Files affected: one, or all files in a deleted directory.
    pub files: u64,
}

impl ChangeList {
    /// Whether it is certain that nothing changed.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.unreadable.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct ChangeList {
    /// Sorted by path, with each directory before its contents.
    pub changes: Vec<Change>,
    /// Paths that could not be read, so their changes are not in the list.
    pub unreadable: Vec<PathBuf>,
}

/// Compares the upper directory with the project as it is now.
pub fn read(project: &Path, upper: &Path) -> Result<ChangeList> {
    let mut reader = Reader {
        project,
        upper,
        list: ChangeList::default(),
    };
    let old = fs::symlink_metadata(project).context("read", project)?;
    let new = fs::symlink_metadata(upper).context("read", upper)?;
    reader.directory(Path::new(""), &new, Some(&old), false)?;
    let ChangeList {
        changes,
        unreadable,
    } = &mut reader.list;
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    unreadable.sort();
    Ok(reader.list)
}

struct Reader<'a> {
    project: &'a Path,
    upper: &'a Path,
    list: ChangeList,
}

impl Reader<'_> {
    /// `old` is the project's entry with the same path. It is only passed when
    /// every directory above it is a real one, so no link is ever followed.
    /// `replaced` says that a directory above it hides what the project has there.
    fn entry(
        &mut self,
        path: &Path,
        new: &Metadata,
        old: Option<&Metadata>,
        replaced: bool,
    ) -> Result<()> {
        let kind = new.file_type();
        if kind.is_char_device() && new.rdev() == 0 {
            // The overlay's mark for a deleted name.
            if let Some(old) = old {
                self.deleted(path, old)?;
            }
            return Ok(());
        }
        if kind.is_dir() {
            return self.directory(path, new, old, replaced);
        }
        match old {
            Some(old) if self.is_same(path, new, old)? => Ok(()),
            _ => self.present(path, new, old, 1),
        }
    }

    fn directory(
        &mut self,
        path: &Path,
        new: &Metadata,
        old: Option<&Metadata>,
        replaced: bool,
    ) -> Result<()> {
        let merges = old.filter(|old| old.is_dir());
        if merges.is_none_or(|old| mode(old) != mode(new)) {
            self.present(path, new, old, 0)?;
        }
        let Some(names) = self.names(self.upper, path)? else {
            return Ok(());
        };
        // Only the topmost replaced directory carries the overlay's mark.
        let replaced = replaced || is_opaque(&self.upper.join(path))?;
        for name in &names {
            let path = path.join(name);
            let new = match metadata(&self.upper.join(&path)) {
                Err(Error::Io { source, .. })
                    if source.kind() == io::ErrorKind::InvalidFilename =>
                {
                    // Deeper than any path can be.
                    self.list.unreadable.push(path);
                    continue;
                }
                result => result?,
            };
            let old = match merges {
                Some(_) => existing(&self.project.join(&path))?,
                None => None,
            };
            if let Some(new) = new {
                self.entry(&path, &new, old.as_ref(), replaced)?;
            }
        }
        if merges.is_some() && replaced {
            let names: HashSet<OsString> = names.into_iter().collect();
            for name in self.names(self.project, path)?.unwrap_or_default() {
                let path = path.join(&name);
                if !names.contains(&name)
                    && let Some(old) = existing(&self.project.join(&path))?
                {
                    self.deleted(&path, &old)?;
                }
            }
        }
        Ok(())
    }

    /// Adds an entry that exists after the session.
    fn present(
        &mut self,
        path: &Path,
        new: &Metadata,
        old: Option<&Metadata>,
        files: u64,
    ) -> Result<()> {
        let node = node(&self.upper.join(path), new.file_type())?;
        let was = match old {
            Some(old) if old.file_type() != new.file_type() => {
                Some(self::node(&self.project.join(path), old.file_type())?)
            }
            _ => None,
        };
        // The mode of a link means nothing.
        let mode = old
            .filter(|old| was.is_none() && !new.is_symlink() && mode(old) != mode(new))
            .map(|old| (mode(old), mode(new)));
        self.list.changes.push(Change {
            path: path.to_owned(),
            kind: if old.is_some() {
                Kind::Modified
            } else {
                Kind::Added
            },
            node,
            was,
            mode,
            files,
        });
        Ok(())
    }

    fn deleted(&mut self, path: &Path, old: &Metadata) -> Result<()> {
        let files = if old.is_dir() {
            self.count_files(path)?
        } else {
            1
        };
        self.list.changes.push(Change {
            path: path.to_owned(),
            kind: Kind::Deleted,
            node: node(&self.project.join(path), old.file_type())?,
            was: None,
            mode: None,
            files,
        });
        Ok(())
    }

    fn count_files(&mut self, directory: &Path) -> Result<u64> {
        let mut files = 0;
        let mut next = vec![directory.to_owned()];
        while let Some(path) = next.pop() {
            for name in self.names(self.project, &path)?.unwrap_or_default() {
                let path = path.join(name);
                match existing(&self.project.join(&path))? {
                    Some(m) if m.is_dir() => next.push(path),
                    Some(_) => files += 1,
                    None => {}
                }
            }
        }
        Ok(files)
    }

    /// Names in a directory, or nothing if its mode forbids reading it.
    fn names(&mut self, root: &Path, path: &Path) -> Result<Option<Vec<OsString>>> {
        // An empty path would add a slash.
        let full = join(root, path);
        let names = fs::read_dir(&full)
            .and_then(|entries| entries.map(|entry| Ok(entry?.file_name())).collect());
        match names {
            Ok(names) => Ok(Some(names)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidFilename
                ) =>
            {
                self.list.unreadable.push(path.to_owned());
                Ok(None)
            }
            Err(e) => Err(e).context("read", &full),
        }
    }

    fn is_same(&self, path: &Path, new: &Metadata, old: &Metadata) -> Result<bool> {
        let (kind, new_path, old_path) = (
            new.file_type(),
            self.upper.join(path),
            self.project.join(path),
        );
        if kind != old.file_type() {
            return Ok(false);
        }
        if kind.is_symlink() {
            let target = |path: &Path| fs::read_link(path).context("read", path);
            return Ok(target(&new_path)? == target(&old_path)?);
        }
        if !kind.is_file() || mode(new) != mode(old) || new.len() != old.len() {
            return Ok(false);
        }
        match (open(&new_path), open(&old_path)) {
            (Ok(new), Ok(old)) => same_content(new, old).context("read", &new_path),
            // Cannot be compared, so do not claim that nothing changed.
            _ => Ok(false),
        }
    }
}

pub(crate) fn mode(metadata: &Metadata) -> u32 {
    metadata.mode() & 0o7777
}

fn is_opaque(directory: &Path) -> Result<bool> {
    let value = sys::attribute(directory, c"user.overlay.opaque").context("read", directory)?;
    Ok(value.as_deref() == Some(b"y"))
}

fn join(root: &Path, path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(path)
    }
}

fn node(path: &Path, kind: FileType) -> Result<Node> {
    Ok(if kind.is_dir() {
        Node::Directory
    } else if kind.is_file() {
        Node::File
    } else if kind.is_symlink() {
        Node::Symlink(fs::read_link(path).context("read", path)?)
    } else {
        Node::Special
    })
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("read", path),
    }
}

/// Like [`metadata`], for the project, where the user may change things at any
/// time. A path below something that is no longer a directory does not exist.
fn existing(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Ok(None),
        _ => metadata(path),
    }
}

/// Refuses links, and does not wait if a pipe has taken the file's place.
fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn same_content(a: File, b: File) -> io::Result<bool> {
    const SIZE: usize = 64 * 1024;
    let (mut a, mut b) = (BufReader::new(a), BufReader::new(b));
    let (mut block_a, mut block_b) = (Vec::with_capacity(SIZE), Vec::with_capacity(SIZE));
    loop {
        block_a.clear();
        block_b.clear();
        a.by_ref().take(SIZE as u64).read_to_end(&mut block_a)?;
        b.by_ref().take(SIZE as u64).read_to_end(&mut block_b)?;
        if block_a != block_b {
            return Ok(false);
        }
        if block_a.is_empty() {
            return Ok(true);
        }
    }
}
