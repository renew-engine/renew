//! Recording a run's input and feeding it back.
//!
//! The format and the event translation belong to `renew-trace` and
//! `renew-replay`; this module is the part neither may do — reading and
//! writing the file — and the bookkeeping that puts each event before
//! the tick it was recorded before.
//!
//! A recording is written **as the run goes**, not held until a clean
//! exit: the file is created (with its directory) before the first
//! tick, so a path that cannot be written is refused before anything
//! runs; events are appended every [`FLUSH_TICKS`] ticks (or sooner when
//! [`FLUSH_EVENTS`] are waiting); and the file is closed — its header
//! rewritten with the run's real length — at the end of the run, from
//! the crash hook when the game panics, or not at all when the process
//! is killed outright. A file that was never closed still replays: its
//! header says so (`unfinished=1`), and a replay plays it up to the
//! last event it holds.
//!
//! The header carries what a replay needs to rebuild the run around the
//! input: the seed, and the window's physical size and scale factor at
//! the start. Resizes and scale changes during the run are events.

use std::path::{Path, PathBuf};

use renew_event::WindowEvent;
use renew_replay::Decoded;
use renew_trace::{Trace, TraceEvent, TraceHeader};

use crate::error::AppError;

/// Ticks between appends to the trace file: half a second at 60 Hz.
pub(crate) const FLUSH_TICKS: u64 = 30;
/// Events held in memory before they are appended whatever the tick.
pub(crate) const FLUSH_EVENTS: usize = 4096;
/// The largest trace file a replay reads: 1 GiB. A trace is text the
/// engine did not necessarily write, so it is read with a bound.
pub(crate) const MAX_TRACE_BYTES: usize = 1 << 30;
/// The longest run a trace's header may ask for without `--ticks`: one
/// day of simulation. A header is untrusted; past this a replay needs
/// to be told how much of it to play.
pub(crate) const MAX_REPLAY_NANOS: u64 = 86_400 * 1_000_000_000;

/// The most of a recording held in memory at once while it is closed:
/// the events are copied behind the final header in pieces this size.
const CLOSE_CHUNK: usize = 1 << 20;

/// The widest or tallest window a trace may describe, physical pixels.
const MAX_WINDOW_SIDE: u32 = 1 << 16;

/// Header key of the run's seed.
const KEY_SEED: &str = "seed";
/// Header keys of the window at the start of the run: physical pixels
/// and scale factor.
const KEY_WIDTH: &str = "width";
const KEY_HEIGHT: &str = "height";
const KEY_SCALE: &str = "scale";
/// Header key of a file whose run has not been closed (yet).
const KEY_UNFINISHED: &str = "unfinished";
/// Header key counting events that had no trace encoding and were left
/// out (a warning names the first one).
const KEY_SKIPPED: &str = "skipped";

/// The window a run started with, as a recording describes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RecordedWindow {
    /// Physical pixels.
    pub(crate) size: [u32; 2],
    /// Physical pixels per logical pixel; finite and above zero.
    pub(crate) scale: f32,
}

/// Recorded input waiting to be fed back, in tick order.
#[derive(Debug)]
pub(crate) struct ReplayFeed {
    events: Vec<(u64, Decoded)>,
    cursor: usize,
    /// How many ticks the recorded run lasted.
    pub(crate) ticks: u64,
    /// The timestep the run was recorded at.
    pub(crate) timestep_nanos: u64,
    /// The seed the run was recorded with, when the header says.
    pub(crate) seed: Option<u64>,
    /// The window the run started with, when the header says.
    pub(crate) window: Option<RecordedWindow>,
    /// What errors call it.
    pub(crate) name: String,
    /// The file it came from (empty when parsed from text).
    pub(crate) path: PathBuf,
}

