mod benchmark;
mod frame_buffer;
mod palette;
mod picture;
mod reel;
mod render_loop;
#[cfg(test)]
mod screen;

use crate::animation::{FRAME_HEIGHT, FRAME_WIDTH, FrameSymbol, frame_count};
use crate::cli::{AxisCrop, AxisRange, Config};
use crate::runtime::take_resize_pending;
use crate::telnet::{SessionEvent, SessionInput};
use crate::terminal::{TerminalSize, terminal_size};
pub(crate) use benchmark::BenchmarkReport;
use benchmark::BenchmarkTracker;
use frame_buffer::FrameBuffer;
pub(crate) use palette::Palette;
use picture::{for_each_change, for_each_run};
use reel::Reel;
use render_loop::RenderLoop;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::thread;
use std::time::Duration;

pub(crate) struct RenderState {
    terminal_size: TerminalSize,
    row_crop: AxisCrop,
    col_crop: AxisCrop,
    min_row: i32,
    max_row: i32,
    min_col: i32,
    max_col: i32,
}

impl RenderState {
    pub(crate) fn new(config: &Config, terminal_size: TerminalSize) -> Self {
        let mut state = Self {
            terminal_size,
            row_crop: config.crop.rows,
            col_crop: config.crop.cols,
            min_row: 0,
            max_row: 0,
            min_col: 0,
            max_col: 0,
        };
        state.recalculate_bounds();
        state
    }

    fn update_terminal_size(&mut self, size: TerminalSize) {
        self.terminal_size = size;
        if self.row_crop.is_terminal_dependent() || self.col_crop.is_terminal_dependent() {
            self.recalculate_bounds();
        }
    }

    fn recalculate_bounds(&mut self) {
        let rows = self.row_crop.resolve(self.automatic_row_range());
        let cols = self.col_crop.resolve(self.automatic_col_range());

        self.min_row = rows.min;
        self.max_row = rows.max;
        self.min_col = cols.min;
        self.max_col = cols.max;
    }

    fn automatic_col_range(&self) -> AxisRange {
        let terminal_width = self.terminal_size.width();
        AxisRange::new(
            (FRAME_WIDTH as i32 - terminal_width / 2) / 2,
            (FRAME_WIDTH as i32 + terminal_width / 2) / 2,
        )
    }

    fn automatic_row_range(&self) -> AxisRange {
        let terminal_height = self.terminal_size.height();
        AxisRange::new(
            (FRAME_HEIGHT as i32 - (terminal_height - 1)) / 2,
            (FRAME_HEIGHT as i32 + (terminal_height - 1)) / 2,
        )
    }
}

pub(crate) enum RunOutcome {
    /// The run ended cleanly: the frame limit was reached, or the telnet
    /// user asked to leave or disconnected.
    Finished {
        clear_screen: bool,
        benchmark: Option<BenchmarkReport>,
    },
}

/// Turns runs of cells into bytes, naming a colour only when it changes.
struct Painter<'a> {
    palette: &'a Palette,
    color: Option<FrameSymbol>,
}

impl<'a> Painter<'a> {
    fn new(palette: &'a Palette) -> Self {
        Self {
            palette,
            color: None,
        }
    }

    #[inline]
    fn paint(&mut self, out: &mut FrameBuffer, symbol: FrameSymbol, count: usize) {
        let sequence = self.palette.sequence(symbol);
        // ASCII palettes have a glyph per symbol. The others have one block,
        // which takes on the colour set before it.
        let Some(block) = self.palette.output else {
            out.push_repeated(sequence.as_bytes(), count);
            return;
        };
        if self.color != Some(symbol) {
            out.push_padded(sequence.padded());
            self.color = Some(symbol);
        }
        out.push_repeated(block, count);
    }

    /// Fills to the line end with the row's current background. An odd terminal
    /// width leaves a one-column gap (cells are two chars wide), which the
    /// counter's \x1b[J would otherwise fill on the last row only, leaving a
    /// one-cell protrusion at the bottom-right corner.
    fn finish_row(&self, out: &mut FrameBuffer) {
        if self.palette.output.is_some() {
            out.push_bytes(b"\x1b[K");
        }
    }
}

struct Renderer<'a> {
    config: &'a Config,
    palette: &'a Palette,
}

impl<'a> Renderer<'a> {
    fn new(config: &'a Config, palette: &'a Palette) -> Self {
        Self { config, palette }
    }

