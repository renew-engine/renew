//! The builder, the configuration checks, the context's helpers, the
//! error vocabulary and the schedule's registration points, each pinned
//! through the public interface.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use renew_app::{
    App, AppError, Context, ErrorContext, Event, Game, Level, PresentMode, Resources, RunMode,
    Stage, WindowEvent,
};

fn headless(ticks: u64) -> App {
    App::new("surface")
        .mode(RunMode::Headless)
        .ticks(Some(ticks))
}

fn refusal(app: App) -> String {
    let outcome = app.run(());
    assert!(
        matches!(outcome, Err(AppError::Config { .. })),
        "expected a configuration refusal, got {outcome:?}"
    );
    outcome.map_or_else(|error| error.to_string(), |_| String::new())
}

#[test]
fn every_builder_call_lands_in_the_configuration() {
    let app = App::new("builder")
        .title("A title")
        .size(800, 600)
        .min_size(320, 200)
        .resizable(false)
        .fullscreen(true)
        .icon(1, 1, vec![1, 2, 3, 4])
        .hold_cursor(true)
        .present_mode(PresentMode::LowLatency)
        .tick_rate(30)
        .catch_up_limit_ms(100)
        .max_steps_per_frame(Some(4))
        .frame_limit(Some(90))
        .unfocused_frame_limit(None)
        .pause_when_unfocused(true)
        .controllers_when_unfocused(true)
        .quit_on_close(false)
        .seed(77)
        .mode(RunMode::Headless)
        .ticks(Some(12))
        .frames(Some(5))
        .clear_color([0.1, 0.2, 0.3, 1.0])
        .validation(false)
        .log_file("some.log");
    let config = app.config();
    assert_eq!(config.name, "builder");
    assert_eq!(config.title, "A title");
    assert_eq!((config.width, config.height), (800, 600));
    assert_eq!((config.min_width, config.min_height), (320, 200));
    assert!(!config.resizable && config.fullscreen && config.hold_cursor);
    assert_eq!(config.icon, Some((1, 1, vec![1, 2, 3, 4])));
    assert_eq!(config.present_mode, PresentMode::LowLatency);
    assert_eq!(config.tick_rate, 30);
    assert_eq!(config.catch_up_limit_ms, 100);
    assert_eq!(config.max_steps_per_frame, Some(4));
    assert_eq!(config.frame_limit, Some(90));
    assert_eq!(config.unfocused_frame_limit, None);
    assert!(config.pause_when_unfocused && config.controllers_when_unfocused);
    assert!(!config.quit_on_close);
    assert_eq!(config.seed, 77);
    assert_eq!(config.mode, RunMode::Headless);
    assert_eq!((config.ticks, config.frames), (Some(12), Some(5)));
    assert_eq!(config.clear_color, [0.1, 0.2, 0.3, 1.0]);
    assert!(!config.validation);
    assert_eq!(config.log_file, Some(PathBuf::from("some.log")));
    assert!(format!("{app:?}").contains("builder"));
}

#[test]
fn a_shot_selects_capture_and_a_plugin_may_adjust_the_configuration() {
    let mut app = App::new("shot").shot("out/pic.png");
    assert_eq!(app.config().mode, RunMode::Capture);
    assert_eq!(app.config().shot, Some(PathBuf::from("out/pic.png")));
    app.config_mut().title = "adjusted".to_string();
    assert_eq!(app.config().title, "adjusted");
}

#[test]
fn a_configuration_that_cannot_run_is_refused_by_name() {
    assert!(refusal(headless(1).tick_rate(10_001)).contains("above 10 000"));
    assert!(refusal(headless(1).size(0, 10)).contains("no area"));
    assert!(refusal(headless(1).size(10, 0)).contains("no area"));
    let scale = App::new("scale")
        .args(["--headless", "--time-scale=0"].map(str::to_string))
        .unwrap();
    assert!(scale.config().time_scale.abs() < f32::EPSILON);
    let mut nan = headless(1);
    nan.config_mut().time_scale = f32::NAN;
    assert!(refusal(nan).contains("time scale"));
    let mut negative = headless(1);
    negative.config_mut().time_scale = -1.0;
    assert!(refusal(negative).contains("time scale"));
    assert!(refusal(headless(1).catch_up_limit_ms(0)).contains("catch-up limit is zero"));
    assert!(
        refusal(App::new("capture").mode(RunMode::Capture).ticks(Some(1)))
            .contains("somewhere to write")
    );
    let mut sequence = App::new("sequence").shot("x.png");
    sequence.config_mut().shot_every = Some(0);
    assert!(refusal(sequence).contains("interval above zero"));
}

