# M3 plan: review screen

Status: **proposed on 2026-12-27, waiting for Joe's approval**, including the decisions at the end. Delete this file when M3 is done; lasting facts move to `architecture.md` and `ui-context.md`.

## Result

After `recorder run claude`, and in `recorder review`, a full-screen view shows the changed files with their diffs, and the commands. From there Joe keeps, discards or decides later. The command list puts Claude's own commands first and folds away Claude Code's housekeeping. This completes the MVP.

Not in M3: keep per file, syntax colours, a side-by-side diff, editing, a list of sessions to pick from, a live view during a session.

## Checked before planning

Tested on 2026-12-27 on Joe's machine with throwaway programs, release builds:

| Question | Result | Effect on the plan |
|---|---|---|
| What does `ratatui` 0.30.2 bring in? | With only its `crossterm` backend, about 45 packages that we do not have yet, all under permissive licences. A small test program is 0.8 MB | Decision 1 |
| Can the screen use stderr, with stdout redirected? | Yes. Resizing works too | `run` draws on stderr, where its messages go already |
| What do Ctrl-C and Ctrl-Z do? | They arrive as ordinary keys and stop nothing | Ctrl-C leaves the session pending, Ctrl-Z does nothing |
| Keys typed before the screen opens? | The screen receives them | Unread input is thrown away first, and a single key never keeps or discards |
| Panic or `SIGTERM`? | The terminal stays unusable, on the wrong screen | We restore it ourselves in both cases |
| Terminal closed? | The program ends (`SIGHUP`) | The session stays pending, as nothing was decided |
| How long does a diff take? | 200,000 lines with 200 changes: 0.13 s. The same size with everything different: stopped at a limit of 0.3 s, with a rougher diff | `similar` with a time limit, in a background thread |
| How long does a large change list take? | 50,000 new files: 0.45 s, 14 MB of memory | Read before the screen opens, as today. No "still reading" state for the list |
| Can Claude's own commands be recognised? | Yes. Its Bash tool runs `<shell> -c "source .../shell-snapshots/snapshot-... && eval '<command>' ... && pwd -P >\| ..."`. The original text could be read back for all six commands of the M2 session, the one with several lines included | See "Commands" |

## How it works

**The screen only reads.** It returns one of three answers: keep, discard, later. Then it closes, and the code from M1 does the work and prints the result as text, as today. So `keep.rs` and `remove.rs` do not change, a bug in the screen cannot damage files, and the result stays visible in the terminal afterwards. Conflicts, and a keep that was interrupted, are shown as text too, as in M1.

**When it opens.** `run`: stdin and stderr are a terminal. `review`: stdout is one as well. Otherwise, and with `TERM=dumb` or a terminal that is too small, the text output from M1 and M2 appears, with its question. Finished sessions, whose changes are gone, also stay text. A session without file changes closes by itself, as today.

### Files

```text
 Session 7f3a · claude · ~/code/shop · 14 min
 12 files changed · 6 commands
┌ Files ───────────────────┬ src/cart.rs ───────────────────────┐
│ M src/cart.rs     +24 -3 │  41   fn total(&self) -> Money {   │
│ A src/tax.rs      +80    │  42 -     self.items.sum()         │
│ D src/old_tax.rs     -61 │  42 +     self.items.sum() + tax   │
│ A target/ (1,204 files)  │  43   }                            │
└──────────────────────────┴────────────────────────────────────┘
 Tab commands   Enter open   k keep all   d discard all   q decide later
```

- The rows are those of the text list. For a folder in one row, the right side lists the files in it.
- Below 100 columns, only the list is shown, and Enter opens the diff.
- A background thread computes diffs and the `+`/`-` counts, for the visible rows first. Until then, the counts are empty and the diff says "Reading...".
- Files over 2 MB, binary files, links, mode changes and unreadable files get a line that says what they are, with the old and new size.
- Diffs show what is otherwise invisible: a changed line ending (`\r`), a missing newline at the end, control characters. Tabs become spaces. Backslashes stay single, unlike in file names, because source code is full of them.
- If the user changed the file since the session started, the "before" side is their current version. The keep check still finds the conflict.

### Commands

