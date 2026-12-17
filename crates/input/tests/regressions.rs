//! Scenarios that once went wrong, each named for what it now guards.

use renew_event::{GamepadAxis, GamepadButton, GamepadEvent, GamepadId, KeyCode, WindowEvent};
use renew_input::q16::{self, ONE};
use renew_input::{
    ActionKind, Bind, BindingRef, CommandLayout, Control, Devices, Input, InputCommand,
    Interaction, MapConsume, Notice, Part, PlayerId, Processor, RebindOptions, RumbleEffect, Stick,
};

const TICK: u32 = 10_000;
const P0: PlayerId = PlayerId(0);
const PAD0: GamepadId = GamepadId(0);
const PAD1: GamepadId = GamepadId(1);

fn key(input: &mut Input, code: KeyCode, pressed: bool) {
    input.window_event(WindowEvent::Key {
        code,
        pressed,
        repeat: false,
    });
}

fn button(input: &mut Input, pad: GamepadId, button: GamepadButton, pressed: bool) {
    input.gamepad_event(GamepadEvent::Button {
        pad,
        button,
        pressed,
    });
}

fn axis(input: &mut Input, pad: GamepadId, axis: GamepadAxis, value: f32) {
    input.gamepad_event(GamepadEvent::Axis { pad, axis, value });
}

fn rebound(input: &Input) -> Option<Control> {
    input.notices().iter().find_map(|notice| match notice {
        Notice::Rebound { control, .. } => Some(*control),
        _ => None,
    })
}

#[test]
fn an_unidentified_key_is_never_bound_and_never_fires() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    let slot = input.bind(jump, Bind::key(KeyCode::Space));
    input.start_rebind(slot, RebindOptions::default()).unwrap();
    input.update(TICK);
    // A key outside the vocabulary is not heard...
    key(&mut input, KeyCode::Unidentified, true);
    input.update(TICK);
    assert_eq!(rebound(&input), None);
    assert!(input.is_rebinding());
    key(&mut input, KeyCode::Unidentified, false);
    // ...and a numpad key, now in it, is.
    key(&mut input, KeyCode::Numpad5, true);
    input.update(TICK);
    assert_eq!(rebound(&input), Some(Control::Key(KeyCode::Numpad5)));
    assert_eq!(input.save_bindings(), "g/jump#0 = key:Numpad5\n");
    key(&mut input, KeyCode::Numpad5, false);
    input.update(TICK);
    // A binding made in code to the unidentified key reads nothing.
    let other = input.add_action(map, "other", ActionKind::Button);
    input.bind(other, Bind::key(KeyCode::Unidentified));
    key(&mut input, KeyCode::Unidentified, true);
    input.update(TICK);
    assert!(!input.held(P0, other) && input.any_pressed(P0).is_none());
    assert_eq!(Control::parse("key:Unidentified"), None);
}

#[test]
fn the_command_leaves_out_a_hold_that_began_before_its_map_listened() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let menu = input.add_map("menu", 10);
    input.set_map_consume(menu, MapConsume::All);
    let close = input.add_action(menu, "close", ActionKind::Button);
    let jump = input.add_action(gameplay, "jump", ActionKind::Button);
    input.bind(close, Bind::pad(GamepadButton::South));
    input.bind(jump, Bind::pad(GamepadButton::South));
    let layout = CommandLayout::new().button(jump);

    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.pressed(P0, close));
    let first = input.command(P0, &layout, 1);
    input.set_map_enabled(menu, false);
    input.update(TICK);
    let second = input.command(P0, &layout, 2);
    assert!(!input.pressed(P0, jump));
    assert!(!layout.held(&second, jump) && !layout.pressed(&second, &first, jump));
    // Let go and press again: now it is a press, in both.
    button(&mut input, PAD0, GamepadButton::South, false);
    input.update(TICK);
    let third = input.command(P0, &layout, 3);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    let fourth = input.command(P0, &layout, 4);
    assert!(input.pressed(P0, jump) && layout.pressed(&fourth, &third, jump));
    input.update(TICK);
    assert!(layout.held(&input.command(P0, &layout, 5), jump));
}

#[test]
fn huge_mouse_motion_saturates_without_a_panic() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let look = input.add_action(map, "look", ActionKind::Axis2);
    input.bind(look, Bind::mouse_motion());
    for dx in [
        -40_000.0,
        40_000.0,
        f64::MAX,
        f64::MIN,
        f64::NAN,
        f64::INFINITY,
    ] {
        input.window_event(WindowEvent::PointerMotion { dx, dy: dx });
        input.window_event(WindowEvent::PointerMotion { dx, dy: dx });
        input.update(TICK);
    }
    input.window_event(WindowEvent::PointerMotion {
        dx: -40_000.0,
        dy: 0.0,
    });
    input.update(TICK);
    assert!(input.axis2(P0, look)[0] < -32_767 * ONE);
}

