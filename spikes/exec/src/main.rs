//! Throwaway M0 spike: record every command that one process tree executes.
//!
//! Usage: exec-spike [--ring-bytes N] <log> <command> [args...]
//!
//! Needs `cap_bpf,cap_perfmon` as file capabilities. It gives them up before the
//! command starts. The log has one line per event, with tab-separated fields:
//!
//! exec <ns> <pid> <parent> <flags> <cwd> <file> <args total bytes> <arg>...
//! exit <ns> <pid> <parent> <wait status>

mod btf;
// Some constants are used only by the kernel-side program.
#[allow(dead_code)]
mod event;

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::ffi::{CString, OsString};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::mem::offset_of;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStringExt;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use aya::maps::{HashMap, PerCpuArray, RingBuf};
use aya::programs::BtfTracePoint;
use aya::{Btf, Ebpf, EbpfLoader, include_bytes_aligned};
use nix::errno::Errno;
use nix::libc;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, execvp, fork, pipe, read, write};

use event::*;

static PROGRAM: &[u8] = include_bytes_aligned!(env!("EBPF_OBJECT"));

const TRACEPOINTS: [(&str, &str); 3] = [
    ("on_fork", "sched_process_fork"),
    ("on_exec", "sched_process_exec"),
    ("on_exit", "sched_process_exit"),
];

/// Global in the kernel-side program, kernel struct, field.
const OFFSETS: [(&str, &str, &str); 20] = [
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

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprint!("exec-spike: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprint!(": {cause}");
                source = cause.source();
            }
            eprintln!();
            ExitCode::from(125)
        }
    }
}

