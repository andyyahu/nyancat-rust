#![cfg(unix)]

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const IAC: u8 = 255;
const SB: u8 = 250;
const WILL: u8 = 251;
const SE: u8 = 240;
const IP: u8 = 244;
const TTYPE: u8 = 24;
const NAWS: u8 = 31;
const FRAME_PREFIX: &[u8] = b"\x1b[u";
const TERMINAL_ENTRY: &[u8] = b"\x1b[H\x1b[2J\x1b[?25l";
const TERMINAL_RESTORE: &[u8] = b"\x1b[?25h\x1b[0m\x1b[H\x1b[2J";
const ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049";
const TELNET_NEWLINE: &[u8] = b"\r\0\n";
const TEST_TIMEOUT: Duration = Duration::from_secs(10);
const READ_POLL_INTERVAL: Duration = Duration::from_millis(100);
const SIGTERM: i32 = 15;
// Unthrottled frames fill an unread Unix socket buffer in well under this.
const STALL_SETTLE_TIME: Duration = Duration::from_millis(500);

struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    fn wait_before(&mut self, deadline: Instant) -> io::Result<(ExitStatus, Vec<u8>)> {
        loop {
            if let Some(status) = self.child.try_wait()? {
                let mut stderr = Vec::new();
                if let Some(mut pipe) = self.child.stderr.take() {
                    pipe.read_to_end(&mut stderr)?;
                }
                return Ok((status, stderr));
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(timeout_error(
                    "timed out waiting for the telnet child to exit",
                ));
            };
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_telnet() -> io::Result<(ChildGuard, TcpStream)> {
    let (client, server) = loopback_connection()?;
    let child = spawn_telnet_on(server)?;

    Ok((child, client))
}

/// Returns the client and server ends of a fresh loopback TCP connection.
fn loopback_connection() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    let (server, _) = listener.accept()?;

    client.set_nodelay(true)?;
    client.set_read_timeout(Some(READ_POLL_INTERVAL))?;
    client.set_write_timeout(Some(TEST_TIMEOUT))?;
    server.set_nodelay(true)?;

    Ok((client, server))
}

fn spawn_telnet_on(server: TcpStream) -> io::Result<ChildGuard> {
    // Rust 1.85's Stdio converts from OwnedFd, not directly from TcpStream.
    let child_stdin: OwnedFd = server.try_clone()?.into();
    let child_stdout: OwnedFd = server.into();
    spawn_telnet_child(child_stdin, child_stdout, &[])
}

/// Like `spawn_telnet`, but over a Unix socket pair and without a pause
/// between frames, so that the socket buffer is full almost immediately once
/// nobody reads. A full Unix socket buffer blocks every further write
/// regardless of size, which makes a stalled peer deterministic; a full TCP
/// buffer can still absorb a few trailing bytes into its last queued segment.
fn spawn_unthrottled_telnet(non_blocking: bool) -> io::Result<(ChildGuard, UnixStream)> {
    let (client, server) = UnixStream::pair()?;
    client.set_read_timeout(Some(READ_POLL_INTERVAL))?;
    client.set_write_timeout(Some(TEST_TIMEOUT))?;
    server.set_nonblocking(non_blocking)?;

    let child_stdin: OwnedFd = server.try_clone()?.into();
    let child_stdout: OwnedFd = server.into();
    let child = spawn_telnet_child(child_stdin, child_stdout, &["--benchmark"])?;

    Ok((child, client))
}

fn spawn_telnet_child(
    child_stdin: OwnedFd,
    child_stdout: OwnedFd,
    extra_args: &[&str],
) -> io::Result<ChildGuard> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nyancat"));
    command.args([
        "--telnet",
        "--skip-intro",
        "--delay",
        "100",
        "--no-title",
        "--no-clear",
        "--no-counter",
    ]);
    command.args(extra_args);

    let child = command
        .stdin(Stdio::from(child_stdin))
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::piped())
        .spawn()?;

    Ok(ChildGuard { child })
}