    /// Draws the whole picture, starting at the cursor.
    fn render_frame(
        &self,
        out: &mut FrameBuffer,
        state: &RenderState,
        frame_index: usize,
        elapsed_seconds: u64,
    ) {
        let mut painter = Painter::new(self.palette);
        for y in state.min_row..state.max_row {
            Self::render_row(out, &mut painter, state, frame_index, y);
            out.push_newlines(self.config.telnet, 1);
        }

        self.render_counter(out, state, elapsed_seconds);
    }

    fn render_row(
        out: &mut FrameBuffer,
        painter: &mut Painter,
        state: &RenderState,
        frame_index: usize,
        y: i32,
    ) {
        let columns = state.min_col..state.max_col;
        for_each_run(frame_index, y, columns, |symbol, count| {
            painter.paint(out, symbol, count);
        });
        painter.finish_row(out);
    }

    /// Whether single cells can be addressed: the picture starts at a known
    /// place, and it fits, so that nothing wraps or scrolls.
    fn can_update(&self, state: &RenderState) -> bool {
        let rows = state.max_row - state.min_row;
        let columns = (state.max_col - state.min_col) * self.palette.cell_width as i32;
        let counter_rows = i32::from(self.config.show_counter);

        self.config.clear_screen
            && rows > 0
            && columns > 0
            && rows + counter_rows <= state.terminal_size.height()
            && columns <= state.terminal_size.width()
    }

    /// Turns the picture of tick `shown` into the one of `tick`, less than a
    /// loop later. Whether it changed or not, each row also has one tick in the
    /// loop on which it is redrawn in full; turns that were skipped are made up.
    fn render_update(&self, out: &mut FrameBuffer, state: &RenderState, shown: u64, tick: u64) {
        let loop_length = frame_count();
        let ticks = (tick - shown) as usize;
        let from = (shown % loop_length as u64) as usize;
        let to = (tick % loop_length as u64) as usize;
        let mut painter = Painter::new(self.palette);

        for (line, y) in (state.min_row..state.max_row).enumerate() {
            let ticks_since_turn = (to + loop_length - line % loop_length) % loop_length;
            if ticks_since_turn < ticks {
                out.push_cursor_position(line, 0);
                Self::render_row(out, &mut painter, state, to, y);
            } else {
                self.render_row_changes(out, &mut painter, state, (from, to), line, y);
            }
        }
    }

    fn render_row_changes(
        &self,
        out: &mut FrameBuffer,
        painter: &mut Painter,
        state: &RenderState,
        (from, to): (usize, usize),
        line: usize,
        y: i32,
    ) {
        let cell_width = self.palette.cell_width;
        // Where the cursor stands after the last change drawn in this row.
        let mut cursor = None;

        let columns = state.min_col..state.max_col;
        for_each_change(from, to, y, columns, |start, symbol, count| {
            match cursor {
                None => {
                    let column = (start - state.min_col) as usize * cell_width;
                    out.push_cursor_position(line, column);
                }
                Some(cursor) if cursor < start => {
                    out.push_cursor_right((start - cursor) as usize * cell_width);
                }
                Some(_) => {}
            }
            painter.paint(out, symbol, count);
            cursor = Some(start + count as i32);
        });

        if cursor == Some(state.max_col) {
            painter.finish_row(out);
        }
    }

    /// Redraws the line below the picture on its own.
    fn render_counter_update(
        &self,
        out: &mut FrameBuffer,
        state: &RenderState,
        elapsed_seconds: u64,
        backdrop: FrameSymbol,
    ) {
        if self.config.show_counter {
            out.push_cursor_position((state.max_row - state.min_row) as usize, 0);
            Painter::new(self.palette).paint(out, backdrop, 0);
            self.render_counter(out, state, elapsed_seconds);
        }
    }

    /// Draws the counter at the cursor, on the colour in effect there.
    fn render_counter(&self, out: &mut FrameBuffer, state: &RenderState, elapsed_seconds: u64) {
        if self.config.show_counter {
            const PREFIX: &[u8] = b"You have nyaned for ";
            const SUFFIX: &[u8] = b" seconds!";

            // ASCII palettes (Vt220/Vt100, and NO_COLOR) carry no background, so
            // the counter omits its color escapes there and stays colorless.
            let colored = self.palette.output.is_some();
            // Centering width is derived from the surrounding text length, not a
            // hardcoded constant, so the layout stays correct if the text changes.
            let text_len = (PREFIX.len() + SUFFIX.len()) as i32 + decimal_digits(elapsed_seconds);
            let margin = state.terminal_size.width() - text_len;
            // Wrapped text would scroll the whole picture, so a terminal too
            // narrow for the counter goes without it.
            let fits = margin >= 0;
            if fits {
                out.push_spaces(margin / 2);
                if colored {
                    out.push_bytes(b"\x1b[1;37m");
                }
                out.push_bytes(PREFIX);
                let _ = write!(out, "{elapsed_seconds}");
                out.push_bytes(SUFFIX);
            }
            out.push_bytes(b"\x1b[J");
            if colored {
                out.push_bytes(b"\x1b[0m");
            }
        }
    }
}

