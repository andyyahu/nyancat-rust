#!/usr/bin/env sh
set -eu

# Prints the CHANGELOG entry for the version in Cargo.toml. It becomes the text
# of the GitHub release, so it is written to read well as Markdown once the
# indentation is gone.

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

# An entry is a line with nothing but the version, and the indented lines below.
NOTES=$(awk -v version="$VERSION" '
    /^[^ ]/ { wanted = ($0 == version); next }
    wanted { sub(/^    /, ""); print }
' CHANGELOG)

if [ -z "$NOTES" ]; then
    echo "CHANGELOG has no entry for version $VERSION" >&2
    exit 1
fi

printf '%s\n' "$NOTES"
