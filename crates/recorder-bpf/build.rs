//! Builds the kernel-side program with nightly Rust and `bpf-linker`.

use std::path::PathBuf;
use std::process::Command;
use std::{env, error::Error, fs};

const PROGRAM: &str = "../recorder-ebpf";
const TOOLCHAIN: &str = "../recorder-ebpf/rust-toolchain.toml";

fn main() -> Result<(), Box<dyn Error>> {
    for path in ["src", "Cargo.toml", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={PROGRAM}/{path}");
    }
    println!("cargo:rerun-if-changed={TOOLCHAIN}");
    println!("cargo:rerun-if-changed=../recorder-common/src");

    let toolchain = fs::read_to_string(TOOLCHAIN)?;
    let toolchain = toolchain
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .ok_or("no channel in rust-toolchain.toml")?;
    let target_dir = PathBuf::from(env::var("OUT_DIR")?).join("ebpf");
    let arch = env::var("CARGO_CFG_TARGET_ARCH")?;
    let mut cargo = Command::new("rustup");
    cargo
        .args(["run", toolchain, "cargo", "build", "--release", "--locked"])
        .args(["--target=bpfel-unknown-none", "-Zbuild-std=core"])
        .current_dir(PROGRAM)
        .env("CARGO_TARGET_DIR", &target_dir)
        .env(
            "CARGO_ENCODED_RUSTFLAGS",
            format!("--cfg=bpf_target_arch=\"{arch}\""),
        );
    // Set by the outer stable build, and wrong for this one.
    for name in [
        "RUSTC",
        "RUSTDOC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTUP_TOOLCHAIN",
    ] {
        cargo.env_remove(name);
    }
    if !cargo.status()?.success() {
        return Err(format!(
            "building the kernel-side program failed; it needs `bpf-linker` and Rust {toolchain}"
        )
        .into());
    }
    let object = target_dir.join("bpfel-unknown-none/release/recorder-ebpf");
    println!("cargo:rustc-env=EBPF_OBJECT={}", object.display());
    Ok(())
}
