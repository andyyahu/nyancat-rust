# 🐱 Nyancat - Rust Edition

> A fast, colorful Nyancat animation for your terminal, written in Rust.

[![License](https://img.shields.io/badge/license-NCSA-blue.svg)](LICENSE)
[![CI](https://github.com/andyyahu/nyancat-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/andyyahu/nyancat-rust/actions/workflows/ci.yml)

![Nyancat](https://nyancat.dakko.us/nyancat.png)

A cat with the body of a pop tart flies past the stars and trails a rainbow until you press Ctrl-C.

- **Any ANSI terminal** - 256 colors, 16 colors or plain characters, whichever suits it, and 24-bit color if you ask for it. The picture follows the size of the window
- **Gives your terminal back** - your screen and cursor are as they were when you leave, and so is the window title where the terminal can save it
- **Fast, steady, smooth and small** - about [860 instructions and one write per frame](#-performance)
- **Nothing to install with it** - no external crates, and the Linux release is a single static file
- **Telnet** - [show the cat to others](#-serve-over-telnet), each at the size of their own window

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

### From source

For everything else, with Rust 1.85 or newer:

```bash
git clone https://github.com/andyyahu/nyancat-rust
cd nyancat-rust
cargo run --release               # try it
cargo install --path . --locked   # install it to $CARGO_HOME/bin, usually ~/.cargo/bin
```

Linux is the supported platform. CI also builds and tests on macOS. The code has entries for the BSDs, but nobody has run it there, and on a platform it does not know it refuses to compile instead of misbehaving.

## 💻 Usage

```bash
nyancat               # until you press Ctrl-C
nyancat --truecolor   # in 24-bit color
nyancat --frames 100  # stop by itself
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

## ⚡ Performance

Performance is a design goal of its own here. The fixed point to measure it against is the last release of the original C version, 1.5.2, playing in the same 80x24 terminal at the same time:

| | Original | This one |
| :--- | ---: | ---: |
| Instructions per frame | 603,782 | 861 |
| CPU time per frame, kernel included | 223 µs | 71 µs |
| Writes per frame | 23 | 1 |
| Bytes per frame, average | 4,110 | 1,695 |
| Behind schedule after 150 frames | 55.7 ms | 0.2 ms |

The difference does not come from the language. It comes from four decisions:

- **What is known in advance is worked out once.** There are only twelve pictures and they never change, so only what differs from one to the next is sent.
- **A frame is bytes to copy, not text to format.** The original calls `printf` for every cell.
- **A frame is one thing and leaves in one piece,** not row by row.
- **The clock sets the pace, not the loop.** A late frame does not push back the ones after it.

The original is still ahead in some things: its program file is much smaller, it needs less memory when built the same way, and it repairs a disturbed picture at once, where this one takes about a second.

[`ARCHITECTURE.md`](ARCHITECTURE.md#against-the-original) has the whole comparison, what each decision is worth by itself, and how to measure it again.

## 🌐 Serve over telnet

nyancat speaks telnet over stdin and stdout and opens no port itself. The systemd units in `systemd/` do that; xinetd or openbsd-inetd work as well.

**Before you enable the socket:** it listens on TCP port 23 on all interfaces, and telnet is not encrypted. Bind `ListenStream` to an interface you trust, such as `127.0.0.1:23`, or restrict TCP/23 with your firewall.

In an unpacked release:

```bash
sudo cp bin/nyancat /usr/bin/nyancat
sudo cp systemd/nyancat.socket systemd/nyancat@.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now nyancat.socket
```

In a source checkout the program is `target/release/nyancat` after `cargo build --release`; the rest is the same. The service starts `/usr/bin/nyancat`, so adjust `ExecStart` if you put it elsewhere.

Then connect with:

```bash
telnet localhost 23
```

Press `q` or Ctrl-C to leave; the server then clears the screen before it closes the connection. After closing the connection from the client side (`^]` then `quit`) the last picture stays on the screen until you clear it. Either way your terminal works as before: a telnet session changes neither the cursor nor the title, because it could not give them back to a client that hangs up.

## 🔧 Development

You need Rust 1.85+ (2024 edition). The release gate also needs Python 3 (standard library only), `readelf`, and on Linux the musl target the release is built for:

```bash
rustup target add "$(scripts/release_target.sh)"
```

```bash
cargo build --release        # the program is target/release/nyancat
scripts/release_check.sh     # the gate: everything that has to pass
scripts/release_archive.sh   # the archive a release ships
```

### Measuring

```bash
scripts/benchmark_callgrind.sh 1000     # instructions; the one to compare two versions with
scripts/measure_session.py              # pacing, writes, bytes and memory of a real session
scripts/compare_original.py             # the same beside the original C version
scripts/benchmark_matrix.sh 100000 5    # elapsed time and frames per second
```

Build first. The first and the third need valgrind, and the second and the third only run on Linux. To measure another executable, set `NYANCAT_BIN` for the shell scripts, or name it as an argument to the Python ones. [`ARCHITECTURE.md`](ARCHITECTURE.md#performance) says which script answers what, and keeps the record.

The last one is built on `nyancat --benchmark --frames N`, which draws without a delay and then prints one line to stderr: `benchmark:` and `frames`, `elapsed_s`, `fps`, `bytes`, `avg_frame_bytes`, `max_frame_bytes` and `throughput_mib_s` as `key=value` pairs. Send its stdout to `/dev/null`, or you measure the terminal.

### Project structure

- `src/` - The program; [`ARCHITECTURE.md`](ARCHITECTURE.md#module-boundaries) says which module owns what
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
