//! Access to entries below an open directory. No link is followed on the way to
//! an entry, no mount is crossed, and no path leads outside.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, Permissions};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, OpenHow, ResolveFlag, openat, openat2};
use nix::libc;
use nix::sys::stat::{FileStat, Mode, UtimensatFlags, fstat, fstatat, utimensat};
use nix::sys::time::TimeSpec;

use crate::journal::Seen;
use crate::remove;
use crate::session::Timestamp;

pub(crate) const OWNER: u32 = 0o700;

/// Opens the directory `path` below `base`. An empty path is `base` itself.
pub(crate) fn directory(base: &OwnedFd, path: &Path, flags: OFlag) -> nix::Result<OwnedFd> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let how = OpenHow::new()
        .flags(flags | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC)
        .resolve(
            ResolveFlag::RESOLVE_BENEATH
                | ResolveFlag::RESOLVE_NO_SYMLINKS
                | ResolveFlag::RESOLVE_NO_XDEV,
        );
    openat2(base, path, how)
}

/// The directory that holds `path`, and the name in it.
pub(crate) fn place(base: &OwnedFd, path: &Path) -> nix::Result<(OwnedFd, CString)> {
    let (parent, name) = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => (parent, name),
        _ => (Path::new(""), OsStr::new(".")),
    };
    let name = CString::new(name.as_bytes()).map_err(|_| Errno::EINVAL)?;
    Ok((directory(base, parent, OFlag::O_PATH)?, name))
}

pub(crate) fn stat_at(directory: &OwnedFd, name: &CStr) -> nix::Result<Option<FileStat>> {
    match fstatat(directory, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::ENOENT) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Nothing, if the entry or a directory above it does not exist.
pub(crate) fn stat(base: &OwnedFd, path: &Path) -> nix::Result<Option<FileStat>> {
    match place(base, path) {
        Ok((parent, name)) => stat_at(&parent, &name),
        Err(e) if is_gone(e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the error means that a directory above an entry is no longer there.
pub(crate) fn is_gone(error: Errno) -> bool {
    matches!(error, Errno::ENOENT | Errno::ENOTDIR | Errno::ELOOP)
}

pub(crate) fn is_directory(stat: &FileStat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

pub(crate) fn permissions(stat: &FileStat) -> u32 {
    stat.st_mode & 0o7777
}

pub(crate) fn modified(stat: &FileStat) -> Timestamp {
    Timestamp {
        seconds: stat.st_mtime,
        nanoseconds: stat.st_mtime_nsec,
    }
}

pub(crate) fn changed(stat: &FileStat) -> Timestamp {
    Timestamp {
        seconds: stat.st_ctime,
        nanoseconds: stat.st_ctime_nsec,
    }
}

/// Visits everything in the directory `top`, in a fixed order. Paths are
/// relative to `base`.
pub(crate) fn walk(
    base: &OwnedFd,
    top: &Path,
    visit: &mut dyn FnMut(&Path, &FileStat),
) -> nix::Result<()> {
    let mut next = vec![top.to_owned()];
    while let Some(path) = next.pop() {
        let handle = directory(base, &path, OFlag::O_RDONLY)?;
        let mut names = remove::names(&handle)?;
        names.sort();
        for name in names {
            let path = path.join(OsStr::from_bytes(name.to_bytes()));
            if let Some(stat) = stat_at(&handle, &name)? {
                visit(&path, &stat);
                if is_directory(&stat) {
                    next.push(path);
                }
            }
        }
    }
    Ok(())
}

/// Describes an entry with everything in it. `visit` sees each entry.
pub(crate) fn look(
    base: &OwnedFd,
    path: &Path,
    visit: &mut dyn FnMut(&Path, &FileStat),
) -> nix::Result<Option<Seen>> {
    let Some(top) = stat(base, path)? else {
        return Ok(None);
    };
    visit(path, &top);
    let mut checksum = Checksum::new();
    if is_directory(&top) {
        walk(base, path, &mut |entry, stat| {
            visit(entry, stat);
            let name = entry.strip_prefix(path).unwrap_or(entry);
            checksum.add(name.as_os_str().as_bytes());
            checksum.add(&[0]);
            checksum.add(&stat.st_ino.to_le_bytes());
            checksum.add(&stat.st_mode.to_le_bytes());
            checksum.add(&size(stat).to_le_bytes());
            checksum.add(&stat.st_mtime.to_le_bytes());
            checksum.add(&stat.st_mtime_nsec.to_le_bytes());
        })?;
    }
    Ok(Some(seen(&top, checksum.0)))
}

/// Like [`look`], without the contents of a directory.
pub(crate) fn look_shallow(base: &OwnedFd, path: &Path) -> nix::Result<Option<Seen>> {
    Ok(stat(base, path)?.map(|stat| seen(&stat, 0)))
}

fn seen(stat: &FileStat, tree: u64) -> Seen {
    Seen {
        inode: stat.st_ino,
        mode: stat.st_mode,
        size: size(stat),
        modified: modified(stat),
        changed: changed(stat),
        links: stat.st_nlink,
        tree,
    }
}

impl Seen {
    /// Whether this is still the same entry with the same content. Leaves out
    /// what keep itself changes: the change time, and a directory's access.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        let mode = |seen: &Self| {
            if seen.mode & libc::S_IFMT == libc::S_IFDIR {
                seen.mode | OWNER
            } else {
                seen.mode
            }
        };
        self.inode == other.inode
            && mode(self) == mode(other)
            && self.size == other.size
            && self.modified == other.modified
            && self.tree == other.tree
    }

    /// Like [`Self::is_same`], and also notices changes that keep the size and
    /// the modification time, where the change time can be relied on.
    pub(crate) fn is_untouched(&self, now: &Self) -> bool {
        let reliable = self.links == 1 && self.mode & libc::S_IFMT != libc::S_IFDIR;
        self.is_same(now) && (!reliable || self.changed == now.changed)
    }
}

fn size(stat: &FileStat) -> i64 {
    if is_directory(stat) { 0 } else { stat.st_size }
}

/// FNV-1a. The result is stored, so it must not depend on the Rust version.
struct Checksum(u64);

impl Checksum {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn add(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// Sets the mode of a file or directory, if it is still the one with this inode.
pub(crate) fn set_mode(base: &OwnedFd, path: &Path, inode: u64, mode: u32) -> nix::Result<()> {
    let (parent, name) = place(base, path)?;
    let flags = OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let handle = openat(&parent, name.as_c_str(), flags, Mode::empty())?;
    if fstat(&handle)?.st_ino == inode {
        set_handle_mode(&handle, mode)?;
    }
    Ok(())
}

pub(crate) fn set_handle_mode(handle: &OwnedFd, mode: u32) -> nix::Result<()> {
    // The kernel resolves this to the open entry, whatever its name.
    let path = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    fs::set_permissions(path, Permissions::from_mode(mode))
        .map_err(|e| Errno::from_raw(e.raw_os_error().unwrap_or(0)))
}

pub(crate) fn set_modified(base: &OwnedFd, path: &Path, time: Timestamp) -> nix::Result<()> {
    let (parent, name) = place(base, path)?;
    utimensat(
        &parent,
        name.as_c_str(),
        &TimeSpec::UTIME_OMIT,
        &TimeSpec::new(time.seconds, time.nanoseconds),
        UtimensatFlags::NoFollowSymlink,
    )
}
