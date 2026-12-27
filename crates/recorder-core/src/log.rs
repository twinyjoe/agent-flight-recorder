//! The command log of a session: `events.jsonl`, with one event per line. The
//! first line holds the start and the last one the end. Without the last one,
//! the log is incomplete.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nix::time::{ClockId, clock_gettime};
use recorder_common::message::{Event, Exec, Kind, Lost};
use serde::{Deserialize, Serialize};

use crate::error::IoContext;
use crate::session::Timestamp;
use crate::{Error, RawText, Result};

pub(crate) const EVENTS: &str = "events.jsonl";

const FORMAT_VERSION: u32 = 1;

/// One line of the log. `time` is in nanoseconds since the first line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Record {
    Start {
        format_version: u32,
        at: Timestamp,
    },
    /// `parent` created the process `pid`.
    Fork {
        time: u64,
        pid: u32,
        parent: u32,
    },
    /// The process now runs another program.
    Exec(Command),
    /// The process ended, with an exit code or by a signal.
    Exit {
        time: u64,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<u8>,
    },
    End {
        lost_events: u64,
        lost_processes: u64,
    },
    /// Written by a newer recorder.
    #[serde(other, skip_serializing)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub time: u64,
    pub pid: u32,
    pub parent: u32,
    /// The path that was started. For a script, the script.
    pub file: RawText,
    pub args: Vec<RawText>,
    pub cwd: RawText,
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_cut: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub args_cut: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub args_unreadable: bool,
    /// Only the innermost folders are there.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cwd_cut: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !value
}

impl Record {
    /// `start` is the time of the first line on the clock of the events.
    fn new(event: Event, start: u64) -> Self {
        let time = event.time.saturating_sub(start);
        let pid = event.pid;
        match event.kind {
            Kind::Fork { parent } => Self::Fork { time, pid, parent },
            Kind::Exec(exec) => Self::Exec(command(time, pid, exec)),
            Kind::Exit { status } => {
                // The format of `wait`: a signal in the lowest 7 bits, or else a
                // code in the next byte.
                let [low, code, ..] = status.to_le_bytes();
                let signal = low & 0x7f;
                Self::Exit {
                    time,
                    pid,
                    code: (signal == 0).then_some(code),
                    signal: (signal != 0).then_some(signal),
                }
            }
        }
    }
}

fn command(time: u64, pid: u32, exec: Exec) -> Command {
    let text = |bytes| RawText(OsString::from_vec(bytes));
    Command {
        time,
        pid,
        parent: exec.parent,
        file: text(exec.file),
        args: exec.args.into_iter().map(text).collect(),
        cwd: text(exec.cwd),
        file_cut: exec.file_cut,
        args_cut: exec.args_cut,
        args_unreadable: exec.args_unreadable,
        cwd_cut: exec.cwd_cut,
    }
}

/// Writes the log. Every line goes to the kernel at once, so that a crash of
/// this program loses none. After a failure, nothing more is written: a gap in
/// the middle would go unnoticed.
#[derive(Debug)]
pub(crate) struct Writer {
    file: File,
    /// Length of all complete lines.
    length: u64,
    line: Vec<u8>,
    start: u64,
    failure: Option<io::ErrorKind>,
}

impl Writer {
    pub(crate) fn create(session: &Path) -> Result<Self> {
        let path = session.join(EVENTS);
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .context("create", &path)?;
        let now = clock_gettime(ClockId::CLOCK_BOOTTIME)
            .map_err(io::Error::from)
            .context("read the clock for", &path)?;
        let nanoseconds = u64::try_from(std::time::Duration::from(now).as_nanos());
        let mut writer = Self::new(file, nanoseconds.unwrap_or(u64::MAX));
        writer.write(&Record::Start {
            format_version: FORMAT_VERSION,
            at: Timestamp::now(),
        });
        match writer.failure {
            None => Ok(writer),
            Some(kind) => Err(io::Error::from(kind)).context("write", &path),
        }
    }

