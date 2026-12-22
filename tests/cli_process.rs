#![cfg(unix)]

use std::ffi::OsString;
use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixDatagram;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

fn nyancat() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nyancat"))
}

/// Collects a child that is expected to end by itself, or kills it and fails.
fn wait_for_exit(mut child: Child) -> io::Result<Output> {
    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "nyancat kept running after its reader went away",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }

    child.wait_with_output()
}

/// `nyancat | head`: the reader takes the start of a running animation and
/// closes the pipe. That is a normal way to stop, not an error.
#[test]
fn a_reader_that_closes_the_pipe_mid_animation_is_a_clean_exit() -> io::Result<()> {
    let mut child = nyancat()
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut reader = child.stdout.take().expect("stdout is piped");
    let read = reader.read_exact(&mut [0; 64]);
    drop(reader);

    let output = wait_for_exit(child)?;
    read?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a closed pipe ended nyancat with {}: {stderr}",
        output.status
    );
    assert!(
        output.stderr.is_empty(),
        "a closed pipe wrote to stderr: {stderr}"
    );

    Ok(())
}

fn send_signal(child: &Child, name: &str) -> io::Result<()> {
    let status = Command::new("kill")
        .args([name, &child.id().to_string()])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("kill {name} failed")))
    }
}

/// The reader closes the pipe and an exit signal arrives before the next write
/// could notice. The terminal restore has nowhere to go then, which must not
/// change how the process ends. Stopping nyancat first makes the order certain.
#[test]
fn an_exit_signal_keeps_its_status_after_the_reader_left() -> io::Result<()> {
    const SIGTERM: i32 = 15;

    let mut child = nyancat()
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut reader = child.stdout.take().expect("stdout is piped");
    let read = reader.read_exact(&mut [0; 64]);
    let signals = send_signal(&child, "-STOP").and_then(|()| {
        drop(reader);
        send_signal(&child, "-TERM")?;
        send_signal(&child, "-CONT")
    });

    let output = wait_for_exit(child)?;
    read?;
    signals?;
    assert_eq!(
        output.status.signal(),
        Some(SIGTERM),
        "SIGTERM with a closed reader ended nyancat with {}",
        output.status
    );

    Ok(())
}

/// A datagram socket keeps every `write` apart, so the reader can count them.
/// (Linux only: other systems limit a datagram to less than a frame.)
#[cfg(target_os = "linux")]
#[test]
fn every_frame_reaches_the_terminal_in_one_write() -> io::Result<()> {
    const FRAMES: usize = 5;

    let (writer, reader) = UnixDatagram::pair()?;
    reader.set_read_timeout(Some(TIMEOUT))?;
    let mut child = nyancat()
        .args(["--frames", "5", "--delay", "10"])
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()?;

    let mut buffer = vec![0; 64 * 1024];
    let mut writes = Vec::new();
    // The restore sequence is the last thing a session sends.
    while !writes
        .last()
        .is_some_and(|last: &Vec<u8>| last.ends_with(b"\x1b[?1049l\x1b[23;0t"))
    {
        let length = reader.recv(&mut buffer)?;
        writes.push(buffer[..length].to_vec());
    }
    child.wait()?;

    // One write each to enter and to leave the screen, the rest are frames.
    assert_eq!(writes.len(), 1 + FRAMES + 1);

    Ok(())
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

/// How far `output` scrolls a terminal of `height` lines whose cursor is on the
/// last one, as it is in a shell that has been used for a while.
fn lines_scrolled(output: &str, height: usize) -> usize {
    let (mut line, mut saved, mut scrolled) = (height, 0, 0);
    let mut rest = output;
    while let Some(start) = rest.find(['\n', '\x1b']) {
        rest = &rest[start..];
        if let Some(after) = rest.strip_prefix('\n') {
            rest = after;
            scrolled += usize::from(line == height);
            line = height.min(line + 1);
            continue;
        }

        let sequence = rest.strip_prefix("\x1b[").expect("a control sequence");
        let end = sequence
            .find(|byte: char| byte.is_ascii_alphabetic())
            .expect("the end of the control sequence");
        match &sequence[end..=end] {
            "s" => saved = line,
            "u" => line = saved,
            "A" => line -= sequence[..end].parse::<usize>().unwrap(),
            "m" | "K" | "J" => {}
            other => panic!("unexpected sequence ending in {other}"),
        }
        rest = &sequence[end + 1..];
    }
    scrolled
}

#[test]
fn a_picture_at_the_cursor_scrolls_once_and_then_stays_in_place() -> io::Result<()> {
    for intro in [false, true] {
        let output = nyancat()
            .args(["--no-clear", "--no-title", "--frames", "5", "--delay", "10"])
            .args(intro.then_some("--intro"))
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.matches("You have nyaned for").count(), 5);

        // The picture needs 23 lines above the counter's. Leaving takes one more.
        assert_eq!(lines_scrolled(&stdout, 24), 24, "with an intro: {intro}");
    }

    Ok(())
}

#[test]
fn no_color_holds_for_the_intro_as_well() -> io::Result<()> {
    let output = nyancat()
        .args(["--intro", "--frames", "1"])
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains("Starting in 1..."));
    assert!(stdout.contains("You have nyaned for"));
    // Handing the terminal back resets it, and nothing else touches attributes.
    let attributes: Vec<&str> = stdout
        .split("\x1b[")
        .skip(1)
        .filter_map(|rest| {
            let end = rest.find(|byte: char| byte.is_ascii_alphabetic())?;
            rest[end..].starts_with('m').then(|| &rest[..end])
        })
        .collect();
    assert_eq!(attributes, ["0"]);

    Ok(())
}

#[test]
fn colorterm_reaches_the_choice_of_the_palette() -> io::Result<()> {
    let output = nyancat()
        .args(["--frames", "1"])
        .env("TERM", "brand-new")
        .env("COLORTERM", "truecolor")
        .env_remove("NO_COLOR")
        .stdin(Stdio::null())
        .output()?;

    assert!(String::from_utf8_lossy(&output.stdout).contains("\x1b[48;5;17m"));

    Ok(())
}

/// Whether one edge leaves anything to show depends on the terminal, so this is
/// found after the options were accepted. It must not have touched the terminal.
#[test]
fn a_crop_that_leaves_nothing_to_show_is_an_error() -> io::Result<()> {
    for (crop, expected) in [
        ("--min-rows=60", "at 80x24 the rows go from 20 to 43"),
        ("--max-cols=-20", "at 80x24 the columns go from 12 to 52"),
    ] {
        let output = nyancat()
            .args([crop, "--frames", "1"])
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(1), "{crop}: {stderr}");
        assert!(stderr.contains(expected), "{crop}: {stderr}");
        assert!(output.stdout.is_empty(), "{crop} wrote to the terminal");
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
/// once as `ECONNRESET`; every later write fails with `EPIPE`. That is the
/// sequence the test needs: a write error that has to be reported, followed by
/// a restore write that fails like a closed pipe, which is no error.
/// It has only been run on Linux. BSD-derived stacks, macOS included, are
/// expected to answer the first write with `EPIPE`, the existing clean path.
#[cfg(target_os = "linux")]
fn run_until_reader_resets(telnet_mode: bool) -> io::Result<Output> {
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
    let child = command
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::piped())
        .spawn()?;

    // Wait for output without consuming it, then close with it still unread.
    let peeked = reader.peek(&mut [0; 1]);
    drop(reader);

    let output = wait_for_exit(child)?;
    peeked?;

    Ok(output)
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