```text
    TIME  RESULT      LASTED  COMMAND
    1:03  ok           0.2 s  ./check.sh; echo "exit=$?"
    1:03  exit 1       0.2 s    /bin/sh ./check.sh
    1:03  exit 1       0.2 s      python3 -m unittest -q
    1:15  ok           0.1 s  ./check.sh; echo "exit=$?"
    1:23  ok           0.3 s  git add -A && git commit -q -m "Fix total"
  + Claude Code itself: 79 commands, 13 ended with an error
```

- A command from Claude's Bash tool is shown as Claude wrote it, without the wrapper. The programs that it started are below it.
- Everything else that Claude Code started goes into one row at the end, which Enter opens: its `git` checks, but also hooks and MCP servers. So does the guard that it runs before each Bash command, `~/.claude/rm-guard/`.
- The log does not change, and nothing is left out: the screen can always open the row, and `recorder commands --all` prints everything as today.
- If no command has the wrapper, because the agent is another one or Claude Code changed it, nothing is folded and the list looks as it does now.
- The summary line counts the same way: "6 commands from Claude started 19 programs, 3 ended with an error."
- Opening a row shows the full arguments, the working directory and the process ID.

### Keep and discard

`k` or `d` opens a box that names the project and the number of changes. The user types `keep` or `discard` there, as now. Esc closes the box. This is the rule in `ui-context.md`; the box only moves it into the screen.

## Steps

One commit or more per step. I stop for Joe's reply after each one.

1. **Commands.** Recognise Claude's commands, fold the rest, `recorder commands --all`, and the new summary line. Useful at once, and needs no new dependency.
2. **Diffs.** `diff.rs` in `recorder-core`: text, binary, large, unreadable, links, folders, line endings. No screen yet.
3. **Screen with files.** The list, the diff, the box, leaving, and restoring the terminal. `run` and `review` use it.
4. **Commands view and the rest.** Tab, the detail view, the filter (`/`), and the remaining states from `ui-context.md`: no commands, incomplete log, very large sets.
5. **A real session.** Joe reviews a Claude Code session on a temporary project in the screen. We go through "Done when" in `project-overview.md` point by point.

No step changes the helper, so it does not have to be installed again.

## Tests

- **Drawing:** into `ratatui`'s test backend, which needs no terminal: every state, at 80×24, 120×40 and a tiny size, with and without `NO_COLOR`, and with hostile file names and contents.
- **Behaviour:** the real program in the simulated terminal from the M1 tests: keep, discard, later, Ctrl-C, a closed terminal, `SIGTERM`, keys typed too early, a resize. After each one, the project tree and the terminal settings are compared.
- **A panic** in the drawing code restores the terminal and leaves the session pending.
- **Recognising commands:** with the wrapper as Claude Code 2.1.358 writes it, with quotes, several lines and missing parts, and with text that only looks like it.
- The M1 and M2 tests that answer the text question keep running, with `TERM=dumb`.

## Decisions for Joe

1. **`ratatui` 0.30.2** with its `crossterm` backend, in `recorder` only, never in the helper. The stack in the brief names it. About 45 new packages.
2. **`similar` 3.3.0** for diffs, in `recorder-core`. It brings one more package, `bstr`. `imara-diff` was just as fast here, but has no time limit. Calling `git diff` would need Git and would read the user's Git settings.
3. **Fold Claude Code's housekeeping,** and show Claude's commands without the wrapper, both in the screen and in `recorder commands`. `--all` shows everything. The drawback: it depends on how Claude Code writes its wrapper. If that changes, the list is long again, but never wrong.
4. **The screen decides, the M1 code acts,** and conflicts are shown as text after the screen has closed. The alternative, everything inside the screen, looks smoother but mixes drawing with the code that writes to the project.
5. **Typing `keep` or `discard` stays,** also in the screen. The alternative is to press `k` twice, which is faster but easier to do by accident.

I recommend all five.

## Risks

- **The agent chooses what is displayed.** File names, contents and arguments could contain control characters. Everything goes through one escaping function before it is drawn, and the tests try to break it.
- **Folding can hide something.** A command that an agent disguises as Claude Code's own would be in the folded row. The row always shows its number of commands and errors, and the log has everything. As before, this is not a security boundary.
- **`ratatui` is not at 1.0 yet,** so updates can break the build. `Cargo.lock` fixes the version.
