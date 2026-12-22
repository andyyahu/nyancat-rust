#!/usr/bin/env sh
set -eu

# Runs every command whose output is pinned under tests/golden/ and writes the
# results to a directory. This is the only place those commands are defined:
# update_goldens.sh writes them into the repository, release_check.sh and the
# macOS CI job write them elsewhere and compare.
#
# usage: scripts/golden_outputs.sh BINARY OUTPUT_DIR

BIN=$1
OUT=$2

# The command the systemd unit runs, read from the unit itself. README.md
# installs the binary to this path, so another one would not be found.
exec_start=$(sed -n 's/^ExecStart=//p' systemd/nyancat@.service)
case $exec_start in
    "/usr/bin/nyancat "*) service_args=${exec_start#/usr/bin/nyancat } ;;
    *)
        echo "systemd/nyancat@.service does not start /usr/bin/nyancat: $exec_start" >&2
        exit 1
        ;;
esac

# Local runs get a fixed terminal type. Telnet runs get a client that says
# nothing but stays, whatever stdin this script has: a named pipe that is open
# for writing as well never ends.
on_xterm() {
    env NO_COLOR= TERM=xterm-256color "$BIN" "$@"
}
for_silent_client() {
    "$BIN" "$@" <> "$silence"
}

mkdir -p "$OUT"
silence_dir=$(mktemp -d "${TMPDIR:-/tmp}/nyancat-silent-client.XXXXXX")
trap 'rm -rf "$silence_dir"' EXIT HUP INT TERM
silence="$silence_dir/silence"
mkfifo "$silence"

# What users see: title, screen entry, intro, counter and restore included.
on_xterm --frames 1 > "$OUT/default.out"
# shellcheck disable=SC2086 # the unit's arguments are separate words
for_silent_client $service_args --frames 1 > "$OUT/telnet-service.out"

# Frames without the session around them.
on_xterm --frames 1 --no-title --no-clear --no-counter > "$OUT/normal.out"
on_xterm --truecolor --frames 1 --no-title --no-clear --no-counter > "$OUT/truecolor.out"
on_xterm --frames 1 --width 40 --height 24 --no-title --no-clear --no-counter > "$OUT/crop.out"
on_xterm --benchmark --frames 3 --no-title --no-clear --no-counter > "$OUT/benchmark.out" 2> /dev/null
for_silent_client --telnet --skip-intro --frames 1 --no-title --no-clear --no-counter > "$OUT/telnet.out"