#[test]
fn a_windowed_catch_up_limit_shorter_than_a_frame_is_refused() {
    let app = App::new("windowed")
        .catch_up_limit_ms(5)
        .frame_limit(Some(60));
    assert!(refusal(app).contains("shorter than a frame"));
}

#[test]
fn flags_say_whether_help_was_asked() {
    let app = App::new("help").args(["--help".to_string()]).unwrap();
    assert!(app.help_requested());
    assert!(!App::new("quiet").help_requested());
}

#[derive(Default)]
struct Probe {
    seen: Rc<RefCell<Vec<String>>>,
}

impl Game for Probe {
    fn init(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        self.seen.borrow_mut().push(format!("init:{}", ctx.name()));
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        7
    }
}

#[test]
fn registered_systems_handlers_and_digest_sources_take_part_in_the_run() {
    let order = Rc::new(RefCell::new(Vec::new()));
    let events = Rc::new(RefCell::new(Vec::new()));
    let (a, b, c) = (order.clone(), order.clone(), order.clone());
    let heard = events.clone();
    let mut app = headless(2);
    app.add_system_at(Stage::FixedUpdate, 5, "late", move |_| {
        b.borrow_mut().push("late");
        Ok(())
    })
    .add_system_at(Stage::FixedUpdate, -5, "early", move |_| {
        a.borrow_mut().push("early");
        Ok(())
    })
    .add_system(Stage::FixedUpdate, "middle", move |_| {
        c.borrow_mut().push("middle");
        Ok(())
    })
    .add_event_handler("listener", move |_, event| {
        heard.borrow_mut().push(format!("{event:?}"));
    })
    .add_digest("answer", |_| 42)
    .insert_resource(5_u8);
    assert!(app.has_resource::<u8>() && !app.has_resource::<u16>());
    assert_eq!(
        app.system_order(Stage::FixedUpdate).unwrap(),
        ["early", "middle", "late"]
    );
    let seen = Rc::new(RefCell::new(Vec::new()));
    let game = Probe { seen: seen.clone() };
    let report = app.run(game).unwrap();
    assert_eq!(
        order.borrow().as_slice(),
        ["early", "middle", "late"].repeat(2)
    );
    assert_eq!(seen.borrow().as_slice(), ["init:surface"]);
    assert!(
        events.borrow().iter().any(|event| event.contains("Quit")),
        "{:?}",
        events.borrow()
    );
    // The digest folds the game's with each registered source: it is
    // neither the game's alone nor the source's alone, and it is stable.
    assert_ne!(report.digest, 7);
    assert_ne!(report.digest, 42);
    let again = headless(2)
        .system(Stage::Last, "noop", |_| Ok(()))
        .resource(1_u8);
    let mut again = again;
    again.add_digest("answer", |_| 42);
    assert_eq!(again.run(Probe::default()).unwrap().digest, report.digest);
}

#[test]
fn a_failing_shutdown_system_does_not_stop_the_ones_after_it() {
    let ran = Rc::new(Cell::new(false));
    let flag = ran.clone();
    let error = headless(1)
        .system(Stage::Shutdown, "fails", |_| Err(AppError::msg("first")))
        .system(Stage::Shutdown, "also fails", |_| {
            Err(AppError::msg("second"))
        })
        .system(Stage::Shutdown, "still runs", move |_| {
            flag.set(true);
            Ok(())
        })
        .run(())
        .unwrap_err();
    assert!(ran.get());
    assert!(error.to_string().contains("first"), "{error}");
}

#[test]
fn an_error_in_an_early_system_is_wrapped_with_its_stage_and_name() {
    let error = headless(1).add_system_wrapper().run(()).unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("PreUpdate") && text.contains("negative"),
        "{text}"
    );
    assert!(std::error::Error::source(&error).is_some());
}

trait Wrapper {
    fn add_system_wrapper(self) -> Self;
}