impl ReplayFeed {
    /// Load a trace file (at most [`MAX_TRACE_BYTES`]).
    pub(crate) fn load(path: &Path) -> Result<Self, AppError> {
        let text =
            renew_platform::fs::read_to_string_bounded(path, MAX_TRACE_BYTES).map_err(|error| {
                AppError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                }
            })?;
        let mut feed = Self::parse(&path.display().to_string(), &text)?;
        feed.path = path.to_path_buf();
        Ok(feed)
    }

    /// Parse trace text; `name` is what errors call it.
    pub(crate) fn parse(name: &str, text: &str) -> Result<Self, AppError> {
        let refuse = |message: String| AppError::Replay {
            message: format!("{name}: {message}"),
        };
        let trace = renew_trace::parse(text).map_err(|error| refuse(error.to_string()))?;
        let header = trace.header();
        let seed = match header.value(KEY_SEED) {
            Some(text) => Some(
                text.parse::<u64>()
                    .map_err(|_| refuse(format!("the seed `{text}` is not a whole number")))?,
            ),
            None => None,
        };
        let window = recorded_window(header).map_err(refuse)?;
        let events: Vec<(u64, Decoded)> = trace
            .events()
            .iter()
            .map(|(tick, event)| (*tick, renew_replay::decode(*event)))
            .collect();
        // A file whose run never closed it has no length of its own: it
        // lasted at least until its last event was delivered, and an
        // event at tick `k` is delivered before step `k` — so the run
        // reaches it only if it lasts `k + 1` ticks.
        let ticks = if header.value(KEY_UNFINISHED).is_some() {
            events.last().map_or(0, |(tick, _)| tick.saturating_add(1))
        } else {
            header.ticks()
        };
        // Older recordings left out what they could not encode; the
        // simulation that made them heard it, so the replay may differ.
        if let Some(skipped) = header.value(KEY_SKIPPED).filter(|count| *count != "0") {
            renew_diag::warn!(
                target: "renew-app",
                "{name}: {skipped} input events of the recorded run are not in the trace; the replay may not reach the same state"
            );
        }
        Ok(Self {
            events,
            cursor: 0,
            ticks,
            timestep_nanos: header.timestep_ns(),
            seed,
            window,
            name: name.to_string(),
            path: PathBuf::new(),
        })
    }

    /// Refuse a trace recorded at a different timestep.
    pub(crate) fn check_timestep(&self, timestep_nanos: u64) -> Result<(), AppError> {
        let recorded = self.timestep_nanos;
        if recorded == timestep_nanos {
            return Ok(());
        }
        Err(AppError::Replay {
            message: format!(
                "{} was recorded with a timestep of {recorded} ns and this run uses \
                 {timestep_nanos} ns; pass the tick rate it was recorded at",
                self.name
            ),
        })
    }

    /// The most ticks the header may ask for at this timestep.
    pub(crate) fn tick_ceiling(timestep_nanos: u64) -> u64 {
        MAX_REPLAY_NANOS / timestep_nanos.max(1)
    }

    /// The next recorded event due before the step numbered `tick`.
    pub(crate) fn next_before(&mut self, tick: u64) -> Option<Decoded> {
        let (at, event) = *self.events.get(self.cursor)?;
        if at > tick {
            return None;
        }
        self.cursor += 1;
        Some(event)
    }
}

/// The window a header describes, if it describes one; a malformed
/// description is refused rather than guessed at.
fn recorded_window(header: &TraceHeader) -> Result<Option<RecordedWindow>, String> {
    let (Some(width), Some(height), Some(scale)) = (
        header.value(KEY_WIDTH),
        header.value(KEY_HEIGHT),
        header.value(KEY_SCALE),
    ) else {
        return Ok(None);
    };
    let width: u32 = width
        .parse()
        .map_err(|_| format!("the window width `{width}` is not a whole number"))?;
    let height: u32 = height
        .parse()
        .map_err(|_| format!("the window height `{height}` is not a whole number"))?;
    if width > MAX_WINDOW_SIDE || height > MAX_WINDOW_SIDE {
        return Err(format!(
            "the window {width}x{height} is larger than any display ({MAX_WINDOW_SIDE} a side)"
        ));
    }
    let scale: f32 = scale
        .parse()
        .ok()
        .filter(|scale: &f32| scale.is_finite() && *scale > 0.0)
        .ok_or_else(|| format!("the window scale `{scale}` is not a positive number"))?;
    Ok(Some(RecordedWindow {
        size: [width, height],
        scale,
    }))
}

/// A recording in progress: a trace file that grows as the run goes.
#[derive(Debug)]
pub(crate) struct TraceFile {
    path: PathBuf,
    sample: String,
    timestep_nanos: u64,
    seed: u64,
    window: RecordedWindow,
    /// Encoded events not yet appended.
    pending: Vec<(u64, TraceEvent)>,
    /// The tick count at the last append.
    flushed_at: u64,
    /// Bytes of the provisional header at the start of the file: where
    /// the events begin.
    header_len: u64,
    /// Events that had no encoding and were left out.
    skipped: u64,
    /// The first failure to write; the recording stops growing then.
    error: Option<AppError>,
    finished: bool,
}

