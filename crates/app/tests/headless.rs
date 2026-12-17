//! The framework driven end to end, headless: what runs when, how
//! plugins compose, and that a run is reproducible.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use renew_app::{
    App, AppError, Context, Event, Game, KeyCode, Plugin, PluginId, RunMode, Stage, WindowEvent,
};

type Log = Rc<RefCell<Vec<String>>>;

fn headless(name: &'static str, ticks: u64) -> App {
    App::new(name).mode(RunMode::Headless).ticks(Some(ticks))
}

/// A game that writes down every hook it is given.
struct Recording {
    log: Log,
}

impl Game for Recording {
    fn init(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
        self.log.borrow_mut().push("game init".into());
        Ok(())
    }
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        assert!(ctx.time.in_fixed_update());
        self.log
            .borrow_mut()
            .push(format!("game tick {}", ctx.time.tick()));
        Ok(())
    }
    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> {
        assert!((dt - ctx.time.fixed_dt()).abs() < 1e-9);
        self.log.borrow_mut().push("game update".into());
        Ok(())
    }
    fn render(&mut self, _ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        self.log.borrow_mut().push("game render".into());
        Ok(())
    }
    fn event(&mut self, _ctx: &mut Context, event: &Event) {
        if *event == Event::Quit {
            self.log.borrow_mut().push("game quit event".into());
        }
    }
    fn shutdown(&mut self, _ctx: &mut Context) {
        self.log.borrow_mut().push("game shutdown".into());
    }
}

#[test]
fn a_frame_runs_its_stages_in_order_around_the_games_hooks() {
    let log: Log = Rc::default();
    let mut app = headless("order", 1);
    for stage in Stage::ALL {
        let seen = Rc::clone(&log);
        app.add_system(stage, "after", move |_| {
            seen.borrow_mut().push(format!("{stage:?}"));
            Ok(())
        });
    }
    let seen = Rc::clone(&log);
    app.add_system_at(Stage::FixedUpdate, -1, "before", move |_| {
        seen.borrow_mut().push("before the game's tick".into());
        Ok(())
    });
    let report = app
        .run(Recording {
            log: Rc::clone(&log),
        })
        .unwrap();
    assert_eq!(
        (report.ticks, report.frames, report.frames_drawn),
        (1, 1, 0)
    );
    assert_eq!(
        *log.borrow(),
        [
            "Startup",
            "game init",
            "First",
            "PreUpdate",
            "FixedPreUpdate",
            "before the game's tick",
            "game tick 0",
            "FixedUpdate",
            "FixedPostUpdate",
            "game update",
            "Update",
            "PostUpdate",
            // Headless: no render stages at all.
            "Last",
            "game quit event",
            "game shutdown",
            "Shutdown",
        ]
    );
}

struct Base;
struct Middle;
struct Top;

impl Plugin for Base {
    fn build(&self, app: &mut App) {
        app.insert_resource(vec!["base"]);
        app.add_system(Stage::Startup, "base", |_| Ok(()));
    }
}

impl Plugin for Middle {
    fn dependencies(&self) -> Vec<PluginId> {
        vec![PluginId::of::<Base>()]
    }
    fn build(&self, app: &mut App) {
        app.add_system(Stage::Startup, "middle", |ctx| {
            ctx.resources
                .require_mut::<Vec<&'static str>>()?
                .push("middle");
            Ok(())
        });
    }
}

impl Plugin for Top {
    fn dependencies(&self) -> Vec<PluginId> {
        vec![PluginId::of::<Middle>(), PluginId::of::<Base>()]
    }
    fn build(&self, app: &mut App) {
        app.add_system(Stage::Startup, "top", |_| Ok(()));
    }
}

