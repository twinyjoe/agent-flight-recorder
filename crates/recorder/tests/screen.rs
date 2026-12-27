//! The review screen in a real terminal, of which this file emulates as much as
//! the screen uses.
#![allow(clippy::panic, clippy::unwrap_used)]

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::{QUESTION, Sandbox, pseudo_terminal, snapshot};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{Termios, tcgetattr};
use nix::unistd::Pid;
use recorder_core::session::State;

/// A terminal window with the recorder in it.
struct Window {
    child: Child,
    terminal: File,
    /// Only to change the size.
    inside: File,
    settings: Termios,
    /// What was not understood yet.
    rest: Vec<u8>,
    normal: Page,
    screen: Page,
    on_screen: bool,
    /// Whether the program wants to know about the mouse.
    mouse: bool,
}

#[derive(Default)]
struct Page {
    lines: Vec<Vec<char>>,
    row: usize,
    column: usize,
}

impl Page {
    fn put(&mut self, c: char) {
        if self.lines.len() <= self.row {
            self.lines.resize(self.row + 1, Vec::new());
        }
        let line = &mut self.lines[self.row];
        if line.len() <= self.column {
            line.resize(self.column + 1, ' ');
        }
        line[self.column] = c;
        self.column += 1;
    }

    fn text(&self) -> String {
        let lines = self.lines.iter();
        let lines = lines.map(|line| line.iter().collect::<String>().trim_end().to_owned());
        lines.collect::<Vec<_>>().join("\n")
    }
}

const AGENT: [&str; 4] = [
    "run",
    "sh",
    "-c",
    "echo new > old.txt; echo x > added; mkdir d; echo y > d/f; exit 6",
];

const SIZE: (usize, usize) = (100, 24);

impl Window {
    fn open(sandbox: &Sandbox, args: &[&str]) -> Self {
        Self::with(sandbox, args, true, SIZE, |_| {})
    }

    /// With `own`, closing the window sends a signal, as with a real one.
    fn with(
        sandbox: &Sandbox,
        args: &[&str],
        own: bool,
        size: (usize, usize),
        change: impl FnOnce(&mut Command),
    ) -> Self {
        let (terminal, inside) = pseudo_terminal();
        resize(&inside, size);
        let recorder = sandbox.recorder(args);
        let mut command = Command::new("setsid");
        if own {
            command.arg("--ctty");
        }
        command
            .arg(recorder.get_program())
            .args(recorder.get_args());
        for (name, value) in recorder.get_envs() {
            command.env(name, value.unwrap());
        }
        let end = || Stdio::from(inside.try_clone().unwrap());
        command
            .current_dir(&sandbox.project)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .stdin(end())
            .stdout(end())
            .stderr(end());
        change(&mut command);
        Self {
            child: command.spawn().unwrap(),
            settings: tcgetattr(&terminal).unwrap(),
            terminal,
            inside,
            rest: Vec::new(),
            normal: Page::default(),
            screen: Page::default(),
            on_screen: false,
            mouse: false,
        }
    }

    /// Reads what the program has written. Returns whether there was anything
    /// within the time.
    fn read(&mut self, time: Duration) -> bool {
        let mut ready = [PollFd::new(self.terminal.as_fd(), PollFlags::POLLIN)];
        let time = PollTimeout::try_from(time).unwrap();
        if poll(&mut ready, time).unwrap() == 0 {
            return false;
        }
        let mut block = [0; 4096];
        let length = self.terminal.read(&mut block).unwrap_or(0);
        self.rest.extend_from_slice(&block[..length]);
        self.understand();
        length > 0
    }

