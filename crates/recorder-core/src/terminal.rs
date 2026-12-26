//! Puts the terminal back in order after the agent. A full-screen program that
//! is killed leaves settings behind that make a prompt unusable.

use std::io::{IsTerminal, stdin};

use nix::sys::signal::{SigSet, SigmaskHow, Signal, pthread_sigmask};
use nix::sys::termios::{SetArg, Termios, tcgetattr, tcsetattr};
use nix::unistd::{getpgrp, tcgetpgrp, tcsetpgrp};

pub(crate) struct Terminal(Termios);

impl Terminal {
    /// Remembers the settings, if this process is in the terminal's foreground.
    pub(crate) fn save() -> Option<Self> {
        let input = stdin();
        if !input.is_terminal() || tcgetpgrp(&input) != Ok(getpgrp()) {
            return None;
        }
        tcgetattr(&input).ok().map(Self)
    }

    /// Takes the foreground back and restores the settings. If that fails, the
    /// session itself is not affected, so there is nothing to report.
    pub(crate) fn restore(&self) {
        // Otherwise the kernel would suspend this process for trying.
        let mut signals = SigSet::empty();
        signals.add(Signal::SIGTTOU);
        let mut before = SigSet::empty();
        if pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&signals), Some(&mut before)).is_ok() {
            let _ = tcsetpgrp(stdin(), getpgrp());
            let _ = tcsetattr(stdin(), SetArg::TCSADRAIN, &self.0);
            let _ = pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&before), None);
        }
    }
}
