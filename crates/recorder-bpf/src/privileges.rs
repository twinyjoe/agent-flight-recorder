//! The capabilities of this process.
#![allow(unsafe_code)]

use std::{fs, io};

use nix::libc;

const CAP_PERFMON: u64 = 1 << 38;
const CAP_BPF: u64 = 1 << 39;

/// Whether this process has the capabilities that it needs.
pub fn check() -> Result<bool, String> {
    let status = fs::read_to_string("/proc/self/status").map_err(|e| format!("/proc: {e}"))?;
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        u64::from_str_radix(line.trim(), 16).ok()
    };
    let wanted = CAP_BPF | CAP_PERFMON;
    if field("CapEff:").is_some_and(|set| set & wanted == wanted) {
        Ok(true)
    } else if field("NoNewPrivs:") == Some(1) {
        // Installing it again would not help.
        Err("this terminal does not let programs gain privileges (no_new_privs)".into())
    } else {
        Ok(false)
    }
}

/// Gives up all capabilities, for good.
pub fn drop_all() -> io::Result<()> {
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
