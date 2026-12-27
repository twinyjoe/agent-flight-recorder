//! Runs the agent in its overlay and waits until its whole process tree has
//! ended.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::prctl::set_child_subreaper;
use nix::sys::signal::{Signal, kill, raise};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{Pid, getpid};
use recorder_common::message::Lost;

use crate::commands::Recording;
use crate::helper::Helper;
use crate::log::Writer;
use crate::overlay::{self, Overlay};
use crate::session::{Session, Store};
use crate::sys::{self, SavedSignals, StartError};
use crate::terminal::Terminal;
use crate::{Error, Result};

const POLL: Duration = Duration::from_millis(50);
/// Enough for a signal to reach every process of a group.
const SETTLE: Duration = Duration::from_millis(20);
/// Many programs leave helpers that end by themselves within a moment.
const QUIET: Duration = Duration::from_secs(1);
/// How long processes get to end after a polite request.
const PATIENCE: Duration = Duration::from_secs(3);

/// What happens while a session runs, for the user interface to report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The session has ended, but not all of its commands were recorded.
    Incomplete(Missing),
    /// The agent has ended, but this many of its processes have not. Ctrl-C
    /// stops them.
    StillRunning(usize),
    /// The user pressed Ctrl-C, so the remaining processes are being stopped.
    Stopping,
}

/// What the record of the commands lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// This many events and processes, at least one of them.
    Some { events: u64, processes: u64 },
    /// Everything after an unknown moment, because the helper ended too early.
    Rest,
    /// Everything after an unknown moment, because the log could not be written.
    Unwritten(io::ErrorKind),
}

impl Missing {
    pub(crate) fn from_counts(lost: Lost) -> Option<Self> {
        let Lost { events, processes } = lost;
        (events > 0 || processes > 0).then_some(Self::Some { events, processes })
    }
}

/// Runs `command` over `project` and returns the session, waiting for a
/// decision. If the agent cannot start, no session is left behind.
///
/// The helper at the path `helper` records the commands. Without one, only file
/// changes are recorded.
///
/// Changes signal settings and collects child processes for the whole program,
/// so nothing else in it may do either at the same time.
pub fn run(
    store: &Store,
    project: &Path,
    command: &[OsString],
    helper: Option<&Path>,
    started: impl FnOnce(&Session),
    mut notify: impl FnMut(Notice),
) -> Result<Session> {
    // First, so that a system without it does not even get a session.
    let helper = helper.map(Helper::start).transpose()?;
    let mut session = store.create(command, project, helper.is_some())?;
    // Checked again now that a keep can see this session, so that neither can
    // miss the other.
    if let Err(error) = store.check_no_keep(project) {
        session.remove_unstarted(store)?;
        return Err(error);
    }
    let terminal = Terminal::save();
    let log = helper.as_ref().map(|_| Writer::create(session.dir()));
    let started = log.transpose().and_then(|log| {
        let started = start(&session, project, command, helper.as_ref(), started)?;
        Ok((started, log))
    });
    let ((agent, signals), log) = match started {
        Ok(started) => started,
        Err(error) => {
            session.remove_unstarted(store)?;
            return Err(error);
        }
    };
    let mut recording = helper
        .zip(log)
        .map(|(helper, log)| Recording::new(helper, log));
    let exit_code = wait_for_agent(agent, &mut recording)?;
    if let Some(terminal) = terminal {
        terminal.restore();
    }
    wait_for_the_rest(&mut recording, &mut notify)?;
    session.finish(exit_code)?;
    if let Some(missing) = recording.and_then(|recording| recording.missing()) {
        notify(Notice::Incomplete(missing));
    }
    // The decision is saved as open, so Ctrl-C may end this program again.
    sys::restore_keyboard_signals(signals).map_err(process("set up signals"))?;
    Ok(session)
}

