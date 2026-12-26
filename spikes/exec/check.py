#!/usr/bin/env python3
"""Checks the exec spike against commands whose exact list is known in advance.

Run without root, after `setcap`. Works only in a new temporary directory.
Usage: check.py [basic] [flood] [build] [small-ring]   (default: all)
"""

import ast
import collections
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SPIKE = os.path.join(HERE, "target/debug/exec-spike")
OVERLAY = os.path.join(HERE, "../overlay/target/debug/overlay-spike")
FLOOD = 20000
SOURCES = 1200

Exec = collections.namedtuple("Exec", "time pid parent flags cwd file total args")
failures = 0


def check(name, good, detail=""):
    global failures
    failures += not good
    print(f"  {'ok  ' if good else 'FAIL'} {name}{'' if good else f': {detail}'}")


def text(field):
    # Rust's `escape_ascii` output is a valid Python bytes literal.
    return ast.literal_eval(f'b"{field}"')


def record(work, name, command, options=(), **kwargs):
    log = os.path.join(work, f"{name}.log")
    start = time.monotonic()
    done = subprocess.run(
        [SPIKE, *options, log, *command], stderr=subprocess.PIPE, stdout=subprocess.PIPE, **kwargs
    )
    seconds = time.monotonic() - start
    message = done.stderr.decode(errors="replace")
    summary = [l for l in message.splitlines() if "kernel saw" in l]
    if not summary:
        sys.exit(f"the spike failed ({done.returncode}):\n{message}")
    numbers = [int(n) for n in re.findall(r"=(\d+)", summary[0])]
    keys = "forks execs exits got_execs got_exits lost lost_children running".split()
    stats = dict(zip(keys, numbers))
    execs, exits = [], []
    with open(log) as lines:
        for line in lines:
            kind, *rest = line.rstrip("\n").split("\t")
            if kind == "exec":
                head, strings = [int(x) for x in rest[:4]], rest[4:]
                execs.append(
                    Exec(*head, text(strings[0]), text(strings[1]), int(strings[2]),
                         [text(a) for a in strings[3:]])
                )
            else:
                exits.append([int(x) for x in rest])
    print(f"{name}: {seconds:.1f} s, exit {done.returncode}, {stats}")
    return done, message, stats, execs, exits


def nothing_lost(stats):
    check("no lost events or children", stats["lost"] == stats["lost_children"] == 0, stats)
    check("every event the kernel saw arrived",
          (stats["execs"], stats["exits"]) == (stats["got_execs"], stats["got_exits"]), stats)
    check("every process that started also ended",
          stats["exits"] == stats["forks"] + 1 and stats["running"] == 0, stats)


def basic(work):
    deep = os.path.join(work, "a b", "ünï", *["d%02d" % i for i in range(20)])
    os.makedirs(deep)
    script = os.path.join(work, "script.sh")
    with open(script, "w") as f:
        f.write("#!/bin/sh\nexit 3\n")
    os.chmod(script, 0o755)
    big = "x" * 40000
    shell = r"""
        /bin/true "two words" "" "tab	quote\"" "back\\slash"
        cd "$1" && /bin/true deep
        cd / && /bin/true root
        cd /proc/self && /bin/true other-mount
        "$2" from-script
        /bin/true "$3" after-big
        /bin/sh -c 'kill -9 $$'
        python3 -I -c 'import threading,subprocess
t=[threading.Thread(target=subprocess.run,args=(["/bin/true","thread%d"%i],)) for i in range(8)]
[x.start() for x in t]; [x.join() for x in t]'
        setsid /bin/sh -c 'sleep 0.3; /bin/true orphan' &
        exit 5
    """
    outside = subprocess.Popen(
        ["sh", "-c", "for i in $(seq 200); do /bin/true outside-the-tree; done"]
    )
    done, message, stats, execs, exits = record(
        work, "basic", ["sh", "-c", shell, "sh", deep, script, big], cwd=work
    )
    outside.wait()
    nothing_lost(stats)
    check("exit status is passed on", done.returncode == 5, done.returncode)
    sets = re.findall(r"Cap(?:Prm|Eff): (\w+)", message)
    wanted = f"{(1 << 38) | (1 << 39):016x}"
    check("only CAP_PERFMON and CAP_BPF at start", sets[:2] == [wanted] * 2, sets)
    check("no capabilities once attached", sets[2:] == [f"{0:016x}"] * 2, sets)

    by_arg = {e.args[1]: e for e in execs if len(e.args) > 1 and e.args[0] == b"/bin/true"}
    here = os.fsencode(work)
    check("arguments are exact",
          by_arg[b"two words"].args[1:] == [b"two words", b"", b'tab\tquote"', b"back\\slash"],
          by_arg[b"two words"])
    check("working directory", by_arg[b"two words"].cwd == here, by_arg[b"two words"].cwd)
    check("deep, non-ASCII working directory", by_arg[b"deep"].cwd == os.fsencode(deep),
          by_arg[b"deep"].cwd)
    check("root as working directory", by_arg[b"root"].cwd == b"/", by_arg[b"root"].cwd)
    check("working directory on another mount",
          re.fullmatch(rb"/proc/\d+", by_arg[b"other-mount"].cwd), by_arg[b"other-mount"].cwd)
    script_runs = [e for e in execs if b"from-script" in e.args]
    check("script with an interpreter line",
          len(script_runs) == 1 and script_runs[0].file == os.fsencode(script), script_runs)
    cut = [e for e in execs if e.args[1:] and e.args[1].startswith(b"xxx")]
    check("long arguments are cut and flagged",
          len(cut) == 1 and cut[0].flags & 1 and cut[0].total > 40000
          and sum(len(a) + 1 for a in cut[0].args) >= 16383, [(e.flags, e.total) for e in cut])
    check("nothing else is flagged", all(not e.flags for e in execs if e.total < 16384))
    check("commands started from threads", all(b"thread%d" % i in by_arg for i in range(8)))
    check("a detached grandchild is still followed", b"orphan" in by_arg)
    check("processes outside the tree are ignored", b"outside-the-tree" not in by_arg)
    statuses = {pid: status for _, pid, _, status in exits}
    check("exit code of a script", statuses[script_runs[0].pid] == 3 << 8)
    check("death by signal", 9 in statuses.values())


