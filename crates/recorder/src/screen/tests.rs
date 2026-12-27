#![allow(clippy::panic, clippy::unwrap_used)]

use std::fs::{self, File};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use nix::fcntl::OFlag;
use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
use nix::sys::termios::tcgetattr;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};
use recorder_core::changes::{self, Change, Kind, Node};
use recorder_core::summary::{self, Group};

use super::*;

/// A project and what an agent changed in it, in a temporary directory.
struct Files {
    root: PathBuf,
    list: ChangeList,
}

impl Files {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("screen-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for side in ["old", "new"] {
            fs::create_dir(root.join(side)).unwrap();
        }
        let list = ChangeList::default();
        Self { root, list }
    }

    fn write(&self, side: &str, path: &str, content: impl AsRef<[u8]>) {
        let path = self.root.join(side).join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn compare(&mut self) {
        self.list = changes::read(&self.root.join("old"), &self.root.join("new")).unwrap();
    }

    fn rows(&self) -> Vec<Row<'_>> {
        let [old, new, scratch] = ["old", "new", "scratch"].map(|name| self.root.join(name));
        summary::rows(&self.list, &old, &new, &scratch)
    }

    fn show(&self, rows: &[Row], test: impl FnOnce(&mut Shown)) {
        self.show_with(rows, Vec::new(), true, test);
    }

    fn show_with(
        &self,
        rows: &[Row],
        notices: Vec<String>,
        colours: bool,
        test: impl FnOnce(&mut Shown),
    ) {
        let subject = Subject {
            id: "7f3a",
            command: "claude".into(),
            project: "~/code/shop",
            lasted: Some(Duration::from_secs(14 * 60)),
            files: crate::report::total(&self.list),
            commands: "6 commands from Claude".into(),
            notices,
            rows,
            list: &self.list,
            old: &self.root.join("old"),
            new: &self.root.join("new"),
        };
        test(&mut Shown {
            view: View::new(&subject, colours),
            subject: &subject,
            size: (120, 40),
        });
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Shown<'a> {
    view: View<'a>,
    subject: &'a Subject<'a>,
    size: (u16, u16),
}

impl Shown<'_> {
    fn draw_once(&mut self) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        terminal.draw(|frame| self.view.draw(frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// Draws until everything that is visible has been read.
    fn buffer(&mut self) -> Buffer {
        loop {
            let buffer = self.draw_once();
            if !self.view.is_reading() {
                return buffer;
            }
            let wanted = self.view.wanted();
            for row in wanted.detail.into_iter().chain(wanted.visible) {
                let detail = detail::read(self.subject, &self.subject.rows[row]);
                self.view.receive(Done { row, detail });
            }
        }
    }

    fn text(&mut self) -> String {
        text(&self.buffer())
    }

    fn press(&mut self, key: KeyCode) -> Option<Answer> {
        self.buffer();
        self.view.key(KeyEvent::new(key, KeyModifiers::NONE))
    }

    fn types(&mut self, keys: &str) -> Option<Answer> {
        keys.chars().find_map(|c| {
            self.press(match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            })
        })
    }

    #[track_caller]
    fn has(&mut self, expected: &[&str]) {
        let text = self.text();
        for expected in expected {
            assert!(text.contains(expected), "no {expected:?} in\n{text}");
        }
    }

    #[track_caller]
    fn lacks(&mut self, unexpected: &str) {
        let text = self.text();
        assert!(!text.contains(unexpected), "{unexpected:?} in\n{text}");
    }
}

fn text(buffer: &Buffer) -> String {
    let lines = buffer.content().chunks(buffer.area().width.into());
    lines
        .map(|line| {
            let line: String = line.iter().map(|cell| cell.symbol()).collect();
            line.trim_end().to_owned() + "\n"
        })
        .collect()
}

fn shop(name: &str) -> Files {
    let mut files = Files::new(name);
    let old: Vec<String> = (1..=60).map(|i| format!("line {i}\n")).collect();
    let mut new = old.clone();
    new[40] = "line forty-one\n".into();
    new.push("last".into());
    files.write("old", "src/cart.rs", old.concat());
    files.write("new", "src/cart.rs", new.concat());
    files.write("new", "src/tax.rs", "one\n\ttwo\n");
    files.compare();
    files
}