#[test]
fn a_higher_map_hides_only_the_controls_it_takes() {
    // Two of four keys taken above: the other two still steer.
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let ladder = input.add_map("ladder", 5);
    let climb = input.add_action(ladder, "climb", ActionKind::Axis1);
    input.bind(climb, Bind::keys1(KeyCode::KeyS, KeyCode::KeyW));
    let steer = input.add_action(gameplay, "move", ActionKind::Axis2);
    input.bind(
        steer,
        Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD),
    );
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [ONE, 0]);
    key(&mut input, KeyCode::KeyW, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [ONE, 0]);
    assert_eq!(input.axis(P0, climb), ONE);
}

#[test]
fn a_chord_above_takes_its_key_only_while_its_modifier_is_down() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let tools = input.add_map("tools", 10);
    let save = input.add_action(tools, "save", ActionKind::Button);
    input.bind(
        save,
        Bind::key(KeyCode::KeyS).modifier(Control::Key(KeyCode::ControlLeft)),
    );
    let back = input.add_action(gameplay, "back", ActionKind::Button);
    input.bind(back, Bind::key(KeyCode::KeyS));
    key(&mut input, KeyCode::KeyS, true);
    input.update(TICK);
    assert!(input.pressed(P0, back) && !input.pressed(P0, save));
    key(&mut input, KeyCode::KeyS, false);
    input.update(TICK);
    key(&mut input, KeyCode::ControlLeft, true);
    key(&mut input, KeyCode::KeyS, true);
    input.update(TICK);
    assert!(input.pressed(P0, save) && !input.held(P0, back));
}

#[test]
fn a_stick_taken_above_hides_its_halves_and_conflicts_with_them() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let menu = input.add_map("menu", 10);
    let navigate = input.add_action(menu, "navigate", ActionKind::Axis2);
    input.bind(navigate, Bind::stick(Stick::Left));
    let dodge = input.add_action(gameplay, "dodge", ActionKind::Button);
    let dodge_ref = input.bind(
        dodge,
        Bind::control(Control::AxisPositive(GamepadAxis::LeftStickX)),
    );
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 1.0);
    input.update(TICK);
    assert!(input.axis2(P0, navigate)[0] > 0);
    assert!(!input.held(P0, dodge));
    let conflicts = input.conflicts(
        dodge_ref,
        Part::Main,
        Control::AxisPositive(GamepadAxis::LeftStickX),
    );
    assert_eq!(conflicts.len(), 1);
    // Only the rightward half taken above: leftward still reads below.
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let menu = input.add_map("menu", 10);
    let next = input.add_action(menu, "next", ActionKind::Button);
    input.bind(
        next,
        Bind::control(Control::AxisPositive(GamepadAxis::LeftStickX)),
    );
    let turn = input.add_action(gameplay, "turn", ActionKind::Axis1);
    input.bind(turn, Bind::axis(GamepadAxis::LeftStickX));
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, -1.0);
    input.update(TICK);
    assert_eq!(input.axis(P0, turn), -ONE);
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 1.0);
    input.update(TICK);
    assert_eq!(input.axis(P0, turn), 0);
}

#[test]
fn bindings_can_be_retuned_unbound_and_reset() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let look = input.add_action(map, "look", ActionKind::Axis1);
    let slot = input.bind(look, Bind::axis(GamepadAxis::RightStickX));
    axis(&mut input, PAD0, GamepadAxis::RightStickX, 0.5);
    input.update(TICK);
    assert_eq!(input.axis(P0, look), ONE / 2);
    // A sensitivity slider applied twice replaces, it does not stack.
    for _ in 0..2 {
        input
            .set_binding_processors(slot, vec![Processor::Scale(2 * ONE)])
            .unwrap();
    }
    input.update(TICK);
    assert_eq!(input.axis(P0, look), ONE);
    input
        .set_action_processors(look, vec![Processor::Invert])
        .unwrap();
    input.update(TICK);
    assert_eq!(input.axis(P0, look), -ONE);
    // Unbound: reads nothing, writes `none`, comes back on reset.
    input.unbind(slot).unwrap();
    input.update(TICK);
    assert_eq!(input.axis(P0, look), 0);
    assert_eq!(input.save_bindings(), "g/look#0 = none\n");
    input.reset_binding(slot);
    assert!(input.is_default(slot));
    input.unbind(slot).unwrap();
    let text = input.save_bindings();
    input.reset_all();
    assert_eq!(input.load_bindings(&text).unwrap().applied, 1);
    assert_eq!(
        input.binding(slot).unwrap().source.get(Part::Main),
        Some(Control::Unbound)
    );
    // Hold becomes toggle at run time.
    let crouch = input.add_action(map, "crouch", ActionKind::Button);
    let crouch_ref = input.bind(crouch, Bind::key(KeyCode::KeyC));
    input
        .set_interaction(crouch_ref, Interaction::Toggle)
        .unwrap();
    key(&mut input, KeyCode::KeyC, true);
    input.update(TICK);
    key(&mut input, KeyCode::KeyC, false);
    input.update(TICK);
    assert!(input.held(P0, crouch));
    input.set_press_point(crouch_ref, ONE).unwrap();
    let missing = BindingRef {
        action: crouch,
        index: 9,
    };
    assert!(input.set_press_point(missing, ONE).is_err());
}

