//! The plain-text list of commands.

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
const DEPTH_MAX: usize = 20;

/// Says in one line how many commands there were.
pub fn summary(log: &Log, id: &str) -> String {
    let entries = commands(log);
    let everything = (count(entries.len(), "command"), failures(&entries));
    let (mut text, failures) = match claude::split(entries) {
        Some(Split { by_claude, .. }) => {
            let own = by_claude.iter().filter(|entry| entry.depth == 0).count();
            let mut text = format!("{} from Claude", count(own, "command"));
            if by_claude.len() > own {
                let programs = count(by_claude.len() - own, "program");
                text.push_str(&format!(" started {programs}"));
            }
            (text, failures(&by_claude))
        }
        None => everything,
    };
    text.push_str(&failures);
    if is_incomplete(log) {
        text.push_str(". The list is incomplete");
    }
    format!("{text}. See `recorder commands {id}`.")
}

/// Says in a few words how many commands there were, not counting what Claude's
/// commands started.
pub fn total(log: &Log) -> String {
    let entries = commands(log);
    let all = entries.len();
    match claude::split(entries) {
        Some(Split { by_claude, .. }) => {
            let own = by_claude.iter().filter(|entry| entry.depth == 0).count();
            format!("{} from Claude", count(own, "command"))
        }
        None => count(all, "command"),
    }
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

pub fn is_incomplete(log: &Log) -> bool {
    log.lost != Some(Default::default())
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
    let Options { id, project, .. } = *options;
    match log.lost {
        _ if options.running => writeln!(out, "The session is still running.")?,
        None => writeln!(
            out,
            "The list is incomplete: recording ended before the session did."
        )?,
        Some(lost) if is_incomplete(log) => writeln!(
            out,
            "The list is incomplete: {} events are missing, and everything that {} processes did.",
            number(lost.events),
            number(lost.processes)
        )?,
        Some(_) => {}
    }
    writeln!(
        out,
        "{:>8}  {:<9}  {:>7}  COMMAND",
        "TIME", "RESULT", "LASTED"
    )?;
    let mut entries = commands(log);
    let mut other = None;
    if !options.all
        && let Some(split) = claude::split(entries.clone())
    {
        entries = split.by_claude;
        other = Some(split.other);
    }
    for entry in entries {
        let Entry { command, depth, .. } = entry;
        let indent = "  ".repeat(depth.min(DEPTH_MAX));
        let lasted = entry.lasted.map(duration).unwrap_or_default();
        let written = match other {
            Some(_) if depth == 0 => claude::written(command),
            _ => None,
        };
        let text = match written {
            Some(text) => with_notes(vec![display::escape(&text)], command, project),
            None => describe(command, project),
        };
        writeln!(
            out,
            "{:>8}  {:<9}  {lasted:>7}  {indent}{}",
            clock(command.time),
            result(entry.result),
            cut(text, options.limit)
        )?;
    }
    if let Some(other) = other {
        writeln!(
            out,
            "Claude Code itself ran {}{}. See everything with `recorder commands --all {id}`.",
            count(other.len(), "more command"),
            failures(&other)
        )?;
    }
    Ok(())
}

fn result(outcome: Outcome) -> String {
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
fn clock(nanoseconds: u64) -> String {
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
