//! `recorder run` with scripted fake agents, only in temporary directories.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{Sandbox, snapshot, text};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use recorder_core::session::State;

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out: {what}"
        );
        sleep(Duration::from_millis(10));
    }
}

fn pid(child: &Child) -> Pid {
    Pid::from_raw(child.id().cast_signed())
}

#[test]
fn changes_are_captured_and_the_project_is_untouched() {
    let sandbox = Sandbox::new("captured");
    let before = snapshot(&sandbox.project);
    let output = sandbox.run("echo more >> old.txt; echo new > new.txt; cat old.txt; exit 7");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(text(&output.stdout), "old\nmore\n");
    assert_eq!(before, snapshot(&sandbox.project));
    assert_eq!(
        fs::read(sandbox.upper().join("old.txt")).unwrap(),
        b"old\nmore\n"
    );
    assert_eq!(fs::read(sandbox.upper().join("new.txt")).unwrap(), b"new\n");

    let sessions = sandbox.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        (sessions[0].state, sessions[0].exit_code),
        (State::Pending, Some(7))
    );
    assert!(sessions[0].ended_at.unwrap() >= sessions[0].started_at);
    let messages = text(&output.stderr);
    let id = &sessions[0].id;
    let start = format!("recorder: recording session {id} in ~/code/shop. Your files change only");
    assert!(messages.starts_with(&start), "{messages}");
    let end = format!("Your files have not changed.\nSession {id} is pending.");
    assert!(messages.contains(&end), "{messages}");
    let list = format!("session {id} has ended. 2 files changed:\n  A new.txt\n  M old.txt\n");
    assert!(messages.contains(&list), "{messages}");
}

#[test]
fn the_agent_sees_its_usual_surroundings() {
    let sandbox = Sandbox::new("surroundings");
    fs::set_permissions(&sandbox.project, fs::Permissions::from_mode(0o751)).unwrap();
    let script = "id -u; id -g; pwd; stat -c %a .; umask; grep SigIgn /proc/self/status";
    let output = sandbox.run(script);
    let plain = std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(&sandbox.project)
        .output()
        .unwrap();
    assert_eq!(text(&output.stdout), text(&plain.stdout));
}

#[test]
fn arguments_that_look_like_options_reach_the_agent() {
    let sandbox = Sandbox::new("options");
    let args = ["run", "printf", "%s|", "--help", "-V", "--", "a b", ""];
    let output = sandbox.recorder(&args).output().unwrap();
    assert_eq!(text(&output.stdout), "--help|-V|--|a b||");
}

#[test]
fn unusual_project_paths_work() {
    let sandbox = Sandbox::with_project("unusual", "a,b:c\\d \n\"é/p");
    let output = sandbox.run("echo new > new.txt");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(fs::read(sandbox.upper().join("new.txt")).unwrap(), b"new\n");
    assert!(!sandbox.project.join("new.txt").exists());
}

#[test]
fn a_project_reached_through_a_link_is_the_same_project() {
    let sandbox = Sandbox::new("linked");
    let link = sandbox.root.join("link");
    symlink(&sandbox.project, &link).unwrap();
    let mut command = sandbox.recorder(&["run", "sh", "-c", "echo new > new.txt"]);
    assert!(command.current_dir(&link).status().unwrap().success());
    assert!(!sandbox.project.join("new.txt").exists());
    assert_eq!(sandbox.sessions()[0].project.0, sandbox.project.as_os_str());
}

#[test]
fn death_by_signal_is_reported_like_a_shell_does() {
    let sandbox = Sandbox::new("signal");
    assert_eq!(
        sandbox.run("echo new > new.txt; kill -9 $$").status.code(),
        Some(137)
    );
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
    assert!(sandbox.upper().join("new.txt").exists());
}

