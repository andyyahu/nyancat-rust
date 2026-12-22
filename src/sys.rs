use std::ffi::c_void;
use std::io;
use std::net::TcpStream;
use std::os::fd::{AsFd, BorrowedFd};
use std::ptr;
use std::time::Duration;

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGTERM: i32 = 15;
const SIGTSTP: i32 = PLATFORM.sigtstp;
const SIGWINCH: i32 = PLATFORM.sigwinch;
const POLLIN: i16 = 0x001;
const POLLOUT: i16 = 0x004;
const POLLERR: i16 = 0x008;
const POLLHUP: i16 = 0x010;
const POLLNVAL: i16 = 0x020;
const SIG_DFL: usize = 0;
const SIG_ERR: usize = usize::MAX;

/// Values that differ between platforms and that std does not expose.
struct Platform {
    sigtstp: i32,
    sigwinch: i32,
    sig_block: i32,
    sig_unblock: i32,
    tiocgwinsz: IoctlRequest,
}

// There is no default on purpose. A wrong value compiles as well as a right
// one and only shows up as a terminal size or a resize that never arrives, so
// a platform nobody has looked up does not build. To open one, add its values
// here from that platform's headers and check the two aliases below.
const PLATFORM: Platform = if cfg!(any(target_os = "linux", target_os = "android"))
    && cfg!(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "riscv32",
        target_arch = "loongarch64",
        target_arch = "s390x",
        target_arch = "m68k",
        target_arch = "csky",
        target_arch = "hexagon"
    )) {
    // The architectures that use the kernel's generic numbers. MIPS, PowerPC
    // and SPARC have their own.
    Platform {
        sigtstp: 20,
        sigwinch: 28,
        sig_block: 0,
        sig_unblock: 1,
        tiocgwinsz: 0x5413,
    }
} else if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    Platform {
        sigtstp: 18,
        sigwinch: 28,
        sig_block: 1,
        sig_unblock: 2,
        tiocgwinsz: 0x4008_7468,
    }
} else {
    panic!(
        "nyancat has no signal and ioctl numbers for this platform; add them to PLATFORM in src/sys.rs"
    )
};

const TIOCGWINSZ: IoctlRequest = PLATFORM.tiocgwinsz;

// nfds_t is unsigned long on Linux and unsigned int on Android and the BSD
// family.
#[cfg(target_os = "linux")]
type PollNfds = usize;
#[cfg(not(target_os = "linux"))]
type PollNfds = u32;

// ioctl(2) takes its request as an int in musl and in Android's libc, and as
// unsigned long everywhere else.
#[cfg(any(target_env = "musl", target_os = "android"))]
type IoctlRequest = i32;
#[cfg(not(any(target_env = "musl", target_os = "android")))]
type IoctlRequest = usize;