fn run() -> Result<u8> {
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut ring_bytes = 16 * 1024 * 1024;
    if args.len() > 2 && args[0] == "--ring-bytes" {
        ring_bytes = args[1].to_str().ok_or("bad ring size")?.parse()?;
        args.drain(..2);
    }
    if args.len() < 2 {
        return Err("usage: exec-spike [--ring-bytes N] <log> <command> [args...]".into());
    }
    let command = args
        .split_off(1)
        .into_iter()
        .map(|arg| CString::new(arg.into_vec()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let log = File::create(&args[0]).map_err(|e| format!("create log: {e}"))?;

    eprintln!("exec-spike: capabilities at start: {}", capabilities()?);
    let mut ebpf = load(ring_bytes)?;
    drop_capabilities()?;
    eprintln!(
        "exec-spike: attached; capabilities now: {}",
        capabilities()?
    );

    let mut tracked: HashMap<_, u32, u8> =
        HashMap::try_from(ebpf.take_map("TRACKED").ok_or("no TRACKED map")?)?;
    let stats: PerCpuArray<_, u64> =
        PerCpuArray::try_from(ebpf.take_map("STATS").ok_or("no STATS map")?)?;
    let ring = RingBuf::try_from(ebpf.take_map("EVENTS").ok_or("no EVENTS map")?)?;

    // Ctrl-C belongs to the command. This process must outlive it.
    for sig in [Signal::SIGINT, Signal::SIGQUIT] {
        // SAFETY: SIG_IGN installs no handler function.
        unsafe { signal(sig, SigHandler::SigIgn) }?;
    }

    // The child waits on the pipe until it is being tracked.
    let (go_read, go_write) = pipe()?;
    // SAFETY: this process has one thread.
    let child = match unsafe { fork() }? {
        ForkResult::Parent { child } => child,
        ForkResult::Child => {
            drop(go_write);
            let error = start_command(&go_read, &command);
            eprintln!("exec-spike: start command: {error}");
            // SAFETY: ends the forked child without running the parent's cleanup.
            unsafe { libc::_exit(127) }
        }
    };
    drop(go_read);
    tracked.insert(&u32::try_from(child.as_raw())?, &1, 0)?;
    write(&go_write, b"g")?;
    drop(go_write);

    let mut recorder = Recorder {
        ring,
        log: BufWriter::new(log),
        received: BTreeMap::new(),
    };
    let status = recorder.follow(child, &tracked)?;
    recorder.log.flush()?;
    report(&recorder.received, &stats, tracked.keys().count())?;

    Ok(match status {
        WaitStatus::Exited(_, code) => u8::try_from(code)?,
        WaitStatus::Signaled(_, sig, _) => 128 + u8::try_from(sig as i32)?,
        other => return Err(format!("unexpected wait status {other:?}").into()),
    })
}

fn load(ring_bytes: u32) -> Result<Ebpf> {
    let data = fs::read(btf::KERNEL_BTF).map_err(|e| format!("{}: {e}", btf::KERNEL_BTF))?;
    let types = btf::KernelTypes::parse(data).ok_or("cannot parse the kernel's BTF")?;
    let mut offsets = Vec::new();
    for (global, name, field) in OFFSETS {
        let offset = types
            .offset(name, field)
            .ok_or_else(|| format!("this kernel has no field {name}.{field}"))?;
        offsets.push((global, offset));
    }

    let mut loader = EbpfLoader::new();
    loader.map_max_entries("EVENTS", ring_bytes);
    for (global, offset) in &offsets {
        loader.override_global(global, offset, true);
    }
    let mut ebpf = loader.load(PROGRAM)?;
    let kernel = Btf::from_sys_fs()?;
    for (name, tracepoint) in TRACEPOINTS {
        let program: &mut BtfTracePoint = ebpf
            .program_mut(name)
            .ok_or("program missing")?
            .try_into()?;
        program.load(tracepoint, &kernel)?;
    }
    for (name, _) in TRACEPOINTS {
        let program: &mut BtfTracePoint = ebpf
            .program_mut(name)
            .ok_or("program missing")?
            .try_into()?;
        program.attach()?;
    }
    Ok(ebpf)
}

/// Runs in the child. Returns only if something failed.
fn start_command(go: impl AsFd, command: &[CString]) -> Errno {
    for sig in [Signal::SIGINT, Signal::SIGQUIT] {
        // SAFETY: SIG_DFL installs no handler function.
        if let Err(error) = unsafe { signal(sig, SigHandler::SigDfl) } {
            return error;
        }
    }
    match read(go, &mut [0]) {
        Ok(1) => match execvp(&command[0], command) {
            Ok(never) => match never {},
            Err(error) => error,
        },
        Ok(_) => Errno::EPIPE,
        Err(error) => error,
    }
}

struct Recorder<R: std::borrow::Borrow<aya::maps::MapData>> {
    ring: RingBuf<R>,
    log: BufWriter<File>,
    /// Number of events received, by kind.
    received: BTreeMap<u32, u64>,
}

impl<R: std::borrow::Borrow<aya::maps::MapData>> Recorder<R> {
    /// Records until the whole tree has ended, or for three seconds after the
    /// command itself has ended.
    fn follow(
        &mut self,
        child: Pid,
        tracked: &HashMap<aya::maps::MapData, u32, u8>,
    ) -> Result<WaitStatus> {
        let mut ended: Option<(WaitStatus, Instant)> = None;
        loop {
            let mut ready = [PollFd::new(self.ring.as_fd(), PollFlags::POLLIN)];
            match poll(&mut ready, PollTimeout::from(50u8)) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error.into()),
            }
            self.drain()?;
            if ended.is_none() {
                match waitpid(child, Some(WaitPidFlag::WNOHANG))? {
                    WaitStatus::StillAlive => {}
                    status => ended = Some((status, Instant::now())),
                }
            }
            if let Some((status, at)) = ended {
                let all_gone = tracked.keys().next().is_none();
                if all_gone || at.elapsed() > Duration::from_secs(3) {
                    self.drain()?;
                    return Ok(status);
                }
            }
        }
    }

    fn drain(&mut self) -> Result<()> {
        while let Some(item) = self.ring.next() {
            let kind = write_event(&mut self.log, &item)?;
            *self.received.entry(kind).or_default() += 1;
        }
        Ok(())
    }
}

