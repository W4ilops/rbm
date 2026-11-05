//! Child processes with a deadline. Every external command the harness runs
//! goes through [`Bounded::run_bounded`], so a hung tool is killed and reaped,
//! and reported as a timeout rather than an ordinary failure.

use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Deadline for a single run of an assembler, loader or `bme`/`bmr` case.
pub const TOOL: Duration = Duration::from_secs(30);
/// Deadline for compiling the C driver and running its whole case list.
pub const BATCH: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub enum Error {
    /// The command did not finish in time; it was killed and reaped.
    Timeout(String),
    Other(String),
}

impl From<String> for Error {
    fn from(msg: String) -> Error {
        Error::Other(msg)
    }
}

impl From<&str> for Error {
    fn from(msg: &str) -> Error {
        Error::Other(msg.to_owned())
    }
}

pub struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub trait Bounded {
    /// Runs the command with `input` on stdin (null if `None`), captures both
    /// output streams, and waits at most `deadline`.
    fn run_bounded(
        &mut self,
        input: Option<Vec<u8>>,
        deadline: Duration,
    ) -> Result<Captured, Error>;
}

impl Bounded for Command {
    fn run_bounded(
        &mut self,
        input: Option<Vec<u8>>,
        deadline: Duration,
    ) -> Result<Captured, Error> {
        let what = format!("{self:?}");
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        let mut child = self
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::Other(format!("{what}: {e}")))?;
        // Reader and writer threads keep a full pipe from stalling the child;
        // they end when it exits or is killed.
        let mut out = child.stdout.take().expect("piped");
        let mut err = child.stderr.take().expect("piped");
        let read_out = thread::spawn(move || {
            let mut v = Vec::new();
            let _ = out.read_to_end(&mut v);
            v
        });
        let read_err = thread::spawn(move || {
            let mut v = Vec::new();
            let _ = err.read_to_end(&mut v);
            v
        });
        let feed = input.map(|bytes| {
            let mut stdin = child.stdin.take().expect("piped");
            thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            })
        });
        let end = Instant::now() + deadline;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() > end => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(Error::Timeout(format!("{what} after {deadline:?}")));
                }
                Ok(None) => thread::sleep(Duration::from_millis(1)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(Error::Other(format!("{what}: {e}")));
                }
            }
        };
        let stdout = read_out.join().unwrap_or_default();
        let stderr = read_err.join().unwrap_or_default();
        if let Some(feed) = feed {
            let _ = feed.join();
        }
        if let Some(log) = std::env::var_os("DIFFTEST_STDERR_LOG") {
            // Every diagnostic the commands print, for the catalogue coverage check.
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(log)
            {
                let _ = f.write_all(&[stdout.as_slice(), &stderr].concat());
            }
        }
        Ok(Captured {
            status: status?,
            stdout,
            stderr,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_hung_command_times_out_and_is_reaped() {
        let started = Instant::now();
        let r = Command::new("sleep")
            .arg("30")
            .run_bounded(None, Duration::from_millis(200));
        assert!(matches!(r, Err(Error::Timeout(_))));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn output_and_input_are_captured_without_stalling() {
        let big = vec![b'x'; 1 << 20];
        let r = Command::new("cat")
            .run_bounded(Some(big.clone()), Duration::from_secs(10))
            .unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, big);
        let r = Command::new("sh")
            .args(["-c", "echo oops >&2; exit 3"])
            .run_bounded(None, Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            (r.status.code(), r.stderr.as_slice()),
            (Some(3), &b"oops\n"[..])
        );
    }
}
