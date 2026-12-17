//! Behaviour of the input layer's edges: handles that name nothing, text
//! files with faults, rebinding that is cancelled or times out, and the
//! parts of the layer's state that its digest must tell apart.

use renew_event::{
    GamepadAxis, GamepadButton, GamepadEvent, GamepadId, GamepadInfo, KeyCode, PointerButton,
    WindowEvent,
};
use renew_input::q16::{HALF, ONE};
use renew_input::{
    ActionId, ActionKind, Bind, BindingRef, BindingTextFault, Control, DeviceKind, Devices, Input,
    MapConsume, MapId, Notice, Part, PlayerId, RebindError, RebindOptions, RumbleEffect, Source,
};

const TICK: u32 = 10_000;
const P0: PlayerId = PlayerId(0);
const PAD0: GamepadId = GamepadId(0);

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

fn stick(input: &mut Input, pad: GamepadId, axis: GamepadAxis, value: f32) {
    input.gamepad_event(GamepadEvent::Axis { pad, axis, value });
}

/// Handles from a bigger layer: they name nothing in a smaller one.
fn foreign_handles() -> (MapId, ActionId) {
    let mut other = Input::new();
    other.add_map("a", 0);
    other.add_map("b", 0);
    let map = other.add_map("c", 0);
    for name in ["w", "x", "y"] {
        other.add_action(map, name, ActionKind::Button);
    }
    let action = other.add_action(map, "z", ActionKind::Button);
    (map, action)
}

fn one_action(kind: ActionKind) -> (Input, MapId, ActionId) {
    let mut input = Input::new();
    let map = input.add_map("game", 0);
    let action = input.add_action(map, "act", kind);
    (input, map, action)
}

fn all_different(values: &[u64]) {
    let unique: std::collections::BTreeSet<u64> = values.iter().copied().collect();
    assert_eq!(unique.len(), values.len(), "{values:x?}");
}

#[test]
fn a_layer_prints_its_size_and_a_default_one_is_empty() {
    let mut input = Input::default();
    let text = format!("{input:?}");
    assert!(
        text.contains("maps: 0") && text.contains("actions: 0") && text.contains("players: 1"),
        "{text}"
    );
    let map = input.add_map("game", 0);
    input.add_action(map, "jump", ActionKind::Button);
    let text = format!("{input:?}");
    assert!(
        text.contains("maps: 1") && text.contains("actions: 1"),
        "{text}"
    );
    assert_eq!(input.player_count(), 1);
    input.add_player(Devices::Pad(PAD0));
    assert_eq!(input.player_count(), 2);
}

