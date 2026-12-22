//! The one way out: every byte this program sends to stdout goes through
//! [`Output`]. It knows what is being written and to whom, so it is also where
//! a failed write gets its meaning.

use crate::sys;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::time::Duration;

/// A telnet client that stays connected but stops reading would otherwise hold
/// its process, and with it one slot of the supervisor's connection budget, in
/// a blocking write for as long as it likes. The timeout only runs while a
/// write is waiting and the client accepts no bytes at all, so a slow link that
/// still drains is unaffected, and a paused client is dropped only after the
/// socket buffers have filled up as well.
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Why the output ends early.
#[derive(Debug)]
pub(crate) enum EarlyEnd {
    /// Nobody is watching any more, or they asked to leave. That is a normal
    /// way for a session to end.
    ViewerLeft,
    /// Something broke.
    Failed(io::Error),
}

impl EarlyEnd {
    /// What an error on the connection to a telnet client means.
    pub(crate) fn from_client_error(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            // The network gave up on the client.
            | io::ErrorKind::TimedOut => Self::ViewerLeft,
            _ => Self::Failed(error),
        }
    }
}

impl From<io::Error> for EarlyEnd {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reader {
    /// A terminal, a pipe or a file.
    Local,
    /// A telnet client. `bounded` tells whether a write that waits for it too
    /// long fails, which only a socket can be asked to do.
    TelnetClient { bounded: bool },
}

pub(crate) struct Output {
    /// Stdout without std's line buffer, which would split every frame at its
    /// last newline and send the rest in a second write.
    stdout: File,
    reader: Reader,
    stalled: bool,
}

impl Output {
    pub(crate) fn to_terminal() -> io::Result<Self> {
        Self::to(Reader::Local)
    }

    /// Telnet mode is normally handed a connected socket (socket activation,
    /// inetd). When stdout is something else, e.g. a file in the smoke tests,
    /// writes wait as long as they have to.
    pub(crate) fn to_telnet_client() -> io::Result<Self> {
        let bounded = sys::set_stdout_send_timeout(WRITE_STALL_TIMEOUT).is_ok();
        Self::to(Reader::TelnetClient { bounded })
    }

    fn to(reader: Reader) -> io::Result<Self> {
        Ok(Self {
            stdout: File::from(io::stdout().as_fd().try_clone_to_owned()?),
            reader,
            stalled: false,
        })
    }

    /// Sends `bytes` in one write, unless the reader takes them in pieces.
    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), EarlyEnd> {
        // Nothing reaches a client that stopped reading. Trying again, to
        // restore its terminal say, would only wait out another timeout.
        if self.stalled {
            return Err(EarlyEnd::ViewerLeft);
        }

        let Err(error) = self.stdout.write_all(bytes) else {
            return Ok(());
        };
        Err(match (self.reader, error.kind()) {
            // `nyancat | head` is a normal way to stop.
            (_, io::ErrorKind::BrokenPipe) => EarlyEnd::ViewerLeft,
            (Reader::TelnetClient { bounded: true }, io::ErrorKind::WouldBlock) => {
                self.stalled = true;
                EarlyEnd::ViewerLeft
            }
            (Reader::TelnetClient { .. }, _) => EarlyEnd::from_client_error(error),
            (Reader::Local, _) => EarlyEnd::Failed(error),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    const LOCAL: Reader = Reader::Local;
    const TELNET: Reader = Reader::TelnetClient { bounded: true };

    fn output_to(stream: UnixStream, reader: Reader) -> Output {
        Output {
            stdout: File::from(OwnedFd::from(stream)),
            reader,
            stalled: false,
        }
    }

    /// Sends until the reader's buffer is full and a write fails.
    fn send_until_it_fails(output: &mut Output) -> EarlyEnd {
        let started = Instant::now();
        loop {
            if let Err(end) = output.send(&[0; 16 * 1024]) {
                return end;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "writes to an unread socket never failed"
            );
        }
    }

    #[test]
    fn a_reader_that_closed_its_end_has_left() {
        for reader in [LOCAL, TELNET] {
            let (stdout, viewer) = UnixStream::pair().unwrap();
            drop(viewer);

            let result = output_to(stdout, reader).send(b"nyan");

            assert!(
                matches!(result, Err(EarlyEnd::ViewerLeft)),
                "{reader:?}: {result:?}"
            );
        }
    }

    #[test]
    fn a_client_that_stopped_reading_has_left_and_is_not_waited_for_again() {
        const TIMEOUT: Duration = Duration::from_millis(300);
        let (stdout, _unread) = UnixStream::pair().unwrap();
        stdout.set_write_timeout(Some(TIMEOUT)).unwrap();
        let mut output = output_to(stdout, TELNET);

        let end = send_until_it_fails(&mut output);
        assert!(matches!(end, EarlyEnd::ViewerLeft), "{end:?}");

        let started = Instant::now();
        let end = output.send(b"nyan");
        assert!(matches!(end, Err(EarlyEnd::ViewerLeft)), "{end:?}");
        assert!(started.elapsed() < TIMEOUT / 2);
    }

    #[test]
    fn a_full_buffer_is_a_failure_where_no_timeout_was_asked_for() {
        for reader in [LOCAL, Reader::TelnetClient { bounded: false }] {
            let (stdout, _unread) = UnixStream::pair().unwrap();
            stdout.set_nonblocking(true).unwrap();

            let end = send_until_it_fails(&mut output_to(stdout, reader));

            assert!(matches!(end, EarlyEnd::Failed(_)), "{reader:?}: {end:?}");
        }
    }

    #[test]
    fn a_lost_connection_is_no_failure_but_other_errors_are() {
        for (kind, left) in [
            (io::ErrorKind::BrokenPipe, true),
            (io::ErrorKind::ConnectionReset, true),
            (io::ErrorKind::ConnectionAborted, true),
            (io::ErrorKind::NotConnected, true),
            (io::ErrorKind::TimedOut, true),
            (io::ErrorKind::PermissionDenied, false),
            (io::ErrorKind::WouldBlock, false),
        ] {
            let end = EarlyEnd::from_client_error(kind.into());

            assert_eq!(matches!(end, EarlyEnd::ViewerLeft), left, "{kind:?}");
        }
    }
}
