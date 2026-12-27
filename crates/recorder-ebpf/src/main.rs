//! Kernel side of the command log. It follows one process tree through fork,
//! exec and exit, and never changes what a process does.

#![no_std]
#![no_main]

use core::mem::offset_of;
use core::ptr::{addr_of, addr_of_mut};

use aya_ebpf::Global;
use aya_ebpf::helpers::{bpf_get_current_pid_tgid, bpf_probe_read_kernel, generated};
use aya_ebpf::macros::{btf_tracepoint, map};
use aya_ebpf::maps::{HashMap, PerCpuArray, RingBuf};
use aya_ebpf::programs::BtfTracePointContext;

use recorder_common::kernel::*;

#[map]
static EVENTS: RingBuf = RingBuf::with_byte_size(16 * 1024 * 1024, 0);
/// Process IDs (thread group IDs) in the recorded tree.
#[map]
static TRACKED: HashMap<u32, u8> = HashMap::with_max_entries(65536, 0);
#[map]
static STATS: PerCpuArray<u64> = PerCpuArray::with_max_entries(STAT_COUNT, 0);
/// An event is too big for the 512-byte stack. Tracepoints run with preemption
/// off, so one buffer per CPU is enough.
#[map]
static SCRATCH: PerCpuArray<Event> = PerCpuArray::with_max_entries(1, 0);

