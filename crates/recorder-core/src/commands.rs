//! Writes the commands of a session to its log while the agent runs.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use recorder_common::message::Message;

use crate::Result;
use crate::helper::Helper;
use crate::log::Writer;
use crate::run::Missing;

/// How long the helper gets to send what is left. It needs far less, unless it
/// was suspended.
const PATIENCE: Duration = Duration::from_secs(30);

pub(crate) struct Recording {
    helper: Arc<Helper>,
    /// `None` once the helper's process has been collected.
    process: Option<Pid>,
    /// Gets what is missing from the log, once it is finished.
    end: Receiver<Option<Missing>>,
    /// What came from `end`, once the recording was stopped.
    stopped: Option<Option<Missing>>,
}

impl Recording {
    /// Call this only once the agent has started: until then, the agent's own
    /// process reads from the helper.
    pub(crate) fn new(helper: Helper, log: Writer) -> Self {
        // Process IDs always fit.
        let process = Some(Pid::from_raw(helper.id().cast_signed()));
        let helper = Arc::new(helper);
        let (sender, end) = channel();
        let source = Arc::clone(&helper);
        thread::spawn(move || {
            // Nobody listens any more if the session has failed.
            let _ = sender.send(write_all(&source, log));
        });
        Self {
            helper,
            process,
            end,
            stopped: None,
        }
    }

    /// The helper's process, unless it has ended.
    pub(crate) fn helper(&self) -> Option<Pid> {
        self.process
    }

    pub(crate) fn helper_has_ended(&mut self) {
        self.process = None;
    }

    pub(crate) fn has_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// Ends the recording and waits until everything has arrived.
    pub(crate) fn stop(&mut self) -> Result<()> {
        self.helper.stop()?;
        let end = self.end.recv_timeout(PATIENCE).unwrap_or_else(|_| {
            if let Some(process) = self.process {
                // It may have ended by now, which is just as good.
                let _ = kill(process, Signal::SIGKILL);
            }
            Some(Missing::Rest)
        });
        self.stopped = Some(end);
        Ok(())
    }

    /// Something still ran after the recording was stopped.
    pub(crate) fn note_unrecorded(&mut self) {
        self.stopped = Some(Some(Missing::Rest));
    }

    /// What was not recorded, once the session has ended.
    pub(crate) fn missing(&self) -> Option<Missing> {
        // If it was never stopped, the helper ended before the agent did.
        self.stopped.unwrap_or(Some(Missing::Rest))
    }
}

/// Returns what is missing from the log.
fn write_all(helper: &Helper, mut log: Writer) -> Option<Missing> {
    loop {
        match helper.receive() {
            Ok(Some(Message::Event(event))) => log.event(event),
            Ok(Some(Message::End(lost))) => {
                return match log.finish(lost) {
                    Err(kind) => Some(Missing::Unwritten(kind)),
                    Ok(()) => Missing::from_counts(lost),
                };
            }
            // The log then has no end, which marks it as incomplete.
            _ => return Some(Missing::Rest),
        }
    }
}
