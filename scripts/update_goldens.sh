#!/usr/bin/env sh
set -eu

# Regenerates the committed output baselines: the byte-exact outputs under
# tests/golden/ and the animation baseline that `cargo test` checks. Run this
# when an output change is intentional, then review the resulting git diff to
# confirm that only what you meant to change has changed.

if [ -z "${NYANCAT_BIN:-}" ]; then
    cargo build --release --locked
    BIN=target/release/nyancat
else
    BIN=$NYANCAT_BIN
    if [ ! -x "$BIN" ]; then
        echo "NYANCAT_BIN is not executable: $BIN" >&2
        exit 1
    fi
fi

scripts/golden_outputs.sh "$BIN" tests/golden
NYANCAT_WRITE_ANIMATION_BASELINE="$PWD/tests/animation_baseline.txt" \
    cargo test --quiet --locked animation_matches_the_committed_baseline > /dev/null

echo "updated tests/golden and tests/animation_baseline.txt"
