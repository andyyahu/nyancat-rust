# Architecture

This document records what this program is meant to be, which module owns what, and the reasons the code cannot give by itself.

## What Nyancat Is

Twelve pictures in a loop, shown on time, on a terminal that is borrowed and handed back as it was. The points marked *(target)* describe where the program is going, not what it does today; `ROADMAP.md` lists them.

- **The cat** is always the same twelve pictures. They do not change while it runs, so working them out once is enough *(target)*, and only what differs from one picture to the next needs to travel *(target)*.
- **The clock** decides which picture shows. A program that has fallen behind jumps to the right picture instead of playing the ones it missed, so delays never add up *(target)*.
- **The terminal** is borrowed, and only what can be returned may be borrowed. A local and a telnet session are the same thing; they differ only in how the size and the wish to leave arrive *(target)*.

Three things the original does stay, because they are right and not because they are original:

- **A disturbed picture heals by itself.** When other output lands on the screen, the animation is whole again within one loop, without anyone asking for it.
- **A telnet session stays out of the alternate screen** *(target)*. A client that hangs up can no longer be sent anything, so that screen is something the server cannot be sure to return.
- **"You have nyaned for ... seconds!"** is not one of the twelve pictures, but it is part of the joke. It only needs to travel when the number changes *(target)*.

## Yardstick

Upstream is where the cat came from. It is not a reference for behavior here. A behavior is right when all three answers are yes:

1. Is it recognizably that cat at a glance?
2. Is the terminal intact after leaving?
3. Can it be stopped at any time, with an exit status that tells the truth?

`ROADMAP.md` lists where the answer is still no.

## Design Goals

