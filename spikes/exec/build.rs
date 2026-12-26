//! Builds the kernel-side program with nightly Rust and `bpf-linker`.

use std::path::PathBuf;
use std::process::Command;
use std::{env, error::Error};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=ebpf/src");
    println!("cargo:rerun-if-changed=ebpf/Cargo.toml");
    println!("cargo:rerun-if-changed=ebpf/Cargo.lock");
    println!("cargo:rerun-if-changed=src/event.rs");

    let target_dir = PathBuf::from(env::var("OUT_DIR")?).join("ebpf");
    let arch = env::var("CARGO_CFG_TARGET_ARCH")?;
    let mut cargo = Command::new("rustup");
    cargo
        .args(["run", "nightly", "cargo", "build", "--release"])
        .args(["--target=bpfel-unknown-none", "-Zbuild-std=core"])
        .current_dir("ebpf")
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
        return Err("building the eBPF program failed".into());
    }
    let object = target_dir.join("bpfel-unknown-none/release/exec-spike-ebpf");
    println!("cargo:rustc-env=EBPF_OBJECT={}", object.display());
    Ok(())
}