// Field offsets in this kernel, filled in by the loader from its BTF.
macro_rules! offsets {
    ($($name:ident),* $(,)?) => {
        $(#[unsafe(no_mangle)] static $name: Global<u32> = Global::new(0);)*
    };
}
offsets!(
    TASK_TGID,
    TASK_REAL_PARENT,
    TASK_FS,
    TASK_MM,
    TASK_SIGNAL,
    TASK_EXIT_CODE,
    MM_ARG_START,
    MM_ARG_END,
    FS_PWD,
    PATH_MNT,
    PATH_DENTRY,
    DENTRY_PARENT,
    DENTRY_NAME,
    QSTR_NAME,
    VFSMOUNT_ROOT,
    MOUNT_MNT,
    MOUNT_PARENT,
    MOUNT_MOUNTPOINT,
    BINPRM_FILENAME,
    SIGNAL_LIVE,
);

const NAME_MAX: usize = 256;
const MAX_DEPTH: u32 = 64;

/// Reads a field from kernel memory. A bad address gives zero, not a fault.
#[inline(always)]
fn field<T: Copy + Default>(base: u64, offset: &Global<u32>) -> T {
    let address = base.wrapping_add(u64::from(offset.load()));
    // SAFETY: the helper checks the address, and T is a plain integer.
    unsafe { bpf_probe_read_kernel(address as *const T) }.unwrap_or_default()
}

#[inline(always)]
fn count(stat: u32) {
    if let Some(value) = STATS.get_ptr_mut(stat) {
        // SAFETY: a valid per-CPU slot, with preemption off.
        unsafe { *value += 1 };
    }
}

#[inline(always)]
fn is_tracked(pid: u32) -> bool {
    TRACKED.get_ptr(&pid).is_some()
}

#[inline(always)]
fn current_pid() -> u32 {
    (bpf_get_current_pid_tgid() >> 32) as u32
}

/// Fills the fields that every event has.
#[inline(always)]
fn start_event(event: *mut Event, kind: u32, pid: u32, parent: u32) {
    // SAFETY: `event` is this CPU's scratch slot.
    unsafe {
        (*event).time_ns = generated::bpf_ktime_get_boot_ns();
        (*event).kind = kind;
        (*event).flags = 0;
        (*event).pid = pid;
        (*event).parent_pid = parent;
        (*event).status = 0;
        (*event).args_len = 0;
        (*event).cwd_len = 0;
        (*event).unused = 0;
    }
}

#[inline(always)]
fn parent_pid(task: u64) -> u32 {
    field(field(task, &TASK_REAL_PARENT), &TASK_TGID)
}

#[inline(always)]
fn send(event: *mut Event, size: u64) {
    // SAFETY: callers pass a size of at most `size_of::<Event>()`.
    let result = unsafe {
        generated::bpf_ringbuf_output(addr_of!(EVENTS).cast_mut().cast(), event.cast(), size, 0)
    };
    if result != 0 {
        count(STAT_LOST_EVENTS);
    }
}

/// Runs in the parent, before the child can run.
#[btf_tracepoint(function = "sched_process_fork")]
pub fn on_fork(ctx: BtfTracePointContext) -> i32 {
    let parent = current_pid();
    if !is_tracked(parent) {
        return 0;
    }
    let child: u32 = field(ctx.arg::<*const u8>(1) as u64, &TASK_TGID);
    if child == parent {
        return 0; // A new thread, not a new process.
    }
    if TRACKED.insert(&child, &1, 0).is_err() {
        count(STAT_LOST_PROCESSES);
        return 0;
    }
    if let Some(event) = SCRATCH.get_ptr_mut(0) {
        // Not the child's parent field: that can be another process.
        start_event(event, KIND_FORK, child, parent);
        send(event, offset_of!(Event, file) as u64);
    }
    0
}

/// Runs after a successful exec, when the new arguments are in place.
#[btf_tracepoint(function = "sched_process_exec")]
pub fn on_exec(ctx: BtfTracePointContext) -> i32 {
    let pid = current_pid();
    if !is_tracked(pid) {
        return 0;
    }
    let Some(event) = SCRATCH.get_ptr_mut(0) else {
        return 0;
    };
    let task = ctx.arg::<*const u8>(0) as u64;
    let binprm = ctx.arg::<*const u8>(2) as u64;
    start_event(event, KIND_EXEC, pid, parent_pid(task));

    let file: u64 = field(binprm, &BINPRM_FILENAME);
    // SAFETY: the helper writes at most FILE_MAX bytes and checks the source.
    unsafe {
        (*event).file[0] = 0;
        let copied = generated::bpf_probe_read_kernel_str(
            addr_of_mut!((*event).file).cast(),
            FILE_MAX as u32,
            file as *const _,
        );
        // A full buffer also fits a path of exactly that length.
        let last = file.wrapping_add(FILE_MAX as u64 - 1) as *const u8;
        if copied == FILE_MAX as i64 && bpf_probe_read_kernel(last).unwrap_or(0) != 0 {
            (*event).flags |= FILE_CUT;
        }
    }
    read_cwd(event, task);
    let args_len = read_args(event, task);
    send(event, offset_of!(Event, args) as u64 + args_len);
    0
}

/// Runs for every exiting thread. The process ends with its last thread.
#[btf_tracepoint(function = "sched_process_exit")]
pub fn on_exit(ctx: BtfTracePointContext) -> i32 {
    let pid = current_pid();
    if !is_tracked(pid) {
        return 0;
    }
    let task = ctx.arg::<*const u8>(0) as u64;
    let live: i32 = field(field(task, &TASK_SIGNAL), &SIGNAL_LIVE);
    // Two threads can both see zero. Only one of them removes the entry.
    if live != 0 || TRACKED.remove(&pid).is_err() {
        return 0;
    }
    let Some(event) = SCRATCH.get_ptr_mut(0) else {
        return 0;
    };
    start_event(event, KIND_EXIT, pid, parent_pid(task));
    // SAFETY: `event` is this CPU's scratch slot.
    unsafe { (*event).status = field(task, &TASK_EXIT_CODE) };
    send(event, offset_of!(Event, file) as u64);
    0
}

/// Copies the argument list and returns the number of bytes copied.
#[inline(always)]
fn read_args(event: *mut Event, task: u64) -> u64 {
    let mm: u64 = field(task, &TASK_MM);
    let start: u64 = field(mm, &MM_ARG_START);
    let end: u64 = field(mm, &MM_ARG_END);
    let total = end.saturating_sub(start);
    let mut len = total;
    // SAFETY: `len` is at most ARGS_MAX, and the helper checks the source.
    unsafe {
        if len > ARGS_MAX as u64 {
            len = ARGS_MAX as u64;
            (*event).flags |= ARGS_CUT;
        }
        let result = generated::bpf_probe_read_user(
            addr_of_mut!((*event).args).cast(),
            len as u32,
            start as *const _,
        );
        if result != 0 {
            (*event).flags |= ARGS_UNREADABLE;
            return 0;
        }
        (*event).args_len = len as u32;
    }
    len
}

/// Walks from the working directory up to the root of the mount namespace.
///
/// The length stays in memory, not in a register. Otherwise the kernel checks
/// every possible length at every step when it loads this program, which takes
/// almost a second.
#[inline(always)]
fn read_cwd(event: *mut Event, task: u64) {
    let fs: u64 = field(task, &TASK_FS);
    let pwd = fs.wrapping_add(u64::from(FS_PWD.load()));
    let mut mount: u64 = field(pwd, &PATH_MNT);
    let mut dentry: u64 = field(pwd, &PATH_DENTRY);
    // SAFETY: `event` is this CPU's scratch slot.
    let length = unsafe { addr_of_mut!((*event).cwd_len) };
    let mut complete = false;

    for _ in 0..MAX_DEPTH {
        let parent: u64 = field(dentry, &DENTRY_PARENT);
        let mount_root: u64 = field(mount, &VFSMOUNT_ROOT);
        if dentry == mount_root {
            // Continue in the mount that this one sits on.
            let this = mount.wrapping_sub(u64::from(MOUNT_MNT.load()));
            let below: u64 = field(this, &MOUNT_PARENT);
            if below == this {
                complete = true;
                break;
            }
            dentry = field(this, &MOUNT_MOUNTPOINT);
            mount = below.wrapping_add(u64::from(MOUNT_MNT.load()));
            continue;
        }
        // SAFETY: as above.
        let len = unsafe { length.read_volatile() } as usize;
        if dentry == parent || len > CWD_MAX - NAME_MAX {
            break;
        }
        let name: u64 = field(
            dentry.wrapping_add(u64::from(DENTRY_NAME.load())),
            &QSTR_NAME,
        );
        // SAFETY: `len` leaves NAME_MAX bytes free, and the helper checks the source.
        let copied = unsafe {
            generated::bpf_probe_read_kernel_str(
                addr_of_mut!((*event).cwd).cast::<u8>().add(len).cast(),
                NAME_MAX as u32,
                name as *const _,
            )
        };
        if copied <= 0 {
            break;
        }
        // SAFETY: as above.
        unsafe { length.write_volatile(len as u32 + copied as u32) };
        dentry = parent;
    }
    if !complete {
        // SAFETY: as above.
        unsafe { (*event).flags |= CWD_CUT };
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

// Several helpers are only available to GPL-compatible programs.
#[unsafe(link_section = "license")]
#[unsafe(no_mangle)]
static LICENSE: [u8; 13] = *b"Dual MIT/GPL\0";
