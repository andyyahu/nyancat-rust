#!/usr/bin/env python3
"""Leave nyancat in every way a local user can and check what it hands back.

nyancat runs as the job of a minimal job-control shell on its own PTY, so keys
reach it the way a user's do: through the kernel's terminal driver. What it
writes is read into a model of the terminal modes it borrows. Whichever way it
is left, the model has to end up as it was before the start.
"""

import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import resource
import select
import signal
import struct
import sys
import termios
import time


ROWS = 24
COLUMNS = 80
TIMEOUT_SECONDS = 5.0
QUIET_SECONDS = 0.3

CTRL_C = b"\x03"
CTRL_BACKSLASH = b"\x1c"

CONTROL_SEQUENCE = re.compile(rb"\x1b\[([0-9;?]*)([@-~])")
SET_TITLE = re.compile(rb"\x1b\]0;([^\x07]*)\x07")


class SmokeFailure(RuntimeError):
    """A failed PTY smoke-test assertion."""


class Modes:
    """What a program can leave behind on a terminal, read from its output."""

    def __init__(self, output=b""):
        self.alternate_screen = False
        self.cursor_visible = True
        self.colored = False
        self.title = b"shell"
        self.saved_titles = []

        position = 0
        while (position := output.find(b"\x1b", position)) >= 0:
            if sequence := CONTROL_SEQUENCE.match(output, position):
                self.apply(*sequence.groups())
            elif sequence := SET_TITLE.match(output, position):
                self.title = sequence[1]
            elif len(output) - position < 64:
                break  # Still arriving.
            else:
                raise SmokeFailure(f"unexpected sequence {output[position:position + 64]!r}")
            position = sequence.end()

    def apply(self, parameters, final):
        if final == b"m":
            self.colored = parameters not in (b"", b"0")
        elif final == b"t":
            if parameters == b"22;0":
                self.saved_titles.append(self.title)
            elif parameters == b"23;0" and self.saved_titles:
                self.title = self.saved_titles.pop()
            else:
                raise SmokeFailure(f"unexpected window operation {parameters!r}")
        elif final in b"hl":
            enabled = final == b"h"
            if parameters == b"?1049":
                self.alternate_screen = enabled
            elif parameters == b"?25":
                self.cursor_visible = enabled
            else:
                raise SmokeFailure(f"unexpected mode {parameters!r}")

    def __eq__(self, other):
        return vars(self) == vars(other)

    def __repr__(self):
        return repr(vars(self))


UNTOUCHED = Modes()


class Shell:
    """The outside of the PTY, with a shell and its one job on the inside."""

    def __init__(self, binary, *arguments):
        self.output = bytearray()
        self.statuses = bytearray()
        self.statuses_read, statuses_write = os.pipe()
        self.pid, self.master = pty.fork()
        if self.pid == 0:
            try:
                run_job(statuses_write, [str(binary), *arguments])
            finally:
                os._exit(126)
        os.close(statuses_write)
        self.open = [self.master, self.statuses_read]

    def __enter__(self):
        return self

    def __exit__(self, *_):
        # Hangs up on whatever is left.
        os.close(self.master)
        os.close(self.statuses_read)
        os.waitpid(self.pid, 0)

    def read(self, timeout):
        """Takes in what arrives next and reports whether anything did."""
        readable, _, _ = select.select(self.open, [], [], timeout)
        for fd in readable:
            try:
                chunk = os.read(fd, 65536)
            except OSError as error:
                # Linux reports EIO once nobody has the PTY open any more.
                if error.errno != errno.EIO:
                    raise
                chunk = b""
            if not chunk:
                self.open.remove(fd)
            elif fd == self.master:
                self.output += chunk
            else:
                self.statuses += chunk
        return bool(readable)

    def wait_until(self, condition, description):
        deadline = time.monotonic() + TIMEOUT_SECONDS
        while not condition():
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not self.open:
                raise SmokeFailure(
                    f"no sign of {description}; {self.modes()}, "
                    f"output tail: {bytes(self.output[-200:])!r}"
                )
            self.read(remaining)

    def wait_for_status(self):
        """The next wait status of the job, once its output has arrived too."""
        self.wait_until(lambda: len(self.statuses) >= 4, "the job to stop or end")
        (status,) = struct.unpack("i", self.statuses[:4])
        del self.statuses[:4]
        while self.open and self.read(QUIET_SECONDS):
            pass
        return status

    def modes(self):
        return Modes(self.output)

    def type(self, keys):
        os.write(self.master, keys)


