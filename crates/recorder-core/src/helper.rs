//! Talks to `recorder-bpf`, the privileged helper that records commands.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, Shutdown, SockFlag, SockType, recv, send, shutdown, socketpair,
};
use recorder_common::message::{BUILD_ID, MESSAGE_MAX, Message, REQUEST, TRACKING_MESSAGE};

use crate::{Error, Result};

/// Where the helper is installed. Nothing else is ever started in its place.
pub const INSTALLED: &str = "/usr/local/libexec/recorder-bpf";

/// A running helper that records, but has no process to record yet.
#[derive(Debug)]
pub struct Helper {
    socket: OwnedFd,
    process: Child,
}

impl Helper {
    /// Starts the helper and waits until it records.
    pub fn start(path: &Path) -> Result<Self> {
        let failed = |source| Error::Helper {
            action: "start",
            source,
        };
        let (ours, theirs) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_CLOEXEC,
        )
        .map_err(|e| failed(e.into()))?;
        let process = Command::new(path)
            .stdin(theirs)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .current_dir("/")
            // Ctrl-C and Ctrl-Z are for the agent.
            .process_group(0)
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => Error::HelperMissing(path.to_owned()),
                _ => failed(e),
            })?;
        let helper = Self {
            socket: ours,
            process,
        };
        match helper.receive()? {
            Some(Message::Ready(id)) if id == BUILD_ID => Ok(helper),
            Some(Message::Unprivileged) => Err(Error::HelperUnprivileged),
            Some(Message::Failed(reason)) => Err(Error::HelperFailed(reason)),
            Some(_) => Err(Error::HelperOutdated),
            None => Err(failed(io::ErrorKind::UnexpectedEof.into())),
        }
    }

    pub fn id(&self) -> u32 {
        self.process.id()
    }

    /// For the process that is to be recorded.
    pub fn ticket(&self) -> Ticket {
        Ticket(self.socket.as_raw_fd())
    }

    /// Why a process that asked to be recorded was not, when all it knows is
    /// this error number.
    pub(crate) fn refusal(&self, errno: Errno) -> Error {
        match self.receive() {
            Ok(Some(Message::Failed(reason))) => Error::HelperFailed(reason),
            _ => Error::Helper {
                action: "get an answer from",
                source: errno.into(),
            },
        }
    }

    /// Waits for the next message. `None` means that the helper has ended, which
    /// is only right after [`Message::End`].
    pub fn receive(&self) -> Result<Option<Message>> {
        let failed = |source| Error::Helper {
            action: "read from",
            source,
        };
        let mut data = vec![0; MESSAGE_MAX];
        let length = loop {
            match recv(self.socket.as_raw_fd(), &mut data, MsgFlags::empty()) {
                Err(Errno::EINTR) => {}
                // It ended without reading everything that was sent to it.
                Ok(0) | Err(Errno::ECONNRESET) => return Ok(None),
                Ok(length) => break length,
                Err(error) => return Err(failed(error.into())),
            }
        };
        match Message::decode(&data[..length]) {
            Some(message) => Ok(Some(message)),
            None => Err(failed(io::ErrorKind::InvalidData.into())),
        }
    }

    /// Tells the helper to stop recording and to send what is left.
    pub fn stop(&self) -> Result<()> {
        match shutdown(self.socket.as_raw_fd(), Shutdown::Write) {
            Ok(()) | Err(Errno::ENOTCONN) => Ok(()),
            Err(error) => Err(Error::Helper {
                action: "stop",
                source: error.into(),
            }),
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Without a caller, the helper ends by itself.
        let _ = shutdown(self.socket.as_raw_fd(), Shutdown::Both);
        let _ = self.process.wait();
    }
}

/// Lets a process ask to be recorded. Valid while the [`Helper`] exists.
#[derive(Clone, Copy, Debug)]
pub struct Ticket(RawFd);

impl Ticket {
    /// Has the calling process recorded, with everything it starts. Meant for
    /// use between fork and exec, so it only makes system calls. The socket
    /// closes at exec.
    pub fn request(self) -> nix::Result<()> {
        send(self.0, REQUEST, MsgFlags::MSG_NOSIGNAL)?;
        let mut answer = [0; TRACKING_MESSAGE.len()];
        // Any other answer stays there, for the recorder to read.
        let length = recv(self.0, &mut answer, MsgFlags::MSG_PEEK)?;
        if answer[..length] == *TRACKING_MESSAGE {
            recv(self.0, &mut answer, MsgFlags::empty()).map(drop)
        } else {
            Err(Errno::EPROTO)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_missing_helper_is_named() {
        let path = Path::new("/nonexistent/recorder-bpf");
        let error = Helper::start(path).unwrap_err();
        assert!(matches!(error, Error::HelperMissing(missing) if missing == path));
    }

    #[test]
    fn other_programs_are_refused() {
        let path = std::env::temp_dir().join(format!("helper-other-{}", std::process::id()));
        let start = |script: &str| {
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            Helper::start(&path).unwrap_err()
        };
        let silent = start("exit 0");
        let older = start(r"printf '\001older' >&0");
        let unprivileged = start(r"printf '\003' >&0");
        let failed = start(r"printf '\002no\033 BTF' >&0");
        fs::remove_file(&path).unwrap();
        assert!(matches!(silent, Error::Helper { .. }), "{silent}");
        assert!(matches!(older, Error::HelperOutdated), "{older}");
        assert!(matches!(unprivileged, Error::HelperUnprivileged));
        assert_eq!(
            failed.to_string(),
            "commands cannot be recorded: no\\u{1b} BTF"
        );
    }
}
