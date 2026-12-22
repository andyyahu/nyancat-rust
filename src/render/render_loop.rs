use crate::cli::FrameLimit;
use std::thread;
use std::time::{Duration, Instant};

/// Decides which picture is due. Tick `n` belongs to the moment `n * delay`
/// after the start, whatever happened before it, so a late wake-up is not
/// carried into the frames that follow.
pub(super) struct RenderLoop {
    start: Instant,
    /// Time since `start` when the current tick began.
    now: Duration,
    delay: Duration,
    tick: u64,
    frames_rendered: u32,
}

impl RenderLoop {
    pub(super) fn new(delay: Duration) -> Self {
        Self {
            start: Instant::now(),
            now: Duration::ZERO,
            delay,
            tick: 0,
            frames_rendered: 0,
        }
    }

    pub(super) fn tick(&self) -> u64 {
        self.tick
    }

    pub(super) fn elapsed_seconds(&self) -> u64 {
        self.now.as_secs()
    }

    /// Counts the frame that was just written and reports whether it was the
    /// last one asked for.
    pub(super) fn finish_frame(&mut self, frame_limit: Option<FrameLimit>) -> bool {
        self.frames_rendered = self.frames_rendered.saturating_add(1);
        frame_limit.is_some_and(|limit| self.frames_rendered == limit.get())
    }

    /// Sleeps until the next tick is due. A caller that is already late gets
    /// the tick the clock has reached instead, without a pause.
    pub(super) fn wait_for_next_tick(&mut self) {
        self.now = self.start.elapsed();
        let next = self.tick + 1;
        let due = Duration::from_nanos(self.delay.as_nanos() as u64 * next);
        if let Some(early) = due.checked_sub(self.now).filter(|early| !early.is_zero()) {
            thread::sleep(early);
            self.now = self.start.elapsed();
        }
        self.tick = next.max(tick_at(self.now, self.delay));
    }
}

/// The tick that is due after `elapsed`. Without a delay there is no schedule
/// to be late for, and ticks only follow one another.
fn tick_at(elapsed: Duration, delay: Duration) -> u64 {
    elapsed
        .as_nanos()
        .checked_div(delay.as_nanos())
        .unwrap_or(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_loop_without_delay_takes_every_tick() {
        let mut render_loop = RenderLoop::new(Duration::ZERO);

        for tick in 0..30 {
            assert_eq!(render_loop.tick(), tick);
            render_loop.wait_for_next_tick();
        }
    }

    #[test]
    fn render_loop_reports_the_frame_limit() {
        let mut render_loop = RenderLoop::new(Duration::ZERO);

        assert!(!render_loop.finish_frame(FrameLimit::new(2)));
        assert!(render_loop.finish_frame(FrameLimit::new(2)));
        assert!(!render_loop.finish_frame(None));
    }

    #[test]
    fn late_wake_ups_do_not_add_up() {
        let delay = Duration::from_millis(5);
        let mut render_loop = RenderLoop::new(delay);

        for _ in 0..20 {
            // Work that takes a different share of every tick.
            thread::sleep(Duration::from_millis(render_loop.tick() % 4));
            render_loop.wait_for_next_tick();
            // Never early, however long the work took.
            assert!(render_loop.now >= delay * render_loop.tick() as u32);
        }

        // The last tick is still the one its own moment on the clock asks for.
        assert_eq!(render_loop.tick(), tick_at(render_loop.now, delay));
    }

    #[test]
    fn a_stall_skips_to_the_tick_the_clock_has_reached() {
        let delay = Duration::from_millis(10);
        let mut render_loop = RenderLoop::new(delay);

        thread::sleep(delay * 5);
        render_loop.wait_for_next_tick();

        assert!(render_loop.tick() >= 5);
        assert_eq!(render_loop.tick(), tick_at(render_loop.now, delay));
    }

    #[test]
    fn ticks_follow_the_clock() {
        let delay = Duration::from_millis(90);

        assert_eq!(tick_at(Duration::ZERO, delay), 0);
        assert_eq!(tick_at(Duration::from_millis(89), delay), 0);
        assert_eq!(tick_at(Duration::from_millis(90), delay), 1);
        assert_eq!(tick_at(Duration::from_secs(9), delay), 100);
        assert_eq!(tick_at(Duration::from_secs(9), Duration::ZERO), 0);
    }
}
