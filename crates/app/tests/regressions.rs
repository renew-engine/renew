//! Behaviour that once went wrong, pinned headless: controllers under
//! pause and focus, recording and replay, crashes, configuration
//! refusals, shutdown and bounded runs.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use renew_app::{
    App, AppError, Context, Game, GamepadAxis, GamepadButton, GamepadEvent, GamepadId, KeyCode,
    Plugin, RunMode, Stage, WindowEvent,
};

type Log = Rc<RefCell<Vec<String>>>;

fn headless(name: &'static str, ticks: u64) -> App {
    App::new(name).mode(RunMode::Headless).ticks(Some(ticks))
}

/// A directory of this test's own under the build's scratch area,
/// removed when the test ends however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(
            Path::new(env!("CARGO_TARGET_TMPDIR"))
                .join("regressions")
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

const PAD: GamepadId = GamepadId(0);

fn south(pressed: bool) -> GamepadEvent {
    GamepadEvent::Button {
        pad: PAD,
        button: GamepadButton::South,
        pressed,
    }
}

fn key(code: KeyCode, pressed: bool) -> WindowEvent {
    WindowEvent::Key {
        code,
        pressed,
        repeat: false,
    }
}

fn connect() -> GamepadEvent {
    GamepadEvent::Connected {
        pad: PAD,
        info: renew_event::GamepadInfo::default(),
    }
}

/// A South tap in the pause menu does not reach the first tick after the
/// pause, exactly as an Enter tap does not.
#[test]
fn a_controller_tap_during_a_pause_does_not_reach_the_simulation() {
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("pad-pause", 6)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => ctx.input.inject_gamepad(connect()),
                3 => ctx.time.set_paused(true),
                5 => {
                    ctx.input.inject(key(KeyCode::Enter, true));
                    ctx.input.inject(key(KeyCode::Enter, false));
                    ctx.input.inject_gamepad(south(true));
                    ctx.input.inject_gamepad(south(false));
                }
                8 => ctx.time.set_paused(false),
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            let input = &ctx.input;
            seen.borrow_mut().push(format!(
                "tick {}: enter={} south={}",
                ctx.time.tick(),
                input.key_pressed(KeyCode::Enter) || input.key_released(KeyCode::Enter),
                input.pad_pressed(PAD, GamepadButton::South)
                    || input.pad_released(PAD, GamepadButton::South),
            ));
            Ok(())
        })
        .run(())
        .unwrap();
    assert!(
        log.borrow()
            .iter()
            .all(|line| line.ends_with("enter=false south=false")),
        "{:?}",
        log.borrow()
    );
}

/// Focus loss releases a held controller button, and a controller in use
/// while unfocused is not heard.
#[test]
fn focus_loss_releases_controllers_and_an_unfocused_one_is_not_heard() {
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("pad-focus", 4)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => {
                    ctx.input.inject_gamepad(connect());
                    ctx.input.inject_gamepad(south(true));
                    ctx.input.inject(key(KeyCode::KeyW, true));
                }
                2 => ctx.input.inject(WindowEvent::Focused(false)),
                3 => ctx.input.inject_gamepad(GamepadEvent::Button {
                    pad: PAD,
                    button: GamepadButton::East,
                    pressed: true,
                }),
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            let input = &ctx.input;
            seen.borrow_mut().push(format!(
                "tick {}: w={} south={} east={}",
                ctx.time.tick(),
                input.key_down(KeyCode::KeyW),
                input.pad_down(PAD, GamepadButton::South),
                input.pad_down(PAD, GamepadButton::East),
            ));
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(
        *log.borrow(),
        [
            "tick 0: w=true south=true east=false",
            "tick 1: w=false south=false east=false",
            "tick 2: w=false south=false east=false",
            "tick 3: w=false south=false east=false",
        ]
    );
}