    fn understand(&mut self) {
        let bytes = std::mem::take(&mut self.rest);
        // A character may have arrived only in part.
        let end = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(error) => error.valid_up_to(),
        };
        let text = std::str::from_utf8(&bytes[..end]).unwrap();
        let mut chars = text.char_indices();
        let mut done = 0;
        while let Some((_, c)) = chars.next() {
            if c == '\x1b' {
                let sequence = chars.as_str();
                assert!(
                    sequence.is_empty() || sequence.starts_with('['),
                    "{sequence:?}"
                );
                let last = |c: char| c.is_ascii_alphabetic();
                let Some(length) = sequence.find(last) else {
                    break;
                };
                self.control(&sequence[1..length], &sequence[length..=length]);
                chars.nth(length);
            } else {
                self.character(c);
            }
            done = end - chars.as_str().len();
        }
        self.rest = bytes[done..].to_vec();
    }

    fn page(&mut self) -> &mut Page {
        if self.on_screen {
            &mut self.screen
        } else {
            &mut self.normal
        }
    }

    fn character(&mut self, c: char) {
        let page = self.page();
        match c {
            '\r' => page.column = 0,
            '\n' => page.row += 1,
            c => page.put(c),
        }
    }

    fn control(&mut self, values: &str, name: &str) {
        match (values, name) {
            ("?1049", "h") => {
                self.on_screen = true;
                self.screen = Page::default();
            }
            ("?1049", "l") => self.on_screen = false,
            ("2", "J") => self.page().lines.clear(),
            (place, "H") => {
                let (row, column) = place.split_once(';').unwrap_or(("1", "1"));
                let page = self.page();
                page.row = row.parse::<usize>().unwrap() - 1;
                page.column = column.parse::<usize>().unwrap() - 1;
            }
            ("?1000" | "?1002" | "?1006", "h") => self.mouse = true,
            ("?1000" | "?1002" | "?1006", "l") => self.mouse = false,
            // Colours, and whether the cursor is visible.
            (_, "m") | ("?25", "h" | "l") => {}
            other => panic!("unknown: {other:?}"),
        }
    }

    fn shown(&self) -> String {
        if self.on_screen {
            self.screen.text()
        } else {
            self.normal.text()
        }
    }

    #[track_caller]
    fn wait_until(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !ready(self) {
            let late = start.elapsed() > Duration::from_secs(20);
            assert!(!late, "never {what}:\n{}", self.shown());
            self.read(Duration::from_millis(50));
        }
    }

    #[track_caller]
    fn wait_for(&mut self, expected: &str) {
        self.wait_until(expected, |window| window.shown().contains(expected));
    }

    /// Waits until the screen is open and has read everything.
    #[track_caller]
    fn wait_for_screen(&mut self) {
        self.wait_until("the screen", |window| window.on_screen);
        self.wait_for("k keep all");
    }

    fn press(&mut self, keys: &str) {
        self.terminal.write_all(keys.as_bytes()).unwrap();
    }

    /// Clicks on the first letter of a text, as a terminal reports it.
    #[track_caller]
    fn click(&mut self, text: &str) {
        self.wait_for(text);
        assert!(self.mouse);
        let shown = self.shown();
        let mut lines = shown.lines().zip(1..);
        let place = lines.find_map(|(line, row)| {
            let column = line[..line.find(text)?].chars().count() + 1;
            Some(format!("{column};{row}"))
        });
        let place = place.unwrap();
        self.press(&format!("\x1b[<0;{place}M"));
        self.press(&format!("\x1b[<0;{place}m"));
    }

    /// Waits for the end, after which the terminal has to be as before. Returns
    /// what is left on it.
    #[track_caller]
    fn finish(&mut self) -> (ExitStatus, String) {
        let start = Instant::now();
        let status = loop {
            self.read(Duration::from_millis(20));
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            let late = start.elapsed() > Duration::from_secs(20);
            assert!(!late, "still running:\n{}", self.shown());
        };
        while self.read(Duration::from_millis(50)) {}
        assert!(!self.on_screen, "the screen is still there");
        assert!(!self.mouse, "the terminal still sends clicks");
        assert_eq!(self.settings, tcgetattr(&self.terminal).unwrap());
        (status, self.normal.text())
    }

    fn resize(&mut self, size: (usize, usize)) {
        resize(&self.inside, size);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn resize(terminal: &File, (columns, rows): (usize, usize)) {
    let status = Command::new("stty")
        .args(["cols", &columns.to_string(), "rows", &rows.to_string()])
        .stdin(terminal.try_clone().unwrap())
        .status();
    assert!(status.unwrap().success());
}

/// In hundredths of a second.
fn processor_time(child: &Child) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    let (_, fields) = stat.rsplit_once(") ").unwrap();
    let fields = fields.split(' ').skip(11).take(2);
    fields.map(|field| field.parse::<u64>().unwrap()).sum()
}

