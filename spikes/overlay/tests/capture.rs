//! Every test works in its own directory under the system temp directory.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::libc;

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("overlay-spike-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let sandbox = Self { root };
        let p = sandbox.project();
        for dir in ["", "sub/deep", "replaced", "gone_dir", "moved_dir"] {
            fs::create_dir_all(p.join(dir)).unwrap();
        }
        for file in [
            "untouched.txt",
            "edit.txt",
            "delete.txt",
            "rename_me.txt",
            "script.sh",
            "sub/deep/old.txt",
            "replaced/old.txt",
            "gone_dir/a.txt",
            "moved_dir/m.txt",
        ] {
            fs::write(p.join(file), format!("original {file}\n")).unwrap();
        }
        fs::set_permissions(p.join("script.sh"), fs::Permissions::from_mode(0o644)).unwrap();
        symlink("edit.txt", p.join("link")).unwrap();
        sandbox
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn upper(&self) -> PathBuf {
        self.root.join("state/upper")
    }

    fn command(&self, script: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_overlay-spike"));
        command.arg(self.project()).arg(self.root.join("state"));
        command.args(["sh", "-euc", script]);
        command
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // The kernel leaves `work/work` with mode 000, which blocks a plain removal.
        let inner = self.root.join("state/work/work");
        if inner.exists() {
            let _ = fs::set_permissions(&inner, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn walk(root: &Path, dir: &Path, visit: &mut dyn FnMut(String, &Path, &fs::Metadata)) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let name = path.strip_prefix(root).unwrap().display().to_string();
        visit(name, &path, &meta);
        if meta.is_dir() {
            walk(root, &path, visit);
        }
    }
}

/// Content plus every attribute that any write to the real directory would alter.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    let mut add = |name: String, path: &Path, m: &fs::Metadata| {
        let content = if m.is_symlink() {
            format!("-> {}", fs::read_link(path).unwrap().display())
        } else if m.is_file() {
            format!("{:?}", fs::read(path).unwrap())
        } else {
            String::new()
        };
        let times = (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
        all.insert(
            name,
            format!("{} {:o} {times:?} {content}", m.ino(), m.mode()),
        );
    };
    add(".".into(), root, &fs::symlink_metadata(root).unwrap());
    walk(root, root, &mut add);
    all
}

fn is_opaque(path: &Path) -> bool {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut value = [0u8; 8];
    // SAFETY: both strings end in NUL, and the length matches the buffer.
    let len = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            c"user.overlay.opaque".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    len == 1 && value[0] == b'y'
}

fn upper_changes(upper: &Path) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    walk(upper, upper, &mut |name, path, m| {
        let kind = if m.file_type().is_char_device() && m.rdev() == 0 {
            "whiteout".into()
        } else if m.is_symlink() {
            format!("link {}", fs::read_link(path).unwrap().display())
        } else if m.is_dir() {
            if is_opaque(path) {
                "dir opaque".into()
            } else {
                "dir".into()
            }
        } else {
            let text = fs::read_to_string(path).unwrap();
            format!(
                "file {:o} {}",
                m.mode() & 0o777,
                text.trim_end().replace('\n', "|")
            )
        };
        all.insert(name, kind);
    });
    all
}

