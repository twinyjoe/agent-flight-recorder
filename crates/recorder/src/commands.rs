//! The plain-text list of commands.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use nix::sys::signal::Signal;
use recorder_core::claude::{self, Split};
use recorder_core::display;
use recorder_core::history::{Entry, Outcome, commands};
use recorder_core::log::{Command, Log};

use crate::report::number;

/// Deeper commands are not indented any further.
pub const DEPTH_MAX: usize = 20;

/// The commands of a session, prepared for display.
pub struct List<'a> {
    /// Claude's commands and what they started, or all commands if Claude's
    /// cannot be told apart.
    pub shown: Vec<Entry<'a>>,
    /// What Claude Code ran for itself, if that can be told apart.
    pub other: Option<Vec<Entry<'a>>>,
    project: &'a Path,
}

impl<'a> List<'a> {
    /// With `all`, nothing is told apart.
    pub fn new(log: &'a Log, project: &'a Path, all: bool) -> Self {
        let entries = commands(log);
        let split = if all {
            None
        } else {
            claude::split(entries.clone())
        };
        let (shown, other) = match split {
            Some(Split { by_claude, other }) => (by_claude, Some(other)),
            None => (entries, None),
        };
        Self {
            shown,
            other,
            project,
        }
    }

    /// Says in a few words how many commands there were.
    pub fn total(&self) -> String {
        if self.other.is_none() {
            return count(self.shown.len(), "command");
        }
        let own = self.shown.iter().filter(|entry| entry.depth == 0).count();
        format!("{} from Claude", count(own, "command"))
    }

    /// Also says how many programs they started, and how many failed.
    pub fn summary(&self) -> String {
        let mut text = self.total();
        let programs = self.shown.iter().filter(|entry| entry.depth > 0).count();
        if self.other.is_some() && programs > 0 {
            text.push_str(&format!(" started {}", count(programs, "program")));
        }
        text + &failures(&self.shown)
    }

    /// Says how much Claude Code ran for itself.
    pub fn summary_of_other(&self, word: &str) -> Option<String> {
        let other = self.other.as_ref()?;
        Some(format!("{}{}", count(other.len(), word), failures(other)))
    }

    /// The command in one line, and its folder if it is not the project.
    pub fn describe(&self, entry: &Entry) -> String {
        match self.written(entry) {
            Some(text) => with_notes(vec![display::escape(&text)], entry.command, self.project),
            None => describe(entry.command, self.project),
        }
    }

    /// What Claude wrote, if this is a command of Claude's.
    pub fn written<'e>(&self, entry: &Entry<'e>) -> Option<Cow<'e, OsStr>> {
        let by_claude = self.other.is_some() && entry.depth == 0;
        by_claude.then(|| claude::written(entry.command)).flatten()
    }
}

/// Says in one line how many commands there were.
pub fn summary(log: &Log, id: &str) -> String {
    let text = List::new(log, Path::new(""), false).summary();
    let incomplete = missing(log).map_or("", |_| ". The list is incomplete");
    format!("{text}{incomplete}. See `recorder commands {id}`.")
}

fn count(count: usize, word: &str) -> String {
    let ending = if count == 1 { "" } else { "s" };
    format!("{} {word}{ending}", number(count as u64))
}

fn failures(entries: &[Entry]) -> String {
    match entries.iter().filter(|e| e.result.is_failure()).count() {
        0 => String::new(),
        failed => format!(", {} ended with an error", number(failed as u64)),
    }
}

/// Says what is missing from the log of a session that has ended, if anything.
pub fn missing(log: &Log) -> Option<String> {
    let Some(lost) = log.lost else {
        return Some("recording ended before the session did".into());
    };
    (lost != Default::default()).then(|| {
        format!(
            "{} events are missing, and everything that {} processes did",
            number(lost.events),
            number(lost.processes)
        )
    })
}

/// How to list the commands of a session.
pub struct Options<'a> {
    pub id: &'a str,
    pub project: &'a Path,
    pub running: bool,
    /// Also list what Claude Code ran for itself, and the scripts that it puts
    /// around Claude's commands.
    pub all: bool,
    /// Cut long commands to that many characters.
    pub limit: Option<usize>,
}

/// Lists Claude's commands and what they started, or all commands if Claude's
/// cannot be told apart.
pub fn print(out: &mut impl Write, log: &Log, options: &Options) -> io::Result<()> {
    if options.running {
        writeln!(out, "The session is still running.")?;
    } else if let Some(missing) = missing(log) {
        writeln!(out, "The list is incomplete: {missing}.")?;
    }
    writeln!(out, "{HEADING}")?;
    let list = List::new(log, options.project, options.all);
    for entry in &list.shown {
        let indent = "  ".repeat(entry.depth.min(DEPTH_MAX));
        let text = cut(list.describe(entry), options.limit);
        writeln!(out, "{}  {indent}{text}", columns(entry))?;
    }
    if let Some(other) = list.summary_of_other("more command") {
        writeln!(
            out,
            "Claude Code itself ran {other}. See everything with `recorder commands --all {}`.",
            options.id
        )?;
    }
    Ok(())
}

pub const HEADING: &str = "    TIME  RESULT      LASTED  COMMAND";

/// What is left of the command in a list.
pub fn columns(entry: &Entry) -> String {
    let lasted = entry.lasted.map(duration).unwrap_or_default();
    let (time, result) = (clock(entry.command.time), result(entry.result));
    format!("{time:>8}  {result:<9}  {lasted:>7}")
}

