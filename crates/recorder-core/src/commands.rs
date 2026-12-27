//! Receives the commands of a session from the helper while the agent runs.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use recorder_common::message::{Lost, Message};

use crate::Result;
use crate::helper::Helper;
use crate::run::Missing;

/// How long the helper gets to send what is left. It needs far less, unless it
/// was suspended.
const PATIENCE: Duration = Duration::from_secs(30);

pub(crate) struct Recording {
    helper: Arc<Helper>,
    /// `None` once the helper's process has been collected.
    process: Option<Pid>,
    /// Gets the lost counts at the end, or `None` if there was no proper end.
    end: Receiver<Option<Lost>>,
    /// What came from `end`, once the recording was stopped.
    stopped: Option<Option<Lost>>,
}

impl Recording {
    /// Call this only once the agent has started: until then, the agent's own
    /// process reads from the helper.
    pub(crate) fn new(helper: Helper) -> Self {
        // Process IDs always fit.
        let process = Some(Pid::from_raw(helper.id().cast_signed()));
        let helper = Arc::new(helper);
        let (sender, end) = channel();
        let source = Arc::clone(&helper);
        thread::spawn(move || {
            // Nobody listens any more if the session has failed.
            let _ = sender.send(receive_all(&source));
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
            None
        });
        self.stopped = Some(end);
        Ok(())
    }

    /// Something still ran after the recording was stopped.
    pub(crate) fn note_unrecorded(&mut self) {
        self.stopped = Some(None);
    }

    /// What was not recorded, once the session has ended.
    pub(crate) fn missing(&self) -> Option<Missing> {
        match self.stopped.flatten() {
            Some(Lost {
                events: 0,
                processes: 0,
            }) => None,
            Some(Lost { events, processes }) => Some(Missing::Some { events, processes }),
            None => Some(Missing::Rest),
        }
    }
}

fn receive_all(helper: &Helper) -> Option<Lost> {
    loop {
        match helper.receive() {
            Ok(Some(Message::Event(_))) => {}
            Ok(Some(Message::End(lost))) => return Some(lost),
            _ => return None,
        }
    }
}
