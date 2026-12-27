//! Keeping the changes of real sessions.
#![allow(clippy::panic, clippy::unwrap_used)]

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use common::{Sandbox, Terminal, snapshot, text};
use recorder_core::session::State;

/// Lists everything in the current directory: content, mode, kind, link target,
/// and the time of all but directories, whose time a keep updates.
const VIEW: &str = r#"find . \( -type d -printf '%p %y %m\n' \) -o -printf '%p %y %m %l %T@ %n\n' | sort
find . -type f -perm -400 -exec sha256sum {} + | sort"#;

fn view(directory: &Path) -> String {
    let output = Command::new("sh")
        .args(["-c", VIEW])
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Runs the agent, keeps its changes, and checks that the project now is what
/// the agent saw at the end.
fn keep_exactly(sandbox: &Sandbox, script: &str) -> String {
    let seen = sandbox.root.join("seen");
    let script = format!("set -e\n{script}\n({VIEW}) > '{}'", seen.display());
    let before = view(&sandbox.project);
    let output = sandbox.run(&script);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(before, view(&sandbox.project), "changed before the keep");
    let screen = answer(sandbox, "keep\n");
    let seen = String::from_utf8_lossy(&fs::read(seen).unwrap()).into_owned();
    assert_same(&before, &seen, &view(&sandbox.project));
    assert_eq!(sandbox.sessions()[0].state, State::Kept);
    assert!(!sandbox.upper().exists());
    screen
}

/// Everything has to match, except the time of a file that the agent wrote again
/// with the same content. That is not a change, so the file keeps its old time.
fn assert_same(before: &str, seen: &str, now: &str) {
    let without_times = |view: &str| {
        let is_time = |word: &&str| {
            let digits = word
                .split_once('.')
                .map(|(seconds, rest)| (seconds.len(), rest.len()));
            matches!(digits, Some((9 | 10, 10))) && !word.contains('/')
        };
        let line = |line: &str| {
            line.split(' ')
                .filter(|w| !is_time(w))
                .collect::<Vec<_>>()
                .join(" ")
        };
        view.lines().map(line).collect::<Vec<_>>().join("\n")
    };
    assert_eq!(without_times(seen), without_times(now));
    for line in now.lines() {
        let known = seen
            .lines()
            .chain(before.lines())
            .any(|known| known == line);
        assert!(known, "neither the old time nor the agent's: {line}");
    }
}

/// Answers the first question of a review, and returns what follows.
fn answer(sandbox: &Sandbox, word: &str) -> String {
    let mut terminal = Terminal::start(sandbox, &["review"]);
    terminal.answer(word);
    terminal.finish()
}

fn write(sandbox: &Sandbox, files: &[&str]) {
    for file in files {
        let path = sandbox.project.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{file}\n")).unwrap();
    }
}

fn read(sandbox: &Sandbox, file: &str) -> String {
    fs::read_to_string(sandbox.project.join(file)).unwrap()
}

/// So that changes made next are later than the start of the last session.
fn wait_a_moment() {
    sleep(Duration::from_millis(20));
}

#[test]
fn the_project_becomes_what_the_agent_saw() {
    let sandbox = Sandbox::new("exact");
    write(
        &sandbox,
        &[
            "same",
            "touched",
            "gone",
            "gone-dir/a",
            "gone-dir/b/c",
            "script.sh",
            "renamed",
            "r/top",
            "r/sub/gone",
            "r/sub/same",
            "type-a",
            "type-b/x",
            "closed/x",
            "src/deep/a",
        ],
    );
    symlink("same", sandbox.project.join("link")).unwrap();
    symlink("/etc", sandbox.project.join("outside")).unwrap();
    let screen = keep_exactly(
        &sandbox,
        r#"
        echo more >> old.txt
        rm gone; rm -r gone-dir
        chmod 755 script.sh; chmod 4711 same; chmod 700 src/deep
        mv renamed new-name
        ln -sfn old.txt link; rm outside; mkdir outside; echo x > outside/passwd
        ln -s /etc/passwd new-link; ln -s ../../.. up; ln -s missing dangling
        rm -r r; mkdir -p r/sub; echo r/sub/same > r/sub/same; echo x > r/sub/new
        rm type-a; mkdir type-a; echo x > type-a/x; rm -r type-b; echo x > type-b
        mkdir -p empty new/a/b/c; echo x > new/a/b/c/file; touch -d '2001-02-03 04:05:06' new/a/old
        echo linked > one; ln one new/two; ln one three
        printf x > "$(printf 'odd\377\n\033[2J')"; echo x > ' -rf *'
        head -c 20000000 /dev/urandom > big; cp big new/big
        echo secret > unreadable; chmod 000 unreadable
        echo x > closed/new; rm closed/x; chmod 555 closed
        mkdir -p ro/in; echo x > ro/in/f; chmod 444 ro/in/f; chmod 555 ro/in ro
        chmod 750 .
        "#,
    );
    assert!(screen.contains("Kept the changes of session"), "{screen}");
    let list = sandbox.recorder(&["list"]).output().unwrap();
    assert!(text(&list.stdout).contains("kept"));
    let inode = |name| fs::metadata(sandbox.project.join(name)).unwrap().ino();
    assert_eq!(inode("one"), inode("new/two"));
    // So that the sandbox can be removed.
    for name in ["closed", "ro", "ro/in"] {
        let open = fs::Permissions::from_mode(0o700);
        fs::set_permissions(sandbox.project.join(name), open).unwrap();
    }
}

#[test]
fn a_repository_is_intact_and_sessions_follow_each_other() {
    let sandbox = Sandbox::new("repository");
    write(&sandbox, &["src/a", "src/b", "docs/c"]);
    // Without background work, which could still change files after the agent has
    // listed them.
    let git = "git -c user.name=t -c user.email=t@example.invalid -c maintenance.auto=false";
    keep_exactly(
        &sandbox,
        &format!("git init -q -b main; git add -A; {git} commit -q -m one"),
    );
    keep_exactly(
        &sandbox,
        &format!(
            "git checkout -q -b fix; echo x >> src/a; git rm -q src/b; mkdir guide; mv docs/c guide; \
             git add -A; {git} commit -q -m two; git gc -q; echo x > node; git stash list"
        ),
    );
    let check = "git fsck --strict && git log --oneline | wc -l && git status --porcelain";
    let output = Command::new("sh")
        .args(["-c", check])
        .current_dir(&sandbox.project)
        .output();
    assert_eq!(text(&output.unwrap().stdout), "2\n?? node\n");
}

#[test]
fn nothing_is_kept_if_the_user_changed_the_same_files() {
    let sandbox = Sandbox::new("conflicts");
    write(&sandbox, &["both", "deleted", "dir/file", "mine", "other"]);
    let script = "echo agent > both; rm deleted; rm -r dir; echo agent > new; echo agent > other";
    sandbox.run(script);
    wait_a_moment();
    let user = "echo user > both; echo user > deleted; echo user > dir/added; echo user > new; echo user > mine";
    let run = |script| {
        let status = Command::new("sh")
            .args(["-c", script])
            .current_dir(&sandbox.project)
            .status();
        assert!(status.unwrap().success());
    };
    run(user);
    let before = snapshot(&sandbox.project);
    let screen = answer(&sandbox, "keep\n");
    let list = "somewhere else:\r\n  both\r\n  deleted\r\n  dir\r\n  new\r\n";
    assert!(screen.contains(list), "{screen}");
    assert!(screen.contains("nothing was kept"), "{screen}");
    assert_eq!(before, snapshot(&sandbox.project));
    assert_eq!(sandbox.sessions()[0].state, State::Pending);

    // As the message says: move them away, and keep the rest.
    run("mkdir ../mine; mv both deleted dir new ../mine");
    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("keep\n");
    terminal.wait_for("You may have deleted them:\r\n  both\r\n");
    terminal.answer("keep\n");
    let screen = terminal.finish();
    assert!(screen.contains("Kept the changes"), "{screen}");
    let files = ["both", "new", "other", "mine"].map(|file| read(&sandbox, file));
    assert_eq!(files, ["agent\n", "agent\n", "agent\n", "user\n"]);
    assert!(!sandbox.project.join("deleted").exists() && !sandbox.project.join("dir").exists());
}

#[test]
fn files_that_the_user_deleted_come_back_only_after_a_question() {
    let sandbox = Sandbox::new("deleted");
    write(&sandbox, &["src/a", "src/b"]);
    sandbox.run("echo agent > src/a; chmod 700 src");
    wait_a_moment();
    fs::remove_file(sandbox.project.join("src/a")).unwrap();
    let before = snapshot(&sandbox.project);
    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("keep\n");
    terminal.wait_for("You may have deleted them:\r\n  src/a\r\n");
    terminal.wait_for("changed too:\r\n  src\r\n");
    terminal.answer("\n");
    assert!(
        terminal
            .finish()
            .contains("is pending, and nothing was kept")
    );
    assert_eq!(before, snapshot(&sandbox.project));

    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("keep\n");
    terminal.wait_for("  src\r\n");
    terminal.answer("keep\n");
    terminal.finish();
    assert_eq!(read(&sandbox, "src/a"), "agent\n");
    let mode = fs::metadata(sandbox.project.join("src")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0o700);
}

#[test]
fn what_cannot_be_kept_is_named() {
    let sandbox = Sandbox::new("special");
    write(&sandbox, &["was-file"]);
    sandbox.run(
        "mkfifo pipe; mkdir d; mkfifo d/pipe; echo x > d/file; rm was-file; mkfifo was-file
         echo x > tagged; python3 -I -c 'import os; os.setxattr(\"tagged\", \"user.note\", b\"x\")'",
    );
    let screen = answer(&sandbox, "keep\n");
    for path in ["pipe", "d/pipe", "was-file"] {
        assert!(
            screen.contains(&format!("Not kept: {path}, a pipe")),
            "{screen}"
        );
        let kind = fs::symlink_metadata(sandbox.project.join(path));
        assert!(kind.map_or(true, |m| m.is_file()), "{path}");
    }
    assert!(
        screen.contains("without its extended attributes: tagged"),
        "{screen}"
    );
    assert_eq!(read(&sandbox, "was-file"), "was-file\n");
    assert_eq!(
        read(&sandbox, "d/file") + &read(&sandbox, "tagged"),
        "x\nx\n"
    );
}

#[test]
fn nothing_is_kept_if_something_cannot_be_read() {
    let sandbox = Sandbox::new("unreadable");
    sandbox.run("echo x > new; mkdir shut; echo x > shut/x; chmod 000 shut");
    let before = snapshot(&sandbox.project);
    let screen = answer(&sandbox, "keep\n");
    let shut = sandbox.upper().join("shut");
    fs::set_permissions(shut, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(screen.contains("shut could not be read"), "{screen}");
    assert!(screen.contains("your files have not changed"), "{screen}");
    assert_eq!(before, snapshot(&sandbox.project));
    assert_eq!(sandbox.sessions()[0].state, State::Pending);
}

#[test]
fn a_keep_never_leaves_the_project() {
    let sandbox = Sandbox::new("inside");
    write(&sandbox, &["folder/file", "folder/gone"]);
    let secret = sandbox.root.join("secret");
    fs::create_dir(&secret).unwrap();
    fs::write(secret.join("file"), "secret\n").unwrap();
    fs::write(secret.join("gone"), "secret\n").unwrap();
    sandbox.run("echo x > folder/file; rm folder/gone; echo x > folder/new; ln -s ../secret link");
    // Then the folder itself becomes a link that leads outside.
    wait_a_moment();
    let folder = sandbox.project.join("folder");
    fs::rename(&folder, sandbox.root.join("moved")).unwrap();
    symlink(&secret, &folder).unwrap();
    let before = (snapshot(&secret), snapshot(&sandbox.project));
    let screen = answer(&sandbox, "keep\n");
    assert!(screen.contains("nothing was kept"), "{screen}");
    assert_eq!(before, (snapshot(&secret), snapshot(&sandbox.project)));
}

/// Starts an agent that runs until the file `stop` exists, outside the project.
fn start_agent(sandbox: &Sandbox, directory: &str) -> std::process::Child {
    let stop = sandbox.root.join("stop");
    let script = format!(
        "echo x > ready; until [ -e '{}' ]; do sleep 0.05; done",
        stop.display()
    );
    let child = sandbox
        .recorder(&["run", "sh", "-c", &script])
        .current_dir(sandbox.project.join(directory))
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while sandbox.sessions().is_empty() || !sandbox.upper().join("ready").exists() {
        sleep(Duration::from_millis(10));
    }
    child
}

#[test]
fn a_session_is_kept_only_after_others_in_the_project_have_ended() {
    // In the project itself and in a folder of it, with and without a recorder.
    for (name, directory, killed) in [("same", "", false), ("folder", "sub", true)] {
        let sandbox = Sandbox::new(&format!("two-{name}"));
        write(&sandbox, &["sub/file"]);
        let mut other = start_agent(&sandbox, directory);
        let first = sandbox.sessions()[0].id.clone();
        if killed {
            other.kill().unwrap();
            other.wait().unwrap();
        }
        let output = sandbox.run("echo agent > sub/file");
        let warned = text(&output.stderr).contains(&format!("session {first} is working on"));
        assert_eq!(warned, !killed, "{}", text(&output.stderr));

        let second = sandbox.sessions()[0].id.clone();
        let before = snapshot(&sandbox.project);
        let keep = || {
            let mut terminal = Terminal::start(&sandbox, &["review", &second]);
            terminal.answer("keep\n");
            terminal.finish()
        };
        let screen = keep();
        assert!(
            screen.contains(&format!("session {first} is still working")),
            "{screen}"
        );
        assert_eq!(before, snapshot(&sandbox.project));
        assert_eq!(sandbox.sessions()[0].state, State::Pending);

        fs::write(sandbox.root.join("stop"), "").unwrap();
        let _ = other.wait();
        sleep(Duration::from_millis(300));
        let screen = keep();
        assert!(screen.contains("Kept the changes"), "{screen}");
        assert_eq!(read(&sandbox, "sub/file"), "agent\n");
    }
}

#[test]
fn a_session_elsewhere_does_not_matter() {
    let sandbox = Sandbox::new("elsewhere");
    let neighbour = sandbox.project.with_file_name("shop-2");
    fs::create_dir(&neighbour).unwrap();
    let mut other = start_agent(&sandbox, "../shop-2");
    let output = sandbox.run("echo agent > old.txt");
    assert!(
        !text(&output.stderr).contains("warning"),
        "{}",
        text(&output.stderr)
    );
    assert!(answer(&sandbox, "keep\n").contains("Kept the changes"));
    fs::write(sandbox.root.join("stop"), "").unwrap();
    assert!(other.wait().unwrap().success());
}

#[test]
fn a_killed_keep_is_finished_by_a_review() {
    // Files change in the order 0, 10, 100 and so on, first the edited ones and
    // then the deleted ones.
    let halfway: u32 = std::thread::scope(|scope| {
        let threads = [
            [None, Some("0"), Some("550")],
            [Some("1"), Some("551"), Some("999")],
        ]
        .map(|files| scope.spawn(move || files.into_iter().map(kill_after).sum::<u32>()));
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum()
    });
    println!("killed halfway: {halfway} of 6");
    assert!(halfway > 0, "never killed at the right moment");
}

/// Kills a keep as soon as this file has changed, or while it still copies.
/// Returns 1 if that left part of the changes in the project.
fn kill_after(file: Option<&str>) -> u32 {
    let name = file.unwrap_or("early");
    let sandbox = Sandbox::new(&format!("killed-{name}"));
    let seen = sandbox.root.join("seen");
    let files: Vec<String> = (0..1000).map(|i| format!("old/{i}")).collect();
    write(
        &sandbox,
        &files.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let before = view(&sandbox.project);
    sandbox.run(&format!(
        "for i in $(seq 0 2 998); do echo new > old/$i; done; seq -f old/%g 1 2 999 | xargs rm
         ({VIEW}) > '{}'",
        seen.display()
    ));
    let mut terminal = Terminal::start(&sandbox, &["review"]);
    terminal.answer("keep\n");
    let id = &sandbox.sessions()[0].id;
    let stage = sandbox.project.join(format!(".recorder-{id}"));
    let has_changed = || match file {
        None => stage.exists(),
        Some(name) => {
            let path = sandbox.project.join("old").join(name);
            fs::read_to_string(path).map_or(true, |content| content == "new\n")
        }
    };
    while !has_changed() && terminal.child.try_wait().unwrap().is_none() {
        std::hint::spin_loop();
    }
    terminal.child.kill().unwrap();
    terminal.child.wait().unwrap();

    if sandbox.sessions()[0].state == State::Applying {
        let output = sandbox.run("true");
        assert!(
            text(&output.stderr).contains("was interrupted"),
            "{output:?}"
        );
    }
    // A review without a terminal finishes nothing by itself.
    let output = sandbox.recorder(&["review"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let state = sandbox.sessions()[0].state;
    match state {
        State::Pending => assert_eq!(view(&sandbox.project), before),
        State::Applying | State::Kept => {}
        state => panic!("{state}"),
    }
    if state != State::Kept {
        let screen = answer(&sandbox, "keep\n");
        assert!(screen.contains("Kept the changes"), "{screen}");
    }
    let seen = fs::read_to_string(&seen).unwrap();
    assert_eq!(seen, view(&sandbox.project), "killed after {name}");
    u32::from(state == State::Applying)
}
