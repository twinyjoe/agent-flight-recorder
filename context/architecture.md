# Architecture

**[A]** marks an assumption. "Tested" means we ran it on 2026-12-26 on kernel 6.18, ext4, as a non-root user.

## Session flow

```text
recorder run claude
  1. check the system (below), create session directory
  2. start the eBPF helper, wait until it reports "ready"
  3. fork the child
       new user + mount namespace
       mount overlayfs over the project path
       (M4) apply Landlock
  4. the child asks the helper to record it, and waits for the answer
  5. child execs `claude` on the user's terminal
  6. wait for the process tree to end
  7. read the change list from the overlay's upper directory
  8. review -> keep (apply) or discard (delete)
```

The child waits in step 4 so that no command runs before recording is active.

The mount in step 3 is itself the check that the system supports overlays: it happens before the agent starts, and on the real project. If it fails, `recorder` names the step and the likely cause, and removes the empty session. M2 adds a check for BTF and the helper to step 1.

"The process tree has ended" is known without eBPF: `recorder` is a child subreaper, so processes that the agent detaches become its own children. It waits for them, and Ctrl-C then stops them. The helper is a child as well, so `recorder` stops it when it sees no other process below itself. That look can miss a new process, so the session still ends only when no child is left; a process that was missed makes the command log incomplete, but its file changes are captured.

Terminal signals: Ctrl-C and Ctrl-\ belong to the agent, and `recorder` ignores them while it runs. After the agent ends, `recorder` takes the terminal back and restores its settings, because a killed full-screen program leaves them unusable. If the agent suspends itself, `recorder` suspends too, so that the user's shell takes over.

### Refused and warned about at the start

- **Refused:** the project is `/`, contains the recorder's own data (for example `$HOME`) or lies in it, or cannot be written to; a keep in the same files was interrupted; the overlay cannot be mounted.
- **Warned about:** the project's Git data is outside it, a file at its top level belongs to another user, or another session for it is running or pending.

## File capture: overlayfs