#[test]
fn an_agent_that_cannot_start_leaves_no_session() {
    let sandbox = Sandbox::new("missing");
    fs::write(sandbox.project.join("plain"), "").unwrap();
    for (program, code) in [("no-such-program", 127), ("./plain", 126)] {
        let output = sandbox.recorder(&["run", program]).output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        let messages = text(&output.stderr);
        assert!(
            messages.contains(&format!("could not start {program}: ")),
            "{messages}"
        );
        assert!(sandbox.sessions().is_empty());
        assert_eq!(fs::read_dir(sandbox.store().path()).unwrap().count(), 0);
    }
}

#[test]
fn unsafe_places_are_refused() {
    let sandbox = Sandbox::new("refused");
    let read_only = sandbox.root.join("read-only");
    fs::create_dir(&read_only).unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
    let inside = sandbox.store().path().join("inside");
    fs::create_dir(&inside).unwrap();
    for (place, reason) in [
        (Path::new("/"), "root of the file system"),
        (&sandbox.root, "contains the recorder's own data"),
        (&inside, "recorder's own data"),
        (&read_only, "cannot write"),
    ] {
        let mut command = sandbox.recorder(&["run", "touch", "started"]);
        let output = command.current_dir(place).output().unwrap();
        let messages = text(&output.stderr);
        assert_eq!(output.status.code(), Some(125), "{messages}");
        assert!(messages.contains(reason), "{messages}");
        assert!(!place.join("started").exists());
    }
    assert!(sandbox.sessions().is_empty());
}

#[test]
fn the_user_is_warned_about_limits() {
    let sandbox = Sandbox::new("warned");
    let warnings = || {
        let output = sandbox.run("echo x > new");
        let messages = text(&output.stderr).to_owned();
        messages
            .lines()
            .filter(|l| l.contains("warning"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    fs::create_dir(sandbox.project.join(".git")).unwrap();
    assert!(warnings().is_empty());
    let again = warnings();
    assert_eq!(again.len(), 1);
    assert!(again[0].contains("still pending"), "{again:?}");

    // A worktree or submodule, and a project below the top of a repository.
    fs::remove_dir(sandbox.project.join(".git")).unwrap();
    let elsewhere = sandbox.root.join("home/repository");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(sandbox.project.join(".git"), "gitdir: ../../repository\n").unwrap();
    assert!(warnings()[0].contains(&format!("Git data is in {}", elsewhere.display())));
    fs::remove_file(sandbox.project.join(".git")).unwrap();
    let above = sandbox.project.parent().unwrap().join(".git");
    fs::create_dir(&above).unwrap();
    assert!(warnings()[0].contains(&format!("Git data is in {}", above.display())));
}

#[test]
fn detached_processes_are_waited_for() {
    let sandbox = Sandbox::new("detached");
    let script = "setsid sh -c 'sleep 1.5; echo late > late.txt' > /dev/null 2>&1 & exit 3";
    let output = sandbox.run(script);
    assert_eq!(output.status.code(), Some(3));
    assert!(sandbox.upper().join("late.txt").exists());
    let messages = text(&output.stderr);
    assert!(
        messages.contains("2 of its processes are still running"),
        "{messages}"
    );
}

#[test]
fn ctrl_c_stops_processes_that_were_left_behind() {
    let sandbox = Sandbox::new("stopped");
    // One of them ignores the polite request.
    let script = "setsid sh -c 'trap \"\" TERM; touch ready; while :; do sleep 0.1; done' & \
                  setsid sleep 1000 & exit 0";
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", script])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The message comes after a second. An earlier Ctrl-C must not be needed.
    wait_until("the agent starts", || {
        !sandbox.sessions().is_empty() && sandbox.upper().join("ready").exists()
    });
    sleep(Duration::from_millis(1500));
    assert!(child.try_wait().unwrap().is_none());
    kill(pid(&child), Signal::SIGINT).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output.stderr).contains("stopping the remaining processes"));
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

#[test]
fn ctrl_c_belongs_to_the_agent_while_it_runs() {
    let sandbox = Sandbox::new("ctrl-c");
    let script = "trap 'echo caught > caught.txt; exit 9' INT; touch ready; \
                  while :; do sleep 0.05; done";
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", script])
        .process_group(0)
        .spawn()
        .unwrap();
    wait_until("the agent starts", || {
        !sandbox.sessions().is_empty() && sandbox.upper().join("ready").exists()
    });
    // The terminal sends Ctrl-C to the whole group.
    killpg(pid(&child), Signal::SIGINT).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(9));
    assert!(sandbox.upper().join("caught.txt").exists());
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

/// Waits until the recorder itself is stopped, as the user's shell would.
fn wait_until_stopped(recorder: &Child) {
    let stat = format!("/proc/{}/stat", recorder.id());
    wait_until("the recorder stops", || {
        fs::read_to_string(&stat).unwrap().contains(") T ")
    });
}

#[test]
fn ctrl_z_and_resume_work_repeatedly() {
    let sandbox = Sandbox::new("ctrl-z");
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", "touch ready; read line; exit 4"])
        .process_group(0)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the agent starts", || {
        !sandbox.sessions().is_empty() && sandbox.upper().join("ready").exists()
    });
    for _ in 0..10 {
        killpg(pid(&child), Signal::SIGTSTP).unwrap();
        wait_until_stopped(&child);
        killpg(pid(&child), Signal::SIGCONT).unwrap();
        // It must stay awake, not suspend itself again.
        sleep(Duration::from_millis(60));
        let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        assert!(!stat.contains(") T "), "{stat}");
    }
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(4));
}