def run_job(statuses, command):
    """The shell: starts its job in the foreground and reports what became of it."""
    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLUMNS, 0, 0))
    # Lets a background process hand the terminal around.
    signal.signal(signal.SIGTTOU, signal.SIG_IGN)
    # Python ignores this one, and an ignored signal would stay so in the job.
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)

    job = os.fork()
    if job == 0:
        os.setpgid(0, 0)
        os.tcsetpgrp(0, os.getpid())
        signal.signal(signal.SIGTTOU, signal.SIG_DFL)
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        environment = {**os.environ, "TERM": "xterm-256color", "NO_COLOR": ""}
        os.execve(command[0], command, environment)

    _, status = os.waitpid(job, os.WUNTRACED)
    os.tcsetpgrp(0, os.getpid())
    os.write(statuses, struct.pack("i", status))
    os._exit(0)


def describe(status):
    if os.WIFSTOPPED(status):
        return f"stopped by {signal.Signals(os.WSTOPSIG(status)).name}"
    if os.WIFSIGNALED(status):
        return f"ended by {signal.Signals(os.WTERMSIG(status)).name}"
    return f"exited with {os.WEXITSTATUS(status)}"


def expect_status(shell, expected):
    actual = describe(shell.wait_for_status())
    if actual != expected:
        raise SmokeFailure(f"nyancat {actual}, not {expected}")


def expect_running(shell):
    """Waits until the animation has taken everything it borrows."""

    def taken():
        modes = shell.modes()
        return (
            modes.alternate_screen
            and not modes.cursor_visible
            and modes.title != UNTOUCHED.title
        )

    shell.wait_until(taken, "nyancat to take the terminal")


def expect_untouched(shell):
    if shell.modes() != UNTOUCHED:
        raise SmokeFailure(
            f"the terminal was handed back with {shell.modes()}; "
            f"output tail: {bytes(shell.output[-200:])!r}"
        )


def frame_limit(binary):
    with Shell(binary, "--frames", "2") as shell:
        expect_status(shell, "exited with 0")
        expect_untouched(shell)


def ctrl_c(binary):
    with Shell(binary) as shell:
        expect_running(shell)
        shell.type(CTRL_C)
        expect_status(shell, "ended by SIGINT")
        expect_untouched(shell)


def ctrl_backslash(binary):
    with Shell(binary) as shell:
        expect_running(shell)
        shell.type(CTRL_BACKSLASH)
        expect_status(shell, "ended by SIGQUIT")
        expect_untouched(shell)


WAYS_TO_LEAVE = [frame_limit, ctrl_c, ctrl_backslash]


def main():
    if len(sys.argv) > 2:
        raise SmokeFailure(f"usage: {Path(sys.argv[0]).name} [nyancat-binary]")

    binary = Path(sys.argv[1] if len(sys.argv) == 2 else "target/release/nyancat").resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise SmokeFailure(f"nyancat binary is not executable: {binary}")

    for leave in WAYS_TO_LEAVE:
        try:
            leave(binary)
        except SmokeFailure as error:
            raise SmokeFailure(f"{leave.__name__}: {error}") from error
    print(f"PTY leave smoke passed ({', '.join(leave.__name__ for leave in WAYS_TO_LEAVE)})")


if __name__ == "__main__":
    try:
        main()
    except SmokeFailure as error:
        print(f"PTY leave smoke failed: {error}", file=sys.stderr)
        sys.exit(1)