#[test]
fn a_tap_and_a_hold_on_one_threshold_never_both_fire() {
    for ticks_down in 1..8 {
        let mut input = Input::new();
        let map = input.add_map("g", 0);
        let tap = input.add_action(map, "tap", ActionKind::Button);
        let hold = input.add_action(map, "hold", ActionKind::Button);
        input.bind(
            tap,
            Bind::key(KeyCode::KeyE).interact(Interaction::Tap { max_ms: 30 }),
        );
        input.bind(
            hold,
            Bind::key(KeyCode::KeyE).interact(Interaction::Hold { ms: 30 }),
        );
        let (mut tapped, mut long) = (false, false);
        key(&mut input, KeyCode::KeyE, true);
        for _ in 0..ticks_down {
            input.update(TICK);
            tapped |= input.pressed(P0, tap);
            long |= input.pressed(P0, hold);
        }
        key(&mut input, KeyCode::KeyE, false);
        for _ in 0..2 {
            input.update(TICK);
            tapped |= input.pressed(P0, tap);
            long |= input.pressed(P0, hold);
        }
        assert!(tapped != long, "{ticks_down}: tap {tapped} hold {long}");
    }
}

#[test]
fn one_player_s_context_change_and_rebind_leave_the_others_alone() {
    let mut input = Input::new();
    input.assign(P0, Devices::Pad(PAD0));
    let p1 = input.add_player(Devices::Pad(PAD1));
    let map = input.add_map("g", 0);
    let gas = input.add_action(map, "gas", ActionKind::Button);
    let slot = input.bind(gas, Bind::pad(GamepadButton::RightBumper));
    button(&mut input, PAD0, GamepadButton::RightBumper, true);
    input.update(TICK);
    assert!(input.pressed(P0, gas));
    input.suppress_held_on(Devices::Pad(PAD1));
    input.update(TICK);
    assert!(input.held(P0, gas));
    let options = RebindOptions {
        devices: Devices::Pad(PAD1),
        ..RebindOptions::default()
    };
    input.start_rebind(slot, options).unwrap();
    input.update(TICK);
    input.update(TICK);
    assert!(input.held(P0, gas));
    input.cancel_rebind();
    input.update(TICK);
    assert!(input.held(P0, gas) && !input.held(p1, gas));
}

#[test]
fn the_button_that_joined_does_not_fire_for_the_new_player() {
    let mut input = Input::new();
    input.assign(P0, Devices::KeyboardMouse);
    let map = input.add_map("g", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::pad(GamepadButton::South));
    button(&mut input, PAD1, GamepadButton::South, true);
    input.update(TICK);
    let devices = input.join_request().unwrap();
    let p1 = input.add_player(devices);
    input.update(TICK);
    assert!(input.held(p1, jump) && !input.pressed(p1, jump));
    button(&mut input, PAD1, GamepadButton::South, false);
    input.update(TICK);
    button(&mut input, PAD1, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.pressed(p1, jump));
}

#[test]
fn losing_focus_releases_controllers_unless_background_pads_are_allowed() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::pad(GamepadButton::South));
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    input.window_event(WindowEvent::Focused(false));
    input.update(TICK);
    assert!(input.released(P0, jump));
    // Ignored while unfocused.
    button(&mut input, PAD0, GamepadButton::South, false);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(!input.held(P0, jump));
    // Still down when focus returns: held, not pressed.
    input.window_event(WindowEvent::Focused(true));
    input.update(TICK);
    assert!(input.held(P0, jump) && !input.pressed(P0, jump));
    input.set_background_pads(true);
    input.window_event(WindowEvent::Focused(false));
    button(&mut input, PAD0, GamepadButton::South, false);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    input.update(TICK);
    assert!(input.pressed(P0, jump));
    input.release_pads();
    input.update(TICK);
    assert!(input.released(P0, jump));
}

