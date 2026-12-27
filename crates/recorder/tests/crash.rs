//! Whole sessions that end badly.
#![allow(clippy::panic, clippy::unwrap_used)]

mod common;

use std::fs;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use common::{Sandbox, Terminal, pseudo_terminal, snapshot, text};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use recorder_core::session::State;

fn wait_for_file(sandbox: &Sandbox, name: &str) {
    for _ in 0..1000 {
        if !sandbox.sessions().is_empty() && sandbox.upper().join(name).exists() {
            return;
        }
        sleep(Duration::from_millis(10));
    }
    panic!("the agent never wrote {name}");
}

/// Waits until no process uses the session, and shows the review.
fn review(sandbox: &Sandbox) -> String {
    for _ in 0..100 {
        let output = sandbox.recorder(&["review"]).output().unwrap();
        if output.status.success() {
            return text(&output.stdout).to_owned();
        }
        assert!(
            text(&output.stderr).contains("running processes"),
            "{output:?}"
        );
        sleep(Duration::from_millis(100));
    }
    panic!("the session never became free");
}

fn answer(sandbox: &Sandbox, word: &str) -> String {
    let mut terminal = Terminal::start(sandbox, &["review"]);
    terminal.answer(word);
    terminal.finish()
}

const AGENT: &str = "echo x > new; rm old.txt; mkdir d; echo x > d/f; touch ready; sleep 60";

#[test]
fn everything_killed_at_once_can_still_be_kept() {
    // As after a power loss, except that nothing is lost on the way to the disk.
    let sandbox = Sandbox::new("all-killed");
    let before = snapshot(&sandbox.project);
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", AGENT])
        .spawn()
        .unwrap();
    wait_for_file(&sandbox, "ready");
    child.kill().unwrap();
    child.wait().unwrap();
    let output = sandbox.recorder(&["review"]).output().unwrap();
    let errors = text(&output.stderr);
    let pids = errors.trim().rsplit_once("PID ").unwrap().1;
    for pid in pids.split(", ") {
        kill(Pid::from_raw(pid.parse().unwrap()), Signal::SIGKILL).unwrap();
    }
    assert!(review(&sandbox).contains("may not have finished"));
    // It says so again next time, because that stays true.
    assert!(review(&sandbox).contains("may not have finished"));
    assert_eq!(before, snapshot(&sandbox.project));
    assert!(answer(&sandbox, "keep\n").contains("Kept the changes"));
    assert!(sandbox.project.join("d/f").exists() && !sandbox.project.join("old.txt").exists());
    assert_eq!(sandbox.sessions()[0].state, State::Kept);
}

/// Closes the terminal window once `ready` is true.
fn close_terminal(sandbox: &Sandbox, script: &str, ready: impl Fn(&Sandbox)) {
    let (master, slave) = pseudo_terminal();
    let end = || Stdio::from(slave.try_clone().unwrap());
    let recorder = env!("CARGO_BIN_EXE_recorder");
    let mut child = Command::new("setsid")
        .args([
            "--ctty",
            recorder,
            "run",
            "--no-commands",
            "sh",
            "-c",
            script,
        ])
        .current_dir(&sandbox.project)
        .env("XDG_STATE_HOME", sandbox.root.join("state"))
        .env("HOME", sandbox.root.join("home"))
        .env("TERM", "dumb")
        .stdin(end())
        .stdout(end())
        .stderr(end())
        .spawn()
        .unwrap();
    ready(sandbox);
    drop(master);
    child.wait().unwrap();
}

