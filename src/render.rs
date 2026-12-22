mod benchmark;
mod frame_buffer;
mod palette;
mod picture;
mod reel;
mod render_loop;
#[cfg(test)]
mod screen;

use crate::animation::{FRAME_HEIGHT, FRAME_WIDTH, FrameSymbol, frame_count};
use crate::cli::Config;
use crate::crop::{AxisCrop, Crop};
use crate::output::EarlyEnd;
use crate::runtime::{TerminalSession, Viewer};
use crate::terminal::{Canvas, TerminalSize};
pub(crate) use benchmark::BenchmarkReport;
use benchmark::BenchmarkTracker;
use frame_buffer::FrameBuffer;
pub(crate) use palette::Palette;
use picture::{for_each_change, for_each_run};
use reel::Reel;
use render_loop::RenderLoop;
use std::io::{self, Write};
use std::ops::Range;
use std::thread;
use std::time::Duration;

/// The part of the animation that is shown, and the size of the terminal it is
/// laid out for. On a terminal it always fits, so no picture wraps or scrolls,
/// and none takes more work than the terminal is large.
pub(crate) struct RenderState {
    terminal_size: TerminalSize,
    rows: Range<i32>,
    cols: Range<i32>,
}

impl RenderState {
    pub(crate) fn new(config: &Config, palette: &Palette, canvas: Canvas) -> Self {
        let Crop { rows, cols } = config.crop;
        let resolve = match canvas {
            Canvas::Terminal(_) => AxisCrop::fit,
            Canvas::Endless => AxisCrop::resolve,
        };
        let terminal_size = canvas.size();
        // Every row ends in a newline, so the picture needs the line below it
        // even without the counter.
        let row_room = terminal_size.height() - 1;
        let col_room = terminal_size.width() / palette.cell_width as i32;
        Self {
            terminal_size,
            rows: resolve(rows, FRAME_HEIGHT, row_room),
            cols: resolve(cols, FRAME_WIDTH, col_room),
        }
    }