#[test]
fn handles_that_name_nothing_change_nothing_and_read_as_idle() {
    let (mut input, map, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    let (bad_map, bad_action) = foreign_handles();
    let nobody = PlayerId(9);
    let before = input.digest();

    // Lookups.
    assert_eq!(input.map_name(bad_map), None);
    assert_eq!(input.action_name(bad_action), None);
    assert_eq!(input.action_kind(bad_action), None);
    assert_eq!(input.binding_count(bad_action), 0);
    assert!(!input.map_enabled(nobody, map));
    assert!(!input.map_enabled(P0, bad_map));
    assert_eq!(input.groups(nobody), 0);
    assert_eq!(input.devices(nobody), Devices::None);
    assert_eq!(input.last_device(nobody), DeviceKind::KeyboardMouse);
    assert_eq!(input.any_pressed(nobody), None);
    assert!(
        input
            .binding(BindingRef {
                action: bad_action,
                index: 0
            })
            .is_none()
    );
    // The same names, asked of what exists.
    assert_eq!(input.map_name(map), Some("game"));
    assert_eq!(input.action_name(action), Some("act"));
    assert_eq!(input.action_kind(action), Some(ActionKind::Button));
    assert_eq!(input.binding_count(action), 1);
    assert!(input.binding(slot).is_some());

    // Changes.
    input.set_map_enabled(bad_map, false);
    input.set_map_enabled_for(nobody, map, false);
    input.set_map_enabled_for(P0, bad_map, false);
    input.set_map_priority(bad_map, 5);
    input.set_map_consume(bad_map, MapConsume::All);
    input.add_processor(bad_action, renew_input::Processor::Invert);
    input.set_buffer(bad_action, 100);
    input.assign(nobody, Devices::None);
    input.set_groups(nobody, 1);
    input.rumble(
        nobody,
        RumbleEffect::Constant {
            low: 1,
            high: 1,
            ms: 10,
        },
    );
    input.stop_rumble(nobody);
    input.set_rumble_scale(nobody, 0);
    assert_eq!(input.digest(), before);

    // Readings.
    assert!(!input.held(nobody, action));
    assert!(!input.pressed(nobody, action));
    assert!(!input.released(nobody, action));
    assert!(!input.buffered(nobody, action));
    assert!(!input.take_buffered(nobody, action));
    assert!(!input.take_buffered(P0, bad_action));
    assert_eq!(input.axis(nobody, action), 0);
    assert_eq!(input.axis2(nobody, action), [0, 0]);
    assert_eq!(
        input.reading(nobody, action),
        renew_input::ActionReading::default()
    );
    assert!(!input.held(P0, bad_action));
}

#[test]
fn an_action_added_to_a_map_that_does_not_exist_is_unusable_and_binding_it_fails() {
    let mut input = Input::new();
    let (bad_map, _) = foreign_handles();
    let orphan = input.add_action(bad_map, "orphan", ActionKind::Button);
    assert_eq!(input.action_name(orphan), None);
    let slot = input.bind(orphan, Bind::key(KeyCode::Space));
    assert!(input.binding(slot).is_none());
    assert_eq!(
        input.start_rebind(slot, RebindOptions::default()),
        Err(RebindError::NoSuchBinding)
    );
    assert!(!input.is_rebinding());
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(!input.held(P0, orphan));
}

#[test]
fn a_one_dimensional_axis_reads_as_a_float() {
    let (mut input, _, steer) = one_action(ActionKind::Axis1);
    input.bind(steer, Bind::keys1(KeyCode::KeyA, KeyCode::KeyD));
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert_eq!(input.axis(P0, steer), ONE);
    assert!((input.axis_f32(P0, steer) - 1.0).abs() < 1e-6);
    key(&mut input, KeyCode::KeyD, false);
    key(&mut input, KeyCode::KeyA, true);
    input.update(TICK);
    assert!((input.axis_f32(P0, steer) + 1.0).abs() < 1e-6);
    let (mut input, _, aim) = one_action(ActionKind::Axis2);
    input.bind(
        aim,
        Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD),
    );
    key(&mut input, KeyCode::KeyW, true);
    input.update(TICK);
    let [x, y] = input.axis2_f32(P0, aim);
    assert!(x.abs() < 1e-6 && (y - 1.0).abs() < 1e-6, "{x} {y}");
}

#[test]
fn a_map_that_consumes_nothing_leaves_its_keys_to_the_maps_below() {
    for (consume, lower_sees) in [
        (MapConsume::None, true),
        (MapConsume::Bound, false),
        (MapConsume::All, false),
    ] {
        let mut input = Input::new();
        let lower = input.add_map("lower", 0);
        let upper = input.add_map("upper", 10);
        input.set_map_consume(upper, consume);
        let low = input.add_action(lower, "low", ActionKind::Button);
        let high = input.add_action(upper, "high", ActionKind::Button);
        input.bind(low, Bind::key(KeyCode::Space));
        input.bind(high, Bind::key(KeyCode::Space));
        key(&mut input, KeyCode::Space, true);
        input.update(TICK);
        assert!(input.held(P0, high), "{consume:?}");
        assert_eq!(input.held(P0, low), lower_sees, "{consume:?}");
    }
}

#[test]
fn a_map_taking_one_direction_of_a_stick_leaves_the_other_to_maps_below() {
    let mut input = Input::new();
    let game = input.add_map("game", 0);
    let menu = input.add_map("menu", 10);
    let steer = input.add_action(game, "steer", ActionKind::Axis1);
    let back = input.add_action(menu, "back", ActionKind::Button);
    input.bind(steer, Bind::axis(GamepadAxis::LeftStickX));
    input.bind(
        back,
        Bind::control(Control::AxisNegative(GamepadAxis::LeftStickX)),
    );
    stick(&mut input, PAD0, GamepadAxis::LeftStickX, -1.0);
    input.update(TICK);
    assert!(input.held(P0, back));
    assert_eq!(input.axis(P0, steer), 0, "the menu took the leftward half");
    stick(&mut input, PAD0, GamepadAxis::LeftStickX, 1.0);
    input.update(TICK);
    assert_eq!(input.axis(P0, steer), ONE, "rightward is still the game's");
}