/// `ActionsPlugin` hears controllers from the per-tick stream, so a tap in
/// the pause menu does not reach the action layer either.
#[test]
fn the_action_layer_hears_controllers_per_tick() {
    use renew_app::actions::{ActionKind, Bind, Input as ActionLayer, PlayerId};
    use renew_app::plugins::ActionsPlugin;

    let mut layer = ActionLayer::new();
    let map = layer.add_map("play", 0);
    let jump = layer.add_action(map, "jump", ActionKind::Button);
    layer.bind(jump, Bind::pad(GamepadButton::South));
    let jumps = Rc::new(RefCell::new(0_u32));
    let counted = Rc::clone(&jumps);
    headless("pad-actions", 6)
        .plugin(ActionsPlugin)
        .resource(layer)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => ctx.input.inject_gamepad(connect()),
                2 => ctx.time.set_paused(true),
                4 => {
                    ctx.input.inject_gamepad(south(true));
                    ctx.input.inject_gamepad(south(false));
                }
                6 => ctx.time.set_paused(false),
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "count", move |ctx| {
            if ctx
                .resources
                .require::<ActionLayer>()?
                .pressed(PlayerId(0), jump)
            {
                *counted.borrow_mut() += 1;
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(*jumps.borrow(), 0);
}

/// A game whose digest is its seed and the sum of its ticks' keys.
struct Seeded {
    seed: u64,
    presses: u64,
    fail_at: Option<u64>,
}

impl Game for Seeded {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Space) {
            self.presses += ctx.time.tick() + 1;
        }
        if self.fail_at == Some(ctx.time.tick()) {
            return Err(AppError::msg("boom"));
        }
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        self.seed.wrapping_mul(1_000_003) ^ self.presses
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shape `run_with` takes a constructor in"
)]
fn seeded(ctx: &mut Context) -> Result<Seeded, AppError> {
    Ok(Seeded {
        seed: ctx.seed(),
        presses: 0,
        fail_at: None,
    })
}

fn press_space_every_third_frame(app: App) -> App {
    app.system(Stage::First, "press", |ctx| {
        if ctx.time.frame() % 3 == 0 {
            ctx.input.inject(key(KeyCode::Space, true));
            ctx.input.inject(key(KeyCode::Space, false));
        }
        Ok(())
    })
}

/// A replay runs with the seed in its own header, and a contradicting
/// `--seed` is refused rather than replayed to a different digest.
#[test]
fn a_replay_runs_with_the_seed_it_was_recorded_with() {
    let dir = Scratch::new("seed");
    let trace = dir.join("run.trace");
    let recorded = press_space_every_third_frame(headless("seeded", 30))
        .args([
            "--seed=7".to_string(),
            format!("--record={}", trace.display()),
        ])
        .unwrap()
        .run_with(seeded)
        .unwrap();
    assert_eq!(recorded.recorded.as_deref(), Some(trace.as_path()));

    let replayed = headless("seeded", 30)
        .args([format!("--replay={}", trace.display())])
        .unwrap()
        .run_with(seeded)
        .unwrap();
    assert_eq!(replayed.seed, 7);
    assert_eq!(replayed.digest, recorded.digest);

    let refused = headless("seeded", 30)
        .args([
            "--seed=0".to_string(),
            format!("--replay={}", trace.display()),
        ])
        .unwrap()
        .run_with(seeded)
        .unwrap_err();
    assert!(matches!(refused, AppError::Replay { .. }), "{refused}");
}

/// A headless replay describes the window the input was recorded in.
#[test]
fn a_headless_replay_rebuilds_the_recorded_window() {
    let dir = Scratch::new("window");
    let path = dir.join("hand.trace");
    renew_platform::fs::create_dir_all(path.parent().unwrap()).unwrap();
    renew_platform::fs::write(
        &path,
        b"renew-trace 3 sample=w ticks=4 timestep_ns=16666667 budget=1 seed=0 width=1920 \
          height=1080 scale=1.5\ne 2 resize 800 600\n",
    )
    .unwrap();
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("w", 4)
        .args([format!("--replay={}", path.display())])
        .unwrap()
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            seen.borrow_mut().push(format!(
                "{:?} {}",
                ctx.window.size(),
                ctx.window.scale_factor()
            ));
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(
        *log.borrow(),
        [
            "[1920, 1080] 1.5",
            "[1920, 1080] 1.5",
            "[800, 600] 1.5",
            "[800, 600] 1.5"
        ]
    );
}