pub fn result(outcome: Outcome) -> String {
    match outcome {
        Outcome::Code(0) => "ok".into(),
        Outcome::Code(code) => format!("exit {code}"),
        Outcome::Signal(number) => Signal::try_from(i32::from(number))
            .map_or_else(|_| format!("signal {number}"), |s| s.as_str().to_owned()),
        Outcome::Replaced => "replaced".into(),
        Outcome::Unknown => "?".into(),
    }
}

fn describe(command: &Command, project: &Path) -> String {
    let mut text: Vec<String> = command.args.iter().map(|arg| quoted(&arg.0)).collect();
    // The name in the first argument is up to the caller, so show the real one
    // if it is another. For a script, it is a later argument.
    let name = |path: &OsStr| Path::new(path).file_name().map(OsStr::to_owned);
    let file = name(&command.file.0);
    if !command.args.iter().any(|arg| name(&arg.0) == file) {
        text.insert(0, format!("[{}]", quoted(&command.file.0)));
    }
    with_notes(text, command, project)
}

/// Adds what is missing from a command, and its folder if it is not the project.
fn with_notes(mut text: Vec<String>, command: &Command, project: &Path) -> String {
    if command.args_cut || command.file_cut {
        text.push("... (cut)".into());
    }
    if command.args_unreadable {
        text.push("(arguments unknown)".into());
    }
    let cwd = Path::new(&command.cwd.0);
    if command.cwd_cut {
        text.push(format!("(in ...{})", display::path(cwd)));
    } else if cwd != project {
        let inside = cwd.strip_prefix(project).unwrap_or(cwd);
        text.push(format!("(in {})", display::path(inside)));
    }
    text.join(" ")
}

/// Shows where an argument begins and ends, as in a shell.
fn quoted(arg: &OsStr) -> String {
    let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"-_./=:,+@%^~".contains(byte);
    let text = display::escape(arg);
    if !arg.is_empty() && arg.as_bytes().iter().all(|b| plain(b) || !b.is_ascii()) {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

fn cut(text: String, limit: Option<usize>) -> String {
    match limit.and_then(|limit| text.char_indices().nth(limit)) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

/// The time since the start of the session.
pub fn clock(nanoseconds: u64) -> String {
    let seconds = nanoseconds / 1_000_000_000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn duration(nanoseconds: u64) -> String {
    let tenths = nanoseconds / 100_000_000;
    match tenths / 10 {
        0..10 => format!("{}.{} s", tenths / 10, tenths % 10),
        seconds @ 10..120 => format!("{seconds} s"),
        seconds @ 120..7200 => format!("{} min", seconds / 60),
        seconds => format!("{} h", seconds / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(file: &str, args: &[&str], cwd: &str) -> Command {
        Command {
            time: 0,
            pid: 1,
            parent: 0,
            file: file.into(),
            args: args.iter().map(Into::into).collect(),
            cwd: cwd.into(),
            file_cut: false,
            args_cut: false,
            args_unreadable: false,
            cwd_cut: false,
        }
    }

    fn shown(command: &Command) -> String {
        describe(command, Path::new("/code/shop"))
    }

    #[test]
    fn arguments_stay_apart_and_cannot_alter_the_screen() {
        let args = ["sh", "-c", "it's\n\x1b[2J", "", "a=b", "ünï"];
        assert_eq!(
            shown(&command("/bin/sh", &args, "/code/shop")),
            r"sh -c 'it'\''s\n\u{1b}[2J' '' a=b ünï"
        );
    }

    #[test]
    fn a_false_name_does_not_hide_the_program() {
        let shop = "/code/shop";
        assert_eq!(
            shown(&command("/bin/rm", &["ls", "x"], shop)),
            "[/bin/rm] ls x"
        );
        assert_eq!(shown(&command("/bin/rm", &[], shop)), "[/bin/rm]");
        // The kernel puts the interpreter first.
        let script = command("./run.sh", &["/bin/sh", "./run.sh"], shop);
        assert_eq!(shown(&script), "/bin/sh ./run.sh");
    }

    #[test]
    fn other_folders_are_named() {
        let make = |cwd| shown(&command("/bin/make", &["make"], cwd));
        assert_eq!(make("/code/shop"), "make");
        assert_eq!(make("/code/shop/sub"), "make (in sub)");
        assert_eq!(make("/tmp"), "make (in /tmp)");
        let mut deep = command("/bin/make", &["make"], "/d/d");
        deep.cwd_cut = true;
        deep.args_cut = true;
        assert_eq!(shown(&deep), "make ... (cut) (in .../d/d)");
    }

    #[test]
    fn times_and_results_are_short() {
        let second = 1_000_000_000;
        assert_eq!(
            [0, 61, 3661].map(|s| clock(s * second)),
            ["0:00", "1:01", "1:01:01"]
        );
        assert_eq!(duration(second / 4), "0.2 s");
        assert_eq!(
            [9, 60, 300, 9000].map(|s| duration(s * second)),
            ["9.0 s", "60 s", "5 min", "2 h"]
        );
        assert_eq!(result(Outcome::Signal(9)), "SIGKILL");
        assert_eq!(result(Outcome::Signal(40)), "signal 40");
        assert_eq!(cut("äbc".into(), Some(2)), "äb...");
        assert_eq!(cut("äb".into(), Some(2)), "äb");
    }
}