#[test]
fn list_and_diff_are_side_by_side_in_a_wide_window() {
    let files = shop("wide");
    files.show(&files.rows(), |shown| {
        shown.size = (100, 16);
        let expected = "
 Session 7f3a · claude · ~/code/shop · 14 min
 2 files changed · 6 commands from Claude
┌ Files ───────────────────────────────┐┌ src/cart.rs ─────────────────────────────────────────────┐
│M src/cart.rs                    +2 -1││···                                                       │
│A src/tax.rs                        +2││38   line 38                                              │
│                                      ││39   line 39                                              │
│                                      ││40   line 40                                              │
│                                      ││41 - line 41                                              │
│                                      ││41 + line forty-one                                       │
│                                      ││42   line 42                                              │
│                                      ││43   line 43                                              │
│                                      ││44   line 44                                              │
│                                      ││···                                                       │
│                                      ││58   line 58                                              │
└──────────────────────────────────────┘└──────────────────────────────────────────── 1-10 of 15 ──┘
 Enter open   k keep all   d discard all   q decide later
";
        let text = shown.text();
        // The exact place of the position does not matter.
        let (text, expected) = (text.lines(), expected.trim_start_matches('\n').lines());
        for (line, expected) in text.zip(expected) {
            if expected.starts_with('└') {
                assert!(line.contains(" 1-11 of 15 "), "{line}");
            } else {
                assert_eq!(line, expected);
            }
        }
        shown.press(KeyCode::Down);
        shown.has(&["┌ src/tax.rs ─", "│1 + one ", "│2 +     two "]);
    });
}

#[test]
fn a_narrow_window_shows_one_of_them() {
    let files = shop("narrow");
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        shown.has(&["┌ Files ", "M src/cart.rs", "Enter open"]);
        shown.lacks("line 41");
        shown.press(KeyCode::Enter);
        shown.has(&["┌ src/cart.rs ", "41 - line 41", "Esc back"]);
        shown.has(&["61 + last", "(no line break at the end)"]);
        shown.lacks("┌ Files ");
        // The keys now move the diff, not the list.
        shown.press(KeyCode::Down);
        shown.has(&["┌ src/cart.rs "]);
        shown.press(KeyCode::Esc);
        shown.has(&["┌ Files "]);
    });
}

#[test]
fn a_tiny_window_only_lets_the_user_leave() {
    let files = shop("tiny");
    files.show(&files.rows(), |shown| {
        for size in [(63, 40), (120, 13), (10, 3), (1, 1)] {
            shown.size = (120, 40);
            shown.types("d");
            shown.size = size;
            assert_eq!(shown.types("discard\n"), None);
            assert_eq!(shown.types("keep\n"), None);
            assert_eq!(shown.types("q"), Some(Answer::Later));
            shown.size = (120, 40);
            // Nothing that was typed blindly counts.
            shown.has(&["> "]);
            shown.lacks("> d");
            shown.press(KeyCode::Esc);
        }
        shown.size = (40, 5);
        shown.has(&["Make the window larger, or press q to"]);
    });
}

#[test]
fn only_a_typed_word_keeps_or_discards() {
    let files = shop("question");
    files.show(&files.rows(), |shown| {
        assert_eq!(shown.types("k"), None);
        shown.has(&[
            "┌ Keep ",
            "~/code/shop",
            "2 files changed.",
            "Type \"keep\"",
        ]);
        assert_eq!(shown.types("\n"), None);
        assert_eq!(shown.types("discard\n"), None);
        shown.has(&["That was not \"keep\""]);
        // Within the question, q is only a letter.
        assert_eq!(shown.types("Keep\nkeep keep\nkq\nq\n"), None);
        shown.press(KeyCode::Esc);
        shown.lacks("┌ Keep ");
        assert_eq!(shown.types("k"), None);
        shown.lacks("That was not");
        shown.types("kex");
        shown.press(KeyCode::Backspace);
        assert_eq!(shown.types("ep\n"), Some(Answer::Keep));
    });
    files.show(&files.rows(), |shown| {
        assert_eq!(shown.types("d"), None);
        shown.has(&["┌ Discard ", "session 7f3a for good", "Type \"discard\""]);
        assert_eq!(shown.types("keep\n"), None);
        assert_eq!(shown.types("discard\n"), Some(Answer::Discard));
    });
    // Text that was meant for the agent decides nothing.
    for pasted in ["keep\n", "discard\n", "please keep\n", "\n\n\n"] {
        files.show(&files.rows(), |shown| {
            assert_eq!(shown.types(pasted), None, "{pasted}");
        });
    }
}