/// Like `spawn_telnet`, but taking over the client's screen and cursor, as a
/// deployed session does. The other tests pass `--no-clear`, which leaves
/// nothing on the client's terminal to restore.
fn spawn_full_screen_telnet() -> io::Result<(ChildGuard, TcpStream)> {
    let (client, server) = loopback_connection()?;
    let child_stdin: OwnedFd = server.try_clone()?.into();
    let child_stdout: OwnedFd = server.into();
    let child = Command::new(env!("CARGO_BIN_EXE_nyancat"))
        .args([
            "--telnet",
            "--skip-intro",
            "--delay",
            "100",
            "--no-title",
            "--no-counter",
        ])
        .stdin(Stdio::from(child_stdin))
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::piped())
        .spawn()?;

    Ok((ChildGuard { child }, client))
}

fn send_sigterm(child: &ChildGuard) -> io::Result<()> {
    let status = Command::new("kill")
        .args(["-TERM", &child.child.id().to_string()])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("kill -TERM failed"))
    }
}

fn terminal_type(term: &[u8]) -> Vec<u8> {
    let mut bytes = vec![IAC, WILL, TTYPE, IAC, SB, TTYPE, 0];
    bytes.extend_from_slice(term);
    bytes.extend_from_slice(&[IAC, SE]);
    bytes
}

fn window_size(width: u16, height: u16) -> Vec<u8> {
    let [width_hi, width_lo] = width.to_be_bytes();
    let [height_hi, height_lo] = height.to_be_bytes();
    vec![
        IAC, WILL, NAWS, IAC, SB, NAWS, width_hi, width_lo, height_hi, height_lo, IAC, SE,
    ]
}

fn initial_handshake() -> Vec<u8> {
    let mut bytes = terminal_type(b"xterm");
    bytes.extend(window_size(80, 24));
    bytes
}

fn read_until_contains(
    stream: &mut impl Read,
    output: &mut Vec<u8>,
    needle: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !contains(output, needle) {
        if !read_chunk_before(stream, output, deadline)? {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "telnet session closed before the expected output arrived",
            ));
        }
    }
    Ok(())
}

fn read_until_completed_frame_with_rows(
    stream: &mut impl Read,
    output: &mut Vec<u8>,
    expected_rows: usize,
    deadline: Instant,
) -> io::Result<()> {
    while !completed_frame_row_counts(output).contains(&expected_rows) {
        if !read_chunk_before(stream, output, deadline)? {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "telnet session closed before the resized frame completed",
            ));
        }
    }
    Ok(())
}

fn drain_before(stream: &mut impl Read, output: &mut Vec<u8>, deadline: Instant) -> io::Result<()> {
    while read_chunk_before(stream, output, deadline)? {}
    Ok(())
}

