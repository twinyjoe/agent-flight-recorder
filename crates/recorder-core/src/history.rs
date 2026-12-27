//! Turns a command log into a list of commands, each below the one that started
//! it.

use std::collections::HashMap;

use crate::log::{Command, Log, Record};

/// One command of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub command: &'a Command,
    /// How many commands are above this one.
    pub depth: usize,
    pub result: Outcome,
    /// Nanoseconds until the command ended, if it is known to have.
    pub lasted: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Code(u8),
    Signal(u8),
    /// Its process went on to run another program, which is right below it.
    Replaced,
    /// The log does not say.
    Unknown,
}

impl Outcome {
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Code(1..) | Self::Signal(_))
    }
}

/// What a living process does, as far as the log got.
struct Process {
    /// The command it runs, or for a subshell, the one it was split off from.
    command: Option<usize>,
    /// Whether the process runs that command itself.
    own: bool,
}

/// Lists all commands. Each is followed by those that it started, in the order
/// in which they started.
pub fn commands(log: &Log) -> Vec<Entry<'_>> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut children: Vec<Vec<usize>> = Vec::new();
    let mut roots = Vec::new();
    // An ID is used again once its process has ended.
    let mut processes: HashMap<u32, Process> = HashMap::new();
    let end = |entry: &mut Entry, time: u64, result| {
        entry.result = result;
        entry.lasted = Some(time.saturating_sub(entry.command.time));
    };
    for record in &log.records {
        match record {
            Record::Fork { pid, parent, .. } => {
                let command = processes.get(parent).and_then(|parent| parent.command);
                let own = false;
                processes.insert(*pid, Process { command, own });
            }
            Record::Exec(command) => {
                // Without a fork, only the parent can tell where it came from.
                let process = processes.get(&command.pid);
                let origin = process.or_else(|| processes.get(&command.parent));
                let above = origin.and_then(|origin| origin.command);
                if let (Some(Process { own: true, .. }), Some(above)) = (process, above) {
                    end(&mut entries[above], command.time, Outcome::Replaced);
                }
                let this = entries.len();
                above
                    .map_or(&mut roots, |above| &mut children[above])
                    .push(this);
                entries.push(Entry {
                    command,
                    depth: above.map_or(0, |above| entries[above].depth + 1),
                    result: Outcome::Unknown,
                    lasted: None,
                });
                children.push(Vec::new());
                let (command, own) = (Some(this), true);
                processes.insert(entries[this].command.pid, Process { command, own });
            }
            Record::Exit {
                time,
                pid,
                code,
                signal,
            } => {
                if let Some(Process {
                    command: Some(command),
                    own: true,
                }) = processes.remove(pid)
                {
                    let result = match (code, signal) {
                        (_, Some(signal)) => Outcome::Signal(*signal),
                        (Some(code), None) => Outcome::Code(*code),
                        (None, None) => Outcome::Unknown,
                    };
                    end(&mut entries[command], *time, result);
                }
            }
            Record::Start { .. } | Record::End { .. } | Record::Unknown => {}
        }
    }

    // The agent decides how deep this goes, so it must not use recursion.
    let mut entries: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
    let mut sorted = Vec::with_capacity(entries.len());
    let mut next: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(this) = next.pop() {
        next.extend(children[this].iter().rev());
        sorted.extend(entries[this].take());
    }
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Timestamp;

    fn fork(pid: u32, parent: u32) -> Record {
        let time = 0;
        Record::Fork { time, pid, parent }
    }

    fn exec(time: u64, pid: u32, parent: u32, name: &str) -> Record {
        Record::Exec(Command {
            time,
            pid,
            parent,
            file: name.into(),
            args: vec![name.into()],
            cwd: "/".into(),
            file_cut: false,
            args_cut: false,
            args_unreadable: false,
            cwd_cut: false,
        })
    }

    fn exit(time: u64, pid: u32, code: u8) -> Record {
        Record::Exit {
            time,
            pid,
            code: Some(code),
            signal: None,
        }
    }

    /// Name, depth, result and duration of each command.
    fn listed(records: Vec<Record>) -> Vec<(String, usize, Outcome, Option<u64>)> {
        let started_at = Timestamp::now();
        let log = Log {
            started_at,
            records,
            lost: None,
        };
        let entries = commands(&log).into_iter();
        entries
            .map(|entry| {
                let name = entry.command.file.0.to_str().unwrap().to_owned();
                (name, entry.depth, entry.result, entry.lasted)
            })
            .collect()
    }

    fn line(
        name: &str,
        depth: usize,
        result: Outcome,
        lasted: Option<u64>,
    ) -> (String, usize, Outcome, Option<u64>) {
        (name.into(), depth, result, lasted)
    }

    #[test]
    fn commands_are_below_the_one_that_started_them() {
        let records = vec![
            exec(1, 10, 1, "agent"),
            fork(11, 10),
            exec(2, 11, 10, "make"),
            fork(12, 10),
            exec(3, 12, 10, "ls"),
            // A subshell of make, whose command has lost its parent since.
            fork(13, 11),
            fork(14, 13),
            exec(5, 14, 1, "cc"),
            exit(6, 12, 2),
            exit(9, 14, 0),
            exit(9, 13, 1),
            exit(10, 11, 0),
        ];
        let expected = [
            line("agent", 0, Outcome::Unknown, None),
            line("make", 1, Outcome::Code(0), Some(8)),
            line("cc", 2, Outcome::Code(0), Some(4)),
            line("ls", 1, Outcome::Code(2), Some(3)),
        ];
        assert_eq!(listed(records), expected);
    }

    #[test]
    fn a_replaced_program_has_no_result_of_its_own() {
        let records = vec![
            exec(1, 10, 1, "sh"),
            exec(4, 10, 1, "env"),
            exec(5, 10, 1, "agent"),
            exit(9, 10, 3),
        ];
        let expected = [
            line("sh", 0, Outcome::Replaced, Some(3)),
            line("env", 1, Outcome::Replaced, Some(1)),
            line("agent", 2, Outcome::Code(3), Some(4)),
        ];
        assert_eq!(listed(records), expected);
    }

    #[test]
    fn an_id_can_be_used_again() {
        let records = vec![
            exec(1, 10, 1, "agent"),
            fork(11, 10),
            exec(2, 11, 10, "a"),
            exit(3, 11, 0),
            fork(11, 10),
            exit(4, 11, 7),
            fork(11, 10),
            exec(5, 11, 10, "b"),
        ];
        let expected = [
            line("agent", 0, Outcome::Unknown, None),
            line("a", 1, Outcome::Code(0), Some(1)),
            line("b", 1, Outcome::Unknown, None),
        ];
        assert_eq!(listed(records), expected);
    }

    #[test]
    fn lost_events_leave_gaps_but_lose_no_command() {
        // No fork for 11, no command for 20, no exit for 11 before it is reused.
        let records = vec![
            exec(1, 10, 1, "agent"),
            exec(2, 11, 10, "a"),
            exec(3, 21, 20, "b"),
            exit(4, 30, 0),
            fork(11, 10),
            exec(5, 11, 10, "c"),
        ];
        let names: Vec<_> = listed(records)
            .into_iter()
            .map(|(name, depth, ..)| (name, depth))
            .collect();
        let expected = [("agent", 0), ("a", 1), ("c", 1), ("b", 0)];
        assert_eq!(
            names,
            expected.map(|(name, depth)| (name.to_owned(), depth))
        );
    }

    #[test]
    fn a_very_long_chain_is_no_problem() {
        let chain = (0..200_000).map(|i| exec(i, 10, 1, "x")).collect();
        assert_eq!(listed(chain).last().unwrap().1, 199_999);
    }
}
