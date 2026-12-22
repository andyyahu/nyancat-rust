# 🐱 Nyancat - Rust Edition

> A fast, colorful Nyancat animation for your terminal, written in Rust.

[![License](https://img.shields.io/badge/license-NCSA-blue.svg)](LICENSE)
[![CI](https://github.com/andyyahu/nyancat-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/andyyahu/nyancat-rust/actions/workflows/ci.yml)

![Nyancat](https://nyancat.dakko.us/nyancat.png)

## ✨ Features

- **Fast, steady, smooth and small** - Performance is a design goal of its own, tracked in [instructions per frame](ARCHITECTURE.md#performance)
- **Terminal rendering** - Works in any ANSI-compatible terminal
- **TrueColor support** - Optional 24-bit high-definition rendering mode
- **Benchmark mode** - Zero-delay rendering for performance testing
- **Telnet mode** - Share Nyancat over the network through socket activation or inetd; the animation reflows live when the client window resizes
- **Linux first** - Linux is the supported platform, and releases come as a Linux binary. CI also builds and tests on macOS; the code has entries for the BSDs, but nobody has run it there. A platform it does not know refuses to compile instead of misbehaving
- **Zero dependencies** - No external crates, and the Linux release is a static binary that needs nothing from your system

## 🚀 Quick Start

### Build and Run

```bash
# Build the release version
cargo build --release

# Run the animation
./target/release/nyancat
```

Or run directly with Cargo:

```bash
cargo run --release
```

### Serve over telnet

The included systemd socket listens on TCP port 23 on all interfaces by default, and telnet traffic is unencrypted. Before enabling it, bind `ListenStream` to a trusted interface (such as `127.0.0.1:23`) or restrict TCP/23 with your firewall.

```bash
# The -t flag speaks telnet over stdin/stdout; it does not open a listening port.
# Use the included systemd socket files, xinetd, or openbsd-inetd for network access.
sudo cp target/release/nyancat /usr/bin/nyancat
sudo cp systemd/nyancat.socket systemd/nyancat@.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now nyancat.socket
```

In an unpacked release the program is `bin/nyancat` instead of `target/release/nyancat`; the rest is the same.

Then connect with:

```bash
telnet localhost 23
```

Press `q` or Ctrl-C to leave; the server then clears the screen before it closes the connection. After closing the connection from the client side (`^]` then `quit`) the last picture stays on the screen until you clear it. Either way your terminal works as before: a telnet session changes neither the cursor nor the title, because it could not give them back to a client that hangs up.

Example systemd service files are included in the `systemd/` directory.
The supplied service expects the executable at `/usr/bin/nyancat`; adjust
`ExecStart` if you install it elsewhere.

## 📦 Installation

### From a release

[GitHub Releases](https://github.com/andyyahu/nyancat-rust/releases) has an archive for Linux on x86-64. The program in it is static, so it runs on any distribution. Download the archive and `SHA256SUMS` into one directory, then:

```bash
sha256sum --check SHA256SUMS
tar -xzf nyancat-v*-x86_64-unknown-linux-musl.tar.gz
cd nyancat-v*-x86_64-unknown-linux-musl
sudo install -D -m 755 bin/nyancat /usr/local/bin/nyancat
sudo install -D -m 644 share/man/man1/nyancat.1 /usr/local/share/man/man1/nyancat.1
```

Everything else, macOS included, builds from source.

### From source

```bash
git clone https://github.com/andyyahu/nyancat-rust
cd nyancat-rust
# Install to $CARGO_HOME/bin (usually ~/.cargo/bin)
cargo install --path . --locked
```

For a local build without installing, run `cargo build --release --locked`; the binary is written to `target/release/nyancat`.

## ⚡ Performance

The Rust edition includes a repeatable benchmark mode for local measurements. Benchmark mode disables frame delay and prints a stable key-value report to stderr when a frame limit is reached.

```bash
cargo build --release
env TERM=xterm-256color target/release/nyancat --benchmark --frames 100000 --no-title --no-clear --no-counter >/dev/null
```

To run the standard benchmark matrix:

```bash
scripts/benchmark_matrix.sh 100000 5
```

The matrix script rebuilds the default release binary before measuring; set `NYANCAT_BIN` only when comparing a specific existing executable.

The report is one line that starts with `benchmark:` and gives `frames`, `elapsed_s`, `fps`, `bytes`, `avg_frame_bytes`, `max_frame_bytes` and `throughput_mib_s` as `key=value` pairs. The values depend on hardware, terminal mode, build profile, and output destination. Redirect stdout to `/dev/null` when measuring rendering throughput instead of terminal drawing speed.

To compare two versions, count instructions instead: `scripts/benchmark_callgrind.sh 1000`. `scripts/measure_session.py` plays a real session and reports its pacing, writes, bytes and memory (Linux only). [`ARCHITECTURE.md`](ARCHITECTURE.md#performance) explains why and keeps the record.

## 💻 Usage

```bash
# Run the animation
nyancat

# Run with telnet negotiation on stdin/stdout
nyancat -t

# Run in benchmark mode (0ms delay)
nyancat -b

# Run in high-definition TrueColor mode
nyancat -T
```

### Command Line Options

| Flag | Long Option | Description |
| :--- | :--- | :--- |
| `-i` | `--intro` | Show introduction at startup |
| `-I` | `--skip-intro` | Skip the introduction in telnet mode |
| `-t` | `--telnet` | Speak Telnet over stdin/stdout; does not open a port |
| `-T` | `--truecolor` | Enable 24-bit TrueColor rendering |
| `-n` | `--no-counter` | Do not display the timer |
| `-s` | `--no-title` | Do not set titlebar text (a telnet session never does) |
| `-e` | `--no-clear` | Do not clear screen between frames |
| `-b` | `--benchmark` | Run with 0ms delay (Warning: high CPU) |
| `-d` | `--delay` | Set delay (10ms - 1000ms) |
| `-f` | `--frames` | Quit after a positive number of frames |
| `-r` | `--min-rows` | Crop the animation from the top (-10000 to 10000) |
| `-R` | `--max-rows` | Crop the animation from the bottom (-10000 to 10000) |
| `-c` | `--min-cols` | Crop the animation from the left (-10000 to 10000) |
| `-C` | `--max-cols` | Crop the animation from the right (-10000 to 10000) |
| `-W` | `--width` | Set animation width (1 to 10000) |
| `-H` | `--height` | Set animation height (1 to 10000) |
| `-h` | `--help` | Show help message |
| `-V` | `--version` | Show version information |

A crop never makes the picture larger than the terminal. Of a range that does not fit, the middle is shown, and a single edge only takes away from the picture you would see without it. A pipe or a file gets the size you ask for.

### Environment

- `TERM` — selects the palette: 256 colors, 16 colors, or plain characters for terminals without color. A name nyancat does not know counts as a 256-color terminal if `COLORTERM` is `truecolor` or `24bit`. 24-bit color is only used with `--truecolor`.
- `NO_COLOR` — when set to a non-empty value, nyancat renders in monochrome ASCII and omits styling from the introduction, help and diagnostics (honoring [no-color.org](https://no-color.org)). Render-mode selection does not apply to telnet sessions, where color is the connecting client's concern.

## 🔧 Development

### Prerequisites

- Rust 1.85+ (2024 edition)
- For the release gate: Python 3 (standard library only), `readelf`, and on Linux the musl target the release is built for:

```bash
rustup target add "$(scripts/release_target.sh)"
```

### Build

```bash
cargo build --release
```

### Verification

```bash
scripts/release_check.sh
scripts/benchmark_matrix.sh 100000 5
scripts/release_archive.sh
```

### Project structure

- `src/main.rs` - Startup orchestration
- `src/animation.rs` - Frame data
- `src/cli.rs` - Command-line parsing and configuration
- `src/crop.rs` - Which part of the animation is shown
- `src/render.rs` - Render orchestration and frame composition
- `src/render/` - The pictures, what the terminal still needs of them, palettes, the frame clock, and benchmark accounting
- `src/telnet.rs` - Telnet negotiation
- `src/terminal.rs` - Terminal size and type detection
- `src/output.rs` - Everything written to stdout, and what a failed write means
- `src/runtime.rs` - Exit and signal handling
- `src/sys.rs` - Unix FFI bindings
- `scripts/` - Release verification, PTY smokes, and benchmark helpers
- `tests/` - Loopback telnet and process-level CLI integration tests, byte-exact golden outputs, and the animation baseline
- `systemd/` - Systemd service files for telnet server integration
- `licenses/` - Notices of what is linked into the release binary, as far as the Rust toolchain does not bring them

### Engineering docs

- [`ARCHITECTURE.md`](ARCHITECTURE.md) says what this program is meant to be, and documents design goals, module boundaries, performance and test policy.
- [`RELEASE_CHECKLIST.md`](RELEASE_CHECKLIST.md) lists what a person still has to do for a release.
- [`ROADMAP.md`](ROADMAP.md) tracks engineering priorities, including where the code does not meet its goals yet.

## Credits

- **Original Nyancat animation**: [prguitarman](http://www.prguitarman.com/index.php?id=348)
- **Original implementation**: [Kevin Lange (klange)](https://github.com/klange/nyancat)
- **Original project website**: [nyancat.dakko.us](https://nyancat.dakko.us/)
- **Rust rewrite**: This project

## 📜 License

Licensed under the [NCSA License](LICENSE).

The program in a release also contains [musl](https://musl.libc.org/) and Rust's standard library. Their notices are in `licenses/` in the archive.
