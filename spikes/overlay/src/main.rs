//! Throwaway M0 spike: run a command with overlayfs mounted over a directory,
//! in a new user and mount namespace, without root.
//!
//! Usage: overlay-spike <dir> <state-dir> <command> [args...]
//!
//! Changes land in `<state-dir>/upper`. Only directories inside the system temp
//! directory are accepted, so the spike cannot be used on a real project.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::unistd::{Gid, Uid, chdir};

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("overlay-spike: {message}");
            ExitCode::from(125)
        }
    }
}

fn run() -> Result<u8, String> {
    let mut args = env::args_os().skip(1);
    let (Some(dir), Some(state), Some(program)) = (args.next(), args.next(), args.next()) else {
        return Err("usage: overlay-spike <dir> <state-dir> <command> [args...]".into());
    };

    let project = canonical(Path::new(&dir))?;
    let temp = canonical(&env::temp_dir())?;
    if project == temp || !project.starts_with(&temp) {
        return Err(format!(
            "{} is not inside {}; this spike only runs on temporary directories",
            project.display(),
            temp.display()
        ));
    }

    fs::create_dir_all(&state).map_err(|e| format!("create state directory: {e}"))?;
    let state = canonical(Path::new(&state))?;
    if state.starts_with(&project) || project.starts_with(&state) {
        return Err("the state directory and the project must not contain each other".into());
    }
    let upper = state.join("upper");
    let work = state.join("work");
    for path in [&upper, &work] {
        fs::create_dir(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    }
    let options = overlay_options(&project, &upper, &work)?;

    // Ctrl-C belongs to the command. This process must outlive it.
    let interactive = [Signal::SIGINT, Signal::SIGQUIT];
    for sig in interactive {
        // SAFETY: SIG_IGN installs no handler function.
        unsafe { signal(sig, SigHandler::SigIgn) }.map_err(|e| format!("ignore {sig}: {e}"))?;
    }

    let mut command = Command::new(&program);
    command.args(args);
    // SAFETY: this process has one thread, so the forked child may allocate and
    // do ordinary I/O before exec.
    unsafe {
        command.pre_exec(move || {
            for sig in interactive {
                step("reset signal", signal(sig, SigHandler::SigDfl))?;
            }
            enter_overlay(&project, &options)
        });
    }
    let status = command
        .status()
        .map_err(|e| format!("start {}: {e}", program.display()))?;

    // Shell convention: 128 + signal number.
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    Ok(u8::try_from(code).unwrap_or(1))
}

/// Runs in the child, between fork and exec.
fn enter_overlay(project: &Path, options: &OsString) -> io::Result<()> {
    let (uid, gid) = (Uid::current(), Gid::current());
    step(
        "create user and mount namespace",
        unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS),
    )?;

    // Map the user to their own ID, not to root: the command should not think it
    // is root, and exec then drops the namespace capabilities used for mounting.
    step("deny setgroups", fs::write("/proc/self/setgroups", "deny"))?;
    let uid_map = format!("{uid} {uid} 1");
    step("map user", fs::write("/proc/self/uid_map", uid_map))?;
    let gid_map = format!("{gid} {gid} 1");
    step("map group", fs::write("/proc/self/gid_map", gid_map))?;

    let none: Option<&str> = None;
    step(
        "make mounts private",
        mount(none, "/", none, MsFlags::MS_REC | MsFlags::MS_PRIVATE, none),
    )?;
    step(
        "mount overlay",
        mount(
            Some("overlay"),
            project,
            Some("overlay"),
            MsFlags::empty(),
            Some(options.as_os_str()),
        ),
    )?;
    // Resolve the path again: the old working directory is under the mount.
    step("enter project", chdir(project))
}

fn overlay_options(project: &Path, upper: &Path, work: &Path) -> Result<OsString, String> {
    let mut options = b"userxattr".to_vec();
    for (key, path) in [
        ("lowerdir", project),
        ("upperdir", upper),
        ("workdir", work),
    ] {
        let bytes = path.as_os_str().as_bytes();
        // These separate options and layers. The real tool must support them.
        if bytes.iter().any(|b| matches!(b, b',' | b':' | b'\\')) {
            return Err(format!(
                "{}: the spike does not support ',', ':' or '\\' in paths",
                path.display()
            ));
        }
        options.extend_from_slice(format!(",{key}=").as_bytes());
        options.extend_from_slice(bytes);
    }
    Ok(OsString::from_vec(options))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Names the failing step, because only the error number reaches the parent.
fn step<T, E: Into<io::Error>>(name: &str, result: Result<T, E>) -> io::Result<T> {
    result.map_err(|e| {
        let error = e.into();
        eprintln!("overlay-spike: {name}: {error}");
        error
    })
}
