//! The game UI framework, fed and painted by the framework.

use core::ops::{Deref, DerefMut};

use renew_canvas::Canvas;
use renew_event::{ExtendedEvent, GamepadButton, GamepadEvent, KeyCode, TouchPhase, WindowEvent};
use renew_fixed::Fixed;
use renew_math::Rect;
use renew_ui::kit::{DrawList, InputEvent, Interface, Key, Mods, NavAction, PointerButton};
use renew_ui_render::{CanvasPainter, Fonts};

use crate::app::App;
use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;
use crate::plugin::{Plugin, PluginId, Stage};
use crate::plugins::{CanvasLayer, CanvasPlugin};

/// What the platform's wheel event calls one line of scrolling, in its
/// nominal pixels.
const WHEEL_LINE: f32 = 16.0;

/// A game-supplied painter for the interface's custom draw slots: the
/// slot's tag, its rectangle in logical pixels, and the canvas.
type CustomDraw = Box<dyn FnMut(u32, Rect, &mut Canvas)>;

/// The interface, its fonts, and the painter that puts it on the
/// canvas. A resource: `ctx.resources.require_mut::<UiLayer>()?`.
///
/// It dereferences to `renew_ui::kit::Interface`, so building and
/// reading the tree is `layer.button(parent, "Play")`,
/// `layer.drain_events()`.
pub struct UiLayer {
    /// The element tree.
    pub ui: Interface,
    /// The faces text is measured and drawn with. Empty means the
    /// built-in ASCII face.
    pub fonts: Fonts,
    /// `None` in a headless run: the tree still lays out, takes input
    /// and reports events; nothing is painted.
    painter: Option<CanvasPainter>,
    list: DrawList,
    custom: Option<CustomDraw>,
    /// The cursor left the window while a button was held: the platform
    /// keeps the pointer captured, so the leave is told once the button
    /// is up.
    left_while_held: bool,
}

impl core::fmt::Debug for UiLayer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UiLayer")
            .field("elements", &self.ui.len())
            .field("has_painter", &self.painter.is_some())
            .finish_non_exhaustive()
    }
}

impl UiLayer {
    /// The painter, for binding the interface's image ids to canvas
    /// images. `None` in a headless run.
    pub fn painter(&mut self) -> Option<&mut CanvasPainter> {
        self.painter.as_mut()
    }

    /// Paint the interface's custom draw slots with `draw`: it is
    /// called with each slot's tag, its rectangle in logical pixels, and
    /// the canvas, in paint order.
    pub fn set_custom_draw(&mut self, draw: impl FnMut(u32, Rect, &mut Canvas) + 'static) {
        self.custom = Some(Box::new(draw));
    }
}

impl Deref for UiLayer {
    type Target = Interface;

    fn deref(&self) -> &Interface {
        &self.ui
    }
}

impl DerefMut for UiLayer {
    fn deref_mut(&mut self) -> &mut Interface {
        &mut self.ui
    }
}

/// Puts a [`UiLayer`] in the resources and runs the interface's loop:
/// input in, update, paint.
///
/// - Every window, text and controller event is translated and handed
///   to the interface as it arrives (pointer in physical pixels; the
///   directional pad, south and east buttons as navigation, submit and
///   cancel). Losing focus, being minimised and a cancelled touch end
///   whatever the interface holds (a press, a drag, a repeating
///   direction). The cursor leaving the window is told at once, or —
///   when a button is held, which keeps the pointer captured — once the
///   last button comes up, so a drag past the window's edge continues.
/// - `PreUpdate` updates it with the frame's real time step — a menu
///   animates while the simulation is paused — so the game's `update`
///   reads this frame's events with `drain_events`.
/// - `PostRender` paints it onto the canvas, over whatever the game
///   drew there; the canvas plugin then shows the canvas.
///
/// Needs [`CanvasPlugin`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UiPlugin;

/// The interface's key for a physical key, when it has one.
fn key_of(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::ArrowLeft => Key::Left,
        KeyCode::ArrowRight => Key::Right,
        KeyCode::ArrowUp => Key::Up,
        KeyCode::ArrowDown => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Tab => Key::Tab,
        KeyCode::Enter => Key::Enter,
        KeyCode::Escape => Key::Escape,
        KeyCode::Space => Key::Space,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyC => Key::C,
        KeyCode::KeyV => Key::V,
        KeyCode::KeyX => Key::X,
        _ => return None,
    })
}

