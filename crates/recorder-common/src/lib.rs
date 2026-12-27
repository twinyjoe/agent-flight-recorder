//! Formats shared by `recorder`, its helper and the kernel-side program.
#![cfg_attr(target_arch = "bpf", no_std)]

pub mod kernel;
#[cfg(not(target_arch = "bpf"))]
pub mod message;