#[test]
fn two_taps_between_ticks_fire_twice() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    input.bind(fire, Bind::key(KeyCode::Space));
    for pressed in [true, false, true, false] {
        key(&mut input, KeyCode::Space, pressed);
    }
    let mut firings = 0;
    for _ in 0..5 {
        input.update(TICK);
        firings += usize::from(input.pressed(P0, fire));
    }
    assert_eq!(firings, 2);
}

#[test]
fn names_with_reserved_characters_survive_binding_text() {
    let mut input = Input::new();
    let map = input.add_map("ui/menu", 0);
    let next = input.add_action(map, "tab#next = go", ActionKind::Button);
    let slot = input.bind(next, Bind::key(KeyCode::Tab));
    input
        .rebind(slot, Part::Main, Control::Key(KeyCode::KeyQ))
        .unwrap();
    let text = input.save_changed_bindings();
    input.reset_all();
    let report = input.load_bindings(&text).unwrap();
    assert_eq!((report.applied, report.skipped), (1, 0), "{text}");
    assert!(!input.is_default(slot));
}

#[test]
fn an_unpacked_axis_never_reads_past_full_scale() {
    let layout = CommandLayout::new().axis(renew_input_action());
    let command = layout.unpack(&[0x00, 0x80], 0).unwrap();
    assert_eq!(command.axes[0], -32_767);
    let mut bytes = [0u8; InputCommand::BYTES];
    bytes[8] = 0x00;
    bytes[9] = 0x80;
    assert_eq!(InputCommand::from_bytes(&bytes).axes[0], -32_767);
    let mut packed = Vec::new();
    layout.pack(&command, &mut packed);
    assert_eq!(layout.unpack(&packed, 0), Some(command));
}

/// Some action id, for a layout read without an `Input`.
fn renew_input_action() -> renew_input::ActionId {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    input.add_action(map, "a", ActionKind::Axis1)
}

#[test]
fn a_lost_controller_is_announced_and_gets_no_rumble() {
    let mut input = Input::new();
    input.assign(P0, Devices::Pad(PAD0));
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    input.rumble(
        P0,
        RumbleEffect::Constant {
            low: 100,
            high: 100,
            ms: 1000,
        },
    );
    input.update(TICK);
    let mut requests = Vec::new();
    input.drain_rumble(&mut requests);
    assert_eq!(requests.len(), 1);
    input.gamepad_event(GamepadEvent::Disconnected { pad: PAD0 });
    input.update(TICK);
    assert!(input.notices().contains(&Notice::DeviceLost {
        player: P0,
        pad: PAD0
    }));
    requests.clear();
    for _ in 0..50 {
        input.update(TICK);
    }
    input.drain_rumble(&mut requests);
    assert!(
        requests
            .iter()
            .all(|request| request.low == 0 && request.high == 0)
    );
}

#[test]
fn the_wheel_has_directions_and_a_rebind_hears_it() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let next = input.add_action(map, "next", ActionKind::Button);
    let slot = input.bind(next, Bind::key(KeyCode::KeyE));
    input.start_rebind(slot, RebindOptions::default()).unwrap();
    input.update(TICK);
    // One notch of a stepped wheel is 16 units.
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy: 16.0 });
    input.update(TICK);
    assert_eq!(rebound(&input), Some(Control::WheelUp));
    input.update(TICK);
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy: -16.0 });
    input.update(TICK);
    assert!(!input.pressed(P0, next));
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy: 16.0 });
    input.update(TICK);
    assert!(input.pressed(P0, next));
    // A whole-axis part hears mouse motion, not only a controller axis.
    let look = input.add_action(map, "look", ActionKind::Axis1);
    let look_ref = input.bind(look, Bind::control(Control::MotionX));
    input
        .start_rebind(look_ref, RebindOptions::default())
        .unwrap();
    input.update(TICK);
    input.window_event(WindowEvent::PointerMotion { dx: 0.0, dy: 200.0 });
    input.update(TICK);
    assert_eq!(rebound(&input), Some(Control::MotionY));
}

#[test]
fn a_key_scaled_below_its_press_point_still_presses() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(
        jump,
        Bind::key(KeyCode::Space).with(Processor::Scale(q16::milli(250))),
    );
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump) && input.held(P0, jump));
}

#[test]
fn one_stick_comes_from_one_controller() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    input.bind(steer, Bind::stick(Stick::Left));
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 1.0);
    axis(&mut input, PAD1, GamepadAxis::LeftStickY, 1.0);
    input.update(TICK);
    let [x, y] = input.axis2(P0, steer);
    assert!(x == 0 || y == 0, "{x} {y}");
    assert_eq!(q16::length(x, y), ONE);
}