#[test]
fn plugins_build_dependencies_first_whatever_order_they_were_added_in() {
    let mut app = headless("plugins", 1)
        .plugin(Top)
        .plugin(Middle)
        .plugin(Base);
    assert!(app.has_plugin::<Middle>());
    assert_eq!(
        app.system_order(Stage::Startup).unwrap(),
        ["base", "middle", "top"]
    );
    app.run(()).unwrap();
}

struct Chicken;
struct Egg;

impl Plugin for Chicken {
    fn dependencies(&self) -> Vec<PluginId> {
        vec![PluginId::of::<Egg>()]
    }
    fn build(&self, _: &mut App) {}
}

impl Plugin for Egg {
    fn dependencies(&self) -> Vec<PluginId> {
        vec![PluginId::of::<Chicken>()]
    }
    fn build(&self, _: &mut App) {}
}

#[test]
fn a_missing_dependency_a_duplicate_and_a_cycle_are_refused_by_name() {
    let missing = headless("missing", 1).plugin(Top).plugin(Middle).run(());
    match missing {
        Err(AppError::Plugin { message, .. }) => assert!(message.contains("Base"), "{message}"),
        other => panic!("expected a plugin error, got {other:?}"),
    }

    let twice = headless("twice", 1).plugin(Base).plugin(Base).run(());
    assert!(matches!(twice, Err(AppError::Plugin { .. })), "{twice:?}");

    let cycle = headless("cycle", 1).plugin(Chicken).plugin(Egg).run(());
    match cycle {
        Err(AppError::Plugin { message, .. }) => assert!(message.contains("cycle"), "{message}"),
        other => panic!("expected a plugin error, got {other:?}"),
    }
}

/// A walker steered by keys: its position is the whole state.
struct Walker {
    x: i64,
    jumps: u64,
}

impl Game for Walker {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        if ctx.input.key_down(KeyCode::ArrowRight) {
            self.x += 3;
        }
        if ctx.input.key_down(KeyCode::ArrowLeft) {
            self.x -= 2;
        }
        if ctx.input.key_pressed(KeyCode::Space) {
            self.jumps += 1;
        }
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        walker_digest(self.x, self.jumps)
    }
}

fn walker_digest(x: i64, jumps: u64) -> u64 {
    x.cast_unsigned() ^ (jumps << 48)
}

fn key(code: KeyCode, pressed: bool) -> WindowEvent {
    WindowEvent::Key {
        code,
        pressed,
        repeat: false,
    }
}

fn scratch(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

#[test]
fn a_replayed_trace_drives_the_simulation_and_reproduces_its_digest() {
    // Right held from tick 10 to tick 40, two taps of space inside one
    // tick boundary, left for the rest.
    let mut recorder = renew_replay::Recorder::default();
    recorder.event(10, key(KeyCode::ArrowRight, true));
    recorder.event(20, key(KeyCode::Space, true));
    recorder.event(20, key(KeyCode::Space, false));
    recorder.event(21, key(KeyCode::Space, true));
    recorder.event(21, key(KeyCode::Space, false));
    recorder.event(40, key(KeyCode::ArrowRight, false));
    recorder.event(40, key(KeyCode::ArrowLeft, true));
    recorder.event(60, WindowEvent::Focused(false));
    let dt = renew_app::timestep_nanos(120);
    let header = renew_trace::TraceHeader::new("walker", 100, dt, 1).unwrap();
    let text = renew_trace::write(&recorder.finish(header).unwrap());
    let path = scratch("walker.trace");
    renew_platform::fs::write(&path, text.as_bytes()).unwrap();

    let run = |extra: &[&str]| {
        let mut args = vec![
            "--headless".to_string(),
            "--tick-rate=120".to_string(),
            format!("--replay={}", path.display()),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_string()));
        App::new("walker")
            .args(args)
            .unwrap()
            .run(Walker { x: 0, jumps: 0 })
    };
    let first = run(&[]).unwrap();
    // No `--ticks`: a bounded replay lasts as long as its recording.
    assert_eq!(first.ticks, 100);
    // 30 ticks right at +3, 20 ticks left at -2 until focus loss lets go.
    let expected = walker_digest(90 - 40, 2);
    assert_eq!(first.digest, expected);
    assert_eq!(run(&[]).unwrap().digest, first.digest);
    assert_eq!(first.line(), run(&[]).unwrap().line());

    // The wrong tick rate is refused rather than replayed wrongly.
    let wrong = App::new("walker")
        .args([
            "--headless".to_string(),
            format!("--replay={}", path.display()),
        ])
        .unwrap()
        .run(Walker { x: 0, jumps: 0 });
    assert!(matches!(wrong, Err(AppError::Replay { .. })), "{wrong:?}");
}