- `lowerdir` is the real project, `upperdir` collects changes, and the overlay is mounted **over the project path itself** inside a private mount namespace. The agent sees the usual path; nothing outside the namespace sees the mount.
- No root needed. An unprivileged user and mount namespace plus the `userxattr` mount option works. Tested: creates, edits, deletes and directory replacement landed in `upperdir` and the real directory was unchanged.
- `upperdir` and `workdir` must be on the same filesystem ([kernel docs](https://docs.kernel.org/filesystems/overlayfs.html)). They may be on a different one from the project. The upper filesystem cannot be NFS.
- `upperdir` stands in for the project directory itself, so it gets the project's mode.
- In the mount options, `\`, `,` and `:` in paths are escaped with `\`. The options must fit in 4095 bytes, because `mount` silently cuts them off there.
- Mounts made outside during a session stay visible inside, but not the reverse.
- If the user edits a project file during a session, the agent sees the new content, unless it has already changed that file itself. Keep then reports a conflict if the agent changed it too.
- Leave `metacopy`, `redirect_dir` and `volatile` off. They complicate reading the upper directory or weaken crash recovery. `redirect_dir=on` is not available to us anyway: kernel 6.8 refuses the mount without root.
- Map the user to their own ID, not to root. The command then sees the usual user, and `exec` drops the namespace capabilities used for mounting.

### M0 overlay spike

`spikes/overlay/`, run on 2026-12-26 on Joe's machine (kernel 6.8, ext4, non-root), only in temporary directories.

- Works from our own binary. The first unprivileged mount loaded the `overlay` module by itself.
- Creates, edits, deletes, renames, mode changes, symlinks and directory replacement landed in `upperdir` in the forms listed below. The real directory kept the same content, modes, inodes and timestamps.
- Other processes saw the original files while the command ran, and the mount was not visible outside. Changes survived `kill -9` of the command.
- Git commit, `gc` and `fsck`, a Cargo rebuild over existing build output, and an npm upgrade and uninstall all worked.
- **Limit:** a direct `rename` of a directory that exists in the project fails with `EXDEV`. `mv` copies instead and works, but `git mv <dir>`, Python's `os.rename` and Node's `fs.rename` fail. Directories created during the session rename normally. Joe accepted this for the MVP on 2026-12-26.
- **Hard links:** editing one name of a hard-linked file separates it from the others. Outside the overlay, both names would change.
- **For discard:** the kernel leaves `work/work` with mode 000, so Rust's `remove_dir_all` fails until its mode is changed.
- **For M1:** the spike rejects paths containing `,`, `:` or `\`, because they separate mount options and layers. The real tool must handle them.

### M0 Claude Code in the overlay

Joe ran a real Claude Code 2.1.358 session through the spike on 2026-12-26, on a temporary Git project.

- It ran tests, edited, deleted and created files, made a script executable, renamed a folder, committed on a new branch, and was interrupted during `sleep 60`.
- Afterwards the real directory was identical to the snapshot taken before the session. The upper directory held every change, and the merged view passed the tests and `git fsck`.
- `git mv docs guide` failed with `EXDEV`, as expected. Claude Code noticed the overlay, moved the files one by one and removed the old folder.
- Not covered then: its own Edit and Write tools and suspending with Ctrl-Z, which M1 tested later with `recorder`. Still open: its Bash sandbox, and long sessions.

### Reading the change list

| In `upperdir` | Meaning |
|---|---|
| Regular file or symlink, path absent in the project | Created |
| Regular file or symlink, path present | Modified, or only metadata changed: compare content and mode |
| Character device 0/0 | Deleted |
| Directory with xattr `user.overlay.opaque=y` | Replaced: everything the project had under it is deleted, then the contents apply. Directories inside it carry no mark of their own, but hide the project's contents too |
| Other directory | Merge: recurse, and compare mode |

A file that was only touched, with the same content and mode, is not a change. Links are never followed, on either side. A directory that the agent made unreadable is reported as such.

**Git-ignored folders** become one row. `recorder` copies the `.gitignore` files, as the agent left them, and the project's index into a scratch repository in the session directory, and asks `git check-ignore` there. So Git reads no settings that the agent wrote, and the project is not touched. Folders with tracked files are not collapsed. Changes in `.git/` are one row too. Without Git, every file is listed.

A rename shows up as a delete plus a create. With `redirect_dir` off, renaming a directory that exists in the project returns `EXDEV`; `mv` falls back to copying, but some programs will report an error.

### Diffs

`diff.rs` compares the project's version of a file, as it is now, with the agent's. It opens both without following links. `similar` 3.3.0 does the comparison, chosen because it can stop after a time limit; the result is then still right, but longer than necessary.

- Files over 2 MB are not compared, and files with a zero byte count as binary. For both, only the sizes are known.
- The limits are 0.3 s per file, 10,000 lines and 2,000 characters per line. What is left out is marked, and the added and removed lines are still counted in full.
- A changed line ending appears as `\r`, unless every line of both versions has it. A missing line break at the end of the file is marked.
- `display.rs` makes the text safe: control characters, bytes that are not UTF-8, and characters that are invisible or reorder text appear as codes. Tabs become spaces. A backslash stays single, so `\r` in the source code looks like a line ending; in file names and arguments it is doubled, and there is no such doubt.

### Review screen

`crates/recorder/src/screen.rs` and the files in `screen/`, with `ratatui` 0.30.2 and `crossterm` 0.29. The screen only reads. It returns keep, discard or later, closes, and then the same code as for the text question does the work. So a bug in it cannot damage files, and the result stays visible in the terminal.

- It is drawn on stderr, so stdout can be redirected in `run`. The change list is read before it opens. A thread reads the diffs, only for the selected and the visible rows.
- Unread keys are thrown away before it opens.
- The terminal is restored after a decision, an error, a panic and `SIGHUP`, `SIGINT`, `SIGQUIT` or `SIGTERM`. A thread waits for these signals, restores the terminal and lets the signal end the program. The session stays pending.
- If the screen fails or panics, the text list and question follow.
- `syntect` 5.3.0 finds the parts of code, with the languages of `two-face` 0.5.3, which are those of the program `bat`, because `syntect` itself has no TypeScript or TOML. Both are pure Rust, and only `recorder` uses them, never the helper. They make the program about 4 MB larger. Rust and others say nothing about ordinary names, so `paint.rs` guesses: before a parenthesis a function, with a capital a type.
- Colours only say where a part of the text ends. They cannot change the text, which is made safe before.
- The colours come last and in steps of 30 ms, in the thread that reads the diffs, because the meaning of a line depends on the whole file above it: about 0.3 s for 1,000 lines. Nothing can stop the library within a line, and quitting waits for it. In a test with 520 odd lines, the slowest took 2.7 s with 990 characters and 0.9 s with 390, hence the limit of 400.
- The mouse is switched on with three codes of our own. `crossterm` would also ask for every movement without a button.
- Three problems of `crossterm` 0.29 shape `terminal.rs`. It never returns if the terminal disappears while it reads, so we look for a closed terminal first. A key that arrives together with a new window size gets stuck, so we receive that signal ourselves. Of a pasted text over 1 KB, the rest gets stuck, so we throw it away.

### Keep

Only `keep.rs` and its helpers `stage.rs` and `tree.rs` write to a project.

1. **Plan and check.** The change list becomes steps: create, replace, delete, and change a folder's mode. A new folder is one step. Nothing is written if there is a conflict, or if something could not be read.
2. **Journal.** All steps go to `journal.jsonl`, flushed. The state becomes `applying`.
3. **Stage.** New versions are copied to `.recorder-<id>/` in the project, which is on the right filesystem for moving them. One `syncfs` flushes them together, then the journal says `staged`, with their inode numbers.
4. **Move.** New entries move to a free name, replaced ones are swapped with the old version, and deleted ones move to the staging directory. Each old version is checked right before and right after its move, and moved back if the user changed it.
5. **Finish.** Flush, state `kept`, and only then delete the old versions.

If a step fails or meets a conflict, the steps are undone in reverse order and the session is pending again. The journal then notes the new change times, so that moved entries do not look changed by the user at the next try.

The journal does not say which steps are done. That follows from the inode numbers in the staging directory, so it is also right after a power loss. A keep interrupted before `staged`, or while undoing, is put back by the next `recorder review`. After that, the review offers to finish it, and `recorder run` refuses to start in that project.

**Conflicts.** "Changed" means a project-side `ctime` later than the session start, which is read from a file written at the start.

| Agent's change | Conflict when |
|---|---|
| Edited or replaced | The project's version changed, or anything under a replaced folder |
| Created | Something with that name exists now and changed after the start |
| Deleted | The project's version, or anything under a deleted folder, changed. Already gone is not a conflict |
| Edited, but missing in the project (marked `user.overlay.origin`) | Its folder changed too: the user may have deleted it. **Asks** |
| Folder mode | The folder changed, which may only mean a new file in it. **Asks** |

**One at a time.** Keep refuses while another session uses the same project, or a folder inside or above it, because overlayfs does not support changes to the directory below a mounted overlay. That includes an agent whose recorder was killed. `recorder run` warns about a running session, and refuses to start during a keep. Both write their own state first and then look for the other, so neither can miss the other.

**Never lost:** if the user edits a file that a keep has already placed, and the keep then has to be undone, it stops and names both versions.

**Kept:** content, modes, modification times of files and new folders, symlinks, empty folders, hard links between new files. **Not kept,** and named: pipes, sockets, devices and extended attributes. If a pipe replaced a file, the file stays.

**Paths** are resolved with `openat2` from a handle on the project (`RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS`, `RESOLVE_NO_XDEV`), because the agent controls the names and links in `upperdir`, and the user may have replaced a folder with a link.

### Discard

Delete the session's upper and work directories. The project is not touched. The logs stay.

- The state becomes `discarded` first, then the files go. A crash in between never leaves a partly deleted change set that could still be kept. The next `recorder run` or `review` deletes the rest.
- Deletion works with directory handles and never follows links. Directories are first moved side by side into `trash` in the session directory, so depth does not matter. Directories without owner access are opened up first.
- On a full disk the state cannot be written first. Then the changes are moved to `trash` in one step and deleted, and the state follows.
- A session that changed nothing is discarded by itself.
- A session whose recorder was killed becomes pending only when no process uses its overlay any more. `recorder` finds them by the mount name `recorder-<id>` in `/proc/<pid>/mountinfo`.

## Command log: eBPF with Aya

- Programs attach to process `fork`, `exec` and `exit`. A BPF map holds the tracked PIDs: the child is added first, `fork` adds descendants, `exit` removes them. No cgroup setup is needed.
- `exec` records PID, parent PID, time, executable path and arguments; `exit` records status. Working directory is read at `exec`. `fork` records who created a process: a subshell never runs `exec`, and a detached process gets another parent, so their commands could not be placed otherwise.
- Events go through a ring buffer. The kernel side counts events it could not write, and the count is stored in the log. Argument lists over 16 KiB, program paths over 511 bytes, and working directories over about 1.8 KB or 64 levels are cut and flagged.
- Use BTF tracepoints, so the helper does not need access to tracefs. Requires a kernel built with BTF.
- Rust eBPF programs cannot use CO-RE relocations, so they do not adapt to a kernel's struct layout by themselves. The loader reads the field offsets it needs from `/sys/kernel/btf/vmlinux` at start and passes them in as read-only globals. If a field is missing, it stops and says which.
- The working directory is built by walking up the directory entries and across mounts, inside the kernel program. The helper function that returns a path is not allowed in these tracepoints.

### Log format

`events.jsonl` has one JSON object per line. `time` is in nanoseconds since the first line, which holds the clock time.

```json
{"type":"start","format_version":1,"at":{"seconds":1798358400,"nanoseconds":0}}
{"type":"fork","time":81200000,"pid":4210,"parent":4200}
{"type":"exec","time":81900000,"pid":4210,"parent":4200,"file":"/usr/bin/npm","args":["npm","test"],"cwd":"/home/joe/code/shop"}
{"type":"exit","time":95100000,"pid":4210,"code":1}
{"type":"end","lost_events":0,"lost_processes":0}
```

- `exit` has `code` or `signal`. Values that were cut are marked with `file_cut`, `args_cut`, `args_unreadable` or `cwd_cut`; of a long working directory, the innermost folders are kept.
- A process that runs several programs in a row has several `exec` lines and one `exit`, which belongs to the last one.
- Every line is written at once, so a crash of `recorder` loses at most half a line. Readers skip that, and lines of an unknown type.
- Without an `end` line, the log is incomplete: the helper or `recorder` ended too early, or the disk was full. After a failed write, nothing more is written, because a gap in the middle would go unnoticed.
- `records_commands` in `meta.json` says whether there is a log. Sessions from before M2 lack that field and have none.

### Claude's commands

`claude.rs` separates what Claude ran from what Claude Code ran for itself, only for display. The log always has everything. Checked with Claude Code 2.1.358:

- Its Bash tool starts `<shell> -c "source .../shell-snapshots/snapshot-... && ... && eval '<command>' < /dev/null && pwd -P >| ..."`. The redirection is not always there. Pipes, heredocs and several lines look the same.
- A command counts as Claude's if its script begins by loading a snapshot, or contains such an `eval` followed by `pwd -P`. One of the two is enough, so that a small change in Claude Code does not put Claude's commands among the others. If the text between cannot be read, the whole script is shown.
- Everything else counts as Claude Code's own: `git` checks, but also hooks, MCP servers and a sandbox around a command. So does the call with which it tests its replacement for `rm` before each command, unless that call started something.
- If nothing is recognised, all commands are listed.

An agent could disguise a command as one of the others. It is still counted there, and `--all` shows it.

### Load test

`recorder run` on Joe's machine, 2026-12-27, release build. Nothing was lost, and every command was in the log exactly once.

| Test | Commands | Files only | With commands | Log |
|---|---|---|---|---|
| 20,000 short commands, 16 at a time | 20,003 | 13.8 s | 15.0 s | 5.9 MB |
| `make -j16`, 1,200 C files | 3,602 | 20.1 s | 21.4 s | 1.6 MB |

One run each, so the times are only a rough guide.

### Real session

Claude Code 2.1.358 on Joe's machine, 2026-12-27, two minutes. All six commands from its Bash tool were in the log with their exact text, and nothing was lost. Of 104 recorded commands, 31 came from those six calls, 72 were Claude Code's own housekeeping, mostly `git`, and one was `claude` itself. 13 of the 16 failures were housekeeping.

The log is not protected from the agent, which runs as the same user: it could stop the helper or edit the log. A stopped helper is reported, an edited log is not.

### M0 eBPF spike

`spikes/exec/`, run on 2026-12-26 on Joe's machine (kernel 6.8) with `aya` 0.16.0 and `aya-ebpf` 0.3.0. `spikes/exec/check.py` repeats it.

- `CAP_BPF` and `CAP_PERFMON` are enough to load, attach and read. All capabilities can be dropped once attached, before the command starts.
- Arguments, working directory, parent and exit status were correct for odd arguments, deep and non-ASCII folders, scripts, commands started from threads, a detached grandchild, death by signal, and a command inside the overlay spike. Processes outside the tree were not recorded.
- No events were lost with a 16 MiB ring buffer: 20,003 of 20,003 commands in a flood of short processes, and 3,602 of 3,602 in a `make -j16` build of 1,200 files.
- Spare room: 4,000 short commands lost nothing with 256 KiB and lost 368 events with 64 KiB. With a 4 KiB buffer, the lost count matched the missing events exactly.
- Cost: about 1.1 s once, for start and stop in a debug build, and under 0.1 ms per command. Most of the 1.1 s was the kernel checking the program that builds the working directory. M2 keeps the path length in memory instead of a register, which leaves the kernel fewer cases to check: start and stop now take about 0.4 s in a debug build.
- Limits in the spike: arguments are cut at 16 KiB and the working directory at about 1.8 KB or 64 levels, both flagged. Failed `exec` calls are not recorded.

### Privileges

Loading these programs needs `CAP_BPF` and `CAP_PERFMON`; running the agent must not. So there are two binaries:

- `recorder`: unprivileged. Does everything except eBPF.
- `recorder-bpf`: a small helper with only those two file capabilities, set once at install with `setcap`. It takes no arguments, paths or programs from its caller.

The two talk over a Unix socket that keeps message boundaries (`recorder-common/src/message.rs`):

1. The helper loads and attaches its programs, drops all capabilities and sends its build ID, a hash of all sources that end up in it. `recorder` refuses a helper built from other sources.
2. The child that will become the agent asks to be recorded. The kernel adds the sender's PID and user to the message, so nobody can name another process. This works from inside the new namespaces. It has to be the child, because Rust's `spawn` returns only after `exec`. The socket closes at `exec`, so the agent never has it.
3. The helper tracks that PID, answers, and passes on every event.
4. When the tree has ended, `recorder` closes its side for writing. The helper detaches, sends what is left and the lost counts, and exits. If `recorder` dies, the helper exits too.

It refuses to work in a container, where the kernel-side program would see other PIDs than the socket reports.

Install, once and after each helper update, because replacing the file clears its capabilities:

```sh
sudo install -D -o root -g root -m 0755 recorder-bpf /usr/local/libexec/recorder-bpf
sudo setcap cap_bpf,cap_perfmon+ep /usr/local/libexec/recorder-bpf
```

`recorder` starts the helper at the beginning of each session, before the user namespace is created, and it exits when the session ends. There is no background service. The M0 spike confirmed that these two capabilities are enough on kernel 6.8.

If the helper is missing or cannot load, `recorder run` stops with the reason and the fix, before there is a session. With `--no-commands`, it captures files only. If the helper ends during a session, the agent continues, and `recorder` says afterwards that the command log is incomplete.

A shell builtin such as `cd` or `echo` does not `exec`, so it is not logged separately. It appears only inside the arguments of its parent, as in `bash -c "..."`.

### Why not Claude Code hooks

Hooks can report the commands Claude runs without any privileges, but they do not see child processes: `npm test` would be one entry, whatever it starts. They also tie the recorder to agents that offer hooks.

## Write limits: Landlock (M4)

overlayfs protects only the project. Landlock restricts writes elsewhere to a short allowlist: the project, the agent's own state directory, the temp directory, and needed devices.

Facts that shape this:

- A Landlocked process cannot `mount`, so the overlay must be mounted first. Tested: `mount` fails with `EPERM` afterwards.
- For the same reason, Claude Code's optional Bash sandbox, which relies on bubblewrap on Linux, is expected to fail under our Landlock rules. It is off by default. Needs a decision in M4.
- Landlock rules on an overlay's layers do not carry over to the merged view, so rules must name the mounted project path ([kernel docs](https://docs.kernel.org/userspace-api/landlock.html)).
- Claude Code writes `~/.claude/` and also `~/.claude.json`, which sits directly in the home directory. `CLAUDE_CONFIG_DIR` moves both into one directory ([docs](https://code.claude.com/docs/en/claude-directory)), but changes where the user's settings are read from. Needs a spike.
- Landlock features depend on kernel version. Joe's kernel, 6.8, offers ABI 4 (queried 2026-12-26): file write, rename and truncate rules plus TCP port rules, but not the later device `ioctl`, signal and socket scoping, or logging controls. M4 must not depend on those. Query the ABI at run time, and tell the user when a requested limit is not enforced.
- Landlock requires `no_new_privs`, so `sudo` inside the session will not work. It would not gain real root in the user namespace anyway.

## Storage

**[A]** `$XDG_STATE_HOME/recorder/sessions/<id>/`, default `~/.local/state/recorder/`, directory mode `0700`:

```text
meta.json       command, project path, start and end time, state, format version
lock            held by `recorder` while it works on the session
events.jsonl    the command log, append-only; stays after keep or discard
upper/  work/   overlay directories, removed after keep or discard
journal.jsonl   progress of a keep
```

Listing sessions takes each lock for a moment, so `recorder` tries for half a second before it reports a session as in use. A session ID is four hexadecimal digits. A session is prepared under a hidden name and renamed when complete, so others never see it half finished. `meta.json` is replaced in one step and flushed, so a crash leaves the old or the new version. The captured files are flushed before a session becomes `pending`, because a power loss could otherwise leave empty files in a session that looks complete. If the computer restarted before that, `recorder review` says so. A path or argument that is not UTF-8 is stored as `{"bytes": [...]}`.

Session states: `running`, `pending` (awaiting a choice), `applying`, `kept`, `discarded`. A `running` session with no live process is treated as `pending`. An `applying` session goes back to `pending` when its keep is undone.

JSON Lines rather than SQLite, because it survives a crash with at most one broken line and can be read with ordinary tools. Command arguments can contain secrets, so logs stay local and private to the user.

## Workspace **[A]**

```text
crates/recorder/          CLI, session lifecycle, ratatui review screen
crates/recorder-core/     overlay, change list, keep/discard, event types, storage
crates/recorder-bpf/      privileged helper
crates/recorder-ebpf/     kernel-side programs (no_std)
crates/recorder-common/   formats shared by `recorder-core` and the last two
```

## Target system

Joe's machine: Linux Lite 7.4, kernel 6.8.0-146-generic. **[A]** 6.8 is the oldest kernel we support and test.

M0 machine check, 2026-12-26, on that machine:

| Item | Result |
|---|---|
| BTF | `/sys/kernel/btf/vmlinux` present |
| Landlock | Enabled, ABI 4 |
| Overlayfs | Built as a module; the first unprivileged mount loads it |
| User namespaces | `unshare -Urm true` works; `kernel.apparmor_restrict_unprivileged_userns` is 0 |
| BPF limits | `kernel.unprivileged_bpf_disabled` is 2 and `kernel.perf_event_paranoid` is 4, so the helper needs its capabilities |
| Filesystem | Home and `/tmp` are on the same ext4 filesystem |
| Installed | Git 2.43.0, GCC 13.3.0 as linker, Rust 1.100.0 stable, Claude Code 2.1.358 |
| Installed after the check | Nightly Rust 1.103.0 (2026-12-25, LLVM 23.1.8) with `rust-src`; `bpf-linker` 0.13.0, the prebuilt release, in `~/.local/bin` |

## Known obstacles

- **Ubuntu 23.10 and later** restrict unprivileged user namespaces through AppArmor ([Ubuntu](https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces)), so M1 needs an AppArmor profile on systems where that is active. Joe's machine runs Linux Lite, which is built on Ubuntu LTS: 8.0 is based on 26.04 ([release](https://ubuntuhandbook.org/index.php/2026/06/linux-lite-8-0-released/)), 7.x on 24.04, 6.x on 22.04. On Joe's machine (7.4), `unshare -Urm true` succeeds, so no profile should be needed there. The M0 overlay spike confirmed it for our own binary with a real overlay mount. Detect it and explain; do not tell users to disable the restriction system-wide.
- **Files owned by another user** inside the project cannot be copied up, because only the user's own ID is mapped in the namespace.
- **Git data outside the project** is not captured, so commits happen there at once. This applies to worktrees, submodules, and a project that is a subdirectory of its repository. `recorder run` warns.
- **Programs that need root rights,** such as `sudo` and `passwd`, do not get them in the user namespace.
- **Background processes** the agent leaves running keep the overlay in use. The review waits until the tree ends, with an option to stop them.
- **Large dependency or build directories** land in `upperdir` like anything else. The review must group them.

## Later: network (M5)

Record outgoing connections per process with eBPF: destination address, port, time. Recording contents or decrypting TLS is out of scope **[A]**.
