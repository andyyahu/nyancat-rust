#!/usr/bin/env python3
"""Measure the original C nyancat and ours side by side, in the same kind of terminal.

The original no longer changes. A comparison with our own last version says what
the last change did; the distance to a fixed point says what the design is worth.
It is a baseline for cost alone, and says nothing about what is right.

It is built from this repository's own history, optimized, which its Makefile
does not do. Both programs play at the same time, so they share whatever else the
machine is doing. Numbers are medians over the rounds.

Linux only, and needs git, a C compiler and valgrind. Not part of the gate.
"""

import argparse
import multiprocessing
import os
from pathlib import Path
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile

# Keep the import below from leaving a cache in scripts/.
sys.dont_write_bytecode = True

import measure_session
from measure_session import MeasureError

# Release 1.5.2, the last one. By commit, so that it does not depend on a tag.
ORIGINAL = "19f7dcac57bee416f714035947b41df3a76c73a4"
# The pace the original has built in, and our default.
DELAY_MS = 90
# Both on the same picture of the loop, and both past everything done only once.
COUNTED_FRAMES = (12, 84)


def run(*command, **options):
    try:
        return subprocess.run(command, check=True, stdout=subprocess.PIPE, **options).stdout
    except subprocess.CalledProcessError as error:
        raise MeasureError(f"{command[0]} ended with status {error.returncode}") from None


def build_original(directory, compiler, flags):
    known = subprocess.run(["git", "cat-file", "-e", ORIGINAL], stderr=subprocess.DEVNULL)
    if known.returncode != 0:
        raise MeasureError(
            f"commit {ORIGINAL[:7]} is not here; a shallow clone needs git fetch --unshallow"
        )
    source = run("git", "archive", ORIGINAL, "src")
    run("tar", "-x", "-C", directory, input=source)
    binary = f"{directory}/original"
    run(compiler, "-std=c99", "-w", *flags, f"{directory}/src/nyancat.c", "-o", binary)
    return binary


def build_ours():
    target = run("scripts/release_target.sh", text=True).strip()
    run("cargo", "build", "--release", "--locked", "--quiet", "--target", target)
    return f"target/{target}/release/nyancat"


def play(binary, frames, rows, columns, term):
    result = measure_session.measure(binary, [], frames, DELAY_MS, rows, columns, term)
    return measure_session.summarize(*result, DELAY_MS)


def count_instructions(binary, frames, rows, columns, term):
    with tempfile.NamedTemporaryFile("r", prefix="nyancat-callgrind-log.") as log:
        pid, master = measure_session.spawn(
            shutil.which("valgrind"),
            ["--tool=callgrind", "--callgrind-out-file=/dev/null", f"--log-file={log.name}",
             binary, "--frames", str(frames)],
            rows, columns, term,
        )
        while measure_session.read_available(master):
            pass
        os.close(master)
        _, status = os.waitpid(pid, 0)
        total = re.search(r"I\s+refs:\s+([\d,]+)", log.read())
    if status != 0 or total is None:
        raise MeasureError(f"no instruction count for {binary}, wait status {status}")
    return int(total[1].replace(",", ""))


def median_rows(rounds):
    for same in zip(*rounds):
        goal, name, form, _ = same[0]
        yield goal, name, form, [statistics.median(n) for n in zip(*(row[3] for row in same))]


def compare(binaries, options, rows, columns):
    terminal = rows, columns, options.term
    first, last = COUNTED_FRAMES
    with multiprocessing.Pool(4) as pool:
        rounds = [
            pool.starmap(play, [(binary, options.frames, *terminal) for binary in binaries])
            for _ in range(options.rounds)
        ]
        # Counting does not depend on the time, so these need not wait for each other.
        counts = pool.starmap(
            count_instructions,
            [(binary, frames, *terminal) for binary in binaries for frames in COUNTED_FRAMES],
        )

    table = []
    for side, binary in enumerate(binaries):
        short, long = counts[2 * side : 2 * side + 2]
        per_frame = (long - short) / (last - first)
        table.append([
            ("Fast", "Instructions per frame", "{:,.0f}", (per_frame,)),
            ("Fast", "Instructions before that, once", "{:,.0f}", (short - first * per_frame,)),
            *median_rows([sides[side] for sides in rounds]),
            ("Small", "Program file", "{:,.0f} kB", (os.path.getsize(binary) / 1000,)),
        ])
    return zip(*table)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", nargs="?", help="ours; default: build what a release ships")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--frames", type=int, default=150)
    parser.add_argument("--size", default="80x24", help="terminal size, COLUMNSxROWS")
    parser.add_argument("--term", default="xterm-256color")
    parser.add_argument("--cflags", default="-O2 -s", help="how $CC builds the original")
    options = parser.parse_args()
    if options.frames < 3 or options.rounds < 1:
        parser.error("needs at least 3 frames and 1 round")
    columns, rows = map(int, options.size.split("x"))
    compiler = os.environ.get("CC", "cc")
    for tool in "git", compiler, "valgrind":
        if shutil.which(tool) is None:
            raise MeasureError(f"{tool} is required")

    with tempfile.TemporaryDirectory(prefix="nyancat-original.") as directory:
        original = build_original(directory, compiler, shlex.split(options.cflags))
        ours = str(Path(options.binary or build_ours()).resolve())
        table = compare([original, ours], options, rows, columns)

    print(f"# Against The Original ({options.size}, {options.term}, {compiler} {options.cflags})")
    print()
    print("| Goal | Measurement | Original 1.5.2 | Ours |")
    print("| :--- | :--- | ---: | ---: |")
    for original, ours in table:
        goal, name, form, numbers = original
        print(f"| {goal} | {name} | {form.format(*numbers)} | {form.format(*ours[3])} |")


if __name__ == "__main__":
    try:
        main()
    except MeasureError as error:
        print(f"measurement failed: {error}", file=sys.stderr)
        sys.exit(1)
