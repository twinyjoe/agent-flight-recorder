# M1 plan: file capture

Status: **approved by Joe on 2026-12-26**, including the three decisions below. Delete this file when M1 is done; lasting facts move to `architecture.md`.

## Result

`recorder run claude` runs the agent over an overlay, prints a plain-text list of file changes, and lets the user keep, discard or decide later. `recorder list` and `recorder review [id]` reach a session again after a quit or a crash.

Not in M1: command recording (M2), diffs and the full-screen review (M3), Landlock (M4). `recorder run` says at the start that commands are not recorded yet.

## Tested before planning

On Joe's machine, kernel 6.8, in temporary folders:

| Question | Result | Effect on the plan |
|---|---|---|
| Paths with `,`, `:`, `\`, spaces or newlines | All mount when `\`, `,` and `:` are escaped with `\` | No path restrictions |
| Project and session on different filesystems | Works (ext4 project, tmpfs session) | Keep copies the data, never moves it out of the session |
| Knowing when the whole process tree has ended, without eBPF | A "child subreaper" receives detached processes | Used to wait for the tree |
| Finding out whether a session is still in use after a crash | `/proc/<pid>/mountinfo` shows the session's overlay | Used by recovery |
| Telling an edited file from a new one | The kernel marks copied files with `user.overlay.origin`, also when the agent renamed them | Used in the conflict check |
| Files the agent makes unreadable (mode 000) | They reach the upper directory as they are | Keep and discard must handle them |
| Project files edited by the user during a session | The agent sees the new content, unless it already changed that file | Tell users |

## Steps

One commit or more per step. I stop for Joe's reply after each one.

1. **Workspace, CI, sessions.** *Done.* `crates/recorder` and `crates/recorder-core`. Session directory with mode 0700, `meta.json`, states, and a lock held while `recorder` runs. The spikes stay as they are.
2. **`recorder run`.** *Done.* System check, overlay, terminal and signals, waiting for the process tree, the agent's exit status. Every session ends as pending.
3. **Change list.** *Done.* Reads the upper directory into added, modified and deleted entries. Printed by `run` and `review`, not by `list`, which would have to read every session, with control characters escaped and Git-ignored folders shown as one row.
4. **Discard.** *Done.* The user types `discard`. Deletes only inside the session directory, by directory handle.
5. **Keep.** *Done.* Conflict check, journal, apply, resume. The largest step, and the only code that writes to a project.
6. **Recovery and a real session.** *Crash cases done.* Crash cases, then Joe runs Claude Code through `recorder` on a temporary project before using it on a real one.

## How keep works

*Built differently in step 3 to 5 below: all new versions are staged in one folder in the project and flushed together, old versions are put aside there, and a failed keep is undone. `architecture.md` describes it.*

1. **Check for conflicts** and stop if there are any. Nothing has been written yet, and the session stays pending.
2. **Write the full plan** to `journal.jsonl` and flush it to disk. The state becomes `applying`.
3. **Create and replace.** Each file is copied to a temporary name in its target folder and flushed. A new file is moved into place only if the name is still free. A replaced file is swapped with the old one, the old one is checked again, and it is swapped back if the user changed it in the meantime.
4. **Delete last,** including the old versions from step 3.
5. **Mark each step done,** so that `recorder review` can finish an interrupted keep.

Kept: content, modes, modification times, symlinks, empty folders, and hard links between new files. Not kept, and listed for the user: named pipes, sockets and extended attributes.

### Change to the conflict rule

The first design treated a newer change time on the *parent folder* as a conflict for every created or deleted name. Any file the user adds or saves in the same folder would then block keep. The rule is now:

| Agent's change | Conflict when |
|---|---|
| Edited or replaced | The project's version changed after the session started |
| Created | Something with that name now exists in the project |
| Deleted | The project's version, or anything under a deleted folder, changed after the start. Already gone is not a conflict |
| Edited or renamed to a name that is missing in the project | The parent folder also changed after the start. It may be a file the user deleted, so ask |

The start time is read from a file written at the start, because file times run slightly behind the system clock.

## Refused or warned about

- **Refuse:** the project contains the session directory (for example, running in `$HOME`), or is `/`. The user cannot write to the project. The system check fails.
- **Warn:** the project's Git data is outside it (worktrees, submodules), it contains files of another user, or another session for it is still pending.

## Tests

- The required cases in `code-standards.md`, with a scripted fake agent, comparing the whole project tree before and after.
- Keep is stopped at every journal step in turn, then resumed, and must give the same result each time.
- An agent that plants links pointing outside the project must not make keep or discard touch anything outside it.
- The user edits, creates or deletes a file during the session and during keep.
- CI on GitHub: formatting, clippy and tests. Its Ubuntu machines block unprivileged namespaces, so the workflow turns that restriction off on the temporary CI machine only. CI does not run kernel 6.8, so the full tests also run on Joe's machine.

## Decisions for Joe

1. **Dependencies:** `nix` and `clap`, already listed; `thiserror` and `anyhow`, already in the rules; and two new ones, `serde` and `serde_json`, for `meta.json` and the journal.
2. **The conflict rule** above.
3. **CI on GitHub** from step 1, with the setting described under Tests.

## Risks

- **Keep damages a project.** Main risk. Answered by the journal, swapping instead of overwriting, deleting last, and the stop-at-every-step tests. Undo after keep stays out of the MVP, so commit or back up before the first real use.
- **Directory renames** fail inside a session, as accepted for the MVP.
- **Very large changes,** such as a new `node_modules`, make keep slow because every file is flushed. On Joe's disk one flush takes 40 to 160 ms, so flushing 1,000 files one by one could take over a minute. Step 5 should copy all files first and flush them together.
