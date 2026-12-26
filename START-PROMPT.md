# First prompt

Read all six files in `context/`. They hold the goal, design, rules and current status. Items marked **[A]** are assumptions: follow them, and tell me when one turns out to be wrong.

Do milestone M0 only: small throwaway experiments that show whether the risky parts work on this machine. Do not build the real tool yet.

Work in this order, and stop for my reply after each step:

1. **Check the machine.** Report the kernel, whether `/sys/kernel/btf/vmlinux` exists, the Landlock ABI, and which of these are installed: Git, a C linker, stable Rust, nightly Rust with `rust-src`, `bpf-linker`, Claude Code. List what is missing with the install commands, and ask me before installing anything.
2. **Create the repository.** Run `git init` here if it is not already a repository, add a Rust `.gitignore`, and commit the existing files. Do not create a remote or push.
3. **Overlay spike.** In `spikes/overlay/`, write a small Rust program that runs a given command with overlayfs mounted over a given directory, in a new user and mount namespace, without root. In a temporary directory, make it create, edit, delete and rename files. Show that the real directory is unchanged and that the upper directory holds the changes.
4. **Claude Code in the overlay.** Give me the exact command to run in a second terminal that starts Claude Code through the spike on a temporary test project, and tell me what to try and what to look for. I will report back.
5. **eBPF spike.** In `spikes/exec/`, write a small Aya program that records each executed command with its arguments and working directory, for one process tree only. Give me the `sudo setcap` command for `cap_bpf,cap_perfmon` to run myself. Then check that those two capabilities are enough, and that no events are lost during a large parallel build.

After each step, tell me what you ran, what happened, and what you could not test. Write the result into `context/architecture.md` and tick it in `context/progress-tracker.md`. If something fails, explain why and suggest a change to the design before you work around it.

Start with step 1.