    /// Reports a crop that leaves nothing of the picture. `uncropped` is what
    /// the same terminal shows without one.
    pub(crate) fn check_crop(&self, uncropped: &Self) -> io::Result<()> {
        for (axis, cells, all) in [
            ("row", &self.rows, &uncropped.rows),
            ("column", &self.cols, &uncropped.cols),
        ] {
            if cells.is_empty() && !all.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "the {axis} crop leaves nothing to show; at {}x{} the {axis}s go from {} to {}",
                        self.terminal_size.width(),
                        self.terminal_size.height(),
                        all.start,
                        all.end
                    ),
                ));
            }
        }
        Ok(())
    }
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
        if self.palette.has_color() {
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
        for y in state.rows.clone() {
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
        for_each_run(frame_index, y, state.cols.clone(), |symbol, count| {
            painter.paint(out, symbol, count);
        });
        painter.finish_row(out);
    }

    /// Whether single cells can be addressed: the picture starts at a known
    /// place, and it fits, so that nothing wraps or scrolls.
    fn can_update(&self, state: &RenderState) -> bool {
        let rows = state.rows.len() as i32;
        let columns = state.cols.len() as i32 * self.palette.cell_width as i32;

        self.config.clear_screen
            && rows > 0
            && columns > 0
            && rows < state.terminal_size.height()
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

        for (line, y) in state.rows.clone().enumerate() {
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

        for_each_change(from, to, y, state.cols.clone(), |start, symbol, count| {
            match cursor {
                None => {
                    let column = (start - state.cols.start) as usize * cell_width;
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

        if cursor == Some(state.cols.end) {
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
            out.push_cursor_position(state.rows.len(), 0);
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
            let colored = self.palette.has_color();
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

/// Shows the animation until the frame limit is reached, and returns the
/// benchmark report if one was asked for.
pub(crate) fn run(
    config: &Config,
    state: RenderState,
    palette: &Palette,
    mut viewer: Viewer,
    session: &mut TerminalSession,
) -> Result<Option<BenchmarkReport>, EarlyEnd> {
    if config.show_intro {
        show_intro(session, config, palette)?;
    }

    let mut reel = Reel::new(Renderer::new(config, palette), state);
    let mut buffer = FrameBuffer::with_capacity(32 * 1024);
    let mut render_loop = RenderLoop::new(config.delay);
    let mut benchmark = config.benchmark.then(BenchmarkTracker::new);

    if !config.clear_screen {
        buffer.push_room(config.telnet, reel.lines());
    }
    loop {
        reel.draw(
            &mut buffer,
            render_loop.tick(),
            render_loop.elapsed_seconds(),
        );
        session.send(buffer.as_bytes())?;
        if let Some(benchmark) = &mut benchmark {
            benchmark.record_frame(buffer.as_bytes().len());
        }

        if render_loop.finish_frame(config.frame_limit) {
            return Ok(benchmark.map(BenchmarkTracker::finish));
        }

        render_loop.wait_for_next_tick();

        buffer.clear();
        // Placed after the frame limit check so finite runs (smoke tests,
        // goldens) never depend on what a telnet client sends.
        if let Some(canvas) = viewer.poll_resize()? {
            reel.resize(canvas);
            // The last picture was drawn for the old size. What a narrower or
            // shorter one does not cover would stay.
            if config.clear_screen {
                buffer.push_bytes(b"\x1b[0m\x1b[2J");
            } else {
                buffer.push_bytes(b"\x1b[u\x1b[0m\x1b[J");
                buffer.push_room(config.telnet, reel.lines());
            }
        }
    }
}

fn show_intro(
    session: &mut TerminalSession,
    config: &Config,
    palette: &Palette,
) -> Result<(), EarlyEnd> {
    const COUNTDOWN: u32 = 5;
    const STEP: Duration = Duration::from_millis(400);

    let text = intro_text(palette.has_color());
    let mut buffer = FrameBuffer::with_capacity(1024);
    if !config.clear_screen {
        buffer.push_room(config.telnet, text.lines().count() + 1);
    }
    for count in (1..=COUNTDOWN).rev() {
        push_intro(&mut buffer, config.telnet, &text, count);
        session.send(buffer.as_bytes())?;
        thread::sleep(STEP);

        buffer.clear();
        buffer.push_frame_prefix(config.clear_screen);
    }

    buffer.push_bytes(b"\x1b[J");
    session.send(buffer.as_bytes())
}

/// The introduction. Where the animation has no colour, it has none either.
fn intro_text(colored: bool) -> String {
    let style = |attributes: &str, text: &str| {
        if colored {
            format!("\x1b[{attributes}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    };
    let title = style("1", "Nyancat Telnet Server");
    let original_author = style("1;32", "K. Lange");
    let author = style("1;34", "Andy");
    let website = style("1;34", "https://github.com/andyyahu/nyancat-rust");
    // q and Ctrl-C come first because only they let the server clear the screen
    // behind it; after ^]quit the client has already hung up.
    let [q, ctrl_c, hang_up] = ["q", "Ctrl-C", "^]quit"].map(|keys| style("1;31", keys));

    format!(
        "


                             {title}

             original by {original_author}; Rust edition by {author}

        If things don't look right, try:
                TERM=fallback telnet ...

        Or on Windows:
                telnet -t vtnt ...

        Problems? Check the website:
        {website}

        This is a telnet server, remember your escape keys!
                {q} or {ctrl_c} to exit ({hang_up} if that fails)

"
    )
}

fn push_intro(out: &mut FrameBuffer, telnet: bool, text: &str, count: u32) {
    for line in text.lines() {
        out.push_bytes(line.as_bytes());
        out.push_newlines(telnet, 1);
    }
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
        let palette = Palette::new(terminal_type);
        let state = RenderState::new(config, &palette, Canvas::Terminal(terminal_size));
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
        const SIZE: TerminalSize = TerminalSize::new(200, 70);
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
        let mut description = format!(
            "default delay {} ms\nscreen {}x{}\n",
            config.delay.as_millis(),
            SIZE.width(),
            SIZE.height()
        );

        for &terminal_type in PALETTES {
            let palette = Palette::new(terminal_type);
            let state = RenderState::new(&config, &palette, Canvas::Terminal(SIZE));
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
            let mut screen = Screen::new(SIZE.width() as usize, SIZE.height() as usize);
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

    /// The palette for a real VT100 has one character per cell, not two.
    #[test]
    fn a_vt100_screen_is_filled_from_edge_to_edge() {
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

        let rows: Vec<&[u8]> = out.trim_ascii_end().split(|&byte| byte == b'\n').collect();
        assert_eq!(rows.len(), 23);
        assert!(rows.iter().all(|row| row.len() == 40));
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
    fn the_intro_ends_every_line_the_way_telnet_wants_it() {
        let mut out = FrameBuffer::with_capacity(1024);

        push_intro(&mut out, true, &intro_text(true), 5);

        let lines: Vec<_> = out.as_bytes().split(|&byte| byte == b'\n').collect();
        let (last, lines) = lines.split_last().unwrap();
        assert!(last.is_empty());
        assert!(lines.iter().all(|line| line.ends_with(b"\r\0")));
        assert_eq!(
            lines.last().unwrap(),
            b"        Starting in 5...                \r\0"
        );
    }

    #[test]
    fn the_intro_has_colour_only_where_the_animation_has() {
        let colored = intro_text(true);
        let plain = intro_text(false);

        assert!(colored.contains("\x1b[1;31mq\x1b[0m or "));
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("q or Ctrl-C to exit (^]quit if that fails)"));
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