fn read_chunk_before(
    stream: &mut impl Read,
    output: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<bool> {
    let mut buffer = [0; 4096];
    loop {
        if Instant::now() >= deadline {
            return Err(timeout_error("timed out reading from the telnet child"));
        }

        match stream.read(&mut buffer) {
            Ok(0) => return Ok(false),
            Ok(count) => {
                output.extend_from_slice(&buffer[..count]);
                return Ok(true);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

fn timeout_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, message)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn occurrence_offsets(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(|(offset, window)| (window == needle).then_some(offset))
        .collect()
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn completed_frame_row_counts(output: &[u8]) -> Vec<usize> {
    let starts = occurrence_offsets(output, FRAME_PREFIX);
    starts
        .windows(2)
        .map(|frame| {
            let [start, end] = frame else {
                unreachable!("two-element frame window")
            };
            count_occurrences(&output[*start..*end], TELNET_NEWLINE)
        })
        .collect()
}

#[test]
fn mid_session_naws_reflows_over_tcp() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_telnet()?;
    client.write_all(&initial_handshake())?;

    let mut output = Vec::new();
    read_until_contains(&mut client, &mut output, FRAME_PREFIX, deadline)?;

    // Send this only after rendering starts, so it is picked up by the
    // per-frame drain rather than by the hand-over from negotiation.
    client.write_all(&window_size(40, 10))?;
    read_until_completed_frame_with_rows(&mut client, &mut output, 9, deadline)?;
    client.shutdown(Shutdown::Write)?;
    drain_before(&mut client, &mut output, deadline)?;

    let (status, stderr) = child.wait_before(deadline)?;
    assert!(
        status.success(),
        "telnet child exited with {status}: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(
        stderr.is_empty(),
        "unexpected telnet stderr: {}",
        String::from_utf8_lossy(&stderr)
    );

    let row_counts = completed_frame_row_counts(&output);
    assert_eq!(row_counts[0], 23, "initial 80x24 frame was not rendered");
    assert!(
        row_counts.contains(&9),
        "40x10 NAWS update did not reflow a later frame: {row_counts:?}"
    );
    // With --no-clear the old picture goes first, and the new one makes room
    // for itself where it started.
    let mut fresh_start = b"\x1b[u\x1b[0m\x1b[J".to_vec();
    fresh_start.extend(TELNET_NEWLINE.repeat(9));
    fresh_start.extend(b"\x1b[9A\x1b[s");
    assert!(
        contains(&output, &fresh_start),
        "the resized picture was drawn over the old one"
    );

    Ok(())
}

#[test]
fn naws_sent_with_the_handshake_sizes_the_first_frame() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_telnet()?;

    // One write, so the update sits in the same read as the answers that
    // complete negotiation and is already buffered when negotiation ends.
    let mut handshake = initial_handshake();
    handshake.extend(window_size(40, 10));
    client.write_all(&handshake)?;

    let mut output = Vec::new();
    read_until_completed_frame_with_rows(&mut client, &mut output, 9, deadline)?;
    client.shutdown(Shutdown::Write)?;
    drain_before(&mut client, &mut output, deadline)?;

    let (status, stderr) = child.wait_before(deadline)?;
    assert!(
        status.success(),
        "telnet child exited with {status}: {}",
        String::from_utf8_lossy(&stderr)
    );

    let row_counts = completed_frame_row_counts(&output);
    assert_eq!(
        row_counts[0], 9,
        "40x10 NAWS sent with the handshake was not applied before the first frame: {row_counts:?}"
    );

    Ok(())
}

#[test]
fn client_half_close_ends_unbounded_session_cleanly() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_telnet()?;
    client.write_all(&initial_handshake())?;

    let mut output = Vec::new();
    read_until_contains(&mut client, &mut output, FRAME_PREFIX, deadline)?;
    client.shutdown(Shutdown::Write)?;
    drain_before(&mut client, &mut output, deadline)?;

    let (status, stderr) = child.wait_before(deadline)?;
    assert!(
        status.success(),
        "telnet child exited with {status}: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(
        stderr.is_empty(),
        "unexpected telnet stderr: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(
        contains(&output, FRAME_PREFIX),
        "client disconnected before receiving a frame"
    );

    Ok(())
}

/// Port scanners and health checks do this. Nobody is left to negotiate with or
/// to show anything to.
#[test]
fn a_client_that_hangs_up_during_negotiation_is_shown_nothing() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_telnet()?;
    client.shutdown(Shutdown::Write)?;

    let mut output = Vec::new();
    drain_before(&mut client, &mut output, deadline)?;

    let (status, stderr) = child.wait_before(deadline)?;
    assert!(
        status.success(),
        "telnet child exited with {status}: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(contains(&output, &[IAC]), "nothing was negotiated");
    assert!(
        !contains(&output, b"\x1b"),
        "the session went on without its client"
    );

    Ok(())
}

#[test]
fn sigterm_ends_session_whose_client_stopped_reading() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_unthrottled_telnet(false)?;
    client.write_all(&initial_handshake())?;

    let mut output = Vec::new();
    read_until_contains(&mut client, &mut output, FRAME_PREFIX, deadline)?;
    thread::sleep(STALL_SETTLE_TIME);

    // The connection stays open and unread: the exit handler must not wait
    // on this client before letting the signal end the process.
    send_sigterm(&child)?;
    let (status, _) = child.wait_before(deadline)?;
    assert_eq!(
        status.signal(),
        Some(SIGTERM),
        "stalled telnet child did not die from SIGTERM: {status}"
    );
    drop(client);

    Ok(())
}

/// An asynchronous supervisor may hand over a socket that does not block. A
/// full buffer is no sign of a stalled client there, only of a slow one.
#[test]
fn a_slow_client_on_a_non_blocking_socket_stays_connected() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut child, mut client) = spawn_unthrottled_telnet(true)?;
    client.write_all(&initial_handshake())?;

    let mut output = Vec::new();
    read_until_contains(&mut client, &mut output, FRAME_PREFIX, deadline)?;
    thread::sleep(STALL_SETTLE_TIME);
    let ended = child.child.try_wait()?;
    assert!(ended.is_none(), "the session ended by itself: {ended:?}");

    client.write_all(b"q")?;
    drain_before(&mut client, &mut output, deadline)?;
    let (status, _) = child.wait_before(deadline)?;
    assert!(status.success(), "telnet child exited with {status}");

    Ok(())
}

