//! The opt-in crash report. In a test binary of its own: the panic hook
//! is process-wide, and no other test should run under it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use renew_app::{App, AppError, Context, Game, RunMode};

struct Doomed;

impl Game for Doomed {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        assert!(ctx.time.tick() < 7, "the simulation gave out");
        Ok(())
    }
}

#[test]
fn a_panic_in_game_code_leaves_a_report_naming_the_tick() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    // Reports are numbered and never overwritten, and earlier runs of
    // this test left theirs: the one this run writes is the first slot
    // that is free now.
    let slot = |index: u32| dir.join(format!("doomed-crash-{index}.txt"));
    let free = (0..1000)
        .find(|index| !renew_platform::fs::exists(&slot(*index)).unwrap())
        .expect("a free report slot");

    let run = || {
        App::new("doomed")
            .mode(RunMode::Headless)
            .ticks(Some(20))
            .crash_reports(dir.clone())
            .run(Doomed)
    };
    let outcome = catch_unwind(AssertUnwindSafe(run));
    assert!(outcome.is_err(), "the game's assertion fired");

    let written = renew_platform::fs::read_to_string(&slot(free)).unwrap();
    assert!(
        written.starts_with("doomed crashed\nmode: headless\ntick: 7\n"),
        "{written}"
    );
    assert!(written.contains("the simulation gave out"), "{written}");
}

/// A recording the crash cannot close is left as it was written: still
/// marked unfinished, still replayable.
#[test]
fn a_recording_the_crash_cannot_close_is_left_open() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("crash-open")
        .join(std::process::id().to_string());
    let trace = dir.join("doomed.trace");
    // The closed copy is built beside the open one; a directory in its
    // place makes the close fail.
    renew_platform::fs::create_dir_all(&dir.join("doomed.trace.closing")).unwrap();
    let run = || {
        App::new("doomed")
            .mode(RunMode::Headless)
            .ticks(Some(20))
            .args([format!("--record={}", trace.display())])
            .unwrap()
            .run(Doomed)
    };
    let outcome = catch_unwind(AssertUnwindSafe(run));
    assert!(outcome.is_err(), "the game's assertion fired");
    let written = renew_platform::fs::read_to_string(&trace).unwrap();
    let header = written.lines().next().unwrap_or("");
    assert!(header.contains("unfinished"), "{written}");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}
