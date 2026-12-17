//! What a replay does with events that are not its own, and with the
//! window it recorded.

#![allow(
    clippy::unwrap_used,
    clippy::disallowed_methods,
    reason = "helpers that build and clean up the trace files a test plays"
)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use renew_app::{
    App, AppError, Context, Event, ExtendedEvent, GamepadButton, GamepadEvent, GamepadId, KeyCode,
    RunMode, Stage, WindowEvent,
};
use renew_trace::{Trace, TraceEvent, TraceHeader};

/// A scratch trace file, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!(
            "renew-app-replay-{}-{name}.trace",
            std::process::id()
        )))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A trace of `ticks` ticks at 60 Hz holding `events`, with the header's
/// extra keys.
fn write_trace(path: &Path, ticks: u64, keys: &[(&str, &str)], events: Vec<(u64, TraceEvent)>) {
    let mut header = TraceHeader::new("events", ticks, 16_666_667, 1).unwrap();
    for (key, value) in keys {
        header = header.with_key(key, value).unwrap();
    }
    let trace = Trace::new(header, events).unwrap();
    std::fs::write(path, renew_trace::write(&trace)).unwrap();
}

fn replay_of(path: &Path) -> App {
    App::new("events")
        .mode(RunMode::Headless)
        .args([format!("--replay={}", path.display())])
        .unwrap()
}

#[test]
fn live_input_is_not_heard_while_a_trace_plays() {
    let trace = Scratch::new("live");
    write_trace(trace.path(), 4, &[], Vec::new());
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = heard.clone();
    let mut app = replay_of(trace.path());
    app.add_event_handler("listen", move |_, event| {
        if matches!(event, Event::Gamepad(_)) {
            sink.borrow_mut().push(format!("{event:?}"));
        }
    });
    let report = app
        .system(Stage::FixedUpdate, "script", |ctx: &mut Context| {
            if ctx.time.tick() == 0 {
                ctx.input.inject(WindowEvent::Key {
                    code: KeyCode::KeyA,
                    pressed: true,
                    repeat: false,
                });
                ctx.input.inject_gamepad(GamepadEvent::Button {
                    pad: GamepadId(0),
                    button: GamepadButton::South,
                    pressed: true,
                });
            }
            assert!(!ctx.input.key_down(KeyCode::KeyA), "the trace is the input");
            assert!(!ctx.input.pad_down(GamepadId(0), GamepadButton::South));
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 4);
    assert_eq!(heard.borrow().len(), 0);
}

#[test]
fn the_recorded_window_the_pointer_leaving_and_a_bad_scale_replay_headless() {
    let trace = Scratch::new("window");
    let moved = renew_replay::to_trace(WindowEvent::PointerMoved { x: 5.0, y: 6.0 }).unwrap();
    let resized = renew_replay::to_trace(WindowEvent::Resized {
        width: 300,
        height: 200,
    })
    .unwrap();
    let scaled = renew_replay::to_trace(WindowEvent::ScaleFactorChanged { scale: 1.5 }).unwrap();
    write_trace(
        trace.path(),
        6,
        &[("width", "640"), ("height", "480"), ("scale", "2")],
        vec![
            (0, moved),
            (1, resized),
            (1, scaled),
            (3, TraceEvent::CursorLeft),
        ],
    );
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = heard.clone();
    let mut app = replay_of(trace.path());
    app.add_event_handler("listen", move |_, event| {
        if matches!(event, Event::Extended(ExtendedEvent::CursorLeft)) {
            sink.borrow_mut().push("left".to_string());
        }
    });
    app.system(Stage::FixedUpdate, "look", |ctx: &mut Context| {
        match ctx.time.tick() {
            0 => {
                // The window the input was recorded against.
                assert_eq!(ctx.window.size(), [640, 480]);
                assert!((ctx.window.scale_factor() - 2.0).abs() < f32::EPSILON);
            }
            2 => {
                assert_eq!(ctx.input.pointer(), Some([5.0, 6.0]));
                assert_eq!(ctx.window.size(), [300, 200]);
                assert!((ctx.window.scale_factor() - 1.5).abs() < f32::EPSILON);
            }
            4 => assert_eq!(ctx.input.pointer(), None, "the pointer left"),
            _ => {}
        }
        Ok(())
    })
    .run(())
    .unwrap();
    assert_eq!(heard.borrow().as_slice(), ["left"]);
}

#[test]
fn a_trace_asking_for_a_scale_no_window_has_leaves_the_scale_alone() {
    let trace = Scratch::new("scale");
    let nonsense = renew_replay::to_trace(WindowEvent::ScaleFactorChanged { scale: -2.0 });
    // Whether the encoding refuses it or carries it, the run is the same.
    let events = nonsense.map_or_else(|_| Vec::new(), |event| vec![(1, event)]);
    write_trace(trace.path(), 3, &[], events);
    let report = replay_of(trace.path())
        .system(Stage::FixedUpdate, "look", |ctx: &mut Context| {
            assert!((ctx.window.scale_factor() - 1.0).abs() < f32::EPSILON);
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 3);
}

#[test]
fn a_replayed_seed_reseeds_what_the_plugins_built() {
    let trace = Scratch::new("seed");
    write_trace(trace.path(), 2, &[("seed", "11")], Vec::new());
    let seen = Rc::new(RefCell::new(0));
    let out = seen.clone();
    let report = replay_of(trace.path())
        .system(Stage::Startup, "look", move |ctx: &mut Context| {
            *out.borrow_mut() = ctx.seed();
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!((*seen.borrow(), report.seed), (11, 11));
}

#[test]
fn a_game_that_fails_to_start_is_reported_with_where_it_failed() {
    struct Refuses;
    impl renew_app::Game for Refuses {
        fn init(&mut self, _: &mut Context) -> Result<(), AppError> {
            Err(AppError::msg("no save slot"))
        }
    }
    let error = App::new("init")
        .mode(RunMode::Headless)
        .ticks(Some(1))
        .run(Refuses)
        .unwrap_err();
    assert!(error.to_string().contains("game (init)"), "{error}");
    assert!(error.to_string().contains("no save slot"), "{error}");

    let error = App::new("reported")
        .mode(RunMode::Headless)
        .ticks(Some(1))
        .system(Stage::Startup, "reports", |ctx: &mut Context| {
            ctx.fail(AppError::msg("reported from a start-up system"));
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(error.to_string().contains("reported"), "{error}");
}

#[test]
fn a_recording_that_cannot_be_closed_fails_the_run_that_made_it() {
    let trace = Scratch::new("closing");
    let path = trace.path().to_path_buf();
    let doomed = path.clone();
    let error = App::new("closing")
        .mode(RunMode::Headless)
        .ticks(Some(3))
        .args([format!("--record={}", path.display())])
        .unwrap()
        .system(Stage::FixedUpdate, "sabotage", move |ctx: &mut Context| {
            if ctx.time.tick() == 1 {
                std::fs::remove_file(&doomed).unwrap();
            }
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(matches!(error, AppError::Io { .. }), "{error}");
}

#[test]
fn every_failure_in_a_shutdown_is_survived_and_the_first_is_reported() {
    let trace = Scratch::new("shutdown");
    let error = App::new("shutdown")
        .mode(RunMode::Headless)
        .ticks(Some(2))
        .args([format!("--record={}", trace.path().display())])
        .unwrap()
        .system(Stage::Shutdown, "fails", |_: &mut Context| {
            Err(AppError::msg("shutdown failed"))
        })
        .run(())
        .unwrap_err();
    assert!(error.to_string().contains("shutdown failed"), "{error}");
}
