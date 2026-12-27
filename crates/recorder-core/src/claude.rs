//! Recognises what Claude Code runs for Claude, and what it runs for itself.
//!
//! Its Bash tool puts each command into a script like this one, as of version
//! 2.1.358, and starts a shell with it:
//!
//! ```text
//! source ~/.claude/shell-snapshots/snapshot-bash-x.sh 2>/dev/null || true && ...
//!   && eval '<the command>' < /dev/null && pwd -P >| /tmp/claude-x-cwd
//! ```
//!
//! This only decides how commands are shown, so a wrong guess loses nothing.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use crate::history::Entry;
use crate::log::Command;

const SHELLS: [&str; 3] = ["bash", "sh", "zsh"];
const EVAL: &[u8] = b"eval ";

/// The commands of a session in which Claude ran something.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Split<'a> {
    /// What Claude ran, at depth 0, each followed by the programs it started.
    pub by_claude: Vec<Entry<'a>>,
    /// Everything else, including Claude Code itself.
    pub other: Vec<Entry<'a>>,
}

/// Separates Claude's commands from the rest. Returns nothing if there are
/// none, because the agent is another one, or Claude Code works differently now.
pub fn split(entries: Vec<Entry<'_>>) -> Option<Split<'_>> {
    let mut split = Split::default();
    // The depth of the command of Claude's that the current one is below.
    let mut top: Option<usize> = None;
    let mut entries = entries.into_iter().peekable();
    while let Some(mut entry) = entries.next() {
        top = top.filter(|top| entry.depth > *top);
        match top {
            None if script(entry.command).is_none() => split.other.push(entry),
            None => {
                top = Some(entry.depth);
                entry.depth = 0;
                split.by_claude.push(entry);
            }
            Some(top) => {
                let is_last = entries.peek().is_none_or(|next| next.depth <= entry.depth);
                if entry.depth == top + 1 && is_last && is_guard_check(entry.command) {
                    entry.depth = top;
                    split.other.push(entry);
                } else {
                    entry.depth -= top;
                    split.by_claude.push(entry);
                }
            }
        }
    }
    (!split.by_claude.is_empty()).then_some(split)
}

/// What Claude wrote, if this is a command of Claude's. If that cannot be
/// found, it is the whole script. The end is missing if the arguments were cut.
pub fn written(command: &Command) -> Option<Cow<'_, OsStr>> {
    let script = script(command)?;
    Some(match unwrap(script.as_bytes(), command.args_cut) {
        Some(text) => OsString::from_vec(text).into(),
        None => script.into(),
    })
}

/// The script around a command of Claude's.
fn script(command: &Command) -> Option<&OsStr> {
    let shell = Path::new(&command.file.0).file_name()?;
    let [_, option, .., script] = command.args.as_slice() else {
        return None;
    };
    if option.0 != "-c" || !SHELLS.iter().any(|name| shell == *name) {
        return None;
    }
    // One of the two marks is enough. Otherwise a small change in Claude Code
    // could put some of Claude's commands among the others.
    let bytes = script.0.as_bytes();
    let first_line = bytes.split(|byte| *byte == b'\n').next()?;
    let loads_snapshot =
        bytes.starts_with(b"source ") && find(first_line, b"/shell-snapshots/snapshot-").is_some();
    (loads_snapshot || unwrap(bytes, false).is_some()).then_some(&script.0)
}

/// Takes the command out of the script.
fn unwrap(script: &[u8], cut: bool) -> Option<Vec<u8>> {
    // The first one counts: a later one is part of the command.
    let start = if script.starts_with(EVAL) {
        0
    } else {
        find(script, b" && eval ")? + 4
    };
    let (text, rest) = word(&script[start + EVAL.len()..], cut)?;
    let rest = rest.strip_prefix(b" < /dev/null").unwrap_or(rest);
    let ends = rest.starts_with(b" && pwd -P >| ") || (cut && rest.is_empty());
    ends.then_some(text)
}

/// Reads one word as a shell does, and returns it with what follows. If the
/// script was `cut`, the word may lack its closing quote.
fn word(script: &[u8], cut: bool) -> Option<(Vec<u8>, &[u8])> {
    let mut text = Vec::new();
    let mut quote = None;
    let mut rest = script;
    while let Some((&byte, after)) = rest.split_first() {
        match (quote, byte) {
            (None, b' ' | b'\n') => return Some((text, rest)),
            (None, b'\'' | b'"') => quote = Some(byte),
            (Some(open), _) if byte == open => quote = None,
            (None | Some(b'"'), b'\\') => {
                let Some((&next, after)) = after.split_first() else {
                    break;
                };
                if quote.is_some() && !b"$`\"\\\n".contains(&next) {
                    text.push(byte);
                }
                text.push(next);
                rest = after;
                continue;
            }
            _ => text.push(byte),
        }
        rest = after;
    }
    (quote.is_none() || cut).then_some((text, b""))
}

/// Claude Code replaces `rm` with a script of its own, and tries it out before
/// each command. That call has no files to delete.
fn is_guard_check(command: &Command) -> bool {
    let [_, script, option] = command.args.as_slice() else {
        return false;
    };
    let path = Path::new(&script.0);
    option.0 == "-f"
        && path.file_name() == Some(OsStr::new("rm"))
        && find(script.0.as_bytes(), b"/.claude/rm-guard/").is_some()
}