def overlay(work):
    if not os.path.exists(OVERLAY):
        print("overlay: skipped, the overlay spike is not built")
        return
    project = os.path.join(work, "project")
    os.makedirs(os.path.join(project, "sub"))
    command = [OVERLAY, project, os.path.join(work, "state"), "sh", "-c",
               "cd sub && /bin/true in-overlay"]
    done, _, stats, execs, _ = record(work, "overlay", command)
    nothing_lost(stats)
    found = [e.cwd for e in execs if b"in-overlay" in e.args]
    check("project path seen from inside the overlay",
          found == [os.fsencode(os.path.join(project, "sub"))], found)


def flood(work):
    command = f"seq {FLOOD} | xargs -P 16 -n 1 /bin/true"
    _, _, stats, execs, _ = record(work, "flood", ["sh", "-c", command])
    nothing_lost(stats)
    seen = collections.Counter(int(e.args[1]) for e in execs if e.args[0] == b"/bin/true")
    check(f"each of {FLOOD} commands appears exactly once",
          seen == collections.Counter(range(1, FLOOD + 1)), f"{len(seen)} distinct")


def make_project(work, name):
    project = os.path.join(work, name)
    os.makedirs(project)
    for i in range(SOURCES):
        with open(os.path.join(project, f"f{i}.c"), "w") as f:
            f.write(f"#include <stdio.h>\nint f{i}(int x) {{ return printf(\"%d\", x + {i}); }}\n")
    with open(os.path.join(project, "Makefile"), "w") as f:
        f.write("OBJ := $(patsubst %.c,%.o,$(wildcard *.c))\nlib.a: $(OBJ)\n\tar rcs $@ $(OBJ)\n"
                "%.o: %.c\n\tgcc -c -o $@ $<\n")
    return project


def build(work):
    project = make_project(work, "build-project")
    _, _, stats, execs, _ = record(work, "build", ["make", "-s", "-j16"], cwd=project)
    nothing_lost(stats)
    for program in (b"gcc", b"cc1", b"as"):
        names = collections.Counter()
        for e in execs:
            if os.path.basename(e.args[0]) == program:
                names.update(set(re.findall(rb"\bf(\d+)\.[co]\b", b" ".join(e.args))))
        check(f"one {program.decode()} per source file",
              names == collections.Counter(b"%d" % i for i in range(SOURCES)),
              f"{len(names)} of {SOURCES}")
    check("working directory of every step",
          {e.cwd for e in execs} == {os.fsencode(project)}, {e.cwd for e in execs})


def small_ring(work):
    """With too little room, events must be lost, and the count must say so."""
    command = "seq 3000 | xargs -P 16 -n 1 /bin/true"
    _, _, stats, execs, _ = record(work, "small-ring", ["sh", "-c", command],
                                   options=["--ring-bytes", "4096"])
    missing = stats["execs"] + stats["exits"] - stats["got_execs"] - stats["got_exits"]
    check("some events were lost", stats["lost"] > 0, stats)
    check("the lost count matches the missing events", stats["lost"] == missing, stats)


def main():
    parts = {"basic": [basic, overlay], "flood": [flood], "build": [build],
             "small-ring": [small_ring]}
    for name in sys.argv[1:] or parts:
        for part in parts[name]:
            with tempfile.TemporaryDirectory(prefix="exec-spike-") as work:
                part(os.path.realpath(work))
                # The kernel leaves this overlay directory unreadable.
                inner = os.path.join(work, "state/work/work")
                if os.path.exists(inner):
                    os.chmod(inner, 0o700)
    print("all checks passed" if not failures else f"{failures} checks FAILED")
    sys.exit(bool(failures))


if __name__ == "__main__":
    main()
