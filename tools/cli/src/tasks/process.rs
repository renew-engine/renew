//! Child processes with a deadline and bounded output.
//!
//! Every child is started with standard input closed and both output
//! streams piped. Two reader threads split the streams into lines; the
//! calling thread receives them, keeps at most [`Limits::output_bytes`]
//! of each stream, and checks the deadline and the observer's
//! cancellation between lines. A child past its deadline, or whose caller
//! cancelled, is killed and waited for — nothing is left running.

use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::{Limits, Observer, TaskError};

/// The longest single line kept whole; the rest of a longer line is
/// dropped and counted.
const MAX_LINE_BYTES: usize = 256 * 1024;

/// How long the output streams may stay open after the child itself is
/// gone, because something it started still holds them.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// What a finished child left behind.
#[derive(Clone, Debug, Default)]
pub struct Captured {
    /// The exit code; `None` when killed or ended by a signal.
    pub code: Option<i32>,
    /// Standard output, up to the limit.
    pub stdout: String,
    /// Standard error, up to the limit.
    pub stderr: String,
    /// Bytes of output dropped by the limits.
    pub dropped_bytes: u64,
    /// Killed at the deadline.
    pub timed_out: bool,
    /// Killed because the observer cancelled.
    pub cancelled: bool,
    /// Wall time from spawn to exit.
    pub duration: Duration,
}

impl Captured {
    /// Exited by itself with code 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out && !self.cancelled
    }

    /// One sentence on how the child ended.
    #[must_use]
    pub fn ending(&self) -> String {
        if self.timed_out {
            format!(
                "killed after {} s (the time limit)",
                self.duration.as_secs()
            )
        } else if self.cancelled {
            "cancelled".to_string()
        } else {
            match self.code {
                Some(code) => format!("exited with code {code}"),
                None => "ended without an exit code".to_string(),
            }
        }
    }
}

/// Which stream a line came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stream {
    /// Standard output.
    Out,
    /// Standard error.
    Err,
}

enum Message {
    Line(Stream, String),
    Dropped(u64),
}

/// Run `command` to completion within `limits`.
///
/// `on_line` sees every line of both streams as it arrives (including
/// lines past the kept limit), so a caller can parse structured output
/// without keeping it all.
///
/// # Errors
///
/// [`TaskError`] when the program cannot be started.
pub fn run(
    command: &mut Command,
    limits: &Limits,
    observer: &mut dyn Observer,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Captured, TaskError> {
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|error| TaskError::new(format!("cannot start `{program}`: {error}")))?;

    let (sender, receiver) = mpsc::channel::<Message>();
    let mut readers = Vec::with_capacity(2);
    if let Some(stdout) = child.stdout.take() {
        let sender = sender.clone();
        readers.push(thread::spawn(move || {
            read_lines(stdout, Stream::Out, &sender);
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let sender = sender.clone();
        readers.push(thread::spawn(move || {
            read_lines(stderr, Stream::Err, &sender);
        }));
    }
    drop(sender);

    let deadline = started + limits.timeout;
    let mut captured = Captured::default();
    let mut exited = None;
    let mut exited_at = None;
    let mut abandoned = false;
    loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(Message::Line(stream, line)) => {
                if stream == Stream::Err && is_cargo_status(&line) {
                    observer.progress(line.trim());
                }
                on_line(stream, &line);
                keep(&mut captured, stream, &line, limits.output_bytes);
            }
            Ok(Message::Dropped(bytes)) => captured.dropped_bytes += bytes,
            // Both readers finished: the streams are closed.
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if exited.is_none() {
            if Instant::now() >= deadline {
                captured.timed_out = true;
                exited = Some(stop(&mut child));
            } else if observer.cancelled() {
                captured.cancelled = true;
                exited = Some(stop(&mut child));
            } else if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status.code());
            }
            if exited.is_some() {
                exited_at = Some(Instant::now());
            }
        } else if exited_at.is_some_and(|at| at.elapsed() >= PIPE_GRACE) {
            // The child is gone but something it started still holds the
            // pipes open. Stop reading and leave the readers to end with
            // the pipes: joining them would wait for that something.
            abandoned = true;
            break;
        }
    }
    let code = match exited {
        Some(code) => code,
        None => match child.wait() {
            Ok(status) => status.code(),
            Err(_) => None,
        },
    };
    if !abandoned {
        for reader in readers {
            let _ = reader.join();
        }
    }
    captured.code = if captured.timed_out || captured.cancelled {
        None
    } else {
        code
    };
    captured.duration = started.elapsed();
    Ok(captured)
}

