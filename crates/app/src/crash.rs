//! The opt-in crash report: a panic hook that leaves a file behind, and
//! closes the input recording of the run that crashed.
//!
//! Nothing in the framework panics, but a game and its dependencies
//! can, and a player's machine has no terminal to read the message
//! from. A report on disk is what makes that crash a bug report.
//!
//! # Whose crash it is
//!
//! Everything the hook needs — the tick and frame, where reports go,
//! the recording to close — belongs to one run, in a [`CrashState`]
//! that run owns. While it runs, the run registers that state on the
//! thread executing it, and the hook, which runs on the thread that
//! panicked, reads the registrations of that thread and of no other.
//! Two runs in one process (a test harness, a server and a client, a
//! tool driving several) therefore never see each other's tick or
//! close each other's recording.
//!
//! The process-wide part is only the hook itself, installed once and
//! holding no state: std has one panic hook per process, and chaining
//! one per run would write every crash once per run ever started. A
//! panic on a thread that is not running an app (an audio callback, a
//! worker) belongs to no run and leaves no report here; the previous
//! hook still prints it.

use std::cell::{Cell, RefCell};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Once;

use crate::config::RunMode;
use crate::replay::TraceFile;

/// A recording shared between the run (which writes it) and the crash
/// handling on the same thread (which closes it).
pub(crate) type SharedTrace = Rc<RefCell<TraceFile>>;

/// What one run was doing, where the panic hook can read it.
///
/// Owned by the run and registered on the run's thread for as long as
/// it runs ([`CrashState::enter`] … [`CrashState::leave`]); read by the
/// hook on that thread only, so plain cells suffice.
#[derive(Debug)]
pub(crate) struct CrashState {
    tick: Cell<u64>,
    frame: Cell<u64>,
    /// How many ticks a recording closed now must cover: ticks completed,
    /// plus the one executing (so a replay reaches the failure).
    recorded_ticks: Cell<u64>,
    /// Where reports go; `None` when only a recording is guarded.
    report: Option<ReportTarget>,
    /// The run's recording, while there is one to close.
    recording: RefCell<Option<SharedTrace>>,
}

/// Where and as what a crash report is written.
#[derive(Debug, Clone)]
struct ReportTarget {
    dir: PathBuf,
    name: &'static str,
    mode: RunMode,
}

thread_local! {
    /// The runs executing on this thread, innermost last. Read only by
    /// the panic hook on this thread.
    static RUNS: RefCell<Vec<Weak<CrashState>>> = const { RefCell::new(Vec::new()) };
}

impl CrashState {
    /// The crash state of a run about to start; `report` says where its
    /// reports go, if anywhere. Installs the process's hook the first
    /// time it is asked for.
    pub(crate) fn new(report: Option<(PathBuf, &'static str, RunMode)>) -> Rc<Self> {
        install_hook();
        Rc::new(Self {
            tick: Cell::new(0),
            frame: Cell::new(0),
            recorded_ticks: Cell::new(0),
            report: report.map(|(dir, name, mode)| ReportTarget { dir, name, mode }),
            recording: RefCell::new(None),
        })
    }

    /// Register this run on the current thread: a panic here is its
    /// crash from now until [`Self::leave`].
    pub(crate) fn enter(self: &Rc<Self>) {
        let me = Rc::downgrade(self);
        // A registry in use means the hook itself is reading it; there is
        // nothing to register with then.
        let _ = RUNS.try_with(|runs| {
            if let Ok(mut runs) = runs.try_borrow_mut() {
                runs.retain(|run| run.strong_count() > 0 && !run.ptr_eq(&me));
                runs.push(me);
            }
        });
    }

    /// Stop answering for panics on this thread. Idempotent.
    pub(crate) fn leave(&self) {
        let me: *const Self = self;
        let _ = RUNS.try_with(|runs| {
            if let Ok(mut runs) = runs.try_borrow_mut() {
                runs.retain(|run| run.strong_count() > 0 && !core::ptr::eq(run.as_ptr(), me));
            }
        });
    }

    /// The tick about to execute.
    pub(crate) fn set_tick(&self, tick: u64) {
        self.tick.set(tick);
        self.recorded_ticks.set(tick.saturating_add(1));
    }

    /// The frame being run.
    pub(crate) fn set_frame(&self, frame: u64) {
        self.frame.set(frame);
    }

    /// How many ticks a recording closed now must cover.
    pub(crate) fn recorded_ticks(&self) -> u64 {
        self.recorded_ticks.get()
    }

    /// Guard this run's recording until [`Self::forget_recording`].
    pub(crate) fn guard_recording(&self, file: &SharedTrace) {
        *self.recording.borrow_mut() = Some(Rc::clone(file));
    }

    /// Stop guarding the recording: the run closes it itself.
    pub(crate) fn forget_recording(&self) {
        self.recording.borrow_mut().take();
    }

    /// The run's thread panicked: close the recording, then write the
    /// report. Never blocks and never panics. A recording the panicking
    /// code was itself writing is left as it is (`unfinished=1`, still
    /// replayable): on this thread that borrow cannot end while the hook
    /// runs, so there is nothing to wait for.
    fn crashed(&self, info: &PanicHookInfo<'_>) {
        // The input first: it is what reproduces the crash.
        let recording = self
            .recording
            .try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(file) = recording
            && let Ok(mut file) = file.try_borrow_mut()
        {
            match file.finish(self.recorded_ticks.get()) {
                Ok(()) => renew_diag::error!(
                    target: "renew-app",
                    "the input recording was closed by the crash: {}",
                    file.path().display()
                ),
                Err(error) => renew_diag::error!(
                    target: "renew-app",
                    "the input recording could not be closed: {error}"
                ),
            }
        }
        if let Some(ReportTarget { dir, name, mode }) = &self.report {
            let trace = std::backtrace::Backtrace::force_capture();
            let text = compose(
                name,
                *mode,
                self.tick.get(),
                self.frame.get(),
                &info.to_string(),
                &trace.to_string(),
            );
            // The directory may not exist yet on the first crash.
            let _ = renew_platform::fs::create_dir_all(dir);
            let path = report_path(dir, name);
            // A report that cannot be written has nowhere to say so; the
            // previous hook still prints the panic.
            let _ = renew_platform::fs::write(&path, text.as_bytes());
            renew_diag::error!(target: "renew-app", "crash report: {}", path.display());
        }
    }
}

/// Install the process's panic hook, once. It holds no state of its own:
/// it hands the panic to the runs registered on the panicking thread and
/// then runs whatever hook was installed before it (the default one
/// prints to the console).
fn install_hook() {
    // The registration of the process's one panic hook, written once and
    // carrying nothing: every fact about a run lives in that run.
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            crash_on_this_thread(info);
            previous(info);
        }));
    });
}

