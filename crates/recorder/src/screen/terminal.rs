//! Takes over the terminal, and gives it back in every case: after a decision, an
//! error, a panic, or a signal that ends the program.

use std::io::{self, stdin};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::panic::{self, PanicHookInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigSet, SigmaskHow, Signal, raise};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::sys::termios::{FlushArg, tcflush};
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::execute;
use ratatui::crossterm::style::Print;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

/// Whether the terminal has to be restored.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// Signals that would end the program and leave the terminal unusable.
const ENDING: [Signal; 4] = [
    Signal::SIGHUP,
    Signal::SIGINT,
    Signal::SIGQUIT,
    Signal::SIGTERM,
];

/// Asks for clicks, the wheel and movements with a button held down, in the form that
/// also works in wide windows. The library would ask for every movement, which is a
/// lot to read for nothing.
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// The terminal while the screen is open.
pub struct Open {
    mask: SigSet,
    /// Receives a signal when the window gets another size.
    resized: SignalFd,
    /// Closing it ends the thread.
    alive: Option<UnixStream>,
    watcher: Option<JoinHandle<()>>,
}

impl Open {
    pub fn enter() -> io::Result<Self> {
        let ending: SigSet = ENDING.into_iter().collect();
        let resized = SigSet::from(Signal::SIGWINCH);
        let resized_fd = SignalFd::with_flags(&resized, flags())?;
        // Threads that start later inherit this, so the signals only arrive here
        // and in the watcher. The library that reads the keys must not see the
        // one for the size: a key that arrives with it would get stuck.
        let mask = (ending | resized).thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
        let mut open = Self {
            mask,
            resized: resized_fd,
            alive: None,
            watcher: None,
        };
        let signals = SignalFd::with_flags(&ending, flags())?;
        let (alive, watched) = UnixStream::pair()?;
        open.alive = Some(alive);
        let watcher = thread::Builder::new().spawn(move || watch(&signals, &watched))?;
        open.watcher = Some(watcher);

        TAKEN.store(true, Ordering::SeqCst);
        enable_raw_mode()?;
        // Keys that were meant for the agent must not decide anything here.
        forget_input()?;
        execute!(io::stderr(), EnterAlternateScreen, Print(MOUSE_ON))?;
        Ok(open)
    }

    /// Waits for a key or a new window size. The library that reads the keys would
    /// never return after the terminal is gone, so it must only be called if this
    /// says `Ready`.
    pub fn wait(&self, time: Duration) -> io::Result<Input> {
        let input = stdin();
        let mut ready = [
            PollFd::new(input.as_fd(), PollFlags::POLLIN),
            PollFd::new(self.resized.as_fd(), PollFlags::POLLIN),
        ];
        let time = PollTimeout::try_from(time).unwrap_or(PollTimeout::MAX);
        match poll(&mut ready, time) {
            Ok(0) | Err(Errno::EINTR) => return Ok(Input::Nothing),
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
        if ready[1].any() == Some(true) {
            self.resized.read_signal()?;
        }
        let events = ready[0].revents().unwrap_or(PollFlags::POLLERR);
        let gone = PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL;
        Ok(if events.intersects(gone) {
            Input::Closed
        } else if events.is_empty() {
            Input::Nothing
        } else {
            Input::Ready
        })
    }
}

fn flags() -> SfdFlags {
    SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK
}

/// Throws away what was typed and not read yet.
pub fn forget_input() -> io::Result<()> {
    Ok(tcflush(stdin(), FlushArg::TCIFLUSH)?)
}

impl Drop for Open {
    fn drop(&mut self) {
        restore();
        self.alive = None;
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        // A signal that has just arrived ends the program here.
        let _ = self.mask.thread_set_mask();
    }
}

/// If it fails, the terminal is most likely gone.
fn restore() {
    if TAKEN.swap(false, Ordering::SeqCst) {
        let _ = execute!(io::stderr(), Print(MOUSE_OFF), LeaveAlternateScreen, Show);
        let _ = disable_raw_mode();
    }
}

/// Waits for a signal, restores the terminal and lets the signal do its work.
/// Nothing was decided, so the session stays pending.
fn watch(signals: &SignalFd, alive: &UnixStream) {
    loop {
        let mut ready = [
            PollFd::new(signals.as_fd(), PollFlags::POLLIN),
            PollFd::new(alive.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut ready, PollTimeout::NONE) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => return,
        }
        if ready[0].any() != Some(true) {
            return;
        }
        let Ok(Some(info)) = signals.read_signal() else {
            return;
        };
        restore();
        let number = i32::try_from(info.ssi_signo).unwrap_or(0);
        if let Ok(signal) = Signal::try_from(number) {
            let _ = SigSet::from(signal).thread_unblock();
            let _ = raise(signal);
        }
        // Only if the program was started with this signal ignored.
        std::process::exit(128 + number);
    }
}

pub enum Input {
    Ready,
    Nothing,
    /// The terminal is gone.
    Closed,
}

type Hook = dyn Fn(&PanicHookInfo<'_>) + Send + Sync;

/// While it exists, a panic restores the terminal before its message is printed,
/// which would otherwise disappear with the screen.
pub struct PanicHook {
    before: Arc<Hook>,
}

impl PanicHook {
    pub fn install() -> Self {
        let before: Arc<Hook> = Arc::from(panic::take_hook());
        let (next, screen) = (Arc::clone(&before), thread::current().id());
        panic::set_hook(Box::new(move |info| {
            // The thread that reads files reports its own panics.
            if thread::current().id() == screen {
                restore();
                next(info);
            }
        }));
        Self { before }
    }
}

impl Drop for PanicHook {
    fn drop(&mut self) {
        let before = Arc::clone(&self.before);
        panic::set_hook(Box::new(move |info| before(info)));
    }
}