#[test]
fn telnet_session_arms_a_write_timeout_on_its_socket() -> io::Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let (mut client, server) = loopback_connection()?;
    // The send timeout is a property of the socket rather than of one
    // descriptor, so this duplicate observes what the child configures.
    let observer = server.try_clone()?;
    assert_eq!(observer.write_timeout()?, None);

    let mut child = spawn_telnet_on(server)?;
    client.write_all(&initial_handshake())?;
    let mut output = Vec::new();
    read_until_contains(&mut client, &mut output, FRAME_PREFIX, deadline)?;

    let stall_timeout = observer.write_timeout()?;
    assert!(
        stall_timeout.is_some_and(|timeout| timeout >= Duration::from_secs(1)),
        "telnet child left its socket without a usable write timeout: {stall_timeout:?}"
    );

    // Close the duplicate first so the child's exit closes the connection.
    drop(observer);
    client.shutdown(Shutdown::Write)?;
    drain_before(&mut client, &mut output, deadline)?;
    let (status, _) = child.wait_before(deadline)?;
    assert!(status.success(), "telnet child exited with {status}");

    Ok(())
}

#[test]
fn quit_keys_end_the_session_and_restore_the_client_terminal() -> io::Result<()> {
    for (label, key) in [
        ("q", &b"q"[..]),
        ("Ctrl-C", &[0x03]),
        ("IAC IP", &[IAC, IP]),
    ] {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let (mut child, mut client) = spawn_full_screen_telnet()?;
        client.write_all(&initial_handshake())?;

        let mut output = Vec::new();
        read_until_contains(&mut client, &mut output, TERMINAL_ENTRY, deadline)?;
        client.write_all(key)?;

        // The client keeps its side open: the session has to end by itself,
        // and the last thing it sends has to put the terminal back.
        drain_before(&mut client, &mut output, deadline)?;
        let (status, stderr) = child.wait_before(deadline)?;

        assert!(
            status.success(),
            "{label}: telnet child exited with {status}: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert!(
            stderr.is_empty(),
            "{label}: unexpected telnet stderr: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert!(
            output.ends_with(TERMINAL_RESTORE),
            "{label}: the session did not end with the terminal restore sequence"
        );
        // A client that hangs up instead could never be brought back from it.
        assert!(
            !contains(&output, ALTERNATE_SCREEN),
            "{label}: the session used the alternate screen"
        );
    }

    Ok(())
}
