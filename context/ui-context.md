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
╭──────────────────────────────────────────────────────────────────────────────╮
│ Agent Flight Recorder  Session 7f3a · claude · ~/code/shop · 14 min          │
╰──────────────────────────────────────────────────────────────────────────────╯
  Files   Commands   12 files changed · 38 commands
╭ Files ───────────────────────╮╭ src/cart.rs ─────────────────────────── Rust ╮
│▸ M src/cart.rs         +1 -1 ││··· 40 unchanged lines ·······················┃
│  A src/tax.rs            +80 ││41   fn total(&self) -> Money {               ┃
│  D src/old_tax.rs        -61 ││42 -     self.items.sum()                     │
│  A target/ (1,204 files)     ││42 +     self.items.sum() + tax               │
╰──────────────────────────────╯╰──────────────────────────────── 1-4 of 12 ───╯
 Enter open  / filter  ? help       k keep all   d discard all   q decide later
```

Joe chose the look on 2026-12-27, from pictures of Docker Sandboxes: rounded borders, a clear blue for what is active, filled buttons, small labels, and boxes with a cross. Below 30 lines, the title has no box around it.

The screen opens after `run` if stdin and stderr are a terminal, and in `review` if stdout is one as well. With `TERM=dumb`, in a window below 64×14 and for a keep that was interrupted, the plain text and its question appear instead. After the choice, the screen closes and the result is printed as text. What the user has to know before deciding, such as an interrupted recorder, is above the list.

**Code.** Coloured by language, as in an editor. The label at the top right names the language. Added and removed lines have a green or red background, and within a line that replaces a similar one, the words that differ stand out. The text is there at once and the colours follow. Lines over 400 characters and the rest of very long files stay without. What Claude ran is coloured as a shell script when it is opened.

**Files view.** A list and a diff. Letters `A`, `M`, `D` for added, modified, deleted. Binary files show sizes instead of a diff. Gitignored directories collapse to one row with a count **[A]**.

**Commands view.** The same rows as `recorder commands`, over the full width. What Claude Code ran for itself is one row at the end, which Enter unfolds. Opening a command shows its result, folder, program, process ID, what Claude wrote, and all arguments, each with its number. Nothing is cut there.

```text
┌ Commands ────────────────────────────────────────────────────────┐
│    TIME  RESULT      LASTED  COMMAND                             │
│    1:03  ok           0.2 s  ./check.sh; echo "exit=$?"          │
│    1:03  exit 1       0.2 s    /bin/sh ./check.sh                │
│  + Claude Code itself: 79 commands, 13 ended with an error       │
└──────────────────────────────────────────────────────────────────┘
```

**Filter.** Shows the rows that contain the text, in upper or lower case. Each view has its own. It also finds the files of a folder in one row, and the commands that Claude Code ran for itself, even if they are folded. Keep and discard always apply to the whole session.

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
| Esc | Back, or clear the filter |
| Tab | Switch between files and commands |
| `/` | Type a filter. Enter goes back to the list and leaves the filter on |
| `n` / `p` | With a row open, go to the next or previous one |
| `?` | List the keys. Any key closes the list and does nothing else |
| `k` | Keep all |
| `d` | Discard all |
| `q`, Ctrl-C | Leave the session pending |

`k` is keep, so do not also bind vim-style `j`/`k` movement.

## Mouse

Everything also works with the mouse, except typing.

- A click on a row selects it, and opens it if the detail is not next to the list. Tabs, buttons, the keys in the last line and the cross of a box can be clicked too.
- A button acts when the mouse button is released on it, so the user can still move away.
- The wheel scrolls what is under the mouse and leaves the selected row as it is. The bars on the right border can be dragged.
- While a box is open, nothing below it reacts.
- The terminal cannot select text meanwhile, unless the user holds Shift, which works in most terminals. The help says so.

## Confirmations

- In the screen, `k` and `d` open a box. Esc, Cancel and the cross close it.
- Keep, in the screen: a box that names the project path, with the buttons Cancel and Keep all. Enter presses the one with the arrow, first Keep all; Tab and the arrow keys switch. Joe chose this on 2026-12-27 instead of typing `keep`.
- Text that was meant for the agent must not keep anything. So Keep all does nothing for the first 0.4 seconds, and any letter moves the arrow to Cancel.
- Keep, as text: the user types `keep`, under the list with the number of changes.
- Discard: cannot be undone, so the user types `discard` everywhere. In the screen, Enter or the button then does it. **[A]** In the text question, Enter, Ctrl-C or the end of the input leave the session pending, and anything else asks again.
- No changes: nothing is asked, and the session closes as discarded.
- Conflict: list the files that also changed outside the session, and say to move the user's version away. Keep is unavailable until then; the session stays pending. Where the user may only have deleted a file, or changed something else in a folder, ask once more instead.

## States to design

| State | What the user sees |
|---|---|
| No file changes | No screen. The session closes by itself |
| No commands, or not recorded | The commands view says which |
| Changes still being read | The list is complete when the screen opens. A diff says "Reading..." |
| Very large change set | Only the visible rows are read. The border says which rows are shown |
| Conflict | Text, after the screen has closed |
| Keep interrupted | Text, with the question whether to finish it |
| Events lost | A line above the list says what is missing |
| Background processes still running | Text, before the screen opens |

## Appearance

- The colours are in `theme.rs`, for a dark and a light background. The terminal's own background stays. A terminal that reports it in `COLORFGBG` gets the right set, others the dark one; `RECORDER_THEME=light` or `dark` decides otherwise.
- Terminals with 256 colours get the closest ones, and others the terminal's own 16. Respect `NO_COLOR`.
- Text on one of our backgrounds always has one of our colours. A test checks the contrast.
- Never rely on colour alone: `A`/`M`/`D`, `+`/`-`, `▸` for the selected row and `↵` for the button that Enter presses always carry the meaning.
- Usable at 80×24. Below 100 columns, show the list and diff one at a time.
- Without an interactive terminal, print the summary as plain text and leave the session pending.
- Escape control characters in file names and arguments before drawing them. The agent chooses those strings, and raw ones could alter the display.

## Wording

Always "keep" and "discard", never "commit", "apply" or "revert", which mean something else in Git. An error says what happened, whether the user's files were changed, and what to do next.
