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
use recorder_core::log::{Log, Record};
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

/// The log of the newest session, which may still be running.
fn log(sandbox: &Sandbox) -> Log {
    let id = &sandbox.sessions()[0].id;
    sandbox.store().log(id).unwrap().1.unwrap()
}

/// Waits until a command is in the log. That is a moment after it has started, so
/// a file that it creates does not mean that it was recorded.
fn wait_for_command(sandbox: &Sandbox, start: &str) {
    let recorded = |id: &str| {
        // The log itself is also written a moment after the session appears.
        let log = sandbox.store().log(id).ok().and_then(|(_, log)| log);
        log.is_some_and(|log| commands(&log).iter().any(|c| c.starts_with(start)))
    };
    for _ in 0..400 {
        if sandbox.sessions().first().is_some_and(|s| recorded(&s.id)) {
            return;
        }
        sleep(Duration::from_millis(25));
    }
    panic!("{start} was not recorded");
}

/// The arguments of every command, one line each.
fn commands(log: &Log) -> Vec<String> {
    let line = |record: &Record| match record {
        Record::Exec(command) => {
            let args = command.args.iter().map(|arg| arg.0.to_str().unwrap());
            Some(args.collect::<Vec<_>>().join(" "))
        }
        _ => None,
    };
    log.records.iter().filter_map(line).collect()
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
    assert!(!messages.contains("warning"), "{messages}");
    assert!(sandbox.upper().join("new.txt").exists());
    assert!(sandbox.upper().join("late.txt").exists());
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

#[test]
fn the_log_has_every_command_and_outlives_the_decision() {
    for decision in ["keep", "discard"] {
        let Some(sandbox) = sandbox(decision) else {
            return;
        };
        let script = "/bin/true 'a b'; mkdir sub; cd sub; (/bin/false x; :); touch f; exit 4";
        let mut terminal =
            Terminal::open(sandbox.recorder_with_commands(&["run", "sh", "-c", script]));
        terminal.answer(&format!("{decision}\n"));
        assert_eq!(terminal.exit_code(), Some(4));
        assert!(!sandbox.upper().exists());

        let log = log(&sandbox);
        assert_eq!(log.lost, Some(Default::default()));
        let shell = format!("sh -c {script}");
        let expected = [
            &shell,
            "/bin/true a b",
            "mkdir sub",
            "/bin/false x",
            "touch f",
        ];
        assert_eq!(commands(&log), expected);
        let find = |name: &str| {
            let found = log.records.iter().find_map(|record| match record {
                Record::Exec(command) if command.args[0].0 == name => Some(command),
                _ => None,
            });
            found.unwrap()
        };
        assert_eq!(find("mkdir").cwd.0, sandbox.project);
        let failed = find("/bin/false");
        assert_eq!(failed.cwd.0, sandbox.project.join("sub"));
        let codes: Vec<_> = log
            .records
            .iter()
            .filter_map(|record| match record {
                Record::Exit { pid, code, .. } => Some((*pid, *code)),
                _ => None,
            })
            .collect();
        assert!(codes.contains(&(failed.pid, Some(1))));
        assert_eq!(codes.last(), Some(&(find("sh").pid, Some(4))));
        // Times count from the start of the session.
        assert!(find("sh").time < 20_000_000_000 && find("sh").time < failed.time);
    }
}

#[test]
fn a_session_without_commands_has_no_log() {
    let sandbox = Sandbox::new("no-log");
    let output = sandbox.run("true");
    assert!(text(&output.stderr).contains("Commands are not recorded."));
    assert!(!text(&output.stderr).contains("recorder commands"));
    assert!(listed(&sandbox, &["commands"]).ends_with("Its commands were not recorded.\n"));
    let id = &sandbox.sessions()[0].id;
    assert!(
        sandbox
            .store()
            .session(id)
            .unwrap()
            .log()
            .unwrap()
            .is_none()
    );
    assert!(
        !sandbox
            .store()
            .path()
            .join(id)
            .join("events.jsonl")
            .exists()
    );
}

/// What the recorder prints for these arguments.
fn listed(sandbox: &Sandbox, args: &[&str]) -> String {
    let output = sandbox.recorder(args).output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout).to_owned()
}

#[test]
fn the_commands_are_listed_below_the_one_that_started_them() {
    let Some(sandbox) = sandbox("listed") else {
        return;
    };
    let long = "x".repeat(300);
    let script = format!("mkdir s; (cd s; sh -c '/bin/false \"a b\"; :'); /bin/true {long}; :");
    let output = agent(&sandbox, &script).output().unwrap();
    let id = sandbox.sessions()[0].id.clone();
    let summary = format!("5 commands, 1 ended with an error. See `recorder commands {id}`.");
    let messages = text(&output.stderr);
    assert!(
        messages.contains(&format!("has ended. {summary}\n")),
        "{messages}"
    );
    assert!(listed(&sandbox, &["review"]).contains(&summary));

    let all = listed(&sandbox, &["commands"]);
    assert_eq!(all, listed(&sandbox, &["commands", &id]));
    // Without the times, which differ, and without the shell itself.
    let shown: Vec<_> = all
        .lines()
        .skip(3)
        .map(|line| (line[10..19].trim(), &line[30..]))
        .collect();
    let last = format!("  /bin/true {long}");
    let expected = [
        ("ok", "  mkdir s"),
        ("ok", "  sh -c '/bin/false \"a b\"; :' (in s)"),
        ("exit 1", "    /bin/false 'a b' (in s)"),
        // Only a terminal gets a shortened version.
        ("ok", &last),
    ];
    assert_eq!(shown, expected, "{all}");

    let mut terminal = Terminal::open(sandbox.recorder(&["commands"]));
    let screen = terminal.finish();
    assert!(
        screen.contains("xxx...") && !screen.contains(&long),
        "{screen}"
    );
}