/// A header may not make a replay run for an unbounded time.
#[test]
fn a_hostile_trace_length_is_refused_without_ticks() {
    let dir = Scratch::new("long");
    let path = dir.join("long.trace");
    renew_platform::fs::create_dir_all(path.parent().unwrap()).unwrap();
    renew_platform::fs::write(
        &path,
        b"renew-trace 3 sample=w ticks=1099511627776 timestep_ns=16666667 budget=1\n",
    )
    .unwrap();
    let refused = App::new("w")
        .mode(RunMode::Headless)
        .args([format!("--replay={}", path.display())])
        .unwrap()
        .run(())
        .unwrap_err();
    assert!(matches!(refused, AppError::Replay { .. }), "{refused}");
    // Told how much to play, it plays that much.
    let report = headless("w", 5)
        .args([format!("--replay={}", path.display())])
        .unwrap()
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 5);
}

/// A recording goes into a directory that does not exist yet, a run that
/// fails at tick 5 records through tick 5, and its replay fails the same
/// way.
#[test]
fn a_failed_run_is_recorded_through_the_failing_tick() {
    let dir = Scratch::new("fail");
    let trace = dir.join("not").join("yet").join("f.trace");
    let failed = press_space_every_third_frame(headless("fails", 30))
        .args([format!("--record={}", trace.display())])
        .unwrap()
        .run_with(|ctx| {
            let mut game = seeded(ctx)?;
            game.fail_at = Some(5);
            Ok(game)
        })
        .unwrap_err();
    assert!(failed.to_string().contains("boom"), "{failed}");
    let text = renew_platform::fs::read_to_string(&trace).unwrap();
    assert!(text.contains(" ticks=6 "), "{text}");
    assert!(!text.contains("unfinished"), "{text}");
    let replay = App::new("fails")
        .mode(RunMode::Headless)
        .args([format!("--replay={}", trace.display())])
        .unwrap()
        .run_with(|ctx| {
            let mut game = seeded(ctx)?;
            game.fail_at = Some(5);
            Ok(game)
        })
        .unwrap_err();
    assert!(replay.to_string().contains("boom"), "{replay}");
}

/// A panic in the game closes the recording from the crash hook.
#[test]
fn a_recording_survives_a_panic() {
    let dir = Scratch::new("panic");
    let trace = dir.join("p.trace");
    let path = trace.clone();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        press_space_every_third_frame(headless("panics", 30))
            .args([format!("--record={}", path.display())])
            .unwrap()
            .system(Stage::FixedUpdate, "explode", |ctx| {
                assert!(ctx.time.tick() != 7, "the game fell over");
                Ok(())
            })
            .run_with(seeded)
    }));
    assert!(outcome.is_err(), "the run panicked");
    let text = renew_platform::fs::read_to_string(&trace).unwrap();
    assert!(text.contains(" ticks=8 "), "{text}");
    assert!(text.contains("e 2 key space down"), "{text}");
    assert!(!text.contains("unfinished"), "{text}");
}

/// An empty or unwritable recording path is refused before the run.
#[test]
fn a_bad_record_path_is_refused_before_anything_runs() {
    let ran = Rc::new(RefCell::new(false));
    let flag = Rc::clone(&ran);
    let mut app = headless("bad-path", 3).system(Stage::Startup, "mark", move |_| {
        *flag.borrow_mut() = true;
        Ok(())
    });
    app.config_mut().record = Some(PathBuf::new());
    let error = app.run(()).unwrap_err();
    assert!(matches!(error, AppError::Config { .. }), "{error}");
    assert!(!*ran.borrow(), "nothing ran");
}

