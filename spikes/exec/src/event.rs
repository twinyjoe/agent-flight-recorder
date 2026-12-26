//! Layout shared by the kernel-side program and the loader.

pub const KIND_EXEC: u32 = 1;
pub const KIND_EXIT: u32 = 2;

/// The argument list was longer than `ARGS_MAX`.
pub const ARGS_TRUNCATED: u32 = 1;
/// The argument list could not be read from the process.
pub const ARGS_UNREADABLE: u32 = 2;
/// The working directory was too long or too deep to record in full.
pub const CWD_TRUNCATED: u32 = 4;

pub const FILE_MAX: usize = 512;
pub const CWD_MAX: usize = 2048;
pub const ARGS_MAX: usize = 16384;

/// `args` is last, so an event is cut off after `args_len` bytes of it.
/// An exit event ends before `file`.
#[repr(C)]
pub struct Event {
    pub time_ns: u64,
    pub kind: u32,
    pub flags: u32,
    pub pid: u32,
    pub parent_pid: u32,
    /// Wait status, for exit events.
    pub status: i32,
    pub args_total: u32,
    pub args_len: u32,
    pub cwd_len: u32,
    /// The path given to `execve`, ending in NUL.
    pub file: [u8; FILE_MAX],
    /// Path components from the innermost outwards, each ending in NUL.
    pub cwd: [u8; CWD_MAX],
    /// Arguments, each ending in NUL.
    pub args: [u8; ARGS_MAX],
}

/// Indexes into the `STATS` map.
pub const STAT_FORKS: u32 = 0;
pub const STAT_EXECS: u32 = 1;
pub const STAT_EXITS: u32 = 2;
/// Events that did not fit in the ring buffer.
pub const STAT_LOST_EVENTS: u32 = 3;
/// Child processes that could not be added to the tracked set.
pub const STAT_LOST_CHILDREN: u32 = 4;
pub const STAT_COUNT: u32 = 5;
