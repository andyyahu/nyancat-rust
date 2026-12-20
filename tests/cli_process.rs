#![cfg(unix)]

use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};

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