/// A capture size the framework cannot render is a configuration error,
/// not an assertion or an aborted allocation.
#[test]
fn an_oversized_capture_is_refused_by_name() {
    for size in ["100000x100000", "20000x20000", "16384x16384"] {
        let error = App::new("big")
            .args([
                "--shot".to_string(),
                "big.png".to_string(),
                "--size".to_string(),
                size.to_string(),
            ])
            .unwrap()
            .run(())
            .unwrap_err();
        assert!(matches!(error, AppError::Config { .. }), "{size}: {error}");
    }
}

/// One failing `Shutdown` system does not cancel the others.
#[test]
fn every_shutdown_system_runs_after_one_fails() {
    let ran = Rc::new(RefCell::new(false));
    let flag = Rc::clone(&ran);
    let error = headless("shutdown", 2)
        .system(Stage::Shutdown, "a", |_| Err(AppError::msg("a failed")))
        .system(Stage::Shutdown, "b", move |_| {
            *flag.borrow_mut() = true;
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(error.to_string().contains("a failed"), "{error}");
    assert!(*ran.borrow(), "the later shutdown system ran");
}

/// The catch-up limit is refused only where it would hurt: at zero, and
/// below the frame limiter's interval in a window. Slow tick rates run
/// with the default limit in every mode — the accumulator banks across
/// frames.
#[test]
fn the_catch_up_limit_refuses_only_what_cannot_work() {
    let error = headless("limit", 1)
        .catch_up_limit_ms(0)
        .run(())
        .unwrap_err();
    assert!(matches!(error, AppError::Config { .. }), "{error}");
    // Refused before any window could open.
    let error = App::new("limit")
        .frame_limit(Some(60))
        .catch_up_limit_ms(10)
        .run(())
        .unwrap_err();
    assert!(matches!(error, AppError::Config { .. }), "{error}");
    for hz in [1, 2, 3] {
        let report = headless("slow", 3).tick_rate(hz).run(()).unwrap();
        assert_eq!(report.ticks, 3, "{hz} Hz");
    }
    assert!(headless("limit", 1).catch_up_limit_ms(1).run(()).is_ok());
}

/// A bounded run a pause held short of its ticks is a failure.
#[test]
fn a_bounded_run_paused_short_of_its_ticks_fails() {
    let error = headless("paused", 10)
        .system(Stage::FixedUpdate, "pause", |ctx| {
            if ctx.time.tick() == 3 {
                ctx.time.set_paused(true);
            }
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(
        matches!(
            error,
            AppError::Incomplete {
                ticks: 4,
                wanted: 10
            }
        ),
        "{error}"
    );
}

/// The command line overrides what a plugin's `build` set.
#[test]
fn the_command_line_has_the_last_word_over_plugins() {
    struct Opinionated;
    impl Plugin for Opinionated {
        fn build(&self, app: &mut App) {
            app.config_mut().tick_rate = 30;
            app.config_mut().seed = 99;
        }
    }
    let rate = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&rate);
    let report = headless("flags", 2)
        .args(["--tick-rate=120".to_string(), "--seed=5".to_string()])
        .unwrap()
        .plugin(Opinionated)
        .system(Stage::Startup, "rate", move |ctx| {
            *seen.borrow_mut() = ctx.time.tick_rate();
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.seed, 5);
    assert_eq!(*rate.borrow(), 120);
}

/// Two runs in one process, each recording, on two threads: run B panics
/// at tick 50 while run A is inside its tick 2, entered after B's last
/// tick began. Each recording is closed with its own run's length — B's
/// through the tick that panicked, so it replays — and A's run is
/// untouched by B's crash.
#[test]
fn two_recording_runs_in_one_process_close_their_own_recordings() {
    let dir = Scratch::new("two-runs");
    let (a_trace, b_trace) = (dir.join("a.trace"), dir.join("b.trace"));
    let (b_at_50, b_reached_50) = mpsc::channel::<()>();
    let (a_in_2, a_reached_2) = mpsc::channel::<()>();
    let (b_over, b_finished) = mpsc::channel::<()>();
    let wait = Duration::from_secs(30);
    let stuck = |what: &str| AppError::msg(format!("{what} never happened"));

    let a_path = a_trace.clone();
    let a = renew_platform::thread::spawn_named("run-a", move || {
        press_space_every_third_frame(headless("run-a", 5))
            .args([format!("--record={}", a_path.display())])
            .unwrap()
            .system(Stage::FixedUpdate, "interleave", move |ctx| {
                match ctx.time.tick() {
                    // A's tick 2 begins only once B is inside its tick 50.
                    1 => b_reached_50
                        .recv_timeout(wait)
                        .map_err(|_| stuck("run B reaching tick 50"))?,
                    2 => {
                        let _ = a_in_2.send(());
                        b_finished
                            .recv_timeout(wait)
                            .map_err(|_| stuck("run B finishing"))?;
                    }
                    _ => {}
                }
                Ok(())
            })
            .run_with(seeded)
            .map(|report| report.ticks)
    })
    .unwrap();
    let b_path = b_trace.clone();
    let b = renew_platform::thread::spawn_named("run-b", move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            press_space_every_third_frame(headless("run-b", 60))
                .args([format!("--record={}", b_path.display())])
                .unwrap()
                .system(Stage::FixedUpdate, "explode", move |ctx| {
                    if ctx.time.tick() == 50 {
                        let _ = b_at_50.send(());
                        let _ = a_reached_2.recv_timeout(wait);
                        assert!(ctx.time.tick() != 50, "run B fell over");
                    }
                    Ok(())
                })
                .run_with(seeded)
        }));
        let _ = b_over.send(());
        outcome.is_err()
    })
    .unwrap();
    assert!(b.join().unwrap(), "run B panicked");
    assert_eq!(a.join().unwrap().unwrap(), 5);

    let b_text = renew_platform::fs::read_to_string(&b_trace).unwrap();
    assert!(b_text.contains(" ticks=51 "), "{b_text}");
    assert!(b_text.contains("e 50 key space down"), "{b_text}");
    assert!(!b_text.contains("unfinished"), "{b_text}");
    let a_text = renew_platform::fs::read_to_string(&a_trace).unwrap();
    assert!(a_text.contains(" ticks=5 "), "{a_text}");
    // B's recording replays to the tick that crashed.
    let replay = App::new("run-b")
        .mode(RunMode::Headless)
        .args([format!("--replay={}", b_trace.display())])
        .unwrap()
        .run_with(seeded)
        .unwrap();
    assert_eq!(replay.ticks, 51);
}