fn find(text: &[u8], part: &[u8]) -> Option<usize> {
    text.windows(part.len()).position(|window| window == part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::Outcome;

    const BEFORE: &str = r#"source /home/joe/.claude/shell-snapshots/snapshot-bash-x.sh 2>/dev/null || true && { 'eval' 'case "$X" in '"'"''"'"') ;; esac' 2>/dev/null || :; } && "#;
    const AFTER: &str = " && pwd -P >| /tmp/claude-1a2b-cwd";
    const GUARD: &str = "/home/joe/.claude/rm-guard/e8f4/rm";

    fn command(args: &[&str]) -> Command {
        Command {
            time: 0,
            pid: 1,
            parent: 0,
            file: args[0].into(),
            args: args.iter().map(Into::into).collect(),
            cwd: "/".into(),
            file_cut: false,
            args_cut: false,
            args_unreadable: false,
            cwd_cut: false,
        }
    }

    fn shell(script: &str) -> Command {
        command(&["/bin/bash", "-c", script])
    }

    fn found(command: &Command) -> Option<String> {
        written(command).map(|text| text.to_str().unwrap().to_owned())
    }

    #[test]
    fn the_command_is_read_as_claude_wrote_it() {
        for (quoted, text) in [
            ("'make test' < /dev/null", "make test"),
            ("'a | b'", "a | b"),
            ("ls", "ls"),
            (r"a\ b", "a b"),
            (r#"'echo '"'"'a\b'"'"''"#, r"echo 'a\b'"),
            (r#""a \"b\" \$c \d""#, r#"a "b" $c \d"#),
            ("'cat <<E\nit\nE'", "cat <<E\nit\nE"),
            // Text of the command that looks like the wrapper.
            (
                r#"'x && eval '"'"'y'"'"' && pwd -P >| z'"#,
                "x && eval 'y' && pwd -P >| z",
            ),
        ] {
            for before in [BEFORE, ""] {
                let script = format!("{before}eval {quoted}{AFTER}");
                assert_eq!(found(&shell(&script)).as_deref(), Some(text), "{script}");
            }
        }
    }

    #[test]
    fn a_long_command_loses_only_its_end() {
        let mut long = shell(&format!("{BEFORE}eval 'cat <<E\nabc"));
        long.args_cut = true;
        assert_eq!(found(&long).as_deref(), Some("cat <<E\nabc"));
    }

    #[test]
    fn an_unknown_wrapper_is_shown_whole() {
        for rest in ["run 'ls'", "eval 'ls' && other", "eval 'ls", ""] {
            let script = format!("{BEFORE}{rest}");
            assert_eq!(found(&shell(&script)), Some(script));
        }
    }

    #[test]
    fn other_commands_are_not_claudes() {
        let script = format!("{BEFORE}eval 'ls'{AFTER}");
        assert!(found(&command(&["/bin/bash", "-c", "-l", &script])).is_some());
        for other in [
            command(&["/bin/bash", "-x", &script]),
            command(&["/bin/echo", "-c", &script]),
            command(&["/bin/bash"]),
            command(&[""]),
            shell("eval 'ls'"),
            shell("a && eval 'ls' && pwd"),
            // How Claude Code makes the snapshot.
            shell("\n SNAPSHOT_FILE=/home/joe/.claude/shell-snapshots/snapshot-x.sh\n source x"),
            shell("source x\necho /shell-snapshots/snapshot-x"),
        ] {
            assert_eq!(found(&other), None, "{other:?}");
        }
    }

    #[test]
    fn claudes_commands_come_with_what_they_started() {
        let call = |text: &str| shell(&format!("{BEFORE}eval '{text}'{AFTER}"));
        let commands = [
            (0, command(&["claude"])),
            (1, command(&["git"])),
            (1, call("make; rm x")),
            (2, command(&["/bin/sh", GUARD, "-f"])),
            (2, command(&["make"])),
            (3, command(&["cc"])),
            // A Claude that was started by Claude.
            (3, call("ls")),
            // This one deletes something.
            (2, command(&["/bin/sh", GUARD, "-f", "x"])),
            (1, command(&["gh"])),
            (2, command(&["/bin/sh", GUARD, "-f"])),
            // Below a sandbox.
            (1, command(&["bwrap"])),
            (2, call("ls")),
            // Not only a check, as it started something.
            (3, command(&["/bin/sh", GUARD, "-f"])),
            (4, command(&["curl"])),
        ];
        let entries = |commands: &'static [(usize, Command)]| -> Vec<Entry<'static>> {
            commands
                .iter()
                .map(|(depth, command)| Entry {
                    command,
                    depth: *depth,
                    result: Outcome::Code(0),
                    lasted: None,
                })
                .collect()
        };
        let commands: &'static _ = Box::leak(Box::new(commands));
        let split = split(entries(commands)).unwrap();
        let shown = |entries: &[Entry]| -> Vec<(usize, usize)> {
            let index = |entry: &Entry| {
                let mut all = commands.iter();
                all.position(|(_, command)| std::ptr::eq(command, entry.command))
            };
            entries
                .iter()
                .map(|entry| (index(entry).unwrap(), entry.depth))
                .collect()
        };
        let by_claude = [
            (2, 0),
            (4, 1),
            (5, 2),
            (6, 2),
            (7, 1),
            (11, 0),
            (12, 1),
            (13, 2),
        ];
        assert_eq!(shown(&split.by_claude), by_claude);
        let other = [(0, 0), (1, 1), (3, 1), (8, 1), (9, 2), (10, 1)];
        assert_eq!(shown(&split.other), other);
        assert_eq!(super::split(entries(&commands[..2])), None);
    }
}