fn start(
    session: &Session,
    project: &Path,
    command: &[OsString],
    helper: Option<&Helper>,
    started: impl FnOnce(&Session),
) -> Result<(Pid, SavedSignals)> {
    let id = &session.meta().id;
    session.create_overlay_directories(project)?;
    let overlay = Overlay::new(id, project, &session.upper(), &session.work())?;
    let (program, args) = command.split_first().ok_or_else(|| Error::Start {
        program: OsString::new(),
        source: Errno::ENOENT.into(),
    })?;

    // Processes that the agent detaches become children of this one.
    set_child_subreaper(true).map_err(process("follow the agent's processes"))?;
    let signals = sys::ignore_keyboard_signals().map_err(process("set up signals"))?;
    started(session);
    let mut command = Command::new(program);
    command.args(args);
    let ticket = helper.map(Helper::ticket);
    let child = sys::spawn(command, overlay, signals, ticket).map_err(|error| match error {
        StartError::Helper(errno) => match helper {
            Some(helper) => helper.refusal(errno),
            None => process("start the agent")(errno),
        },
        StartError::Overlay(step, errno) => overlay::error(step, errno),
        StartError::Program(source) => Error::Start {
            program: program.clone(),
            source,
        },
    })?;
    // Process IDs always fit.
    Ok((Pid::from_raw(child.id().cast_signed()), signals))
}

/// Waits for the agent itself, and returns its status as a shell would.
fn wait_for_agent(agent: Pid, recording: &mut Option<Recording>) -> Result<u8> {
    loop {
        match waitpid(None, Some(WaitPidFlag::WUNTRACED)) {
            Ok(WaitStatus::Exited(pid, code)) if pid == agent => {
                // The kernel keeps only the lowest byte.
                return Ok(code.to_le_bytes()[0]);
            }
            Ok(WaitStatus::Signaled(pid, signal, _)) if pid == agent => {
                return Ok(128 + (signal as i32).to_le_bytes()[0]);
            }
            Ok(WaitStatus::Stopped(pid, _)) if pid == agent => {
                // Ctrl-Z stops this process too, and `fg` wakes both. This report
                // is then out of date, or will be in a moment.
                sleep(SETTLE);
                if !is_stopped(agent) {
                    continue;
                }
                // The agent suspended only itself. Do the same, so that the user's
                // shell takes over, and wake the agent when the shell wakes us.
                raise(Signal::SIGTSTP).map_err(process("suspend"))?;
                ignore_gone(kill(agent, Signal::SIGCONT)).map_err(process("resume the agent"))?;
            }
            Ok(status) => note_end(recording, status),
            Err(Errno::EINTR) => {}
            Err(error) => return Err(process("wait for the agent")(error)),
        }
    }
}

/// Waits for processes that the agent left running. The overlay stays in use,
/// and the changes can still grow, until the last one ends.
///
/// The helper is a child of this process too, so it has to end first.
fn wait_for_the_rest(
    recording: &mut Option<Recording>,
    notify: &mut impl FnMut(Notice),
) -> Result<()> {
    sys::note_interrupts().map_err(process("set up signals"))?;
    let start = Instant::now();
    let mut reported = false;
    let mut stopping: Option<Instant> = None;
    while collect_ended(recording)? {
        let helper = recording.as_ref().and_then(Recording::helper);
        let left = others(helper).len();
        if let Some(recording) = recording {
            match (left, recording.has_stopped()) {
                (0, false) => {
                    recording.stop()?;
                    continue;
                }
                // A look at all processes can miss a new one. The session still
                // waits for it, because it ends only without any children.
                (1.., true) => recording.note_unrecorded(),
                _ => {}
            }
        }
        if !reported && left > 0 && start.elapsed() >= QUIET {
            notify(Notice::StillRunning(left));
            reported = true;
        }
        if sys::interrupted() && stopping.is_none() {
            notify(Notice::Stopping);
            reported = true;
            stopping = Some(Instant::now());
            signal_all(Signal::SIGTERM, helper)?;
        }
        if stopping.is_some_and(|since| since.elapsed() >= PATIENCE) {
            signal_all(Signal::SIGKILL, helper)?;
        }
        sleep(POLL);
    }
    Ok(())
}