fn state(sandbox: &Sandbox) -> State {
    sandbox.sessions()[0].state
}

#[test]
fn keep_works_from_the_screen() {
    let sandbox = Sandbox::new("screen-keep");
    let before = snapshot(&sandbox.project);
    let mut window = Window::open(&sandbox, &AGENT);
    window.wait_for_screen();
    window.press("\x1b[B\x1b[B");
    window.wait_for("1 + new");
    assert!(window.shown().contains("commands not recorded"));
    assert_eq!(before, snapshot(&sandbox.project));
    // This may have been meant for the agent.
    window.press("k\r");
    window.wait_for("Keep all ↵");
    std::thread::sleep(Duration::from_millis(500));
    assert!(window.on_screen);
    assert_eq!(before, snapshot(&sandbox.project));
    window.press("\r");
    let (status, text) = window.finish();
    assert_eq!(status.code(), Some(6));
    assert!(text.contains("recorder: recording session"), "{text}");
    assert!(text.contains("Kept the changes of session"), "{text}");
    assert_eq!(state(&sandbox), State::Kept);
    for (path, content) in [("old.txt", "new\n"), ("added", "x\n"), ("d/f", "y\n")] {
        assert_eq!(
            fs::read_to_string(sandbox.project.join(path)).unwrap(),
            content
        );
    }
}

#[test]
fn discard_works_from_the_screen() {
    let sandbox = Sandbox::new("screen-discard");
    let before = snapshot(&sandbox.project);
    sandbox.run(AGENT[3]);
    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for_screen();
    window.press("d");
    window.wait_for("Type \"discard\"");
    window.press("discard\r");
    let (status, text) = window.finish();
    assert_eq!(status.code(), Some(0));
    assert!(text.contains("Discarded the changes"), "{text}");
    assert_eq!(state(&sandbox), State::Discarded);
    assert_eq!(before, snapshot(&sandbox.project));
}

#[test]
fn the_mouse_works_in_a_terminal() {
    let sandbox = Sandbox::new("screen-mouse");
    let before = snapshot(&sandbox.project);
    sandbox.run(AGENT[3]);
    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for_screen();
    window.click("M old.txt");
    window.wait_for("1 + new");
    window.click("Commands");
    window.wait_for("The commands of this session were not recorded.");
    window.click("d discard all");
    window.click("Cancel");
    window.wait_until("closed", |window| !window.shown().contains("Cancel"));
    window.click("q decide later");
    assert_eq!(window.finish().0.code(), Some(0));
    assert_eq!(state(&sandbox), State::Pending);
    assert_eq!(before, snapshot(&sandbox.project));

    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for_screen();
    window.click("k keep all");
    window.wait_for("Keep all ↵");
    std::thread::sleep(Duration::from_millis(500));
    window.click("Keep all ↵");
    window.finish();
    assert_eq!(state(&sandbox), State::Kept);
}

