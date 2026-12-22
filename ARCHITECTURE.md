# Architecture

This document records what this program is meant to be, which module owns what, and the reasons the code cannot give by itself.

## What Nyancat Is

Twelve pictures in a loop, shown on time, on a terminal that is borrowed and handed back as it was. A point marked *(target)* describes where the program is going, not what it does today; `ROADMAP.md` lists those.

- **The cat** is always the same twelve pictures. They do not change while it runs, so working out once what differs from each to the next is enough, and only that needs to travel.
- **The clock** decides which picture shows. A program that has fallen behind jumps to the right picture instead of playing the ones it missed, so delays never add up.
- **The terminal** is borrowed, and only what can be returned may be borrowed. A local and a telnet session are the same thing; they differ only in what can be returned, and in how the size and the wish to leave arrive.

Three things the original does stay, because they are right and not because they are original:

- **A disturbed picture heals by itself.** When other output lands on the screen, the animation is whole again within one loop, without anyone asking for it.
- **A telnet session stays out of the alternate screen.** A client that hangs up can no longer be sent anything, so that screen is something the server cannot be sure to return. The same holds for the cursor and the title, which the original does take.
- **"You have nyaned for ... seconds!"** is not one of the twelve pictures, but it is part of the joke. It only travels when the number changes.

## Yardstick

