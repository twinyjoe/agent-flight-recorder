# Progress tracker

Last updated: 2026-12-27

## Now

**Phase:** M0 is done: every spike works on Joe's machine. Joe builds locally with Claude Code on the Linux Lite machine. M1, file capture, M2, the command log, and M3, the review screen, are done too. That completes the MVP. Next: Joe chooses between the items under Later.

- [x] Check existing tools: [comparison](https://claude.ai/artifact/WUW94ai5mh3TxZhp5VF8ES)
- [x] Joe chose the direction: keep the original plan
- [x] Write the first version of the context files
- [x] Joe confirmed the four main assumptions
- [x] Create the local Git repository with these files in `context/`

## M0: spikes

Each one is small and throwaway. Its result goes into `architecture.md`.

- [x] Check Joe's machine: kernel, BTF, Landlock ABI, tools. Nightly Rust and `bpf-linker` were missing and are now installed
- [x] Unprivileged overlayfs captures changes and leaves the real directory alone (kernel 6.18, ext4, non-root)
- [x] The same overlay result on Joe's machine (kernel 6.8), from our own binary: `spikes/overlay/`
- [x] Real Claude Code works in the user namespace with the overlay over its project, on Joe's machine through the spike
- [x] An Aya helper with only `CAP_BPF` and `CAP_PERFMON` records exec with arguments and working directory
- [x] That helper loses no events during a large parallel build

## M1: file capture

- [x] Workspace, CI and session directory
- [x] `recorder run` with the overlay
- [x] Change list from the upper directory
- [x] Discard
- [x] Keep, with conflict check and journal
- [x] Recover a session after a crash
- [x] A real Claude Code session, discarded and kept, on a temporary project
- [x] The same with Claude Code's Edit and Write tools

## M2: command log

- [x] Helper binary, handshake and process tracking
- [x] Exec and exit events in `events.jsonl`, with a lost-event count
- [x] Install step for capabilities
- [x] `recorder commands`, and a line with the number of commands after a run
- [x] Load test: 20,000 short commands and a parallel build, nothing lost
- [x] A real Claude Code session with its commands recorded

## M3: review screen (completes the MVP)

- [x] Claude's own commands first, Claude Code's housekeeping only counted, `recorder commands --all`
- [x] Diffs: text, binary, large and unreadable files, links, line endings
- [x] Files view with diff
- [x] Commands view
- [x] Keep, discard and decide later
- [x] Every state listed in `ui-context.md`
- [x] A full real session meets "Done when" in `project-overview.md`

## Later

- [ ] M4: Landlock write limits
- [ ] M5: network recording
- [x] Improve the look and use of the review screen: blue style, coloured code, buttons and mouse
- [ ] Ideas for the review screen: files as a tree, more unchanged lines on request, old and new side by side, search inside a diff
- [ ] Ideas: keep per file, other agents, undo after keep

## Decisions

| Date | Decision | By |
|---|---|---|
| 2026-12-26 | Stack: Rust, overlayfs, eBPF with Aya, Landlock, ratatui | Joe |
| 2026-12-26 | MVP is `recorder run claude` with command and file logging, then keep or discard | Joe |
| 2026-12-26 | Network tracking comes after the MVP | Joe |
| 2026-12-26 | Keep the original plan with eBPF, despite the overlap with Wyrdline | Joe |
| 2026-12-26 | Only the project directory is captured; changes elsewhere cannot be discarded | Joe |
| 2026-12-26 | Keep or discard applies to the whole session, not per file | Joe |
| 2026-12-26 | Landlock comes after the MVP | Joe |
| 2026-12-26 | Command logging uses a helper installed with `sudo`, again after each helper update | Joe |
| 2026-12-26 | M1 plan approved: dependencies `nix`, `clap`, `thiserror`, `anyhow`, `serde`, `serde_json`; the narrower conflict rule; CI on GitHub | Joe |
| 2026-12-26 | Licence: `MIT OR Apache-2.0`; kernel-side eBPF code `MIT OR GPL-2.0`, declared as `Dual MIT/GPL` | Joe |
| 2026-12-26 | MVP accepts that direct renames of existing directories fail with `EXDEV` in the overlay, and tells users | Joe |
| 2026-12-27 | M2 plan approved: `aya` and `aya-ebpf`; fork events in the log; `recorder commands [id]`; `recorder run` stops without the helper unless `--no-commands` is given; nightly Rust pinned to `nightly-2026-12-25` | Joe |
| 2026-12-27 | The review screen follows the look of Docker Sandboxes, in blue. `syntect` and `two-face` colour the code. In the screen, keep needs a button or Enter instead of the typed word; `discard` is still typed | Joe |
| 2026-12-27 | M3 plan approved: `ratatui` with `crossterm`, and `similar`; Claude Code's housekeeping is folded, with `recorder commands --all`; the screen only decides, and the M1 code keeps or discards; `keep` and `discard` are still typed | Joe |

## Assumptions to confirm

Joe confirmed the four main ones on 2026-12-26; they are under Decisions. These smaller ones stand unless Joe changes them:

- Single user, local only, no telemetry.
- Only Claude Code is tested at first.
- Sessions are stored under `~/.local/state/recorder/` as JSON Lines.
- Extra commands `list` and `review`.
- Crate layout, code standards, AI workflow rules, keys and the typed discard confirmation.
- Kernel 6.8, Joe's version, is the oldest one supported.

## Open questions

- Final name?
- How long are finished sessions kept?
- In M4, how should Claude Code's own Bash sandbox and `~/.claude.json` be handled under Landlock?

## Log

- 2026-12-27: Corrected the pictures in `docs/` by editing them, not from a new demo session: the session length now fits the times of the commands, all three show the same session, and the commands view has the same window size as the others.
- 2026-12-27: New look for the review screen, from pictures that Joe chose: coloured code, changed words within a line, tabs, buttons, boxes, scroll bars, the mouse, `n` and `p`, and a list of the keys. Tried in `tmux` with 16, 256 and all colours, on dark and light, and without colours; Joe has not tried it yet. The pictures in `docs/` are new, again from a scripted demo session.
- 2026-12-27: README for GitHub, with two pictures in `docs/` drawn from the real screen in a scripted demo session. The install steps were tried in a temporary folder, except the two `sudo` commands, which CI runs. Update the pictures when the review screen changes.
- 2026-12-27: M3 is done, and with it the MVP. Joe ran a real Claude Code session on a temporary Git project, kept it and was satisfied. No events were lost, the log has both of Claude's commands as in Claude Code's own transcript, and the project has the expected edit, new files, deletion and executable script. Discard, crashes, links and "unchanged until keep" were not part of this session; tests cover them, and M1 had a real session that was discarded. The M3 plan was deleted, as planned; `architecture.md` and `ui-context.md` have the lasting facts.
- 2026-12-27: M3 step 4: the commands view, with everything about a command when it is opened, and the filter. The filter also searches what is folded, so that nothing can hide there.
- 2026-12-27: Fixed two causes of tests that sometimes failed on a busy machine. Opening a session could report it as in use while something only looked at it, which could also happen to users. And some tests ended the recorder or its helper before the expected command was in the log.
- 2026-12-27: M3 step 3: the review screen, in `recorder` itself instead of a crate of its own, as in the M3 plan. New keys: Left and Right for long lines, Page Up, Page Down, Home and End. The tests run it in a simulated terminal and found that `crossterm` can lose track of a key when the window changes its size; `architecture.md` has the details.
- 2026-12-27: M3 step 2: diffs, with `similar` 3.3.0. More invisible characters are now shown as codes everywhere, such as the soft hyphen and the "tag" characters that can hide a message.
- 2026-12-27: M3 step 1: Claude's commands are recognised and shown without Claude Code's script around them. The real M2 session is now 25 rows instead of 104.
- 2026-12-27: M3 plan written, after testing `ratatui`, two diff libraries and the recognition of Claude's own commands.
- 2026-12-27: M2 is done. Joe ran a real Claude Code session through `recorder` on a temporary Git project, kept it and reported that nothing looked wrong. The log matched Claude Code's own transcript, and only the expected files changed. The M2 plan was deleted, as planned; `architecture.md` has the lasting facts.
- 2026-12-27: M2 step 5, first half: the load test lost nothing.
- 2026-12-27: M2 step 4: `recorder commands [id]`, and the number of commands after a run and in `recorder review`.
- 2026-12-27: M2 step 3: the command log in `events.jsonl`. It stays after keep or discard, and says so when something is missing.
- 2026-12-27: M2 step 2: `recorder run` starts the helper, waits for the agent's processes without it, explains how to install it, and has `--no-commands`. Tested with the installed helper: Ctrl-C, Ctrl-Z, a killed helper and a killed recorder.
- 2026-12-27: M2 step 1, the helper: `recorder-common`, `recorder-ebpf`, `recorder-bpf` and its client in `recorder-core`. Its tests pass with Ubuntu's kernel 6.8.0-146 in a temporary virtual machine, and on Joe's machine, where Joe installed it.
- 2026-12-27: M2 plan written after testing the handshake between the agent's process and the helper on kernel 6.8, and approved by Joe.
- 2026-12-26: M1 is done. In a third real session, with its shell blocked, Claude Code used its Edit and Write tools, and Joe kept the result. Every file matched the expected content and mode exactly. Joe reported that Ctrl-Z with `fg` worked and that nothing looked wrong on screen in any of the three sessions. The M1 plan was deleted, as planned; `architecture.md` has the lasting facts.
- 2026-12-26: Joe ran two real Claude Code 2.1.358 sessions through `recorder` on a temporary Git project and discarded one and kept the other. The kept repository was intact, with every requested change, and nothing from the discarded session. They overlapped, so a file-by-file comparison with Claude's view was not possible. Claude used only shell commands, so its Edit and Write tools are still untested. Following from that, keep now refuses while another session uses the same files, and `recorder run` warns.
- 2026-12-26: M1 step 6, first half: crash tests for whole sessions. They led to three changes: captured files are flushed before a session is pending, a restart during a session is pointed out, and a session that filled the disk can be discarded. The real session is still to do.
- 2026-12-26: M1 step 5 done: keep. Changed from the plan: a keep that fails puts everything back, and a changed folder mode asks instead of blocking. Joe approved skipping pipes and sockets, and refusing when something cannot be read. Also fixed the change list, which missed deletions in recreated folders.
- 2026-12-26: M1 step 4 done: discard, closing of empty sessions, and cleanup after an interrupted recorder. Joe approved closing empty sessions.
- 2026-12-26: M1 step 3 done: the change list, `recorder review`, and one row for each Git-ignored folder.
- 2026-12-26: M1 step 2 done: `recorder run` captures changes and leaves the session pending. Tests found and fixed two bugs: a half-created session looked damaged to others, and `recorder` suspended itself twice after Ctrl-Z.
- 2026-12-26: M1 step 1 done: workspace, session storage, `recorder list` and CI.
- 2026-12-26: M1 plan written after testing the open points on kernel 6.8.
- 2026-12-26: Joe had the project published at https://github.com/twinyjoe/agent-flight-recorder (public). Commits use the GitHub no-reply address.
- 2026-12-26: eBPF spike in `spikes/exec/` works with `CAP_BPF` and `CAP_PERFMON` only, and lost no events. M0 is done.
- 2026-12-26: A real Claude Code session ran in the overlay. The real project was unchanged and every change was captured.
- 2026-12-26: Overlay spike works on kernel 6.8. Direct renames of existing directories fail with `EXDEV`.
- 2026-12-26: Local Git repository created on branch `main`, with no remote. Joe approved installing nightly Rust and `bpf-linker`.
- 2026-12-26: M0 machine check done. BTF present, Landlock ABI 4. `rustup component list --toolchain nightly` installs nightly when it is missing; that was stopped and removed.
- 2026-12-26: Joe's machine is Linux Lite 7.4, kernel 6.8.0-146-generic; unprivileged namespaces work.
- 2026-12-26: Tool check found Wyrdline, which overlaps heavily. Joe chose to keep the original plan.
- 2026-12-26: Context files written from Joe's brief. Overlay and Landlock ordering tested in a container.