#[test]
fn changes_land_in_upper_and_the_real_directory_is_untouched() {
    let sandbox = Sandbox::new("changes");
    let before = snapshot(&sandbox.project());
    let script = r#"
        umask 022
        test "$PWD" = "$(realpath .)"
        cat untouched.txt > /dev/null
        echo new > created.txt
        echo edited >> edit.txt
        rm delete.txt
        mv rename_me.txt renamed.txt
        chmod 755 script.sh
        ln -s /etc/hostname outside_link
        echo deep > sub/deep/added.txt
        rm -r replaced; mkdir replaced; echo fresh > replaced/fresh.txt
        rm -r gone_dir
        mv moved_dir moved_to
        mkdir empty
        # The command itself must see the merged result.
        test "$(cat edit.txt)" = "$(printf 'original edit.txt\nedited')"
        test ! -e delete.txt; test ! -e gone_dir; test ! -e replaced/old.txt
        test -e moved_to/m.txt; test -e sub/deep/old.txt
    "#;
    let status = sandbox.command(script).status().unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(
        before,
        snapshot(&sandbox.project()),
        "the real directory changed"
    );

    let mut changes = upper_changes(&sandbox.upper());
    for (name, kind) in &changes {
        println!("{name:<22} {kind}");
    }
    let edit = changes.remove("edit.txt").unwrap();
    assert!(edit.ends_with("original edit.txt|edited"), "{edit}");
    let expected = [
        ("created.txt", "file 644 new"),
        ("delete.txt", "whiteout"),
        ("empty", "dir"),
        ("gone_dir", "whiteout"),
        ("moved_dir", "whiteout"),
        ("moved_to", "dir"),
        ("outside_link", "link /etc/hostname"),
        ("rename_me.txt", "whiteout"),
        ("replaced", "dir opaque"),
        ("replaced/fresh.txt", "file 644 fresh"),
        ("script.sh", "file 755 original script.sh"),
        ("sub", "dir"),
        ("sub/deep", "dir"),
        ("sub/deep/added.txt", "file 644 deep"),
    ];
    for (name, kind) in expected {
        assert_eq!(changes.remove(name).as_deref(), Some(kind), "{name}");
    }
    for name in ["renamed.txt", "moved_to/m.txt"] {
        let kind = changes.remove(name).unwrap();
        assert!(
            kind.starts_with("file ") && kind.contains("original"),
            "{name}: {kind}"
        );
    }
    assert!(changes.is_empty(), "unexpected entries: {changes:?}");
}

#[test]
fn other_processes_see_the_original_while_the_command_runs() {
    let sandbox = Sandbox::new("outside");
    let before = snapshot(&sandbox.project());
    let script = "echo new > created.txt; rm delete.txt; echo ready; read go; test -e created.txt";
    let mut child = sandbox
        .command(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The upper directory is visible from outside, so use it as the ready signal.
    let start = Instant::now();
    while !fs::symlink_metadata(sandbox.upper().join("delete.txt")).is_ok() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the command made no changes"
        );
        sleep(Duration::from_millis(10));
    }
    assert_eq!(before, snapshot(&sandbox.project()));
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(
        !mounts.contains(sandbox.project().to_str().unwrap()),
        "the mount leaked"
    );

    use std::io::Write;
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(before, snapshot(&sandbox.project()));
}

#[test]
fn the_command_keeps_the_users_identity_and_exit_status() {
    let sandbox = Sandbox::new("identity");
    let output = sandbox
        .command("id -u; id -g; grep CapEff /proc/self/status; exit 7")
        .output()
        .unwrap();
    let ids = |flag| Command::new("id").arg(flag).output().unwrap().stdout;
    let expected = [
        ids("-u"),
        ids("-g"),
        b"CapEff:\t0000000000000000\n".to_vec(),
    ]
    .concat();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&expected)
    );
    assert_eq!(output.status.code(), Some(7));
}

#[test]
fn changes_survive_a_killed_command() {
    let sandbox = Sandbox::new("killed");
    let before = snapshot(&sandbox.project());
    let status = sandbox
        .command("echo new > created.txt; kill -9 $$")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(137));
    assert_eq!(before, snapshot(&sandbox.project()));
    assert_eq!(
        fs::read_to_string(sandbox.upper().join("created.txt")).unwrap(),
        "new\n"
    );
}

#[test]
fn directories_outside_temp_are_refused() {
    let sandbox = Sandbox::new("refused");
    let output = Command::new(env!("CARGO_BIN_EXE_overlay-spike"))
        .arg("/usr")
        .arg(sandbox.root.join("state"))
        .arg("true")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&output.stderr).contains("only runs on temporary"));
    assert!(!sandbox.root.join("state").exists());
}