/// One of cargo's status lines (`Compiling x`, `Finished …`), which are
/// what a caller watching a long build wants to see go by.
fn is_cargo_status(line: &str) -> bool {
    let trimmed = line.trim_start();
    [
        "Compiling ",
        "Finished ",
        "Running ",
        "Checking ",
        "Blocking ",
    ]
    .iter()
    .any(|word| trimmed.starts_with(word))
}

/// Kill and reap.
fn stop(child: &mut Child) -> Option<i32> {
    let _ = child.kill();
    child.wait().ok().and_then(|status| status.code())
}

fn keep(captured: &mut Captured, stream: Stream, line: &str, cap: usize) {
    let target = match stream {
        Stream::Out => &mut captured.stdout,
        Stream::Err => &mut captured.stderr,
    };
    if target.len() + line.len() < cap {
        target.push_str(line);
        target.push('\n');
    } else {
        captured.dropped_bytes += u64::try_from(line.len() + 1).unwrap_or(u64::MAX);
    }
}

/// Split a stream into lines and send them; a line longer than
/// [`MAX_LINE_BYTES`] is cut there and the rest counted as dropped.
fn read_lines(mut source: impl std::io::Read, stream: Stream, sender: &mpsc::Sender<Message>) {
    let mut buffer = [0_u8; 8192];
    let mut line: Vec<u8> = Vec::new();
    let mut overflow: u64 = 0;
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for &byte in buffer.iter().take(read) {
            if byte == b'\n' {
                let text = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_string();
                if sender.send(Message::Line(stream, text)).is_err() {
                    return;
                }
                if overflow > 0 {
                    let _ = sender.send(Message::Dropped(overflow));
                    overflow = 0;
                }
                line.clear();
            } else if line.len() < MAX_LINE_BYTES {
                line.push(byte);
            } else {
                overflow += 1;
            }
        }
    }
    if !line.is_empty() {
        let text = String::from_utf8_lossy(&line).into_owned();
        let _ = sender.send(Message::Line(stream, text));
    }
    if overflow > 0 {
        let _ = sender.send(Message::Dropped(overflow));
    }
    // Drain so the child never blocks on a full pipe after a cut.
    let _ = source.read_to_end(&mut Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::Quiet;

    /// A command that prints and exits, on whichever shell the host has.
    #[cfg(windows)]
    fn echo(text: &str) -> Command {
        let mut command = Command::new("cmd");
        command.args(["/C", "echo", text]);
        command
    }

    /// A command that prints and exits, on whichever shell the host has.
    #[cfg(not(windows))]
    fn echo(text: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", &format!("echo {text}")]);
        command
    }

    fn ignore(_stream: Stream, _line: &str) {}

    #[test]
    fn a_child_s_output_is_kept_and_its_code_reported() {
        let mut lines = Vec::new();
        let captured = run(
            &mut echo("hello"),
            &Limits::default(),
            &mut Quiet,
            &mut |_, line| lines.push(line.to_string()),
        )
        .expect("the shell starts");
        assert!(captured.success(), "{captured:?}");
        assert!(captured.stdout.contains("hello"), "{captured:?}");
        assert!(lines.iter().any(|line| line.contains("hello")));
    }

    #[test]
    fn output_past_the_limit_is_counted_not_kept() {
        let limits = Limits {
            output_bytes: 2,
            ..Limits::default()
        };
        let captured = run(&mut echo("a long line"), &limits, &mut Quiet, &mut ignore)
            .expect("the shell starts");
        assert!(captured.stdout.is_empty(), "{captured:?}");
        assert!(captured.dropped_bytes > 0, "{captured:?}");
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error() {
        let result = run(
            &mut Command::new("renew-no-such-program-anywhere"),
            &Limits::default(),
            &mut Quiet,
            &mut ignore,
        );
        let error = result.expect_err("nothing to start");
        assert!(
            error
                .0
                .contains("cannot start `renew-no-such-program-anywhere`"),
            "{error}"
        );
    }
}