/// The action layer from `renew-input`, with South bound to one action;
/// the action's id is returned.
fn jump_layer() -> (renew_app::actions::Input, renew_app::actions::ActionId) {
    use renew_app::actions::{ActionKind, Bind, Input as ActionLayer};
    let mut layer = ActionLayer::new();
    let map = layer.add_map("play", 0);
    let jump = layer.add_action(map, "jump", ActionKind::Button);
    layer.bind(jump, Bind::pad(GamepadButton::South));
    (layer, jump)
}

/// With `controllers_when_unfocused`, losing focus leaves a held button
/// held and a held stick where it is, in `ctx.input` and in the action
/// layer alike, and a controller used while unfocused is heard by both.
#[test]
fn controllers_heard_while_unfocused_agree_in_both_layers() {
    use renew_app::actions::{Input as ActionLayer, PlayerId};
    use renew_app::plugins::ActionsPlugin;

    let (layer, jump) = jump_layer();
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("pad-background", 4)
        .controllers_when_unfocused(true)
        .plugin(ActionsPlugin)
        .resource(layer)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => {
                    ctx.input.inject_gamepad(connect());
                    ctx.input.inject_gamepad(GamepadEvent::Axis {
                        pad: PAD,
                        axis: GamepadAxis::LeftStickX,
                        value: 0.8,
                    });
                }
                2 => ctx.input.inject(WindowEvent::Focused(false)),
                3 => ctx.input.inject_gamepad(south(true)),
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            let layer = ctx.resources.require::<ActionLayer>()?;
            seen.borrow_mut().push(format!(
                "tick {}: south={} layer={} stick_x={}",
                ctx.time.tick(),
                ctx.input.pad_down(PAD, GamepadButton::South),
                layer.held(PlayerId(0), jump),
                ctx.input.pad_axis(PAD, GamepadAxis::LeftStickX),
            ));
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(
        *log.borrow(),
        [
            "tick 0: south=false layer=false stick_x=0.8",
            "tick 1: south=false layer=false stick_x=0.8",
            "tick 2: south=true layer=true stick_x=0.8",
            "tick 3: south=true layer=true stick_x=0.8",
        ]
    );
}

