//! Messages between `recorder` and its helper, over a Unix socket that keeps
//! message boundaries.
//!
//! 1. The helper sends [`Message::Ready`] once it records. If it cannot, it
//!    sends [`Message::Unprivileged`] or [`Message::Failed`].
//! 2. The process to record sends [`REQUEST`]. The kernel adds its process ID.
//! 3. The helper answers with [`Message::Tracking`], then sends every
//!    [`Message::Event`].
//! 4. `recorder` closes its side for writing. The helper sends the remaining
//!    events and [`Message::End`], and exits.

use std::mem::offset_of;

use crate::kernel;

/// Changes with every change to the helper's sources.
pub const BUILD_ID: &str = env!("RECORDER_BUILD_ID");

/// Asks the helper to record the sending process and its descendants.
pub const REQUEST: &[u8] = b"record me";

/// No message is longer than this.
pub const MESSAGE_MAX: usize = 1 + size_of::<kernel::Event>();

// The first three must never change: they are how an outdated helper is noticed.
const READY: u8 = 1;
const FAILED: u8 = 2;
const UNPRIVILEGED: u8 = 3;
const TRACKING: u8 = 4;
const EVENT: u8 = 5;
const END: u8 = 6;

/// [`Message::Tracking`] in its encoded form, for a process that must not
/// allocate memory.
pub const TRACKING_MESSAGE: &[u8] = &[TRACKING];

const FILE_AT: usize = offset_of!(kernel::Event, file);
const CWD_AT: usize = offset_of!(kernel::Event, cwd);
const ARGS_AT: usize = offset_of!(kernel::Event, args);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Recording has started, by a helper with this [`BUILD_ID`].
    Ready(String),
    /// Recording is not possible, for this reason.
    Failed(String),
    /// The helper was not installed with its capabilities.
    Unprivileged,
    /// The process that asked is being recorded.
    Tracking,
    Event(Event),
    /// Nothing follows.
    End(Lost),
}

/// What is missing from the recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lost {
    pub events: u64,
    /// Processes that were not followed, and neither were their descendants.
    pub processes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// Nanoseconds since the system started, including sleep.
    pub time: u64,
    pub pid: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The process was created by `parent`.
    Fork { parent: u32 },
    /// The process now runs another program.
    Exec(Exec),
    /// The process ended, with this status in the format of `wait`.
    Exit { status: i32 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exec {
    pub parent: u32,
    pub file: Vec<u8>,
    pub args: Vec<Vec<u8>>,
    pub cwd: Vec<u8>,
    pub file_cut: bool,
    pub args_cut: bool,
    pub args_unreadable: bool,
    pub cwd_cut: bool,
}

impl Message {
    /// Encodes every message except events. See [`encode_event`].
    pub fn encode(&self) -> Option<Vec<u8>> {
        Some(match self {
            Self::Ready(id) => [&[READY], id.as_bytes()].concat(),
            Self::Failed(reason) => {
                let reason = reason.as_bytes();
                [&[FAILED], &reason[..reason.len().min(MESSAGE_MAX - 1)]].concat()
            }
            Self::Unprivileged => vec![UNPRIVILEGED],
            Self::Tracking => TRACKING_MESSAGE.to_vec(),
            Self::End(lost) => [
                &[END],
                lost.events.to_ne_bytes().as_slice(),
                &lost.processes.to_ne_bytes(),
            ]
            .concat(),
            Self::Event(_) => return None,
        })
    }

    /// Returns `None` for anything malformed.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let (kind, rest) = data.split_first()?;
        let text = || String::from_utf8_lossy(rest).into_owned();
        Some(match *kind {
            READY => Self::Ready(text()),
            FAILED => Self::Failed(text()),
            UNPRIVILEGED => Self::Unprivileged,
            TRACKING => Self::Tracking,
            EVENT => Self::Event(decode_event(rest)?),
            END => Self::End(Lost {
                events: long(rest, 0)?,
                processes: long(rest, 8)?,
            }),
            _ => return None,
        })
    }
}

