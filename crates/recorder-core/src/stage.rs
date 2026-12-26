//! Copies new entries from the upper directory into the staging directory.

use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::fcntl::{AtFlags, OFlag, openat};
use nix::libc;
use nix::sys::stat::{Mode, mkdirat};
use nix::unistd::{linkat, symlinkat};

use crate::changes::mode;
use crate::error::IoContext;
use crate::session::Timestamp;
use crate::tree::{self, OWNER};
use crate::{Error, Result, sys};

pub(crate) struct Copier<'a> {
    pub(crate) upper: &'a Path,
    pub(crate) stage: &'a OwnedFd,
    /// The first copy of each file with several names.
    links: HashMap<(u64, u64), PathBuf>,
    /// Entries with extended attributes, which are not copied.
    pub(crate) attributes: Vec<PathBuf>,
}

impl<'a> Copier<'a> {
    pub(crate) fn new(upper: &'a Path, stage: &'a OwnedFd) -> Self {
        Self {
            upper,
            stage,
            links: HashMap::new(),
            attributes: Vec::new(),
        }
    }

    /// Copies an entry with everything in it. The copy of a directory stays
    /// open to its owner, because it could not be moved otherwise.
    pub(crate) fn copy(&mut self, path: &Path, name: &Path) -> Result<()> {
        // Directories get their mode and time once their contents are there.
        let mut directories = Vec::new();
        let mut next = vec![(path.to_owned(), name.to_owned())];
        while let Some((path, to)) = next.pop() {
            let from = self.upper.join(&path);
            let metadata = fs::symlink_metadata(&from).context("read", &from)?;
            let kind = metadata.file_type();
            if !(kind.is_dir() || kind.is_file() || kind.is_symlink()) {
                // Reported by the plan.
                continue;
            }
            // The overlay's own do not count, nor do labels set by the system.
            let names = sys::attribute_names(&from).context("read", &from)?;
            if names
                .iter()
                .any(|name| !name.starts_with(b"user.overlay.") && !name.starts_with(b"security."))
            {
                self.attributes.push(path.clone());
            }
            let modified = Timestamp {
                seconds: metadata.mtime(),
                nanoseconds: metadata.mtime_nsec(),
            };
            if kind.is_dir() {
                self.make_directory(&to).map_err(copying(&path))?;
                for entry in fs::read_dir(&from).context("read", &from)? {
                    let name = entry.context("read", &from)?.file_name();
                    next.push((path.join(&name), to.join(&name)));
                }
                let open = if to == name { OWNER } else { 0 };
                directories.push((path, to, mode(&metadata) | open, modified));
                continue;
            }
            let id = (metadata.dev(), metadata.ino());
            if metadata.nlink() > 1
                && let Some(first) = self.links.get(&id)
            {
                self.link(first, &to).map_err(copying(&path))?;
                continue;
            }
            if kind.is_symlink() {
                let target = fs::read_link(&from).context("read", &from)?;
                self.make_symlink(&target, &to).map_err(copying(&path))?;
            } else {
                self.copy_file(&from, &to, mode(&metadata))
                    .context("copy", &path)?;
            }
            tree::set_modified(self.stage, &to, modified).map_err(copying(&path))?;
            if metadata.nlink() > 1 {
                self.links.insert(id, to);
            }
        }
        for (path, to, mode, modified) in directories.into_iter().rev() {
            let finish = || {
                tree::set_modified(self.stage, &to, modified)?;
                let inode = tree::stat(self.stage, &to)?.map_or(0, |stat| stat.st_ino);
                tree::set_mode(self.stage, &to, inode, mode)
            };
            finish().map_err(copying(&path))?;
        }
        Ok(())
    }

    fn make_directory(&self, to: &Path) -> nix::Result<()> {
        let (parent, name) = tree::place(self.stage, to)?;
        mkdirat(&parent, name.as_c_str(), Mode::S_IRWXU)
    }

    fn make_symlink(&self, target: &Path, to: &Path) -> nix::Result<()> {
        let (parent, name) = tree::place(self.stage, to)?;
        symlinkat(target, &parent, name.as_c_str())
    }

    fn link(&self, first: &Path, to: &Path) -> nix::Result<()> {
        let (from, old) = tree::place(self.stage, first)?;
        let (parent, name) = tree::place(self.stage, to)?;
        linkat(
            &from,
            old.as_c_str(),
            &parent,
            name.as_c_str(),
            AtFlags::empty(),
        )
    }

    fn copy_file(&self, from: &Path, to: &Path, mode: u32) -> io::Result<()> {
        let mut source = open_source(from, mode)?;
        let (parent, name) = tree::place(self.stage, to)?;
        let flags =
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let access = Mode::S_IRUSR | Mode::S_IWUSR;
        let mut copy = File::from(openat(&parent, name.as_c_str(), flags, access)?);
        io::copy(&mut source, &mut copy)?;
        // Last, because writing removes the setuid bit.
        tree::set_handle_mode(&OwnedFd::from(copy), mode)?;
        Ok(())
    }
}

/// Opens a captured file, also if the agent took away the right to read it.
fn open_source(path: &Path, mode: u32) -> io::Result<File> {
    let open = |flags| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | flags)
            .open(path)
    };
    let file = match open(libc::O_NONBLOCK) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let handle = OwnedFd::from(open(libc::O_PATH)?);
            tree::set_handle_mode(&handle, mode | 0o400)?;
            let file = open(libc::O_NONBLOCK);
            tree::set_handle_mode(&handle, mode)?;
            file?
        }
        result => result?,
    };
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("it is no longer a regular file"))
    }
}

fn copying(path: &Path) -> impl Fn(nix::Error) -> Error {
    let path = path.to_owned();
    move |source| Error::Io {
        action: "copy",
        path: path.clone(),
        source: source.into(),
    }
}

/// The name of a step's entry in the staging directory.
pub(crate) fn name(step: usize) -> CString {
    let digits: Vec<u8> = step.to_string().into_bytes();
    // Digits contain no NUL.
    CString::new(digits).unwrap_or_default()
}

pub(crate) fn name_path(name: &CString) -> &Path {
    Path::new(OsStr::from_bytes(name.as_bytes()))
}