#[test]
fn control_keys_only_leave() {
    let files = shop("control");
    files.show(&files.rows(), |shown| {
        let key = |c, modifiers| KeyEvent::new(KeyCode::Char(c), modifiers);
        for c in ['k', 'd', 'q', 'z', '\\'] {
            assert_eq!(shown.view.key(key(c, KeyModifiers::CONTROL)), None);
            assert_eq!(shown.view.key(key(c, KeyModifiers::ALT)), None);
        }
        shown.lacks("Type \"");
        let interrupt = key('c', KeyModifiers::CONTROL);
        assert_eq!(shown.view.key(interrupt), Some(Answer::Later));
        shown.types("dis");
        assert_eq!(shown.view.key(interrupt), Some(Answer::Later));
    });
}

#[test]
fn colours_can_be_turned_off() {
    let files = shop("colours");
    for colours in [true, false] {
        files.show_with(&files.rows(), Vec::new(), colours, |shown| {
            let buffer = shown.buffer();
            let coloured = |cell: &&ratatui::buffer::Cell| cell.fg != Color::Reset;
            let count = buffer.content().iter().filter(coloured).count();
            assert_eq!(count > 0, colours);
            // Neither theme can make these unreadable.
            let backgrounds = buffer.content().iter().all(|cell| cell.bg == Color::Reset);
            assert!(backgrounds);
            let selected = buffer.cell((5, 3)).unwrap();
            assert!(selected.modifier.contains(Modifier::REVERSED));
        });
    }
}

#[test]
fn names_and_contents_cannot_alter_the_screen() {
    let mut files = Files::new("hostile");
    let evil = "\x1b[2J\x1b]0;x\x07\u{202e}\u{9b}1m\r";
    files.write(
        "new",
        &format!("a{evil}\nb"),
        format!("x{evil}y\n\u{e0041}\n"),
    );
    files.write("new", &format!("{}end.rs", "long/".repeat(30)), "");
    files.write(
        "new",
        &format!("{}/end.rs", "日本".repeat(20)),
        "日本\n".repeat(3),
    );
    symlink(evil, files.root.join("new/link")).unwrap();
    files.compare();
    files.show(&files.rows(), |shown| {
        for size in [(120, 40), (80, 24), (64, 14)] {
            shown.size = size;
            for _ in 0..files.rows().len() {
                for key in [KeyCode::Enter, KeyCode::Right, KeyCode::Esc, KeyCode::Down] {
                    let text = shown.text();
                    let bad = |c: char| c != '\n' && (c.is_control() || c == '\u{202e}');
                    assert!(!text.contains(bad), "{text:?}");
                    shown.press(key);
                }
            }
            shown.press(KeyCode::Home);
        }
    });
}

/// Opens the only change and returns what is shown for it.
fn detail_of(files: &Files) -> String {
    let mut text = String::new();
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        shown.press(KeyCode::Enter);
        text = shown.text();
    });
    text
}