fn decimal_digits(mut value: u64) -> i32 {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

/// Stdout without std's line buffer, which would split every frame at its last
/// newline and send the rest in a second write.
fn unbuffered_stdout() -> io::Result<File> {
    let mut stdout = io::stdout();
    stdout.flush()?;
    Ok(File::from(stdout.as_fd().try_clone_to_owned()?))
}

pub(crate) fn run(
    config: Config,
    state: RenderState,
    palette: Palette,
    mut telnet_input: Option<SessionInput>,
) -> io::Result<RunOutcome> {
    let mut stdout = unbuffered_stdout()?;
    let mut buffer = FrameBuffer::with_capacity(32 * 1024);

    if config.set_title {
        buffer.push_bytes(b"\x1bkNyanyanyanyanyanyanya...\x1b\\");
        buffer.push_bytes(b"\x1b]1;Nyanyanyanyanyanyanya...\x07");
        buffer.push_bytes(b"\x1b]2;Nyanyanyanyanyanyanya...\x07");
    }

    if config.clear_screen {
        // Enter the alternate screen buffer so the animation runs on its own
        // screen and the terminal's prior contents/scrollback are restored on
        // exit (see runtime::restore_sequence).
        buffer.push_bytes(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[?25l");
    } else {
        buffer.push_bytes(b"\x1b[s");
    }
    stdout.write_all(buffer.as_bytes())?;

    if config.show_intro {
        show_intro(&mut stdout, config.telnet, config.clear_screen)?;
    }

    let mut reel = Reel::new(Renderer::new(&config, &palette), state);
    let mut render_loop = RenderLoop::new(config.delay);
    let mut benchmark = config.benchmark.then(BenchmarkTracker::new);
    let mut new_size = None;

    loop {
        // SIGWINCH reports the local terminal. A telnet client reports its own
        // between frames, below.
        if !config.telnet && take_resize_pending() {
            new_size = Some(terminal_size());
        }

        buffer.clear();
        if let Some(size) = new_size.take() {
            reel.resize(size);
            if config.clear_screen {
                // The previous frame was drawn for the old terminal size. Clear
                // the screen so a now-narrower (or shorter) frame cannot leave
                // stale cells along the right edge or below the animation.
                buffer.push_bytes(b"\x1b[0m\x1b[2J");
            }
        }
        reel.draw(
            &mut buffer,
            render_loop.tick(),
            render_loop.elapsed_seconds(),
        );
        stdout.write_all(buffer.as_bytes())?;
        if let Some(benchmark) = &mut benchmark {
            benchmark.record_frame(buffer.as_bytes().len());
        }

        if render_loop.finish_frame(config.frame_limit) {
            return Ok(RunOutcome::Finished {
                clear_screen: config.clear_screen,
                benchmark: benchmark.map(BenchmarkTracker::finish),
            });
        }

        render_loop.wait_for_next_tick();

        // Drain any client input that arrived during the frame. Placed after
        // the frame-limit check so finite runs (smoke tests, goldens) never
        // depend on stdin state.
        if let Some(input) = &mut telnet_input {
            match input.poll()? {
                Some(SessionEvent::Resize(size)) => new_size = Some(size),
                Some(SessionEvent::Quit | SessionEvent::Disconnected) => {
                    return Ok(RunOutcome::Finished {
                        clear_screen: config.clear_screen,
                        benchmark: benchmark.map(BenchmarkTracker::finish),
                    });
                }
                None => {}
            }
        }
    }
}

fn show_intro(out: &mut impl Write, telnet: bool, clear_screen: bool) -> io::Result<()> {
    let countdown_clock = 5;

    for k in 0..countdown_clock {
        let mut buffer = FrameBuffer::with_capacity(1024);
        buffer.push_newlines(telnet, 3);
        buffer.push_bytes(b"                             \x1b[1mNyancat Telnet Server\x1b[0m");
        buffer.push_newlines(telnet, 2);
        buffer.push_bytes(
            b"             original by \x1b[1;32mK. Lange\x1b[0m; Rust edition by \x1b[1;34mAndy\x1b[0m",
        );
        buffer.push_newlines(telnet, 2);
        buffer.push_bytes(b"        If things don't look right, try:");
        buffer.push_newlines(telnet, 1);
        buffer.push_bytes(b"                TERM=fallback telnet ...");
        buffer.push_newlines(telnet, 2);
        buffer.push_bytes(b"        Or on Windows:");
        buffer.push_newlines(telnet, 1);
        buffer.push_bytes(b"                telnet -t vtnt ...");
        buffer.push_newlines(telnet, 2);
        buffer.push_bytes(b"        Problems? Check the website:");
        buffer.push_newlines(telnet, 1);
        buffer.push_bytes(b"        \x1b[1;34mhttps://github.com/andyyahu/nyancat-rust\x1b[0m");
        buffer.push_newlines(telnet, 2);
        buffer.push_bytes(b"        This is a telnet server, remember your escape keys!");
        buffer.push_newlines(telnet, 1);
        // q and Ctrl-C come first because only they let the server restore
        // the terminal; after ^]quit the client has already hung up.
        buffer.push_bytes(
            b"                \x1b[1;31mq\x1b[0m or \x1b[1;31mCtrl-C\x1b[0m to exit (\x1b[1;31m^]quit\x1b[0m if that fails)",
        );
        buffer.push_newlines(telnet, 2);
        push_intro_countdown(&mut buffer, telnet, countdown_clock - k);

        out.write_all(buffer.as_bytes())?;
        thread::sleep(Duration::from_millis(400));
        if clear_screen {
            out.write_all(b"\x1b[H")?;
        } else {
            out.write_all(b"\x1b[u")?;
        }
    }

    if clear_screen {
        out.write_all(b"\x1b[H\x1b[2J\x1b[?25l")?;
    }

    Ok(())
}

fn push_intro_countdown(out: &mut FrameBuffer, telnet: bool, count: i32) {
    let _ = write!(out, "        Starting in {count}...                ");
    out.push_newlines(telnet, 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TerminalType;
    use screen::Screen;
    use std::fmt::Write as _;
    use std::{env, fs};

    fn bytes_contain(bytes: &[u8], needle: &[u8]) -> bool {
        bytes.windows(needle.len()).any(|window| window == needle)
    }

    fn render_test_frame_for_terminal(
        config: &Config,
        terminal_type: TerminalType,
        terminal_size: TerminalSize,
        elapsed_seconds: u64,
    ) -> Vec<u8> {
        let state = RenderState::new(config, terminal_size);
        let palette = Palette::new(terminal_type);
        let renderer = Renderer::new(config, &palette);
        let mut out = FrameBuffer::with_capacity(32 * 1024);

        renderer.render_frame(&mut out, &state, 0, elapsed_seconds);

        out.into_bytes()
    }

    fn render_test_frame(config: &Config, elapsed_seconds: u64) -> Vec<u8> {
        render_test_frame_for_terminal(
            config,
            TerminalType::Vt100Ascii,
            TerminalSize::new(80, 24),
            elapsed_seconds,
        )
    }

    /// Describes the animation itself: every frame in every palette as a
    /// viewer sees it, plus the default pace. The size leaves room around the
    /// 64-cell frame on all four sides, so the rainbow tail that continues
    /// past its left edge is part of the picture.
    fn describe_animation() -> String {
        const SIZE: (u16, u16) = (200, 70);
        const PALETTES: &[TerminalType] = &[
            TerminalType::Xterm256,
            TerminalType::Ansi16,
            TerminalType::Linux,
            TerminalType::Fallback,
            TerminalType::Vtnt,
            TerminalType::Vt220,
            TerminalType::Vt100Ascii,
            TerminalType::TrueColor,
        ];

        let config = Config {
            show_counter: false,
            ..Config::default()
        };
        let state = RenderState::new(&config, TerminalSize::new(SIZE.0, SIZE.1));
        let mut description = format!(
            "default delay {} ms\nscreen {}x{}\n",
            config.delay.as_millis(),
            SIZE.0,
            SIZE.1
        );

        for &terminal_type in PALETTES {
            let palette = Palette::new(terminal_type);
            let renderer = Renderer::new(&config, &palette);
            let frames: Vec<Vec<u8>> = (0..frame_count())
                .map(|frame_index| {
                    let mut out = FrameBuffer::with_capacity(32 * 1024);
                    out.push_frame_prefix(true);
                    renderer.render_frame(&mut out, &state, frame_index, 0);
                    out.into_bytes()
                })
                .collect();

            // The frames share one screen, as they do in a terminal.
            let mut screen = Screen::new(SIZE.0.into(), SIZE.1.into());
            for (frame_index, frame) in frames.iter().enumerate() {
                screen.draw(frame);
                writeln!(
                    description,
                    "{terminal_type:?} frame {frame_index} {:016x}",
                    screen.digest()
                )
                .unwrap();
            }
        }

        description
    }

    #[test]
    fn animation_matches_the_committed_baseline() {
        let actual = describe_animation();
        if let Some(path) = env::var_os("NYANCAT_WRITE_ANIMATION_BASELINE") {
            fs::write(path, actual).unwrap();
            return;
        }

        let baseline = include_str!("../tests/animation_baseline.txt");
        let first_change = baseline
            .lines()
            .zip(actual.lines())
            .find(|(before, now)| before != now);
        assert!(
            actual == baseline,
            "the animation no longer matches tests/animation_baseline.txt, first at {first_change:?}.\n\
             If the change is deliberate, run scripts/update_goldens.sh and commit the new baseline."
        );
    }

    #[test]
    fn xterm_frame_uses_256_color_sequences() {
        let config = Config {
            show_counter: false,
            ..Config::default()
        };
        let out = render_test_frame_for_terminal(
            &config,
            TerminalType::Xterm256,
            TerminalSize::new(80, 24),
            0,
        );

        assert!(bytes_contain(&out, b"\x1b[48;5;17m"));
        assert!(bytes_contain(&out, b"\x1b[48;5;196m"));
        assert!(!bytes_contain(&out, b"\x1b[48;2;"));
    }

    #[test]
    fn truecolor_frame_uses_24_bit_color_sequences() {
        let config = Config {
            show_counter: false,
            ..Config::default()
        };
        let out = render_test_frame_for_terminal(
            &config,
            TerminalType::TrueColor,
            TerminalSize::new(80, 24),
            0,
        );

        assert!(bytes_contain(&out, b"\x1b[48;2;0;49;105m"));
        assert!(bytes_contain(&out, b"\x1b[48;2;255;25;0m"));
        assert!(!bytes_contain(&out, b"\x1b[48;5;"));
    }

    #[test]
    fn vt100_ascii_frame_uses_plain_text_symbols() {
        let config = Config {
            show_counter: false,
            ..Config::default()
        };
        let out = render_test_frame_for_terminal(
            &config,
            TerminalType::Vt100Ascii,
            TerminalSize::new(40, 24),
            0,
        );

        assert!(bytes_contain(&out, b"@"));
        assert!(bytes_contain(&out, b"#"));
        assert!(!bytes_contain(&out, b"\x1b["));
    }

    #[test]
    fn counter_uses_supplied_elapsed_seconds() {
        let config = Config::default();
        let out = render_test_frame(&config, 42);

        assert!(bytes_contain(&out, b"You have nyaned for 42 seconds!"));
    }

    #[test]
    fn counter_can_be_disabled() {
        let config = Config {
            show_counter: false,
            ..Config::default()
        };
        let out = render_test_frame(&config, 42);

        assert!(!bytes_contain(&out, b"You have nyaned for"));
    }

    #[test]
    fn telnet_mode_uses_telnet_newlines() {
        let config = Config {
            telnet: true,
            show_counter: false,
            ..Config::default()
        };
        let out = render_test_frame(&config, 0);

        assert!(bytes_contain(&out, b"\r\0\n"));
        assert!(!bytes_contain(&out, b"\n\n"));
    }

    #[test]
    fn intro_countdown_uses_telnet_newline() {
        let mut out = FrameBuffer::with_capacity(64);

        push_intro_countdown(&mut out, true, 5);

        assert_eq!(
            out.as_bytes(),
            b"        Starting in 5...                \r\0\n"
        );
    }

    #[test]
    fn decimal_digits_counts_without_formatting() {
        assert_eq!(decimal_digits(0), 1);
        assert_eq!(decimal_digits(9), 1);
        assert_eq!(decimal_digits(10), 2);
        assert_eq!(decimal_digits(999), 3);
        assert_eq!(decimal_digits(1_000), 4);
        assert_eq!(decimal_digits(u64::MAX), 20);
    }
}
