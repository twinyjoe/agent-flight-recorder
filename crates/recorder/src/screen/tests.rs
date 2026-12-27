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
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::{Color, Modifier};
use recorder_core::changes::{self, Change, Kind, Node};
use recorder_core::log::{Command as Run, Log, Record};
use recorder_core::session::Timestamp;
use recorder_core::summary::{self, Group};

use super::theme::Depth;
use super::*;
use crate::commands::List;

const PLAIN: Theme = Theme {
    depth: Depth::None,
    light: false,
};
const DARK: Theme = Theme {
    depth: Depth::All,
    light: false,
};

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
        self.show_with(rows, Vec::new(), DARK, test);
    }

    fn show_with(
        &self,
        rows: &[Row],
        notices: Vec<String>,
        theme: Theme,
        test: impl FnOnce(&mut Shown),
    ) {
        self.show_all(rows, Err("commands not recorded"), notices, theme, test);
    }

    fn show_log(&self, log: &Log, test: impl FnOnce(&mut Shown)) {
        let commands = List::new(log, Path::new("/code/shop"), false);
        self.show_all(&self.rows(), Ok(commands), Vec::new(), DARK, test);
    }

    fn show_all(
        &self,
        rows: &[Row],
        commands: Result<List, &'static str>,
        notices: Vec<String>,
        theme: Theme,
        test: impl FnOnce(&mut Shown),
    ) {
        let subject = Subject {
            id: "7f3a",
            command: "claude".into(),
            project: "~/code/shop",
            lasted: Some(Duration::from_secs(14 * 60)),
            files: crate::report::total(&self.list),
            commands,
            notices,
            rows,
            list: &self.list,
            old: &self.root.join("old"),
            new: &self.root.join("new"),
        };
        test(&mut Shown {
            view: View::new(&subject, theme),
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
                let detail = detail::read(self.subject, row).0;
                self.view.receive(Done::Detail(row, detail));
            }
        }
    }

    /// The same, with the colours of the code.
    fn painted(&mut self) -> Buffer {
        self.buffer();
        let row = self.view.wanted().colours.unwrap();
        let mut painter = detail::read(self.subject, row).1.unwrap();
        while !painter.is_done() {
            let lines = painter.step();
            let done = Done::Colours(row, lines, painter.is_done());
            self.view.receive(done);
        }
        assert_eq!(self.view.wanted().colours, None);
        self.buffer()
    }

    /// Clicks on the first letter of a text.
    #[track_caller]
    fn click(&mut self, text: &str) -> Option<Answer> {
        let place = place(&self.buffer(), text);
        assert_eq!(self.mouse(DOWN, place), None);
        self.mouse(UP, place)
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) -> Option<Answer> {
        self.view.mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// Lets the time pass in which keep does not react.
    fn wait(&mut self) {
        self.buffer();
        thread::sleep(Duration::from_millis(450));
    }

    fn text(&mut self) -> String {
        text(&self.buffer())
    }

    /// The lines of the list or detail, without its borders.
    fn inside(&mut self) -> Vec<String> {
        let text = self.text();
        let lines = text.lines().filter_map(|line| line.strip_prefix('│'));
        lines
            .filter(|line| !line.contains("Agent Flight Recorder"))
            .map(|line| line.trim_end_matches(['│', '┃']).replacen('▸', " ", 1))
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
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

const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);

/// Where a text is, the last one if there are several.
#[track_caller]
fn place(buffer: &Buffer, wanted: &str) -> (u16, u16) {
    let all = text(buffer);
    let lines = all.lines().enumerate();
    let found = lines.filter_map(|(row, line)| {
        let column = line[..line.rfind(wanted)?].chars().count();
        Some((column as u16, row as u16))
    });
    let found = found.last();
    found.unwrap_or_else(|| panic!("no {wanted:?} in\n{all}"))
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
    files.show_with(&files.rows(), Vec::new(), PLAIN, |shown| {
        shown.size = (100, 16);
        let expected = "
 Session 7f3a · claude · ~/code/shop · 14 min
  Files  [Commands]  2 files changed · commands not recorded
╭ Files ───────────────────────────────╮╭ src/cart.rs ─────────────────────────────────────── Rust ╮
│▸ M src/cart.rs                  +2 -1││··· 37 unchanged lines ···································┃
│  A src/tax.rs                      +2││38   line 38                                              ┃
│                                      ││39   line 39                                              ┃
│                                      ││40   line 40                                              ┃
│                                      ││41 - line 41                                              ┃
│                                      ││41 + line forty-one                                       ┃
│                                      ││42   line 42                                              ┃
│                                      ││43   line 43                                              ┃
│                                      ││44   line 44                                              │
│                                      ││··· 13 unchanged lines ···································│
│                                      ││58   line 58                                              │
╰──────────────────────────────────────╯╰──────────────────────────────────────────── 1-11 of 15 ──╯
 Enter open  / filter  ? help  Tab other view          k keep all   d discard all   q decide later
";
        let text = shown.text();
        // The exact place of the position does not matter.
        let (text, expected) = (text.lines(), expected.trim_start_matches('\n').lines());
        for (line, expected) in text.zip(expected) {
            if expected.starts_with('╰') {
                assert!(line.contains(" 1-11 of 15 "), "{line}");
            } else {
                assert_eq!(line, expected);
            }
        }
        shown.press(KeyCode::Down);
        shown.has(&["╭ src/tax.rs ─", "│1 + one ", "│2 +     two "]);
    });
}

#[test]
fn a_narrow_window_shows_one_of_them() {
    let files = shop("narrow");
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        shown.has(&["╭ Files ", "M src/cart.rs", "Enter open"]);
        shown.lacks("line 41");
        shown.press(KeyCode::Enter);
        shown.has(&["╭ src/cart.rs ", "41 - line 41", "Esc back"]);
        shown.has(&["61 + last", "(no line break at the end)"]);
        shown.lacks("╭ Files ");
        // The keys now move the diff, not the list.
        shown.press(KeyCode::Down);
        shown.has(&["╭ src/cart.rs "]);
        shown.press(KeyCode::Esc);
        shown.has(&["╭ Files "]);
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
fn keep_asks_once_more() {
    let files = shop("question");
    files.show(&files.rows(), |shown| {
        assert_eq!(shown.types("k"), None);
        shown.has(&[
            "Keep all changes",
            "~/code/shop",
            " 2 files changed ",
            "Cancel    ",
            "Keep all ↵",
        ]);
        // Too early to have been meant for the question.
        assert_eq!(shown.types("\n"), None);
        shown.wait();
        shown.press(KeyCode::Esc);
        shown.lacks("Keep all changes");
        // The other button.
        for key in [
            KeyCode::Tab,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::BackTab,
        ] {
            shown.types("k");
            shown.press(key);
            shown.has(&["Cancel ↵"]);
            shown.wait();
            assert_eq!(shown.types("\n"), None);
            shown.lacks("Keep all changes");
        }
        // Whoever types on does not mean the question.
        shown.types("keep going");
        shown.wait();
        assert_eq!(shown.types("\n"), None);
        shown.lacks("Keep all changes");
        shown.types("k");
        shown.wait();
        assert_eq!(shown.types("\n"), Some(Answer::Keep));
    });
}

#[test]
fn only_a_typed_word_discards() {
    let files = shop("discard");
    files.show(&files.rows(), |shown| {
        assert_eq!(shown.types("d"), None);
        shown.has(&[
            "Discard all changes",
            "session 7f3a for good",
            "Type \"discard\"",
        ]);
        assert_eq!(shown.types("\n"), None);
        assert_eq!(shown.types("keep\n"), None);
        shown.has(&["That was not \"discard\""]);
        // Within the question, q is only a letter.
        assert_eq!(shown.types("Discard\ndiscard discard\nkq\nq\n"), None);
        shown.press(KeyCode::Esc);
        shown.lacks("Discard all changes");
        assert_eq!(shown.types("d"), None);
        shown.lacks("That was not");
        shown.types("disx");
        shown.press(KeyCode::Backspace);
        // The button needs the word as well.
        assert_eq!(shown.click("Discard all ↵"), None);
        shown.types("card");
        assert_eq!(shown.types("\n"), Some(Answer::Discard));
    });
    // Text that was meant for the agent decides nothing.
    for pasted in ["keep\n", "discard\n", "please keep\n", "ok\n", "\n\n\n"] {
        files.show(&files.rows(), |shown| {
            assert_eq!(shown.types(pasted), None, "{pasted}");
        });
    }
}

#[test]
fn the_mouse_can_do_everything() {
    let files = shop("mouse");
    files.show_log(&claude_log(), |shown| {
        shown.click("src/tax.rs");
        shown.has(&["╭ src/tax.rs ", "│1 + one "]);
        shown.click("Commands");
        shown.has(&["╭ Commands "]);
        // A row opens at once if there is nothing next to it.
        shown.click("ls -la");
        shown.has(&["╭ ls -la ", "Claude ran:"]);
        shown.click("previous");
        shown.has(&["╭ python3 -m unittest "]);
        shown.click("×");
        shown.has(&["╭ Commands "]);
        shown.click("+ Claude Code itself");
        shown.has(&["git secret-check"]);
        shown.click("Files");
        shown.click("? help");
        shown.has(&["Keys and mouse"]);
        // What is covered cannot be reached.
        shown.click("src/cart.rs");
        shown.has(&["Keys and mouse"]);
        shown.click("×");
        shown.lacks("Keys and mouse");
        shown.has(&["╭ src/tax.rs "]);
        shown.click("/ filter");
        shown.types("cart");
        shown.has(&["Filter: cart", "1 of 2 match"]);
        shown.click("Esc clear");
        shown.has(&["src/tax.rs"]);

        assert_eq!(shown.click("k keep all"), None);
        assert_eq!(shown.click("Cancel"), None);
        shown.lacks("Keep all changes");
        shown.click("k keep all");
        shown.wait();
        // Nothing happens if the button is let go somewhere else.
        let button = place(&shown.buffer(), "Keep all ↵");
        assert_eq!(shown.mouse(DOWN, button), None);
        assert_eq!(shown.mouse(UP, (0, 0)), None);
        assert_eq!(shown.mouse(UP, button), None);
        assert_eq!(shown.click("Keep all ↵"), Some(Answer::Keep));
        shown.click("×");
        shown.click("d discard all");
        assert_eq!(shown.types("discard"), None);
        assert_eq!(shown.click("Discard all ↵"), Some(Answer::Discard));
        shown.click("Cancel");
        assert_eq!(shown.click("q decide later"), Some(Answer::Later));
    });
}

#[test]
fn the_mouse_scrolls() {
    let mut files = Files::new("wheel");
    for i in 0..100 {
        files.write(
            "new",
            &format!("f{i:02}"),
            "x\n".repeat(if i == 0 { 90 } else { 1 }),
        );
    }
    files.compare();
    files.show(&files.rows(), |shown| {
        shown.size = (120, 24);
        shown.has(&["1-19 of 100", "1-19 of 90"]);
        let (list, detail) = ((5, 8), (80, 8));
        shown.mouse(MouseEventKind::ScrollDown, list);
        shown.mouse(MouseEventKind::ScrollDown, list);
        // The same file stays selected, although it cannot be seen.
        shown.has(&["7-25 of 100", "╭ f00 ", "1-19 of 90"]);
        shown.mouse(MouseEventKind::ScrollDown, detail);
        shown.has(&["7-25 of 100", "4-22 of 90"]);
        shown.mouse(MouseEventKind::ScrollUp, list);
        shown.has(&["4-22 of 100"]);
        // The keys go back to it.
        shown.press(KeyCode::Down);
        shown.has(&["╭ f01 ", "2-20 of 100"]);

        // The bars can be dragged, also from outside.
        let right = shown.size.0 * 40 / 100 - 1;
        shown.buffer();
        shown.mouse(DOWN, (right, 5));
        shown.mouse(DRAG, (right + 9, 23));
        shown.has(&["82-100 of 100"]);
        shown.mouse(DRAG, (right, 0));
        shown.mouse(UP, (right, 0));
        shown.has(&["1-19 of 100"]);
        shown.press(KeyCode::Home);
        shown.buffer();
        shown.mouse(DOWN, (119, 21));
        shown.has(&["72-90 of 90"]);
    });
}

#[test]
fn files_can_be_read_one_after_the_other() {
    let files = shop("next");
    files.show(&files.rows(), |shown| {
        shown.size = (80, 24);
        // Only while one is open.
        shown.types("n");
        shown.press(KeyCode::Enter);
        shown.has(&["╭ src/cart.rs ", "n next"]);
        shown.types("n");
        shown.has(&["╭ src/tax.rs ", "1 + one"]);
        shown.types("nnp");
        shown.has(&["╭ src/cart.rs "]);
        shown.types("?");
        // Closing the help does nothing else.
        assert_eq!(shown.types("q"), None);
        shown.has(&["╭ src/cart.rs "]);
        assert_eq!(shown.types("q"), Some(Answer::Later));
    });
}

#[test]
fn code_has_colours_as_in_an_editor() {
    let mut files = Files::new("code");
    let old = "/* one\nlet two */\nfn total() -> u32 {\n    sum(40)\n}\n";
    files.write("old", "a.rs", old);
    files.write("new", "a.rs", old.replace("40", "41 + tax()"));
    files.compare();
    files.show(&files.rows(), |shown| {
        let before = shown.buffer();
        let buffer = shown.painted();
        assert_eq!(text(&before), text(&buffer));
        let cell = |text: &str| buffer.cell(place(&buffer, text)).unwrap();
        // The comment began in the line before.
        assert_eq!(cell("let two").fg, cell("/* one").fg);
        let parts = ["let two", "fn", "total", "41", "+ tax"].map(|text| cell(text).fg);
        for (index, colour) in parts.iter().enumerate() {
            assert!(!parts[..index].contains(colour), "{index}");
        }
        // Only the part that has changed stands out.
        let line = place(&buffer, "- ");
        let same = buffer.cell((line.0 + 2, line.1)).unwrap().bg;
        assert_ne!(same, cell("40").bg);
        assert_ne!(same, Color::Reset);
        // To the end of the line.
        assert_eq!(same, buffer.cell((110, line.1)).unwrap().bg);
        assert_eq!(cell("total").bg, Color::Reset);
    });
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
    let log = claude_log();
    for depth in [Depth::None, Depth::Few, Depth::Many, Depth::All] {
        for light in [false, true] {
            let commands = List::new(&log, Path::new("/code/shop"), false);
            let theme = Theme { depth, light };
            files.show_all(&files.rows(), Ok(commands), Vec::new(), theme, |shown| {
                for keys in ["", "\t", "\n", "d", "discard"] {
                    for key in keys.chars() {
                        let key = match key {
                            '\t' => KeyCode::Tab,
                            '\n' => KeyCode::Enter,
                            key => KeyCode::Char(key),
                        };
                        shown.press(key);
                    }
                    let buffer = shown.buffer();
                    let cells = buffer.content().iter();
                    let coloured = cells.clone().any(|cell| cell.fg != Color::Reset);
                    assert_eq!(coloured, depth != Depth::None);
                    // The terminal's own text may not be readable on our colours.
                    let mut on_ours = cells.filter(|cell| cell.bg != Color::Reset);
                    let readable = |cell: &ratatui::buffer::Cell| {
                        cell.symbol() == " " || cell.fg != Color::Reset
                    };
                    assert!(on_ours.all(readable), "{depth:?}\n{}", text(&buffer));
                }
            });
        }
    }
    files.show_with(&files.rows(), Vec::new(), PLAIN, |shown| {
        let buffer = shown.buffer();
        let selected = buffer.cell(place(&buffer, "M src/cart.rs")).unwrap();
        assert!(selected.modifier.contains(Modifier::REVERSED));
    });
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
        &["╭ gone/ ", "2 files", "D gone/a", "D gone/b/c"],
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
    files.show_with(&files.rows(), notices, DARK, |shown| {
        shown.size = (80, 24);
        let text = shown.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[2], " Keep was interrupted.");
        assert!(lines[7].ends_with("…"), "{text}");
        assert!(lines[8].starts_with("╭ Files "), "{text}");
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
        let detail = detail::read(shown.subject, 0).0;
        shown.view.key(KeyCode::Down.into());
        shown.view.receive(Done::Detail(0, detail));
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
            let request = |detail, colours| detail::Wanted {
                detail,
                colours,
                visible: vec![0, 1],
            };
            wanted.send(request(Some(0), None)).unwrap();
            wanted.send(request(Some(1), None)).unwrap();
            scope.spawn(move || detail::work(subject, &requests, &results));
            let next = || done.recv_timeout(Duration::from_secs(20)).unwrap();
            let detail = || match next() {
                Done::Detail(row, _) => row,
                Done::Colours(row, ..) => panic!("colours of {row}"),
            };
            assert_eq!((detail(), detail()), (1, 0));
            // The same again, as after a result that came too late.
            wanted.send(request(Some(1), None)).unwrap();
            assert_eq!(detail(), 1);
            // Colours come in parts. For another row, the thread starts again.
            for row in [1, 0] {
                wanted.send(request(None, Some(row))).unwrap();
                if row == 0 {
                    assert_eq!(detail(), 0);
                }
                loop {
                    match next() {
                        Done::Colours(painted, _, last) => {
                            assert_eq!(painted, row);
                            if last {
                                break;
                            }
                        }
                        Done::Detail(row, _) => panic!("detail of {row}"),
                    }
                }
            }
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

const SECOND: u64 = 1_000_000_000;

/// Builds a log. Each command starts one second after the one before.
struct Script(Vec<Record>, u64);

impl Script {
    fn new() -> Self {
        Self(Vec::new(), 0)
    }

    fn start(&mut self, pid: u32, parent: u32, args: &[&str]) -> &mut Self {
        self.1 += SECOND;
        self.0.push(Record::Fork {
            time: self.1,
            pid,
            parent,
        });
        self.0.push(Record::Exec(Run {
            time: self.1,
            pid,
            parent,
            file: args[0].into(),
            args: args.iter().map(Into::into).collect(),
            cwd: "/code/shop".into(),
            file_cut: false,
            args_cut: false,
            args_unreadable: false,
            cwd_cut: false,
        }));
        self
    }

    fn end(&mut self, pid: u32, code: u8) -> &mut Self {
        self.0.push(Record::Exit {
            time: self.1 + SECOND / 2,
            pid,
            code: Some(code),
            signal: None,
        });
        self
    }

    fn log(&mut self) -> Log {
        Log {
            started_at: Timestamp::now(),
            records: std::mem::take(&mut self.0),
            lost: Some(Default::default()),
        }
    }
}

fn wrapped(command: &str) -> String {
    format!(
        "source /x/shell-snapshots/snapshot-bash-x.sh 2>/dev/null || true && eval '{command}' \
         < /dev/null && pwd -P >| /tmp/claude-x-cwd"
    )
}

/// Claude Code, two of Claude's commands, and two checks of its own.
fn claude_log() -> Log {
    let mut script = Script::new();
    script.start(1, 0, &["claude"]);
    script.start(2, 1, &["git", "status"]).end(2, 0);
    let first = wrapped("./check.sh;\necho done");
    script.start(3, 1, &["/bin/bash", "-c", &first]);
    script.start(4, 3, &["python3", "-m", "unittest"]).end(4, 1);
    script.end(3, 0);
    script.start(5, 1, &["git", "secret-check"]).end(5, 128);
    script.start(6, 1, &["/bin/bash", "-c", &wrapped("ls -la")]);
    script.end(6, 0).end(1, 0);
    script.log()
}

#[test]
fn commands_are_listed_with_those_of_claude_first() {
    let files = shop("commands");
    files.show_log(&claude_log(), |shown| {
        shown.size = (120, 24);
        let summary = "2 files changed · 2 commands from Claude started 1 program, 1 ended with an";
        shown.has(&[summary, "╭ Files "]);
        shown.press(KeyCode::Tab);
        shown.has(&["╭ Commands "]);
        let folded = [
            "    TIME  RESULT      LASTED  COMMAND",
            "    0:03  ok           1.5 s  ./check.sh;\\necho done",
            "    0:04  exit 1       0.5 s    python3 -m unittest",
            "    0:06  ok           0.5 s  ls -la",
            "  + Claude Code itself: 3 commands, 1 ended with an error",
        ];
        assert_eq!(shown.inside(), folded);
        // Nothing is left out: the last row opens the others.
        shown.press(KeyCode::End);
        shown.press(KeyCode::Enter);
        let lines = shown.inside();
        assert_eq!(lines[..4], folded[..4]);
        let rest = [
            "  - Claude Code itself: 3 commands, 1 ended with an error",
            "    0:01  ok           5.5 s  claude",
            "    0:02  ok           0.5 s    git status",
            "    0:05  exit 128     0.5 s    git secret-check",
        ];
        assert_eq!(lines[4..], rest);
        shown.press(KeyCode::Enter);
        assert_eq!(shown.inside(), folded);
        // Each view remembers its place.
        shown.press(KeyCode::Tab);
        shown.press(KeyCode::Down);
        shown.press(KeyCode::Tab);
        shown.press(KeyCode::Tab);
        shown.has(&["╭ src/tax.rs "]);
        // The question is the same from both.
        shown.press(KeyCode::Tab);
        shown.types("k");
        shown.wait();
        assert_eq!(shown.types("\n"), Some(Answer::Keep));
    });
}

#[test]
fn a_command_opens_with_everything_that_is_known() {
    let files = shop("command");
    files.show_log(&claude_log(), |shown| {
        shown.size = (80, 30);
        shown.press(KeyCode::Tab);
        shown.press(KeyCode::Enter);
        shown.has(&["╭ ./check.sh;", "Esc back"]);
        let lines = shown.inside();
        let expected = [
            " Result: ok after 1.5 s. Started at 0:03.",
            " Folder: /code/shop",
            " Program: /bin/bash",
            " Process: 3, started by 1",
            " Claude ran:",
            "   ./check.sh;",
            "   echo done",
            " Arguments:",
            "0/bin/bash",
            "1-c",
        ];
        let plain = |line: &String| line.replace("  ", " ");
        let found: Vec<_> = lines.iter().map(plain).collect();
        let wanted: Vec<_> = expected.iter().map(|line| plain(&(*line).into())).collect();
        assert!(found.len() > wanted.len(), "{lines:#?}");
        for (found, wanted) in found.iter().zip(&wanted) {
            assert_eq!(
                found.replace(' ', ""),
                wanted.replace(' ', ""),
                "{lines:#?}"
            );
        }
        // The script is there in full, on several lines.
        let script: String = lines[wanted.len()..].concat().replace(' ', "");
        assert!(script.contains("snapshot-bash-x.sh"), "{script}");
        assert!(script.ends_with("&&pwd-P>|/tmp/claude-x-cwd"), "{script}");
        shown.lacks("›");
        shown.press(KeyCode::Esc);
        shown.has(&["╭ Commands "]);
    });
}

#[test]
fn what_the_log_lacks_is_said() {
    let files = shop("lacks");
    let mut log = Script::new()
        .start(1, 0, &["make"])
        .start(2, 1, &["x"])
        .log();
    for record in &mut log.records {
        if let Record::Exec(command) = record {
            command.args_cut = command.pid == 1;
            command.args_unreadable = command.pid == 2;
            (command.cwd_cut, command.file_cut) = (true, true);
        }
    }
    files.show_log(&log, |shown| {
        shown.press(KeyCode::Tab);
        shown.press(KeyCode::Enter);
        shown.has(&["The log does not say how it ended.", "Started at 0:01."]);
        shown.has(&[
            "Folder: .../code/shop",
            "Program: make...",
            "too long to be recorded",
        ]);
        shown.press(KeyCode::Esc);
        shown.press(KeyCode::Down);
        shown.press(KeyCode::Enter);
        shown.has(&["The arguments are unknown."]);
    });
}

#[test]
fn a_session_without_commands_says_why() {
    let files = shop("no-commands");
    let case = |commands, expected: &str| {
        files.show_all(&files.rows(), commands, Vec::new(), DARK, |shown| {
            shown.press(KeyCode::Tab);
            shown.has(&[expected]);
            for key in [KeyCode::Enter, KeyCode::Down, KeyCode::End, KeyCode::Up] {
                assert_eq!(shown.press(key), None);
            }
            shown.types("/x\n");
            shown.has(&[expected]);
            assert_eq!(shown.types("ddiscard\n"), Some(Answer::Discard));
        });
    };
    let log = Script::new().log();
    let empty = List::new(&log, Path::new("/"), false);
    case(Ok(empty), "The log has no commands.");
    let reason = "The commands of this session were not recorded.";
    case(Err("commands not recorded"), reason);
    case(Err("commands unknown"), "The commands could not be read.");
}

#[test]
fn the_filter_searches_names() {
    let mut files = Files::new("filter");
    for path in [
        "src/Cart.rs",
        "src/tax.rs",
        "target/debug/cart.o",
        "target/x",
        "z",
    ] {
        files.write("new", path, "x\n");
    }
    files.compare();
    let all = &files.list.changes;
    let find = |name: &str| all.iter().find(|c| c.path.ends_with(name)).unwrap();
    let rows = [
        Row::Change(find("Cart.rs")),
        Row::Change(find("tax.rs")),
        Row::Group {
            path: "target".into(),
            kind: Kind::Added,
            files: 2,
            group: Group::Ignored,
        },
        Row::Change(find("z")),
    ];
    files.show(&rows, |shown| {
        shown.size = (80, 24);
        shown.press(KeyCode::Down);
        assert_eq!(shown.types("/ca"), None);
        shown.has(&[
            "Filter: ca ",
            "Enter done",
            "Files with \"ca\"",
            "2 of 4 match",
        ]);
        // The second is a folder that has such a file.
        shown.has(&["A src/Cart.rs", "A target/ (2 files"]);
        shown.lacks("tax.rs");
        // While typing, these are only letters.
        assert_eq!(shown.types("kdq"), None);
        shown.has(&["No file fits the filter.", "0 of 4 match"]);
        for _ in 0..3 {
            shown.press(KeyCode::Backspace);
        }
        shown.types("\n");
        shown.has(&["Files with \"ca\"", "Esc clear filter"]);
        // All changes are kept, not only the visible ones.
        shown.types("k");
        shown.has(&["This writes all changes", " 5 files changed "]);
        shown.press(KeyCode::Esc);
        shown.press(KeyCode::Down);
        shown.press(KeyCode::Enter);
        shown.has(&["╭ target/ ", "A target/debug/cart.o"]);
        shown.press(KeyCode::Esc);
        shown.press(KeyCode::Esc);
        // The same row stays selected.
        shown.has(&["tax.rs", "/ filter"]);
        shown.press(KeyCode::Enter);
        shown.has(&["╭ target/ "]);
        shown.press(KeyCode::Esc);
        shown.types("/zz");
        shown.press(KeyCode::Esc);
        shown.lacks("Filter");
        assert_eq!(shown.types("q"), Some(Answer::Later));
    });
}

#[test]
fn the_filter_also_finds_what_is_folded() {
    let files = shop("filter-commands");
    files.show_log(&claude_log(), |shown| {
        shown.press(KeyCode::Tab);
        shown.types("/SECRET\n");
        let lines = shown.inside();
        assert_eq!(lines.len(), 3, "{lines:#?}");
        assert!(lines[1].contains("- Claude Code itself"));
        assert!(lines[2].ends_with("git secret-check"));
        shown.has(&["1 of 6 match"]);
        shown.press(KeyCode::Down);
        shown.press(KeyCode::Enter);
        shown.has(&["╭ git secret-check ", "Result: exit 128"]);
        // The files have a filter of their own.
        shown.press(KeyCode::Tab);
        shown.has(&["src/cart.rs", "src/tax.rs"]);
    });
}

#[test]
fn arguments_cannot_alter_the_screen() {
    let files = shop("evil-command");
    let evil = "\x1b[2J\x1b]0;x\x07\u{202e}\u{9b}1m\r\nnext\t日本";
    let long = "x".repeat(5000);
    let deep: Vec<String> = (0..60).map(|i| format!("deep{i}")).collect();
    let mut script = Script::new();
    script.start(1, 0, &["bash", "-c", &wrapped(evil)]);
    script.start(2, 1, &[evil, evil, &long]).end(2, 1);
    for (pid, name) in (2..).zip(&deep) {
        script.start(pid + 1, pid, &[name]);
    }
    files.show_log(&script.log(), |shown| {
        shown.press(KeyCode::Tab);
        for size in [(120, 40), (80, 24), (64, 14)] {
            shown.size = size;
            shown.press(KeyCode::Home);
            for _ in 0..4 {
                for key in [KeyCode::Enter, KeyCode::End, KeyCode::Esc, KeyCode::Down] {
                    let text = shown.text();
                    let bad = |c: char| c != '\n' && (c.is_control() || c == '\u{202e}');
                    assert!(!text.contains(bad), "{text:?}");
                    shown.press(key);
                }
            }
        }
        shown.press(KeyCode::End);
        // However deep it is, its name is visible.
        shown.has(&["deep59"]);
        shown.types(&format!("/{evil}"));
        let text = shown.text();
        assert!(
            !text.contains('\u{202e}') && !text.contains('\x1b'),
            "{text}"
        );
    });
}

#[test]
fn a_replaced_command_is_explained() {
    let files = shop("replaced");
    let mut script = Script::new();
    script.start(1, 0, &["sh", "-c", "exec make"]);
    let mut log = script.log();
    let mut second = Script::new();
    second.start(1, 0, &["make"]).end(1, 0);
    log.records.extend(second.log().records.into_iter().skip(1));
    files.show_log(&log, |shown| {
        shown.press(KeyCode::Tab);
        shown.has(&["replaced"]);
        shown.press(KeyCode::Enter);
        shown.has(&["Its process went on to run the next program in the list"]);
    });
}

#[test]
fn a_very_long_list_of_commands_stays_usable() {
    let files = shop("many-commands");
    let mut script = Script::new();
    script.start(1, 0, &["make"]);
    for pid in 2..20_002 {
        script
            .start(pid, 1, &["cc", "-c", &format!("file{pid}.c")])
            .end(pid, 0);
    }
    files.show_log(&script.log(), |shown| {
        shown.size = (80, 24);
        shown.press(KeyCode::Tab);
        shown.has(&["20,001 commands", "1-18 of 20,001"]);
        shown.press(KeyCode::End);
        shown.has(&["file20001.c"]);
        shown.types("/file1999\n");
        shown.has(&["11 of 20,001 match", "file19999.c"]);
    });
}