/// Collects processes that have ended. Returns whether any others remain.
fn collect_ended(recording: &mut Option<Recording>) -> Result<bool> {
    loop {
        match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) => return Ok(true),
            Err(Errno::ECHILD) => return Ok(false),
            Ok(status) => note_end(recording, status),
            Err(Errno::EINTR) => {}
            Err(error) => return Err(process("wait for the agent's processes")(error)),
        }
    }
}

/// Notices when the helper has ended. Its process ID can then belong to one of
/// the agent's processes.
fn note_end(recording: &mut Option<Recording>, status: WaitStatus) {
    if let (Some(recording), WaitStatus::Exited(pid, _) | WaitStatus::Signaled(pid, ..)) =
        (recording, status)
        && recording.helper() == Some(pid)
    {
        recording.helper_has_ended();
    }
}

/// The agent's processes: all below this one except the helper.
fn others(helper: Option<Pid>) -> Vec<Pid> {
    let mut found = descendants();
    found.retain(|pid| Some(*pid) != helper);
    found
}

fn signal_all(signal: Signal, helper: Option<Pid>) -> Result<()> {
    for pid in others(helper) {
        ignore_gone(kill(pid, signal)).map_err(process("stop the agent's processes"))?;
    }
    Ok(())
}

fn ignore_gone(result: nix::Result<()>) -> nix::Result<()> {
    match result {
        Err(Errno::ESRCH) => Ok(()),
        result => result,
    }
}

/// Finds the processes that still use a session's overlay, for a session whose
/// recorder was killed.
pub(crate) fn processes_in(id: &str) -> Vec<i32> {
    let name = format!(" recorder-{id} ");
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            // Processes of other users cannot be read, and cannot be in there.
            fs::read(entry.path().join("mountinfo")).is_ok_and(|mounts| {
                mounts
                    .windows(name.len())
                    .any(|part| part == name.as_bytes())
            })
        })
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

/// All living processes below this one.
fn descendants() -> Vec<Pid> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        // A process can end while this runs. It is then left out.
        let stat = fs::read(entry.path().join("stat")).unwrap_or_default();
        match state_and_parent(&stat) {
            None | Some(('Z' | 'X', _)) => {}
            Some((_, parent)) => children.entry(parent).or_default().push(pid),
        }
    }
    let mut found = Vec::new();
    let mut next = vec![getpid().as_raw()];
    while let Some(pid) = next.pop() {
        for child in children.remove(&pid).unwrap_or_default() {
            found.push(Pid::from_raw(child));
            next.push(child);
        }
    }
    found
}

/// The state letter and the parent from `/proc/<pid>/stat`. The name before them
/// is in brackets and can itself contain brackets and spaces.
fn state_and_parent(stat: &[u8]) -> Option<(char, i32)> {
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let rest = std::str::from_utf8(&stat[end + 1..]).ok()?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    Some((state, fields.next()?.parse().ok()?))
}

fn is_stopped(pid: Pid) -> bool {
    let stat = fs::read(format!("/proc/{pid}/stat")).unwrap_or_default();
    state_and_parent(&stat).is_some_and(|(state, _)| state == 'T')
}

fn process(action: &'static str) -> impl Fn(nix::Error) -> Error {
    move |source| Error::Process { action, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parent_is_found_after_any_process_name() {
        assert_eq!(state_and_parent(b"12 (sh) S 7 12 12"), Some(('S', 7)));
        let odd = b"12 (a) R 1 (b\xff) T 7 12 12";
        assert_eq!(state_and_parent(odd), Some(('T', 7)));
        assert_eq!(state_and_parent(b""), None);
    }
}
