//! Runs the real program with its state, home and project in a new temporary
//! directory.
#![allow(clippy::unwrap_used, dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use recorder_core::session::{Meta, Store};

pub struct Sandbox {
    pub root: PathBuf,
    pub project: PathBuf,
}

impl Sandbox {
    pub fn new(name: &str) -> Self {
        Self::with_project(name, "home/code/shop")
    }

    pub fn with_project(name: &str, project: &str) -> Self {
        let root = std::env::temp_dir().join(format!("recorder-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let project = root.join(project);
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("old.txt"), "old\n").unwrap();
        Self { root, project }
    }

    pub fn store(&self) -> Store {
        Store::open(&self.root.join("state/recorder")).unwrap()
    }

    pub fn recorder(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_recorder"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("HOME", self.root.join("home"));
        command
    }

    /// Runs a shell script as the agent.
    pub fn run(&self, script: &str) -> Output {
        self.recorder(&["run", "sh", "-c", script])
            .output()
            .unwrap()
    }

    pub fn sessions(&self) -> Vec<Meta> {
        let list = self.store().list().unwrap();
        list.into_iter()
            .map(|session| session.unwrap().meta)
            .collect()
    }

    pub fn upper(&self) -> PathBuf {
        let id = self.sessions()[0].id.clone();
        self.store().path().join(id).join("upper")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // The kernel leaves an overlay's `work/work` directory with mode 000.
        for session in fs::read_dir(self.store().path()).unwrap().flatten() {
            let inner = session.path().join("work/work");
            let _ = fs::set_permissions(inner, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

/// Every path with its content, mode and times.
pub fn snapshot(directory: &Path) -> BTreeMap<PathBuf, String> {
    let mut all = BTreeMap::new();
    let mut next = vec![directory.to_owned()];
    while let Some(path) = next.pop() {
        let m = fs::symlink_metadata(&path).unwrap();
        let content = if m.is_symlink() {
            format!("{:?}", fs::read_link(&path).unwrap())
        } else if m.is_dir() {
            next.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            String::new()
        } else {
            format!("{:?}", fs::read(&path).unwrap())
        };
        let times = (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
        all.insert(path, format!("{:o} {times:?} {content}", m.mode()));
    }
    all
}