impl TraceFile {
    /// Create the file (and its directory) and write its provisional
    /// header. Refuses an empty path and a path that cannot be written,
    /// before the run starts.
    pub(crate) fn create(
        path: &Path,
        name: &str,
        timestep_nanos: u64,
        seed: u64,
        window: RecordedWindow,
    ) -> Result<Self, AppError> {
        if path.as_os_str().is_empty() {
            return Err(AppError::Config {
                message: "--record needs a file to write to".to_string(),
            });
        }
        let io = |error: renew_platform::fs::FsError| AppError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            renew_platform::fs::create_dir_all(parent).map_err(io)?;
        }
        let mut file = Self {
            path: path.to_path_buf(),
            sample: sample_name(name),
            timestep_nanos,
            seed,
            window,
            pending: Vec::new(),
            flushed_at: 0,
            header_len: 0,
            skipped: 0,
            error: None,
            finished: false,
        };
        let line = header_line(file.header(u64::MAX, true)?);
        renew_platform::fs::write(path, line.as_bytes()).map_err(io)?;
        file.header_len = line.len() as u64;
        Ok(file)
    }

    /// Describe the window the run really started with (a window run
    /// learns it only once the window exists) and write the header again.
    /// Nothing has been appended yet when this is called.
    pub(crate) fn restart(&mut self, window: RecordedWindow) -> Result<(), AppError> {
        if self.window == window {
            return Ok(());
        }
        self.window = window;
        let line = header_line(self.header(u64::MAX, true)?);
        renew_platform::fs::write(&self.path, line.as_bytes()).map_err(|error| AppError::Io {
            path: self.path.clone(),
            message: error.to_string(),
        })?;
        self.header_len = line.len() as u64;
        Ok(())
    }

    /// The file being written.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The header for a run of `ticks` ticks.
    fn header(&self, ticks: u64, unfinished: bool) -> Result<TraceHeader, AppError> {
        let mut header = TraceHeader::new(&self.sample, ticks, self.timestep_nanos, 1)
            .and_then(|header| header.with_key(KEY_SEED, &self.seed.to_string()))
            .and_then(|header| header.with_key(KEY_WIDTH, &self.window.size[0].to_string()))
            .and_then(|header| header.with_key(KEY_HEIGHT, &self.window.size[1].to_string()))
            .and_then(|header| header.with_key(KEY_SCALE, &self.window.scale.to_string()));
        if self.skipped > 0 {
            header =
                header.and_then(|header| header.with_key(KEY_SKIPPED, &self.skipped.to_string()));
        }
        if unfinished {
            header = header.and_then(|header| header.with_key(KEY_UNFINISHED, "1"));
        }
        header.map_err(|error| AppError::Replay {
            message: format!("the recording's header was refused: {error}"),
        })
    }

    /// Note one event, delivered before the step numbered `tick`. An
    /// event with no trace encoding is left out and counted; the rest of
    /// the session is kept.
    pub(crate) fn event(&mut self, tick: u64, event: WindowEvent) {
        match renew_replay::to_trace(event) {
            Ok(encoded) => self.push(tick, encoded),
            Err(refusal) => {
                if self.finished || self.error.is_some() {
                    return;
                }
                if self.skipped == 0 {
                    renew_diag::warn!(
                        target: "renew-app",
                        "{}: an event was left out of the recording ({refusal})",
                        self.path.display()
                    );
                }
                self.skipped = self.skipped.saturating_add(1);
            }
        }
    }

    /// Note that the pointer left the window, before the step numbered
    /// `tick` (recorded as `leave`).
    pub(crate) fn cursor_left(&mut self, tick: u64) {
        self.push(tick, TraceEvent::CursorLeft);
    }

    /// Hold one encoded event, appending when enough are waiting.
    fn push(&mut self, tick: u64, encoded: TraceEvent) {
        if self.finished || self.error.is_some() {
            return;
        }
        self.pending.push((tick, encoded));
        if self.pending.len() >= FLUSH_EVENTS {
            self.flush();
        }
    }

    /// `ticks` ticks have completed: append what is waiting when it is
    /// time to.
    pub(crate) fn ticks_done(&mut self, ticks: u64) {
        if ticks.saturating_sub(self.flushed_at) >= FLUSH_TICKS {
            self.flushed_at = ticks;
            self.flush();
        }
    }

    /// Append every waiting event to the file.
    pub(crate) fn flush(&mut self) {
        if self.pending.is_empty() || self.finished || self.error.is_some() {
            return;
        }
        let events = core::mem::take(&mut self.pending);
        let outcome = self.header(u64::MAX, true).and_then(|header| {
            let trace = Trace::new(header, events).map_err(|error| AppError::Replay {
                message: format!("the recording is not a valid trace: {error}"),
            })?;
            let text = renew_trace::write(&trace);
            let lines = text.split_once('\n').map_or("", |(_, lines)| lines);
            renew_platform::fs::append(&self.path, lines.as_bytes()).map_err(|error| AppError::Io {
                path: self.path.clone(),
                message: error.to_string(),
            })
        });
        if let Err(error) = outcome {
            renew_diag::error!(target: "renew-app", "the recording stopped: {error}");
            self.error = Some(error);
        }
    }

    /// Close the recording: append what is waiting and rewrite the header
    /// with the run's length. Once; later calls return `Ok`.
    ///
    /// The closed file is built beside the open one — the final header,
    /// then the events copied over in [`CLOSE_CHUNK`] pieces — and renamed
    /// over it, so memory stays bounded however long the run was (this
    /// also runs from the crash hook) and a failure part-way leaves the
    /// open file, which still replays, where it was.
    pub(crate) fn finish(&mut self, ticks: u64) -> Result<(), AppError> {
        if self.finished {
            return Ok(());
        }
        self.flush();
        self.finished = true;
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        let closing = renew_platform::fs::sibling_with_suffix(&self.path, ".closing");
        let outcome = self.write_closed(&closing, ticks);
        if outcome.is_err() {
            let _ = renew_platform::fs::remove_file_if_exists(&closing);
        }
        outcome
    }

    /// Write the closed recording to `closing` and put it in place.
    fn write_closed(&self, closing: &Path, ticks: u64) -> Result<(), AppError> {
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |error: renew_platform::fs::FsError| AppError::Io {
                path,
                message: error.to_string(),
            }
        };
        let total = renew_platform::fs::file_size(&self.path).map_err(io(&self.path))?;
        let header = header_line(self.header(ticks, false)?);
        renew_platform::fs::write(closing, header.as_bytes()).map_err(io(closing))?;
        let mut offset = self.header_len.min(total);
        while offset < total {
            let len = usize::try_from(total - offset)
                .unwrap_or(CLOSE_CHUNK)
                .min(CLOSE_CHUNK);
            let piece =
                renew_platform::fs::read_range(&self.path, offset, len).map_err(io(&self.path))?;
            renew_platform::fs::append(closing, &piece).map_err(io(closing))?;
            offset += len as u64;
        }
        renew_platform::fs::rename(closing, &self.path).map_err(io(&self.path))
    }
}