impl Wrapper for App {
    fn add_system_wrapper(mut self) -> Self {
        self.add_system_at(Stage::PreUpdate, -1, "negative", |_| {
            Err(AppError::msg("refused"))
        });
        self
    }
}

#[test]
fn the_context_answers_for_the_run_and_its_arguments() {
    let hits = Rc::new(Cell::new(0_u32));
    let counted = hits.clone();
    let report = App::new("ctx")
        .args(
            [
                "--headless",
                "--ticks=4",
                "--seed=9",
                "--mode",
                "fast",
                "--x=1",
                "--flag",
            ]
            .map(str::to_string),
        )
        .unwrap()
        .system(Stage::FixedUpdate, "check", move |ctx| {
            counted.set(counted.get() + 1);
            assert_eq!(ctx.mode(), RunMode::Headless);
            assert_eq!(ctx.seed(), 9);
            assert_eq!(ctx.name(), "ctx");
            assert_eq!(ctx.args().len(), 4);
            assert_eq!(ctx.arg_value("--mode"), Some("fast"));
            assert_eq!(ctx.arg_value("--x"), Some("1"));
            assert_eq!(ctx.arg_value("--absent"), None);
            assert_eq!(ctx.arg_value("--flag"), None);
            assert!(ctx.arg_flag("--flag") && !ctx.arg_flag("--x"));
            ctx.info("an info line");
            ctx.warn("a warning");
            ctx.error("an error");
            ctx.log(Level::Info, format_args!("{}", 1));
            let time = &ctx.time;
            assert_eq!(time.tick_rate(), 60);
            assert_eq!(time.sim_nanos(), time.tick() * time.fixed_dt_nanos());
            assert!(!ctx.window.exists() && ctx.window.focused());
            if ctx.time.tick() == 1 {
                ctx.quit();
                assert!(ctx.quit_requested());
                ctx.cancel_quit();
                assert!(!ctx.quit_requested());
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(hits.get(), 4);
    assert_eq!(report.ticks, 4);
    assert_eq!(report.seed, 9);
}

#[test]
fn quit_ends_the_run_early_and_the_first_failure_of_a_frame_is_the_one_reported() {
    let report = headless(100)
        .system(Stage::FixedUpdate, "stop", |ctx| {
            if ctx.time.tick() == 2 {
                ctx.quit();
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 3);

    let error = headless(5)
        .system(Stage::Update, "fail twice", |ctx| {
            ctx.fail(AppError::msg("first failure"));
            ctx.fail(AppError::msg("second failure"));
            Ok(())
        })
        .run(())
        .unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("first failure") && !text.contains("second"),
        "{text}"
    );
}

#[test]
fn the_default_hooks_do_nothing_and_a_digest_defaults_to_zero() {
    struct Bare;
    impl Game for Bare {}
    let report = headless(3).run(Bare).unwrap();
    assert_eq!((report.ticks, report.digest), (3, 0));
    let mut app = headless(1);
    let ctx_probe = Rc::new(Cell::new(false));
    let seen = ctx_probe.clone();
    app.add_event_handler("once", move |ctx, event| {
        if matches!(event, Event::Window(WindowEvent::CloseRequested)) {
            seen.set(true);
        }
        let mut bare = Bare;
        bare.event(ctx, event);
    });
    app.run(Bare).unwrap();
}

#[test]
fn the_time_a_game_sees_is_the_simulations() {
    let report = headless(60)
        .system(Stage::Update, "time", |ctx| {
            let time = &mut ctx.time;
            assert!((time.delta() - time.fixed_dt()).abs() < 1e-6);
            assert!(time.frame() >= 1 && !time.paused());
            assert_eq!(time.dropped_ticks(), 0);
            assert!(time.elapsed() >= 0.0 && time.real_elapsed() >= 0.0);
            assert!(time.alpha().abs() < f32::EPSILON);
            time.set_time_scale(2.0);
            assert!((time.time_scale() - 2.0).abs() < f32::EPSILON);
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.sim_nanos, 60 * 16_666_667);
}

#[test]
fn errors_say_what_went_wrong_in_words() {
    let cases: Vec<(AppError, &str)> = vec![
        (
            AppError::Args {
                message: "bad".into(),
            },
            "command line: bad",
        ),
        (
            AppError::Config {
                message: "bad".into(),
            },
            "configuration: bad",
        ),
        (
            AppError::Plugin {
                plugin: "p",
                message: "bad".into(),
            },
            "plugin `p`: bad",
        ),
        (
            AppError::Unsupported { what: "gpu" },
            "not available in this build: gpu",
        ),
        (
            AppError::Window {
                message: "bad".into(),
            },
            "window: bad",
        ),
        (
            AppError::Device {
                context: "bringing up",
                message: "lost".into(),
            },
            "bringing up: lost",
        ),
        (
            AppError::Io {
                path: PathBuf::from("a.txt"),
                message: "denied".into(),
            },
            "a.txt: denied",
        ),
        (
            AppError::Replay {
                message: "bad".into(),
            },
            "input trace: bad",
        ),
        (
            AppError::Incomplete {
                ticks: 3,
                wanted: 9,
            },
            "the run stopped at tick 3 of 9: the simulation stayed paused",
        ),
        (
            AppError::MissingResource { type_name: "Foo" },
            "resource `Foo` was never inserted",
        ),
        (AppError::msg("plain"), "plain"),
        (AppError::game("loading", "no file"), "loading: no file"),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
        assert!(std::error::Error::source(&error).is_none());
    }
    assert_eq!(
        AppError::Args {
            message: String::new()
        }
        .exit_code(),
        2
    );
    assert_eq!(AppError::msg("x").exit_code(), 1);
    let wrapped = AppError::In {
        stage: Stage::Update,
        system: "mover",
        source: Box::new(AppError::msg("stuck")),
    };
    assert_eq!(wrapped.to_string(), "in Update / mover: stuck");
    assert_eq!(
        std::error::Error::source(&wrapped).unwrap().to_string(),
        "stuck"
    );
}

#[test]
fn context_turns_any_failure_or_absence_into_a_sentence() {
    let parsed = "x".parse::<u32>().context("reading the level");
    assert!(
        parsed
            .unwrap_err()
            .to_string()
            .starts_with("reading the level: ")
    );
    assert_eq!("5".parse::<u32>().context("reading").unwrap(), 5);
    let missing: Option<u8> = None;
    assert_eq!(
        missing.context("finding the door").unwrap_err().to_string(),
        "finding the door: nothing was there"
    );
    assert_eq!(Some(3).context("finding").unwrap(), 3);
}

#[test]
fn resources_hold_one_value_per_type_and_lend_several_at_once() {
    let mut resources = Resources::new();
    assert!(resources.is_empty());
    assert!(resources.insert(1_u8).is_none());
    assert_eq!(resources.insert(2_u8), Some(1));
    resources.insert(10_u16);
    resources.insert(String::from("s"));
    assert_eq!(resources.len(), 3);
    assert_eq!(resources.get::<u8>(), Some(&2));
    *resources.get_mut::<u16>().unwrap() += 1;
    {
        let (a, b) = resources.get2_mut::<u8, u16>().unwrap();
        *a += 1;
        *b += 1;
    }
    assert!(resources.get2_mut::<u8, u8>().is_none());
    assert!(resources.get2_mut::<u8, i64>().is_none());
    {
        let (a, b, c) = resources.get3_mut::<u8, u16, String>().unwrap();
        *a += 1;
        *b += 1;
        c.push('!');
    }
    assert!(resources.get3_mut::<u8, u16, u8>().is_none());
    assert!(resources.get3_mut::<u8, u16, i64>().is_none());
    assert_eq!(
        (resources.get::<u8>(), resources.get::<u16>()),
        (Some(&4), Some(&13))
    );
    assert_eq!(resources.get::<String>().map(String::as_str), Some("s!"));
    assert_eq!(*resources.require::<u8>().unwrap(), 4);
    *resources.require_mut::<u8>().unwrap() = 9;
    assert!(
        resources
            .require::<i64>()
            .unwrap_err()
            .to_string()
            .contains("i64")
    );
    assert!(resources.require_mut::<i64>().is_err());
    assert_eq!(resources.remove::<u8>(), Some(9));
    assert!(!resources.contains::<u8>());
    assert!(resources.init_with(|| 3_i64));
    assert!(!resources.init_with(|| 4_i64));
    assert_eq!(resources.get::<i64>(), Some(&3));
    assert!(format!("{resources:?}").contains("Resources"));
}

#[test]
fn command_line_flags_for_vsync_mute_and_a_missing_or_bad_value() {
    let app = App::new("flags")
        .args(["--no-vsync", "--mute", "--time-scale=0.5"].map(str::to_string))
        .unwrap();
    assert_eq!(app.config().present_mode, PresentMode::NoVsync);
    assert!(app.config().mute);
    assert!((app.config().time_scale - 0.5).abs() < f32::EPSILON);
    for line in [
        vec!["--ticks"],
        vec!["--ticks", "--headless"],
        vec!["--time-scale=fast"],
        vec!["--time-scale=-1"],
    ] {
        let error = App::new("flags")
            .args(line.iter().map(ToString::to_string))
            .unwrap_err();
        assert!(matches!(error, AppError::Args { .. }), "{line:?}: {error}");
    }
}

struct Broken;

impl renew_app::Plugin for Broken {
    fn build(&self, app: &mut App) {
        // A plugin adding itself again is a mistake reported by the run.
        app.add_plugin(Broken);
    }
}

struct Needy;

impl renew_app::Plugin for Needy {
    fn dependencies(&self) -> Vec<renew_app::PluginId> {
        vec![renew_app::PluginId::of::<Broken>()]
    }
    fn build(&self, _: &mut App) {}
}

#[test]
fn plugins_have_names_and_a_mistake_made_while_building_is_reported() {
    assert!(renew_app::PluginId::of::<Needy>().name().ends_with("Needy"));
    let error = headless(1).plugin(Broken).run(()).unwrap_err();
    assert!(error.to_string().contains("added twice"), "{error}");
    let error = headless(1).plugin(Needy).run(()).unwrap_err();
    assert!(error.to_string().contains("never added"), "{error}");
    assert!(headless(1).plugin(Needy).has_plugin::<Needy>());
}

#[test]
fn errors_in_early_shutdown_systems_and_the_game_hook_are_all_survived() {
    let ran = Rc::new(Cell::new(0_u32));
    let (a, b) = (ran.clone(), ran.clone());
    let mut app = headless(1);
    app.add_system_at(Stage::Shutdown, -1, "early fails", |_| {
        Err(AppError::msg("early"))
    })
    .add_system_at(Stage::Shutdown, 1, "late runs", move |_| {
        a.set(a.get() + 1);
        Ok(())
    })
    .add_system_at(Stage::Shutdown, -2, "earlier runs", move |_| {
        b.set(b.get() + 1);
        Ok(())
    });
    let error = app.run(()).unwrap_err();
    assert_eq!(ran.get(), 2);
    assert!(error.to_string().contains("early"), "{error}");
}

#[test]
fn a_plugin_that_names_a_trace_in_build_has_it_loaded() {
    struct Names(PathBuf);
    impl renew_app::Plugin for Names {
        fn build(&self, app: &mut App) {
            app.config_mut().replay = Some(self.0.clone());
        }
    }
    let missing = std::env::temp_dir().join("renew-app-no-such.trace");
    let error = headless(1).plugin(Names(missing)).run(()).unwrap_err();
    assert!(matches!(error, AppError::Io { .. }), "{error}");
}

#[test]
fn the_context_describes_itself_for_a_log_line() {
    headless(1)
        .system(Stage::FixedUpdate, "describe", |ctx| {
            let text = format!("{ctx:?}");
            assert!(
                text.contains("surface") && text.contains("Headless") && text.contains("resources"),
                "{text}"
            );
            Ok(())
        })
        .run(())
        .unwrap();
}

#[test]
fn a_resource_of_the_scoped_type_inserted_meanwhile_is_replaced_when_the_scope_ends() {
    headless(1)
        .resource(10_u32)
        .system(Stage::FixedUpdate, "scope", |ctx| {
            let inner = ctx.scope(|ctx, value: &mut u32| {
                *value += 1;
                // The slot is empty during the scope; filling it is allowed.
                assert!(ctx.resources.insert(500_u32).is_none());
                *value
            });
            assert_eq!(inner, Some(11));
            // What was taken out comes back over what was put in.
            assert_eq!(ctx.resources.get::<u32>(), Some(&11));
            assert_eq!(ctx.resources.len(), 1);
            Ok(())
        })
        .run(())
        .unwrap();
}