#[test]
fn leaving_decides_nothing() {
    let sandbox = Sandbox::new("screen-later");
    let before = snapshot(&sandbox.project);
    let mut window = Window::open(&sandbox, &AGENT);
    window.wait_for_screen();
    // Ctrl-Z does nothing.
    window.press("\x1a");
    window.press("q");
    let (status, text) = window.finish();
    assert_eq!(status.code(), Some(6));
    assert!(text.contains("Your files have not changed.\n"), "{text}");
    assert!(text.contains("is pending. Decide later"), "{text}");
    for keys in ["\x03", "k\x03", "ddisc\x03"] {
        let mut window = Window::open(&sandbox, &["review"]);
        window.wait_for_screen();
        window.press(keys);
        assert_eq!(window.finish().0.code(), Some(0));
        assert_eq!(state(&sandbox), State::Pending);
    }
    assert_eq!(before, snapshot(&sandbox.project));
}

#[test]
fn a_signal_restores_the_terminal() {
    let sandbox = Sandbox::new("screen-signal");
    let before = snapshot(&sandbox.project);
    sandbox.run(AGENT[3]);
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let mut window = Window::open(&sandbox, &["review"]);
        window.wait_for_screen();
        kill(Pid::from_raw(window.child.id().cast_signed()), signal).unwrap();
        let (status, _) = window.finish();
        assert_eq!(status.signal(), Some(signal as i32));
        assert_eq!(state(&sandbox), State::Pending);
    }
    assert_eq!(before, snapshot(&sandbox.project));
}

#[test]
fn closing_the_window_ends_the_program() {
    let sandbox = Sandbox::new("screen-closed");
    let before = snapshot(&sandbox.project);
    sandbox.run(AGENT[3]);
    // Without a terminal of its own, there is no signal.
    for own in [true, false] {
        let mut window = Window::with(&sandbox, &["review"], own, SIZE, |_| {});
        window.wait_for_screen();
        let (unused, _) = pseudo_terminal();
        window.terminal = unused;
        let start = Instant::now();
        while window.child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(state(&sandbox), State::Pending);
    }
    assert_eq!(before, snapshot(&sandbox.project));
}

#[test]
fn keys_from_before_the_screen_are_thrown_away() {
    let sandbox = Sandbox::new("screen-early");
    let script = "echo x > added; echo ready; read line; sleep 0.5";
    let mut window = Window::open(&sandbox, &["run", "sh", "-c", script]);
    window.wait_for("ready");
    window.press("go\r");
    window.press("kkeep\rq\x03");
    // Ctrl-C ends the agent, but does not reach the screen.
    window.wait_for_screen();
    while window.read(Duration::from_millis(400)) {}
    assert!(window.on_screen && !window.shown().contains("Type \""));
    assert_eq!(state(&sandbox), State::Pending);
    window.press("q");
    window.finish();
    assert_eq!(state(&sandbox), State::Pending);
}

#[test]
fn the_screen_follows_the_size_of_the_window() {
    let sandbox = Sandbox::new("screen-size");
    sandbox.run(AGENT[3]);
    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for("1 + x");
    window.resize((80, 24));
    window.wait_until("narrow", |window| {
        let text = window.shown();
        text.contains("Files") && !text.contains("1 + x")
    });
    window.resize((30, 8));
    window.wait_for("Make the window larger");
    window.press("d");
    window.resize((120, 30));
    window.wait_for("1 + x");
    assert!(!window.shown().contains("Type \""));
    window.press("q");
    window.finish();

    // A window that is too small from the start gets the text.
    let mut window = Window::with(&sandbox, &["review"], true, (60, 24), |_| {});
    window.wait_for(QUESTION);
    assert!(!window.on_screen);
    window.press("\r");
    window.finish();
}