/// Focus returning and a South press in the same tick window: the action
/// layer hears them in the order they happened, as `ctx.input` does, so
/// the press is a press — not a button found held when focus came back.
#[test]
fn a_press_as_focus_returns_reaches_the_action_layer() {
    use renew_app::actions::{Input as ActionLayer, PlayerId};
    use renew_app::plugins::ActionsPlugin;

    let (layer, jump) = jump_layer();
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("pad-refocus", 4)
        .plugin(ActionsPlugin)
        .resource(layer)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => {
                    ctx.input.inject_gamepad(connect());
                    ctx.input.inject(WindowEvent::Focused(false));
                }
                3 => {
                    ctx.input.inject(WindowEvent::Focused(true));
                    ctx.input.inject_gamepad(south(true));
                }
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            let layer = ctx.resources.require::<ActionLayer>()?;
            seen.borrow_mut().push(format!(
                "tick {}: input={}/{} layer={}/{}",
                ctx.time.tick(),
                ctx.input.pad_down(PAD, GamepadButton::South),
                ctx.input.pad_pressed(PAD, GamepadButton::South),
                layer.held(PlayerId(0), jump),
                layer.pressed(PlayerId(0), jump),
            ));
            Ok(())
        })
        .run(())
        .unwrap();
    // Held and pressed, in both: the press came after focus returned.
    assert_eq!(
        *log.borrow(),
        [
            "tick 0: input=false/false layer=false/false",
            "tick 1: input=false/false layer=false/false",
            "tick 2: input=true/true layer=true/true",
            "tick 3: input=true/false layer=true/false",
        ]
    );
}

/// Recording and replaying at once is refused before anything runs, and
/// the trace that would have been played is left as it was.
#[test]
fn recording_a_replay_is_refused_and_the_trace_survives() {
    let dir = Scratch::new("record-replay");
    let trace = dir.join("t.trace");
    press_space_every_third_frame(headless("both", 12))
        .args([format!("--record={}", trace.display())])
        .unwrap()
        .run_with(seeded)
        .unwrap();
    let before = renew_platform::fs::read_to_string(&trace).unwrap();
    let mut app = headless("both", 12)
        .args([format!("--replay={}", trace.display())])
        .unwrap();
    app.config_mut().record = Some(trace.clone());
    let error = app.run_with(seeded).unwrap_err();
    assert!(matches!(error, AppError::Config { .. }), "{error}");
    assert_eq!(renew_platform::fs::read_to_string(&trace).unwrap(), before);
}

/// A game that folds the window it sees and every pointer delta into its
/// digest.
struct WindowWatcher {
    sum: u64,
}

impl Game for WindowWatcher {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "test digest of small whole numbers"
    )]
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let [w, h] = ctx.window.size();
        let [dx, _] = ctx.input.pointer_delta();
        self.sum = self
            .sum
            .wrapping_mul(31)
            .wrapping_add(u64::from(w) * 3 + u64::from(h))
            .wrapping_add(if dx.is_finite() { dx as u64 } else { 999_999 });
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        self.sum
    }
}

