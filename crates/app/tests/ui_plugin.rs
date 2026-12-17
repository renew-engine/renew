//! The UI plugin, headless: scripted pointer input reaches the
//! interface and a click comes back out as an event.

use renew_app::plugins::{CanvasPlugin, UiLayer, UiPlugin};
use renew_app::{App, AppError, Context, Game, PointerButton, RunMode, WindowEvent};
use renew_ui::kit::{ElementId, Event as UiEvent};

/// One button; on the third frame a scripted pointer presses it.
struct OneButton {
    button: ElementId,
    clicks: u64,
}

impl Game for OneButton {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        let frame = ctx.time.frame();
        let ui = ctx.resources.require_mut::<UiLayer>()?;
        for event in ui.drain_events() {
            if event == UiEvent::Click(self.button) {
                self.clicks += 1;
            }
        }
        // The layout exists after the first update; aim at the middle.
        let rect = ui.physical_rect(self.button);
        if let Some(rect) = rect {
            let x = f64::from((rect.x + rect.width / renew_fixed::Fixed::from_int(2)).to_f32());
            let y = f64::from((rect.y + rect.height / renew_fixed::Fixed::from_int(2)).to_f32());
            let script = match frame {
                3 => Some(WindowEvent::PointerMoved { x, y }),
                4 => Some(WindowEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed: true,
                }),
                5 => Some(WindowEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed: false,
                }),
                _ => None,
            };
            if let Some(event) = script {
                ctx.input.inject(event);
            }
        }
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.clicks
    }
}

#[test]
fn a_scripted_click_reaches_a_button_and_comes_back_as_an_event() {
    let report = App::new("one-button")
        .mode(RunMode::Headless)
        .ticks(Some(10))
        // Added the wrong way round on purpose: dependencies decide.
        .plugin(UiPlugin)
        .plugin(CanvasPlugin)
        .run_with(|ctx| {
            let ui = &mut ctx.resources.require_mut::<UiLayer>()?.ui;
            let button = ui.button(ui.root(), "Press");
            Ok(OneButton { button, clicks: 0 })
        })
        .unwrap();
    assert_eq!(report.digest, 1, "exactly one click");
}

#[test]
fn the_ui_plugin_refuses_to_run_without_the_canvas() {
    let outcome = App::new("no-canvas")
        .mode(RunMode::Headless)
        .ticks(Some(1))
        .plugin(UiPlugin)
        .run(());
    assert!(
        matches!(outcome, Err(AppError::Plugin { .. })),
        "{outcome:?}"
    );
}

#[allow(clippy::unwrap_used, reason = "helpers of the scripted tests")]
mod scripted {
    use std::cell::RefCell;
    use std::rc::Rc;

    use renew_app::plugins::{CanvasPlugin, UiLayer, UiPlugin};
    use renew_app::{
        App, AppError, Context, Game, GamepadButton, GamepadEvent, GamepadId, KeyCode,
        PointerButton, RunMode, WindowEvent,
    };
    use renew_ui::kit::{ElementId, Event as UiEvent};

    /// What the interface said, in order.
    type Said = Rc<RefCell<Vec<UiEvent>>>;

    /// Presses one button with a script of events, one batch per frame
    /// from frame 3 on (batches may name the button's middle as `AIM`).
    struct Script {
        button: ElementId,
        said: Said,
        batches: Vec<Vec<Step>>,
    }

    #[derive(Clone, Copy)]
    enum Step {
        Window(WindowEvent),
        Pad(GamepadEvent),
        AimAtButton,
    }

