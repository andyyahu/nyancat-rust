#!/usr/bin/env sh
set -eu

# Prints the target release artifacts are built for on this machine.
#
# On Linux that is musl, which Rust links statically: the binary then needs
# nothing from the system it lands on, where a glibc build would need at least
# the glibc of the machine that happened to build it. Other systems have no
# such choice and use the host target.

rustc -vV | sed -n 's/^host: //p' | sed 's/-linux-gnu/-linux-musl/'