/// The header as one line of text, newline included.
fn header_line(header: TraceHeader) -> String {
    // An empty trace always builds: no event can break its rules.
    match Trace::new(header, Vec::new()) {
        Ok(trace) => renew_trace::write(&trace),
        Err(_) => String::new(),
    }
}

/// An application name as a header field: no whitespace or control
/// characters, never empty.
fn sample_name(name: &str) -> String {
    let sample: String = name
        .chars()
        .map(|c| {
            if c.is_whitespace() || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    if sample.is_empty() {
        "app".to_string()
    } else {
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_event::KeyCode;

    const WINDOW: RecordedWindow = RecordedWindow {
        size: [1920, 1080],
        scale: 1.5,
    };

    /// A directory of the test's own, removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(
                std::env::temp_dir()
                    .join("renew-app-replay-tests")
                    .join(format!("{}-{name}", std::process::id())),
            )
        }

        fn join(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = renew_platform::fs::remove_dir_all(&self.0);
        }
    }

    fn key(pressed: bool) -> WindowEvent {
        WindowEvent::Key {
            code: KeyCode::Space,
            pressed,
            repeat: false,
        }
    }

    #[test]
    fn a_recording_feeds_back_in_tick_order_with_its_seed_and_window() {
        let dir = Scratch::new("order");
        let path = dir.join("deeper").join("a.trace");
        let mut file = TraceFile::create(&path, "my game", 8_333_333, 7, WINDOW).unwrap();
        file.event(2, key(true));
        file.event(2, WindowEvent::Focused(false));
        file.cursor_left(3);
        file.flush();
        file.event(5, key(false));
        file.finish(10).unwrap();

        let mut feed = ReplayFeed::load(&path).unwrap();
        assert_eq!(feed.ticks, 10);
        assert_eq!(feed.seed, Some(7));
        assert_eq!(feed.window, Some(WINDOW));
        assert_eq!(feed.next_before(1), None);
        assert_eq!(feed.next_before(2), Some(Decoded::Window(key(true))));
        assert_eq!(
            feed.next_before(2),
            Some(Decoded::Window(WindowEvent::Focused(false)))
        );
        assert_eq!(feed.next_before(2), None);
        assert_eq!(
            feed.next_before(3),
            Some(Decoded::Extended(renew_event::ExtendedEvent::CursorLeft))
        );
        assert_eq!(feed.next_before(9), Some(Decoded::Window(key(false))));
        assert_eq!(feed.next_before(9), None);
        assert!(feed.check_timestep(8_333_333).is_ok());
        let wrong = feed.check_timestep(16_666_667).unwrap_err();
        assert!(matches!(wrong, AppError::Replay { .. }), "{wrong}");
    }

    #[test]
    fn an_unclosed_recording_is_on_disk_and_replays_to_its_last_event() {
        let dir = Scratch::new("unclosed");
        let path = dir.join("b.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 3, WINDOW).unwrap();
        file.event(0, key(true));
        file.event(4, key(false));
        file.ticks_done(FLUSH_TICKS);
        // Never finished: the process went away here.
        drop(file);
        let mut feed = ReplayFeed::load(&path).unwrap();
        // The last event is delivered before step 4, so the run lasts
        // through it: five ticks, 0..=4.
        assert_eq!(feed.ticks, 5);
        assert_eq!(feed.seed, Some(3));
        assert_eq!(feed.next_before(0), Some(Decoded::Window(key(true))));
        assert_eq!(
            feed.next_before(feed.ticks - 1),
            Some(Decoded::Window(key(false)))
        );
    }

    #[test]
    fn an_unencodable_event_is_skipped_and_counted_not_fatal() {
        let dir = Scratch::new("skip");
        let path = dir.join("c.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 0, WINDOW).unwrap();
        file.event(0, WindowEvent::TextEntered { ch: 0xD800 });
        file.event(1, key(true));
        // Every one is counted (the warning is said once).
        file.event(2, WindowEvent::TextEntered { ch: 0xDFFF });
        file.finish(3).unwrap();
        let text = renew_platform::fs::read_to_string(&path).unwrap();
        assert!(text.contains(" skipped=2"), "{text}");
        let mut feed = ReplayFeed::load(&path).unwrap();
        assert_eq!(feed.next_before(3), Some(Decoded::Window(key(true))));
    }

    #[test]
    fn a_recording_path_with_no_directory_part_is_created_as_given() {
        // The root is such a path, and a recording cannot be a directory.
        let refused = TraceFile::create(Path::new("/"), "g", 16_666_667, 0, WINDOW);
        assert!(
            matches!(&refused, Err(AppError::Io { path, .. }) if path == Path::new("/")),
            "{:?}",
            refused.err()
        );
    }

    #[test]
    fn a_recording_longer_than_one_close_chunk_closes_whole() {
        let dir = Scratch::new("long");
        let path = dir.join("long.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 0, WINDOW).unwrap();
        // Enough events that the file is several close chunks long.
        let events = 3 * CLOSE_CHUNK as u64 / 20;
        for tick in 0..events {
            file.event(tick, key(tick % 2 == 0));
        }
        file.finish(events).unwrap();
        assert!(
            !renew_platform::fs::exists(&renew_platform::fs::sibling_with_suffix(
                &path, ".closing"
            ))
            .unwrap()
        );
        let mut feed = ReplayFeed::load(&path).unwrap();
        assert_eq!(feed.ticks, events);
        let mut count = 0;
        while feed.next_before(events).is_some() {
            count += 1;
        }
        assert_eq!(count, events);
    }

    #[test]
    fn an_empty_record_path_is_refused_up_front() {
        let error = TraceFile::create(Path::new(""), "g", 1, 0, WINDOW).unwrap_err();
        assert!(matches!(error, AppError::Config { .. }), "{error}");
    }

    #[test]
    fn a_hostile_header_window_is_refused() {
        for keys in [
            "width=10 height=10 scale=NaN",
            "width=10 height=10 scale=-1",
            "width=10 height=10 scale=inf",
            "width=-1 height=10 scale=1",
            "width=10 height=99999999999 scale=1",
            "width=10 height=100000 scale=1",
        ] {
            let text = format!("renew-trace 3 sample=g ticks=1 timestep_ns=1 budget=1 {keys}\n");
            let error = ReplayFeed::parse("t", &text).unwrap_err();
            assert!(matches!(error, AppError::Replay { .. }), "{keys}: {error}");
        }
        let text = "renew-trace 3 sample=g ticks=1 timestep_ns=1 budget=1 seed=x\n";
        assert!(ReplayFeed::parse("t", text).is_err());
    }

    /// Replace the recording with a directory of the same name, so that
    /// the next write to it is refused.
    fn sabotage(path: &Path) {
        std::fs::remove_file(path).unwrap();
        std::fs::create_dir(path).unwrap();
    }

    #[test]
    fn a_path_that_cannot_be_written_is_refused_up_front() {
        let dir = Scratch::new("blocked");
        std::fs::create_dir_all(&dir.0).unwrap();
        let blocker = dir.join("file");
        renew_platform::fs::write(&blocker, b"x").unwrap();
        let under_a_file = TraceFile::create(&blocker.join("a.trace"), "g", 1, 0, WINDOW);
        assert!(
            matches!(under_a_file, Err(AppError::Io { .. })),
            "{under_a_file:?}"
        );
        let a_directory = TraceFile::create(&dir.0, "g", 1, 0, WINDOW);
        assert!(
            matches!(a_directory, Err(AppError::Io { .. })),
            "{a_directory:?}"
        );
    }

    #[test]
    fn a_window_learned_late_rewrites_the_header_before_anything_is_appended() {
        let dir = Scratch::new("restart");
        let path = dir.join("r.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 1, WINDOW).unwrap();
        let before = renew_platform::fs::read(&path).unwrap();
        file.restart(WINDOW).unwrap();
        assert_eq!(renew_platform::fs::read(&path).unwrap(), before);
        let real = RecordedWindow {
            size: [640, 480],
            scale: 1.0,
        };
        file.restart(real).unwrap();
        file.finish(1).unwrap();
        assert_eq!(ReplayFeed::load(&path).unwrap().window, Some(real));

        let mut file = TraceFile::create(&path, "g", 16_666_667, 1, WINDOW).unwrap();
        sabotage(&path);
        let refused = file.restart(real).unwrap_err();
        assert!(matches!(refused, AppError::Io { .. }), "{refused}");
    }

    #[test]
    fn a_write_that_fails_stops_the_recording_and_the_close_reports_it() {
        let dir = Scratch::new("stopped");
        let path = dir.join("s.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 0, WINDOW).unwrap();
        file.event(0, key(true));
        sabotage(&path);
        file.flush();
        // Nothing more is held once the recording has stopped, and an
        // event with no encoding is not even counted.
        file.event(1, key(false));
        file.event(1, WindowEvent::TextEntered { ch: 0xD800 });
        file.cursor_left(2);
        assert!(file.pending.is_empty() && file.skipped == 0);
        let failure = file.finish(5).unwrap_err();
        assert!(matches!(failure, AppError::Io { .. }), "{failure}");
        // A recording closes once.
        file.finish(5).unwrap();
        file.event(3, key(true));
        file.cursor_left(3);
        assert_eq!(file.pending.len(), 0);
    }

    #[test]
    fn closing_a_recording_that_vanished_fails_and_leaves_no_half_file() {
        let dir = Scratch::new("vanished");
        let path = dir.join("v.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 0, WINDOW).unwrap();
        std::fs::remove_file(&path).unwrap();
        let failure = file.finish(4).unwrap_err();
        assert!(matches!(failure, AppError::Io { .. }), "{failure}");
        let closing = renew_platform::fs::sibling_with_suffix(&path, ".closing");
        assert!(!closing.exists());
    }

    #[test]
    fn enough_waiting_events_are_appended_without_waiting_for_the_ticks() {
        let dir = Scratch::new("burst");
        let path = dir.join("b.trace");
        let mut file = TraceFile::create(&path, "g", 16_666_667, 0, WINDOW).unwrap();
        let header = std::fs::metadata(&path).unwrap().len();
        for _ in 0..FLUSH_EVENTS {
            file.event(0, key(true));
        }
        assert_eq!(file.pending.len(), 0);
        assert!(std::fs::metadata(&path).unwrap().len() > header);
        assert_eq!(file.path(), path.as_path());
    }

    #[test]
    fn an_application_name_becomes_one_header_word() {
        assert_eq!(sample_name("my\tgame\n"), "my-game-");
        assert_eq!(sample_name(""), "app");
    }
}
