//! What happens when the helper does not work. Everything is in one test,
//! because a session changes settings of the whole program.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use recorder_common::message::BUILD_ID;
use recorder_core::Error;
use recorder_core::run::run;
use recorder_core::session::Store;

#[test]
fn without_a_working_helper_nothing_starts() {
    let root = std::env::temp_dir().join(format!("recorder-start-{}", std::process::id()));
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let store = Store::open(&root.join("state")).unwrap();
    let marker = root.join("started");
    let command = [OsString::from("touch"), marker.clone().into()];
    let start = |helper: &Path| {
        let session = run(&store, &project, &command, Some(helper), |_| {}, |_| {});
        assert!(!marker.exists());
        assert!(store.list().unwrap().is_empty());
        assert_eq!(fs::read_dir(store.path()).unwrap().count(), 0);
        session.unwrap_err()
    };

    let error = start(&root.join("missing"));
    assert!(matches!(error, Error::HelperMissing(_)), "{error}");

    let fake = root.join("fake");
    let with = |script: String| {
        fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        start(&fake)
    };
    let error = with("printf '\\001older' >&0".into());
    assert!(matches!(error, Error::HelperOutdated), "{error}");
    // It works at first, but then does not record the agent.
    let ready = format!("printf '\\001{BUILD_ID}' >&0");
    let error = with(ready.clone());
    assert!(matches!(error, Error::Helper { .. }), "{error}");
    let error = with(format!("{ready}; sleep 0.2; printf '\\002no room' >&0"));
    assert!(
        matches!(&error, Error::HelperFailed(reason) if reason == "no room"),
        "{error}"
    );
    fs::remove_dir_all(&root).unwrap();
}