    fn new(file: File, start: u64) -> Self {
        Self {
            file,
            length: 0,
            line: Vec::new(),
            start,
            failure: None,
        }
    }

    pub(crate) fn event(&mut self, event: Event) {
        self.write(&Record::new(event, self.start));
    }

    /// Marks the log as finished. Returns why something could not be written.
    pub(crate) fn finish(mut self, lost: Lost) -> std::result::Result<(), io::ErrorKind> {
        self.write(&Record::End {
            lost_events: lost.events,
            lost_processes: lost.processes,
        });
        self.failure.map_or(Ok(()), Err)
    }

    fn write(&mut self, record: &Record) {
        if self.failure.is_some() {
            return;
        }
        self.line.clear();
        let result = serde_json::to_writer(&mut self.line, record)
            .map_err(io::Error::from)
            .and_then(|()| {
                self.line.push(b'\n');
                self.file.write_all(&self.line)
            });
        match result {
            Ok(()) => self.length += self.line.len() as u64,
            Err(error) => {
                self.failure = Some(error.kind());
                // Removes half a line. If that fails, readers skip it.
                let _ = self.file.set_len(self.length);
            }
        }
    }
}

/// The content of a command log.
#[derive(Debug, PartialEq, Eq)]
pub struct Log {
    pub started_at: Timestamp,
    /// Without the first and the last line.
    pub records: Vec<Record>,
    /// `None` if the log has no end, so an unknown number of events is missing.
    pub lost: Option<Lost>,
}

/// Reads the log of a session. If it was cut off in the middle of a line, that
/// line is left out.
pub(crate) fn read(session: &Path) -> Result<Log> {
    let path = session.join(EVENTS);
    let file = File::open(&path).context("open", &path)?;
    parse(BufReader::new(file), &path)
}

