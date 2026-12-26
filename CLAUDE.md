# Agent Flight Recorder

A Linux tool in Rust that records what an AI coding agent does and lets the user keep or discard its file changes.

Before any task, read `context/project-overview.md`, `context/progress-tracker.md` and `context/ai-workflow-rules.md`. Then read the file for the area you will touch:

- Design, storage, privileges: `context/architecture.md`
- Screens, keys, wording: `context/ui-context.md`
- Conventions, checks, tests: `context/code-standards.md`

Always:

- Test overlay mounts, keep and discard only on temporary directories, never on this folder or a real project.
- Never run `sudo` or `setcap`. Give Joe the command and the reason, and wait.
- Update `context/progress-tracker.md` when a task is finished.