Upstream is where the cat came from. It is not a reference for behavior here, only for [what a cat costs](#against-the-original). A behavior is right when all three answers are yes:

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

`main.rs` owns process orchestration and should stay thin; new behavior usually belongs in the module that owns the domain. Its order matters in two places. Telnet negotiation runs before `runtime::TerminalSession` exists, while nothing on the terminal has been changed that would need restoring. Benchmark reports and runtime errors are printed after `play` returns. The session is over by then and the terminal restored, so they do not vanish with the alternate screen.

## Module Boundaries

| Module | Ownership |
| :--- | :--- |
| `animation.rs` | Raw frame data, frame dimensions, `FrameSymbol`, and frame symbol accessors. |
| `cli.rs` | `Config`, CLI actions, CLI errors, and option parsing. |
| `crop.rs` | Which part of the animation is shown: what the user asked for, and how the rest follows from the terminal. |
| `terminal.rs` | Positive terminal size type, terminal size detection adapter, and terminal type classification. |
| `telnet.rs` | Telnet parser, negotiation state, byte-source abstraction, negotiated terminal metadata, and mid-session input draining (`SessionInput`). |
| `render.rs` | Render orchestration, `RenderState`, turning pictures and changes into escape sequences (`Renderer`), the counter, and intro output. |
| `render/picture.rs` | What the animation looks like, without any terminal: which symbol each cell of each picture shows, and which cells change between two of them. |
| `render/reel.rs` | What the terminal already shows and what it needs next: the precomputed updates, and when a complete picture is due instead. |
| `render/palette.rs` | Terminal-specific palette tables and O(1) lookup of the bytes for a symbol. |
| `render/frame_buffer.rs` | Reusable frame byte buffer, telnet newline conversion, cursor movement, and frame prefix helpers. |
| `render/render_loop.rs` | The clock: which tick is due, sleeping until the next one, and frame-limit tracking. |
| `render/benchmark.rs` | Benchmark frame accounting and stable report formatting. |
| `render/screen.rs` | Test only: reads rendered bytes back into cells and colors, for the animation baseline and for comparing updates with complete pictures. |
| `output.rs` | Everything that is written to stdout: one unbuffered write per call, how long to wait for a telnet client that stopped reading, and what a failed write means (`EarlyEnd`). |
| `runtime.rs` | The loan: which terminal modes a session borrows (`Loan`), taking them and handing them back (`TerminalSession`), how a session hears from its viewer (`Viewer`), and the signal handlers, which do the same when a session is cut short. |
| `sys.rs` | Everything that differs between platforms: the platform number table, Unix FFI declarations, and safe wrappers for signals, typed poll/read outcomes, write, ioctl, the stdout send timeout, and `_exit`. |
| `main.rs` | Process-level composition and exit-code decisions. |

## Data Flow

CLI arguments become `cli::Config`. `main.rs` combines `Config`, terminal metadata, and `terminal::TerminalType` into:

- `render::Palette`
- `render::RenderState`
- `render::run(config, state, palette, viewer, session)`

`render::run` repeatedly:

1. Takes over the new terminal size if `Viewer` reported one: after SIGWINCH locally, after a NAWS update from a telnet client.
2. Asks `Reel::draw` for the bytes that bring the terminal to the picture of the current tick, in a reusable `render::frame_buffer::FrameBuffer`.
3. Writes them with one system call. After the last frame it returns.
4. Lets `RenderLoop` sleep until the next tick is due. Tick `n` belongs to the moment `n * delay` after the start; after a stall the tick is the one the clock has reached.

`Reel` draws in one of two ways:

- **An update** is the normal case. The twelve steps from each picture to the next are worked out once for a size and palette, on the first tick after a complete picture, and replayed from then on. If ticks were skipped, the changes across them are worked out on the spot, so a slow client is sent less, not more. Every update also redraws one row in twelve in full, changed or not: other programs can write to the terminal and it does not tell us, so the only repair is to send everything again within a loop. Spreading that over the loop keeps the frames alike in size; one complete picture per loop would cost the same on average and arrive in one burst. The cursor is left in the top left corner, where typed characters the terminal echoes do little harm and Enter cannot scroll the picture.
- **A complete picture** is drawn first, after a resize, and after a stall of a whole loop. It is also the only way when cells cannot be addressed one by one: with `--no-clear`, where the picture starts wherever the cursor was, and when a crop that goes into a pipe is larger than the 80x24 assumed behind it.

Whatever was sent, the screen has to end up as a complete picture would have left it. The tests in `render/reel.rs` compare the two after every update.

Frame data remains private to `animation.rs`. Rendering obtains an in-frame row through `frame_row(frame, row)` and converts its bytes to `FrameSymbol`; out-of-frame cells use the background symbol. Palette lookup remains an O(1) array index via `FrameSymbol::as_byte()`.

Block-mode rows end with `\x1b[K` (erase-to-line-end). Cells are two columns wide, so an odd terminal width leaves a one-column gap on the right that the counter's `\x1b[J` would otherwise fill only on the last row, producing a one-cell protrusion at the bottom-right corner. The fill is visually a no-op at even widths and is left out of ASCII modes, which have no background to fill.

Terminal dimensions enter the core as `terminal::TerminalSize`, which stores non-zero `u16` values capped at 10000 columns/rows and exposes signed accessors for crop arithmetic. Local dimensions are queried from stdout, the actual render destination. Untrusted telnet NAWS reports have a stricter boundary of 512 columns, 256 rows, and a 65,536-cell viewport area. A larger window is drawn on as far as that goes, and the sky fills the rest.

`terminal::detect_terminal_type` goes by the name in `TERM`, and the order of its checks matters: `256color` anywhere in a name counts for more than the name around it. The list of terminals with a name of their own is short on purpose. Locally a new one is recognized by `COLORTERM`, which every terminal with 24-bit color sets; the list is for telnet and `ssh`, which only pass `TERM` on. Neither selects 24-bit color, which costs about 30% more bytes for nearly the same picture and is garbled by an older `screen` in between; that is what `--truecolor` is for.

CLI option metadata lives in `cli::OPTION_SPECS`. Parsing, value arity, and generated `--help` output all use that table so public option drift is caught in one module.

The geometric crop options (`--min-rows`, `--max-rows`, `--min-cols`, `--max-cols`, `--width`, `--height`) are range-checked at the CLI boundary: sizes to `1..=10000` and offsets to `-10000..=10000`. The limits sit far beyond any real terminal and keep extreme values from overflowing the arithmetic in `crop.rs` and `render/picture.rs`.

What a crop comes to depends on the terminal, so it is settled where the size is known: `RenderState::new`, at the start and after every resize. The range it holds always fits the terminal. A picture that does not would wrap or scroll on every frame, and it is the terminal that bounds the work and the memory of a frame, not a limit of ours. A `Canvas::Endless`, a pipe or a file, has no edges. It gets what was asked for, and a crop of 10,000 by 10,000 cells takes the 200 MB it is large.

A crop can also leave nothing. If the user's own numbers contradict each other, the CLI says so. If it takes the terminal's size to tell, `main.rs` reports it before the terminal is touched. Later it is no error: a window that was made too small shows an empty picture until it grows again. The same goes for a telnet client from the start, because it chose the size and must not be able to make the service fail.

## Runtime And Signals

`Loan` says what a session borrows and has both sequences, the one that takes it and the one that hands it back, so a mode cannot be added to one and forgotten in the other. `TerminalSession::enter` sends the first; a session that exists is a terminal on loan. Normal execution hands it back when the session is dropped. Signal paths cannot rely on that, so they do the same with raw async-signal-safe output. A panic takes that way too, before its message is printed, which would otherwise vanish with the alternate screen. `SIGHUP`, `SIGINT`, `SIGQUIT`, and `SIGTERM` all restore first and are then re-raised with their default action, so callers observe the conventional signal status.

`SIGPIPE` has no handler. Rust's runtime ignores it, so a closed pipe is a write error like any other and takes the same way out: the run ends, `TerminalSession` restores, and `main.rs` picks the exit status. A handler would end the process from inside a write and compete with that decision.

Ctrl-Z hands the terminal back as well, before the process stops with the default action, and borrows it anew when the process is continued. All of it happens inside the `SIGTSTP` handler, which unblocks its own signal and so stops in the middle of itself. That puts the new entry sequence ahead of the rest of a frame that was cut short, and it needs no `SIGCONT` handler, which would never run where nobody can continue the process: the kernel does not stop it then, and the handler just runs through. `BORROWED` records whether the terminal is on loan, so that a stopped process that is killed does not write to a terminal the shell has been using since. A resume counts as a resize, because a stopped process is not told about a new window size and the screen is empty anyway.

The signal-path restore write is bounded. The handler waits at most one second for stdout to become writable before each write and gives up after the first that does not, so a reader that has stopped draining (a stalled telnet peer, a frozen terminal) cannot hold the process inside its own handler. When stdout stays blocked the restore sequence is skipped and the signal still ends or stops the process with its conventional status.

Which screen a session borrows depends on whether it can be returned:

- **Local:** the alternate screen, with the cursor hidden. The user's own screen comes back with everything on it.
- **Telnet:** nothing. The screen in use is wiped, before and after, and that is all: the cursor stays visible, in the top left corner while it plays, and the title stays the client's own. A client that hangs up keeps the last picture on a terminal that works as before. Every telnet frame also ends with the colors reset, because it may be the last one to arrive.
- **`--no-clear`:** none. The picture is drawn at the cursor, which stays visible. Before the first one the screen scrolls as far as a picture is high, so that the place it starts at can be saved and later pictures do not scroll any more. After a resize or `fg` that is done again.

The window title is saved on the terminal's own stack before it is set (`\x1b[22;0t`, `\x1b[23;0t` on return). Terminals without that stack keep the new title until something sets another, which most shell prompts do. The window name in `screen` and `tmux` (`\x1bk`) is not touched: nothing can save it, and a terminal that does not know the sequence prints the text onto the user's screen.

The resize signal path only sets an atomic flag. The render loop consumes that flag, recalculates crop bounds in normal code, and (in clear-screen mode) clears the screen for that one frame so a now-narrower or shorter animation cannot leave stale cells from the previous terminal size along the right edge or below the cat.

## Telnet Flow

Telnet support is intentionally synchronous:

- `TelnetParser` converts bytes into typed parser events.
- `TelnetNegotiation` handles typed command / option state transitions and output bytes.
- `ByteSource` lets tests drive negotiation with scripted input.
- `TimeoutReader` is the production stdin/poll source. It tells a client that says nothing, which gets the defaults, from one that hung up, which ends the session on the spot.
- Negotiation parses through a `SessionInput` and returns it with the terminal metadata (`TelnetSession`). Bytes the reader had already fetched when negotiation ended are fed through it first, so a window-size update that arrives with the handshake sizes the very first frame and a command split across the end of negotiation is still framed correctly.
- `SessionInput` drains client bytes between frames after negotiation: bounded mid-session NAWS updates reflow the animation (with the same one-shot screen clear as a local resize), EOF ends the session cleanly, and genuine poll/read failures propagate as I/O errors. Reads are capped per frame so a flooding client cannot starve rendering.
- `SessionInput` also lets the user leave from the keyboard: `q`, `Q`, Ctrl-C (sent as a plain `0x03` byte by a client in character mode) or a telnet Interrupt Process command ends the run like a reached frame limit, so the screen is cleared before the connection closes. Only plain data bytes count as keys; the same values inside commands, options, and subnegotiation payloads do not. A key seen during negotiation is remembered and acted on at the first drain, which also means a key pressed during the intro takes effect once the countdown ends. This exit exists because it is the only one the server can clean up after: when the user closes the connection in their own client (`^]quit`), the last picture stays on their screen.

The size of the client's window can change at any time, but its terminal type is only taken during negotiation. A client whose first answer takes more than a second gets 16 colors for the whole session. That is still the cat. Taking the type later would mean to go on negotiating between frames, and to swap the palette and the precomputed updates in the middle of a session. Waiting longer would keep every client that never answers, such as a plain `nc`, waiting as long.

Writes are bounded as well. When stdout is a socket, `Output` arms a 30-second send timeout on it (`SO_SNDTIMEO`, set through std in `sys.rs`) and makes it block, in case the supervisor used it without. A client that stays connected but accepts no bytes for that long makes the pending write fail; the session then ends as a clean disconnect and frees its slot in the supervisor's connection budget instead of blocking in `write` indefinitely. `Output` remembers that and sends this client nothing more, which would only wait out the timeout again. The clock only runs while a write is waiting, so a slow client that still drains is unaffected, and any partial progress restarts it. When stdout is not a socket there is nothing to arm and writes block as before.

Do not introduce async unless the deployment model changes. The current tool speaks telnet over stdin/stdout for socket activation, inetd, or similar supervisors.

## Error Policy

Use `io::Result` where the domain is already I/O-bound. The one meaning that all modules share is why the output ends early, `output::EarlyEnd`: the viewer left, or something failed. It is decided where the error happens, because only there it is known what was being done and for whom. `main.rs` turns it into the exit status without looking at error kinds. Do not grow it into an app-level error type.

Current process policy:

- CLI errors print a stable user-facing message and exit failure.
- Broken pipe is treated as successful termination (a downstream reader closing the pipe, e.g. `| head`, is normal). Connection-reset-style errors are also clean termination in telnet mode, and so is a write that times out because the client stopped reading.
- Other runtime I/O errors print after terminal restore and exit failure, so callers, scripts, and the included systemd unit can detect a genuine failure. This holds even when the restore write itself fails because the reader is gone.
- `--help` and `--version` follow the same write policy: a closed pipe is a successful exit, any other write failure is reported and exits failure. Neither path may panic on a failed write.

## Performance

- **Fast:** few instructions per frame. No per-cell allocation, dynamic dispatch or format work; typed wrappers are fine where they compile down to passing values and indexing arrays.
- **Steady:** the thousandth frame costs what the first did. Buffers are reused and nothing grows while the animation runs.
- **Smooth:** frames appear on time, and a frame reaches the terminal in one write.
- **Small:** little memory, few wakeups, few bytes sent. This counts as much as speed, because the program spends its life running next to something else.

A change is measured before it is called faster, and a change that was not meant to affect speed is measured as well, because that is where drift comes from. This section is the only place that says how and the only place that keeps the record; `README.md` quotes from it.

`scripts/benchmark_callgrind.sh 1000` counts instructions. Repeated runs agree to within a few hundred out of forty million, whatever else the machine is doing, so it is the first thing to compare. Run it before and after every change to the render or output path and before every release, quote both numbers in the commit message, and add a row below when they move.

The count has a blind spot: a `rep movs` copy counts as cheap and is not. When the C library, the allocation pattern or the way bytes are copied changes, compare elapsed time as well with `scripts/benchmark_matrix.sh`. Wall-clock times swing with the machine, so alternate the two binaries, take medians, and only compare numbers from one sitting.

`scripts/measure_session.py` plays a real session in a PTY and reports the other three: how far frames are from their schedule, how many writes and terminal reads a frame takes, and bytes, CPU time and memory. Run it when the clock, the output path or what is kept in memory changes. Counts and sizes repeat exactly; times depend on the machine.

Instructions per frame over 1,000 frames, Rust 1.97.0, valgrind 3.22, x86_64. A session is a plain `nyancat`; the other modes draw every frame complete.

| Date | Commit | Build | Session | Xterm 256-color | TrueColor | ANSI 16-color, 40x24 |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: |
| 2026-12-21 | `5b56aa4` | glibc | 42,188 | 41,660 | 41,390 | 43,036 |
| 2026-12-21 | `5b56aa4` | static musl (release) | 47,093 | 46,521 | 46,661 | 45,370 |
| 2026-12-21 | `cfede8c` | glibc | 1,846 | 34,417 | 34,421 | 34,893 |
| 2026-12-21 | `cfede8c` | static musl (release) | 1,511 | 34,520 | 34,524 | 35,017 |
| 2026-12-22 | `066ae8c` | glibc | 1,817 | 34,403 | 34,404 | 34,877 |
| 2026-12-22 | `066ae8c` | static musl (release) | 1,484 | 34,508 | 34,509 | 35,003 |

About 1,300 of the 1,846 are starting the process and working out the updates, spread over the 1,000 frames. A frame after that takes about 530.

The first two rows show the blind spot. On the machine they were measured on, the musl build took four times as long per frame for 12% more instructions, because musl's `memcpy` starts slowly and the renderer called it for every few-byte color sequence. The palette now stores those padded to one size, which copies without a call.

A session in xterm-256color at the default pace, release build, `5b56aa4` and `cfede8c`:

| Goal | Measurement | 80x24 before | after | 200x50 before | after |
| :--- | :--- | ---: | ---: | ---: | ---: |
| Steady | Behind schedule after 150 frames | 25.0 ms | 0.2 ms | 23.9 ms | 0.4 ms |
| Smooth | Writes per frame | 2 | 1 | 2 | 1 |
| Smooth | Terminal reads per frame | 1.9 | 1.0 | 3.8 | 1.0 |
| Small | Bytes per frame, average | 4,179 | 1,695 | 12,888 | 3,094 |
| Small | Bytes per frame, largest | 4,313 | 2,448 | 13,064 | 4,197 |
| Small | Anonymous memory | 104 kB | 128 kB | 112 kB | 152 kB |

### Against The Original

The record so far compares this program with itself. That shows drift, but not what the design is worth. The original C version no longer changes, so the distance to it does show that.

`scripts/compare_original.py` builds its last release, 1.5.2, from this repository's own history and plays it and ours at the same time, each in a PTY of the same size. It takes about a minute. Run it when a number of ours in the table below moves. The original is a baseline for cost and nothing else: what the cat and the terminal should do is decided by the [Yardstick](#yardstick), and the gate does not run this.

Measured on 2026-12-22: a session in xterm-256color at the default pace, `5574f6f` as released, the original built with gcc 13.3 and `-O2`, which its Makefile leaves out, and stripped like ours. Medians of five rounds; the CPU times swing by about a fifth from one round to the next.

| Goal | Measurement | 80x24 original | ours | 200x50 original | ours |
| :--- | :--- | ---: | ---: | ---: | ---: |
| Fast | Instructions per frame | 603,782 | 861 | 2,972,482 | 1,020 |
| Fast | Instructions before that, once | 291,695 | 911,005 | 291,157 | 2,110,361 |
| Fast | CPU time per frame, kernel included | 223 µs | 71 µs | 862 µs | 72 µs |
| Steady | Behind schedule after 150 frames | 55.7 ms | 0.2 ms | 154.7 ms | 0.3 ms |
| Smooth | Writes per frame | 23 | 1 | 49 | 1 |
| Smooth | Terminal reads per frame | 1.9 | 1.0 | 18.1 | 1.0 |
| Small | Bytes per frame, average | 4,110 | 1,695 | 12,741 | 3,094 |
| Small | Bytes per frame, largest | 4,244 | 2,448 | 12,917 | 4,197 |
| Small | Anonymous memory | 132 kB | 132 kB | 132 kB | 156 kB |
| Small | Program file | 62 kB | 545 kB | | |

Four decisions make the difference. Each was measured alone at 80x24, either in a throwaway copy of the original with only that changed, or between two commits of ours.

- **What is known in advance is worked out once.** The original draws every picture as if it had never been seen. But there are only twelve, and they do not change, so what differs between them can be known before it is needed, and only that has to travel. When we took this step (`55c3ace`), a frame went from 39,315 instructions to 904 and from 4,179 bytes to 1,695. All of the saved bytes come from here: a complete picture of ours is no smaller than one of the original.
- **A frame is bytes to copy, not text to format.** The original calls `printf` for each of the 920 cells, and each call reads a format string to find out that there is nothing to format. With `fputs` in its place, the original needs 229,634 instructions instead of 603,794; with the cells copied into a buffer of its own, 55,163.
- **A frame is one thing and leaves in one piece.** The original leaves the writing to stdio, which sends a terminal every row by itself. The counter has no line end, so it stays behind and arrives with the next picture. Collecting the frame and writing it once takes the original from 23 writes to 1 and from 228 to 140 µs of CPU time.
- **The clock sets the pace, not the loop.** The original sleeps for 90 ms after every frame, so the time the frame took and every late wake-up push back all that follows. Sleeping until the moment the next frame is due takes it from 52 ms behind after 150 frames to less than 1 ms.

There is little left to gain. A program that does nothing but wake up every 90 ms and write 1,695 bytes takes 45 to 65 µs of CPU time per frame, measured the same way, and ours 55 to 75.

It is not the language that does this. The last three were measured in C, and with a buffer of its own the original comes close to the 47,112 instructions a frame of ours took before this work (`5b56aa4`). The first was only measured here, but nothing about it needs Rust either.

The original is ahead in these:

- **Program file.** Ours is nine times as large. Built the way ours is, static with musl, the original is 74 kB (`CC=musl-gcc` and `--cflags "-O2 -s -static"`). Most of the difference is Rust's standard library: a program that prints one line takes 398 kB.
- **Memory.** In that build the original has 64 kB of anonymous memory, half of ours, and 136 kB resident against our 476 kB. The worked-out changes are about 25 kB of that. The usual build of the original, with 1,920 kB resident, only looks larger because it maps the C library that other programs share.
- **Healing.** The original repairs a disturbed screen with its next frame, because it always sends everything. Ours takes up to one loop, 1.1 s.
- **Starting.** Working out the changes takes most of our 0.9 million instructions, on the second frame. That is paid back at once: after two frames the original has used 1.5 million.

## Test Policy

`scripts/release_check.sh` is the gate: the same script runs locally, for pull requests and for releases, and it is the list of what is checked. This section only gives the reasons behind the shape of the checks.

- **The gate tests what ships.** It builds and tests for the release target and runs its smoke tests on the binary it unpacks from the release archive.
- **Output is pinned in two layers.** `tests/animation_baseline.txt` pins the pictures: every frame in every palette, at a size that shows the rainbow tail, and the default pace. It compares cells and colors, so the encoding may change while the cat may not. `tests/golden/` pins whole outputs byte for byte, including a plain `nyancat` and the command in the systemd unit. Both are this project's own data. For a deliberate change, run `scripts/update_goldens.sh` and check in the diff that only what you meant to change has changed.
- **Golden commands are defined once,** in `scripts/golden_outputs.sh`, for the updater, the gate and the macOS job.
- **Tests spell out the sequences they expect** instead of importing them from the code under test, which would make them agree with any mistake.
- **The PTY smokes use a real controlling terminal.** One resizes it, the other leaves nyancat from the keyboard as the job of a small job-control shell, and checks which terminal modes are left behind. Do not replace either with manually delivered signals, which would bypass the kernel's side of it.
- **A stalled client is a Unix socket pair,** because its buffer fills predictably. The 30-second send timeout is tested on the socket option with a short timeout instead of waiting it out.
- Keep network tests on loopback with ephemeral ports.
- New process-level checks go into `tests/`, where every platform's `cargo test` runs them.

## Extension Guidelines

- Add CLI options through `OPTION_SPECS` first, then implement behavior.
- Keep `--help` text generated from `OPTION_SPECS`; do not add hand-maintained option lists inside `cli.rs`.
- Keep raw frame strings inside `animation.rs`.
- Open a new platform by adding its numbers to `PLATFORM` in `sys.rs`, from that platform's own headers.
- Keep unsafe code inside `sys.rs`. This is compiler-enforced: the crate root carries `#![deny(unsafe_code)]` and only `mod sys` is `#[allow(unsafe_code)]`.
- Borrow another terminal mode only in `Loan`, and only if it can be handed back.
- Keep telnet parser/state logic independently testable.
- Update `ARCHITECTURE.md` when a module takes on a new responsibility.
- Update `ROADMAP.md` when a deferred technical direction becomes accepted project scope.
