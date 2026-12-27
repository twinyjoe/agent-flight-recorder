use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::Instant;

use super::*;
use crate::changes;

/// The lines as in a patch, with their numbers. `~` stands for a missing line
/// break, and an empty line separates the hunks.
fn shown(text: &Text) -> String {
    let line = |line: &Line| {
        let sign = match line.kind {
            LineKind::Same => ' ',
            LineKind::Added => '+',
            LineKind::Removed => '-',
        };
        let end = if line.unfinished { "~" } else { "" };
        format!("{}{sign}{}{end}\n", line.number, line.text)
    };
    let hunk = |hunk: &Hunk| hunk.0.iter().map(line).collect::<String>();
    text.hunks.iter().map(hunk).collect::<Vec<_>>().join("\n")
}

fn diff(old: &str, new: &str) -> String {
    let text = text(old.as_bytes(), new.as_bytes());
    let count = |kind| {
        let lines = text.hunks.iter().flat_map(|hunk| &hunk.0);
        lines.filter(|line| line.kind == kind).count()
    };
    assert_eq!(text.added, count(LineKind::Added));
    assert_eq!(text.removed, count(LineKind::Removed));
    shown(&text)
}

#[test]
fn changes_have_context_and_line_numbers() {
    let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n";
    let new = old.replace("5\n", "five\nand\n").replace("14\n", "");
    let expected = "2 2\n3 3\n4 4\n5-5\n5+five\n6+and\n7 6\n8 7\n9 8\n\
                    \n12 11\n13 12\n14 13\n14-14\n";
    // `4\n` in `14\n` stays, so only whole lines were replaced.
    assert_eq!(diff(old, &new), expected);
    assert_eq!(diff(old, old), "");
    assert_eq!(diff("", "a\nb\n"), "1+a\n2+b\n");
    assert_eq!(diff("a\n", ""), "1-a\n");
}

#[test]
fn an_inserted_block_is_not_split() {
    let old = "fn a() {\n    x;\n}\n\nfn c() {\n    x;\n}\n";
    let new = "fn a() {\n    x;\n}\n\nfn b() {\n    x;\n}\n\nfn c() {\n    x;\n}\n";
    let added: Vec<_> = diff(old, new)
        .lines()
        .filter_map(|line| line.split_once('+').map(|(_, text)| text.to_owned()))
        .collect();
    assert_eq!(added, ["fn b() {", "    x;", "}", ""]);
}

#[test]
fn differences_that_are_hard_to_see_are_shown() {
    assert_eq!(diff("a\r\n", "a\n"), "1-a\\r\n1+a\n");
    assert_eq!(diff("a\nb", "a\nb\n"), "1 a\n2-b~\n2+b\n");
    assert_eq!(diff("a ", "a\u{200b}"), "1-a ~\n1+a\\u{200b}~\n");
    // The same everywhere, so it is no difference.
    assert_eq!(diff("a\r\nb\r\n", "a\r\nc\r\n"), "1 a\n2-b\n2+c\n");
    assert_eq!(diff("", "a\rb\n"), "1+a\\rb\n");
}

#[test]
fn content_cannot_alter_the_screen() {
    let new = "\x1b[2J\t|\u{202e}\\n\n";
    assert_eq!(diff("", new), "1+\\u{1b}[2J   |\\u{202e}\\n\n");
    let text = text(b"", b"caf\xe9\n");
    assert_eq!(shown(&text), "1+caf\\xe9\n");
}

#[test]
fn huge_changes_are_cut_but_counted() {
    let many = "x\n".repeat(LINES_MAX + 5);
    let all = text(b"", many.as_bytes());
    assert_eq!((all.added, all.cut), (LINES_MAX + 5, true));
    assert_eq!(all.hunks[0].0.len(), LINES_MAX);
    assert!(!text(b"", "x\n".repeat(LINES_MAX).as_bytes()).cut);

    let long = text(b"", "ä".repeat(LINE_LENGTH_MAX + 1).as_bytes());
    let line = &long.hunks[0].0[0];
    assert_eq!(
        (line.text.chars().count(), line.cut),
        (LINE_LENGTH_MAX, true)
    );
}

#[test]
fn a_hard_comparison_ends_in_time() {
    let lines = |seed: u64| -> String {
        let mut x = seed;
        let mut next = || {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            format!("{}\n", (x >> 33) % 50_000)
        };
        (0..200_000).map(|_| next()).collect()
    };
    let (old, new) = (lines(1), lines(2));
    let start = Instant::now();
    let text = text(old.as_bytes(), new.as_bytes());
    // Far above the limit, because this may be a busy machine.
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(200_000 - text.removed, 200_000 - text.added);
}

struct Folders(PathBuf);

