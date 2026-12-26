# Project overview

Agent Flight Recorder is a working name. The command is `recorder`.

Statements marked **[A]** are assumptions that Joe's brief does not settle. Change them freely; the full list is in [progress-tracker.md](progress-tracker.md#assumptions-to-confirm).

## Goal

Record what an AI coding agent does on a Linux machine (files, commands, network), and let the user keep or discard its file changes afterwards.

## Problem

A coding agent runs with the user's own permissions. After a session it is hard to say exactly what it ran and what it touched, and hard to undo changes cleanly, especially untracked or gitignored files that `git restore` does not cover.

## User

A developer who runs a terminal coding agent on their own Linux machine. **[A]** Single user, local only: no server, account or telemetry.

## MVP

One command: `recorder run claude`

1. Starts Claude Code normally in the current project directory.
2. Logs every command the agent's process tree executes.
3. Captures every file change in the project directory without touching the real files.
4. When the agent exits, shows the commands and file changes, then offers **keep** or **discard**.

### Done when

- A real Claude Code session runs under `recorder` with no change in how it behaves for the user, apart from the directory rename limit below.
- Until the user chooses keep, the real project directory is byte-for-byte unchanged by the agent.
- Keep reproduces the agent's result exactly: creates, edits, deletes, permission changes and symlinks.
- Discard leaves the project as it was.
- The command log contains every program executed by the agent's descendants, with arguments, working directory, time and exit status. If events were lost, the log says so.
- If `recorder` crashes, the captured changes can still be reviewed, then kept or discarded.

### Not in the MVP

- Network tracking. It is part of the goal and comes in a later milestone.
- Capturing changes outside the project directory. See the limits below.
- Keeping some files and discarding others. The MVP decides on the whole session.
- **[A]** Agents other than Claude Code. `recorder run <command>` should accept any command, but only `claude` is tested.
- macOS, Windows, a GUI, session replay.

## Limits to state plainly to users

- Discard undoes file changes in the project directory only. It cannot undo a `git push`, a database write, an API call or anything else that left the directory.
- This is a recorder with an undo step, not a security boundary against a hostile program. An agent that asks a process outside its tree to act for it, such as the Docker daemon, is not captured.
- Inside a session, programs that rename an existing project directory directly, such as `git mv <dir>`, fail with "Invalid cross-device link". Plain `mv` works.
- `sudo` and similar programs do not get root rights inside a session.
- While a session runs, the user's editor and other terminals still see the original files. The agent's changes appear there only after keep.

## Milestones

| # | Milestone | Result |
|---|---|---|
| M0 | Spikes | The risky assumptions in progress-tracker.md are proven or replaced |
| M1 | File capture | `recorder run` with overlayfs, a plain-text change list, keep and discard |
| M2 | Command log | eBPF records the process tree's commands |
| M3 | Review screen | ratatui review replaces the plain-text prompt; this completes the MVP |
| M4 | Write limits | Landlock blocks writes outside the allowed paths |
| M5 | Network | Connections are recorded per process |

Joe confirmed that Landlock comes after the MVP. **[A]** The rest of the order is ours: M1 is first because keep/discard is the most useful part and needs no elevated privileges.

## Existing tools

The idea is not new. [Wyrdline](https://github.com/Kunj157/wyrdline) (MIT, v1.0) documents nearly all of it on almost the same stack: Rust, Aya, overlayfs and Landlock. It records commands, file changes and connections, links them to the agent's tool calls, and applies the result only when asked. We read its documentation but have not run it. The [full comparison](https://claude.ai/artifact/WUW94ai5mh3TxZhp5VF8ES) covers the other tools.

Two gaps in it, according to that comparison: kernel recording needs a root service, and there is no way to apply only selected paths.

### Direction

On 2026-12-26 Joe chose to keep the original plan and build the full recorder with eBPF, knowing that it overlaps heavily with Wyrdline.