#[test]
fn a_map_taking_one_wheel_direction_leaves_the_other_to_maps_below() {
    let mut input = Input::new();
    let game = input.add_map("game", 0);
    let menu = input.add_map("menu", 10);
    let zoom = input.add_action(game, "zoom", ActionKind::Axis1);
    let next = input.add_action(menu, "next", ActionKind::Button);
    input.bind(zoom, Bind::wheel_y());
    input.bind(next, Bind::control(Control::WheelDown));
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy: 16.0 });
    input.update(TICK);
    assert!(input.axis(P0, zoom) > 0);
    input.window_event(WindowEvent::Wheel { dx: 0.0, dy: -16.0 });
    input.update(TICK);
    assert!(input.held(P0, next));
    assert_eq!(input.axis(P0, zoom), 0, "the menu took the downward half");
}

#[test]
fn a_key_on_the_keyboard_invites_a_player_with_only_a_controller_to_join() {
    let mut input = Input::new();
    input.assign(P0, Devices::Pad(PAD0));
    input.update(TICK);
    assert_eq!(input.join_request(), None);
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert_eq!(input.join_request(), Some(Devices::KeyboardMouse));
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);
    assert_eq!(input.join_request(), None);
}

#[test]
fn events_the_layer_has_no_use_for_leave_it_unchanged() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    input.bind(action, Bind::key(KeyCode::Space));
    let before = input.digest();
    input.window_event(WindowEvent::Resized {
        width: 10,
        height: 10,
    });
    input.window_event(WindowEvent::CloseRequested);
    input.window_event(WindowEvent::Key {
        code: KeyCode::Space,
        pressed: true,
        repeat: true,
    });
    assert_eq!(input.digest(), before);
}

#[test]
fn background_controllers_are_off_until_allowed_and_release_all_lets_go_of_everything() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    input.bind(action, Bind::key(KeyCode::Space));
    let pad_action = {
        let map = input.find_map("game").expect("map");
        input.add_action(map, "pad", ActionKind::Button)
    };
    input.bind(pad_action, Bind::pad(GamepadButton::South));
    assert!(!input.background_pads());
    input.set_background_pads(true);
    assert!(input.background_pads());
    key(&mut input, KeyCode::Space, true);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.held(P0, action) && input.held(P0, pad_action));
    input.release_all();
    input.update(TICK);
    assert!(!input.held(P0, action) && !input.held(P0, pad_action));
    assert!(input.released(P0, action) && input.released(P0, pad_action));
}

#[test]
fn rumble_follows_the_pad_in_hand_and_can_be_scaled_and_stopped() {
    let mut input = Input::new();
    input.gamepad_event(GamepadEvent::Connected {
        pad: PAD0,
        info: GamepadInfo {
            rumble: true,
            wireless: false,
        },
    });
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert_eq!(input.last_device(P0), DeviceKind::Pad(PAD0));
    let mut out = Vec::new();
    let effect = RumbleEffect::Constant {
        low: 40_000,
        high: 20_000,
        ms: 1_000,
    };

    input.rumble(P0, effect);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(
        (out[0].pad, out[0].low, out[0].high),
        (PAD0, 40_000, 20_000)
    );
    out.clear();

    // A scale outside zero to one is clamped, not applied as given.
    input.set_rumble_scale(P0, 5 * ONE);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!(out.len(), 0, "{out:?}");
    input.set_rumble_scale(P0, HALF);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!((out[0].low, out[0].high), (20_000, 10_000));
    out.clear();
    input.set_rumble_scale(P0, -ONE);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!((out[0].low, out[0].high), (0, 0));
    out.clear();

    input.set_rumble_scale(P0, ONE);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!(out.len(), 1);
    out.clear();
    input.stop_rumble(P0);
    input.update(TICK);
    input.drain_rumble(&mut out);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].low, out[0].high, out[0].duration_ms), (0, 0, 0));
}

#[test]
fn the_digest_tells_kinds_consumption_and_rebinds_apart() {
    let kind = |kind| one_action(kind).0.digest();
    all_different(&[
        kind(ActionKind::Button),
        kind(ActionKind::Axis1),
        kind(ActionKind::Axis2),
    ]);

    let consume = |consume| {
        let (mut input, map, _) = one_action(ActionKind::Button);
        input.set_map_consume(map, consume);
        input.digest()
    };
    all_different(&[
        consume(MapConsume::None),
        consume(MapConsume::Bound),
        consume(MapConsume::All),
    ]);

    // A listening rebind is state: which binding, which part, how long.
    let listening = |index: usize, part: Part, ticks: usize| {
        let (mut input, _, action) = one_action(ActionKind::Axis1);
        input.bind(action, Bind::keys1(KeyCode::KeyA, KeyCode::KeyD));
        input.bind(action, Bind::keys1(KeyCode::KeyJ, KeyCode::KeyL));
        let binding = BindingRef {
            action,
            index: u16::try_from(index).expect("small"),
        };
        input
            .start_rebind(binding, RebindOptions::part(part))
            .expect("listening");
        for _ in 0..ticks {
            input.update(TICK);
        }
        input.digest()
    };
    all_different(&[
        listening(0, Part::Negative, 0),
        listening(1, Part::Negative, 0),
        listening(0, Part::Positive, 0),
        listening(0, Part::Negative, 1),
        listening(0, Part::Negative, 2),
    ]);
}