- **Linux first, without closing other paths.** Linux is the platform this project promises, releases for, and runs its gate on. Nothing is built ahead for other systems, but nothing may shut them out either: every platform difference stays in `sys.rs`, and what already works elsewhere is not removed without a reason. A platform whose numbers `sys.rs` does not know fails to compile instead of guessing.
- **Zero external dependencies, always.** No crates at run time, build time or test time; what std does not offer is written here. The Linux release is a static binary for the same reason. Tests that need a PTY use Python's standard library, because std cannot open one.
- **Fast, steady, smooth and small.** Performance is a principle of its own here, not a means to something else. That a frame then sleeps for 90 ms is no excuse. See [Performance](#performance).
- Keep Unix FFI and unsafe calls behind a small safe API.
- Keep command-line parsing, telnet negotiation, terminal detection, rendering, and runtime cleanup independently testable.
- Prefer small typed boundaries over broad framework-style abstractions.

## Startup

`main.rs` owns process orchestration and should stay thin; new behavior usually belongs in the module that owns the domain. Its order matters in two places. Telnet negotiation runs before `runtime::TerminalSession` exists, while nothing on the terminal has been changed that would need restoring. Benchmark reports and runtime errors are printed only after the session has restored the terminal, so they do not vanish with the alternate screen.

## Module Boundaries

| Module | Ownership |
| :--- | :--- |
| `animation.rs` | Raw frame data, frame dimensions, `FrameSymbol`, and frame symbol accessors. |
| `cli.rs` | `Config`, crop option types, CLI actions, CLI errors, and option parsing. |
| `terminal.rs` | Positive terminal size type, terminal size detection adapter, and terminal type classification. |
| `telnet.rs` | Telnet parser, negotiation state, byte-source abstraction, negotiated terminal metadata, mid-session input draining (`SessionInput`), and the write stall timeout policy. |
| `render.rs` | Render orchestration, `RenderState`, frame composition, intro output, resize handling, and `RunOutcome`. |
| `render/palette.rs` | Terminal-specific palette tables and O(1) frame-symbol lookup. |
| `render/frame_buffer.rs` | Reusable frame byte buffer, telnet newline conversion, and frame prefix helpers. |
| `render/render_loop.rs` | Frame index advancement, frame-limit tracking, and target-delay sleeping. |
| `render/benchmark.rs` | Benchmark frame accounting and stable report formatting. |
| `render/screen.rs` | Test only: reads rendered bytes back into cells and colors for the animation baseline. |
| `runtime.rs` | Terminal restore sequences, signal handlers, resize flag, and session RAII guard. |
| `sys.rs` | Everything that differs between platforms: the platform number table, Unix FFI declarations, and safe wrappers for signals, typed poll/read outcomes, write, ioctl, the stdout send timeout, and `_exit`. |
| `main.rs` | Process-level composition and exit-code decisions. |

## Data Flow

CLI arguments become `cli::Config`. `main.rs` combines `Config`, terminal metadata, and `terminal::TerminalType` into:

- `render::Palette`
- `render::RenderState`
- `render::run(config, state, palette)`

`render::run` repeatedly:

1. Updates terminal size after resize signals (local SIGWINCH) or, in telnet mode, after a mid-session NAWS update drained from the client between frames.
2. Clears and prefixes a reusable `render::frame_buffer::FrameBuffer`.
3. Calls `Renderer::render_frame`.
4. Writes the buffer to stdout and flushes.
5. Advances `render::render_loop::RenderLoop` state or returns `RunOutcome`.

Frame data remains private to `animation.rs`. Rendering obtains an in-frame row through `frame_row(frame, row)` and converts its bytes to `FrameSymbol`; out-of-frame cells use the background symbol. Palette lookup remains an O(1) array index via `FrameSymbol::as_byte()`.

Block-mode rows end with `\x1b[K` (erase-to-line-end). Cells are two columns wide, so an odd terminal width leaves a one-column gap on the right that the counter's `\x1b[J` would otherwise fill only on the last row, producing a one-cell protrusion at the bottom-right corner. The fill is visually a no-op at even widths and is left out of ASCII modes, which have no background to fill.

Terminal dimensions enter the core as `terminal::TerminalSize`, which stores non-zero `u16` values capped at 10000 columns/rows and exposes signed accessors for crop arithmetic. Local dimensions are queried from stdout, the actual render destination. Untrusted telnet NAWS reports have a stricter boundary of 512 columns, 256 rows, and a 65,536-cell viewport area; larger updates are ignored before they can expand per-frame work or the reusable output buffer.

`terminal::detect_terminal_type` matches substrings of `TERM` in order, so a name that contains another one comes first (`rxvt-256color` before `rxvt`). The generic `256color` check comes last: it catches names no earlier entry claims, such as `screen-256color` and `tmux-256color`, without overriding an explicit one.

CLI option metadata lives in `cli::OPTION_SPECS`. Parsing, value arity, and generated `--help` output all use that table so public option drift is caught in one module.

The geometric crop options (`--min-rows`, `--max-rows`, `--min-cols`, `--max-cols`, `--width`, `--height`) are range-checked at the CLI boundary: sizes to `1..=10000` and offsets to `-10000..=10000`. The limits sit far beyond any real terminal, so they do not affect normal use, but they stop extreme values from overflowing crop arithmetic — both the centered-range computation in `cli.rs` and the rainbow-tail negation in the render path — and from forcing multi-billion-iteration render loops. As a result the render core only ever receives crop values that are already known to be sane, consistent with the goal of validating untrusted input at the boundary rather than in the hot path.

## Runtime And Signals

Normal execution and unwinding panics restore the terminal through `TerminalSession` drop. Signal paths cannot rely on unwinding, so they use raw async-signal-compatible output. `SIGHUP`, `SIGINT`, `SIGPIPE`, and `SIGTERM` all restore first; hangup, interrupt, and terminate are then re-raised with their default action so callers observe the conventional signal status, while broken pipe exits successfully.

That `SIGPIPE` exit only applies while the animation is running. Once the run has ended, `TerminalSession` drop ignores `SIGPIPE` before it writes the restore sequence. A run that ended on a write error usually leaves a dead reader behind, and without this the restore write would raise `SIGPIPE` and the handler would exit successfully before the error was ever reported.

The signal-path restore write is bounded. The handler waits at most one second for stdout to become writable before each write, so a reader that has stopped draining (a stalled telnet peer, a frozen terminal) cannot hold the process inside its own exit handler. When stdout stays blocked the restore sequence is skipped and the signal still ends the process with its conventional status.

In clear-screen mode the animation runs on the **alternate screen buffer** (`\x1b[?1049h` at startup, `\x1b[?1049l` on restore), so the terminal's prior contents and scrollback are restored on exit instead of being cleared.

The resize signal path only sets an atomic flag. The render loop consumes that flag, recalculates crop bounds in normal code, and (in clear-screen mode) clears the screen for that one frame so a now-narrower or shorter animation cannot leave stale cells from the previous terminal size along the right edge or below the cat.

## Telnet Flow

Telnet support is intentionally synchronous:

- `TelnetParser` converts bytes into typed parser events.
- `TelnetNegotiation` handles typed command / option state transitions and output bytes.
- `ByteSource` lets tests drive negotiation with scripted input.
- `TimeoutReader` is the production stdin/poll source.
- Negotiation parses through a `SessionInput` and returns it with the terminal metadata (`TelnetSession`). Bytes the reader had already fetched when negotiation ended are fed through it first, so a window-size update that arrives with the handshake sizes the very first frame and a command split across the end of negotiation is still framed correctly.
- `SessionInput` drains client bytes between frames after negotiation: bounded mid-session NAWS updates reflow the animation (with the same one-shot screen clear as a local resize), EOF ends the session cleanly, and genuine poll/read failures propagate as I/O errors. Reads are capped per frame so a flooding client cannot starve rendering.
- `SessionInput` also lets the user leave from the keyboard: `q`, `Q`, Ctrl-C (sent as a plain `0x03` byte by a client in character mode) or a telnet Interrupt Process command ends the run like a reached frame limit, so the terminal is restored before the connection closes. Only plain data bytes count as keys; the same values inside commands, options, and subnegotiation payloads do not. A key seen during negotiation is remembered and acted on at the first drain, which also means a key pressed during the intro takes effect once the countdown ends. This exit exists because it is the only one the server can clean up after: when the user closes the connection in their own client (`^]quit`), the restore sequence cannot be delivered and their terminal stays on the alternate screen with the cursor hidden.

Writes are bounded as well. When stdout is a socket, telnet startup arms a 30-second send timeout on it (`SO_SNDTIMEO`, set through std in `sys.rs`). A client that stays connected but accepts no bytes for that long makes the pending write fail; the session then ends as a clean disconnect and frees its slot in the supervisor's connection budget instead of blocking in `write` indefinitely. The clock only runs while a write is waiting, so a slow client that still drains is unaffected, and any partial progress restarts it. When stdout is not a socket there is nothing to arm and writes block as before.

Do not introduce async unless the deployment model changes. The current tool speaks telnet over stdin/stdout for socket activation, inetd, or similar supervisors.

## Error Policy

Use `io::Result` where the domain is already I/O-bound. Add an app-level error enum only if errors need shared semantics across runtime, telnet, rendering, and CLI boundaries.

Current process policy:

- CLI errors print a stable user-facing message and exit failure.
- Broken pipe is treated as successful termination (a downstream reader closing the pipe, e.g. `| head`, is normal). Connection-reset-style errors are also clean termination in telnet mode, and so is a write that times out because the client stopped reading.
- Other runtime I/O errors print after terminal restore and exit failure, so callers, scripts, and the included systemd unit can detect a genuine failure. This holds even when the restore write itself fails because the reader is gone.
- `--help` and `--version` follow the same write policy: a closed pipe is a successful exit, any other write failure is reported and exits failure. Neither path may panic on a failed write.

## Performance

- **Fast:** few instructions per frame. No per-cell allocation, dynamic dispatch or format work; typed wrappers are fine where they compile down to passing values and indexing arrays.
- **Steady:** the thousandth frame costs what the first did. Buffers are reused and nothing grows while the animation runs.
- **Smooth:** frames appear on time, and a frame reaches the terminal in one write *(target)*.
- **Small:** little memory, few wakeups, few bytes sent. This counts as much as speed, because the program spends its life running next to something else.

A change is measured before it is called faster, and a change that was not meant to affect speed is measured as well, because that is where drift comes from. This section is the only place that says how and the only place that keeps the record.

`scripts/benchmark_callgrind.sh 1000` counts instructions. Repeated runs agree to within a few hundred out of forty million, whatever else the machine is doing, so it is the first thing to compare. Run it before and after every change to the render or output path and before every release, quote both numbers in the commit message, and add a row below when they move.

The count has a blind spot: a `rep movs` copy counts as cheap and is not. When the C library, the allocation pattern or the way bytes are copied changes, compare elapsed time as well with `scripts/benchmark_matrix.sh`. Wall-clock times swing with the machine, so alternate the two binaries, take medians, and only compare numbers from one sitting.

Instructions per frame, Rust 1.97.0, valgrind 3.22, x86_64 (the script labels the last mode VT100, but it draws the 16-color palette):

| Date | Commit | Build | Xterm 256-color | TrueColor | ANSI 16-color, 40x24 |
| :--- | :--- | :--- | ---: | ---: | ---: |
| 2026-12-21 | `5b56aa4` | glibc | 41,660 | 41,390 | 43,036 |
| 2026-12-21 | `5b56aa4` | static musl (release) | 46,521 | 46,661 | 45,370 |

The second row shows the blind spot. On the machine it was measured on, the musl build took 11.7 µs per frame and the glibc build 2.9 µs, four times as long for 12% more instructions. Most of the difference is musl's `memcpy`, which the renderer calls for every few-byte color sequence; copying those inline brought it down to 4.3 µs in a trial. In return the static build keeps 444 kB resident instead of 2,256 kB, or 440 kB instead of 801 kB when shared pages are split between their users.

## Test Policy

`scripts/release_check.sh` is the gate: the same script runs locally, for pull requests and for releases, and it is the list of what is checked. This section only gives the reasons behind the shape of the checks.

- **The gate tests what ships.** It builds and tests for the release target and runs its smoke tests on the binary it unpacks from the release archive.
- **Output is pinned in two layers.** `tests/animation_baseline.txt` pins the pictures: every frame in every palette, at a size that shows the rainbow tail, and the default pace. It compares cells and colors, so the encoding may change while the cat may not. `tests/golden/` pins whole outputs byte for byte, including a plain `nyancat` and the command in the systemd unit. Both are this project's own data. For a deliberate change, run `scripts/update_goldens.sh` and check in the diff that only what you meant to change has changed.
- **Golden commands are defined once,** in `scripts/golden_outputs.sh`, for the updater, the gate and the macOS job.
- **Tests spell out the sequences they expect** instead of importing them from the code under test, which would make them agree with any mistake.
- **The PTY smoke resizes a real controlling terminal.** Do not replace it with a manually delivered signal, which would bypass the kernel's resize path.
- **A stalled client is a Unix socket pair,** because its buffer fills predictably. The 30-second send timeout is tested on the socket option with a short timeout instead of waiting it out.
- Keep network tests on loopback with ephemeral ports.
- New process-level checks go into `tests/`, where every platform's `cargo test` runs them.

## Extension Guidelines

- Add CLI options through `OPTION_SPECS` first, then implement behavior.
- Keep `--help` text generated from `OPTION_SPECS`; do not add hand-maintained option lists inside `cli.rs`.
- Keep raw frame strings inside `animation.rs`.
- Open a new platform by adding its numbers to `PLATFORM` in `sys.rs`, from that platform's own headers.
- Keep unsafe code inside `sys.rs`. This is compiler-enforced: the crate root carries `#![deny(unsafe_code)]` and only `mod sys` is `#[allow(unsafe_code)]`.
- Keep terminal cleanup behavior centralized in `runtime.rs`.
- Keep telnet parser/state logic independently testable.
- Update `ARCHITECTURE.md` when a module takes on a new responsibility.
- Update `ROADMAP.md` when a deferred technical direction becomes accepted project scope.