#[test]
fn every_kind_of_change_is_explained() {
    let case = |name: &str, prepare: &dyn Fn(&mut Files), expected: &[&str]| {
        let mut files = Files::new(name);
        prepare(&mut files);
        if files.list.is_empty() {
            files.compare();
        }
        let text = detail_of(&files);
        for expected in expected {
            assert!(text.contains(expected), "no {expected:?} in\n{text}");
        }
    };
    case(
        "binary",
        &|files| {
            files.write("old", "logo", [0; 1500]);
            files.write("new", "logo", [0; 20]);
        },
        &[
            "Not a text file.",
            "Before: 1,500 bytes",
            "After:  20 bytes",
        ],
    );
    case(
        "large",
        &|files| files.write("new", "data", vec![b'x'; 3_000_000]),
        &["Too large to compare here.", "After:  3,000,000 bytes"],
    );
    case(
        "mode",
        &|files| {
            for (side, mode) in [("old", 0o644), ("new", 0o755)] {
                files.write(side, "run.sh", "x\n");
                let path = files.root.join(side).join("run.sh");
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
        },
        &["mode 644 to 755", "The content is the same."],
    );
    case(
        "link",
        &|files| {
            symlink("releases/1", files.root.join("old/current")).unwrap();
            symlink("releases/2", files.root.join("new/current")).unwrap();
        },
        &[
            "Before: a link to releases/1",
            "After:  a link to releases/2",
        ],
    );
    case(
        "empty",
        &|files| files.write("new", "x", ""),
        &["The file is empty."],
    );
    case(
        "folder",
        &|files| fs::create_dir(files.root.join("new/logs")).unwrap(),
        &["A new, empty folder."],
    );
    case(
        "unreadable",
        &|files| {
            files.write("new", "shut", "x\n");
            let path = files.root.join("new/shut");
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        },
        &["Its content cannot be read", "Permission denied"],
    );
    case(
        "deleted",
        &|files| {
            files.write("old", "gone/a", "x");
            files.write("old", "gone/b/c", "x");
            files.list.changes.push(Change {
                path: "gone".into(),
                kind: Kind::Deleted,
                node: Node::Directory,
                was: None,
                mode: None,
                files: 2,
            });
        },
        &["┌ gone/ ", "2 files", "D gone/a", "D gone/b/c"],
    );
}

#[test]
fn a_folder_in_one_row_lists_its_files() {
    let mut files = Files::new("group");
    for path in ["target/debug/a", "target/debug/b", "target/x", "zebra"] {
        files.write("new", path, "x\n");
    }
    files.compare();
    let last = files.list.changes.last().unwrap();
    let rows = [
        Row::Group {
            path: "target".into(),
            kind: Kind::Added,
            files: 3,
            group: Group::Ignored,
        },
        Row::Change(last),
    ];
    files.show(&rows, |shown| {
        shown.size = (80, 24);
        shown.has(&["A target/ (3 files, ignored by Git)", "A zebra"]);
        shown.press(KeyCode::Enter);
        shown.has(&["3 files, ignored by Git", "A target/debug/a", "A target/x"]);
        shown.lacks("zebra");
        // Folders only show in the paths of their contents.
        shown.lacks("A target/debug/ ");
    });
}

#[test]
fn long_lines_and_paths_can_be_seen_in_full() {
    let mut files = Files::new("long");
    let path = format!("{}end.rs", "folder/".repeat(12));
    let line = format!("start {} finish\n", "-".repeat(120));
    files.write("new", &path, &line);
    files.compare();
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        shown.has(&["folder/end.rs", "A …"]);
        shown.press(KeyCode::Enter);
        shown.has(&["│    folder/folder/", "1 + start ---", "›│"]);
        for _ in 0..40 {
            shown.press(KeyCode::Right);
        }
        shown.has(&[" finish ", " from column "]);
        shown.lacks("›");
        for _ in 0..40 {
            shown.press(KeyCode::Left);
        }
        shown.has(&["1 + start ---"]);
        shown.lacks(" from column ");
    });
}

#[test]
fn notices_come_first_but_leave_room() {
    let files = shop("notices");
    let notices = vec!["Keep was interrupted.".into(), "word ".repeat(200)];
    files.show_with(&files.rows(), notices, true, |shown| {
        shown.size = (80, 24);
        let text = shown.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[2], " Keep was interrupted.");
        assert!(lines[7].ends_with("…"), "{text}");
        assert!(lines[8].starts_with("┌ Files "), "{text}");
    });
}

