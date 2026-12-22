//! Keeps the terminal showing the picture that is due.
//!
//! The animation is a closed loop of pictures, so what changes from each one
//! to the next is known in advance for a given size and palette. The reel
//! works those updates out once and then replays them. Damage done by anyone
//! else is invisible from here, because a terminal never reports it. Every
//! update therefore also redraws one row in twelve in full, which replaces the
//! whole picture once per loop.

use super::frame_buffer::FrameBuffer;
use super::picture::symbol_at;
use super::{RenderState, Renderer};
use crate::animation::{FrameSymbol, frame_count};
use crate::terminal::Canvas;

pub(super) struct Reel<'a> {
    renderer: Renderer<'a>,
    state: RenderState,
    updates: Option<Updates>,
    /// The tick whose picture is on the terminal, as far as an update can
    /// build on it.
    shown: Option<u64>,
    counter: Option<Counter>,
}

/// Everything the counter line depends on: the time, and the last cell of the
/// picture, whose colour carries on behind it.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Counter {
    seconds: u64,
    backdrop: FrameSymbol,
}

impl<'a> Reel<'a> {
    pub(super) fn new(renderer: Renderer<'a>, state: RenderState) -> Self {
        Self {
            renderer,
            state,
            updates: None,
            shown: None,
            counter: None,
        }
    }

    /// How many lines a picture takes, not counting the one it ends on.
    pub(super) fn lines(&self) -> usize {
        self.state.rows.len()
    }

    pub(super) fn resize(&mut self, canvas: Canvas) {
        self.state = RenderState::new(self.renderer.config, self.renderer.palette, canvas);
        self.updates = None;
        self.shown = None;
    }

    /// Appends what turns the terminal's current contents into the picture
    /// that is due at `tick`.
    pub(super) fn draw(&mut self, out: &mut FrameBuffer, tick: u64, seconds: u64) {
        let Self {
            renderer, state, ..
        } = self;
        let loop_length = frame_count() as u64;
        let frame_index = (tick % loop_length) as usize;
        let counter = Counter {
            seconds,
            backdrop: symbol_at(frame_index, state.rows.end - 1, state.cols.end - 1),
        };

        match self.shown {
            Some(shown) if tick - shown < loop_length => {
                if tick == shown + 1 {
                    let updates = self
                        .updates
                        .get_or_insert_with(|| Updates::new(renderer, state));
                    out.push_bytes(updates.leading_to(frame_index));
                } else {
                    renderer.render_update(out, state, shown, tick);
                }
                if self.counter != Some(counter) {
                    renderer.render_counter_update(out, state, seconds, counter.backdrop);
                }
                // Leave the cursor where keys that the terminal echoes do no
                // harm. On the last line, Enter would scroll the picture.
                out.push_bytes(b"\x1b[H");
            }
            _ => {
                out.push_frame_prefix(renderer.config.clear_screen);
                renderer.render_frame(out, state, frame_index, seconds);
            }
        }
        if renderer.config.telnet && renderer.palette.has_color() {
            // A client can hang up after any frame. Whatever is printed on that
            // terminal next must not take on the last colour drawn.
            out.push_bytes(b"\x1b[0m");
        }

        self.shown = renderer.can_update(state).then_some(tick);
        self.counter = Some(counter);
    }
}

/// The update leading to each picture from the one before it, end to end.
struct Updates {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Updates {
    fn new(renderer: &Renderer, state: &RenderState) -> Self {
        let loop_length = frame_count() as u64;
        let mut out = FrameBuffer::with_capacity(0);
        let ends = (loop_length..2 * loop_length)
            .map(|tick| {
                renderer.render_update(&mut out, state, tick - 1, tick);
                out.as_bytes().len()
            })
            .collect();

        let mut bytes = out.into_bytes();
        bytes.shrink_to_fit();
        Self { bytes, ends }
    }

    fn leading_to(&self, frame_index: usize) -> &[u8] {
        let start = match frame_index {
            0 => 0,
            _ => self.ends[frame_index - 1],
        };
        &self.bytes[start..self.ends[frame_index]]
    }
}

#[cfg(test)]
mod tests {
    use super::super::screen::Screen;
    use super::*;
    use crate::cli::{CliAction, Config, parse_args};
    use crate::render::Palette;
    use crate::terminal::{TerminalSize, TerminalType};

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

