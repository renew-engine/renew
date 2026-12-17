//! The capture run mode: pictures written from an offscreen target.
//! Needs a Vulkan device (software or real); without one each test says
//! so and passes, unless `RENEW_FRAME_STRICT` is set.

#![cfg(feature = "gpu")]
#![allow(
    clippy::unwrap_used,
    clippy::disallowed_methods,
    reason = "a test helper reading what the run wrote"
)]

use std::path::{Path, PathBuf};

use renew_app::{App, AppError, Context, Game, Gpu, RunMode, Stage};

/// A directory of the test's own, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("renew-app-capture-{}-{name}", std::process::id()));
        Self(dir)
    }
    fn join(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn capture(path: &Path, ticks: u64) -> App {
    App::new("capture")
        .size(16, 8)
        .clear_color([1.0, 0.0, 0.0, 1.0])
        .shot(path)
        .ticks(Some(ticks))
}

/// Whether the failure is "no GPU here" rather than a defect.
fn no_gpu<T: std::fmt::Debug>(outcome: &Result<T, AppError>) -> bool {
    let missing = matches!(outcome, Err(AppError::Device { .. }));
    if missing {
        assert!(
            std::env::var_os("RENEW_FRAME_STRICT").is_none(),
            "no GPU on a lane that requires one: {outcome:?}"
        );
    }
    missing
}

/// Width and height from a PNG's header.
fn dimensions(path: &Path) -> (u32, u32) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (word(16), word(20))
}

#[test]
fn a_capture_writes_the_final_picture_and_a_numbered_sequence() {
    let dir = Scratch::new("sequence");
    let shot = dir.join("out").join("pic.png");
    let outcome = capture(&shot, 6)
        .args([
            format!("--shot={}", shot.display()),
            "--shot-every=2".to_string(),
        ])
        .unwrap()
        .run(());
    if no_gpu(&outcome) {
        return;
    }
    let report = outcome.unwrap();
    assert_eq!((report.ticks, report.frames_drawn), (6, 3));
    let names: Vec<String> = report
        .shots
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["pic_00000.png", "pic_00001.png", "pic_00002.png", "pic.png"]
    );
    for path in &report.shots {
        assert_eq!(dimensions(path), (16, 8), "{}", path.display());
    }
}

#[test]
fn a_gpu_resource_exists_in_capture_and_not_headless() {
    struct Probe(bool);
    impl Game for Probe {
        fn init(&mut self, ctx: &mut Context) -> Result<(), AppError> {
            let gpu: &Option<Gpu> = &ctx.gpu;
            self.0 = gpu.is_some();
            assert_eq!(ctx.mode() == RunMode::Capture, self.0);
            if let Some(gpu) = gpu {
                assert_eq!((gpu.extent().width, gpu.extent().height), (16, 8));
                assert!((gpu.aspect() - 2.0).abs() < 1e-6);
                assert!(gpu.drawable());
            }
            Ok(())
        }
    }
    let dir = Scratch::new("probe");
    let outcome = capture(&dir.join("p.png"), 1).run(Probe(false));
    if no_gpu(&outcome) {
        return;
    }
    outcome.unwrap();
    App::new("headless")
        .mode(RunMode::Headless)
        .ticks(Some(1))
        .run(Probe(true))
        .unwrap();
}

#[test]
fn a_run_held_short_of_its_ticks_by_a_pause_still_writes_its_picture_and_fails() {
    let dir = Scratch::new("paused");
    let shot = dir.join("held.png");
    let outcome = capture(&shot, 10)
        .system(Stage::FixedUpdate, "pause", |ctx| {
            if ctx.time.tick() == 2 {
                ctx.time.set_paused(true);
            }
            Ok(())
        })
        .run(());
    if no_gpu(&outcome) {
        return;
    }
    let error = outcome.unwrap_err();
    assert!(
        matches!(error, AppError::Incomplete { wanted: 10, .. }),
        "{error}"
    );
    assert_eq!(dimensions(&shot), (16, 8));
}

#[test]
fn a_picture_that_cannot_be_written_is_an_io_error_naming_the_path() {
    let dir = Scratch::new("blocked");
    std::fs::create_dir_all(&dir.0).unwrap();
    let blocker = dir.join("file");
    std::fs::write(&blocker, b"x").unwrap();
    let shot = blocker.join("pic.png");
    let outcome = capture(&shot, 1).run(());
    if no_gpu(&outcome) {
        return;
    }
    let error = outcome.unwrap_err();
    assert!(
        matches!(&error, AppError::Io { path, .. } if *path == shot),
        "{error}"
    );
}

#[test]
fn a_capture_larger_than_the_framework_renders_is_refused_before_a_device_exists() {
    let dir = Scratch::new("huge");
    let error = capture(&dir.join("h.png"), 1)
        .size(renew_app::MAX_CAPTURE_SIDE + 1, 8)
        .run(())
        .unwrap_err();
    assert!(matches!(error, AppError::Config { .. }), "{error}");
}

#[test]
fn a_capture_whose_device_was_taken_away_has_no_picture_and_says_so() {
    let dir = Scratch::new("taken");
    let shot = dir.join("gone.png");
    let outcome = capture(&shot, 2)
        .system(Stage::Render, "take the device", |ctx: &mut Context| {
            ctx.gpu = None;
            Ok(())
        })
        .run(());
    if no_gpu(&outcome) {
        return;
    }
    let error = outcome.unwrap_err();
    assert!(
        matches!(&error, AppError::Io { path, .. } if *path == shot),
        "{error}"
    );
    assert!(!shot.exists(), "nothing was written");
}