#[test]
fn no_key_gets_stuck() {
    let sandbox = Sandbox::new("screen-stuck");
    sandbox.run(AGENT[3]);
    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for("1 + x");
    // Keys and new sizes at the same moment.
    for round in 0..20 {
        window.resize((100 + round, 24));
        window.press("d");
        window.wait_for("Type \"discard\"");
        window.press("\x1b");
        window.wait_until("closed", |window| !window.shown().contains("Type \""));
    }
    // More than is read at once.
    window.press(&"x".repeat(3000));
    while window.read(Duration::from_millis(200)) {}
    let before = processor_time(&window.child);
    std::thread::sleep(Duration::from_millis(1000));
    let used = processor_time(&window.child) - before;
    assert!(
        used < 30,
        "busy for {used} of 100 ticks while nothing happens"
    );
    window.press("q");
    assert_eq!(window.finish().0.code(), Some(0));
    assert_eq!(state(&sandbox), State::Pending);
}

#[test]
fn only_a_review_needs_the_terminal_for_its_output() {
    let sandbox = Sandbox::new("screen-output");
    let output = |command: &mut Command| {
        command.stdout(Stdio::null());
    };
    let mut window = Window::with(&sandbox, &AGENT, true, SIZE, output);
    window.wait_for_screen();
    window.press("q");
    window.finish();
    let mut window = Window::with(&sandbox, &["review"], true, SIZE, output);
    window.wait_for(QUESTION);
    assert!(!window.on_screen);
    window.press("\r");
    window.finish();
    assert_eq!(state(&sandbox), State::Pending);
}

#[test]
fn commands_can_be_read_and_filtered() {
    let sandbox = Sandbox::new("screen-commands");
    sandbox.run(AGENT[3]);
    // As if they had been recorded, which needs the helper.
    let session = sandbox.upper().parent().unwrap().to_owned();
    let path = session.join("meta.json");
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["records_commands"] = true.into();
    fs::write(&path, meta.to_string()).unwrap();
    let log = r#"{"type":"start","format_version":1,"at":{"seconds":1798358400,"nanoseconds":0}}
{"type":"exec","time":1000000000,"pid":10,"parent":9,"file":"/bin/sh","args":["sh","-c","make; make test"],"cwd":"/tmp"}
{"type":"fork","time":2000000000,"pid":11,"parent":10}
{"type":"exec","time":2000000000,"pid":11,"parent":10,"file":"/bin/make","args":["make","test"],"cwd":"/tmp"}
{"type":"exit","time":3000000000,"pid":11,"code":2}
"#;
    fs::write(session.join("events.jsonl"), log).unwrap();

    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for_screen();
    window.wait_for("2 commands, 1 ended with an error");
    let missing = "The list of commands is incomplete: recording ended before the session did.";
    assert!(window.shown().contains(missing), "{}", window.shown());
    window.press("\t");
    window.wait_for("0:02  exit 2       1.0 s    make test (in /tmp)");
    window.press("/TEST\r");
    window.wait_for("2 of 2 match");
    window.press("\x1b[B\r");
    window.wait_for("Process: 11, started by 10");
    window.press("\t");
    window.wait_for("1 + x");
    // A letter of the filter decides nothing, and Ctrl-C still leaves.
    window.press("/kd");
    window.wait_for("No file fits the filter.");
    window.press("\x03");
    assert_eq!(window.finish().0.code(), Some(0));
    assert_eq!(state(&sandbox), State::Pending);
}

#[test]
fn a_conflict_is_explained_after_the_screen_has_closed() {
    let sandbox = Sandbox::new("screen-conflict");
    sandbox.run(AGENT[3]);
    fs::write(sandbox.project.join("old.txt"), "mine\n").unwrap();
    let before = snapshot(&sandbox.project);
    let mut window = Window::open(&sandbox, &["review"]);
    window.wait_for_screen();
    window.press("k");
    window.wait_for("Keep all ↵");
    std::thread::sleep(Duration::from_millis(500));
    window.press("\r");
    let (_, text) = window.finish();
    assert!(
        text.contains("These also changed outside the session."),
        "{text}"
    );
    assert!(text.contains("  old.txt\n"), "{text}");
    assert!(text.contains("nothing was kept"), "{text}");
    assert_eq!(state(&sandbox), State::Pending);
    assert_eq!(before, snapshot(&sandbox.project));
}