#[test]
fn recording_writes_a_trace_that_replays_to_the_same_digest() {
    // A run with no input at all: its recording is an empty, valid trace
    // of the right length. (Scripted input, when there is some, is
    // recorded like live input.)
    let path = scratch("empty.trace");
    let recorded = App::new("rec")
        .args([
            "--headless".to_string(),
            "--ticks=50".to_string(),
            format!("--record={}", path.display()),
        ])
        .unwrap()
        .run(Walker { x: 0, jumps: 0 })
        .unwrap();
    assert_eq!(recorded.recorded.as_deref(), Some(path.as_path()));
    let replayed = App::new("rec")
        .args([
            "--headless".to_string(),
            format!("--replay={}", path.display()),
        ])
        .unwrap()
        .run(Walker { x: 0, jumps: 0 })
        .unwrap();
    assert_eq!(replayed.ticks, 50);
    assert_eq!(replayed.digest, recorded.digest);
}

#[test]
fn an_error_from_a_hook_ends_the_run_and_says_where() {
    struct Failing;
    impl Game for Failing {
        fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
            if ctx.time.tick() == 3 {
                return Err(AppError::msg("the floor fell in"));
            }
            Ok(())
        }
    }
    let error = headless("failing", 10).run(Failing).unwrap_err();
    match &error {
        AppError::In { stage, system, .. } => {
            assert_eq!((*stage, *system), (Stage::FixedUpdate, "game"));
        }
        other => panic!("expected a located error, got {other:?}"),
    }
    assert!(error.to_string().contains("the floor fell in"), "{error}");

    // A hook that cannot return an error reports through the context.
    let mut app = headless("reported", 10);
    app.add_event_handler("never", |_, _| {});
    app.add_system(Stage::PostUpdate, "watchdog", |ctx| {
        if ctx.time.frame() == 2 {
            ctx.fail(AppError::msg("gave up"));
        }
        Ok(())
    });
    let error = app.run(()).unwrap_err();
    assert!(error.to_string().contains("gave up"), "{error}");
}