/// Turns an event as the kernel wrote it into a message, without the unused
/// parts of its fixed-size fields. Returns `None` if it is malformed.
pub fn encode_event(raw: &[u8], message: &mut Vec<u8>) -> Option<()> {
    message.clear();
    message.push(EVENT);
    message.extend_from_slice(raw.get(..FILE_AT)?);
    if word(raw, offset_of!(kernel::Event, kind))? == kernel::KIND_EXEC {
        let file = raw.get(FILE_AT..CWD_AT)?;
        let file = file.split(|byte| *byte == 0).next()?;
        message.extend_from_slice(file);
        message.push(0);
        let length = |at| Some(usize::try_from(word(raw, at)?).unwrap_or(usize::MAX));
        let cwd = length(offset_of!(kernel::Event, cwd_len))?;
        message.extend_from_slice(raw.get(CWD_AT..ARGS_AT)?.get(..cwd)?);
        let args = length(offset_of!(kernel::Event, args_len))?;
        message.extend_from_slice(raw.get(ARGS_AT..)?.get(..args)?);
    }
    Some(())
}

fn decode_event(data: &[u8]) -> Option<Event> {
    let field = |at| word(data, at);
    let parent = field(offset_of!(kernel::Event, parent_pid))?;
    let kind = match field(offset_of!(kernel::Event, kind))? {
        kernel::KIND_FORK => Kind::Fork { parent },
        kernel::KIND_EXIT => Kind::Exit {
            status: field(offset_of!(kernel::Event, status))?.cast_signed(),
        },
        kernel::KIND_EXEC => {
            let flags = field(offset_of!(kernel::Event, flags))?;
            let rest = data.get(FILE_AT..)?;
            let end = rest.iter().position(|byte| *byte == 0)?;
            let (file, rest) = (&rest[..end], &rest[end + 1..]);
            let cwd = usize::try_from(field(offset_of!(kernel::Event, cwd_len))?).ok()?;
            let (cwd, args) = rest.split_at_checked(cwd)?;
            Kind::Exec(Exec {
                parent,
                file: file.to_vec(),
                args: arguments(args),
                cwd: directory(cwd),
                file_cut: flags & kernel::FILE_CUT != 0,
                args_cut: flags & kernel::ARGS_CUT != 0,
                args_unreadable: flags & kernel::ARGS_UNREADABLE != 0,
                cwd_cut: flags & kernel::CWD_CUT != 0,
            })
        }
        _ => return None,
    };
    Some(Event {
        time: long(data, offset_of!(kernel::Event, time_ns))?,
        pid: field(offset_of!(kernel::Event, pid))?,
        kind,
    })
}

/// Each argument ends in NUL, except the last one of a list that was cut.
fn arguments(args: &[u8]) -> Vec<Vec<u8>> {
    if args.is_empty() {
        return Vec::new();
    }
    let args = args.strip_suffix(b"\0").unwrap_or(args);
    args.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect()
}

/// Turns components stored innermost first into a path.
fn directory(components: &[u8]) -> Vec<u8> {
    let mut names: Vec<&[u8]> = components
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.reverse();
    [b"/", names.join(&b'/').as_slice()].concat()
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u32::from_ne_bytes(*bytes))
}

