# UI context

The whole interface is a terminal. **[A]** marks an assumption.

## Principles

- **Stay out of the agent's way.** Claude Code draws its own full-screen interface. While it runs, `recorder` prints nothing and draws nothing.
- **Never lose changes by accident.** Quitting the review, closing the terminal or a crash leaves the session pending. Only an explicit choice keeps or discards.
- **Say what is not covered.** If events were lost or part of the recording was off, the review shows it at the top.

## Commands

| Command | Purpose |
|---|---|
| `recorder run [--no-commands] <command> [args]` | Record a session, then review it. With the option, only file changes |
| `recorder list` **[A]** | List sessions and their state |
| `recorder review [id]` **[A]** | Reopen a pending session, or read a finished one |
| `recorder commands [--all] [id]` | List the commands of a session, by default the newest. Works while it runs. With the option, also what Claude Code ran for itself |

`list` and `review` are not in the brief. They are needed so that a pending session can be reached after a crash or a quit.

`recorder` prints one line before the agent starts and one after the choice:

```text
recorder: recording session 7f3a in ~/code/shop. Your files change only if you keep them.
recorder: kept 12 changes in ~/code/shop.
```

It exits with the agent's exit status, or 128 plus the signal number. If `recorder` itself fails, the status is 125; if the command cannot be started, 126, or 127 when it does not exist.

`recorder` also speaks when it must: warnings before the agent starts, and after it ends, if some of its processes are still running.

## Review screen

```text
 Session 7f3a · claude · ~/code/shop · 14 min
 12 files changed · 38 commands
┌ Files ───────────────────┬ src/cart.rs ───────────────────────┐
│ M src/cart.rs     +24 -3 │  41   fn total(&self) -> Money {   │
│ A src/tax.rs      +80    │  42 -     self.items.sum()         │
│ D src/old_tax.rs     -61 │  42 +     self.items.sum() + tax   │
│ A target/ (1,204 files)  │  43   }                            │
└──────────────────────────┴────────────────────────────────────┘
 Tab commands   Enter open   k keep all   d discard all   q decide later
```

The screen opens after `run` if stdin and stderr are a terminal, and in `review` if stdout is one as well. With `TERM=dumb`, in a window below 64×14 and for a keep that was interrupted, the plain text and its question appear instead. After the choice, the screen closes and the result is printed as text. What the user has to know before deciding, such as an interrupted recorder, is above the list.

**Files view.** A list and a diff. Letters `A`, `M`, `D` for added, modified, deleted. Binary files show sizes instead of a diff. Gitignored directories collapse to one row with a count **[A]**.

**Commands view.** Time, command, exit status, duration, in start order. Children are indented under their parent. Failed commands are marked. Opening a row shows full arguments, working directory and PID.

### Plain-text list (M1)

Printed after a run, at most 40 rows, and in full by `recorder review`:

```text
1,204 files changed:
  M src/cart.rs
  D old/ (3 files)
  M run.sh (mode 644 to 755)
  A current -> releases/2
  A target/ (1,190 files, ignored by Git)
```

A new folder is shown only through its contents, unless it is empty.

### Plain-text command list (M2)

After a run and in `recorder review`, one line comes before the file changes:

```text
38 commands, 2 ended with an error. See `recorder commands 7f3a`.
```

`recorder commands` lists them, each below the one that started it:

```text
Session 7f3a, 14 min ago, in ~/code/shop
    TIME  RESULT      LASTED  COMMAND
    0:00  ok          14 min  claude
    0:12  replaced     0.0 s    bash -c 'npm test'
    0:12  exit 1       3.2 s      npm test
    0:14  SIGKILL      0.4 s        node run.js (in tests)
    0:20  ok           0.0 s    [/usr/bin/rm] ls old.txt
```

- TIME counts from the start of the session. LASTED is empty and RESULT is `?` when the log does not say.
- `replaced`: the process went on to run another program, which is right below it.
- The working directory is shown when it is not the project.
- A name in brackets is the real program, when the command calls itself something else.
- On a terminal, commands are cut after 200 characters. Elsewhere they are complete.

**Claude's commands first (M3).** Claude Code starts many programs for itself, and puts each command from Claude's Bash tool into a long script. So if `recorder` recognises such scripts, the list has only Claude's commands, without the script, each followed by the programs that it started. A last line counts the rest:

```text
    1:03  ok           0.2 s  ./check.sh; echo "exit=$?"
    1:03  exit 1       0.2 s    /bin/sh ./check.sh
    1:18  ok           0.0 s  (cd tests && ls -la | head -3); false; echo done
    1:18  ok           0.0 s    ls -la (in tests)
    1:18  ok           0.0 s    head -3 (in tests)
Claude Code itself ran 79 more commands, 13 ended with an error. See everything with `recorder commands --all 7f3a`.
```

The line after a run counts the same way: "6 commands from Claude started 19 programs, 3 ended with an error." With `--all`, or if no such script is found, the list has every command.

## Keys **[A]**

| Key | Action |
|---|---|
| Up / Down, Page Up / Page Down, Home / End | Move |
| Enter | Open the selected row. The keys then move in the diff |
| Left / Right | In the diff, see the rest of long lines, which end with `›` |
| Esc | Back |
| Tab | Switch between files and commands |
| `/` | Filter |
| `k` | Keep all |
| `d` | Discard all |
| `q`, Ctrl-C | Leave the session pending |

`k` is keep, so do not also bind vim-style `j`/`k` movement.

## Confirmations

- Keep: the user types `keep`, in a question that names the project path, under the list with the number of changes.
- In the screen, `k` and `d` open a box in which the user types the word. Esc closes it.
- Discard: cannot be undone, so the user types `discard`. **[A]** Enter, Ctrl-C or the end of the input leave the session pending. Anything else asks again.
- No changes: nothing is asked, and the session closes as discarded.
- Conflict: list the files that also changed outside the session, and say to move the user's version away. Keep is unavailable until then; the session stays pending. Where the user may only have deleted a file, or changed something else in a folder, ask once more instead.

## States to design

No file changes; no commands; changes still being read; very large change set; conflict; keep interrupted and resumable; events lost; background processes still running.

## Appearance

- Use the terminal's own 16 colours so it works on light and dark themes, and respect `NO_COLOR`.
- Never rely on colour alone: `A`/`M`/`D` and `+`/`-` always carry the meaning.
- Usable at 80×24. Below 100 columns, show the list and diff one at a time.
- Without an interactive terminal, print the summary as plain text and leave the session pending.
- Escape control characters in file names and arguments before drawing them. The agent chooses those strings, and raw ones could alter the display.

## Wording

Always "keep" and "discard", never "commit", "apply" or "revert", which mean something else in Git. An error says what happened, whether the user's files were changed, and what to do next.