#[test]
fn a_stick_resting_off_centre_does_not_drift() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    input.bind(steer, Bind::stick(Stick::Left));
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.08);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, 0]);
}

#[test]
fn hostile_numbers_anywhere_neither_panic_nor_hang() {
    let mut input = Input::new();
    let map = input.add_map("g", i32::MIN);
    input.add_map("h", i32::MAX);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    let aim = input.add_action(map, "aim", ActionKind::Axis2);
    let shaped = [
        Processor::Exponent(i32::MIN),
        Processor::Exponent(i32::MAX),
        Processor::Scale(i32::MIN),
        Processor::ScaleXy {
            x: i32::MAX,
            y: i32::MIN,
        },
        Processor::Smooth {
            time_constant_ms: u32::MAX,
        },
        Processor::Clamp {
            min: ONE,
            max: -ONE,
        },
        Processor::ClampMagnitude(i32::MIN),
        Processor::Normalize,
        Processor::Invert,
    ];
    input.bind(
        aim,
        Bind::stick(Stick::Right)
            .with(Processor::RadialDeadZone {
                inner: i32::MAX,
                outer: i32::MIN,
            })
            .press_point(i32::MIN),
    );
    let mut motion = Bind::mouse_motion().press_point(i32::MAX);
    for processor in shaped {
        motion = motion.with(processor);
    }
    input.bind(aim, motion);
    for interaction in [
        Interaction::Hold { ms: 0 },
        Interaction::Hold { ms: u32::MAX },
        Interaction::Tap { max_ms: 0 },
        Interaction::DoubleTap {
            max_tap_ms: u32::MAX,
            max_gap_ms: 0,
        },
        Interaction::Repeat {
            delay_ms: 0,
            interval_ms: 0,
        },
    ] {
        input.bind(fire, Bind::key(KeyCode::Space).interact(interaction));
    }
    input.set_buffer(fire, u32::MAX);
    input.set_rumble_scale(P0, i32::MIN);
    input.rumble(
        P0,
        RumbleEffect::Pulse {
            low: u16::MAX,
            high: u16::MAX,
            on_ms: 0,
            off_ms: 0,
            count: u16::MAX,
        },
    );
    let layout = CommandLayout::new()
        .button(fire)
        .axis2_ranged(aim, i32::MIN)
        .coarse();
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, -0.0] {
        axis(&mut input, PAD0, GamepadAxis::RightStickX, value);
        axis(&mut input, GamepadId(200), GamepadAxis::RightStickY, value);
        input.window_event(WindowEvent::Wheel {
            dx: value,
            dy: value,
        });
        input.window_event(WindowEvent::PointerMoved {
            x: f64::from(value),
            y: f64::NAN,
        });
        input.window_event(WindowEvent::PointerMotion {
            dx: f64::from(value),
            dy: f64::NEG_INFINITY,
        });
        key(&mut input, KeyCode::Space, true);
        for dt in [0, 1, u32::MAX] {
            input.update(dt);
            let command = input.command(P0, &layout, u32::MAX);
            let _ = layout.axis2_value(&command, aim);
        }
        key(&mut input, KeyCode::Space, false);
    }
    let _ = input.digest();
}

fn wheel(input: &mut Input, dy: f32) {
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy });
}

/// Counts the ticks on which `action` fires over `ticks` updates.
fn firings(input: &mut Input, action: renew_input::ActionId, ticks: usize) -> usize {
    (0..ticks)
        .filter(|_| {
            input.update(TICK);
            input.pressed(P0, action)
        })
        .count()
}

/// Three quick notches skip two weapons. Each notch
/// is a press and a release of its direction, shown one per tick, so a
/// notch on each of three ticks and three notches inside one tick both
/// fire three times; a touchpad's small deltas add up to a notch, and a
/// turn back the other way does not complete the notch the first way
/// began.
///
/// Watched red on the old reading (the tick's summed scroll as the
/// value): both three-notch cases fired once.
#[test]
fn every_wheel_notch_fires_its_own_press() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let next = input.add_action(map, "next", ActionKind::Button);
    let back = input.add_action(map, "back", ActionKind::Button);
    input.bind(next, Bind::control(Control::WheelUp));
    input.bind(back, Bind::control(Control::WheelDown));

    let mut fired = 0;
    for _ in 0..3 {
        wheel(&mut input, 16.0);
        fired += firings(&mut input, next, 1);
    }
    fired += firings(&mut input, next, 8);
    assert_eq!(fired, 3, "a notch on each of three ticks");

    for _ in 0..3 {
        wheel(&mut input, 16.0);
    }
    assert_eq!(
        firings(&mut input, next, 10),
        3,
        "three notches in one tick"
    );
    wheel(&mut input, 48.0);
    assert_eq!(
        firings(&mut input, next, 10),
        3,
        "one event of three notches"
    );

    for _ in 0..4 {
        wheel(&mut input, 4.0);
    }
    assert_eq!(firings(&mut input, next, 4), 1, "pixels add up to a notch");

    wheel(&mut input, 12.0);
    wheel(&mut input, -4.0);
    wheel(&mut input, 4.0);
    assert_eq!(
        firings(&mut input, next, 4),
        0,
        "a rocked wheel is no notch"
    );
    wheel(&mut input, -32.0);
    assert_eq!(firings(&mut input, back, 6), 2);
    assert_eq!(firings(&mut input, next, 2), 0);
}

