//! Discarding, with a real terminal for the question.
#![allow(clippy::panic, clippy::unwrap_used)]

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::symlink;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::sleep;
use std::time::Duration;

use common::{Sandbox, snapshot, text};
use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::Pid;
use recorder_core::session::State;

const QUESTION: &str = "press Enter to decide later: ";

/// The recorder in a terminal of its own.
struct Terminal {
    child: Child,
    keyboard: File,
    screen: Receiver<Vec<u8>>,
    seen: String,
}

impl Terminal {
    fn start(sandbox: &Sandbox, args: &[&str]) -> Self {
        let pty = openpty(None, None).unwrap();
        let end = || Stdio::from(pty.slave.try_clone().unwrap());
        let mut command = sandbox.recorder(args);
        let child = command
            .stdin(end())
            .stdout(end())
            .stderr(end())
            .spawn()
            .unwrap();
        let mut output = File::from(pty.master.try_clone().unwrap());
        let (sender, screen) = channel();
        std::thread::spawn(move || {
            let mut block = [0; 4096];
            // Fails once the last user of the terminal is gone.
            while let Ok(length @ 1..) = output.read(&mut block) {
                if sender.send(block[..length].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            keyboard: pty.master.into(),
            screen,
            seen: String::new(),
        }
    }

    fn wait_for(&mut self, expected: &str) {
        while !self.seen.contains(expected) {
            match self.screen.recv_timeout(Duration::from_secs(20)) {
                Ok(block) => self.seen.push_str(&String::from_utf8_lossy(&block)),
                Err(_) => panic!("no {expected:?} in {:?}", self.seen),
            }
        }
    }

    fn answer(&mut self, line: &str) {
        self.wait_for(QUESTION);
        self.seen.clear();
        self.keyboard.write_all(line.as_bytes()).unwrap();
    }

    fn exit_code(&mut self) -> Option<i32> {
        self.child.wait().unwrap().code()
    }
}

const AGENT: [&str; 4] = ["run", "sh", "-c", "echo x >> old.txt; echo x > new; exit 6"];

#[test]
fn discard_after_a_run_removes_the_changes_only() {
    let sandbox = Sandbox::new("discard");
    let before = snapshot(&sandbox.project);
    let mut terminal = Terminal::start(&sandbox, &AGENT);
    terminal.answer("discrad\n");
    assert!(
        sandbox.upper().join("new").exists(),
        "a typing error discarded the changes"
    );
    terminal.answer("discard\n");
    terminal.wait_for("Discarded the changes");
    assert_eq!(terminal.exit_code(), Some(6));
    assert_eq!(before, snapshot(&sandbox.project));

    let sessions = sandbox.sessions();
    assert_eq!(
        (sessions[0].state, sessions[0].exit_code),
        (State::Discarded, Some(6))
    );
    let directory = sandbox.upper().parent().unwrap().to_owned();
    let mut left: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["lock", "meta.json"]);
    let list = sandbox.recorder(&["list"]).output().unwrap();
    assert!(text(&list.stdout).contains("discarded"));
}

#[test]
fn enter_leaves_the_session_for_a_later_review() {
    let sandbox = Sandbox::new("later");
    let mut terminal = Terminal::start(&sandbox, &AGENT);
    terminal.answer("\n");
    terminal.wait_for("is pending. Decide later");
    assert_eq!(terminal.exit_code(), Some(6));
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
    assert!(sandbox.upper().join("new").exists());

    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("discard\n");
    assert_eq!(terminal.exit_code(), Some(0));
    assert_eq!(sandbox.sessions()[0].state, State::Discarded);
}

#[test]
fn ctrl_c_at_the_question_leaves_the_session_pending() {
    let sandbox = Sandbox::new("interrupt");
    let mut terminal = Terminal::start(&sandbox, &AGENT);
    terminal.wait_for(QUESTION);
    kill(
        Pid::from_raw(terminal.child.id().cast_signed()),
        Signal::SIGINT,
    )
    .unwrap();
    assert_eq!(terminal.exit_code(), None);
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
    assert!(sandbox.upper().join("new").exists());
}

#[test]
fn nothing_is_asked_or_deleted_without_a_terminal() {
    let sandbox = Sandbox::new("piped");
    assert_eq!(sandbox.run("echo x > new").status.code(), Some(0));
    let mut child = sandbox
        .recorder(&["review"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The recorder may end before it could read this.
    let _ = child.stdin.take().unwrap().write_all(b"discard\n");
    assert!(child.wait().unwrap().success());
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
    assert!(sandbox.upper().join("new").exists());
}

#[test]
fn hostile_changes_can_be_discarded_safely() {
    let sandbox = Sandbox::new("hostile");
    let precious = sandbox.root.join("precious");
    fs::create_dir(&precious).unwrap();
    fs::write(precious.join("file"), "x").unwrap();
    symlink(&precious, sandbox.project.join("link")).unwrap();
    let before = (snapshot(&precious), snapshot(&sandbox.project));
    let script = "ln -s ../../../precious up; ln -s / root; mkdir -p a/b; ln -s ../../../../../precious a/b/up
        echo x > a/b/f; chmod 000 a/b/f a/b a; rm old.txt; mkfifo p
        python3 -I -c 'import os
for i in range(2500):
    os.mkdir(\"n\" * 100); os.chdir(\"n\" * 100)'";
    let mut terminal = Terminal::start(&sandbox, &["run", "sh", "-c", script]);
    terminal.answer("discard\n");
    assert_eq!(terminal.exit_code(), Some(0));
    assert_eq!(sandbox.sessions()[0].state, State::Discarded);
    assert!(!sandbox.upper().exists());
    assert_eq!(before, (snapshot(&precious), snapshot(&sandbox.project)));
}

#[test]
fn a_session_is_not_touched_while_its_processes_run() {
    let sandbox = Sandbox::new("orphaned");
    let script = "echo x > new; touch ready; exec sleep 4";
    let mut child = sandbox
        .recorder(&["run", "sh", "-c", script])
        .spawn()
        .unwrap();
    while sandbox.sessions().is_empty() || !sandbox.upper().join("ready").exists() {
        sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let output = sandbox.recorder(&["review"]).output().unwrap();
    assert_eq!(output.status.code(), Some(125));
    let errors = text(&output.stderr);
    assert!(errors.contains("still has 1 running processes"), "{errors}");

    let mut waited = 0;
    while !sandbox
        .recorder(&["review"])
        .output()
        .unwrap()
        .status
        .success()
    {
        waited += 1;
        assert!(waited < 100, "the session never became free");
        sleep(Duration::from_millis(100));
    }
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("discard\n");
    assert_eq!(terminal.exit_code(), Some(0));
    assert!(!sandbox.upper().exists());
}

#[test]
fn terminal_settings_are_restored_only_from_the_foreground() {
    // Here the terminal does not belong to this process group, so the recorder
    // must leave it alone. `script` in the next test makes it the owner.
    let sandbox = Sandbox::new("background");
    let args = ["run", "sh", "-c", "echo x > new; stty -echo"];
    let mut terminal = Terminal::start(&sandbox, &args);
    terminal.wait_for(QUESTION);
    let settings = tcgetattr(&terminal.keyboard).unwrap();
    assert!(!settings.local_flags.contains(LocalFlags::ECHO));
    terminal.answer("\n");
    terminal.exit_code();
}

#[test]
fn a_killed_full_screen_agent_does_not_spoil_the_question() {
    let sandbox = Sandbox::new("raw");
    let recorder = env!("CARGO_BIN_EXE_recorder");
    let line =
        format!("'{recorder}' run sh -c 'echo x > new; stty raw -echo; kill -9 $$'; stty -a");
    let mut child = std::process::Command::new("script")
        .args(["-qec", &line, "/dev/null"])
        .current_dir(&sandbox.project)
        .env("XDG_STATE_HOME", sandbox.root.join("state"))
        .env("HOME", sandbox.root.join("home"))
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut keyboard = child.stdin.take().unwrap();
    let mut screen = child.stdout.take().unwrap();
    let mut seen = Vec::new();
    let mut block = [0; 4096];
    while !String::from_utf8_lossy(&seen).contains(QUESTION) {
        let length = screen.read(&mut block).unwrap();
        assert!(length > 0, "{}", String::from_utf8_lossy(&seen));
        seen.extend_from_slice(&block[..length]);
    }
    // In raw mode, Enter would not end the line.
    keyboard.write_all(b"discard\r").unwrap();
    screen.read_to_end(&mut seen).unwrap();
    child.wait().unwrap();
    let seen = String::from_utf8_lossy(&seen);
    assert!(seen.contains("Discarded the changes"), "{seen}");
    assert!(
        seen.contains(" icanon") && seen.contains(" echo "),
        "{seen}"
    );
}