/// The navigation a controller button means, when it means one.
fn nav_of(button: GamepadButton) -> Option<NavAction> {
    Some(match button {
        GamepadButton::DpadUp => NavAction::Up,
        GamepadButton::DpadDown => NavAction::Down,
        GamepadButton::DpadLeft => NavAction::Left,
        GamepadButton::DpadRight => NavAction::Right,
        GamepadButton::South => NavAction::Submit,
        GamepadButton::East => NavAction::Cancel,
        GamepadButton::LeftBumper => NavAction::Prev,
        GamepadButton::RightBumper => NavAction::Next,
        _ => return None,
    })
}

/// Translate one framework event into the interface's vocabulary.
fn translate(ctx: &Context, event: &Event) -> Option<InputEvent> {
    Some(match *event {
        Event::Window(WindowEvent::PointerMoved { x, y }) => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a pointer position in physical pixels, rounded to one"
            )]
            let (x, y) = (x.round() as i32, y.round() as i32);
            InputEvent::PointerMoved { x, y }
        }
        Event::Window(WindowEvent::PointerButton { button, pressed }) => {
            let button = match button {
                renew_event::PointerButton::Left => PointerButton::Primary,
                renew_event::PointerButton::Right => PointerButton::Secondary,
                renew_event::PointerButton::Middle => PointerButton::Middle,
                _ => return None,
            };
            if pressed {
                InputEvent::PointerDown(button)
            } else {
                InputEvent::PointerUp(button)
            }
        }
        Event::Window(WindowEvent::Wheel { dx, dy }) => InputEvent::Wheel {
            dx: Fixed::from_f32(dx / WHEEL_LINE),
            dy: Fixed::from_f32(dy / WHEEL_LINE),
        },
        Event::Window(WindowEvent::Key { code, pressed, .. }) => {
            let held =
                |a, b| ctx.input.frame_view().key_down(a) || ctx.input.frame_view().key_down(b);
            InputEvent::Key {
                key: key_of(code)?,
                down: pressed,
                mods: Mods {
                    shift: held(KeyCode::ShiftLeft, KeyCode::ShiftRight),
                    ctrl: held(KeyCode::ControlLeft, KeyCode::ControlRight),
                    alt: held(KeyCode::AltLeft, KeyCode::AltRight),
                },
            }
        }
        Event::Window(WindowEvent::TextEntered { ch }) => InputEvent::Text(char::from_u32(ch)?),
        Event::Window(
            WindowEvent::Focused(false)
            | WindowEvent::Resized {
                width: 0,
                height: 0,
            }
            | WindowEvent::Touch {
                phase: TouchPhase::Cancelled,
                ..
            },
        )
        | Event::Suspended
        | Event::SurfaceLost => InputEvent::Cancel,
        Event::Extended(ExtendedEvent::CursorLeft) => InputEvent::PointerLeft,
        Event::Gamepad(GamepadEvent::Button {
            button, pressed, ..
        }) => InputEvent::Nav {
            action: nav_of(button)?,
            down: pressed,
        },
        _ => return None,
    })
}

/// Whether a pointer button is held now (the frame view is folded before
/// handlers hear the event).
fn held_button(ctx: &Context) -> bool {
    let view = ctx.input.frame_view();
    [
        renew_event::PointerButton::Left,
        renew_event::PointerButton::Right,
        renew_event::PointerButton::Middle,
    ]
    .into_iter()
    .any(|button| view.button_down(button))
}

/// Paint the interface onto the canvas.
fn paint(ctx: &mut Context) {
    let Some((layer, canvas)) = ctx.resources.get2_mut::<UiLayer, CanvasLayer>() else {
        return;
    };
    let UiLayer {
        ui,
        fonts,
        painter: Some(painter),
        list,
        custom,
        ..
    } = layer
    else {
        return;
    };
    ui.draw(fonts, list);
    match custom {
        Some(custom) => painter.paint(list, &mut canvas.canvas, fonts, custom.as_mut()),
        None => painter.paint(list, &mut canvas.canvas, fonts, &mut |_, _, _| {}),
    }
}