/// "Clear, then press to bind" on a stick. A part
/// left unbound says nothing about what it is for, so listening judges
/// it by what it was first bound to and hears a whole axis, which then
/// reads both directions.
///
/// Watched red on the old rule (judged by the `Unbound` now in the
/// part): it heard `AxisPositive(LeftStickX)` and pushing left read 0.
#[test]
fn a_cleared_stick_part_bound_by_listening_gets_a_whole_axis() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let look = input.add_action(map, "look", ActionKind::Axis2);
    let slot = input.bind(look, Bind::stick(Stick::Right));
    input.unbind(slot).unwrap();
    input
        .start_rebind(slot, RebindOptions::part(Part::X))
        .unwrap();
    input.update(TICK);
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 1.0);
    input.update(TICK);
    assert_eq!(
        rebound(&input),
        Some(Control::Axis(GamepadAxis::LeftStickX))
    );
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.0);
    input.update(TICK);
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, -1.0);
    input.update(TICK);
    assert_eq!(input.axis2(P0, look)[0], -ONE);
}

/// Per-control hiding once let a held control fire a
/// composite binding when the map above it closed (and when a chord above
/// it ended). A control that comes back into view while down is state,
/// not a press, for a composite as for a single control: the binding
/// holds and does not fire, and fires again once let go and pressed.
///
/// Watched red without the uncovered-control rule: `quick` was pressed
/// on the tick after the prompt closed.
#[test]
fn a_control_coming_back_into_view_while_down_does_not_fire_a_composite() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let prompt = input.add_map("prompt", 10);
    let accept = input.add_action(prompt, "accept", ActionKind::Button);
    input.bind(accept, Bind::pad(GamepadButton::DpadUp));
    let quick = input.add_action(gameplay, "quick", ActionKind::Axis2);
    input.bind(quick, Bind::dpad());
    let layout = CommandLayout::new().button(quick);
    button(&mut input, PAD0, GamepadButton::DpadUp, true);
    input.update(TICK);
    assert!(input.pressed(P0, accept) && !input.held(P0, quick));
    input.set_map_enabled(prompt, false);
    input.update(TICK);
    assert!(
        !input.pressed(P0, quick),
        "the held d-pad fired the composite"
    );
    assert!(input.held(P0, quick), "its state still counts");
    assert!(!layout.held(&input.command(P0, &layout, 0), quick));
    button(&mut input, PAD0, GamepadButton::DpadUp, false);
    input.update(TICK);
    button(&mut input, PAD0, GamepadButton::DpadUp, true);
    input.update(TICK);
    assert!(input.pressed(P0, quick), "a fresh press fires again");

    // The same when a chord above the composite ends.
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let tools = input.add_map("tools", 10);
    let sprint = input.add_action(tools, "sprint", ActionKind::Button);
    input.bind(
        sprint,
        Bind::key(KeyCode::KeyW).modifier(Control::Key(KeyCode::ShiftLeft)),
    );
    let steer = input.add_action(gameplay, "move", ActionKind::Axis2);
    input.bind(
        steer,
        Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD),
    );
    key(&mut input, KeyCode::ShiftLeft, true);
    key(&mut input, KeyCode::KeyW, true);
    input.update(TICK);
    assert!(input.pressed(P0, sprint) && !input.held(P0, steer));
    key(&mut input, KeyCode::ShiftLeft, false);
    input.update(TICK);
    assert!(!input.pressed(P0, steer));
    assert_eq!(input.axis2(P0, steer), [0, ONE]);
}

