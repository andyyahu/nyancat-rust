#![cfg(unix)]

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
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
