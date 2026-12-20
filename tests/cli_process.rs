#![cfg(unix)]

use std::ffi::OsString;
use std::io;
#[cfg(target_os = "linux")]
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

fn nyancat() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nyancat"))
}

/// Runs nyancat with stdout connected to a socket whose peer is already gone,
/// so its first write fails with a broken pipe no matter how the two
/// processes are scheduled. A shell `| true` only gets there by racing.
fn run_with_closed_stdout(argument: &str) -> io::Result<Output> {
    let (stdout, reader) = UnixStream::pair()?;
    drop(reader);

    nyancat()
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(stdout)))
        .stderr(Stdio::piped())
        .output()
}

#[test]
fn help_and_version_treat_a_closed_reader_as_a_clean_exit() -> io::Result<()> {
    for argument in ["--help", "-h", "--version", "-V"] {
        let output = run_with_closed_stdout(argument)?;

        assert!(
            output.status.success(),
            "{argument} with a closed reader exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{argument} with a closed reader wrote to stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    Ok(())
}

fn non_utf8(prefix: &str) -> OsString {
    let mut bytes = prefix.as_bytes().to_vec();
    bytes.push(0xff);
    OsString::from_vec(bytes)
}

#[test]
fn non_utf8_arguments_are_reported_as_cli_errors() -> io::Result<()> {
    for (argument, expected) in [
        (non_utf8(""), "nyancat: unexpected argument: "),
        (non_utf8("--delay="), "nyancat: invalid value for --delay: "),
        (non_utf8("-"), "nyancat: unknown option: -"),
    ] {
        let output = nyancat().arg(&argument).stdin(Stdio::null()).output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(
            output.status.code(),
            Some(1),
            "{argument:?} exited with {}: {stderr}",
            output.status
        );
        assert!(
            stderr.contains(expected),
            "{argument:?} did not report {expected:?}: {stderr}"
        );
        assert!(output.stdout.is_empty());
    }

    Ok(())
}

#[test]
fn non_utf8_program_name_does_not_prevent_startup() -> io::Result<()> {
    let output = nyancat()
        .arg0(non_utf8("nyancat-"))
        .arg("--version")
        .stdin(Stdio::null())
        .output()?;

    assert!(
        output.status.success(),
        "--version under a non-UTF-8 program name exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.starts_with(b"nyancat "));

    Ok(())
}

/// Runs nyancat with stdout on a loopback TCP connection, lets it start
/// drawing, then resets the connection from the reading end. With
/// `telnet_mode` the connection is its stdin as well, as under a supervisor.
///
/// Closing a TCP socket that still holds unread data makes the kernel send a
/// reset instead of an orderly FIN. Linux reports that reset to the writer
/// once as `ECONNRESET` and without `SIGPIPE`; every later write fails with
/// `EPIPE` and raises the signal. That is the sequence the test needs: a
/// reported write error followed by a restore write that raises `SIGPIPE`.
/// It has only been run on Linux. BSD-derived stacks, macOS included, are
/// expected to answer the first write with `EPIPE`, the existing clean path.
#[cfg(target_os = "linux")]
fn run_until_reader_resets(telnet_mode: bool) -> io::Result<Output> {
    const TIMEOUT: Duration = Duration::from_secs(10);

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let reader = TcpStream::connect(listener.local_addr()?)?;
    let (writer, _) = listener.accept()?;
    reader.set_read_timeout(Some(TIMEOUT))?;

    let mut command = nyancat();
    command.args(["--no-title", "--no-counter"]);
    if telnet_mode {
        command.args(["--telnet", "--skip-intro"]);
        command.stdin(Stdio::from(OwnedFd::from(writer.try_clone()?)));
    } else {
        command.env("TERM", "xterm-256color").stdin(Stdio::null());
    }
    let mut child = command
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::piped())
        .spawn()?;

    // Wait for output without consuming it, then close with it still unread.
    let peeked = reader.peek(&mut [0; 1]);
    drop(reader);

    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "nyancat kept running after its reader reset the connection",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    peeked?;

    child.wait_with_output()
}

#[cfg(target_os = "linux")]
#[test]
fn write_error_is_reported_when_the_restore_write_hits_a_dead_socket() -> io::Result<()> {
    let output = run_until_reader_resets(false)?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(
        output.status.code(),
        Some(1),
        "a reset stdout socket ended nyancat with {}: {stderr}",
        output.status
    );
    assert!(
        stderr.starts_with("nyancat: "),
        "the write error was not reported: {stderr:?}"
    );

    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn telnet_client_reset_stays_a_clean_exit() -> io::Result<()> {
    let output = run_until_reader_resets(true)?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "a telnet client reset ended nyancat with {}: {stderr}",
        output.status
    );
    assert!(
        output.stderr.is_empty(),
        "a telnet client reset wrote to stderr: {stderr}"
    );

    Ok(())
}
