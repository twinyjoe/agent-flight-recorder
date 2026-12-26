# Code standards

**[A]** All of this is proposed; the brief sets only the stack. Rules here should be enforced by tools where possible.

## Toolchain

- Stable Rust, latest edition, pinned in `rust-toolchain.toml`. The eBPF crate also needs nightly with `rust-src`, and `bpf-linker` ([Aya template](https://github.com/aya-rs/aya-template)).
- `Cargo.lock` is committed.
- Versions current on crates.io on 2026-12-26: `aya` 0.16.0, `aya-ebpf` 0.3.0, `landlock` 0.4.8, `ratatui` 0.30.2, `clap` 4.6.10, `nix` 0.32.0. `aya` and `ratatui` are pre-1.0, so expect breaking changes on a minor version bump.

## Checks

Every change passes:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Rust

- Library crates return typed errors (`thiserror`); the binary adds context (`anyhow`).
- No `unwrap`, `expect` or `panic!` outside tests, except where a comment proves it cannot fail.
- `unsafe` only in the eBPF crates and in one module of system-call wrappers in `recorder-core`. Each block has a `// SAFETY:` comment.
- Paths, file names and arguments are bytes on Linux. Use `Path`, `OsStr` or `Vec<u8>`, never `String`. Convert only for display. In JSON, encode non-UTF-8 values explicitly rather than lossily.
- Threads, not an async runtime, until something needs one.
- A new dependency needs a reason in the change description. The privileged helper keeps the fewest possible.

## Rules for risky code

**Keep and discard** can destroy the user's work:

- No code writes to the project directory outside the keep module.
- Every write is preceded by a journal entry.
- Deleting is limited to paths inside the session directory, checked by directory handle rather than by string prefix.

**The privileged helper:**

- Treats all input as hostile, and does nothing except load its embedded programs and report events.
- Drops capabilities as soon as the programs are attached.
- Changes to it get a separate review.

## Tests

- **Unit:** reading the upper directory, conflict detection, event parsing, journal resume.
- **Integration:** run a scripted fake agent under `recorder run`, never real Claude. Compare the full project tree (content, mode, links) before and after.
- **Required keep/discard cases:** create, edit, delete, replace a directory, rename, permission change, symlink, a symlink pointing outside the project, empty directory, non-UTF-8 name, large file, conflict, and a kill at each journal step.
- **Privileged tests** (eBPF) are separate and skip with a visible message when capabilities are missing. CI runs them in a VM with a known kernel.
- A bug fix starts with a failing test.

## Data formats

`meta.json` and `events.jsonl` carry a format version. Readers ignore unknown fields and refuse unknown major versions with a clear message.

## Git

Small commits, one purpose each, imperative subject line. `main` always builds.

## Licences

| Code | Licence | Files |
|---|---|---|
| Everything except the kernel-side eBPF code | `MIT OR Apache-2.0` | `LICENSE-MIT`, `LICENSE-APACHE` |
| Kernel-side eBPF crates, now `spikes/exec/ebpf/` | `MIT OR GPL-2.0-only` | `LICENSE-MIT`, `LICENSE-GPL2` |

- Set `license` in every `Cargo.toml`. `GPL-2.0-only` is the current SPDX name for `GPL-2.0`.
- Every eBPF program declares `Dual MIT/GPL` in its `license` section. The kernel refuses some helpers to programs without a GPL-compatible licence.
- Code shared by both sides, such as `spikes/exec/src/event.rs`, is used by the eBPF program under MIT.
