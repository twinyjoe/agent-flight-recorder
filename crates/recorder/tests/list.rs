#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::path::Path;

use common::{Sandbox, text};
use recorder_core::session::State;

#[test]
fn an_empty_list_says_so() {
    let output = Sandbox::new("empty").recorder(&["list"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(text(&output.stdout), "No sessions yet.\n");
}

#[test]
fn sessions_are_listed_with_safe_text() {
    let sandbox = Sandbox::new("listed");
    let project = sandbox.root.join("home/code/shop\x1b[2J");
    let command = ["claude".into(), "a\nb".into()];
    let mut session = sandbox.store().create(&command, &project, false).unwrap();
    let id = session.meta().id.clone();
    let list = || sandbox.recorder(&["list"]).output().unwrap().stdout;
    let expected = |shown: &str| {
        let head = "ID    STATE      STARTED      COMMAND\n";
        format!("{head}{id}  {shown:<9}  just now     claude a\\nb in ~/code/shop\\u{{1b}}[2J\n")
    };
    assert_eq!(text(&list()), expected("running"));
    session.set_state(State::Pending).unwrap();
    session.set_state(State::Discarded).unwrap();
    assert_eq!(text(&list()), expected("discarded"));
}

#[test]
fn a_damaged_session_is_reported_next_to_the_good_ones() {
    let sandbox = Sandbox::new("damaged");
    let create = || {
        sandbox
            .store()
            .create(&["claude".into()], Path::new("/p"), false)
            .unwrap()
    };
    let (good, bad) = (create(), create());
    fs::write(bad.dir().join("meta.json"), "{").unwrap();
    let output = sandbox.recorder(&["list"]).output().unwrap();
    assert!(output.status.success());
    assert!(text(&output.stdout).contains(&good.meta().id));
    let errors = text(&output.stderr);
    assert!(errors.contains(&bad.meta().id) && errors.contains("not a valid session file"));
}
