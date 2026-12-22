//! The terminal is borrowed. [`TerminalSession`] takes it over and hands it
//! back, and nothing else changes its modes.

use crate::cli::Config;
use crate::output::{EarlyEnd, Output};
use crate::sys;
use crate::telnet::SessionInput;
use crate::terminal::{TerminalSize, terminal_size};
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long a signal handler waits for stdout to take a sequence. Long enough
/// for a busy terminal to drain its backlog (the restore still lands in
/// `--benchmark` mode), short enough that a reader which has stopped draining
/// altogether cannot keep a signal from ending or stopping the process.
const SIGNAL_GRACE: Duration = Duration::from_secs(1);

/// The loan as the signal handlers see it: what was borrowed, settled before
/// the first handler is installed, and whether it is out at the moment.
static LOAN: OnceLock<Loan> = OnceLock::new();
static BORROWED: AtomicBool = AtomicBool::new(false);
static RESIZE_PENDING: AtomicBool = AtomicBool::new(false);

/// What a session borrows from the terminal, and therefore has to hand back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Loan {
    screen: Screen,
    title: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Screen {
    /// A screen of its own, without a cursor. The one in use before, with
    /// everything on it, is still there afterwards.
    Alternate,
    /// The one in use, wiped, without a cursor. For a telnet client, who can
    /// hang up before anything is handed back: on this screen their shell
    /// goes on, while the alternate one would keep them until they reset it.
    Wiped,
    /// None. The animation is drawn at the cursor (`--no-clear`).
    Inline,
}

impl Loan {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            screen: match (config.clear_screen, config.telnet) {
                (true, false) => Screen::Alternate,
                (true, true) => Screen::Wiped,
                (false, _) => Screen::Inline,
            },
            title: config.set_title,
        }
    }

    /// The sequences that take the terminal over.
    const fn taking(self) -> [&'static [u8]; 2] {
        // Saves the title on the terminal's own stack (XTWINOPS) before setting
        // it. The name of a screen or tmux window (ESC k) is left alone: nothing
        // saves that one, and terminals that do not know the sequence print it.
        let title: &[u8] = if self.title {
            b"\x1b[22;0t\x1b]0;Nyanyanyanyanyanyanya...\x07"
        } else {
            b""
        };
        let screen: &[u8] = match self.screen {
            Screen::Alternate => b"\x1b[?1049h\x1b[H\x1b[2J\x1b[?25l",
            Screen::Wiped => b"\x1b[H\x1b[2J\x1b[?25l",
            Screen::Inline => b"\x1b[s",
        };
        [title, screen]
    }

    /// The sequences that hand it back, last taken first.
    const fn returning(self) -> [&'static [u8]; 2] {
        let screen: &[u8] = match self.screen {
            Screen::Alternate => b"\x1b[?25h\x1b[0m\x1b[?1049l",
            Screen::Wiped => b"\x1b[?25h\x1b[0m\x1b[H\x1b[2J",
            Screen::Inline => b"\x1b[0m\n",
        };
        // Only a title that was saved may be taken off the stack again. The
        // next one there belongs to somebody else.
        let title: &[u8] = if self.title { b"\x1b[23;0t" } else { b"" };
        [screen, title]
    }
}

/// The terminal while it is on loan. It is handed back when this is dropped,
/// or by a signal handler when the process ends or stops before that.
pub(crate) struct TerminalSession {
    output: Output,
    loan: Loan,
}

impl TerminalSession {
    pub(crate) fn enter(output: Output, loan: Loan) -> Result<Self, EarlyEnd> {
        let loan = *LOAN.get_or_init(|| loan);
        install_signal_handlers()?;

        // Any part of the sequences may arrive even if the write fails, so the
        // loan starts before it.
        let mut session = Self { output, loan };
        BORROWED.store(true, Ordering::Relaxed);
        session.send(&loan.taking().concat())?;
        Ok(session)
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), EarlyEnd> {
        self.output.send(bytes)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // How the session ended is already decided, and when it ended because
        // nobody reads any more this goes nowhere either.
        let _ = self.output.send(&self.loan.returning().concat());
        BORROWED.store(false, Ordering::Relaxed);
    }
}

/// How a session hears from whoever is watching. Once the animation runs, this
/// is all that tells a local terminal from a telnet client.
pub(crate) enum Viewer {
    /// The window reports its size on SIGWINCH, and the wish to leave is a
    /// signal that ends the process.
    Local,
    /// Both arrive among the bytes the client sends.
    Telnet(SessionInput),
}

