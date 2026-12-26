# AI workflow rules

Rules for any AI agent working on this repository. **[A]** Proposed; Joe can change any of them.

## Before starting

1. Read `project-overview.md` and `progress-tracker.md`, then the file for the area you will touch.
2. Work on the current milestone only. Put other ideas in the tracker, not in the code.
3. If the task contradicts these files, say so before writing code.

## While working

- One task per change. Do not refactor nearby code along the way.
- Do not settle an open question or a **[A]** item silently. Ask, or take the documented assumption and say that you did.
- Check kernel, Aya and Landlock behaviour against current docs or a small experiment. Training knowledge of these is often out of date. Record what you tested and on which kernel.
- Do not add a dependency, change a data format or widen the helper's privileges without Joe's agreement.

## Safety on the machine

- Test `keep`, `discard` and overlay mounts only on temporary directories, never on this repository or a real project.
- Do not run `sudo` or `setcap`, change sysctls or edit AppArmor profiles. Give Joe the command and the reason.
- Never weaken a safety check, skip a test or loosen an assertion to get a pass.

## Finishing

A task is done when:

- The checks in `code-standards.md` pass, and the output was actually seen.
- New behaviour has a test. If something could not be tested here, such as eBPF without capabilities, say exactly what was not run.
- `progress-tracker.md` is updated, and any context file the change made wrong is corrected in the same change.

Report what changed, what was verified, and what was not.

## Which file to update

| Change | File |
|---|---|
| Scope or milestones | `project-overview.md` |
| Design, storage, privileges | `architecture.md` |
| Screens, keys, wording | `ui-context.md` |
| Conventions or tooling | `code-standards.md` |
| Status, decisions, questions | `progress-tracker.md` |

Joe approves changes to scope. If two files disagree, `project-overview.md` wins on scope and `architecture.md` on design; fix the other one.
