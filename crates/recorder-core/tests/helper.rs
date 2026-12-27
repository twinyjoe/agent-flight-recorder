//! Records real commands with the installed helper. Skipped, with a message, if
//! it is not installed or out of date.
#![allow(clippy::panic, clippy::unwrap_used, unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use nix::sched::{CloneFlags, unshare};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use recorder_common::message::{Event, Exec, Kind, Lost, Message};
use recorder_core::Error;
use recorder_core::helper::{Helper, INSTALLED};

/// Starts the helper, or says why the test cannot run. In CI, a missing helper
/// is a failure.
fn helper() -> Option<Helper> {
    match Helper::start(Path::new(INSTALLED)) {
        Ok(helper) => Some(helper),
        Err(
            error @ (Error::HelperMissing(_) | Error::HelperOutdated | Error::HelperUnprivileged),
        ) if std::env::var_os("RECORDER_REQUIRE_HELPER").is_none() => {
            // Unlike `eprintln`, this is also shown for a test that passes.
            let name = std::thread::current().name().unwrap_or_default().to_owned();
            let _ = writeln!(io::stderr(), "SKIPPED {name}: {error}");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

struct Recording {
    root: u32,
    status: ExitStatus,
    events: Vec<Event>,
}

impl Recording {
    fn execs(&self) -> impl Iterator<Item = (u32, &Exec)> {
        self.events.iter().filter_map(|event| match &event.kind {
            Kind::Exec(exec) => Some((event.pid, exec)),
            _ => None,
        })
    }

    /// The one command that has this argument right after its name.
    fn command(&self, mark: &str) -> (u32, &Exec) {
        let is_it = |exec: &Exec| exec.args.get(1).is_some_and(|arg| arg == mark.as_bytes());
        let found: Vec<_> = self.execs().filter(|(_, exec)| is_it(exec)).collect();
        assert_eq!(found.len(), 1, "{mark}: {found:?}");
        found[0]
    }

    /// Who created each process.
    fn parents(&self) -> BTreeMap<u32, u32> {
        let events = self.events.iter();
        events
            .filter_map(|event| match event.kind {
                Kind::Fork { parent } => Some((event.pid, parent)),
                _ => None,
            })
            .collect()
    }

    /// The wait status of a process.
    fn exit(&self, pid: u32) -> i32 {
        let events = self.events.iter();
        let statuses: Vec<i32> = events
            .filter_map(|event| match event.kind {
                Kind::Exit { status } if event.pid == pid => Some(status),
                _ => None,
            })
            .collect();
        assert_eq!(statuses.len(), 1);
        statuses[0]
    }
}

/// Records a command until its whole process tree has ended.
fn record(helper: &Helper, command: &mut Command, new_namespace: bool) -> Recording {
    let ticket = helper.ticket();
    // SAFETY: both only make system calls.
    unsafe {
        command.pre_exec(move || {
            if new_namespace {
                unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS)?;
            }
            Ok(ticket.request()?)
        });
    }
    let mut child = command.stdout(Stdio::null()).spawn().unwrap();
    let root = child.id();
    let mut alive = BTreeSet::from([root]);
    let mut events = Vec::new();
    loop {
        match helper.receive().unwrap() {
            Some(Message::Event(event)) => {
                match event.kind {
                    Kind::Fork { parent } => {
                        assert!(alive.contains(&parent) && alive.insert(event.pid));
                    }
                    Kind::Exec(_) => assert!(alive.contains(&event.pid)),
                    Kind::Exit { .. } => assert!(alive.remove(&event.pid)),
                }
                events.push(event);
                if alive.is_empty() {
                    helper.stop().unwrap();
                }
            }
            Some(Message::End(lost)) => {
                assert_eq!(lost, Lost::default());
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(helper.receive().unwrap().is_none());
    Recording {
        root,
        status: child.wait().unwrap(),
        events,
    }
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script, "sh"]);
    command
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("helper-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn script(&self, name: impl AsRef<Path>, content: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A script whose full path has exactly this length.
    fn script_with_length(&self, length: usize) -> PathBuf {
        let mut path = self.0.as_os_str().as_bytes().to_vec();
        while length - path.len() > 201 {
            path.push(b'/');
            path.extend([b'd'; 100]);
        }
        path.push(b'/');
        path.resize(length, b'f');
        self.script(OsString::from_vec(path), "#!/bin/sh\n")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn arguments_folders_and_results_are_exact() {
    let Some(helper) = helper() else { return };
    let folder = Folder::new("exact");
    let deep = folder.0.join("a b/ünï").join("d/".repeat(20));
    fs::create_dir_all(&deep).unwrap();
    let script = folder.script("script.sh", "#!/bin/sh\nexit 3\n");
    let mut outside = shell("for i in $(seq 200); do /bin/true outside; done")
        .spawn()
        .unwrap();
    let mut command = shell(
        r#"/bin/true words "two words" "" "$3"
        cd "$1" && /bin/true deep
        cd / && /bin/true root
        cd /proc/self && /bin/true other-mount
        "$2" script
        /bin/sh -c 'kill -9 $$' killed
        exit 5"#,
    );
    command
        .arg(&deep)
        .arg(&script)
        .arg(OsStr::from_bytes(b"\xff\n"))
        .current_dir(&folder.0);
    let recording = record(&helper, &mut command, false);
    outside.wait().unwrap();

    assert_eq!(recording.status.code(), Some(5));
    assert_eq!(recording.exit(recording.root), 5 << 8);
    let (_, words) = recording.command("words");
    let args: [&[u8]; 5] = [b"/bin/true", b"words", b"two words", b"", b"\xff\n"];
    assert_eq!(words.args, args);
    assert_eq!(words.file, b"/bin/true");
    let cwd = |mark| recording.command(mark).1.cwd.clone();
    assert_eq!(cwd("words"), folder.0.as_os_str().as_bytes());
    let deep = fs::canonicalize(&deep).unwrap();
    assert_eq!(cwd("deep"), deep.as_os_str().as_bytes());
    assert_eq!(cwd("root"), b"/");
    let own = format!("/proc/{}", recording.root);
    assert_eq!(cwd("other-mount"), own.as_bytes());

    let is_script = |exec: &Exec| exec.file == script.as_os_str().as_bytes();
    let (pid, run) = recording.execs().find(|(_, exec)| is_script(exec)).unwrap();
    // The kernel starts the interpreter with the script as its argument.
    assert_eq!(run.args.last().unwrap(), b"script");
    assert_eq!(recording.exit(pid), 3 << 8);
    let (killed, _) = recording
        .execs()
        .find(|(_, exec)| exec.args.last().unwrap() == b"killed")
        .unwrap();
    assert_eq!(recording.exit(killed), 9);
    for (_, exec) in recording.execs() {
        assert!(!exec.args.contains(&b"outside".to_vec()));
        assert!(!(exec.file_cut || exec.args_cut || exec.args_unreadable || exec.cwd_cut));
    }
}

#[test]
fn every_command_has_a_known_origin() {
    let Some(helper) = helper() else { return };
    let recording = record(
        &helper,
        &mut shell(
            r#"(/bin/true subshell; :)
            sh -c 'exec /bin/true replaced'
            setsid sh -c 'sleep 0.3; /bin/true detached; :' &
            python3 -I -c 'import os, subprocess, threading
t = threading.Thread(target=subprocess.run, args=(["/bin/true", "from-thread"],))
t.start(); t.join()
threading.Thread(target=os.execv, args=("/bin/true", ["true", "thread-replaced"])).start()
threading.Event().wait()'
            :"#,
        ),
        false,
    );
    let parents = recording.parents();
    for mark in [
        "subshell",
        "replaced",
        "detached",
        "from-thread",
        "thread-replaced",
    ] {
        let (mut pid, _) = recording.command(mark);
        assert_eq!(recording.exit(pid), 0, "{mark}");
        let mut steps = 0;
        while pid != recording.root {
            pid = parents[&pid];
            steps += 1;
        }
        assert!((1..=3).contains(&steps), "{mark}: {steps}");
    }
    // The process of the subshell itself runs no program.
    let (subshell, _) = recording.command("subshell");
    let between = parents[&subshell];
    assert_ne!(between, recording.root);
    assert!(recording.execs().all(|(pid, _)| pid != between));
    // One process, two programs.
    let (replaced, _) = recording.command("replaced");
    let programs = recording.execs().filter(|(pid, _)| *pid == replaced);
    assert_eq!(programs.count(), 2);
}

#[test]
fn what_is_too_long_is_cut_and_marked() {
    let Some(helper) = helper() else { return };
    let folder = Folder::new("long");
    let fits = folder.script_with_length(511);
    let cut = folder.script_with_length(512);
    let mut command = shell(
        r#""$1" fits; "$2" cut; /bin/true "$3"
        for i in $(seq 70); do mkdir d; cd d; done; /bin/true below"#,
    );
    command.arg(&fits).arg(&cut).arg("x".repeat(40_000));
    let recording = record(&helper, command.current_dir(&folder.0), false);
    let scripts: Vec<_> = recording
        .execs()
        .map(|(_, exec)| exec)
        .filter(|exec| exec.file.ends_with(b"fff"))
        .collect();
    assert_eq!(scripts.len(), 2);
    assert_eq!(scripts[0].file, fits.as_os_str().as_bytes());
    assert!(!scripts[0].file_cut);
    assert_eq!(scripts[1].file, cut.as_os_str().as_bytes()[..511]);
    assert!(scripts[1].file_cut);
    // The shell got the long argument too.
    let long = recording.execs().filter(|(_, exec)| exec.args_cut);
    assert_eq!(long.count(), 2);
    let (_, below) = recording.command("below");
    assert!(below.cwd_cut && below.cwd.ends_with(b"/d/d/d"));
}

#[test]
fn a_new_namespace_changes_nothing() {
    let Some(helper) = helper() else { return };
    let folder = Folder::new("namespace");
    let mut command = shell("/bin/true inside; :");
    let recording = record(&helper, command.current_dir(&folder.0), true);
    let (_, inside) = recording.command("inside");
    assert_eq!(inside.cwd, folder.0.as_os_str().as_bytes());
}

#[test]
fn many_short_commands_are_all_there() {
    let Some(helper) = helper() else { return };
    let mut command = shell("seq 4000 | xargs -P 16 -n 1 /bin/true");
    let recording = record(&helper, &mut command, false);
    let numbers: Vec<u32> = recording
        .execs()
        .filter(|(_, exec)| exec.file == b"/bin/true")
        .map(|(_, exec)| String::from_utf8_lossy(&exec.args[1]).parse().unwrap())
        .collect();
    assert_eq!(numbers.len(), 4000);
    assert_eq!(BTreeSet::from_iter(numbers), (1..=4000).collect());
}

#[test]
fn the_helper_keeps_no_privileges_and_the_agent_no_socket() {
    let Some(helper) = helper() else { return };
    let status = fs::read_to_string(format!("/proc/{}/status", helper.id())).unwrap();
    for set in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
        let empty = format!("{set}:\t{:016x}\n", 0);
        assert!(status.contains(&empty), "{status}");
    }
    let mut command = shell("for fd in /proc/self/fd/*; do test -S $fd && exit 1; done; exit 0");
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let recording = record(&helper, &mut command, false);
    assert_eq!(recording.status.code(), Some(0));
}

#[test]
fn a_helper_that_dies_is_noticed() {
    let Some(helper) = helper() else { return };
    let pid = Pid::from_raw(helper.id().cast_signed());
    kill(pid, Signal::SIGKILL).unwrap();
    assert!(helper.receive().unwrap().is_none());
    // A process that relies on it must not start unrecorded.
    assert!(helper.ticket().request().is_err());
}

#[test]
fn the_helper_ends_with_its_caller() {
    let Some(helper) = helper() else { return };
    let ticket = helper.ticket();
    let mut command = Command::new("sleep");
    // SAFETY: only makes system calls.
    unsafe { command.arg("30").pre_exec(move || Ok(ticket.request()?)) };
    let mut agent = command.spawn().unwrap();
    // Waits for the helper, so this test hangs if the helper goes on.
    drop(helper);
    agent.kill().unwrap();
    agent.wait().unwrap();
}
