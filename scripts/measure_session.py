#!/usr/bin/env python3
"""Measure one real animation session in a PTY: pacing, writes, bytes, memory.

Complements scripts/benchmark_callgrind.sh, which counts the instructions of the
render path but never sleeps and never sees a terminal. This script runs the
release binary at its normal frame rate behind a PTY and reports what a terminal
on the other end experiences. It only relies on output arriving in one burst per
frame, not on the bytes inside it, so it can compare any two builds.

Linux only: write counts, CPU time and memory come from /proc.
"""

import argparse
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import sys
import termios
import time


class MeasureError(RuntimeError):
    """The session could not be measured."""


class Burst:
    """All output that arrived without a pause: one frame."""

    def __init__(self, now):
        self.first = now
        self.last = now
        self.reads = 0
        self.size = 0

    def add(self, now, size):
        self.last = now
        self.reads += 1
        self.size += size


def proc_counters(pid):
    """Write calls and on-CPU nanoseconds of the child so far."""
    io = dict(
        line.split(": ") for line in Path(f"/proc/{pid}/io").read_text().splitlines()
    )
    cpu_ns = Path(f"/proc/{pid}/schedstat").read_text().split()[0]
    return int(io["syscw"]), int(cpu_ns)


def proc_memory(pid):
    """Resident, proportional and anonymous memory of the child in kB."""
    fields = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]:
        name, value = line.split(":")
        fields[name] = int(value.split()[0])
    return fields["Rss"], fields["Pss"], fields["Anonymous"]


def spawn(binary, arguments, rows, columns, term):
    release_read, release_write = os.pipe()
    pid, master = pty.fork()
    if pid == 0:
        # Wait until the parent has set the window size.
        os.close(release_write)
        os.read(release_read, 1)
        os.close(release_read)
        environment = {**os.environ, "TERM": term, "NO_COLOR": ""}
        os.execve(binary, [binary, *arguments], environment)
    os.close(release_read)
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    os.write(release_write, b"1")
    os.close(release_write)
    return pid, master


def read_available(master):
    try:
        return os.read(master, 65536)
    except OSError as error:
        # Linux reports EIO once the child has closed its side.
        if error.errno == errno.EIO:
            return b""
        raise


def measure(binary, arguments, frames, delay_ms, rows, columns, term):
    arguments = ["--frames", str(frames), "--delay", str(delay_ms), *arguments]
    pid, master = spawn(binary, arguments, rows, columns, term)
    quiet_seconds = delay_ms / 1000 / 3
    bursts = []
    current = None
    start = end = memory = None

    try:
        while True:
            readable, _, _ = select.select([master], [], [], quiet_seconds)
            if readable:
                chunk = read_available(master)
                now = time.monotonic()
                if not chunk:
                    break
                if current is None:
                    current = Burst(now)
                current.add(now, len(chunk))
            elif current is not None:
                # The frame is out and the child sleeps until the next one.
                bursts.append(current)
                current = None
                if len(bursts) == 1:
                    start = proc_counters(pid)
                elif len(bursts) == frames - 1:
                    end = proc_counters(pid)
                    memory = proc_memory(pid)
    finally:
        os.close(master)
        _, status = os.waitpid(pid, 0)

    if status != 0:
        raise MeasureError(f"nyancat ended with wait status {status}")
    if current is not None:
        bursts.append(current)
    if len(bursts) != frames or end is None:
        raise MeasureError(f"saw {len(bursts)} separate frames, expected {frames}")
    return bursts, start, end, memory


def percentile(values, fraction):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(len(ordered) * fraction))]


def report(bursts, start, end, memory, delay_ms):
    intervals = [(b.first - a.first) * 1000 for a, b in zip(bursts, bursts[1:])]
    drift = (bursts[-1].first - bursts[0].first) * 1000 - delay_ms * len(intervals)
    # The first burst also enters the terminal modes and the last one also
    # leaves them, so per-frame figures come from the frames in between.
    inner = bursts[1:-1]
    sizes = [burst.size for burst in inner]
    spreads = [(burst.last - burst.first) * 1000 for burst in inner]
    writes = (end[0] - start[0]) / len(inner)
    cpu_us = (end[1] - start[1]) / 1000 / len(inner)
    rss, pss, anonymous = memory

    rows = [
        ("Steady", "Frame interval, median", f"{percentile(intervals, 0.5):.2f} ms"),
        ("Steady", "Frame interval, p99 / max",
         f"{percentile(intervals, 0.99):.2f} / {max(intervals):.2f} ms"),
        ("Steady", f"Behind schedule after {len(bursts)} frames", f"{drift:+.1f} ms"),
        ("Smooth", "write(2) calls per frame", f"{writes:.2f}"),
        ("Smooth", "Terminal reads per frame",
         f"{sum(burst.reads for burst in inner) / len(inner):.2f}"),
        ("Smooth", "First to last byte of a frame, p99", f"{percentile(spreads, 0.99):.3f} ms"),
        ("Small", "Bytes per frame, average / max",
         f"{sum(sizes) / len(sizes):.0f} / {max(sizes)}"),
        ("Small", "CPU time per frame", f"{cpu_us:.0f} us"),
        ("Small", "Memory: resident / proportional / anonymous",
         f"{rss} / {pss} / {anonymous} kB"),
    ]
    print("| Goal | Measurement | Value |")
    print("| :--- | :--- | ---: |")
    for goal, name, value in rows:
        print(f"| {goal} | {name} | {value} |")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", nargs="?", default="target/release/nyancat")
    parser.add_argument("--frames", type=int, default=200)
    parser.add_argument("--delay", type=int, default=90, help="milliseconds")
    parser.add_argument("--size", default="80x24", help="terminal size, COLUMNSxROWS")
    parser.add_argument("--term", default="xterm-256color")
    parser.add_argument("arguments", nargs="*", help="extra nyancat arguments, after --")
    options = parser.parse_args()
    if options.frames < 3 or options.delay < 15:
        parser.error("needs at least 3 frames and a delay of 15 ms")
    columns, rows = map(int, options.size.split("x"))
    binary = str(Path(options.binary).resolve())

    result = measure(
        binary, options.arguments, options.frames, options.delay, rows, columns, options.term
    )
    print(f"# Session Measurement ({options.size}, {options.term}, {options.delay} ms)")
    print()
    report(*result, options.delay)


if __name__ == "__main__":
    try:
        main()
    except MeasureError as error:
        print(f"measurement failed: {error}", file=sys.stderr)
        sys.exit(1)