#[test]
fn an_agent_that_suspends_itself_suspends_the_recorder() {
    let sandbox = Sandbox::new("suspend");
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", "kill -STOP $$; exit 5"])
        .process_group(0)
        .spawn()
        .unwrap();
    wait_until_stopped(&child);
    kill(pid(&child), Signal::SIGCONT).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(5));
}

#[test]
fn a_killed_recorder_leaves_the_session_pending() {
    let sandbox = Sandbox::new("killed");
    let before = snapshot(&sandbox.project);
    let script = "echo new > new.txt; touch ready; exec sleep 3";
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", script])
        .spawn()
        .unwrap();
    wait_until("the agent starts", || {
        !sandbox.sessions().is_empty() && sandbox.upper().join("ready").exists()
    });
    kill(pid(&child), Signal::SIGKILL).unwrap();
    child.wait().unwrap();
    assert_eq!(
        sandbox.store().list().unwrap()[0].as_ref().unwrap().state(),
        State::Pending
    );
    assert_eq!(before, snapshot(&sandbox.project));
    assert!(sandbox.upper().join("new.txt").exists());
}

#[test]
fn nothing_is_mounted_outside_the_session() {
    let sandbox = Sandbox::new("mounts");
    let script = "grep -c recorder- /proc/self/mountinfo; touch ready; read go";
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the agent starts", || {
        !sandbox.sessions().is_empty() && sandbox.upper().join("ready").exists()
    });
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(!mounts.contains(sandbox.root.to_str().unwrap()));
    assert!(!sandbox.project.join("ready").exists());
    drop(child.stdin.take());
    assert_eq!(text(&child.wait_with_output().unwrap().stdout), "1\n");
    let inner = sandbox.upper().parent().unwrap().join("work/work");
    assert_eq!(fs::metadata(inner).unwrap().mode() & 0o777, 0);
}

#[test]
fn a_missing_helper_is_explained() {
    // Only where it is really missing: the path is fixed.
    if std::path::Path::new(recorder_core::helper::INSTALLED).exists() {
        return;
    }
    let sandbox = Sandbox::new("no-helper");
    let output = sandbox
        .recorder_with_commands(&["run", "touch", "started"])
        .output()
        .unwrap();
    let messages = text(&output.stderr);
    assert_eq!(output.status.code(), Some(125));
    for part in ["Nothing was started", "sudo setcap", "--no-commands"] {
        assert!(messages.contains(part), "{messages}");
    }
    assert!(sandbox.sessions().is_empty());
}
