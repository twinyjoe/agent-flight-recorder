//! Deletes captured changes. The agent chose every name, link and mode in them,
//! so this works with directory handles only and never follows a link.
//!
//! Directories are first moved side by side into a `trash` directory. So a tree
//! of any depth needs only a few open files and no long paths, and a removal
//! that was interrupted continues with whatever is in there.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, Permissions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, OFlag, openat, renameat};
use nix::sys::stat::{Mode, fstat, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};

use crate::Result;
use crate::error::IoContext;

pub(crate) const TRASH_NAME: &str = "trash";
const TRASH: &CStr = c"trash";

/// Removes `names` from the directory `parent`, with everything in them. Names
/// that do not exist are skipped.
pub(crate) fn remove(parent: &Path, names: &[&str]) -> Result<()> {
    let run = || -> io::Result<()> {
        let parent = open_directory(AT_FDCWD, &c_string(parent.as_os_str())?)?;
        match mkdirat(&parent, TRASH, Mode::S_IRWXU) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
        let mut trash = Trash {
            directory: open_directory(&parent, TRASH)?,
            next: 0,
        };
        for name in names {
            match trash.take(&parent, &c_string(OsStr::new(name))?) {
                Ok(()) | Err(Errno::ENOENT) => {}
                Err(e) => return Err(e.into()),
            }
        }
        trash.empty()?;
        unlinkat(&parent, TRASH, UnlinkatFlags::RemoveDir)?;
        Ok(())
    };
    run().context("delete the captured changes in", parent)
}

/// Removes the directory `name` in `parent`, with everything in it.
pub(crate) fn remove_directory(parent: &OwnedFd, name: &CStr) -> io::Result<()> {
    make_accessible(parent.as_fd(), name)?;
    let mut trash = Trash {
        directory: open_directory(parent, name)?,
        next: 0,
    };
    trash.empty()?;
    unlinkat(parent, name, UnlinkatFlags::RemoveDir)?;
    Ok(())
}

/// Whether [`remove`] still has something to do.
pub(crate) fn is_needed(parent: &Path, names: &[&str]) -> bool {
    names
        .iter()
        .copied()
        .chain([TRASH_NAME])
        .any(|name| fs::symlink_metadata(parent.join(name)).is_ok())
}

struct Trash {
    directory: OwnedFd,
    next: u64,
}

impl Trash {
    /// Moves an entry here, under a new name.
    fn take(&mut self, from: impl AsFd, name: &CStr) -> nix::Result<()> {
        // Moving a directory needs write permission on the directory itself.
        make_accessible(from.as_fd(), name)?;
        loop {
            let free = c_string(OsStr::new(&self.next.to_string())).map_err(|_| Errno::EINVAL)?;
            self.next += 1;
            // An interrupted removal may have left entries with such names.
            match nix::sys::stat::fstatat(
                &self.directory,
                free.as_c_str(),
                nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
            ) {
                Err(Errno::ENOENT) => {
                    return renameat(from.as_fd(), name, &self.directory, free.as_c_str());
                }
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn empty(&mut self) -> io::Result<()> {
        loop {
            let entries = names(&self.directory)?;
            if entries.is_empty() {
                return Ok(());
            }
            for entry in entries {
                match unlinkat(
                    &self.directory,
                    entry.as_c_str(),
                    UnlinkatFlags::NoRemoveDir,
                ) {
                    Ok(()) => continue,
                    Err(Errno::EISDIR) => {}
                    Err(e) => return Err(e.into()),
                }
                make_accessible(self.directory.as_fd(), &entry)?;
                let directory = open_directory(&self.directory, &entry)?;
                for name in names(&directory)? {
                    match unlinkat(&directory, name.as_c_str(), UnlinkatFlags::NoRemoveDir) {
                        Ok(()) => {}
                        Err(Errno::EISDIR) => self.take(&directory, &name)?,
                        Err(e) => return Err(e.into()),
                    }
                }
                unlinkat(&self.directory, entry.as_c_str(), UnlinkatFlags::RemoveDir)?;
            }
        }
    }
}

/// Opens a directory, and fails for a link to one.
pub(crate) fn open_directory(at: impl AsFd, name: &CStr) -> nix::Result<OwnedFd> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    openat(at, name, flags, Mode::empty())
}

/// Gives the owner full access, if this is a directory without it.
fn make_accessible(at: impl AsFd, name: &CStr) -> nix::Result<()> {
    // Such a handle needs no permission on the directory.
    let flags = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let directory = match openat(at, name, flags, Mode::empty()) {
        Err(Errno::ENOTDIR | Errno::ELOOP) => return Ok(()),
        result => result?,
    };
    let owner = Mode::S_IRWXU.bits();
    if fstat(&directory)?.st_mode & owner != owner {
        // The kernel resolves this to the open directory, whatever its name.
        let handle = format!("/proc/self/fd/{}", directory.as_raw_fd());
        fs::set_permissions(handle, Permissions::from_mode(owner))
            .map_err(|e| Errno::from_raw(e.raw_os_error().unwrap_or(0)))?;
    }
    Ok(())
}

pub(crate) fn names(directory: &OwnedFd) -> nix::Result<Vec<CString>> {
    // A second handle, because reading moves the position in the first.
    let mut names = Vec::new();
    for entry in Dir::from_fd(open_directory(directory, c".")?)?.iter() {
        let name = entry?.file_name().to_owned();
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name);
        }
    }
    Ok(names)
}