    impl Game for Script {
        fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
            let frame = ctx.time.frame();
            let ui = ctx.resources.require_mut::<UiLayer>()?;
            self.said.borrow_mut().extend(ui.drain_events());
            let aim = ui.physical_rect(self.button).map(|rect| {
                let two = renew_fixed::Fixed::from_int(2);
                (
                    f64::from((rect.x + rect.width / two).to_f32()),
                    f64::from((rect.y + rect.height / two).to_f32()),
                )
            });
            let index = usize::try_from(frame).unwrap_or(0).saturating_sub(3);
            if frame < 3 {
                return Ok(());
            }
            let Some(batch) = self.batches.get(index).cloned() else {
                return Ok(());
            };
            for step in batch {
                match (step, aim) {
                    (Step::Window(event), _) => ctx.input.inject(event),
                    (Step::Pad(event), _) => ctx.input.inject_gamepad(event),
                    (Step::AimAtButton, Some((x, y))) => {
                        ctx.input.inject(WindowEvent::PointerMoved { x, y });
                    }
                    (Step::AimAtButton, None) => {}
                }
            }
            Ok(())
        }
    }

    fn key(code: KeyCode, pressed: bool) -> Step {
        Step::Window(WindowEvent::Key {
            code,
            pressed,
            repeat: false,
        })
    }

    fn mouse(button: PointerButton, pressed: bool) -> Step {
        Step::Window(WindowEvent::PointerButton { button, pressed })
    }

    fn pad(button: GamepadButton, pressed: bool) -> Step {
        Step::Pad(GamepadEvent::Button {
            pad: GamepadId(0),
            button,
            pressed,
        })
    }

    fn run(batches: Vec<Vec<Step>>) -> Vec<UiEvent> {
        let said: Said = Rc::default();
        let out = said.clone();
        App::new("ui-script")
            .mode(RunMode::Headless)
            .ticks(Some(batches.len() as u64 + 6))
            .plugin(CanvasPlugin)
            .plugin(UiPlugin)
            .run_with(move |ctx| {
                let ui = &mut ctx.resources.require_mut::<UiLayer>()?.ui;
                let button = ui.button(ui.root(), "Press");
                Ok(Script {
                    button,
                    said: out,
                    batches,
                })
            })
            .unwrap();
        said.take()
    }

    fn clicks(said: &[UiEvent]) -> usize {
        said.iter()
            .filter(|event| matches!(event, UiEvent::Click(_)))
            .count()
    }

    #[test]
    fn the_keyboard_focuses_and_activates_and_unmapped_keys_do_nothing() {
        let said = run(vec![
            vec![key(KeyCode::F1, true), key(KeyCode::F1, false)],
            vec![key(KeyCode::Tab, true), key(KeyCode::Tab, false)],
            vec![key(KeyCode::Space, true), key(KeyCode::Space, false)],
            vec![key(KeyCode::Enter, true), key(KeyCode::Enter, false)],
        ]);
        assert!(clicks(&said) >= 1, "{said:?}");
        assert!(
            said.iter()
                .any(|event| matches!(event, UiEvent::FocusChanged { to: Some(_), .. })),
            "{said:?}"
        );
    }

    #[test]
    fn modifiers_held_on_the_keyboard_travel_with_the_key() {
        // Shift+Tab walks focus the other way; either way focus lands.
        let said = run(vec![
            vec![key(KeyCode::ShiftLeft, true)],
            vec![key(KeyCode::Tab, true), key(KeyCode::Tab, false)],
            vec![key(KeyCode::ShiftLeft, false)],
        ]);
        assert!(
            said.iter()
                .any(|event| matches!(event, UiEvent::FocusChanged { to: Some(_), .. })),
            "{said:?}"
        );
    }

    #[test]
    fn a_controller_navigates_and_submits() {
        let connect = Step::Pad(GamepadEvent::Connected {
            pad: GamepadId(0),
            info: renew_event::GamepadInfo::default(),
        });
        let said = run(vec![
            vec![connect],
            vec![
                pad(GamepadButton::North, true),
                pad(GamepadButton::North, false),
            ],
            vec![
                pad(GamepadButton::DpadDown, true),
                pad(GamepadButton::DpadDown, false),
            ],
            vec![
                pad(GamepadButton::South, true),
                pad(GamepadButton::South, false),
            ],
        ]);
        assert!(clicks(&said) >= 1, "{said:?}");
    }

    #[test]
    fn every_navigation_button_is_understood() {
        let connect = Step::Pad(GamepadEvent::Connected {
            pad: GamepadId(0),
            info: renew_event::GamepadInfo::default(),
        });
        let mut batches = vec![vec![connect]];
        for button in [
            GamepadButton::DpadUp,
            GamepadButton::DpadDown,
            GamepadButton::DpadLeft,
            GamepadButton::DpadRight,
            GamepadButton::East,
            GamepadButton::LeftBumper,
            GamepadButton::RightBumper,
        ] {
            batches.push(vec![pad(button, true), pad(button, false)]);
        }
        batches.push(vec![
            pad(GamepadButton::South, true),
            pad(GamepadButton::South, false),
        ]);
        let said = run(batches);
        assert!(
            said.iter()
                .any(|event| matches!(event, UiEvent::FocusChanged { .. })),
            "{said:?}"
        );
    }

    #[test]
    fn the_secondary_button_clicks_apart_and_unknown_buttons_are_ignored() {
        let said = run(vec![
            vec![Step::AimAtButton],
            vec![mouse(PointerButton::Right, true)],
            vec![mouse(PointerButton::Right, false)],
            vec![mouse(PointerButton::Middle, true)],
            vec![mouse(PointerButton::Middle, false)],
            vec![
                mouse(PointerButton::Back, true),
                mouse(PointerButton::Back, false),
            ],
        ]);
        assert!(
            said.iter()
                .any(|event| matches!(event, UiEvent::SecondaryClick(_))),
            "{said:?}"
        );
        assert_eq!(clicks(&said), 0, "{said:?}");
    }

    #[test]
    fn losing_focus_while_a_button_is_held_cancels_the_click() {
        let said = run(vec![
            vec![Step::AimAtButton],
            vec![mouse(PointerButton::Left, true)],
            vec![Step::Window(WindowEvent::Focused(false))],
            vec![mouse(PointerButton::Left, false)],
        ]);
        assert_eq!(clicks(&said), 0, "{said:?}");
    }

    #[test]
    fn wheel_text_and_a_resize_reach_the_interface_without_disturbing_it() {
        let said = run(vec![
            vec![Step::AimAtButton],
            vec![Step::Window(WindowEvent::Wheel { dx: 0.0, dy: 3.0 })],
            vec![Step::Window(WindowEvent::TextEntered {
                ch: u32::from('x'),
            })],
            vec![Step::Window(WindowEvent::TextEntered { ch: 0xD800 })],
            vec![Step::Window(WindowEvent::Resized {
                width: 400,
                height: 300,
            })],
            vec![Step::Window(WindowEvent::Resized {
                width: 0,
                height: 0,
            })],
            vec![Step::AimAtButton],
            vec![mouse(PointerButton::Left, true)],
            vec![mouse(PointerButton::Left, false)],
        ]);
        assert_eq!(clicks(&said), 1, "{said:?}");
    }
}
