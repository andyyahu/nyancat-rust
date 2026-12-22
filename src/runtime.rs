use crate::output::{EarlyEnd, Output};
use crate::sys;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static CLEAR_SCREEN_ON_EXIT: AtomicBool = AtomicBool::new(true);
static RESIZE_PENDING: AtomicBool = AtomicBool::new(false);

/// How long an exit signal waits for stdout to take the restore sequence. Long
/// enough for a busy terminal to drain its backlog (the restore still lands in
/// `--benchmark` mode), short enough that a reader which has stopped draining
/// altogether cannot keep SIGTERM/SIGINT/SIGHUP from ending the process.
const SIGNAL_RESTORE_GRACE: Duration = Duration::from_secs(1);

pub(crate) fn take_resize_pending() -> bool {
    RESIZE_PENDING.swap(false, Ordering::Relaxed)
}

pub(crate) struct TerminalSession {
    output: Output,
    clear_screen: bool,
}

impl TerminalSession {
    pub(crate) fn new(output: Output, clear_screen: bool) -> io::Result<Self> {
        CLEAR_SCREEN_ON_EXIT.store(clear_screen, Ordering::Relaxed);
        install_signal_handlers()?;
        Ok(Self {
            output,
            clear_screen,
        })
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), EarlyEnd> {
        self.output.send(bytes)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // How the session ended is already decided, and when it ended because
        // nobody reads any more this goes nowhere either.
        let _ = self.output.send(restore_sequence(self.clear_screen));
    }
}

/// SIGPIPE is left out on purpose. Rust's runtime ignores it before `main`, so
/// a reader that went away shows up as an ordinary write error, and one place
/// decides what that means. A handler would be a second one, and it would have
/// to end the process from wherever the write happened to be.
fn install_signal_handlers() -> io::Result<()> {
    sys::install_signal_handler(sys::Signal::Hangup, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Interrupt, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Terminate, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::WindowChanged, handle_resize_signal)
}

extern "C" fn handle_exit_signal(signal_number: i32) {
    sys::write_stdout_raw(
        restore_sequence(CLEAR_SCREEN_ON_EXIT.load(Ordering::Relaxed)),
        sys::PollTimeout::from_duration(SIGNAL_RESTORE_GRACE),
    );
    if !sys::reraise_with_default(signal_number) {
        sys::exit(128 + signal_number);
    }
}

extern "C" fn handle_resize_signal(_: i32) {
    RESIZE_PENDING.store(true, Ordering::Relaxed);
}

fn restore_sequence(clear_screen: bool) -> &'static [u8] {
    if clear_screen {
        // Show the cursor, reset attributes, and leave the alternate screen
        // buffer, which restores the terminal contents present before startup.
        b"\x1b[?25h\x1b[0m\x1b[?1049l"
    } else {
        b"\x1b[0m\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_sequence_leaves_alternate_screen_when_clearing() {
        assert_eq!(restore_sequence(true), b"\x1b[?25h\x1b[0m\x1b[?1049l");
    }

    #[test]
    fn restore_sequence_preserves_screen_when_requested() {
        assert_eq!(restore_sequence(false), b"\x1b[0m\n");
    }
}
