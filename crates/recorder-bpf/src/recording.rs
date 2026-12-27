//! Loads the kernel-side program and reads what it records.

use std::fs;
use std::os::fd::{AsFd, BorrowedFd};

use aya::maps::{HashMap, MapData, PerCpuArray, RingBuf};
use aya::programs::BtfTracePoint;
use aya::{Btf, Ebpf, EbpfLoader, include_bytes_aligned};
use recorder_common::kernel::{STAT_LOST_EVENTS, STAT_LOST_PROCESSES};
use recorder_common::message::Lost;

use crate::Result;
use crate::btf::{KERNEL_BTF, KernelTypes};

static PROGRAM: &[u8] = include_bytes_aligned!(env!("EBPF_OBJECT"));

const TRACEPOINTS: [(&str, &str); 3] = [
    ("on_fork", "sched_process_fork"),
    ("on_exec", "sched_process_exec"),
    ("on_exit", "sched_process_exit"),
];

/// Global in the kernel-side program, kernel struct, field.
pub const OFFSETS: [(&str, &str, &str); 20] = [
    ("TASK_TGID", "task_struct", "tgid"),
    ("TASK_REAL_PARENT", "task_struct", "real_parent"),
    ("TASK_FS", "task_struct", "fs"),
    ("TASK_MM", "task_struct", "mm"),
    ("TASK_SIGNAL", "task_struct", "signal"),
    ("TASK_EXIT_CODE", "task_struct", "exit_code"),
    ("MM_ARG_START", "mm_struct", "arg_start"),
    ("MM_ARG_END", "mm_struct", "arg_end"),
    ("FS_PWD", "fs_struct", "pwd"),
    ("PATH_MNT", "path", "mnt"),
    ("PATH_DENTRY", "path", "dentry"),
    ("DENTRY_PARENT", "dentry", "d_parent"),
    ("DENTRY_NAME", "dentry", "d_name"),
    ("QSTR_NAME", "qstr", "name"),
    ("VFSMOUNT_ROOT", "vfsmount", "mnt_root"),
    ("MOUNT_MNT", "mount", "mnt"),
    ("MOUNT_PARENT", "mount", "mnt_parent"),
    ("MOUNT_MOUNTPOINT", "mount", "mnt_mountpoint"),
    ("BINPRM_FILENAME", "linux_binprm", "filename"),
    ("SIGNAL_LIVE", "signal_struct", "live"),
];

pub struct Recording {
    /// Detaches the programs when dropped. The maps below stay usable.
    programs: Option<Ebpf>,
    tracked: HashMap<MapData, u32, u8>,
    stats: PerCpuArray<MapData, u64>,
    events: RingBuf<MapData>,
}

impl Recording {
    /// Starts recording, with no process to record yet. This is the only part
    /// that needs capabilities.
    pub fn start() -> Result<Self> {
        let data = fs::read(KERNEL_BTF).map_err(|e| {
            format!("this kernel does not describe its own types ({KERNEL_BTF}: {e})")
        })?;
        let types = KernelTypes::parse(data).ok_or("the kernel's type data is not readable")?;
        let mut offsets = Vec::new();
        for (global, name, field) in OFFSETS {
            let offset = types
                .offset(name, field)
                .ok_or_else(|| format!("this kernel has no field {name}.{field}"))?;
            offsets.push((global, offset));
        }
        let mut loader = EbpfLoader::new();
        for (global, offset) in &offsets {
            loader.override_global(global, offset, true);
        }
        let mut programs = loader.load(PROGRAM)?;
        let kernel = Btf::from_sys_fs()?;
        for (name, tracepoint) in TRACEPOINTS {
            program(&mut programs, name)?.load(tracepoint, &kernel)?;
        }
        for (name, _) in TRACEPOINTS {
            program(&mut programs, name)?.attach()?;
        }
        let mut map = |name| programs.take_map(name).ok_or("a map is missing");
        Ok(Self {
            tracked: map("TRACKED")?.try_into()?,
            stats: map("STATS")?.try_into()?,
            events: map("EVENTS")?.try_into()?,
            programs: Some(programs),
        })
    }

    /// Records this process and everything it starts from now on.
    pub fn track(&mut self, pid: u32) -> Result<()> {
        Ok(self.tracked.insert(&pid, &1, 0)?)
    }

    /// Becomes readable when there are events.
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.events.as_fd()
    }

    /// Passes on all events that are there now.
    pub fn drain(&mut self, mut each: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        while let Some(event) = self.events.next() {
            each(&event)?;
        }
        Ok(())
    }

    /// Ends recording. [`Self::drain`] then returns what is left.
    pub fn stop(&mut self) {
        self.programs = None;
    }

    pub fn lost(&self) -> Result<Lost> {
        let total = |stat| -> Result<u64> { Ok(self.stats.get(&stat, 0)?.iter().sum()) };
        Ok(Lost {
            events: total(STAT_LOST_EVENTS)?,
            processes: total(STAT_LOST_PROCESSES)?,
        })
    }
}

fn program<'a>(programs: &'a mut Ebpf, name: &str) -> Result<&'a mut BtfTracePoint> {
    let program = programs.program_mut(name).ok_or("a program is missing")?;
    Ok(program.try_into()?)
}