pub(crate) fn c_string(name: &OsStr) -> io::Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use nix::sys::stat::SFlag;

    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(name: &str) -> Self {
            let name = format!("recorder-remove-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            fs::create_dir(path.join("session")).unwrap();
            fs::create_dir(path.join("outside")).unwrap();
            fs::write(path.join("outside/precious"), "x").unwrap();
            Self(path)
        }

        fn session(&self) -> PathBuf {
            self.0.join("session")
        }

        fn left(&self) -> Vec<PathBuf> {
            let entries = fs::read_dir(self.session()).unwrap();
            entries
                .map(|entry| entry.unwrap().file_name().into())
                .collect()
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            assert_eq!(fs::read(self.0.join("outside/precious")).unwrap(), b"x");
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn close(path: &Path) {
        fs::set_permissions(path, Permissions::from_mode(0o000)).unwrap();
    }

    #[test]
    fn only_the_named_entries_are_removed_and_links_are_not_followed() {
        let test = TestDirectory::new("links");
        let session = test.session();
        fs::write(session.join("meta.json"), "x").unwrap();
        fs::create_dir_all(session.join("upper/a/b")).unwrap();
        symlink("../../outside", session.join("upper/link")).unwrap();
        symlink("../../../../outside", session.join("upper/a/b/link")).unwrap();
        // The agent can reach the session directory and replace a name in it.
        symlink("../outside", session.join("work")).unwrap();
        remove(&session, &["upper", "work", "missing"]).unwrap();
        assert_eq!(test.left(), [Path::new("meta.json")]);
        assert!(!is_needed(&session, &["upper", "work"]));
    }

    #[test]
    fn closed_directories_and_special_files_are_removed() {
        let test = TestDirectory::new("closed");
        let upper = test.session().join("upper");
        fs::create_dir_all(upper.join("a/b/c")).unwrap();
        fs::write(upper.join("a/b/c/file"), "x").unwrap();
        nix::unistd::mkfifo(&upper.join("a/pipe"), Mode::S_IRWXU).unwrap();
        // The overlay's mark for a deleted file.
        nix::sys::stat::mknod(&upper.join("gone"), SFlag::S_IFCHR, Mode::empty(), 0).unwrap();
        for path in ["a/b/c/file", "a/b/c", "a/b", "a", ""] {
            close(&upper.join(path));
        }
        remove(&test.session(), &["upper"]).unwrap();
        assert!(test.left().is_empty());
    }

    #[test]
    fn trees_deeper_than_any_path_are_removed() {
        let test = TestDirectory::new("deep");
        let name = c_string(OsStr::new(&"d".repeat(200))).unwrap();
        let session = c_string(test.session().as_os_str()).unwrap();
        let mut directory = open_directory(AT_FDCWD, &session).unwrap();
        mkdirat(&directory, c"upper", Mode::S_IRWXU).unwrap();
        directory = open_directory(&directory, c"upper").unwrap();
        for _ in 0..3000 {
            mkdirat(&directory, name.as_c_str(), Mode::S_IRWXU).unwrap();
            directory = open_directory(&directory, &name).unwrap();
        }
        remove(&test.session(), &["upper"]).unwrap();
        assert!(test.left().is_empty());
    }

    #[test]
    fn an_interrupted_removal_is_continued() {
        let test = TestDirectory::new("continued");
        let session = test.session();
        fs::create_dir_all(session.join("trash/0/inner")).unwrap();
        fs::create_dir_all(session.join("trash/2")).unwrap();
        fs::create_dir_all(session.join("work/work")).unwrap();
        assert!(is_needed(&session, &["upper"]));
        remove(&session, &["upper", "work"]).unwrap();
        assert!(test.left().is_empty());
    }
}
