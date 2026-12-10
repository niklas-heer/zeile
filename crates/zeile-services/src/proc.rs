//! Child processes with piped I/O and an optional deadline.
//!
//! Stdin is written and stdout/stderr are drained on helper threads, so a
//! child that fills one pipe while the caller waits on another can never
//! deadlock. With a timeout, a child that runs too long is killed.

use std::io::{self, Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What a finished child produced.
#[derive(Debug)]
pub(crate) struct ProcOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> Option<JoinHandle<Vec<u8>>> {
    pipe.map(|mut p| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    })
}

fn join(handle: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

/// Runs `cmd` to completion. `stdin` is fed to the child (otherwise stdin is
/// null). When `timeout` elapses first, the child is killed and an
/// [`io::ErrorKind::TimedOut`] error is returned.
pub(crate) fn run(
    mut cmd: Command,
    stdin: Option<&[u8]>,
    timeout: Option<Duration>,
) -> io::Result<ProcOutput> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let writer = child.stdin.take().map(|mut pipe| {
        let data = stdin.unwrap_or_default().to_vec();
        thread::spawn(move || {
            // A child that exits without reading everything closes the
            // pipe; that is its business, not an error here.
            let _ = pipe.write_all(&data);
        })
    });
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = match timeout {
        None => child.wait()?,
        Some(limit) => {
            let deadline = Instant::now() + limit;
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // The reader threads are left to finish on their own: a
                    // grandchild (such as `ssh`) may still hold the pipes.
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("timed out after {}s", limit.as_secs()),
                    ));
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(ProcOutput {
        status,
        stdout: join(stdout),
        stderr: join(stderr),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn feeds_stdin_and_collects_large_output() {
        let input = "line\n".repeat(50_000);
        let out = run(Command::new("cat"), Some(input.as_bytes()), None).expect("cat");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), input.len());
        assert!(out.stderr.is_empty());
    }

    #[test]
    fn kills_a_child_that_runs_too_long() {
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let started = Instant::now();
        let err = run(cmd, None, Some(Duration::from_millis(100))).expect_err("timeout");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn missing_program_is_an_error() {
        assert!(run(Command::new("zeile-definitely-missing-binary"), None, None).is_err());
    }
}