impl Plugin for UiPlugin {
    fn name(&self) -> &'static str {
        "UiPlugin"
    }

    fn dependencies(&self) -> Vec<PluginId> {
        vec![PluginId::of::<CanvasPlugin>()]
    }

    fn build(&self, app: &mut App) {
        // After the canvas exists: the painter keeps its glyphs there.
        app.add_system_at(Stage::Startup, -70, "ui: start", |ctx| {
            let painter = match (&ctx.gpu, ctx.resources.get_mut::<CanvasLayer>()) {
                (Some(gpu), Some(canvas)) => match canvas.renderer() {
                    Some(renderer) => Some(
                        CanvasPainter::new(&gpu.device, renderer)
                            .map_err(|error| AppError::game("creating the UI painter", error))?,
                    ),
                    None => None,
                },
                _ => None,
            };
            let mut ui = Interface::new();
            let [width, height] = ctx.window.size();
            ui.set_viewport(width, height);
            ctx.resources.insert(UiLayer {
                ui,
                fonts: Fonts::new(),
                painter,
                list: DrawList::default(),
                custom: None,
                left_while_held: false,
            });
            Ok(())
        });

        app.add_event_handler("ui: input", |ctx, event| {
            if let Event::Window(WindowEvent::Resized { width, height }) = *event
                && width > 0
                && height > 0
                && let Some(layer) = ctx.resources.get_mut::<UiLayer>()
            {
                layer.ui.set_viewport(width, height);
            }
            let held = held_button(ctx);
            let entered = matches!(event, Event::Extended(ExtendedEvent::CursorEntered));
            let input = translate(ctx, event);
            let Some(layer) = ctx.resources.get_mut::<UiLayer>() else {
                return;
            };
            if entered {
                layer.left_while_held = false;
            }
            let Some(input) = input else {
                return;
            };
            match input {
                InputEvent::PointerLeft if held => layer.left_while_held = true,
                InputEvent::PointerUp(button) => {
                    layer.ui.input(InputEvent::PointerUp(button));
                    if !held && core::mem::take(&mut layer.left_while_held) {
                        layer.ui.input(InputEvent::PointerLeft);
                    }
                }
                InputEvent::Cancel => {
                    layer.left_while_held = false;
                    layer.ui.input(InputEvent::Cancel);
                }
                other => layer.ui.input(other),
            }
        });

        app.add_system(Stage::PreUpdate, "ui: update", |ctx| {
            // Real time: a pause menu must still move.
            let dt = Fixed::from_f32(ctx.time.real_delta());
            if let Some(layer) = ctx.resources.get_mut::<UiLayer>() {
                let UiLayer { ui, fonts, .. } = layer;
                ui.update(dt, &*fonts);
            }
            Ok(())
        });

        // Before the canvas is prepared, after the game drew on it.
        app.add_system_at(Stage::PostRender, -200, "ui: paint", |ctx| {
            paint(ctx);
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use renew_ui::kit::{ElementId, Event as UiEvent};

    use super::*;
    use crate::RunMode;
    use crate::runner::Runner;

    /// The one button every test aims at.
    struct Pressable(ElementId);

    fn app() -> App {
        App::new("ui-unit")
            .mode(RunMode::Headless)
            .plugin(CanvasPlugin)
            .plugin(UiPlugin)
    }

    fn frame(runner: &mut Runner<()>) {
        let pacing = runner.begin_frame();
        runner.update_phase(pacing).unwrap();
        runner.finish_frame().unwrap();
    }

    /// A started run whose interface holds one laid-out button.
    fn start(app: App) -> Runner<()> {
        start_on(app, None)
    }

    /// [`start`], with the device and target in place first, as a run
    /// with a GPU has them.
    fn start_on(app: App, gpu: Option<crate::gpu::Gpu>) -> Runner<()> {
        let mut runner = app
            .into_runner(|ctx| {
                let ui = &mut ctx.resources.require_mut::<UiLayer>()?.ui;
                let button = ui.button(ui.root(), "Press");
                ctx.resources.insert(Pressable(button));
                Ok(())
            })
            .unwrap();
        runner.ctx.gpu = gpu;
        runner.startup().unwrap();
        frame(&mut runner);
        runner
    }

    fn layer(runner: &mut Runner<()>) -> &mut UiLayer {
        runner.ctx.resources.get_mut::<UiLayer>().unwrap()
    }

    fn button(runner: &Runner<()>) -> ElementId {
        runner.ctx.resources.get::<Pressable>().unwrap().0
    }

    /// Put the pointer over the button and press or release the left
    /// button, as the platform reports them.
    fn aim(runner: &mut Runner<()>) {
        let id = button(runner);
        let rect = layer(runner).physical_rect(id).unwrap();
        let two = Fixed::from_int(2);
        let x = f64::from((rect.x + rect.width / two).to_f32());
        let y = f64::from((rect.y + rect.height / two).to_f32());
        runner.os_event(WindowEvent::PointerMoved { x, y });
    }

    fn left(runner: &mut Runner<()>, pressed: bool) {
        runner.os_event(WindowEvent::PointerButton {
            button: renew_event::PointerButton::Left,
            pressed,
        });
    }

    fn clicks(runner: &mut Runner<()>) -> usize {
        let id = button(runner);
        layer(runner)
            .drain_events()
            .filter(|event| *event == UiEvent::Click(id))
            .count()
    }

    #[test]
    fn the_editing_and_navigation_keys_reach_the_interface_by_name() {
        let named = [
            (KeyCode::ArrowLeft, Key::Left),
            (KeyCode::ArrowRight, Key::Right),
            (KeyCode::ArrowUp, Key::Up),
            (KeyCode::ArrowDown, Key::Down),
            (KeyCode::Home, Key::Home),
            (KeyCode::End, Key::End),
            (KeyCode::PageUp, Key::PageUp),
            (KeyCode::PageDown, Key::PageDown),
            (KeyCode::Tab, Key::Tab),
            (KeyCode::Enter, Key::Enter),
            (KeyCode::Escape, Key::Escape),
            (KeyCode::Space, Key::Space),
            (KeyCode::Backspace, Key::Backspace),
            (KeyCode::Delete, Key::Delete),
            (KeyCode::KeyA, Key::A),
            (KeyCode::KeyC, Key::C),
            (KeyCode::KeyV, Key::V),
            (KeyCode::KeyX, Key::X),
        ];
        for (code, key) in named {
            assert_eq!(key_of(code), Some(key), "{code:?}");
        }
        assert_eq!(key_of(KeyCode::F5), None);
    }

    #[test]
    fn the_pointer_leaving_with_nothing_held_ends_the_hover_at_once() {
        let mut runner = start(app());
        aim(&mut runner);
        let id = button(&runner);
        assert_eq!(layer(&mut runner).hovered(), Some(id));
        runner.dispatch(Event::Extended(ExtendedEvent::CursorLeft));
        assert_eq!(layer(&mut runner).hovered(), None);
    }

    #[test]
    fn a_drag_past_the_windows_edge_continues_and_the_leave_is_told_on_release() {
        let mut runner = start(app());
        aim(&mut runner);
        left(&mut runner, true);
        runner.dispatch(Event::Extended(ExtendedEvent::CursorLeft));
        let id = button(&runner);
        // Held: the press survives the pointer leaving.
        assert_eq!(layer(&mut runner).pressed(), Some(id));
        left(&mut runner, false);
        assert_eq!(clicks(&mut runner), 1, "the press completes");
        assert_eq!(
            layer(&mut runner).hovered(),
            None,
            "the leave is told once the button is up"
        );
    }

    #[test]
    fn a_pointer_that_comes_back_before_the_release_is_still_inside() {
        let mut runner = start(app());
        aim(&mut runner);
        left(&mut runner, true);
        runner.dispatch(Event::Extended(ExtendedEvent::CursorLeft));
        runner.dispatch(Event::Extended(ExtendedEvent::CursorEntered));
        left(&mut runner, false);
        let id = button(&runner);
        assert_eq!(clicks(&mut runner), 1);
        assert_eq!(layer(&mut runner).hovered(), Some(id));
    }

    #[test]
    fn a_run_whose_game_removed_the_layer_goes_on_without_it() {
        let mut runner = start(app());
        runner.ctx.resources.remove::<UiLayer>();
        aim_blind(&mut runner);
        frame(&mut runner);
        paint(&mut runner.ctx);
        assert_eq!(runner.ctx.time.frame(), 2);
        assert!(!runner.ctx.resources.contains::<UiLayer>());
    }

    /// Input with no layer to aim at.
    fn aim_blind(runner: &mut Runner<()>) {
        runner.os_event(WindowEvent::PointerMoved { x: 1.0, y: 1.0 });
        left(runner, true);
    }

    #[test]
    fn a_headless_layer_lays_out_but_paints_nothing() {
        let mut runner = start(app());
        paint(&mut runner.ctx);
        assert_eq!(layer(&mut runner).list.text, "");
        // Nor without the canvas it would paint on.
        runner.ctx.resources.remove::<CanvasLayer>();
        paint(&mut runner.ctx);
        assert_eq!(layer(&mut runner).list.text, "");
    }

    #[test]
    fn with_a_device_the_interface_is_painted_onto_the_canvas() {
        crate::testing::with_gpu(64, 32, [0.0; 4], |gpu| {
            let mut runner = start_on(app(), Some(gpu));
            assert!(layer(&mut runner).painter().is_some());
            paint(&mut runner.ctx);
            assert!(layer(&mut runner).list.text.contains("Press"));
        });
    }

    #[test]
    fn a_device_that_arrives_after_the_canvas_started_leaves_the_layer_headless() {
        crate::testing::with_gpu(64, 32, [0.0; 4], |gpu| {
            let mut slot = Some(gpu);
            let mut app = app();
            // Between the canvas's start-up and the interface's.
            app.add_system_at(Stage::Startup, -80, "late device", move |ctx| {
                ctx.gpu = slot.take();
                Ok(())
            });
            let mut runner = start(app);
            assert!(layer(&mut runner).painter().is_none());
            paint(&mut runner.ctx);
            assert_eq!(layer(&mut runner).list.text, "");
        });
    }
}
