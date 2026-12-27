# M2 plan: command log

Status: **approved by Joe on 2026-12-27**, including the five decisions at the end. Delete this file when M2 is done; lasting facts move to `architecture.md`.

## Result

`recorder run claude` also records every program that the agent and its descendants execute: arguments, working directory, time and exit status. The log is `events.jsonl` in the session directory and stays there after keep or discard. If anything is missing from it, `recorder` says so.

Not in M2: the full-screen commands view and command durations next to file changes (M3), Landlock (M4), network (M5).

## Checked before planning

The M0 spike settled the eBPF side. These points were still open. Tested on 2026-12-27 on Joe's machine, kernel 6.8, without privileges:

| Question | Result | Effect on the plan |
|---|---|---|
| How does the helper learn the agent's PID? | Rust's `spawn` returns only after `exec`, so `recorder` cannot pass the PID on in time. The waiting child can ask by itself over a Unix socket: the kernel adds its PID, also from inside the new user and mount namespace | The helper trusts no number from the caller |
| Can the agent use that socket later? | No, it closes at `exec` | The agent cannot talk to the helper |
| Is the socket fast enough for the events? | 100,000 messages of 3,000 bytes in 0.3 s (debug build) | One socket for the handshake and the events |
| Where do the 1.1 s of the spike go? | Reading kernel types takes about 0.25 s in a debug build and 0.06 s in a release build. The rest could not be measured without the capabilities | Measured in step 1 |
| Which kernel does CI have? | 7.0.0-azure | CI tests a second, newer kernel. 6.8 is tested on Joe's machine |

Found by reading the spike and the M1 code:

- **`recorder` would wait forever.** It waits until it has no child processes left, and the helper is one. Ctrl-C would also stop the helper. Both must leave it out.
- **Some parents would be unknown.** A subshell such as `(npm test)` is a new process without an `exec`, and a detached process gets a new parent. Without fork events, their commands cannot be placed in the tree.
- **A program path over 511 bytes is cut without a flag.** It needs one, as arguments and working directory have.

## How it works

1. `recorder` starts `/usr/local/libexec/recorder-bpf` with one end of a socket, in a process group of its own, so that Ctrl-C and Ctrl-Z do not reach it.
2. The helper loads and attaches its programs, drops all capabilities, and reports its build ID. A helper built from other sources is refused, with the install commands.
3. The child enters the overlay and asks to be recorded. The helper adds the PID that the kernel states, if it has the same user, and answers. Only then does the child `exec` the agent. The helper accepts one such request, and no arguments, paths or programs.
4. The helper passes events on. A thread in `recorder` writes them to `events.jsonl`.
5. When the process tree has ended, `recorder` closes its side for writing. The helper detaches, sends what is left and the lost counts, and exits.

The kernel reports a process's exit before its parent can notice it, so nothing is still on its way in step 5.

### When something goes wrong

| Case | What happens |
|---|---|
| Helper missing, outdated, without capabilities, or refused by the kernel | `recorder run` stops before the agent starts, with the reason and the fix |
| Helper dies during a session | The agent continues. `recorder` says afterwards that the command log is incomplete |
| `recorder` is killed | The helper exits. The log has no end line, so it is reported as incomplete. File changes are safe, as in M1 |
| Events or whole processes could not be recorded | Counted, stored and shown |
| The disk is full | The agent continues, and the log is reported as incomplete |

### Log format

One JSON object per line. `time` is in nanoseconds since the first line, which holds the clock time.

```json
{"type":"start","format_version":1,"at":{"seconds":1798358400,"nanoseconds":0}}
{"type":"fork","time":81200000,"pid":4210,"parent":4200}
{"type":"exec","time":81900000,"pid":4210,"parent":4200,"file":"/usr/bin/npm","args":["npm","test"],"cwd":"/home/joe/code/shop"}
{"type":"exit","time":95100000,"pid":4210,"code":1}
{"type":"end","lost_events":0,"lost_processes":0}
```

- `exit` has `code` or `signal`. Values that were cut have a flag, for example `"args_cut":true`. Text that is not UTF-8 is stored as in `meta.json`.
- A process that executes several programs in a row, as with `exec` in a shell, has several `exec` lines and one `exit`. The exit status belongs to the last one.
- `meta.json` says whether commands were recorded. M1 sessions, which lack that field, show "not recorded".

## Steps

One commit or more per step. I stop for Joe's reply after each one.

1. **Helper.** `recorder-common`, `recorder-ebpf` and `recorder-bpf`, from the spike, with fork events and the missing flag. The handshake. CI builds it. Then Joe installs it, and I measure where the start-up time goes.
2. **Connect it to `recorder run`.** Start, handshake, waiting for the tree without the helper, `--no-commands`, and the error messages.
3. **The log.** Writing and reading `events.jsonl`, the lost counts, and the cases in the table above.
4. **Show it.** One line after a run and in `recorder review`, and the new `recorder commands`.
5. **Load test and a real session.** The spike's flood and parallel build through `recorder`, then Joe runs Claude Code on a temporary project.

The helper needs a new `sudo` install whenever its own code changes, so step 1 finishes as much of it as possible.

## Tests

- **Without privileges:** event parsing, log reading with a cut last line, exit status, tree building, and every error case, using a fake helper. Existing tests run with `--no-commands`.
- **With the installed helper:** the cases of `spikes/exec/check.py`, plus subshells, `exec` in a shell, `exec` from a second thread, long program paths, Ctrl-C, Ctrl-Z, and killing the helper and `recorder`. They compare against a list of commands that is known in advance.
- These tests skip with a visible message when the helper is missing or outdated. In CI, a skip is a failure.
- CI installs the helper with `sudo` on its temporary machine only.

## Decisions for Joe

1. **Dependencies:** `aya` 0.16.0 for the helper and `aya-ebpf` 0.3.0 for the kernel side, both used in the spike. `aya` brings about 20 further packages into the one program with extra privileges. The alternative is our own loader, which is far more risky code. I recommend `aya`. `nix` also gets its socket features.
2. **Fork events in the log.** About a third more lines, but every command can be placed under its parent. I recommend them.
3. **`recorder commands [id]`,** a new command that prints the commands as an indented plain-text list. Without it, M2 only shows a count, and the log has to be read as JSON until M3. I recommend it.
4. **`--no-commands`.** Without the helper, `recorder run` stops, unless this option is given. This is an **[A]** item in `architecture.md`.
5. **A fixed nightly Rust.** The kernel side is built with whatever nightly is installed, so an update can break it. I recommend pinning `nightly-2026-12-25`, the version in use, and `bpf-linker` 0.13.0 with a checksum in CI. Joe's machine needs that dated toolchain installed once. Building the whole workspace then needs both tools.

## Risks

- **The helper is the first code with extra privileges.** It takes no arguments and one kind of request, and it drops its capabilities before the agent starts. Any user of the machine can run it, but only to record their own processes and what those start. That includes programs that switch to root, whose working directory is normally hidden. It gets its own review before Joe installs it.
- **Newer kernels** can move or rename the fields that the programs read. The helper then stops and names the field. CI on 7.0 shows this early.
- **Secrets in arguments** end up in the log, which outlives a discard. The file is readable only by the user. How long sessions are kept is still an open question.
- **Not a security boundary.** The agent runs as the same user, so it could stop the helper or edit the log. A stopped helper is reported, an edited log is not.