#[test]
fn what_claude_code_runs_for_itself_is_only_counted() {
    let Some(sandbox) = sandbox("claude") else {
        return;
    };
    let script = "source /x/shell-snapshots/snapshot-bash-x.sh 2>/dev/null || true && eval \
                  'mkdir s; (cd s; /bin/false '\"'\"'a b'\"'\"'); :' < /dev/null && pwd -P >| /dev/null";
    let output = agent(&sandbox, "/bin/false; bash -c \"$SCRIPT\"; /bin/true")
        .env("SCRIPT", script)
        .output()
        .unwrap();
    let id = sandbox.sessions()[0].id.clone();
    let summary = format!(
        "1 command from Claude started 2 programs, 1 ended with an error. See `recorder commands \
         {id}`."
    );
    let messages = text(&output.stderr);
    assert!(
        messages.contains(&format!("has ended. {summary}\n")),
        "{messages}"
    );
    assert!(listed(&sandbox, &["review"]).contains(&summary));

    let short = listed(&sandbox, &["commands"]);
    let lines: Vec<_> = short.lines().skip(2).collect();
    let shown: Vec<_> = lines[..3]
        .iter()
        .map(|line| (line[10..19].trim(), &line[30..]))
        .collect();
    let expected = [
        ("ok", "mkdir s; (cd s; /bin/false 'a b'); :"),
        ("ok", "  mkdir s"),
        ("exit 1", "  /bin/false 'a b' (in s)"),
    ];
    assert_eq!(shown, expected, "{short}");
    let rest = format!(
        "Claude Code itself ran 3 more commands, 1 ended with an error. See everything with \
         `recorder commands --all {id}`."
    );
    assert_eq!(lines[3..], [rest]);

    let all = listed(&sandbox, &["commands", "--all", &id]);
    assert_eq!(all.lines().count(), 2 + 6, "{all}");
    assert!(
        all.contains("shell-snapshots") && !all.contains("Claude Code itself"),
        "{all}"
    );
}

#[test]
fn a_running_session_can_be_looked_at() {
    let Some(sandbox) = sandbox("running") else {
        return;
    };
    let mut child = agent(&sandbox, "touch ready; read line")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_command(&sandbox, "touch ready");
    let shown = listed(&sandbox, &["commands"]);
    assert!(shown.contains("The session is still running."), "{shown}");
    assert!(shown.contains("touch ready"), "{shown}");
    drop(child.stdin.take());
    child.wait_with_output().unwrap();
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
    for script in [
        "helper=$(pgrep -P $PPID recorder-bpf); read line; kill -KILL $helper; \
         sleep 0.2; echo new > new.txt; exit 3",
        // The process that is left then has to be noticed without the helper.
        "helper=$(pgrep -P $PPID recorder-bpf); read line; kill -KILL $helper; \
         (sleep 0.3; echo x > new.txt) & exit 3",
    ] {
        let Some(sandbox) = sandbox("stopped-helper") else {
            return;
        };
        let mut child = agent(&sandbox, script)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // Everything before the helper's end has to be in the log.
        wait_for_command(&sandbox, "pgrep");
        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        let output = child.wait_with_output().unwrap();
        let messages = text(&output.stderr);
        assert_eq!(output.status.code(), Some(3), "{messages}");
        assert!(messages.contains(INCOMPLETE), "{messages}");
        assert!(sandbox.upper().join("new.txt").exists());
        let log = log(&sandbox);
        assert_eq!(log.lost, None);
        assert_eq!(commands(&log).len(), 2, "{log:?}");
    }
}

#[test]
fn the_helper_ends_with_a_killed_recorder() {
    let Some(sandbox) = sandbox("killed-recorder") else {
        return;
    };
    let script = "pgrep -P $PPID recorder-bpf > helper; touch ready; exec sleep 3";
    let mut child = agent(&sandbox, script).spawn().unwrap();
    wait_for_command(&sandbox, "touch ready");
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
    // What happened before is there, and the log says that it is incomplete.
    let log = log(&sandbox);
    assert_eq!(log.lost, None);
    assert!(commands(&log).contains(&"touch ready".into()));
    assert!(listed(&sandbox, &["commands"]).contains("The list is incomplete"));
}