#[test]
fn a_list_that_could_not_be_read_can_still_be_decided_on() {
    let mut files = Files::new("nothing");
    files.list.unreadable.push("closed".into());
    files.show(&[], |shown| {
        shown.has(&["No file changes", "Nothing could be read."]);
        for key in [KeyCode::Enter, KeyCode::Down, KeyCode::End, KeyCode::Up] {
            assert_eq!(shown.press(key), None);
        }
        assert_eq!(shown.types("ddiscard\n"), Some(Answer::Discard));
    });
}

#[test]
fn a_very_long_list_only_reads_what_is_visible() {
    let mut files = Files::new("many");
    files.list.changes = (0..50_000)
        .map(|i| Change {
            path: format!("f{i:05}").into(),
            kind: Kind::Added,
            node: Node::File,
            was: None,
            mode: None,
            files: 1,
        })
        .collect();
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        shown.has(&["50,000 files changed", "A f00000", " 1-19 of 50,000 "]);
        shown.press(KeyCode::End);
        shown.has(&["A f49999", " 49,982-50,000 of 50,000 "]);
        shown.press(KeyCode::PageUp);
        assert_eq!(shown.view.wanted().visible.len(), 19);
        shown.press(KeyCode::Home);
        shown.has(&["A f00000"]);
    });
}

#[test]
fn a_slow_diff_does_not_block_the_list() {
    let files = shop("slow");
    files.show(&files.rows(), |shown| {
        let text = text(&shown.draw_once());
        assert!(text.contains("Reading...") && text.contains("A src/tax.rs"));
        // It arrives after the user has moved on.
        let detail = detail::read(shown.subject, &shown.subject.rows[0]);
        shown.view.key(KeyCode::Down.into());
        shown.view.receive(Done { row: 0, detail });
        assert!(self::text(&shown.draw_once()).contains("Reading..."));
        assert_eq!(shown.view.wanted().detail, Some(1));
        shown.has(&["│1 + one "]);
    });
}

#[test]
fn the_thread_answers_the_newest_request_and_ends() {
    let files = shop("thread");
    files.show(&files.rows(), |shown| {
        let subject = shown.subject;
        thread::scope(|scope| {
            let (wanted, requests) = channel();
            let (results, done) = channel();
            let request = |detail| detail::Wanted {
                detail,
                visible: 0..2,
            };
            wanted.send(request(Some(0))).unwrap();
            wanted.send(request(Some(1))).unwrap();
            scope.spawn(move || detail::work(subject, &requests, &results));
            let next = || done.recv_timeout(Duration::from_secs(20)).unwrap().row;
            assert_eq!((next(), next()), (1, 0));
            // The same again, as after a result that came too late.
            wanted.send(request(Some(1))).unwrap();
            assert_eq!(next(), 1);
            drop(wanted);
            assert!(done.recv().is_err());
        });
    });
}

#[test]
#[ignore = "started by the test below, in a terminal of its own"]
fn panics_while_the_screen_is_open() {
    let hook = PanicHook::install();
    let result = catch_unwind(|| {
        let _open = Open::enter().unwrap();
        panic!("a bug in the drawing code");
    });
    drop(hook);
    assert!(result.is_err());
}

#[test]
fn a_panic_restores_the_terminal() {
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
    let before = tcgetattr(&slave).unwrap();
    let end = || Stdio::from(slave.try_clone().unwrap());
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "screen::tests::panics_while_the_screen_is_open"])
        .args(["--ignored", "--nocapture"])
        .stdin(end())
        .stdout(end())
        .stderr(end())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(before, tcgetattr(&slave).unwrap());
    drop(slave);
    let mut output = Vec::new();
    // Ends with an error, as the other side is closed.
    let _ = File::from(OwnedFd::from(master)).read_to_end(&mut output);
    let output = String::from_utf8_lossy(&output);
    let (_, after) = output.split_once("\x1b[?1049l").unwrap();
    assert!(after.contains("a bug in the drawing code"), "{output:?}");
}
