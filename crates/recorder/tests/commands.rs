//! Whole sessions with the installed helper. Skipped, with a message, if it is
//! not installed or out of date.
#![allow(clippy::panic, clippy::unwrap_used)]

mod common;

use std::fs;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use common::{Sandbox, Terminal, text};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use recorder_core::helper::{Helper, INSTALLED};
use recorder_core::session::State;

const INCOMPLETE: &str = "ended too early";

/// A sandbox, if the helper can be used. In CI, it has to be.
fn sandbox(name: &str) -> Option<Sandbox> {
    match Helper::start(Path::new(INSTALLED)) {
        Ok(_) => Some(Sandbox::new(name)),
        Err(error) if std::env::var_os("RECORDER_REQUIRE_HELPER").is_none() => {
            // Unlike `eprintln`, this is also shown for a test that passes.
            let _ = writeln!(io::stderr(), "SKIPPED {name}: {error}");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

fn agent(sandbox: &Sandbox, script: &str) -> Command {
    let mut command = sandbox.recorder_with_commands(&["run", "sh", "-c", script]);
    command.stderr(Stdio::piped());
    command
}

fn wait_for_file(sandbox: &Sandbox, name: &str) {
    for _ in 0..400 {
        if !sandbox.sessions().is_empty() && sandbox.upper().join(name).exists() {
            return;
        }
        sleep(Duration::from_millis(25));
    }
    panic!("the agent did not create {name}");
}

fn process(child: &std::process::Child) -> Pid {
    Pid::from_raw(child.id().cast_signed())
}

#[test]
fn a_recorded_session_ends_like_any_other() {
    let Some(sandbox) = sandbox("recorded") else {
        return;
    };
    let script = "echo new > new.txt; (sleep 0.2; echo x > late.txt) & exit 7";
    let output = agent(&sandbox, script).output().unwrap();
    let messages = text(&output.stderr);
    assert_eq!(output.status.code(), Some(7), "{messages}");
    assert!(messages.contains("Commands are recorded"), "{messages}");
    assert!(!messages.contains("warning"), "{messages}");
    assert!(sandbox.upper().join("new.txt").exists());
    assert!(sandbox.upper().join("late.txt").exists());
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

#[test]
fn a_command_that_cannot_start_leaves_nothing_behind() {
    let Some(sandbox) = sandbox("no-command") else {
        return;
    };
    let output = sandbox
        .recorder_with_commands(&["run", "/nonexistent/program"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127));
    assert!(sandbox.sessions().is_empty());
}

#[test]
fn ctrl_c_stops_leftover_processes_but_not_the_helper() {
    let Some(sandbox) = sandbox("leftover") else {
        return;
    };
    let script = "setsid sleep 1000 & touch ready; exit 0";
    let mut terminal = Terminal::open(sandbox.recorder_with_commands(&["run", "sh", "-c", script]));
    terminal.wait_for("1 of its processes are still running");
    kill(process(&terminal.child), Signal::SIGINT).unwrap();
    terminal.wait_for("stopping the remaining processes");
    terminal.answer("\n");
    assert_eq!(terminal.exit_code(), Some(0));
    assert!(!terminal.finish().contains(INCOMPLETE));
}

#[test]
fn keys_for_the_agent_do_not_reach_the_helper() {
    let Some(sandbox) = sandbox("keys") else {
        return;
    };
    let script = "trap 'exit 9' INT; touch ready; while :; do sleep 0.05; done";
    let child = agent(&sandbox, script).process_group(0).spawn().unwrap();
    wait_for_file(&sandbox, "ready");
    let group = process(&child);
    // The terminal sends both keys to the whole group.
    killpg(group, Signal::SIGTSTP).unwrap();
    sleep(Duration::from_millis(200));
    killpg(group, Signal::SIGCONT).unwrap();
    sleep(Duration::from_millis(100));
    killpg(group, Signal::SIGINT).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(9));
    assert!(!text(&output.stderr).contains(INCOMPLETE));
}

#[test]
fn an_agent_that_stops_the_helper_is_reported_and_loses_no_files() {
    let Some(sandbox) = sandbox("stopped-helper") else {
        return;
    };
    for script in [
        "pkill -KILL -P $PPID recorder-bpf; sleep 0.2; echo new > new.txt; exit 3",
        // The process that is left then has to be noticed without the helper.
        "pkill -KILL -P $PPID recorder-bpf; (sleep 0.3; echo x > new.txt) & exit 3",
    ] {
        let output = agent(&sandbox, script).output().unwrap();
        let messages = text(&output.stderr);
        assert_eq!(output.status.code(), Some(3), "{messages}");
        assert!(messages.contains(INCOMPLETE), "{messages}");
        assert!(sandbox.upper().join("new.txt").exists());
    }
}

#[test]
fn the_helper_ends_with_a_killed_recorder() {
    let Some(sandbox) = sandbox("killed-recorder") else {
        return;
    };
    let script = "pgrep -P $PPID recorder-bpf > helper; touch ready; exec sleep 3";
    let mut child = agent(&sandbox, script).spawn().unwrap();
    wait_for_file(&sandbox, "ready");
    let helper = fs::read_to_string(sandbox.upper().join("helper")).unwrap();
    let helper = Path::new("/proc").join(helper.trim());
    assert!(helper.exists());
    child.kill().unwrap();
    child.wait().unwrap();
    let ended = (0..100).any(|_| {
        sleep(Duration::from_millis(20));
        !helper.exists()
    });
    assert!(ended);
}
