# Agent Flight Recorder

[![CI](https://github.com/twinyjoe/agent-flight-recorder/actions/workflows/ci.yml/badge.svg)](https://github.com/twinyjoe/agent-flight-recorder/actions/workflows/ci.yml)
[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-blue.svg)](#license)

**See everything an AI coding agent did, then keep or discard its file changes.**

A coding agent runs with your permissions. Afterwards it is hard to say exactly what it ran and what it touched, and `git restore` does not bring back untracked or ignored files. Agent Flight Recorder is a Linux command-line tool that solves both:

```sh
recorder run claude
```

The agent works as usual, but your real files stay unchanged. When it exits, you review its changes and its commands, and decide.

![The review screen, with the changed files on the left and the diff of the selected file on the right](docs/files.svg)

![The question before the changes are kept, with the buttons Cancel and Keep all](docs/keep.svg)

![The commands view, with the time, result and duration of each command and the programs it started](docs/commands.svg)

<sub>Screens from a scripted demo session.</sub>

## Features

- **Your project stays untouched until you decide.** Changes are captured in a separate layer, including untracked and ignored files.
- **Every program is logged,** not only the agent's own commands: arguments, folder, time, duration and exit status. If anything could not be recorded, the log says so.
- **Diffs read like in an editor.** Code is coloured for more than 200 languages and formats, and the changed words in a line stand out. Everything works with the keyboard and the mouse.
- **Your own edits are safe.** If you changed the same file during the session, keep stops and names the conflict instead of overwriting your version.
- **Crashes do not lose work.** Captured changes can still be reviewed after a crash, and an interrupted keep can be finished.
- **The agent gets no extra rights.** Only a small separate helper has special permissions. It drops them before the agent starts, and no service runs in the background.
- **Everything stays on your computer.** No account, server or telemetry.

## Status

Version 0.1.0 is an early release. File capture, the command log and the review screen work. It is tested with Claude Code; `recorder run <command>` accepts other commands, but other agents are untested.

## Requirements

- Linux on x86-64 with kernel 6.8 or later, built with BTF (`/sys/kernel/btf/vmlinux` exists)
- Permission to create user namespaces without root. This command must succeed:

  ```sh
  unshare -Urm true
  ```

> [!IMPORTANT]
> **Ubuntu 24.04 and later** block this by default through AppArmor. Agent Flight Recorder does not include an AppArmor profile yet, so it does not work there out of the box. It stops with an explanation, before the agent starts.

It does not record commands inside a container.

## Installation

There are no prebuilt packages yet. To build from source you need Git, a C linker such as GCC, and [rustup](https://rustup.rs).

**1. Get the source and the Rust toolchains.** The part that runs in the kernel needs a nightly version, which is pinned in its folder.

```sh
git clone https://github.com/twinyjoe/agent-flight-recorder.git
cd agent-flight-recorder
rustup toolchain install
(cd crates/recorder-ebpf && rustup toolchain install)
```

**2. Install [`bpf-linker`](https://github.com/aya-rs/bpf-linker) 0.13.0.**

```sh
curl -sSfLo /tmp/bpf-linker.tar.zst https://github.com/aya-rs/bpf-linker/releases/download/v0.13.0/bpf-linker-x86_64-unknown-linux-musl.tar.zst
echo "0e9b2b30f68898177f1cb6f0ecbfa909a82479473a49a0ef66529fd088e3e410  /tmp/bpf-linker.tar.zst" | sha256sum --check &&
  tar -xf /tmp/bpf-linker.tar.zst -C ~/.cargo/bin bpf-linker
```

**3. Build, and install the `recorder` command.**

```sh
cargo build --release --locked
cargo install --path crates/recorder --locked
```

**4. Install the helper that records commands.** This is the only step that needs `sudo`. Repeat it when an update changes the helper; `recorder` tells you when.

```sh
sudo install -D -o root -g root -m 0755 target/release/recorder-bpf /usr/local/libexec/recorder-bpf
sudo setcap cap_bpf,cap_perfmon+ep /usr/local/libexec/recorder-bpf
```

Without the helper, `recorder run --no-commands` still captures file changes.

## Usage

Start the agent through `recorder` in your project folder:

```sh
cd ~/code/shop
recorder run claude
```

When it exits, the review screen opens. Click files, commands, tabs and buttons, scroll with the wheel, or use the keys:

| Key | Action |
|---|---|
| Arrows | Move or scroll |
| Tab | Switch between files and commands |
| Enter | Open a file or command |
| `/` | Filter the list |
| Esc | Go back, or clear the filter |
| `n`, `p` | Next or previous file or command, while one is open |
| `k` | Keep all changes, after one more Enter |
| `d` | Discard all changes, after you type `discard` |
| `q` | Decide later |
| `?` | Show all keys |

To select text with the mouse, hold Shift in most terminals. On a light background, set `RECORDER_THEME=light` if the text is too pale. `NO_COLOR=1` turns the colours off.

The other commands work at any time:

| Command | What it does |
|---|---|
| `recorder list` | List sessions and their state |
| `recorder review [ID]` | Review a session, and keep or discard it |
| `recorder commands [ID]` | List the commands of a session |
| `recorder commands --all [ID]` | Also list what Claude Code ran for itself |

## Limits

**This is a recorder with an undo step, not a sandbox.** It does not protect you from a hostile program.

- **Only the project folder can be undone.** Files elsewhere change at once. A `git push`, a database write or an API call cannot be undone either.
- **Work done by processes outside the session is not recorded,** for example by the Docker daemon.
- **Network connections are not recorded yet.**
- **You keep or discard a whole session,** not single files.
- **Your editor shows the old files until you keep the changes.**
- **`sudo` does not get root rights** inside a session.
- **Renaming an existing folder directly fails,** for example with `git mv <folder>`. Plain `mv` works.
- **Git data outside the project folder is not captured.** In worktrees, submodules and subfolders of a repository, commits happen at once. `recorder` warns you about this.

Logs are kept after you decide, in `~/.local/state/recorder/`, readable only by you. Command arguments can contain passwords or tokens, so look through a log before you share it.

## How it works

```text
recorder run claude
  │
  ├─ overlayfs   covers the project folder, for the agent only
  │              reads come from your files, changes go to a separate layer
  │
  ├─ eBPF        records each program that the agent and its children start
  │
  └─ review      keep:    apply the changes to your project
                 discard: delete the layer
```

- **File changes:** the agent runs in its own mount namespace, with an [overlay filesystem](https://docs.kernel.org/filesystems/overlayfs.html) over the project folder. This needs no root rights.
- **Commands:** a small helper, built with [Aya](https://aya-rs.dev), loads programs into the kernel that follow the agent's process tree.
- **Keep:** every step is written to a journal first, so an interrupted keep can be finished or undone.

[`context/architecture.md`](context/architecture.md) has the full design, the reasons behind it and the test results.

| Crate | Purpose |
|---|---|
| `recorder` | The command line and the review screen |
| `recorder-core` | Sessions, file capture, keep and discard |
| `recorder-bpf` | The helper with special permissions |
| `recorder-ebpf` | The programs that run in the kernel |
| `recorder-common` | Formats that the others share |

## Roadmap

- Block writes outside the project, with Landlock
- Record network connections for each process
- Ideas: keep single files, support other agents, undo a keep

## Contributing

Bug reports and ideas are welcome in the [issues](https://github.com/twinyjoe/agent-flight-recorder/issues). Please include your distribution and the output of `uname -r`.

Run these checks before you open a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
RECORDER_REQUIRE_HELPER=1 cargo test --workspace --locked
```

The last one needs the installed helper. [`context/code-standards.md`](context/code-standards.md) describes the conventions.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at your option. The exception is `crates/recorder-ebpf`, which runs in the kernel: it is under MIT or [GPL-2.0-only](LICENSE-GPL2).

Unless you state otherwise, any contribution you submit is licensed in the same way, without additional terms.