fn write_event(log: &mut impl Write, data: &[u8]) -> Result<u32> {
    let word = |at: usize| -> Result<u32> {
        let bytes = data.get(at..at + 4).ok_or("short event")?;
        Ok(u32::from_ne_bytes(bytes.try_into()?))
    };
    let time = data.get(..8).ok_or("short event")?;
    let time = u64::from_ne_bytes(time.try_into()?);
    let kind = word(offset_of!(Event, kind))?;
    let pid = word(offset_of!(Event, pid))?;
    let parent = word(offset_of!(Event, parent_pid))?;
    match kind {
        KIND_EXIT => {
            let status = word(offset_of!(Event, status))?;
            writeln!(log, "exit\t{time}\t{pid}\t{parent}\t{status}")?;
        }
        KIND_EXEC => {
            let section = |at: usize, len: usize| data.get(at..at + len).ok_or("short event");
            let file = section(offset_of!(Event, file), FILE_MAX)?;
            let file = file.split(|b| *b == 0).next().unwrap_or_default();
            let cwd_len = word(offset_of!(Event, cwd_len))? as usize;
            let cwd = cwd_path(section(offset_of!(Event, cwd), cwd_len)?);
            let args_len = word(offset_of!(Event, args_len))? as usize;
            let args = section(offset_of!(Event, args), args_len)?;
            let flags = word(offset_of!(Event, flags))?;
            let total = word(offset_of!(Event, args_total))?;
            let (cwd, file) = (cwd.escape_ascii(), file.escape_ascii());
            write!(
                log,
                "exec\t{time}\t{pid}\t{parent}\t{flags}\t{cwd}\t{file}\t{total}"
            )?;
            if !args.is_empty() {
                let args = args.strip_suffix(b"\0").unwrap_or(args);
                for arg in args.split(|b| *b == 0) {
                    write!(log, "\t{}", arg.escape_ascii())?;
                }
            }
            writeln!(log)?;
        }
        other => return Err(format!("unknown event kind {other}").into()),
    }
    Ok(kind)
}

/// Turns components stored innermost first into a path.
fn cwd_path(components: &[u8]) -> Vec<u8> {
    let mut names: Vec<&[u8]> = components
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.reverse();
    [b"/", names.join(&b'/').as_slice()].concat()
}

fn report(
    received: &BTreeMap<u32, u64>,
    stats: &PerCpuArray<aya::maps::MapData, u64>,
    still_running: usize,
) -> Result<()> {
    let total = |stat| -> Result<u64> { Ok(stats.get(&stat, 0)?.iter().sum()) };
    let got = |kind| received.get(&kind).copied().unwrap_or(0);
    eprintln!(
        "exec-spike: kernel saw forks={} execs={} exits={}; received execs={} exits={}; \
         lost events={} lost children={}; still running={still_running}",
        total(STAT_FORKS)?,
        total(STAT_EXECS)?,
        total(STAT_EXITS)?,
        got(KIND_EXEC),
        got(KIND_EXIT),
        total(STAT_LOST_EVENTS)?,
        total(STAT_LOST_CHILDREN)?,
    );
    Ok(())
}

/// Permitted and effective capability sets, as the kernel prints them.
fn capabilities() -> io::Result<String> {
    let status = fs::read_to_string("/proc/self/status")?;
    let sets: Vec<String> = status
        .lines()
        .filter(|line| line.starts_with("CapPrm") || line.starts_with("CapEff"))
        .map(|line| line.replace('\t', " "))
        .collect();
    Ok(sets.join(", "))
}

fn drop_capabilities() -> io::Result<()> {
    const VERSION_3: u32 = 0x2008_0522;
    let header: [u32; 2] = [VERSION_3, 0];
    let empty = [0u32; 6];
    // SAFETY: version 3 takes a two-word header and two three-word sets.
    let result = unsafe { libc::syscall(libc::SYS_capset, header.as_ptr(), empty.as_ptr()) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_directory_components_become_a_path() {
        assert_eq!(cwd_path(b""), b"/");
        assert_eq!(cwd_path(b"shop\0code\0home\0"), b"/home/code/shop");
    }

    #[test]
    fn an_exec_event_is_written_with_every_argument() {
        let mut data = vec![0u8; offset_of!(Event, args)];
        let mut put = |at: usize, bytes: &[u8]| data[at..at + bytes.len()].copy_from_slice(bytes);
        let args = b"sh\0-c\0a\tb\0\0\xff\0";
        put(offset_of!(Event, kind), &KIND_EXEC.to_ne_bytes());
        put(offset_of!(Event, pid), &7u32.to_ne_bytes());
        put(offset_of!(Event, cwd_len), &4u32.to_ne_bytes());
        put(
            offset_of!(Event, args_len),
            &(args.len() as u32).to_ne_bytes(),
        );
        put(offset_of!(Event, file), b"/bin/sh\0");
        put(offset_of!(Event, cwd), b"tmp\0");
        data.extend_from_slice(args);
        let mut out = Vec::new();
        assert_eq!(write_event(&mut out, &data).unwrap(), KIND_EXEC);
        let expected = "exec\t0\t7\t0\t0\t/tmp\t/bin/sh\t0\tsh\t-c\ta\\tb\t\t\\xff\n";
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}