#[test]
fn quit_pause_and_frame_advance_behave_in_a_synthetic_run() {
    // Quit: the frame finishes, the run ends, short of its bound.
    let report = headless("quit", 100)
        .system(Stage::Update, "quit at five", |ctx| {
            if ctx.time.tick() == 5 {
                ctx.quit();
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 5);

    // Pause: frames continue, ticks do not; a frame-advance runs one.
    let ticks_at: Log = Rc::default();
    let seen = Rc::clone(&ticks_at);
    let report = headless("pause", 4)
        .system(Stage::Update, "pause control", move |ctx| {
            let frame = ctx.time.frame();
            if frame == 2 {
                ctx.time.set_paused(true);
            }
            if frame == 5 {
                ctx.time.step_once();
            }
            if frame == 8 {
                ctx.time.set_paused(false);
            }
            seen.borrow_mut()
                .push(format!("{frame}:{}", ctx.time.tick()));
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 4);
    assert_eq!(
        *ticks_at.borrow(),
        [
            "1:1", "2:2", "3:2", "4:2", "5:2", "6:3", "7:3", "8:3", "9:4"
        ]
    );

    // A run that pauses and never resumes still ends — as a failure,
    // since it never reached the ticks it was asked for.
    let stuck = headless("stuck", 10)
        .system(Stage::Startup, "pause", |ctx| {
            ctx.time.set_paused(true);
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(
        matches!(
            stuck,
            AppError::Incomplete {
                ticks: 0,
                wanted: 10
            }
        ),
        "{stuck}"
    );
}

#[test]
fn the_context_scopes_a_resource_and_hands_application_flags_through() {
    struct Service(u32);
    let report = App::new("scope")
        .args(
            [
                "--headless",
                "--ticks",
                "3",
                "--level",
                "7",
                "--fast",
                "--name=x",
            ]
            .map(str::to_string),
        )
        .unwrap()
        .resource(Service(0))
        .system(Stage::FixedUpdate, "use the service", |ctx| {
            assert_eq!(ctx.arg_value("--level"), Some("7"));
            assert_eq!(ctx.arg_value("--name"), Some("x"));
            assert!(ctx.arg_flag("--fast") && !ctx.arg_flag("--slow"));
            let tick = ctx.time.tick();
            let total = ctx.scope(|ctx, service: &mut Service| {
                assert!(!ctx.resources.contains::<Service>());
                service.0 += 1;
                u64::from(service.0)
            });
            assert_eq!(total, Some(tick + 1));
            assert!(ctx.resources.contains::<Service>());
            assert!(ctx.scope(|_, _: &mut String| ()).is_none());
            assert!(ctx.audio.is_null() && ctx.is_headless());
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 3);
    assert_eq!(report.mode, RunMode::Headless);
}

/// A scripted session with a pause in the middle: keys go down and up
/// while the simulation stands still.
fn paused_session(extra: &[String]) -> Result<renew_app::RunReport, AppError> {
    let mut args = vec!["--headless".to_string(), "--tick-rate=120".to_string()];
    args.extend(extra.iter().cloned());
    App::new("paused")
        .args(args)?
        .system(Stage::Update, "script", |ctx| {
            // In a replay the script is silent: the trace is the input.
            let live = !ctx.arg_flag("--silent");
            match ctx.time.frame() {
                2 if live => ctx.input.inject(key(KeyCode::ArrowRight, true)),
                5 => ctx.time.set_paused(true),
                // While paused: right let go, a tap of space, left held.
                7 if live => ctx.input.inject(key(KeyCode::ArrowRight, false)),
                8 if live => ctx.input.inject(key(KeyCode::Space, true)),
                9 if live => ctx.input.inject(key(KeyCode::Space, false)),
                10 if live => ctx.input.inject(key(KeyCode::ArrowLeft, true)),
                12 => ctx.time.set_paused(false),
                _ => {}
            }
            Ok(())
        })
        .run(Walker { x: 0, jumps: 0 })
}

#[test]
fn a_session_with_a_pause_in_it_replays_to_the_state_it_ended_in() {
    let path = scratch("paused.trace");
    let recorded = paused_session(&[
        "--ticks=20".to_string(),
        format!("--record={}", path.display()),
    ])
    .unwrap();
    // Ticks 0..=4 ran before the pause, ticks 5.. after it. Right was
    // held for ticks 2, 3 and 4 (+3 each); after the pause left is held
    // (-2 a tick for 15 ticks), and the tap of space during the pause
    // left nothing behind.
    assert_eq!(recorded.ticks, 20);
    assert_eq!(recorded.digest, walker_digest(9 - 30, 0));

    let text = renew_platform::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("space"),
        "the tap is not in the recording: {text}"
    );

    // The replay has no script and no pause of its own: the trace alone
    // carries the simulation to the same state.
    let replayed = paused_session(&[
        "--silent".to_string(),
        format!("--replay={}", path.display()),
    ])
    .unwrap();
    assert_eq!(replayed.ticks, 20);
    assert_eq!(replayed.digest, recorded.digest);
}