#[test]
fn closing_the_terminal_leaves_the_session_pending() {
    let sandbox = Sandbox::new("closed");
    let before = snapshot(&sandbox.project);
    close_terminal(&sandbox, AGENT, |sandbox| wait_for_file(sandbox, "ready"));
    assert!(review(&sandbox).contains("A d/f"));
    assert_eq!(before, snapshot(&sandbox.project));
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

#[test]
fn closing_the_terminal_at_the_question_leaves_the_session_pending() {
    let sandbox = Sandbox::new("closed-later");
    let before = snapshot(&sandbox.project);
    close_terminal(&sandbox, "echo x > new", |sandbox| {
        wait_for_file(sandbox, "new");
        while sandbox.sessions()[0].state != State::Pending {
            sleep(Duration::from_millis(10));
        }
        sleep(Duration::from_millis(300));
    });
    let shown = review(&sandbox);
    assert!(
        shown.contains("A new") && !shown.contains("interrupted"),
        "{shown}"
    );
    assert_eq!(before, snapshot(&sandbox.project));
}

#[test]
fn a_restart_during_the_session_is_pointed_out() {
    let sandbox = Sandbox::new("restart");
    sandbox.run("echo x > new");
    let path = sandbox.upper().parent().unwrap().join("meta.json");
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["state"] = "running".into();
    meta["started_at"]["seconds"] = 1.into();
    meta.as_object_mut().unwrap().remove("ended_at");
    fs::write(&path, meta.to_string()).unwrap();
    assert!(review(&sandbox).contains("The computer restarted during this session"));
}

#[test]
fn a_session_that_never_got_its_folders_can_be_discarded() {
    let sandbox = Sandbox::new("unstarted");
    drop(
        sandbox
            .store()
            .create(&["agent".into()], &sandbox.project, false)
            .unwrap(),
    );
    let before = snapshot(&sandbox.project);
    assert!(answer(&sandbox, "keep\n").contains("could not"));
    assert_eq!(before, snapshot(&sandbox.project));
    assert!(answer(&sandbox, "discard\n").contains("Discarded"));
    assert_eq!(sandbox.sessions()[0].state, State::Discarded);
}

/// Runs a script in which `$R` is the recorder, whose data is on a small disk
/// that the agent has filled up.
fn with_full_disk(sandbox: &Sandbox, script: &str) -> String {
    let script = format!(
        r#"set -e; R='{}'
        mount -t tmpfs -o size=2m tmpfs "$XDG_STATE_HOME"
        "$R" run --no-commands sh -c 'echo x > new; cat /dev/zero > big; exit 3' < /dev/null 2>&1 || echo "status $?"
        cd "$XDG_STATE_HOME"/recorder/sessions/*; echo ---; {script}"#,
        env!("CARGO_BIN_EXE_recorder")
    );
    let _ = sandbox.store();
    let before = snapshot(&sandbox.project);
    // The disk is visible only to these processes.
    let output = Command::new("unshare")
        .args(["-Urm", "sh", "-c", &script])
        .current_dir(&sandbox.project)
        .env("XDG_STATE_HOME", sandbox.root.join("state"))
        .env("HOME", sandbox.root.join("home"))
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{shown}{}", text(&output.stderr));
    assert_eq!(before, snapshot(&sandbox.project));
    assert!(shown.contains("status 3"), "{shown}");
    shown.rsplit("---").next().unwrap().to_owned()
}

#[test]
fn a_full_disk_loses_nothing_that_was_captured() {
    let sandbox = Sandbox::new("full");
    let shown = with_full_disk(
        &sandbox,
        r#""$R" review < /dev/null; rm upper/big; "$R" review < /dev/null"#,
    );
    assert!(
        shown.contains("A big") && shown.contains("is pending"),
        "{shown}"
    );
    assert!(
        shown
            .trim_end()
            .lines()
            .any(|line| line == "1 file changed:"),
        "{shown}"
    );
}

#[test]
fn a_session_that_filled_the_disk_can_be_discarded() {
    let sandbox = Sandbox::new("full-discard");
    let script =
        r#"printf 'discard\n' | script -qec "$R review" /dev/null; ls; grep state meta.json"#;
    let shown = with_full_disk(&sandbox, script);
    assert!(shown.contains("Discarded the changes"), "{shown}");
    let end = "lock\nmeta.json\n  \"state\": \"discarded\"\n";
    assert!(shown.ends_with(end), "{shown}");
}