/// Input injected into a headless recording run — a resize, a pointer
/// motion that is not a number next to one that is — drives the live
/// run exactly as its replay drives the replay: the same digest.
#[test]
fn an_injected_resize_and_a_malformed_event_replay_to_the_same_digest() {
    let dir = Scratch::new("inject-replay");
    let trace = dir.join("w.trace");
    let script = |app: App| {
        app.system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                3 => ctx.input.inject(WindowEvent::Resized {
                    width: 800,
                    height: 600,
                }),
                5 => {
                    ctx.input.inject(WindowEvent::PointerMotion {
                        dx: f64::NAN,
                        dy: 0.0,
                    });
                    ctx.input
                        .inject(WindowEvent::PointerMotion { dx: 4.0, dy: 0.0 });
                }
                _ => {}
            }
            Ok(())
        })
    };
    let live = script(headless("watcher", 10))
        .args([format!("--record={}", trace.display())])
        .unwrap()
        .run(WindowWatcher { sum: 0 })
        .unwrap();
    let text = renew_platform::fs::read_to_string(&trace).unwrap();
    assert!(!text.contains("skipped"), "{text}");
    let replayed = headless("watcher", 10)
        .args([format!("--replay={}", trace.display())])
        .unwrap()
        .run(WindowWatcher { sum: 0 })
        .unwrap();
    assert_eq!(live.digest, replayed.digest);
}

/// With the world plugin at 120 Hz, the world's timestep is already the
/// run's when start-up systems and the game's constructor build on it.
#[cfg(feature = "world")]
#[test]
fn the_world_timestep_is_the_runs_from_start_up() {
    use renew_app::plugins::WorldPlugin;
    use renew_world::World;

    struct Nothing;
    impl Game for Nothing {}

    let seen = Rc::new(RefCell::new(Vec::new()));
    let (at_startup, at_construct, at_tick) =
        (Rc::clone(&seen), Rc::clone(&seen), Rc::clone(&seen));
    headless("world-dt", 2)
        .tick_rate(120)
        .plugin(WorldPlugin)
        .system(Stage::Startup, "read", move |ctx| {
            at_startup
                .borrow_mut()
                .push(ctx.resources.require::<World>()?.delta());
            Ok(())
        })
        .system(Stage::FixedUpdate, "read", move |ctx| {
            at_tick
                .borrow_mut()
                .push(ctx.resources.require::<World>()?.delta());
            Ok(())
        })
        .run_with(move |ctx| {
            at_construct
                .borrow_mut()
                .push(ctx.resources.require::<World>()?.delta());
            Ok(Nothing)
        })
        .unwrap();
    let step = renew_fixed::Fixed::from_ratio(1, 120);
    assert_eq!(*seen.borrow(), [step, step, step, step]);
}

/// A controller press that arrives just as the game pauses is the pause
/// menu's, exactly as a key press at the same moment is: both reach the
/// simulation together, on the first tick after the pause.
#[test]
fn a_controller_press_as_the_game_pauses_waits_like_a_key() {
    let log: Log = Rc::default();
    let seen = Rc::clone(&log);
    headless("pad-pausing", 5)
        .system(Stage::First, "script", |ctx| {
            match ctx.time.frame() {
                1 => ctx.input.inject_gamepad(connect()),
                3 => {
                    ctx.time.set_paused(true);
                    ctx.input.inject(key(KeyCode::Enter, true));
                    ctx.input.inject_gamepad(south(true));
                }
                6 => ctx.time.set_paused(false),
                _ => {}
            }
            Ok(())
        })
        .system(Stage::FixedUpdate, "watch", move |ctx| {
            let input = &ctx.input;
            if input.key_pressed(KeyCode::Enter) || input.pad_pressed(PAD, GamepadButton::South) {
                seen.borrow_mut().push(format!(
                    "tick {}: enter={} south={}",
                    ctx.time.tick(),
                    input.key_pressed(KeyCode::Enter),
                    input.pad_pressed(PAD, GamepadButton::South),
                ));
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(*log.borrow(), ["tick 3: enter=true south=true"]);
}
