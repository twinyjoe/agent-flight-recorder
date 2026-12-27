//! The privileged helper of `recorder`. It records the commands of one process
//! tree and passes them on over the socket that it gets as standard input.
//!
//! Anyone can start it, so it treats its caller as hostile: it takes no
//! arguments, and records only a process that asks for it by itself. See
//! [`recorder_common::message`] for the exchange.

mod btf;
mod privileges;
mod recording;

use std::error::Error;
use std::io::{self, IoSliceMut};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::process::ExitCode;
use std::{env, fs};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, SockType, UnixCredentials, getsockopt, recvmsg, send,
    setsockopt, sockopt,
};
use nix::unistd::getuid;
use recorder_common::message::{BUILD_ID, MESSAGE_MAX, Message, REQUEST, encode_event};

use recording::Recording;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The kernel gives the first process ID namespace this fixed number.
const FIRST_PID_NAMESPACE: u64 = 0xeffffffc;

fn main() -> ExitCode {
    let input = io::stdin();
    let socket = Socket(input.as_fd());
    if env::args_os().len() > 1 || socket.prepare().is_err() {
        eprintln!("recorder-bpf: only `recorder` can use this program");
        return ExitCode::from(2);
    }
    match run(&socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // If `recorder` is gone, nobody is left to tell.
            let _ = socket.send(&Message::Failed(explain(error.as_ref())));
            ExitCode::FAILURE
        }
    }
}

fn run(socket: &Socket) -> Result<()> {
    if !privileges::check()? {
        return socket.send(&Message::Unprivileged);
    }
    // Inside a container, the kernel-side program sees other process IDs.
    if fs::metadata("/proc/self/ns/pid")?.ino() != FIRST_PID_NAMESPACE {
        return Err("this is a container, which has process IDs of its own".into());
    }
    let mut recording = Recording::start()?;
    privileges::drop_all()?;
    socket.send(&Message::Ready(BUILD_ID.into()))?;

    let Some(pid) = socket.request()? else {
        return Ok(());
    };
    recording.track(pid)?;
    socket.send(&Message::Tracking)?;

    let mut buffer = Vec::with_capacity(MESSAGE_MAX);
    let mut pass_on = |event: &[u8]| {
        encode_event(event, &mut buffer).ok_or("an event is malformed")?;
        socket.send_bytes(&buffer)
    };
    while !wait(recording.as_fd(), socket.0)? {
        recording.drain(&mut pass_on)?;
    }
    recording.stop();
    recording.drain(&mut pass_on)?;
    socket.send(&Message::End(recording.lost()?))
}

/// Waits for events. Returns whether it is time to stop.
fn wait(events: BorrowedFd<'_>, socket: BorrowedFd<'_>) -> Result<bool> {
    let mut ready = [events, socket].map(|fd| PollFd::new(fd, PollFlags::POLLIN));
    match poll(&mut ready, PollTimeout::NONE) {
        // Nothing but the end can arrive on the socket.
        Ok(_) => Ok(ready[1].any().unwrap_or(true)),
        Err(Errno::EINTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

struct Socket<'a>(BorrowedFd<'a>);

impl Socket<'_> {
    /// Asks the kernel to name the sender of each message. Fails if this is not
    /// the right kind of socket.
    fn prepare(&self) -> nix::Result<()> {
        if getsockopt(&self.0, sockopt::SockType)? != SockType::SeqPacket {
            return Err(Errno::EPROTOTYPE);
        }
        setsockopt(&self.0, sockopt::PassCred, &true)
    }

    fn send(&self, message: &Message) -> Result<()> {
        self.send_bytes(&message.encode().ok_or("a message has no format")?)
    }

    fn send_bytes(&self, message: &[u8]) -> Result<()> {
        loop {
            match send(self.0.as_raw_fd(), message, MsgFlags::MSG_NOSIGNAL) {
                Err(Errno::EINTR) => {}
                result => return Ok(result.map(drop)?),
            }
        }
    }

    /// Waits for the process to record, and returns its ID. The number comes
    /// from the kernel, so a caller cannot name another process. Returns `None`
    /// if the caller has gone.
    fn request(&self) -> Result<Option<u32>> {
        let mut data = [0; REQUEST.len() + 1];
        let mut space = nix::cmsg_space!(UnixCredentials);
        let mut parts = [IoSliceMut::new(&mut data)];
        let flags = MsgFlags::MSG_CMSG_CLOEXEC;
        let message = loop {
            match recvmsg::<()>(self.0.as_raw_fd(), &mut parts, Some(&mut space), flags) {
                Err(Errno::EINTR) => {}
                result => break result?,
            }
        };
        let length = message.bytes;
        let sender = message.cmsgs()?.find_map(|part| match part {
            ControlMessageOwned::ScmCredentials(sender) => Some(sender),
            _ => None,
        });
        if length == 0 {
            return Ok(None);
        }
        match sender {
            Some(sender) if data[..length] == *REQUEST && sender.uid() == getuid().as_raw() => {
                // Zero stands for a process that this one cannot see.
                match u32::try_from(sender.pid()) {
                    Ok(pid @ 1..) => Ok(Some(pid)),
                    _ => Err("the process to record is not visible".into()),
                }
            }
            _ => Err("the request to record is not valid".into()),
        }
    }
}

fn explain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