/// Hand a panic to every run executing on the panicking thread, innermost
/// first.
fn crash_on_this_thread(info: &PanicHookInfo<'_>) {
    let runs: Vec<Rc<CrashState>> = RUNS
        .try_with(|runs| {
            runs.try_borrow()
                .map(|runs| runs.iter().rev().filter_map(Weak::upgrade).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    for run in runs {
        run.crashed(info);
    }
}

/// The most reports kept side by side before the newest overwrites the
/// last slot.
const MAX_REPORTS: u32 = 1000;

/// The first unused report path in `dir`.
fn report_path(dir: &Path, name: &str) -> PathBuf {
    let mut path = dir.join(format!("{name}-crash-0.txt"));
    for index in 0..MAX_REPORTS {
        path = dir.join(format!("{name}-crash-{index}.txt"));
        if !matches!(renew_platform::fs::exists(&path), Ok(true)) {
            break;
        }
    }
    path
}

/// The build and target lines every report carries.
fn build_lines() -> String {
    format!(
        "build: {}\ntarget: {} {}\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// The text of a report.
fn compose(name: &str, mode: RunMode, tick: u64, frame: u64, panic: &str, trace: &str) -> String {
    format!(
        "{name} crashed\nmode: {}\ntick: {tick}\nframe: {frame}\n{}\n{panic}\n\n{trace}\n",
        mode.as_str(),
        build_lines(),
    )
}

/// The text of a report for a run that failed without a panic.
fn compose_error(name: &str, mode: RunMode, error: &str) -> String {
    format!(
        "{name} failed\nmode: {}\n{}\n{error}\n",
        mode.as_str(),
        build_lines(),
    )
}

/// Write a report for a fatal error that ended a run without a panic,
/// when a report directory was given. Returns where it went.
pub(crate) fn report_error(
    dir: &Path,
    name: &'static str,
    mode: RunMode,
    error: &str,
) -> Option<PathBuf> {
    let text = compose_error(name, mode, error);
    renew_platform::fs::create_dir_all(dir).ok()?;
    let path = report_path(dir, name);
    renew_platform::fs::write(&path, text.as_bytes()).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_names_the_run_and_where_it_was() {
        let text = compose(
            "demo",
            RunMode::Capture,
            42,
            7,
            "panicked at x.rs:1",
            "trace",
        );
        assert!(text.starts_with("demo crashed\nmode: capture\ntick: 42\nframe: 7\nbuild: "));
        assert!(text.contains("\n\npanicked at x.rs:1\n\ntrace\n"), "{text}");
    }

    #[test]
    fn an_error_report_has_no_indented_lines() {
        let text = compose_error("demo", RunMode::Headless, "the device was lost");
        assert!(
            text.starts_with("demo failed\nmode: headless\nbuild: "),
            "{text}"
        );
        assert!(text.ends_with("\n\nthe device was lost\n"), "{text}");
        for line in text.lines() {
            assert!(!line.starts_with(' '), "indented line {line:?} in {text:?}");
        }
    }

    #[test]
    fn registrations_are_per_run_and_leave_is_idempotent() {
        let a = CrashState::new(None);
        let b = CrashState::new(None);
        a.enter();
        b.enter();
        a.set_tick(4);
        b.set_tick(40);
        assert_eq!((a.recorded_ticks(), b.recorded_ticks()), (5, 41));
        let registered = || RUNS.with(|runs| runs.borrow().len());
        assert_eq!(registered(), 2);
        a.leave();
        a.leave();
        assert_eq!(registered(), 1);
        drop(b);
        // A dropped run's registration is swept on the next change.
        a.enter();
        assert_eq!(registered(), 1);
        a.leave();
        assert_eq!(registered(), 0);
    }

    #[test]
    fn a_report_takes_the_first_free_slot_and_never_overwrites_one() {
        let dir = std::env::temp_dir()
            .join("renew-app-crash-tests")
            .join(std::process::id().to_string());
        renew_platform::fs::create_dir_all(&dir).unwrap();
        let first = report_path(&dir, "slots");
        assert_eq!(first, dir.join("slots-crash-0.txt"));
        renew_platform::fs::write(&first, b"earlier").unwrap();
        assert_eq!(report_path(&dir, "slots"), dir.join("slots-crash-1.txt"));
        let _ = renew_platform::fs::remove_dir_all(&dir);
    }
}