fn long(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u64::from_ne_bytes(*bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kind: u32, flags: u32, file: &[u8], cwd: &[u8], args: &[u8]) -> Vec<u8> {
        let mut data = vec![0; ARGS_AT];
        let mut put = |at: usize, bytes: &[u8]| data[at..at + bytes.len()].copy_from_slice(bytes);
        let length = |bytes: &[u8]| u32::try_from(bytes.len()).unwrap().to_ne_bytes();
        put(offset_of!(kernel::Event, time_ns), &9_u64.to_ne_bytes());
        put(offset_of!(kernel::Event, kind), &kind.to_ne_bytes());
        put(offset_of!(kernel::Event, flags), &flags.to_ne_bytes());
        put(offset_of!(kernel::Event, pid), &7_u32.to_ne_bytes());
        put(offset_of!(kernel::Event, parent_pid), &3_u32.to_ne_bytes());
        put(offset_of!(kernel::Event, status), &256_i32.to_ne_bytes());
        put(offset_of!(kernel::Event, cwd_len), &length(cwd));
        put(offset_of!(kernel::Event, args_len), &length(args));
        put(FILE_AT, file);
        put(CWD_AT, cwd);
        data.extend_from_slice(args);
        data
    }

    fn sent(raw: &[u8]) -> Option<Message> {
        let mut message = Vec::new();
        encode_event(raw, &mut message)?;
        assert!(message.len() <= MESSAGE_MAX);
        Message::decode(&message)
    }

    fn exec(raw: &[u8]) -> Exec {
        match sent(raw) {
            Some(Message::Event(Event {
                kind: Kind::Exec(exec),
                time: 9,
                pid: 7,
            })) => exec,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_command_arrives_with_every_argument() {
        let args = b"sh\0-c\0a\tb\0\0\xff\0";
        let exec = exec(&raw(
            kernel::KIND_EXEC,
            0,
            b"/bin/sh\0old",
            b"shop\0code\0home\0",
            args,
        ));
        let expected = Exec {
            parent: 3,
            file: b"/bin/sh".to_vec(),
            args: [&b"sh"[..], b"-c", b"a\tb", b"", b"\xff"]
                .map(<[u8]>::to_vec)
                .to_vec(),
            cwd: b"/home/code/shop".to_vec(),
            ..Exec::default()
        };
        assert_eq!(exec, expected);
    }

    #[test]
    fn what_was_cut_is_marked() {
        let long = [b'x'; kernel::ARGS_MAX];
        let flags = kernel::ARGS_CUT | kernel::CWD_CUT | kernel::FILE_CUT;
        let cut = exec(&raw(kernel::KIND_EXEC, flags, b"/f\0", b"", &long));
        assert!(cut.args_cut && cut.cwd_cut && cut.file_cut && !cut.args_unreadable);
        assert_eq!(cut.args, [long.to_vec()]);
        assert_eq!(cut.cwd, b"/");
        let none = exec(&raw(
            kernel::KIND_EXEC,
            kernel::ARGS_UNREADABLE,
            b"/f\0",
            b"",
            b"",
        ));
        assert!(none.args_unreadable && none.args.is_empty());
    }

    #[test]
    fn the_start_and_end_of_a_process_arrive() {
        let event = |kind| {
            Some(Message::Event(Event {
                time: 9,
                pid: 7,
                kind,
            }))
        };
        let short = |kind| raw(kind, 0, b"", b"", b"")[..FILE_AT].to_vec();
        assert_eq!(
            sent(&short(kernel::KIND_FORK)),
            event(Kind::Fork { parent: 3 })
        );
        assert_eq!(
            sent(&short(kernel::KIND_EXIT)),
            event(Kind::Exit { status: 256 })
        );
    }

    #[test]
    fn other_messages_survive_the_trip() {
        for message in [
            Message::Ready(BUILD_ID.into()),
            Message::Failed("no BTF".into()),
            Message::Unprivileged,
            Message::Tracking,
            Message::End(Lost {
                events: 5,
                processes: u64::MAX,
            }),
        ] {
            let data = message.encode().unwrap();
            assert_eq!(Message::decode(&data), Some(message));
        }
    }

    #[test]
    fn malformed_messages_are_refused() {
        assert_eq!(Message::decode(b""), None);
        assert_eq!(Message::decode(b"\x63"), None);
        assert_eq!(Message::decode(&[END, 0]), None);
        assert_eq!(sent(&[0; 8]), None);
        assert_eq!(sent(&raw(99, 0, b"", b"", b"")), None);
        // Lengths beyond the end of the data.
        let mut long = raw(kernel::KIND_EXEC, 0, b"/f\0", b"a\0", b"x\0");
        for at in [
            offset_of!(kernel::Event, cwd_len),
            offset_of!(kernel::Event, args_len),
        ] {
            let before = long.clone();
            long[at..at + 4].fill(0xff);
            assert_eq!(sent(&long), None);
            long = before;
        }
    }
}