#[test]
fn the_digest_tells_every_source_shape_apart() {
    let with = |bind: Bind| {
        let (mut input, _, action) = one_action(ActionKind::Axis2);
        input.bind(action, bind);
        input.digest()
    };
    let (a, b, c, d) = (KeyCode::KeyA, KeyCode::KeyB, KeyCode::KeyC, KeyCode::KeyD);
    all_different(&[
        with(Bind::key(a)),
        with(Bind::keys1(a, b)),
        with(Bind::keys1(b, a)),
        with(Bind::keys2(a, b, c, d)),
        with(Bind::keys2(b, a, c, d)),
        with(Bind::mouse(PointerButton::Left)),
        with(Bind::wheel()),
        with(Bind::new(Source::Pair {
            x: Control::Key(a),
            y: Control::Key(b),
        })),
    ]);
}

#[test]
fn a_rebind_that_times_out_says_so_and_binds_nothing() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    let options = RebindOptions {
        timeout_ms: 50,
        ..RebindOptions::part(Part::Main)
    };
    input.start_rebind(slot, options).expect("listening");
    // The first tick only arms it; five more reach the timeout.
    input.update(TICK);
    for _ in 0..4 {
        input.update(TICK);
        assert!(input.is_rebinding());
        assert_eq!(input.notices().len(), 0);
    }
    input.update(TICK);
    assert!(!input.is_rebinding());
    assert!(matches!(
        input.notices(),
        [Notice::RebindCancelled {
            part: Part::Main,
            ..
        }]
    ));
    assert_eq!(input.save_bindings(), "game/act#0 = key:Space\n");
}

#[test]
fn the_cancel_control_abandons_a_rebind_and_is_not_then_read_as_input() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    let cancel = Bind::key(KeyCode::Escape);
    let close = input.add_action(
        input.find_map("game").expect("map"),
        "close",
        ActionKind::Button,
    );
    input.bind(close, cancel);
    input
        .start_rebind(slot, RebindOptions::part(Part::Main))
        .expect("listening");
    input.update(TICK);
    key(&mut input, KeyCode::Escape, true);
    input.update(TICK);
    assert!(!input.is_rebinding());
    assert!(matches!(input.notices(), [Notice::RebindCancelled { .. }]));
    // Still held, the key that cancelled does nothing until let go.
    input.update(TICK);
    assert!(!input.held(P0, close));
    key(&mut input, KeyCode::Escape, false);
    input.update(TICK);
    key(&mut input, KeyCode::Escape, true);
    input.update(TICK);
    assert!(input.held(P0, close));
}

#[test]
fn cancelling_a_rebind_by_code_ignores_what_is_held_until_it_is_let_go() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    let other = input.add_action(
        input.find_map("game").expect("map"),
        "other",
        ActionKind::Button,
    );
    input.bind(other, Bind::key(KeyCode::KeyQ));
    key(&mut input, KeyCode::KeyQ, true);
    input.update(TICK);
    input
        .start_rebind(slot, RebindOptions::part(Part::Main))
        .expect("listening");
    input.cancel_rebind();
    assert!(!input.is_rebinding());
    input.update(TICK);
    assert!(
        !input.held(P0, other),
        "held through the rebind, so ignored"
    );
    key(&mut input, KeyCode::KeyQ, false);
    input.update(TICK);
    key(&mut input, KeyCode::KeyQ, true);
    input.update(TICK);
    assert!(input.held(P0, other));
    // Cancelling with nothing listening is harmless.
    input.cancel_rebind();
}

#[test]
fn a_rebind_names_what_it_cannot_do_and_conflicts_for_nothing_are_empty() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    assert_eq!(
        input.start_rebind(slot, RebindOptions::part(Part::X)),
        Err(RebindError::NoSuchPart)
    );
    let missing = BindingRef { action, index: 7 };
    assert_eq!(
        input.start_rebind(missing, RebindOptions::default()),
        Err(RebindError::NoSuchBinding)
    );
    assert_eq!(
        input
            .conflicts(missing, Part::Main, Control::Key(KeyCode::Space))
            .len(),
        0
    );
    assert!(!input.is_rebinding());
    assert!(input.is_default(missing), "nothing to differ from");
}

