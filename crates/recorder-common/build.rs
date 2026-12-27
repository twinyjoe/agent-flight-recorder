//! Computes the build ID: a hash of all sources that end up in the helper, so
//! that `recorder` can tell when the installed one is out of date.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

const SOURCES: [&str; 10] = [
    "build.rs",
    "src",
    "../recorder-bpf/build.rs",
    "../recorder-bpf/Cargo.toml",
    "../recorder-bpf/src",
    "../recorder-ebpf/Cargo.lock",
    "../recorder-ebpf/Cargo.toml",
    "../recorder-ebpf/rust-toolchain.toml",
    "../recorder-ebpf/src",
    "Cargo.toml",
];

fn main() -> Result<(), Box<dyn Error>> {
    let mut files = Vec::new();
    for source in SOURCES {
        println!("cargo:rerun-if-changed={source}");
        collect(Path::new(source), &mut files)?;
    }
    files.sort();
    // FNV-1a. It only has to notice changes, not resist an attacker.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for file in files {
        for byte in fs::read(&file)? {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=RECORDER_BUILD_ID={hash:016x}");
    Ok(())
}

fn collect(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            collect(&entry?.path(), files)?;
        }
    } else {
        files.push(path.to_owned());
    }
    Ok(())
}
