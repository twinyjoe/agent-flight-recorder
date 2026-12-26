//! Mounts overlayfs over the project, visible only to the agent.

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use nix::errno::Errno;
use nix::fcntl::{OFlag, open};
use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};
use nix::sys::stat::Mode;
use nix::unistd::{AccessFlags, access, chdir, getgid, getuid, write};

use crate::{Error, Result};

/// `mount` silently cuts its options off after one memory page.
const OPTIONS_MAX: usize = 4095;

/// The steps of [`Overlay::enter`]. The child process reports a failure as one
/// of these numbers, because only an error number survives a failed start.
const STEPS: [&str; 6] = [
    "create a user and mount namespace",
    "map your user into the namespace",
    "separate the namespace's mounts",
    "mount the overlay",
    "enter the project directory",
    "write to the overlay",
];

/// Everything needed to enter the overlay, prepared in advance: a process that
/// was just forked must not allocate memory.
pub(crate) struct Overlay {
    name: CString,
    project: CString,
    options: CString,
    uid_map: String,
    gid_map: String,
}

impl Overlay {
    pub(crate) fn new(id: &str, project: &Path, upper: &Path, work: &Path) -> Result<Self> {
        let options = options(project, upper, work);
        if options.len() > OPTIONS_MAX {
            return Err(Error::PathsTooLong);
        }
        // Map the user to their own ID, not to root. The agent then sees the
        // usual user, and starting it drops the capabilities used for mounting.
        let (uid, gid) = (getuid(), getgid());
        Ok(Self {
            name: c_string(format!("recorder-{id}").as_bytes())?,
            project: c_string(project.as_os_str().as_bytes())?,
            options: c_string(&options)?,
            uid_map: format!("{uid} {uid} 1"),
            gid_map: format!("{gid} {gid} 1"),
        })
    }

    /// Moves the calling process into a new namespace with the overlay mounted.
    /// Runs between fork and exec, so it only makes system calls.
    pub(crate) fn enter(&self) -> std::result::Result<(), (u8, Errno)> {
        let at = |step: u8| move |error: Errno| (step, error);

        unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS).map_err(at(0))?;

        write_file(c"/proc/self/setgroups", b"deny").map_err(at(1))?;
        write_file(c"/proc/self/uid_map", self.uid_map.as_bytes()).map_err(at(1))?;
        write_file(c"/proc/self/gid_map", self.gid_map.as_bytes()).map_err(at(1))?;

        // Mounts made outside stay visible inside, but never the reverse.
        let none: Option<&std::ffi::CStr> = None;
        let slave = MsFlags::MS_REC | MsFlags::MS_SLAVE;
        mount(none, c"/", none, slave, none).map_err(at(2))?;

        mount(
            Some(self.name.as_c_str()),
            self.project.as_c_str(),
            Some(c"overlay"),
            MsFlags::empty(),
            Some(self.options.as_c_str()),
        )
        .map_err(at(3))?;

        // The old working directory is hidden under the mount.
        chdir(self.project.as_c_str()).map_err(at(4))?;
        // An overlay that cannot use its upper directory mounts read-only.
        access(c".", AccessFlags::W_OK).map_err(at(5))
    }
}

pub(crate) fn error(step: u8, errno: Errno) -> Error {
    let setting = |path: &str| std::fs::read_to_string(path).ok();
    Error::Overlay {
        step: STEPS
            .get(usize::from(step))
            .copied()
            .unwrap_or("prepare the overlay"),
        hint: hint(setting),
        source: errno.into(),
    }
}

/// Explains the usual reasons why a system refuses unprivileged namespaces.
fn hint(setting: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let is = |path, value| setting(path).is_some_and(|text| text.trim() == value);
    if is(
        "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
        "1",
    ) {
        Some("AppArmor blocks this for programs without a profile, and recorder has none yet")
    } else if is("/proc/sys/user/max_user_namespaces", "0")
        || is("/proc/sys/kernel/unprivileged_userns_clone", "0")
    {
        Some("this system does not allow user namespaces")
    } else {
        None
    }
}

fn options(project: &Path, upper: &Path, work: &Path) -> Vec<u8> {
    let mut options = b"userxattr".to_vec();
    for (key, path) in [
        ("lowerdir", project),
        ("upperdir", upper),
        ("workdir", work),
    ] {
        options.extend_from_slice(format!(",{key}=").as_bytes());
        options.extend(escaped(path.as_os_str()));
    }
    options
}

/// A comma separates options, and a colon separates lower directories.
fn escaped(path: &OsStr) -> impl Iterator<Item = u8> {
    path.as_bytes().iter().flat_map(|byte| {
        let escape = matches!(byte, b',' | b':' | b'\\').then_some(b'\\');
        escape.into_iter().chain([*byte])
    })
}

fn c_string(bytes: &[u8]) -> Result<CString> {
    // A path from the kernel cannot contain NUL.
    CString::new(bytes).map_err(|e| Error::Overlay {
        step: "prepare the overlay",
        hint: None,
        source: e.into(),
    })
}

fn write_file(path: &std::ffi::CStr, data: &[u8]) -> nix::Result<()> {
    let file = open(path, OFlag::O_WRONLY | OFlag::O_CLOEXEC, Mode::empty())?;
    write(&file, data).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_in_paths_are_escaped() {
        let options = options(Path::new("/a,b:c"), Path::new("/u\\p"), Path::new("/w x"));
        let expected = r"userxattr,lowerdir=/a\,b\:c,upperdir=/u\\p,workdir=/w x";
        assert_eq!(String::from_utf8(options).unwrap(), expected);
    }

    #[test]
    fn options_that_the_kernel_would_cut_off_are_refused() {
        let long = format!("/{}", "x".repeat(2100));
        let result = Overlay::new("7f3a", Path::new(&long), Path::new(&long), Path::new("/w"));
        assert!(matches!(result, Err(Error::PathsTooLong)));
    }

    #[test]
    fn known_restrictions_are_explained() {
        let with = |name: &'static str, value: &'static str| {
            hint(move |path| path.ends_with(name).then(|| format!("{value}\n")))
        };
        let apparmor = "apparmor_restrict_unprivileged_userns";
        assert!(with(apparmor, "1").unwrap().contains("AppArmor"));
        assert!(with("max_user_namespaces", "0").is_some());
        assert_eq!(with(apparmor, "0"), None);
        assert_eq!(with("max_user_namespaces", "30853"), None);
    }
}