    /// One session on one terminal, fed only by a `Reel`.
    struct Session<'a> {
        config: &'a Config,
        palette: &'a Palette,
        size: TerminalSize,
        reel: Reel<'a>,
        screen: Screen<'static>,
    }

    impl<'a> Session<'a> {
        fn new(config: &'a Config, palette: &'a Palette, size: TerminalSize) -> Self {
            Self {
                config,
                palette,
                size,
                reel: Reel::new(
                    Renderer::new(config, palette),
                    RenderState::new(config, palette, Canvas::Terminal(size)),
                ),
                screen: blank(size),
            }
        }

        fn draw(&mut self, tick: u64) -> &'static [u8] {
            let mut out = FrameBuffer::with_capacity(0);
            self.reel.draw(&mut out, tick, seconds(tick));
            let bytes = out.into_bytes().leak();
            self.screen.draw(bytes);
            bytes
        }

        /// Whether the screen shows what a complete frame would have drawn.
        fn is_current(&self, tick: u64) -> bool {
            let mut out = FrameBuffer::with_capacity(0);
            out.push_frame_prefix(true);
            Renderer::new(self.config, self.palette).render_frame(
                &mut out,
                &RenderState::new(self.config, self.palette, Canvas::Terminal(self.size)),
                (tick % frame_count() as u64) as usize,
                seconds(tick),
            );
            let mut expected = blank(self.size);
            expected.draw(out.into_bytes().leak());
            self.screen.matches(&expected)
        }
    }

    fn blank(size: TerminalSize) -> Screen<'static> {
        Screen::new(size.width() as usize, size.height() as usize)
    }

    fn seconds(tick: u64) -> u64 {
        tick * 90 / 1000
    }

    fn config(options: &[&str]) -> Config {
        let args: Vec<String> = ["nyancat"]
            .iter()
            .chain(options)
            .map(|arg| arg.to_string())
            .collect();
        match parse_args(&args) {
            Ok(CliAction::Run(config)) => config,
            other => panic!("{options:?} should start the animation, not {other:?}"),
        }
    }

    #[test]
    fn updates_show_what_complete_frames_would() {
        let cases = [
            (vec![], vec![(80, 24), (81, 25), (29, 9), (200, 70)]),
            (vec!["--telnet", "--no-counter"], vec![(80, 24)]),
            // Larger than the terminal, on both axes and on one side.
            (
                vec!["--width=100", "--height=100"],
                vec![(80, 24), (81, 25)],
            ),
            (vec!["--min-rows=-10", "--max-cols=70"], vec![(80, 24)]),
            // Ends inside the cat, so the last column moves and an odd terminal
            // width leaves a gap to fill.
            (vec!["--max-cols=30"], vec![(80, 24), (81, 25)]),
            // Ends inside the rainbow tail, so the counter line changes colour.
            (
                vec!["--max-rows=33", "--min-cols=-9", "--max-cols=0"],
                vec![(80, 24), (200, 70)],
            ),
        ];
        // Every step within the loop and past it, then a run without skips.
        let steps = (0..14).chain([60]).chain([1; 26]);
        let ticks: Vec<u64> = steps
            .scan(0, |tick, step| {
                *tick += step;
                Some(*tick)
            })
            .collect();

        for (options, sizes) in cases {
            let config = config(&options);
            for &terminal_type in PALETTES {
                let palette = Palette::new(terminal_type);
                for &(width, height) in &sizes {
                    let size = TerminalSize::new(width, height);
                    let mut session = Session::new(&config, &palette, size);
                    for &tick in &ticks {
                        session.draw(tick);
                        assert!(
                            session.is_current(tick),
                            "{options:?} as {terminal_type:?} at {width}x{height}, tick {tick}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn no_frame_leaves_its_colours_on_a_telnet_client() {
        for options in [
            &["--telnet"][..],
            &["--telnet", "--no-counter"],
            &["--telnet", "--no-clear", "--no-counter"],
        ] {
            let config = config(options);
            let palette = Palette::new(TerminalType::Xterm256);
            let size = TerminalSize::new(80, 24);
            let mut reel = Reel::new(
                Renderer::new(&config, &palette),
                RenderState::new(&config, &palette, Canvas::Terminal(size)),
            );

            for tick in [0, 1, 2, 4, 30] {
                let mut out = FrameBuffer::with_capacity(0);
                reel.draw(&mut out, tick, seconds(tick));
                assert!(
                    out.as_bytes().ends_with(b"\x1b[0m"),
                    "{options:?}, tick {tick}"
                );
            }
        }
    }

    #[test]
    fn a_loop_of_updates_replaces_everything_on_the_screen() {
        let config = config(&[]);
        let palette = Palette::new(TerminalType::Xterm256);
        let size = TerminalSize::new(81, 25);

        // Whatever tick the damage falls on, and also if every other tick is
        // skipped afterwards.
        for damaged in 0..frame_count() as u64 {
            for step in [1, 2, 5, 7] {
                let mut session = Session::new(&config, &palette, size);
                session.draw(damaged);
                session.screen = blank(size);

                let mut tick = damaged;
                while tick < damaged + frame_count() as u64 {
                    tick += step;
                    session.draw(tick);
                }
                assert!(
                    session.is_current(tick),
                    "damage at {damaged}, steps of {step}"
                );
            }
        }
    }

    #[test]
    fn an_update_reaches_a_standard_terminal_in_one_read() {
        // Linux hands a terminal emulator at most this much of a PTY at a
        // time, and whatever needs a second read can show up half drawn.
        const PTY_READ: usize = 4095;
        let config = config(&[]);

        for &terminal_type in PALETTES {
            let palette = Palette::new(terminal_type);
            let mut session = Session::new(&config, &palette, TerminalSize::new(80, 24));
            session.draw(0);
            for tick in 1..=2 * frame_count() as u64 {
                assert!(session.draw(tick).len() <= PTY_READ, "{terminal_type:?}");
            }
        }
    }

    #[test]
    fn a_complete_frame_follows_a_resize_and_a_missed_loop() {
        const COMPLETE: &[u8] = b"\x1b[H\x1b[48;5;";
        let config = config(&[]);
        let palette = Palette::new(TerminalType::Xterm256);
        let mut session = Session::new(&config, &palette, TerminalSize::new(80, 24));

        assert!(session.draw(0).starts_with(COMPLETE));
        assert!(!session.draw(1).starts_with(COMPLETE));
        assert!(!session.draw(12).starts_with(COMPLETE));
        assert!(session.draw(24).starts_with(COMPLETE));

        session.size = TerminalSize::new(40, 10);
        session.screen = blank(session.size);
        session.reel.resize(Canvas::Terminal(session.size));
        assert!(session.draw(25).starts_with(COMPLETE));
        assert!(!session.draw(26).starts_with(COMPLETE));
        assert!(session.is_current(26));
    }

    #[test]
    fn a_crop_outside_of_a_small_window_is_back_when_the_window_grows() {
        let config = config(&["--min-rows=40"]);
        let palette = Palette::new(TerminalType::Xterm256);
        let mut session = Session::new(&config, &palette, TerminalSize::new(80, 24));
        session.draw(0);
        assert_eq!(session.reel.state.rows, 40..43);

        for (tick, height, visible) in [(1, 16, false), (4, 24, true)] {
            session.size = TerminalSize::new(80, height);
            session.screen = blank(session.size);
            session.reel.resize(Canvas::Terminal(session.size));
            assert_eq!(!session.reel.state.rows.is_empty(), visible);
            for tick in tick..tick + 3 {
                session.draw(tick);
                assert!(session.is_current(tick), "tick {tick}");
            }
        }
    }

    #[test]
    fn a_picture_that_cannot_be_addressed_is_always_complete() {
        // Drawn wherever the cursor was, or into a pipe and too large for the
        // terminal that is assumed behind it.
        let terminal = Canvas::Terminal(TerminalSize::new(80, 24));
        for (options, canvas) in [
            (&["--no-clear"], terminal),
            (&["--width=41"], Canvas::Endless),
            (&["--height=24"], Canvas::Endless),
        ] {
            let config = config(options);
            let palette = Palette::new(TerminalType::Xterm256);
            let mut reel = Reel::new(
                Renderer::new(&config, &palette),
                RenderState::new(&config, &palette, canvas),
            );

            for tick in 0..14 {
                let mut drawn = FrameBuffer::with_capacity(0);
                reel.draw(&mut drawn, tick, 0);
                let mut complete = FrameBuffer::with_capacity(0);
                complete.push_frame_prefix(config.clear_screen);
                Renderer::new(&config, &palette).render_frame(
                    &mut complete,
                    &RenderState::new(&config, &palette, canvas),
                    (tick % frame_count() as u64) as usize,
                    0,
                );
                assert_eq!(drawn.as_bytes(), complete.as_bytes(), "{options:?}");
            }
        }
    }
}