impl Folders {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("diff-{}-{name}", std::process::id()));
        fs::create_dir_all(root.join("project")).unwrap();
        fs::create_dir_all(root.join("upper")).unwrap();
        Self(root)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn upper(&self) -> PathBuf {
        self.0.join("upper")
    }

    /// The diff of the only change.
    fn only(&self) -> Result<Diff> {
        let list = changes::read(&self.project(), &self.upper()).unwrap();
        let [change] = list.changes.as_slice() else {
            panic!("{list:?}");
        };
        read(&self.project(), &self.upper(), change)
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn deletion(node: Node) -> Change {
    Change {
        path: "x".into(),
        kind: Kind::Deleted,
        node,
        was: None,
        mode: None,
        files: 1,
    }
}

#[test]
fn both_versions_are_read() {
    let folders = Folders::new("versions");
    let (old, new) = (folders.project().join("x"), folders.upper().join("x"));
    let patch = |diff: Result<Diff>| match diff.unwrap() {
        Diff::Text(text) => shown(&text),
        other => panic!("{other:?}"),
    };
    fs::write(&new, "b\n").unwrap();
    assert_eq!(patch(folders.only()), "1+b\n");
    fs::write(&old, "a\n").unwrap();
    assert_eq!(patch(folders.only()), "1-a\n1+b\n");
    let deleted = read(&folders.project(), &folders.upper(), &deletion(Node::File));
    assert_eq!(patch(deleted), "1-a\n");
    // Only the mode.
    fs::write(&new, "a\n").unwrap();
    fs::set_permissions(&new, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(patch(folders.only()), "");
    // It was a link, so there is no old text, and the link is not followed.
    fs::remove_file(&old).unwrap();
    symlink("/etc/passwd", &old).unwrap();
    assert_eq!(patch(folders.only()), "1+a\n");
}

#[test]
fn other_kinds_are_described() {
    let folders = Folders::new("kinds");
    let (old, new) = (folders.project().join("x"), folders.upper().join("x"));
    fs::write(&new, "a\0b").unwrap();
    assert_eq!(folders.only().unwrap(), Diff::Binary(None, Some(3)));
    fs::write(&old, "text").unwrap();
    assert_eq!(folders.only().unwrap(), Diff::Binary(Some(4), Some(3)));

    let file = File::create(&new).unwrap();
    file.set_len(SIZE_MAX).unwrap();
    assert_eq!(
        folders.only().unwrap(),
        Diff::Binary(Some(4), Some(SIZE_MAX))
    );
    file.set_len(SIZE_MAX + 1).unwrap();
    assert_eq!(
        folders.only().unwrap(),
        Diff::Large(Some(4), Some(SIZE_MAX + 1))
    );

    fs::remove_file(&new).unwrap();
    symlink("new", &new).unwrap();
    assert_eq!(
        folders.only().unwrap(),
        Diff::Link(None, Some("new".into()))
    );
    fs::remove_file(&old).unwrap();
    symlink("old", &old).unwrap();
    let both = Diff::Link(Some("old".into()), Some("new".into()));
    assert_eq!(folders.only().unwrap(), both);
    let deleted = deletion(Node::Symlink("old".into()));
    let deleted = read(&folders.project(), &folders.upper(), &deleted);
    assert_eq!(deleted.unwrap(), Diff::Link(Some("old".into()), None));

    fs::remove_file(&new).unwrap();
    fs::create_dir(&new).unwrap();
    assert_eq!(folders.only().unwrap(), Diff::Nothing);
}

#[test]
fn what_cannot_be_read_is_an_error() {
    let folders = Folders::new("unreadable");
    let (project, upper) = (folders.project(), folders.upper());
    let file = deletion(Node::File);
    let error = |change: &Change| read(&project, &upper, change).unwrap_err().to_string();
    // The user has deleted it as well, or put something else there.
    assert!(error(&file).contains("read"), "{}", error(&file));
    symlink("/etc/passwd", project.join("x")).unwrap();
    error(&file);
    fs::remove_file(project.join("x")).unwrap();
    nix::unistd::mkfifo(&project.join("x"), Mode::S_IRWXU).unwrap();
    error(&file);
    // Also with a link further up.
    symlink("/etc", project.join("link")).unwrap();
    let mut below = deletion(Node::File);
    below.path = "link/passwd".into();
    error(&below);

    fs::write(upper.join("y"), "y").unwrap();
    fs::set_permissions(upper.join("y"), fs::Permissions::from_mode(0o000)).unwrap();
    let list = changes::read(&project, &upper).unwrap();
    assert!(read(&project, &upper, &list.changes[0]).is_err());
}

#[test]
fn a_deleted_folder_lists_its_files() {
    let folders = Folders::new("folder");
    let project = folders.project();
    fs::create_dir_all(project.join("d/b/empty")).unwrap();
    for name in ["d/c", "d/b/2", "d/b/1", "d/a", "other"] {
        fs::write(project.join(name), "").unwrap();
    }
    symlink("/etc", project.join("d/link")).unwrap();
    let files = |limit| deleted_files(&project, Path::new("d"), limit).unwrap();
    let expected = ["d/a", "d/b/1", "d/b/2", "d/c", "d/link"].map(PathBuf::from);
    assert_eq!(files(100), expected);
    assert_eq!(files(2), expected[..2]);
    assert!(
        deleted_files(&project, Path::new("gone"), 9)
            .unwrap()
            .is_empty()
    );
}
