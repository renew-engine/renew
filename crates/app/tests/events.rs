//! Events scripted into a headless run: what the framework drops, what
//! it applies to the window and which input waits while the simulation
//! stands still.

use std::cell::RefCell;
use std::rc::Rc;

use renew_app::{
    App, Context, Event, GamepadButton, GamepadEvent, GamepadId, KeyCode, RunMode, Stage,
    WindowEvent,
};

type Heard = Rc<RefCell<Vec<Event>>>;

fn headless(ticks: u64) -> App {
    App::new("events")
        .mode(RunMode::Headless)
        .ticks(Some(ticks))
}

fn listening(mut app: App) -> (App, Heard) {
    let heard: Heard = Rc::default();
    let sink = heard.clone();
    app.add_event_handler("listen", move |_, event| sink.borrow_mut().push(*event));
    (app, heard)
}

#[test]
fn events_that_are_not_values_are_dropped_before_the_simulation_hears_them() {
    let (mut app, heard) = listening(headless(3));
    app.add_system(Stage::FixedUpdate, "script", |ctx: &mut Context| {
        if ctx.time.tick() == 0 {
            ctx.input.inject(WindowEvent::PointerMoved {
                x: f64::NAN,
                y: 1.0,
            });
            ctx.input.inject(WindowEvent::TextEntered { ch: 0xD800 });
            ctx.input
                .inject(WindowEvent::TextEntered { ch: u32::from('k') });
        }
        if ctx.time.tick() == 1 {
            assert_eq!(ctx.input.pointer(), None, "a NaN position is no position");
            assert_eq!(ctx.input.text(), "k");
        }
        Ok(())
    });
    app.run(()).unwrap();
    let texts = heard
        .borrow()
        .iter()
        .filter(|event| matches!(event, Event::Window(WindowEvent::TextEntered { .. })))
        .count();
    assert_eq!(texts, 1, "only the real character reaches the handlers");
}

#[test]
fn a_resize_and_a_scale_change_move_the_virtual_window_and_a_bad_scale_is_ignored() {
    let (mut app, heard) = listening(headless(4));
    app.add_system(Stage::FixedUpdate, "script", |ctx: &mut Context| {
        match ctx.time.tick() {
            0 => {
                ctx.input.inject(WindowEvent::Resized {
                    width: 640,
                    height: 480,
                });
                ctx.input
                    .inject(WindowEvent::ScaleFactorChanged { scale: 2.0 });
            }
            1 => {
                assert_eq!(ctx.window.size(), [640, 480]);
                assert!((ctx.window.scale_factor() - 2.0).abs() < f32::EPSILON);
                ctx.input
                    .inject(WindowEvent::ScaleFactorChanged { scale: f64::NAN });
                ctx.input
                    .inject(WindowEvent::ScaleFactorChanged { scale: -1.0 });
            }
            _ => {
                assert!((ctx.window.scale_factor() - 2.0).abs() < f32::EPSILON);
                assert_eq!(ctx.window.logical_size(), [320.0, 240.0]);
            }
        }
        Ok(())
    });
    app.run(()).unwrap();
    let heard = heard.borrow();
    let resizes = heard
        .iter()
        .filter(|event| matches!(event, Event::Window(WindowEvent::Resized { .. })))
        .count();
    let scales = heard
        .iter()
        .filter(|event| matches!(event, Event::Window(WindowEvent::ScaleFactorChanged { .. })))
        .count();
    assert_eq!((resizes, scales), (1, 1));
}

#[test]
fn input_during_a_pause_reaches_the_frame_side_and_the_tick_catches_up_on_resume() {
    let mut app = headless(8);
    app.add_system(Stage::FixedUpdate, "pause", |ctx: &mut Context| {
        if ctx.time.tick() == 1 {
            ctx.time.set_paused(true);
        }
        Ok(())
    });
    app.add_system(Stage::Update, "script", |ctx: &mut Context| {
        let frame = ctx.time.frame();
        if ctx.time.paused() {
            match frame {
                3 => ctx.input.inject(WindowEvent::Key {
                    code: KeyCode::KeyA,
                    pressed: true,
                    repeat: false,
                }),
                4 => {
                    assert!(ctx.input.frame_view().key_down(KeyCode::KeyA));
                    assert!(!ctx.input.tick_view().key_down(KeyCode::KeyA));
                    ctx.input.inject_gamepad(GamepadEvent::Connected {
                        pad: GamepadId(0),
                        info: renew_event::GamepadInfo::default(),
                    });
                }
                5 => ctx.time.set_paused(false),
                _ => {}
            }
        }
        Ok(())
    });
    app.add_system(Stage::FixedUpdate, "after", |ctx: &mut Context| {
        if ctx.time.tick() >= 3 {
            assert!(
                ctx.input.key_down(KeyCode::KeyA),
                "the held key is brought into the tick on resume"
            );
        }
        Ok(())
    });
    app.run(()).unwrap();
}

#[test]
fn controllers_are_ignored_while_unfocused_unless_the_game_asks_to_hear_them() {
    for background in [false, true] {
        let pad = GamepadId(0);
        let seen = Rc::new(RefCell::new(false));
        let out = seen.clone();
        let app = headless(4).controllers_when_unfocused(background).system(
            Stage::FixedUpdate,
            "script",
            move |ctx: &mut Context| {
                match ctx.time.tick() {
                    0 => {
                        ctx.input.inject_gamepad(GamepadEvent::Connected {
                            pad,
                            info: renew_event::GamepadInfo::default(),
                        });
                        ctx.input.inject(WindowEvent::Focused(false));
                    }
                    1 => ctx.input.inject_gamepad(GamepadEvent::Button {
                        pad,
                        button: GamepadButton::South,
                        pressed: true,
                    }),
                    _ => *out.borrow_mut() |= ctx.input.pad_down(pad, GamepadButton::South),
                }
                Ok(())
            },
        );
        app.run(()).unwrap();
        assert_eq!(
            *seen.borrow(),
            background,
            "controllers when unfocused: {background}"
        );
    }
}

#[test]
fn an_unfocused_window_stops_the_simulation_when_the_game_says_so() {
    let ticks = Rc::new(RefCell::new(Vec::new()));
    let log = ticks.clone();
    let report = headless(6)
        .pause_when_unfocused(true)
        .system(Stage::FixedUpdate, "script", move |ctx: &mut Context| {
            log.borrow_mut().push(ctx.time.tick());
            if ctx.time.tick() == 2 {
                ctx.input.inject(WindowEvent::Focused(false));
            }
            Ok(())
        })
        .system(Stage::Update, "refocus", |ctx: &mut Context| {
            if ctx.time.frame() == 8 {
                ctx.input.inject(WindowEvent::Focused(true));
            }
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 6);
    assert_eq!(ticks.borrow().as_slice(), [0, 1, 2, 3, 4, 5]);
}
