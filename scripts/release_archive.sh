#!/usr/bin/env sh
set -eu

manifest_value() {
    sed -n "s/^$1 = \"\\(.*\\)\"/\\1/p" Cargo.toml | head -n 1
}

NAME=$(manifest_value name)
VERSION=$(manifest_value version)
TARGET=$(scripts/release_target.sh)
DIST=${DIST_DIR:-target/dist}
ARCHIVE_ROOT="$NAME-v$VERSION-$TARGET"
ARCHIVE="$DIST/$ARCHIVE_ROOT.tar.gz"

if [ -z "$NAME" ] || [ -z "$VERSION" ] || [ -z "$TARGET" ]; then
    echo "could not read package name, version, or release target" >&2
    exit 1
fi

cargo build --release --locked --target "$TARGET"

mkdir -p "$DIST"
STAGING_PARENT=$(mktemp -d "$DIST/.staging.XXXXXX")
trap 'rm -rf "$STAGING_PARENT"' EXIT HUP INT TERM
STAGING="$STAGING_PARENT/$ARCHIVE_ROOT"

mkdir -p \
    "$STAGING/bin" \
    "$STAGING/licenses" \
    "$STAGING/share/man/man1" \
    "$STAGING/systemd"

cp "target/$TARGET/release/$NAME" "$STAGING/bin/$NAME"
cp Cargo.lock Cargo.toml CHANGELOG LICENSE README.md "$STAGING/"
# Next to README.md, which links to them.
cp ARCHITECTURE.md RELEASE_CHECKLIST.md ROADMAP.md "$STAGING/"
# The binary has musl and Rust's standard library linked in, and their licenses
# ask for the notices to go along. The toolchain brings its own; licenses/ has
# musl's and those of the crates in the standard library that Rust's leaves out.
RUST_DOC=$(rustc --print sysroot)/share/doc/rust
cp licenses/*.txt "$STAGING/licenses/"
cp "$RUST_DOC/COPYRIGHT-library.html" "$STAGING/licenses/rust-std.html"
cp "$RUST_DOC/licenses/MIT.txt" "$STAGING/licenses/rust-std-MIT.txt"
cp "$RUST_DOC/licenses/Unicode-3.0.txt" "$STAGING/licenses/rust-std-Unicode-3.0.txt"
cp nyancat.1 "$STAGING/share/man/man1/nyancat.1"
cp systemd/nyancat.socket systemd/nyancat@.service "$STAGING/systemd/"

tar -C "$STAGING_PARENT" -czf "$ARCHIVE" "$ARCHIVE_ROOT"

printf 'release archive: %s\n' "$ARCHIVE"
