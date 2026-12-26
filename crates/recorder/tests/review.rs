//! What `recorder review` says after scripted fake agents have run.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;

use common::{Sandbox, snapshot, text};
use recorder_core::session::State;

/// Runs the agent and returns the lines of the change list. Reading it must not
/// alter the project or the session.
fn changes(sandbox: &Sandbox, script: &str) -> Vec<String> {
    let project = snapshot(&sandbox.project);
    let output = sandbox.run(script);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let lines = review(sandbox);
    assert_eq!(project, snapshot(&sandbox.project), "the project changed");
    assert_eq!(lines, review(sandbox), "the second time differs");
    lines
}

fn review(sandbox: &Sandbox) -> Vec<String> {
    let output = sandbox.recorder(&["review"]).output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let session = sandbox.upper().parent().unwrap().to_owned();
    assert!(!session.join("scratch").exists());
    let (list, _) = text(&output.stdout)
        .split_once("Your files have not changed.")
        .unwrap();
    list.lines().skip(1).map(str::to_owned).collect()
}

fn write(sandbox: &Sandbox, files: &[&str]) {
    for file in files {
        let path = sandbox.project.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{file}\n")).unwrap();
    }
}

fn git(sandbox: &Sandbox, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(&sandbox.project)
        .env("HOME", sandbox.root.join("home"))
        .status();
    assert!(status.unwrap().success());
}