/// A rebind's cancel control was once heard and suppressed
/// on every device, so one player's press cancelled another player's
/// rebind and was itself eaten. It is heard and suppressed only on the
/// rebind's own devices.
///
/// Watched red with the cancel heard on every device: P1's rebind was
/// cancelled and P0's dodge did not fire.
#[test]
fn a_rebind_hears_its_cancel_only_on_its_own_devices() {
    let mut input = Input::new();
    input.assign(P0, Devices::Pad(PAD0));
    let p1 = input.add_player(Devices::Pad(PAD1));
    let map = input.add_map("g", 0);
    let dodge = input.add_action(map, "dodge", ActionKind::Button);
    let slot = input.bind(dodge, Bind::pad(GamepadButton::West));
    input.bind(dodge, Bind::pad(GamepadButton::East));
    let options = RebindOptions {
        devices: Devices::Pad(PAD1),
        cancel: Some(Control::Pad(GamepadButton::East)),
        ..RebindOptions::default()
    };
    input.start_rebind(slot, options).unwrap();
    input.update(TICK);
    button(&mut input, PAD0, GamepadButton::East, true);
    input.update(TICK);
    assert!(input.is_rebinding(), "another player's press cancelled it");
    assert!(
        input.pressed(P0, dodge),
        "the other player's press was eaten"
    );
    button(&mut input, PAD1, GamepadButton::East, true);
    input.update(TICK);
    assert!(!input.is_rebinding());
    assert!(input.held(P0, dodge) && !input.held(p1, dodge));

    // The default cancel, Escape: a keyboard player's pause still fires
    // while a pad player listens.
    let mut input = Input::new();
    input.assign(P0, Devices::KeyboardMouse);
    let p1 = input.add_player(Devices::Pad(PAD1));
    let map = input.add_map("g", 0);
    let pause = input.add_action(map, "pause", ActionKind::Button);
    let slot = input.bind(pause, Bind::key(KeyCode::Escape));
    input.bind(pause, Bind::pad(GamepadButton::Start));
    let options = RebindOptions {
        devices: Devices::Pad(PAD1),
        ..RebindOptions::default()
    };
    input.start_rebind(slot, options).unwrap();
    input.update(TICK);
    key(&mut input, KeyCode::Escape, true);
    input.update(TICK);
    assert!(input.is_rebinding() && input.pressed(P0, pause));
    assert!(!input.held(p1, pause));
}

/// An unbound binding once passed the "not on a pad" test
/// and was offered as the keyboard prompt, so the HUD showed nothing
/// though a key was bound.
///
/// Watched red without the unbound check: both calls returned the
/// unbound binding #0.
#[test]
fn a_prompt_skips_a_binding_left_unbound() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    let first = input.bind(jump, Bind::key(KeyCode::Space));
    input.bind(jump, Bind::key(KeyCode::KeyJ));
    input.bind(jump, Bind::pad(GamepadButton::South));
    input.unbind(first).unwrap();
    let shown = |bind: Option<&Bind>| bind.and_then(|bind| bind.source.get(Part::Main));
    assert_eq!(
        shown(input.prompt(jump, renew_input::DeviceKind::KeyboardMouse)),
        Some(Control::Key(KeyCode::KeyJ))
    );
    assert_eq!(
        shown(input.prompt_for(P0, jump)),
        Some(Control::Key(KeyCode::KeyJ))
    );
    assert_eq!(
        shown(input.prompt(jump, renew_input::DeviceKind::Pad(PAD0))),
        Some(Control::Pad(GamepadButton::South))
    );
}

/// A sensitivity slider applied with
/// `set_binding_processors` to a `Bind::stick` dropped the default dead
/// zone, and the drift the stick's default removed came back. The
/// default zone stays unless the new list has a dead zone of its own.
///
/// Watched red with the list stored as given: the resting stick read
/// 0.16.
#[test]
fn retuning_a_stick_keeps_its_default_dead_zone() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let look = input.add_action(map, "look", ActionKind::Axis2);
    let slot = input.bind(look, Bind::stick(Stick::Left));
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.08);
    input.update(TICK);
    assert_eq!(input.axis2(P0, look), [0, 0]);
    for _ in 0..2 {
        input
            .set_binding_processors(slot, vec![Processor::Scale(2 * ONE)])
            .unwrap();
    }
    input.update(TICK);
    assert_eq!(input.axis2(P0, look), [0, 0], "the drift came back");
    assert_eq!(input.binding(slot).unwrap().processors.len(), 2);
    // A zone of the caller's own replaces the default.
    input
        .set_binding_processors(
            slot,
            vec![Processor::RadialDeadZone {
                inner: 0,
                outer: ONE,
            }],
        )
        .unwrap();
    input.update(TICK);
    assert!(input.axis2(P0, look)[0] > 0);
}