impl Viewer {
    /// The new size of the viewer's window, if it changed since the last call.
    /// Never waits.
    pub(crate) fn poll_resize(&mut self) -> Result<Option<TerminalSize>, EarlyEnd> {
        match self {
            Self::Local => Ok(RESIZE_PENDING
                .swap(false, Ordering::Relaxed)
                .then(terminal_size)),
            Self::Telnet(input) => input.poll(),
        }
    }
}

/// SIGPIPE is left out on purpose. Rust's runtime ignores it before `main`, so
/// a reader that went away shows up as an ordinary write error, and one place
/// decides what that means. A handler would be a second one, and it would have
/// to end the process from wherever the write happened to be.
fn install_signal_handlers() -> io::Result<()> {
    sys::install_signal_handler(sys::Signal::Hangup, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Interrupt, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Quit, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Terminate, handle_exit_signal)?;
    sys::install_signal_handler(sys::Signal::Suspend, handle_suspend_signal)?;
    sys::install_signal_handler(sys::Signal::WindowChanged, handle_resize_signal)
}

extern "C" fn handle_exit_signal(signal_number: i32) {
    hand_back_from_signal();
    if !sys::reraise_with_default(signal_number) {
        sys::exit(128 + signal_number);
    }
}

/// Ctrl-Z. The terminal goes back to the shell while the process is stopped, and
/// is borrowed anew when the user returns to it. All of that happens in here,
/// before a frame that the signal cut short goes on being written.
///
/// Without a shell that could continue it, the process does not stop: the
/// kernel drops the signal, and this runs through without a pause.
extern "C" fn handle_suspend_signal(signal_number: i32) {
    let borrowed = hand_back_from_signal();
    sys::reraise_with_default(signal_number);
    sys::deliver_pending(signal_number);

    let _ = sys::install_signal_handler(sys::Signal::Suspend, handle_suspend_signal);
    if borrowed {
        take_over_from_signal();
    }
}

extern "C" fn handle_resize_signal(_: i32) {
    RESIZE_PENDING.store(true, Ordering::Relaxed);
}

/// Does what dropping the session would, with nothing but async-signal-safe
/// calls. Returns whether there was anything to hand back.
fn hand_back_from_signal() -> bool {
    let Some(loan) = LOAN.get().filter(|_| BORROWED.load(Ordering::Relaxed)) else {
        return false;
    };
    write_from_signal(loan.returning());
    // A stopped process that is killed must not hand the terminal back a second
    // time. The shell has long been using it.
    BORROWED.store(false, Ordering::Relaxed);
    true
}

/// Does what entering the session did, for a process that was stopped.
fn take_over_from_signal() {
    if let Some(loan) = LOAN.get() {
        BORROWED.store(true, Ordering::Relaxed);
        write_from_signal(loan.taking());
        // The screen is empty, and nobody tells a stopped process about a new
        // window size. A resize takes care of both.
        RESIZE_PENDING.store(true, Ordering::Relaxed);
    }
}

fn write_from_signal(sequences: [&'static [u8]; 2]) {
    let grace = sys::PollTimeout::from_duration(SIGNAL_GRACE);
    for sequence in sequences {
        if !sys::write_stdout_raw(sequence, grace) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_borrows_the_alternate_screen_the_cursor_and_the_title() {
        let loan = Loan::new(&Config::default());

        assert_eq!(
            loan.taking().concat(),
            b"\x1b[22;0t\x1b]0;Nyanyanyanyanyanyanya...\x07\
              \x1b[?1049h\x1b[H\x1b[2J\x1b[?25l"
        );
        assert_eq!(
            loan.returning().concat(),
            b"\x1b[?25h\x1b[0m\x1b[?1049l\x1b[23;0t"
        );
    }

    #[test]
    fn a_telnet_session_stays_out_of_the_alternate_screen() {
        let loan = Loan::new(&Config {
            telnet: true,
            set_title: false,
            ..Config::default()
        });

        assert_eq!(loan.taking().concat(), b"\x1b[H\x1b[2J\x1b[?25l");
        assert_eq!(loan.returning().concat(), b"\x1b[?25h\x1b[0m\x1b[H\x1b[2J");
    }

    #[test]
    fn no_clear_and_no_title_borrow_nothing_but_the_cursor_position() {
        let loan = Loan::new(&Config {
            clear_screen: false,
            set_title: false,
            ..Config::default()
        });

        assert_eq!(loan.taking().concat(), b"\x1b[s");
        assert_eq!(loan.returning().concat(), b"\x1b[0m\n");
    }
}
