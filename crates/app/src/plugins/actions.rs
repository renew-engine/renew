//! The action layer, driven by the framework.

use renew_event::RumbleRequest;

use crate::app::App;
use crate::context::Context;
use crate::event::Event;
use crate::plugin::{Plugin, Stage};

/// Drives a `renew_input::Input` — the action layer: maps, bindings
/// with processors and interactions, players, rebinding — that the game
/// has put in the resources.
///
/// The game builds its action layer (maps, actions, bindings) and
/// inserts it with [`App::insert_resource`] or from `init`; this plugin
/// then:
///
/// - at the very start of each tick, feeds it the controller and window
///   events the per-tick input view holds and calls its `update` with
///   the fixed timestep — so actions read inside `fixed_update` have
///   per-tick edges and tick-counted holds, taps and buffers, the same on
///   every machine, in a replay, and across a pause (a button tapped in
///   the pause menu does not reach the simulation; focus loss releases
///   what a controller held);
/// - hands the rumble it produces to the controllers each frame.
///
/// Nothing happens while no action layer is in the resources.
///
/// ```
/// use renew_app::actions::{ActionKind, Bind, Input as ActionLayer, PlayerId};
/// use renew_app::plugins::ActionsPlugin;
/// use renew_app::{App, KeyCode, RunMode, Stage, WindowEvent};
///
/// let mut layer = ActionLayer::new();
/// let gameplay = layer.add_map("gameplay", 0);
/// let jump = layer.add_action(gameplay, "jump", ActionKind::Button);
/// layer.bind(jump, Bind::key(KeyCode::Space));
///
/// let report = App::new("jumper")
///     .mode(RunMode::Headless)
///     .ticks(Some(3))
///     .plugin(ActionsPlugin)
///     .resource(layer)
///     .resource(0_u32)
///     .system(Stage::Startup, "script a press", |ctx| {
///         ctx.input.inject(WindowEvent::Key { code: KeyCode::Space, pressed: true, repeat: false });
///         Ok(())
///     })
///     .system(Stage::FixedUpdate, "count jumps", move |ctx| {
///         if ctx.resources.require::<ActionLayer>()?.pressed(PlayerId(0), jump) {
///             *ctx.resources.require_mut::<u32>()? += 1;
///         }
///         Ok(())
///     })
///     .system(Stage::Shutdown, "check", |ctx| {
///         // Held for three ticks, pressed on exactly one of them.
///         assert_eq!(ctx.resources.get::<u32>(), Some(&1));
///         Ok(())
///     })
///     .run(())
///     .unwrap();
/// assert_eq!(report.ticks, 3);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct ActionsPlugin;

impl Plugin for ActionsPlugin {
    fn name(&self) -> &'static str {
        "ActionsPlugin"
    }

    fn build(&self, app: &mut App) {
        // Before anything else in the tick: what a tick reads is what
        // had arrived when the tick began. Controller and window events
        // are taken from the per-tick view rather than as they arrive,
        // so the layer hears exactly what the simulation's input holds —
        // the same live, replayed, and across a pause.
        app.add_system_at(Stage::FixedPreUpdate, i32::MIN, "actions: update", |ctx| {
            let micros = u32::try_from(ctx.time.fixed_dt_nanos() / 1_000).unwrap_or(u32::MAX);
            let Context {
                resources, input, ..
            } = ctx;
            if let Some(layer) = resources.get_mut::<renew_input::Input>() {
                // The layer follows the framework's controller rule, so
                // the two never disagree about an unfocused controller.
                if layer.background_pads() != input.background_pads() {
                    layer.set_background_pads(input.background_pads());
                }
                // In arrival order: a focus change and a press in the same
                // tick mean different things in the two orders.
                input.tick_view().for_each_event(|event| match event {
                    Event::Window(event) => layer.window_event(event),
                    Event::Gamepad(event) => layer.gamepad_event(event),
                    _ => {}
                });
                layer.update(micros);
            }
            Ok(())
        });
        let mut requests: Vec<RumbleRequest> = Vec::new();
        app.add_system_at(Stage::PostUpdate, i32::MAX, "actions: rumble", move |ctx| {
            if let Some(layer) = ctx.resources.get_mut::<renew_input::Input>() {
                layer.drain_rumble(&mut requests);
            }
            for request in requests.drain(..) {
                ctx.input.rumble(request);
            }
            Ok(())
        });
    }
}

#[cfg(all(test, feature = "window", feature = "gamepad"))]
mod tests {
    use super::*;
    use crate::{App, RunMode};
    use renew_event::{GamepadButton, GamepadEvent, GamepadId};
    use renew_input::{ActionKind, Bind, PlayerId, RumbleEffect};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What the action layer asks of the controller reaches the framework's
    /// own queue, where the driver takes it from.
    #[test]
    fn a_rumble_the_action_layer_asks_for_is_handed_to_the_framework() {
        let pad = GamepadId(0);
        let mut layer = renew_input::Input::new();
        let map = layer.add_map("play", 0);
        let jump = layer.add_action(map, "jump", ActionKind::Button);
        layer.bind(jump, Bind::pad(GamepadButton::South));
        let taken: Rc<RefCell<Vec<RumbleRequest>>> = Rc::default();
        let out = taken.clone();
        App::new("rumble")
            .mode(RunMode::Headless)
            .ticks(Some(6))
            .plugin(ActionsPlugin)
            .resource(layer)
            .system(Stage::First, "script", move |ctx| {
                match ctx.time.frame() {
                    1 => ctx.input.inject_gamepad(GamepadEvent::Connected {
                        pad,
                        info: renew_event::GamepadInfo::default(),
                    }),
                    2 => ctx.input.inject_gamepad(GamepadEvent::Button {
                        pad,
                        button: GamepadButton::South,
                        pressed: true,
                    }),
                    3 => ctx.resources.require_mut::<renew_input::Input>()?.rumble(
                        PlayerId(0),
                        RumbleEffect::Constant {
                            low: 40_000,
                            high: 20_000,
                            ms: 200,
                        },
                    ),
                    _ => {}
                }
                Ok(())
            })
            .system(Stage::Last, "collect", move |ctx| {
                ctx.input.drain_rumble(&mut out.borrow_mut());
                Ok(())
            })
            .run(())
            .unwrap();
        let requests = taken.borrow();
        assert!(!requests.is_empty(), "the effect reached the framework");
        assert!(requests.iter().all(|request| request.pad == pad));
        assert!(
            requests
                .iter()
                .any(|request| request.low > 0 && request.high > 0)
        );
    }

    #[test]
    fn without_an_action_layer_the_plugin_stands_aside() {
        let report = App::new("no-layer")
            .mode(RunMode::Headless)
            .ticks(Some(3))
            .plugin(ActionsPlugin)
            .run(())
            .unwrap();
        assert_eq!(report.ticks, 3);
    }
}