#[test]
fn every_kind_of_change_is_listed() {
    let sandbox = Sandbox::new("kinds");
    write(
        &sandbox,
        &[
            "same",
            "touched",
            "rewritten",
            "gone",
            "gone-dir/a",
            "gone-dir/b/c",
            "script.sh",
            "renamed",
            "sub/deep/keep",
            "replaced/old",
            "replaced/both",
            "replaced/changed",
        ],
    );
    let p = &sandbox.project;
    fs::set_permissions(p.join("script.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(p.join("sub/deep"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("same", p.join("link")).unwrap();
    symlink("same", p.join("same-link")).unwrap();
    let list = changes(
        &sandbox,
        r"
        cat same > /dev/null
        touch touched
        cp rewritten copy; cat copy > rewritten; rm copy
        echo more >> old.txt
        rm gone; rm -r gone-dir
        chmod 755 script.sh
        mv renamed new-name
        ln -sfn old.txt link; ln -sfn same same-link
        echo x > sub/deep/new
        chmod 700 sub/deep
        rm -r replaced; mkdir replaced
        echo replaced/both > replaced/both; echo x > replaced/changed; echo x > replaced/new
        mkdir -p empty new-dir/inner; echo x > new-dir/inner/file
        mkfifo pipe
        ",
    );
    let expected = [
        "14 files changed:",
        "  A empty/",
        "  D gone",
        "  D gone-dir/ (2 files)",
        "  M link -> old.txt",
        "  A new-dir/inner/file",
        "  A new-name",
        "  M old.txt",
        "  A pipe (a pipe, socket or device, which cannot be kept)",
        "  D renamed",
        "  M replaced/changed",
        "  A replaced/new",
        "  D replaced/old",
        "  M script.sh (mode 644 to 755)",
        "  M sub/deep/ (mode 755 to 700)",
        "  A sub/deep/new",
    ];
    assert_eq!(list, expected);
}

#[test]
fn everything_in_a_recreated_folder_is_compared() {
    let sandbox = Sandbox::new("recreated");
    write(
        &sandbox,
        &["r/top", "r/sub/gone", "r/sub/same", "s/t/u/gone"],
    );
    let list = changes(
        &sandbox,
        "rm -r r s; mkdir -p r/sub s/t; echo r/sub/same > r/sub/same; echo x > r/sub/new",
    );
    let expected = [
        "4 files changed:",
        "  D r/sub/gone",
        "  A r/sub/new",
        "  D r/top",
        "  D s/t/u/ (1 file)",
    ];
    assert_eq!(list, expected);
}

#[test]
fn a_file_can_become_a_folder_and_the_reverse() {
    let sandbox = Sandbox::new("types");
    write(&sandbox, &["file", "folder/a", "folder/b"]);
    let list = changes(
        &sandbox,
        "rm file; mkdir file; echo x > file/inner; rm -r folder; echo x > folder",
    );
    let expected = [
        "2 files changed:",
        "  M file/ (was a file)",
        "  A file/inner",
        "  M folder (was a folder)",
    ];
    assert_eq!(list, expected);
}

#[test]
fn links_are_never_followed() {
    let sandbox = Sandbox::new("links");
    let secret = sandbox.root.join("secret");
    fs::create_dir(&secret).unwrap();
    fs::write(secret.join("file"), "x\n").unwrap();
    symlink(&secret, sandbox.project.join("out")).unwrap();
    symlink(&secret, sandbox.project.join("removed")).unwrap();
    // `out/file` now has the same content as the file behind the old link. If the
    // link were followed, it would look unchanged.
    let list = changes(
        &sandbox,
        "rm out removed; mkdir out; echo x > out/file; ln -s ../secret new-link; \
         ln -s /etc/passwd .gitignore",
    );
    let shown = secret.display().to_string();
    let expected = [
        "5 files changed:".into(),
        "  A .gitignore -> /etc/passwd".into(),
        "  A new-link -> ../secret".into(),
        "  M out/ (was a link)".into(),
        "  A out/file".into(),
        format!("  D removed -> {shown}"),
    ];
    assert_eq!(list[1..], expected[1..]);
}

#[test]
fn names_cannot_disturb_the_terminal() {
    let sandbox = Sandbox::new("names");
    let list = changes(
        &sandbox,
        r#"touch "$(printf 'a\033[2J\nb')" "$(printf '\377')""#,
    );
    assert_eq!(
        list,
        ["2 files changed:", "  A a\\u{1b}[2J\\nb", "  A \\xff"]
    );
}

#[test]
fn nothing_changed_is_said_plainly() {
    let sandbox = Sandbox::new("nothing");
    let list = changes(&sandbox, "mkdir a");
    assert_eq!(list, ["Only folders changed:", "  A a/"]);
    // Nothing is left to decide, so the session closes by itself.
    let output = sandbox.run("cat old.txt > /dev/null; touch old.txt");
    let session = &sandbox.sessions()[0];
    assert_eq!(session.state, State::Discarded);
    assert!(!sandbox.upper().exists());
    let end = format!("No file changes.\nSession {} is closed", session.id);
    let messages = text(&output.stderr);
    assert!(messages.contains(&end), "{messages}");
}

#[test]
fn folders_that_cannot_be_read_are_reported() {
    let sandbox = Sandbox::new("unreadable");
    let list = changes(
        &sandbox,
        "mkdir closed; echo x > closed/x; chmod 000 closed; echo x > shut; chmod 000 shut",
    );
    // So that the sandbox can be removed.
    let closed = sandbox.upper().join("closed");
    fs::set_permissions(closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(list.contains(&"  A shut".into()), "{list:?}");
    let last = "Could not read closed, so changes in it are missing here.";
    assert_eq!(list.last().unwrap(), last);
}

#[test]
fn ignored_folders_and_git_data_are_one_row_each() {
    let sandbox = Sandbox::new("ignored");
    write(
        &sandbox,
        &["src/main.c", "modules/a", "modules/b", "dist/tracked"],
    );
    fs::write(
        sandbox.project.join(".gitignore"),
        "/target/\nmodules\ndist/\n*.log\n",
    )
    .unwrap();
    git(&sandbox, &["init", "-q", "-b", "main"]);
    git(&sandbox, &["add", "-f", "src", "dist", ".gitignore"]);
    git(&sandbox, &["commit", "-q", "-m", "start"]);
    let list = changes(
        &sandbox,
        "mkdir -p target/debug/deps src/target; for i in $(seq 1300); do : > target/debug/$i; done
         echo x > modules/a; rm modules/b; echo x > modules/c
         echo x > src/target/file; echo x > src/note.log; echo x > dist/tracked
         echo 'cache/' >> .gitignore; mkdir cache; echo x > cache/1; echo x > cache/2
         mkdir one; echo one/ > .git/info/exclude; echo x > one/file",
    );
    let expected = [
        "1,311 files changed:",
        // The project's own exclude file counts, not the agent's.
        "  M .git/info/exclude",
        "  M .gitignore",
        "  A cache/ (2 files, ignored by Git)",
        // Ignored by name, but the project tracks it.
        "  M dist/tracked",
        "  M modules/ (3 files, ignored by Git)",
        "  A one/file",
        "  A src/note.log",
        "  A src/target/file",
        "  A target/ (1,300 files, ignored by Git)",
    ];
    assert_eq!(list, expected);

    git(&sandbox, &["config", "user.name", "t"]);
    git(&sandbox, &["config", "user.email", "t@example.invalid"]);
    let list = changes(
        &sandbox,
        "git add -A; git commit -q -m new; echo x >> src/main.c",
    );
    assert!(list[1].starts_with("  M .git/ (") && list[1].ends_with(" files, Git data)"));
    assert_eq!(list[2..], ["  M src/main.c"]);
}

#[test]
fn ignore_rules_above_the_project_count() {
    let sandbox = Sandbox::new("above");
    let above = sandbox.project.parent().unwrap();
    fs::create_dir(above.join(".git")).unwrap();
    fs::write(above.join(".gitignore"), "shop/out/\n").unwrap();
    let list = changes(&sandbox, "mkdir out; touch out/1 out/2");
    assert_eq!(
        list,
        ["2 files changed:", "  A out/ (2 files, ignored by Git)"]
    );
}

#[test]
fn settings_written_by_the_agent_are_not_run() {
    let sandbox = Sandbox::new("settings");
    git(&sandbox, &["init", "-q", "-b", "main"]);
    let marker = sandbox.root.join("ran");
    let script = format!(
        "printf '#!/bin/sh\\ntouch {}\\n' > hook; chmod 755 hook; \
         git config core.fsmonitor \"$PWD/hook\"; mkdir d; touch d/1 d/2; echo d/ > .gitignore",
        marker.display()
    );
    let list = changes(&sandbox, &script);
    assert!(
        list.contains(&"  A d/ (2 files, ignored by Git)".into()),
        "{list:?}"
    );
    assert!(!marker.exists());
}

#[test]
fn without_git_every_file_is_listed() {
    let sandbox = Sandbox::new("no-git");
    assert!(
        sandbox
            .run("mkdir d; touch d/1 d/2; echo d/ > .gitignore")
            .status
            .success()
    );
    let output = sandbox
        .recorder(&["review"])
        .env("PATH", "/nowhere")
        .output()
        .unwrap();
    let list: Vec<_> = text(&output.stdout).lines().skip(1).take(4).collect();
    assert_eq!(
        list,
        ["3 files changed:", "  A .gitignore", "  A d/1", "  A d/2"]
    );
}

#[test]
fn a_long_list_is_cut_after_a_run_but_not_in_a_review() {
    let sandbox = Sandbox::new("long");
    let output = sandbox.run("for i in $(seq 100); do : > $i; done");
    let id = sandbox.sessions()[0].id.clone();
    let messages = text(&output.stderr);
    assert_eq!(
        messages
            .lines()
            .filter(|line| line.starts_with("  A "))
            .count(),
        40
    );
    assert!(messages.contains(&format!("  ... and 60 more. See `recorder review {id}`.")));
    assert_eq!(review(&sandbox).len(), 101);
}

#[test]
fn a_session_is_chosen_by_id_or_the_newest_pending_one() {
    let sandbox = Sandbox::new("chosen");
    let show = |args: &[&str]| {
        let output = sandbox.recorder(args).output().unwrap();
        (
            output.status.code(),
            text(&output.stdout).to_owned(),
            text(&output.stderr).to_owned(),
        )
    };
    assert_eq!(show(&["review"]).1, "No session is pending.\n");
    sandbox.run("touch first");
    let first = sandbox.sessions()[0].id.clone();
    sandbox.run("touch second");
    assert!(show(&["review"]).1.contains("A second"));
    assert!(show(&["review", &first]).1.contains("A first"));

    let mut session = sandbox.store().session(&first).unwrap();
    let (code, _, errors) = show(&["review", &first]);
    assert!(code == Some(125) && errors.contains("in use"), "{errors}");
    session.set_state(State::Discarded).unwrap();
    drop(session);
    assert!(show(&["review", &first]).1.contains("were discarded"));
    let (code, _, errors) = show(&["review", "../x"]);
    assert!(
        code == Some(125) && errors.contains("not a session ID"),
        "{errors}"
    );
}