pub type SignalHandler = extern "C" fn(i32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PollReadiness {
    Ready,
    Timeout,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StdinRead {
    Bytes(usize),
    Eof,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Hangup,
    Interrupt,
    Quit,
    Suspend,
    Terminate,
    WindowChanged,
}

impl Signal {
    pub const fn number(self) -> i32 {
        match self {
            Self::Hangup => SIGHUP,
            Self::Interrupt => SIGINT,
            Self::Quit => SIGQUIT,
            Self::Suspend => SIGTSTP,
            Self::Terminate => SIGTERM,
            Self::WindowChanged => SIGWINCH,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PollTimeout(i32);

impl PollTimeout {
    pub fn from_duration(duration: Duration) -> Self {
        Self(duration.as_millis().min(i32::MAX as u128) as i32)
    }

    const fn as_raw(self) -> i32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Fd(i32);

impl Fd {
    const STDIN: Self = Self(0);
    const STDOUT: Self = Self(1);

    const fn as_raw(self) -> i32 {
        self.0
    }
}

#[repr(C)]
struct Winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

/// Room for a `sigset_t`, which only libc ever looks into. The largest are the
/// 128 bytes of glibc and musl.
#[repr(C, align(8))]
struct SignalSet([u8; 128]);

unsafe extern "C" {
    fn ioctl(fd: i32, request: IoctlRequest, ...) -> i32;
    fn poll(fds: *mut PollFd, nfds: PollNfds, timeout: i32) -> i32;
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
    fn sigemptyset(set: *mut SignalSet) -> i32;
    fn sigaddset(set: *mut SignalSet, signum: i32) -> i32;
    fn sigprocmask(how: i32, set: *const SignalSet, old: *mut SignalSet) -> i32;
    fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
    fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
    fn _exit(status: i32) -> !;
}

pub fn install_signal_handler(signal_kind: Signal, handler: SignalHandler) -> io::Result<()> {
    let previous = unsafe { signal(signal_kind.number(), handler as *const () as usize) };
    if previous == SIG_ERR {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn stdout_terminal_size() -> Option<(i32, i32)> {
    let mut winsize = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    let rc = unsafe { ioctl(Fd::STDOUT.as_raw(), TIOCGWINSZ, &mut winsize) };
    if rc == 0 && winsize.ws_col > 0 && winsize.ws_row > 0 {
        Some((winsize.ws_col as i32, winsize.ws_row as i32))
    } else {
        None
    }
}

pub fn stdin_readiness(timeout: PollTimeout) -> io::Result<PollReadiness> {
    let mut fds = PollFd {
        fd: Fd::STDIN.as_raw(),
        events: POLLIN,
        revents: 0,
    };

    let rc = unsafe { poll(&mut fds, 1, timeout.as_raw()) };
    if rc > 0 {
        if (fds.revents & POLLNVAL) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stdin is not a valid poll fd",
            ));
        }
        if (fds.revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
            Ok(PollReadiness::Ready)
        } else {
            Ok(PollReadiness::Timeout)
        }
    } else if rc == 0 {
        Ok(PollReadiness::Timeout)
    } else {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            Ok(PollReadiness::Interrupted)
        } else {
            Err(err)
        }
    }
}

pub fn read_stdin(buffer: &mut [u8]) -> io::Result<StdinRead> {
    let bytes_read = unsafe { read(Fd::STDIN.as_raw(), buffer.as_mut_ptr().cast(), buffer.len()) };
    if bytes_read > 0 {
        Ok(StdinRead::Bytes(bytes_read as usize))
    } else if bytes_read == 0 {
        Ok(StdinRead::Eof)
    } else {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            Ok(StdinRead::Interrupted)
        } else {
            Err(err)
        }
    }
}

/// Writes `data` to stdout for the signal path, giving up as soon as stdout
/// accepts no more bytes for `stall_timeout`. Returns whether all of it went out. A plain blocking write here would
/// pin the process inside its own exit handler whenever the reader has stopped
/// draining (a stalled telnet peer, a frozen terminal). Only poll(2) and
/// write(2) are used, both of which are async-signal-safe.
pub fn write_stdout_raw(data: &[u8], stall_timeout: PollTimeout) -> bool {
    let mut remaining = data;
    while !remaining.is_empty() {
        if !stdout_writable_within(stall_timeout) {
            return false;
        }
        let written = unsafe {
            write(
                Fd::STDOUT.as_raw(),
                remaining.as_ptr().cast(),
                remaining.len(),
            )
        };
        if written <= 0 {
            return false;
        }
        remaining = &remaining[written as usize..];
    }
    true
}

/// Reports whether stdout will take bytes within `timeout`. An interrupted or
/// failed poll counts as "not writable" so signal-path callers never wait
/// longer than one timeout per attempt.
fn stdout_writable_within(timeout: PollTimeout) -> bool {
    let mut fds = PollFd {
        fd: Fd::STDOUT.as_raw(),
        events: POLLOUT,
        revents: 0,
    };

    let rc = unsafe { poll(&mut fds, 1, timeout.as_raw()) };
    rc > 0 && (fds.revents & POLLOUT) != 0
}

/// Bounds how long a write to the socket behind stdout may wait for the peer
/// to accept more bytes. Once the wait exceeds `timeout` the write fails with
/// `WouldBlock` instead of sleeping until the peer drains. Fails (typically
/// `ENOTSOCK`) when stdout is not a socket.
pub fn set_stdout_send_timeout(timeout: Duration) -> io::Result<()> {
    set_send_timeout(io::stdout().as_fd(), timeout)
}

fn set_send_timeout(fd: BorrowedFd<'_>, timeout: Duration) -> io::Result<()> {
    // The send timeout belongs to the socket, not to one descriptor, so
    // setting it through a short-lived duplicate also governs writes through
    // `fd`. Going through std keeps the per-platform option number and
    // timeval layout out of this file; `TcpStream` is only the handle type,
    // and the option applies to any socket family.
    let socket = TcpStream::from(fd.try_clone_to_owned()?);
    socket.set_write_timeout(Some(timeout))?;
    // On a socket that its previous owner used without blocking, the first
    // full buffer would look like a timeout that has run out.
    socket.set_nonblocking(false)
}

/// Restores the default action and queues the signal again. It is blocked while
/// its handler runs, so it takes effect when that returns, or in
/// `deliver_pending`.
pub fn reraise_with_default(signal_number: i32) -> bool {
    let previous = unsafe { signal(signal_number, SIG_DFL) };
    previous != SIG_ERR && unsafe { raise(signal_number) } == 0
}

/// Lets through a signal that waits because its own handler is running, and
/// returns once that signal has had its effect. For a stop signal that is when
/// the process has been continued. Async-signal-safe.
pub fn deliver_pending(signal_number: i32) {
    let mut set = SignalSet([0; 128]);
    unsafe {
        sigemptyset(&mut set);
        sigaddset(&mut set, signal_number);
        sigprocmask(PLATFORM.sig_unblock, &set, ptr::null_mut());
        sigprocmask(PLATFORM.sig_block, &set, ptr::null_mut());
    }
}

pub fn exit(status: i32) -> ! {
    unsafe { _exit(status) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    #[test]
    fn signal_numbers_match_existing_unix_values() {
        assert_eq!(Signal::Hangup.number(), SIGHUP);
        assert_eq!(Signal::Interrupt.number(), SIGINT);
        assert_eq!(Signal::Quit.number(), SIGQUIT);
        assert_eq!(Signal::Suspend.number(), SIGTSTP);
        assert_eq!(Signal::Terminate.number(), SIGTERM);
        assert_eq!(Signal::WindowChanged.number(), SIGWINCH);
    }

    #[test]
    fn poll_timeout_clamps_to_platform_limit() {
        assert_eq!(
            PollTimeout::from_duration(Duration::from_millis(250)).as_raw(),
            250
        );
        assert_eq!(
            PollTimeout::from_duration(Duration::from_millis(i32::MAX as u64 + 1)).as_raw(),
            i32::MAX
        );
    }

    #[test]
    fn send_timeout_fails_writes_to_a_peer_that_never_reads() {
        let (mut writer, _unread_peer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let timeout = Duration::from_millis(50);
        set_send_timeout(writer.as_fd(), timeout).unwrap();

        let started = Instant::now();
        let chunk = [0u8; 16 * 1024];
        let error = loop {
            if let Err(error) = writer.write(&chunk) {
                break error;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "writes to an unread socket never stalled"
            );
        };

        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= timeout);
    }

    #[test]
    fn send_timeout_is_rejected_for_non_sockets() {
        let file = File::open("/dev/null").unwrap();

        assert!(set_send_timeout(file.as_fd(), Duration::from_secs(1)).is_err());
    }
}