/// An empty map or action name once
/// made the saved text unloadable as a whole, and a line from a build
/// with a source shape or a modifier count this one lacks rejected the
/// whole file. Empty names read back; such lines are passed over and
/// counted, and the rest of the file still applies. Malformed lines are
/// still refused by name.
///
/// Watched red with the empty-name refusal put back:
/// `Err(line 1, BadTarget)`.
#[test]
fn binding_text_survives_empty_names_and_lines_from_a_newer_build() {
    let mut input = Input::new();
    let unnamed = input.add_map("", 0);
    let a = input.add_action(unnamed, "a", ActionKind::Button);
    let blank = input.add_action(unnamed, "", ActionKind::Button);
    let other = input.add_action(unnamed, "other", ActionKind::Button);
    let a_ref = input.bind(a, Bind::key(KeyCode::Space));
    let blank_ref = input.bind(blank, Bind::key(KeyCode::KeyQ));
    let other_ref = input.bind(other, Bind::key(KeyCode::KeyZ));
    input
        .rebind(a_ref, Part::Main, Control::Key(KeyCode::KeyX))
        .unwrap();
    input
        .rebind(blank_ref, Part::Main, Control::Key(KeyCode::KeyE))
        .unwrap();
    let text = input.save_bindings();
    assert_eq!(
        text,
        "/a#0 = key:KeyX\n/#0 = key:KeyE\n/other#0 = key:KeyZ\n"
    );
    input.reset_all();
    let report = input.load_bindings(&text).unwrap();
    assert_eq!(report.applied, 3);
    assert_eq!(
        input.binding(a_ref).unwrap().source.get(Part::Main),
        Some(Control::Key(KeyCode::KeyX))
    );
    assert_eq!(
        input.binding(blank_ref).unwrap().source.get(Part::Main),
        Some(Control::Key(KeyCode::KeyE))
    );

    let newer = "/other#0 = axis3(key:KeyA, key:KeyB, key:KeyC)\n\
                 /other#0 = key:ShiftLeft + key:AltLeft + key:ControlLeft + key:KeyY\n\
                 /a#0 = key:KeyF\n";
    let report = input.load_bindings(newer).unwrap();
    assert_eq!((report.applied, report.skipped), (1, 2));
    assert_eq!(
        input.binding(other_ref).unwrap().source.get(Part::Main),
        Some(Control::Key(KeyCode::KeyZ))
    );
    for broken in [
        "/a#0 = pair(key:KeyA)",
        "/a#0 = pair(,)",
        "/a#0 = key:A + key:B + key:C + ???",
    ] {
        assert!(input.load_bindings(broken).is_err(), "{broken}");
    }
}

/// The command once carried only the first firing of a
/// `Repeat` binding, because its bit stayed on for the whole hold. Its
/// bit is now on for exactly the ticks it fires, so a command-driven
/// menu repeats as `pressed` does.
///
/// Watched red with the hold rule for every action: `layout.pressed`
/// was true on tick 0 only.
#[test]
fn the_command_carries_every_repeat() {
    let mut input = Input::new();
    let map = input.add_map("menu", 0);
    let down = input.add_action(map, "down", ActionKind::Button);
    input.bind(
        down,
        Bind::key(KeyCode::ArrowDown).interact(Interaction::Repeat {
            delay_ms: 30,
            interval_ms: 20,
        }),
    );
    let layout = CommandLayout::new().button(down);
    let mut previous = InputCommand::default();
    let mut from_input = Vec::new();
    let mut from_command = Vec::new();
    key(&mut input, KeyCode::ArrowDown, true);
    for tick in 0..10 {
        input.update(TICK);
        let command = input.command(P0, &layout, tick);
        from_input.push(input.pressed(P0, down));
        from_command.push(layout.pressed(&command, &previous, down));
        previous = command;
    }
    assert_eq!(from_command, from_input);
    assert_eq!(from_input.iter().filter(|fired| **fired).count(), 5);
}

/// A stick held steadily through a focus change read nought after focus
/// returned until it moved, because the platform reports changes only:
/// a player holding forward stood still. What a pad reports while the
/// window has no focus is followed, and read again (as held, not as a
/// press) when focus returns.
///
/// Watched red with the pads simply released on focus loss: `move`
/// read `[0, 0]` after focus returned.
#[test]
fn a_controller_held_through_a_focus_change_reads_held_when_focus_returns() {
    let mut input = Input::new();
    let map = input.add_map("g", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(steer, Bind::stick(Stick::Left));
    input.bind(jump, Bind::pad(GamepadButton::South));
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, 1.0);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, ONE]);
    input.window_event(WindowEvent::Focused(false));
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, 0]);
    // Pressed while another window has focus: not read then...
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(!input.held(P0, jump));
    // ...and held, not pressed, once focus is back.
    input.window_event(WindowEvent::Focused(true));
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, ONE]);
    assert!(input.held(P0, jump) && !input.pressed(P0, jump));
    button(&mut input, PAD0, GamepadButton::South, false);
    input.update(TICK);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump));
}