#[test]
fn resetting_puts_a_binding_an_action_or_everything_back() {
    let mut input = Input::new();
    let map = input.add_map("game", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    let first = input.bind(jump, Bind::key(KeyCode::Space));
    let second = input.bind(jump, Bind::key(KeyCode::KeyJ));
    let shoot = input.bind(fire, Bind::key(KeyCode::KeyF));
    let original = input.save_bindings();
    let change = |input: &mut Input| {
        for (slot, code) in [
            (first, KeyCode::KeyX),
            (second, KeyCode::KeyY),
            (shoot, KeyCode::KeyZ),
        ] {
            input
                .rebind(slot, Part::Main, Control::Key(code))
                .expect("rebinds");
        }
    };

    change(&mut input);
    assert!(!input.is_default(first) && !input.is_default(shoot));
    input.reset_binding(first);
    assert!(input.is_default(first) && !input.is_default(second) && !input.is_default(shoot));

    change(&mut input);
    input.reset_action(jump);
    assert!(input.is_default(first) && input.is_default(second) && !input.is_default(shoot));

    change(&mut input);
    input.reset_all();
    assert_eq!(input.save_bindings(), original);

    // Resetting what is not there changes nothing.
    let (bad_map, bad_action) = foreign_handles();
    let _ = bad_map;
    input.reset_action(bad_action);
    input.reset_binding(BindingRef {
        action: bad_action,
        index: 0,
    });
    assert_eq!(input.save_bindings(), original);
}

#[test]
fn a_text_file_with_a_fault_names_the_line_and_what_is_wrong() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    input.bind(action, Bind::key(KeyCode::Space));
    let cases = [
        (
            "game/act#0 key:Space",
            BindingTextFault::MissingEquals,
            "no '='",
        ),
        (
            "game/act = key:Space",
            BindingTextFault::BadTarget,
            "map/action#position",
        ),
        (
            "game/act#0 = banana",
            BindingTextFault::BadSource,
            "cannot be read",
        ),
        (
            "game/act#0 = x + y + z + banana",
            BindingTextFault::TooManyModifiers,
            "more than two modifiers",
        ),
    ];
    for (line, fault, words) in cases {
        let error = input
            .load_bindings(&format!("# comment\n\n{line}\n"))
            .expect_err(line);
        assert_eq!((error.line, error.fault), (3, fault), "{line}");
        let shown = error.to_string();
        assert!(
            shown.starts_with("binding file line 3 ") && shown.contains(words),
            "{shown}"
        );
    }
    assert_eq!(input.save_bindings(), "game/act#0 = key:Space\n");
}

#[test]
fn a_binding_file_can_carry_chords_and_passes_over_what_this_build_lacks() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    input.bind(action, Bind::key(KeyCode::KeyS));
    let report = input
        .load_bindings(
            "\u{feff}game/act#0 = key:ControlLeft + key:ShiftLeft + key:KeyS\n\
             game/act#0 = key:ControlLeft + key:Teleport + key:KeyS\n\
             game/act#0 = a:b + c:d + e:f + key:KeyS\n\
             game/act#5 = key:KeyS\n\
             other/act#0 = key:KeyS\n",
        )
        .expect("well formed");
    assert_eq!((report.applied, report.skipped), (1, 4));
    assert_eq!(
        input.save_bindings(),
        "game/act#0 = key:ControlLeft + key:ShiftLeft + key:KeyS\n"
    );
    assert_eq!(
        input.save_changed_bindings(),
        "game/act#0 = key:ControlLeft + key:ShiftLeft + key:KeyS\n"
    );
}

#[test]
fn a_processor_added_to_an_action_shapes_what_it_reads() {
    let (mut input, _, steer) = one_action(ActionKind::Axis1);
    input.bind(steer, Bind::keys1(KeyCode::KeyA, KeyCode::KeyD));
    input.add_processor(steer, renew_input::Processor::Invert);
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert_eq!(input.axis(P0, steer), -ONE);
}

#[test]
fn a_timed_out_rebind_with_no_cancel_control_still_reports_the_cancel() {
    let (mut input, _, action) = one_action(ActionKind::Button);
    let slot = input.bind(action, Bind::key(KeyCode::Space));
    let options = RebindOptions {
        cancel: None,
        timeout_ms: 10,
        ..RebindOptions::part(Part::Main)
    };
    input.start_rebind(slot, options).expect("listening");
    input.update(TICK);
    input.update(TICK);
    assert!(!input.is_rebinding());
    assert!(matches!(input.notices(), [Notice::RebindCancelled { .. }]));
}
