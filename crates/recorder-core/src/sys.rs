//! The only module of this crate with `unsafe` code: starting the agent, signal
//! settings, and extended attributes.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};

use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::libc;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::unistd::{pipe2, read, write};

use crate::helper::Ticket;
use crate::overlay::Overlay;

/// Signals that the terminal sends to the agent and to this process alike.
const KEYBOARD: [Signal; 2] = [Signal::SIGINT, Signal::SIGQUIT];

/// The settings that [`ignore_keyboard_signals`] replaced.
#[derive(Clone, Copy)]
pub(crate) struct SavedSignals([SigAction; 2]);

/// Ctrl-C belongs to the agent. This process must outlive it.
pub(crate) fn ignore_keyboard_signals() -> nix::Result<SavedSignals> {
    set_keyboard_signals(SigHandler::SigIgn)
}

/// Undoes [`ignore_keyboard_signals`].
pub(crate) fn restore_keyboard_signals(saved: SavedSignals) -> nix::Result<()> {
    for (signal, action) in KEYBOARD.into_iter().zip(&saved.0) {
        // SAFETY: restores settings that were valid in this same program.
        unsafe { sigaction(signal, action) }?;
    }
    Ok(())
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn note_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

/// From now on, Ctrl-C is only noted. See [`interrupted`].
pub(crate) fn note_interrupts() -> nix::Result<()> {
    set_keyboard_signals(SigHandler::Handler(note_interrupt)).map(drop)
}

/// Whether Ctrl-C was pressed since the last call.
pub(crate) fn interrupted() -> bool {
    INTERRUPTED.swap(false, Ordering::Relaxed)
}

fn set_keyboard_signals(handler: SigHandler) -> nix::Result<SavedSignals> {
    let action = SigAction::new(handler, SaFlags::SA_RESTART, SigSet::empty());
    let [int, quit] = KEYBOARD;
    // SAFETY: the only handler used is `note_interrupt`, which just stores to an
    // atomic, and that is allowed in a signal handler.
    unsafe {
        Ok(SavedSignals([
            sigaction(int, &action)?,
            sigaction(quit, &action)?,
        ]))
    }
}

/// Stands for [`Ticket::request`] among the steps of [`Overlay::enter`].
const REQUEST_STEP: u8 = u8::MAX;

pub(crate) enum StartError {
    /// A step of [`Overlay::enter`] failed.
    Overlay(u8, Errno),
    /// The helper did not agree to record the process.
    Helper(Errno),
    /// The program could not be started.
    Program(io::Error),
}

/// Starts `command` inside the overlay, with the signal settings that this
/// process had at first. With a ticket, it starts only once it is recorded.
pub(crate) fn spawn(
    mut command: Command,
    overlay: Overlay,
    signals: SavedSignals,
    ticket: Option<Ticket>,
) -> Result<Child, StartError> {
    let error = |e: Errno| StartError::Program(e.into());
    let (report, reporter): (OwnedFd, OwnedFd) = pipe2(OFlag::O_CLOEXEC).map_err(error)?;
    let prepare = move || {
        restore_keyboard_signals(signals)?;
        let request = || ticket.map_or(Ok(()), Ticket::request);
        let entered = overlay.enter();
        entered
            .and_then(|()| request().map_err(|errno| (REQUEST_STEP, errno)))
            .map_err(|(step, errno)| {
                // If this fails too, the error is reported without its step.
                let _ = write(&reporter, &[step]);
                errno.into()
            })
    };
    // SAFETY: `prepare` runs between fork and exec. It only makes system calls,
    // with everything they need allocated beforehand.
    unsafe { command.pre_exec(prepare) };

    let result = command.spawn();
    // Closes this side's copy of `reporter`, so that reading cannot block.
    drop(command);
    result.map_err(|error| {
        let mut step = [0];
        match (read(&report, &mut step), error.raw_os_error()) {
            (Ok(1), Some(errno)) if step[0] == REQUEST_STEP => {
                StartError::Helper(Errno::from_raw(errno))
            }
            (Ok(1), Some(errno)) => StartError::Overlay(step[0], Errno::from_raw(errno)),
            _ => StartError::Program(error),
        }
    })
}

/// Reads a short extended attribute, without following a link. Longer values
/// than expected give an error.
pub(crate) fn attribute(path: &Path, name: &CStr) -> io::Result<Option<Vec<u8>>> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut value = vec![0; 64];
    // SAFETY: both names end in NUL, and the length is that of the buffer.
    let length = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    match usize::try_from(length) {
        Ok(length) => {
            value.truncate(length);
            Ok(Some(value))
        }
        Err(_) => match io::Error::last_os_error() {
            e if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) => Ok(None),
            e => Err(e),
        },
    }
}

/// The names of an entry's extended attributes, without following a link. Unlike
/// the values, they can be read without read access to the entry.
pub(crate) fn attribute_names(path: &Path) -> io::Result<Vec<Vec<u8>>> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // The kernel's limit for all names together.
    let mut names = vec![0; 65536];
    // SAFETY: the path ends in NUL, and the length is that of the buffer.
    let length = unsafe { libc::llistxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    let Ok(length) = usize::try_from(length) else {
        return match io::Error::last_os_error() {
            e if e.raw_os_error() == Some(libc::EOPNOTSUPP) => Ok(Vec::new()),
            e => Err(e),
        };
    };
    names.truncate(length);
    let names = names.split(|byte: &u8| *byte == 0);
    Ok(names
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}
