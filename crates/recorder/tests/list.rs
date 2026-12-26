//! Runs the real program with its state in a temporary directory.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use recorder_core::session::{State, Store};

struct StateHome(PathBuf);

impl StateHome {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("recorder-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn list(&self) -> Output {
        Command::new(env!("CARGO_BIN_EXE_recorder"))
            .arg("list")
            .env("XDG_STATE_HOME", &self.0)
            .env("HOME", "/home/joe")
            .output()
            .unwrap()
    }
}

impl Drop for StateHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn an_empty_list_says_so() {
    let state = StateHome::new("empty");
    let output = state.list();
    assert!(output.status.success());
    assert_eq!(text(&output.stdout), "No sessions yet.\n");
}

#[test]
fn sessions_are_listed_with_safe_text() {
    let state = StateHome::new("listed");
    let store = Store::open(&state.0.join("recorder")).unwrap();
    let project = Path::new("/home/joe/code/shop\x1b[2J");
    let mut session = store
        .create(&["claude".into(), "a\nb".into()], project)
        .unwrap();
    let id = session.meta().id.clone();
    let expected = |shown: &str| {
        let head = "ID    STATE      STARTED      COMMAND\n";
        format!("{head}{id}  {shown:<9}  just now     claude a\\nb in ~/code/shop\\u{{1b}}[2J\n")
    };
    assert_eq!(text(&state.list().stdout), expected("running"));
    session.set_state(State::Pending).unwrap();
    session.set_state(State::Discarded).unwrap();
    assert_eq!(text(&state.list().stdout), expected("discarded"));
}

#[test]
fn a_damaged_session_is_reported_next_to_the_good_ones() {
    let state = StateHome::new("damaged");
    let store = Store::open(&state.0.join("recorder")).unwrap();
    let good = store.create(&["claude".into()], Path::new("/p")).unwrap();
    let bad = store.create(&["claude".into()], Path::new("/p")).unwrap();
    fs::write(bad.dir().join("meta.json"), "{").unwrap();
    let output = state.list();
    assert!(output.status.success());
    assert!(text(&output.stdout).contains(&good.meta().id));
    let errors = text(&output.stderr);
    assert!(errors.contains(&bad.meta().id) && errors.contains("not a valid session file"));
}
