//! `--log`. In a test binary of its own: the diagnostics sink is
//! process-wide and installed once, and no other test should run under
//! it.

use std::path::Path;

use renew_app::{App, AppError};

/// The log is in place before anything can refuse the run: a refused
/// configuration still leaves the log file, in a directory created for
/// it, for `App::main` to write the error into — and a second run asking
/// for the same file shares it.
#[test]
fn the_log_exists_before_the_run_can_be_refused() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("log")
        .join(std::process::id().to_string());
    let log = dir.join("not").join("yet").join("run.log");

    // Refusals that come before any file is chosen: no name at all, and
    // a directory that cannot be made because a file is in its way.
    let nameless = App::new("logged")
        .log_file("")
        .mode(renew_app::RunMode::Headless);
    let refused = nameless.run(()).unwrap_err();
    assert!(
        refused.to_string().contains("--log needs a file"),
        "{refused}"
    );
    // A path with no directory part is opened as given: the root itself
    // is such a path, and no log can be a directory.
    let refused = App::new("logged")
        .log_file("/")
        .mode(renew_app::RunMode::Headless)
        .run(())
        .unwrap_err();
    assert!(
        matches!(&refused, AppError::Io { path, .. } if path == Path::new("/")),
        "{refused}"
    );
    renew_platform::fs::create_dir_all(&dir).unwrap();
    let blocker = dir.join("blocker");
    renew_platform::fs::write(&blocker, b"x").unwrap();
    let refused = App::new("logged")
        .log_file(blocker.join("run.log"))
        .mode(renew_app::RunMode::Headless)
        .run(())
        .unwrap_err();
    assert!(matches!(refused, AppError::Io { .. }), "{refused}");
    let refused = App::new("logged")
        .tick_rate(0)
        .args([format!("--log={}", log.display()), "--headless".to_string()])
        .unwrap()
        .run(())
        .unwrap_err();
    assert!(matches!(refused, AppError::Config { .. }), "{refused}");
    assert!(renew_platform::fs::is_file(&log), "{}", log.display());

    // One log file per process: asking for another is refused by name.
    let elsewhere = dir.join("other.log");
    let refused = App::new("logged")
        .log_file(&elsewhere)
        .mode(renew_app::RunMode::Headless)
        .run(())
        .unwrap_err();
    assert!(
        refused.to_string().contains("one log file per process"),
        "{refused}"
    );

    let missing = dir.join("missing.trace");
    let refused = App::new("logged")
        .args([
            format!("--log={}", log.display()),
            "--headless".to_string(),
            format!("--replay={}", missing.display()),
        ])
        .unwrap()
        .run(())
        .unwrap_err();
    assert!(matches!(refused, AppError::Io { .. }), "{refused}");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}
