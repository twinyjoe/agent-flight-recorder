//! Runs the real program with its state, home and project in a new temporary
//! directory.
#![allow(clippy::panic, clippy::unwrap_used, dead_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use nix::fcntl::OFlag;
use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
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
        // Git's background work could still change files after a test has listed
        // them.
        fs::create_dir_all(root.join("home")).unwrap();
        let settings = "[maintenance]\n\tauto = false\n";
        fs::write(root.join("home/.gitconfig"), settings).unwrap();
        Self { root, project }
    }

    pub fn store(&self) -> Store {
        Store::open(&self.root.join("state/recorder")).unwrap()
    }

    /// The recorder, without the helper, which is not installed everywhere.
    pub fn recorder(&self, args: &[&str]) -> Command {
        match args.split_first() {
            Some((&"run", rest)) => {
                self.recorder_with_commands(&[&["run", "--no-commands"], rest].concat())
            }
            _ => self.recorder_with_commands(args),
        }
    }

    pub fn recorder_with_commands(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_recorder"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("HOME", self.root.join("home"))
            // Text instead of the review screen, which has its own tests.
            .env("TERM", "dumb");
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

/// The end of every question.
pub const QUESTION: &str = "press Enter to ";

/// Opens both ends of a terminal. Unlike with `openpty`, no child process gets
/// the first one, so closing it here closes the terminal.
pub fn pseudo_terminal() -> (File, File) {
    let flags = OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
    let master = posix_openpt(flags).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave = File::options()
        .read(true)
        .write(true)
        .custom_flags(OFlag::O_NOCTTY.bits())
        .open(ptsname_r(&master).unwrap())
        .unwrap();
    (File::from(std::os::fd::OwnedFd::from(master)), slave)
}

/// The recorder in a terminal of its own.
pub struct Terminal {
    pub child: Child,
    pub keyboard: File,
    screen: Receiver<Vec<u8>>,
    pub seen: String,
}

impl Terminal {
    pub fn start(sandbox: &Sandbox, args: &[&str]) -> Self {
        Self::open(sandbox.recorder(args))
    }

    pub fn open(mut command: Command) -> Self {
        let (master, slave) = pseudo_terminal();
        let end = || Stdio::from(slave.try_clone().unwrap());
        let child = command
            .stdin(end())
            .stdout(end())
            .stderr(end())
            .spawn()
            .unwrap();
        let mut output = master.try_clone().unwrap();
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
            keyboard: master,
            screen,
            seen: String::new(),
        }
    }

    pub fn wait_for(&mut self, expected: &str) {
        while !self.seen.contains(expected) {
            match self.screen.recv_timeout(Duration::from_secs(20)) {
                Ok(block) => self.seen.push_str(&String::from_utf8_lossy(&block)),
                Err(_) => panic!("no {expected:?} in {:?}", self.seen),
            }
        }
    }

    pub fn answer(&mut self, line: &str) {
        self.wait_for(QUESTION);
        self.seen.clear();
        self.keyboard.write_all(line.as_bytes()).unwrap();
    }

    /// Waits for the end, and returns what the screen showed since the last
    /// answer.
    pub fn finish(&mut self) -> String {
        self.child.wait().unwrap();
        while let Ok(block) = self.screen.recv_timeout(Duration::from_millis(100)) {
            self.seen.push_str(&String::from_utf8_lossy(&block));
        }
        std::mem::take(&mut self.seen)
    }

    pub fn exit_code(&mut self) -> Option<i32> {
        self.child.wait().unwrap().code()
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
