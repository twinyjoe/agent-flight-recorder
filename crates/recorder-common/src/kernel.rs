//! Layout of what the kernel-side program passes to the helper.

pub const KIND_EXEC: u32 = 1;
pub const KIND_EXIT: u32 = 2;
pub const KIND_FORK: u32 = 3;

/// The argument list was longer than `ARGS_MAX`.
pub const ARGS_CUT: u32 = 1;
/// The argument list could not be read from the process.
pub const ARGS_UNREADABLE: u32 = 2;
/// The working directory was too long or too deep to record in full.
pub const CWD_CUT: u32 = 4;
/// The program's path was longer than `FILE_MAX`.
pub const FILE_CUT: u32 = 8;

pub const FILE_MAX: usize = 512;
pub const CWD_MAX: usize = 2048;
pub const ARGS_MAX: usize = 16384;

/// `args` is last, so an event is cut off after `args_len` bytes of it.
/// Fork and exit events end before `file`.
#[repr(C)]
pub struct Event {
    /// Time since the system started, including sleep.
    pub time_ns: u64,
    pub kind: u32,
    pub flags: u32,
    /// The process that the event is about. For a fork, the new one.
    pub pid: u32,
    /// For a fork, the process that called it.
    pub parent_pid: u32,
    /// Wait status, for exit events.
    pub status: i32,
    pub args_len: u32,
    pub cwd_len: u32,
    pub unused: u32,
    /// The path given to `execve`, ending in NUL.
    pub file: [u8; FILE_MAX],
    /// Path components from the innermost outwards, each ending in NUL.
    pub cwd: [u8; CWD_MAX],
    /// Arguments, each ending in NUL.
    pub args: [u8; ARGS_MAX],
}

/// Indexes into the `STATS` map.
/// Events that did not fit in the ring buffer.
pub const STAT_LOST_EVENTS: u32 = 0;
/// Child processes that could not be added to the tracked set.
pub const STAT_LOST_PROCESSES: u32 = 1;
pub const STAT_COUNT: u32 = 2;