fn parse(mut input: impl BufRead, path: &Path) -> Result<Log> {
    #[derive(Deserialize)]
    struct Version {
        format_version: u32,
    }
    let format = |source| Error::Format {
        path: PathBuf::from(path),
        source,
    };
    let mut line = Vec::new();
    let mut next = |line: &mut Vec<u8>| {
        line.clear();
        input.read_until(b'\n', line).context("read", path)?;
        Ok(line.ends_with(b"\n"))
    };

    // Even a cut first line is an error: a session writes it before it starts.
    next(&mut line)?;
    // Checked first: another version may not have the fields of this one.
    let Version { format_version } = serde_json::from_slice(&line).map_err(format)?;
    if format_version != FORMAT_VERSION {
        return Err(Error::Version {
            path: path.to_owned(),
            found: format_version,
            supported: FORMAT_VERSION,
        });
    }
    let Record::Start { at, .. } = serde_json::from_slice(&line).map_err(format)? else {
        return Err(format(serde::de::Error::custom(
            "the first line is not a start",
        )));
    };
    let mut log = Log {
        started_at: at,
        records: Vec::new(),
        lost: None,
    };
    while log.lost.is_none() && next(&mut line)? {
        match serde_json::from_slice(&line).map_err(format)? {
            Record::End {
                lost_events: events,
                lost_processes: processes,
            } => log.lost = Some(Lost { events, processes }),
            Record::Unknown => {}
            record => log.records.push(record),
        }
    }
    Ok(log)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("log-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn event(time: u64, kind: Kind) -> Event {
        Event { time, pid: 7, kind }
    }

    fn exec() -> Exec {
        Exec {
            parent: 3,
            file: b"/bin/sh".to_vec(),
            args: vec![b"sh".to_vec(), b"a\n\"".to_vec(), b"\xff".to_vec()],
            cwd: b"/code".to_vec(),
            args_cut: true,
            ..Exec::default()
        }
    }

    fn parse_text(text: &str) -> Result<Log> {
        parse(text.as_bytes(), Path::new("/s/events.jsonl"))
    }

    const START: &str = r#"{"type":"start","format_version":1,"at":{"seconds":5,"nanoseconds":0}}"#;

    #[test]
    fn everything_written_can_be_read_again() {
        let folder = Folder::new("trip");
        let mut writer = Writer::create(&folder.0).unwrap();
        let start = writer.start;
        assert!(start > 0);
        writer.event(event(start + 1, Kind::Fork { parent: 3 }));
        writer.event(event(start + 2, Kind::Exec(exec())));
        writer.event(event(start + 3, Kind::Exit { status: 3 << 8 }));
        // A signal, with the mark for a memory dump.
        writer.event(event(start + 4, Kind::Exit { status: 11 | 0x80 }));
        let lost = Lost {
            events: 2,
            processes: 1,
        };
        writer.finish(lost).unwrap();
        let log = read(&folder.0).unwrap();
        assert!(log.started_at.age().as_secs() < 60);
        assert_eq!(log.lost, Some(lost));
        let exit = |time, code, signal| Record::Exit {
            time,
            pid: 7,
            code,
            signal,
        };
        assert_eq!(
            log.records,
            [
                Record::Fork {
                    time: 1,
                    pid: 7,
                    parent: 3
                },
                Record::Exec(command(2, 7, exec())),
                exit(3, Some(3), None),
                exit(4, None, Some(11)),
            ]
        );
        let mode = fs::metadata(folder.0.join(EVENTS)).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_format_is_as_documented() {
        let line = |event| serde_json::to_string(&Record::new(event, 10)).unwrap();
        assert_eq!(
            line(event(12, Kind::Exec(exec()))),
            r#"{"type":"exec","time":2,"pid":7,"parent":3,"file":"/bin/sh","args":["sh","a\n\"",{"bytes":[255]}],"cwd":"/code","args_cut":true}"#
        );
        assert_eq!(
            line(event(12, Kind::Exit { status: 0 })),
            r#"{"type":"exit","time":2,"pid":7,"code":0}"#
        );
    }

    #[test]
    fn a_log_that_was_cut_off_has_no_end() {
        let fork = r#"{"type":"fork","time":1,"pid":2,"parent":1}"#;
        let log = parse_text(&format!("{START}\n{fork}\n{{\"type\":\"en")).unwrap();
        assert_eq!((log.records.len(), log.lost), (1, None));
        // A complete line without its line break may still lack something.
        let log = parse_text(&format!("{START}\n{fork}")).unwrap();
        assert_eq!((log.records.len(), log.lost), (0, None));
    }

    #[test]
    fn additions_of_newer_recorders_are_skipped() {
        let end = r#"{"type":"end","lost_events":0,"lost_processes":0,"new":1}"#;
        let log = parse_text(&format!("{START}\n{{\"type\":\"dns\",\"a\":[1]}}\n{end}\n"));
        let log = log.unwrap();
        assert_eq!((log.records.len(), log.lost), (0, Some(Lost::default())));
        let newer = START.replace("version\":1", "version\":2");
        assert!(matches!(
            parse_text(&newer),
            Err(Error::Version { found: 2, .. })
        ));
    }

    #[test]
    fn a_damaged_log_is_an_error() {
        for text in ["", "{}\n", "{\"type\":\"end\"}\n", &format!("{START}\nx\n")] {
            let result = parse_text(text);
            assert!(matches!(result, Err(Error::Format { .. })), "{result:?}");
        }
    }

    #[test]
    fn a_full_disk_ends_the_log_but_not_the_session() {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let mut writer = Writer::new(full, 0);
        writer.event(event(1, Kind::Fork { parent: 3 }));
        writer.event(event(2, Kind::Exit { status: 0 }));
        let result = writer.finish(Lost::default());
        assert_eq!(result, Err(io::ErrorKind::StorageFull));
    }
}
