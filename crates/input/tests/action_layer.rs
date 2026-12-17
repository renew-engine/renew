//! The action layer driven by synthetic event streams: what a game sees
//! for what a player did, tick by tick.

use renew_event::{
    GamepadAxis, GamepadButton, GamepadEvent, GamepadId, GamepadInfo, KeyCode, PointerButton,
    WindowEvent,
};
use renew_input::q16::{self, HALF, ONE};
use renew_input::{
    ActionKind, Bind, BindingRef, CommandLayout, ConflictPolicy, Control, DeviceKind, Devices,
    Input, InputCommand, Interaction, MapConsume, Notice, Part, PlayerId, Processor, RebindOptions,
    RumbleEffect, Source, Stick,
};

/// Ten-millisecond ticks.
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

fn axis(input: &mut Input, pad: GamepadId, axis: GamepadAxis, value: f32) {
    input.gamepad_event(GamepadEvent::Axis { pad, axis, value });
}

/// The left stick read raw, without the dead zone `Bind::stick` starts
/// with: for tests about what happens to a value afterwards.
fn raw_stick() -> Bind {
    Bind::new(Source::Pair {
        x: Control::Axis(GamepadAxis::LeftStickX),
        y: Control::Axis(GamepadAxis::LeftStickY),
    })
}

fn ticks(input: &mut Input, count: usize) {
    for _ in 0..count {
        input.update(TICK);
    }
}

#[test]
fn four_keys_and_a_stick_drive_one_vector() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    input.bind(
        steer,
        Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD)
            .with(Processor::ClampMagnitude(ONE)),
    );
    input.bind(
        steer,
        Bind::stick(Stick::Left).with(Processor::RadialDeadZone {
            inner: q16::milli(200),
            outer: ONE,
        }),
    );

    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [ONE, 0]);
    assert_eq!(
        input.axis2_f32(P0, steer).map(f32::to_bits),
        [1.0f32.to_bits(), 0.0f32.to_bits()]
    );

    // Up as well: the diagonal is no longer than either key alone.
    key(&mut input, KeyCode::KeyW, true);
    input.update(TICK);
    let [x, y] = input.axis2(P0, steer);
    assert!((q16::length(x, y) - ONE).abs() <= 2, "{x} {y}");
    assert!(x > 0 && y > 0 && (x - y).abs() <= 1);

    // Opposite keys cancel.
    key(&mut input, KeyCode::KeyW, false);
    key(&mut input, KeyCode::KeyA, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, 0]);
    key(&mut input, KeyCode::KeyA, false);
    key(&mut input, KeyCode::KeyD, false);

    // A stick resting just off centre is inside the dead zone…
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.1);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, -0.1);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, 0]);
    // …and pushed 60% down it reads (0.6 - 0.2) / 0.8 = half.
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.0);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, -0.6);
    input.update(TICK);
    let [x, y] = input.axis2(P0, steer);
    assert_eq!(x, 0);
    assert!((y + HALF).abs() <= 4, "{y}");
    // Whichever binding is pushed furthest wins.
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [ONE, 0]);
}

#[test]
fn a_tap_between_two_ticks_is_one_tick_of_press() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::key(KeyCode::Space));
    input.bind(jump, Bind::pad(GamepadButton::South));

    key(&mut input, KeyCode::Space, true);
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);
    assert!(input.pressed(P0, jump) && input.held(P0, jump));
    assert_eq!(input.axis(P0, jump), ONE);
    input.update(TICK);
    assert!(!input.pressed(P0, jump) && !input.held(P0, jump) && input.released(P0, jump));
    input.update(TICK);
    assert!(!input.released(P0, jump));

    // A second control for an action already held is not a second press.
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump));
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(!input.pressed(P0, jump) && input.held(P0, jump));
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);
    assert!(input.held(P0, jump) && !input.released(P0, jump));
    assert_eq!(input.reading(P0, jump).held_micros, 2 * u64::from(TICK));

    // Losing focus lets go of the keyboard, not of the pad.
    key(&mut input, KeyCode::Space, true);
    input.window_event(WindowEvent::Focused(false));
    button(&mut input, PAD0, GamepadButton::South, false);
    ticks(&mut input, 2);
    assert!(!input.held(P0, jump));
}

#[test]
fn hold_tap_and_double_tap_share_a_key() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let interact = input.add_action(map, "interact", ActionKind::Button);
    let charge = input.add_action(map, "charge", ActionKind::Button);
    let dash = input.add_action(map, "dash", ActionKind::Button);
    input.bind(
        interact,
        Bind::key(KeyCode::KeyE).interact(Interaction::Tap { max_ms: 150 }),
    );
    input.bind(
        charge,
        Bind::key(KeyCode::KeyE).interact(Interaction::Hold { ms: 300 }),
    );
    input.bind(
        dash,
        Bind::key(KeyCode::KeyD).interact(Interaction::DoubleTap {
            max_tap_ms: 150,
            max_gap_ms: 200,
        }),
    );

    // A quick press: the tap fires on release, the hold never does.
    key(&mut input, KeyCode::KeyE, true);
    ticks(&mut input, 5);
    assert!(!input.pressed(P0, interact) && !input.held(P0, charge));
    key(&mut input, KeyCode::KeyE, false);
    input.update(TICK);
    assert!(input.pressed(P0, interact) && !input.pressed(P0, charge));

    // A long press: the hold fires at 300 ms, once, and the tap does not.
    key(&mut input, KeyCode::KeyE, true);
    let mut fired_on = Vec::new();
    for tick in 0..40 {
        input.update(TICK);
        if input.pressed(P0, charge) {
            fired_on.push(tick);
        }
        if tick == 15 {
            // Half way there: what a "hold to confirm" ring would draw.
            assert_eq!(input.reading(P0, charge).progress, HALF);
            assert!(!input.held(P0, charge));
        }
    }
    assert_eq!(fired_on, vec![30]);
    assert!(input.held(P0, charge));
    key(&mut input, KeyCode::KeyE, false);
    input.update(TICK);
    assert!(input.released(P0, charge) && !input.pressed(P0, interact));

    // Two quick presses dash; one press does not.
    key(&mut input, KeyCode::KeyD, true);
    ticks(&mut input, 3);
    key(&mut input, KeyCode::KeyD, false);
    ticks(&mut input, 5);
    assert!(!input.pressed(P0, dash));
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert!(input.pressed(P0, dash) && input.held(P0, dash));
    key(&mut input, KeyCode::KeyD, false);
    ticks(&mut input, 40);
    key(&mut input, KeyCode::KeyD, true);
    input.update(TICK);
    assert!(!input.pressed(P0, dash), "too slow to be a double tap");
}

#[test]
fn a_higher_map_hides_what_it_binds_from_the_maps_below() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let menu = input.add_map("menu", 10);
    let jump = input.add_action(gameplay, "jump", ActionKind::Button);
    let use_it = input.add_action(gameplay, "use", ActionKind::Button);
    let confirm = input.add_action(menu, "confirm", ActionKind::Button);
    input.bind(jump, Bind::key(KeyCode::Space));
    input.bind(use_it, Bind::key(KeyCode::Enter));
    input.bind(confirm, Bind::key(KeyCode::Enter));
    input.set_map_enabled(menu, false);

    // Menu closed: gameplay has Enter.
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, use_it) && !input.pressed(P0, confirm));
    key(&mut input, KeyCode::Enter, false);
    input.update(TICK);

    // Menu open: Enter is the menu's, Space is still gameplay's.
    input.set_map_enabled(menu, true);
    key(&mut input, KeyCode::Enter, true);
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(input.pressed(P0, confirm) && !input.held(P0, use_it));
    assert!(input.pressed(P0, jump));

    // A modal menu: nothing below it hears anything, and what was held
    // there is released.
    input.set_map_consume(menu, MapConsume::All);
    input.update(TICK);
    assert!(input.released(P0, jump) && !input.held(P0, jump));

    // Closing the menu with Enter still down must not "use" in gameplay.
    input.set_map_enabled(menu, false);
    input.suppress_held();
    input.update(TICK);
    assert!(!input.held(P0, use_it) && !input.held(P0, jump));
    key(&mut input, KeyCode::Enter, false);
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, use_it));

    // Priority can be changed: with gameplay on top, it keeps Enter.
    input.set_map_enabled(menu, true);
    input.set_map_consume(menu, MapConsume::Bound);
    input.set_map_priority(gameplay, 20);
    key(&mut input, KeyCode::Enter, false);
    input.update(TICK);
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, use_it) && !input.pressed(P0, confirm));
}

#[test]
fn a_control_already_down_does_not_fire_what_starts_listening_to_it() {
    let mut input = Input::new();
    let gameplay = input.add_map("gameplay", 0);
    let menu = input.add_map("menu", 10);
    let use_it = input.add_action(gameplay, "use", ActionKind::Button);
    let hold_it = input.add_action(gameplay, "hold", ActionKind::Button);
    let crouch = input.add_action(gameplay, "crouch", ActionKind::Button);
    let confirm = input.add_action(menu, "confirm", ActionKind::Button);
    input.bind(use_it, Bind::key(KeyCode::Enter));
    input.bind(
        hold_it,
        Bind::key(KeyCode::Enter).interact(Interaction::Hold { ms: 30 }),
    );
    input.bind(
        crouch,
        Bind::key(KeyCode::KeyC).interact(Interaction::Toggle),
    );
    input.bind(confirm, Bind::key(KeyCode::Enter));

    // Crouch is a switch: on with one press, and it stays on.
    key(&mut input, KeyCode::KeyC, true);
    input.update(TICK);
    key(&mut input, KeyCode::KeyC, false);
    ticks(&mut input, 3);
    assert!(input.held(P0, crouch));

    // Enter confirms in the menu and the game closes the menu at once,
    // with Enter still down and without telling the layer anything.
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, confirm) && !input.held(P0, use_it));
    input.set_map_enabled(menu, false);
    ticks(&mut input, 6);
    // Gameplay can see that Enter is down, but it was not pressed for
    // gameplay: nothing fires, and the hold never starts.
    assert!(input.held(P0, use_it), "state passes");
    assert!(
        !input.held(P0, hold_it),
        "a pattern needs a press of its own"
    );
    key(&mut input, KeyCode::Enter, false);
    input.update(TICK);
    assert!(input.released(P0, use_it));
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, use_it), "a new press is a press");
    key(&mut input, KeyCode::Enter, false);
    input.update(TICK);

    // Opening the menu again switches crouch off rather than leaving it
    // latched behind the menu; a key pressed on the very tick a map is
    // enabled is a press for that map.
    input.set_map_consume(menu, MapConsume::All);
    input.set_map_enabled(menu, true);
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert!(input.pressed(P0, confirm));
    assert!(input.released(P0, crouch) && !input.held(P0, crouch));
}

#[test]
fn two_players_share_one_keyboard_through_binding_groups() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    let left_keys = input.bind(
        steer,
        Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD).group(0),
    );
    let right_keys = input.bind(
        steer,
        Bind::keys2(
            KeyCode::ArrowUp,
            KeyCode::ArrowDown,
            KeyCode::ArrowLeft,
            KeyCode::ArrowRight,
        )
        .group(1),
    );
    input.bind(steer, raw_stick());
    let fire_left = input.bind(fire, Bind::key(KeyCode::Space).group(0));
    input.bind(fire, Bind::key(KeyCode::Enter).group(1));
    input.assign(P0, Devices::KeyboardMouse);
    input.set_groups(P0, 0b01);
    let p1 = input.add_player(Devices::KeyboardMouse);
    input.set_groups(p1, 0b10);

    key(&mut input, KeyCode::KeyW, true);
    key(&mut input, KeyCode::ArrowLeft, true);
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert_eq!(input.axis2(P0, steer), [0, ONE]);
    assert_eq!(input.axis2(p1, steer), [-ONE, 0]);
    assert!(input.pressed(p1, fire) && !input.held(P0, fire));

    // Each player is shown their own keys, and keys in groups no one
    // player reads together do not conflict.
    assert_eq!(
        input.prompt_for(P0, steer).map(|bind| bind.source),
        input.binding(left_keys).map(|bind| bind.source)
    );
    assert_eq!(
        input.prompt_for(p1, steer).map(|bind| bind.source),
        input.binding(right_keys).map(|bind| bind.source)
    );
    assert_eq!(
        input
            .conflicts(fire_left, Part::Main, Control::Key(KeyCode::Enter))
            .len(),
        0
    );
    assert_eq!(
        input
            .conflicts(fire_left, Part::Main, Control::Key(KeyCode::KeyW))
            .len(),
        1
    );
}

#[test]
fn a_chord_takes_its_key_from_the_plain_binding() {
    let mut input = Input::new();
    let map = input.add_map("editor", 0);
    let back = input.add_action(map, "back", ActionKind::Button);
    let save = input.add_action(map, "save", ActionKind::Button);
    let save_as = input.add_action(map, "save_as", ActionKind::Button);
    let ctrl = Control::Key(KeyCode::ControlLeft);
    let shift = Control::Key(KeyCode::ShiftLeft);
    input.bind(back, Bind::key(KeyCode::KeyS));
    input.bind(save, Bind::key(KeyCode::KeyS).modifier(ctrl));
    input.bind(
        save_as,
        Bind::key(KeyCode::KeyS).modifier(ctrl).modifier(shift),
    );

    key(&mut input, KeyCode::KeyS, true);
    input.update(TICK);
    assert!(input.pressed(P0, back) && !input.held(P0, save));
    key(&mut input, KeyCode::KeyS, false);
    input.update(TICK);

    key(&mut input, KeyCode::ControlLeft, true);
    key(&mut input, KeyCode::KeyS, true);
    input.update(TICK);
    assert!(input.pressed(P0, save));
    assert!(!input.held(P0, back) && !input.held(P0, save_as));
    key(&mut input, KeyCode::KeyS, false);
    input.update(TICK);

    key(&mut input, KeyCode::ShiftLeft, true);
    key(&mut input, KeyCode::KeyS, true);
    input.update(TICK);
    assert!(input.pressed(P0, save_as));
    assert!(!input.held(P0, save) && !input.held(P0, back));

    // Letting go of the modifiers first, with S still down, must not
    // fire the smaller chord or the plain key on the way out.
    key(&mut input, KeyCode::ShiftLeft, false);
    input.update(TICK);
    assert!(!input.pressed(P0, save) && !input.pressed(P0, back));
    key(&mut input, KeyCode::ControlLeft, false);
    input.update(TICK);
    assert!(!input.pressed(P0, back) && !input.pressed(P0, save));
    assert!(input.held(P0, back), "S is down, and that much is true");
}

#[test]
fn the_pointer_position_is_a_value_and_any_press_is_reported() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let aim = input.add_action(map, "aim", ActionKind::Axis2);
    input.bind(aim, Bind::pointer_position());
    assert_eq!(input.any_pressed(P0), None);

    input.window_event(WindowEvent::PointerMoved { x: 640.0, y: 360.5 });
    input.update(TICK);
    assert_eq!(
        input.axis2(P0, aim),
        [q16::from_int(640), q16::from_int(360) + HALF]
    );
    // A position stays where it is; it is not a per-tick movement.
    input.update(TICK);
    assert_eq!(input.axis2(P0, aim)[0], q16::from_int(640));
    assert_eq!(input.any_pressed(P0), None, "moving is not pressing");

    // "Press any button": the control that went down, bound or not, for
    // the one tick it went down in.
    button(&mut input, PAD0, GamepadButton::North, true);
    input.update(TICK);
    assert_eq!(
        input.any_pressed(P0),
        Some(Control::Pad(GamepadButton::North))
    );
    input.update(TICK);
    assert_eq!(input.any_pressed(P0), None);
    // Only on the player's own devices.
    input.assign(P0, Devices::KeyboardMouse);
    button(&mut input, PAD0, GamepadButton::East, true);
    key(&mut input, KeyCode::Enter, true);
    input.update(TICK);
    assert_eq!(input.any_pressed(P0), Some(Control::Key(KeyCode::Enter)));
}

#[test]
fn a_trigger_resting_on_its_press_point_does_not_chatter() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    input.bind(fire, Bind::axis(GamepadAxis::RightTrigger));
    let mut presses = 0;
    // Wobbling either side of half: one press, held throughout.
    for value in [0.2, 0.51, 0.49, 0.52, 0.48, 0.5, 0.45] {
        axis(&mut input, PAD0, GamepadAxis::RightTrigger, value);
        input.update(TICK);
        presses += u32::from(input.pressed(P0, fire));
    }
    assert_eq!(presses, 1);
    assert!(input.held(P0, fire));
    // Let go past three quarters of the press point: released.
    axis(&mut input, PAD0, GamepadAxis::RightTrigger, 0.3);
    input.update(TICK);
    assert!(input.released(P0, fire));
}

#[test]
fn a_buffered_press_is_taken_once_within_its_time() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::key(KeyCode::Space));
    input.set_buffer(jump, 100);

    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    key(&mut input, KeyCode::Space, false);
    // Still in the air for 80 ms; the game does not ask yet.
    ticks(&mut input, 8);
    assert!(!input.pressed(P0, jump) && input.buffered(P0, jump));
    assert!(
        input.take_buffered(P0, jump),
        "the early press still counts"
    );
    assert!(!input.take_buffered(P0, jump), "and counts once");

    // A press that waits too long is gone.
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    key(&mut input, KeyCode::Space, false);
    ticks(&mut input, 12);
    assert!(!input.take_buffered(P0, jump));

    // With no buffer, a firing can be taken on its own tick only.
    input.set_buffer(jump, 0);
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(input.take_buffered(P0, jump));
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);
    key(&mut input, KeyCode::Space, true);
    ticks(&mut input, 2);
    assert!(!input.take_buffered(P0, jump));
}

/// A small layer to rebind: four actions with one binding each, in the
/// order jump, fire, move, look.
fn rebindable() -> (Input, [BindingRef; 4]) {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    let fire = input.add_action(map, "fire", ActionKind::Button);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    let look = input.add_action(map, "look", ActionKind::Axis1);
    let bindings = [
        input.bind(jump, Bind::key(KeyCode::Space)),
        input.bind(fire, Bind::key(KeyCode::KeyF)),
        input.bind(
            steer,
            Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD),
        ),
        input.bind(look, Bind::axis(GamepadAxis::RightStickX)),
    ];
    (input, bindings)
}

const DEFAULTS: &str = concat!(
    "gameplay/jump#0 = key:Space
",
    "gameplay/fire#0 = key:KeyF
",
    "gameplay/move#0 = axis2(key:KeyW, key:KeyS, key:KeyA, key:KeyD)
",
    "gameplay/look#0 = axis:RightStickX
",
);

#[test]
fn rebinding_listens_for_the_next_control_and_handles_conflicts() {
    let (mut input, [jump_key, fire_key, ..]) = rebindable();
    let jump = jump_key.action;

    // Listen for jump's new key. Enter opened the prompt and is still
    // down: it must not be the answer.
    key(&mut input, KeyCode::Enter, true);
    input
        .start_rebind(jump_key, RebindOptions::default())
        .unwrap();
    input.update(TICK);
    assert!(input.is_rebinding());
    key(&mut input, KeyCode::Enter, false);
    key(&mut input, KeyCode::KeyJ, true);
    input.update(TICK);
    assert!(!input.is_rebinding());
    assert_eq!(
        input.notices(),
        &[Notice::Rebound {
            binding: jump_key,
            part: Part::Main,
            control: Control::Key(KeyCode::KeyJ),
            conflicts: 0
        }]
    );
    // J is still down from answering: it does not jump until pressed anew.
    input.update(TICK);
    assert!(!input.held(P0, jump));
    key(&mut input, KeyCode::KeyJ, false);
    input.update(TICK);
    key(&mut input, KeyCode::KeyJ, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump));
    key(&mut input, KeyCode::KeyJ, false);
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(!input.held(P0, jump), "the old key no longer jumps");
    key(&mut input, KeyCode::Space, false);
    input.update(TICK);

    // F is fire's: refusing keeps jump as it was and says why.
    let refuse = RebindOptions {
        conflicts: ConflictPolicy::Refuse,
        ..RebindOptions::default()
    };
    assert_eq!(
        input
            .conflicts(jump_key, Part::Main, Control::Key(KeyCode::KeyF))
            .iter()
            .map(|conflict| conflict.binding)
            .collect::<Vec<_>>(),
        vec![fire_key]
    );
    input.start_rebind(jump_key, refuse).unwrap();
    input.update(TICK);
    key(&mut input, KeyCode::KeyF, true);
    input.update(TICK);
    key(&mut input, KeyCode::KeyF, false);
    assert!(matches!(
        input.notices(),
        [Notice::RebindRefused { conflicts: 1, .. }]
    ));
    assert_eq!(
        input.binding(jump_key).map(|bind| bind.source),
        Some(Source::Control(Control::Key(KeyCode::KeyJ)))
    );
    // Swapping trades the two.
    let swap = RebindOptions {
        conflicts: ConflictPolicy::Swap,
        ..RebindOptions::default()
    };
    input.start_rebind(jump_key, swap).unwrap();
    input.update(TICK);
    key(&mut input, KeyCode::KeyF, true);
    input.update(TICK);
    key(&mut input, KeyCode::KeyF, false);
    assert_eq!(
        input.binding(fire_key).map(|bind| bind.source),
        Some(Source::Control(Control::Key(KeyCode::KeyJ)))
    );
}

#[test]
fn rebinding_hears_a_stick_as_a_direction_and_an_axis_as_an_axis() {
    let (mut input, [jump_key, fire_key, steer_keys, look_axis]) = rebindable();
    // One part of a composite, answered from a pad: a pushed stick is a
    // direction. Escape abandons, and a whole axis only hears axes.
    input
        .start_rebind(steer_keys, RebindOptions::part(Part::Up))
        .unwrap();
    input.update(TICK);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, 0.9);
    input.update(TICK);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, 0.0);
    assert_eq!(
        input
            .binding(steer_keys)
            .and_then(|bind| bind.source.get(Part::Up)),
        Some(Control::AxisPositive(GamepadAxis::LeftStickY))
    );
    input
        .start_rebind(look_axis, RebindOptions::default())
        .unwrap();
    input.update(TICK);
    key(&mut input, KeyCode::KeyQ, true);
    input.update(TICK);
    assert!(input.is_rebinding(), "a key cannot stand in for an axis");
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, -1.0);
    input.update(TICK);
    assert_eq!(
        input.binding(look_axis).map(|bind| bind.source),
        Some(Source::Control(Control::Axis(GamepadAxis::LeftStickX)))
    );
    input
        .start_rebind(fire_key, RebindOptions::default())
        .unwrap();
    input.update(TICK);
    key(&mut input, KeyCode::Escape, true);
    input.update(TICK);
    assert!(
        input
            .notices()
            .iter()
            .any(|notice| matches!(notice, Notice::RebindCancelled { .. }))
    );
    assert!(
        input
            .start_rebind(jump_key, RebindOptions::part(Part::Up))
            .is_err()
    );
}

#[test]
fn bindings_reset_to_their_defaults_and_survive_text() {
    let (mut input, [jump_key, fire_key, steer_keys, look_axis]) = rebindable();
    assert_eq!(input.save_bindings(), DEFAULTS);
    assert_eq!(input.save_changed_bindings(), "");
    input
        .rebind(jump_key, Part::Main, Control::Key(KeyCode::KeyF))
        .unwrap();
    input
        .rebind(fire_key, Part::Main, Control::Key(KeyCode::KeyJ))
        .unwrap();
    input
        .rebind(
            steer_keys,
            Part::Up,
            Control::AxisPositive(GamepadAxis::LeftStickY),
        )
        .unwrap();
    input
        .rebind(
            look_axis,
            Part::Main,
            Control::Axis(GamepadAxis::LeftStickX),
        )
        .unwrap();
    assert!(
        input
            .rebind(look_axis, Part::Left, Control::Key(KeyCode::KeyQ))
            .is_err()
    );

    // The changed bindings as text, into a fresh layer, and back out.
    let changed = input.save_changed_bindings();
    assert_eq!(changed.lines().count(), 4);
    let everything = input.save_bindings();
    input.reset_binding(jump_key);
    assert!(input.is_default(jump_key) && !input.is_default(fire_key));
    input.reset_all();
    assert_eq!(input.save_bindings(), DEFAULTS);
    let report = input
        .load_bindings(&format!("# saved\n\n{changed}other/gone#0 = key:KeyZ\n"))
        .unwrap();
    assert_eq!((report.applied, report.skipped), (4, 1));
    assert_eq!(input.save_bindings(), everything);
    // A line that cannot be read changes nothing.
    let error = input
        .load_bindings("gameplay/jump#0 = key:Space\ngameplay/fire#0 = key Nope\n")
        .unwrap_err();
    assert_eq!(error.line, 2);
    assert_eq!(input.save_bindings(), everything);
    // A control this build does not know, from a newer build's file, is
    // passed over and the rest still loads.
    let report = input
        .load_bindings("\u{feff}# newer\ngameplay/fire#0 = key:NoSuchKeyYet\n")
        .unwrap();
    assert_eq!((report.applied, report.skipped), (0, 1));
    assert_eq!(input.save_bindings(), everything);
    // Chords are written modifiers first.
    input
        .set_modifiers(
            BindingRef {
                action: jump_key.action,
                index: 0,
            },
            [Some(Control::Key(KeyCode::ControlLeft)), None],
        )
        .unwrap();
    assert!(
        input
            .save_changed_bindings()
            .starts_with("gameplay/jump#0 = key:ControlLeft + key:KeyF\n")
    );
}

#[test]
fn players_read_their_own_devices_and_the_layer_knows_which_is_in_use() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::key(KeyCode::Space));
    input.bind(jump, Bind::pad(GamepadButton::South));

    // One player with the whole machine: prompts follow the device used.
    assert_eq!(input.last_device(P0), DeviceKind::KeyboardMouse);
    assert_eq!(
        input
            .prompt(jump, DeviceKind::KeyboardMouse)
            .map(|bind| bind.source),
        Some(Source::Control(Control::Key(KeyCode::Space)))
    );
    assert_eq!(
        input
            .prompt(jump, DeviceKind::Pad(PAD0))
            .map(|bind| bind.source),
        Some(Source::Control(Control::Pad(GamepadButton::South)))
    );
    input.gamepad_event(GamepadEvent::Connected {
        pad: PAD0,
        info: GamepadInfo::default(),
    });
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump));
    assert_eq!(
        input.notices(),
        &[Notice::DeviceChanged {
            player: P0,
            device: DeviceKind::Pad(PAD0)
        }]
    );
    button(&mut input, PAD0, GamepadButton::South, false);
    // A bumped mouse does not take the prompts back; a click does.
    input.window_event(WindowEvent::PointerMotion { dx: 2.0, dy: 1.0 });
    input.update(TICK);
    assert_eq!(input.last_device(P0), DeviceKind::Pad(PAD0));
    input.window_event(WindowEvent::PointerButton {
        button: PointerButton::Left,
        pressed: true,
    });
    input.update(TICK);
    assert_eq!(input.last_device(P0), DeviceKind::KeyboardMouse);

    // Two players on one machine. Player 0 keeps the keyboard; whoever
    // presses a button on an unclaimed pad is asking to join.
    input.assign(P0, Devices::KeyboardMouse);
    assert_eq!(input.join_request(), None);
    let pad1 = GamepadId(1);
    button(&mut input, pad1, GamepadButton::Start, true);
    input.update(TICK);
    let request = input.join_request();
    assert_eq!(request, Some(Devices::Pad(pad1)));
    let p1 = input.add_player(request.unwrap_or(Devices::None));
    button(&mut input, pad1, GamepadButton::Start, false);
    input.update(TICK);
    assert_eq!(input.join_request(), None);

    button(&mut input, pad1, GamepadButton::South, true);
    input.update(TICK);
    assert!(input.pressed(p1, jump) && !input.held(P0, jump));
    key(&mut input, KeyCode::Space, true);
    input.update(TICK);
    assert!(input.pressed(P0, jump) && !input.pressed(p1, jump));
    assert!(input.held(p1, jump));
    // The other pad belongs to nobody yet.
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    assert_eq!(input.join_request(), Some(Devices::Pad(PAD0)));

    // Maps can be switched per player.
    input.set_map_enabled_for(p1, map, false);
    input.update(TICK);
    assert!(input.released(p1, jump) && input.held(P0, jump));
}

#[test]
fn the_tick_command_packs_what_the_simulation_needs() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    let quick = input.add_action(map, "quick", ActionKind::Button);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    let throttle = input.add_action(map, "throttle", ActionKind::Axis1);
    let look = input.add_action(map, "look", ActionKind::Axis2);
    input.bind(jump, Bind::key(KeyCode::Space));
    input.bind(
        quick,
        Bind::key(KeyCode::KeyQ).interact(Interaction::Tap { max_ms: 200 }),
    );
    input.bind(steer, raw_stick());
    input.bind(throttle, Bind::axis(GamepadAxis::RightTrigger));
    input.bind(look, Bind::mouse_motion().with(Processor::InvertY));
    let layout = CommandLayout::new()
        .button(jump)
        .button(quick)
        .axis2(steer)
        .axis(throttle)
        .axis2_ranged(look, q16::from_int(512));
    assert_eq!(layout.dropped(), 0);

    key(&mut input, KeyCode::Space, true);
    key(&mut input, KeyCode::KeyQ, true);
    axis(&mut input, PAD0, GamepadAxis::LeftStickX, -1.0);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, 0.25);
    axis(&mut input, PAD0, GamepadAxis::RightTrigger, 0.5);
    input.window_event(WindowEvent::PointerMotion { dx: 64.0, dy: 32.0 });
    input.update(TICK);
    let first = input.command(P0, &layout, 7);
    assert_eq!(first.tick, 7);
    assert_eq!(first.buttons, 0b01);
    assert_eq!(first.axes, [-32_767, 8_192, 16_384, 4_096, -2_048, 0, 0, 0]);

    // The bytes are the command; a simulation reads the same values back
    // on any machine.
    let wire = first.to_bytes();
    assert_eq!(wire.len(), InputCommand::BYTES);
    let read = InputCommand::from_bytes(&wire);
    assert_eq!(read, first);
    assert!(layout.held(&read, jump) && !layout.held(&read, quick));
    // Sixteen bits of a range: within a step of what went in.
    let near = |got: i32, want: i32, step: i32| (got - want).abs() <= step;
    let [x, y] = layout.axis2_value(&read, steer);
    assert!(near(x, -ONE, 2) && near(y, ONE / 4, 2), "{x} {y}");
    assert!(near(layout.axis_value(&read, throttle), HALF, 2));
    let [x, y] = layout.axis2_value(&read, look);
    assert!(
        near(x, q16::from_int(64), 1024) && near(y, -q16::from_int(32), 1024),
        "{x} {y}"
    );

    // A tap is never "held", but its tick still carries its bit, and the
    // press edge is the difference between two commands.
    key(&mut input, KeyCode::KeyQ, false);
    input.update(TICK);
    let second = input.command(P0, &layout, 8);
    assert!(layout.pressed(&second, &first, quick));
    assert!(!layout.pressed(&second, &first, jump) && layout.held(&second, jump));
    assert_eq!(
        layout.axis2_value(&second, look),
        [0, 0],
        "motion is per tick"
    );

    // The same events produce the same bytes: nothing else is an input.
    let replay = |events: &[(KeyCode, bool)]| {
        let mut input = Input::new();
        let map = input.add_map("gameplay", 0);
        let jump = input.add_action(map, "jump", ActionKind::Button);
        input.bind(jump, Bind::key(KeyCode::Space));
        let layout = CommandLayout::new().button(jump);
        let mut bytes = Vec::new();
        for (tick, (code, pressed)) in (0u32..).zip(events) {
            key(&mut input, *code, *pressed);
            input.update(TICK);
            bytes.extend(input.command(P0, &layout, tick).to_bytes());
        }
        bytes
    };
    let events = [
        (KeyCode::Space, true),
        (KeyCode::KeyA, true),
        (KeyCode::Space, false),
    ];
    assert_eq!(replay(&events), replay(&events));
}

#[test]
fn the_digest_follows_state_and_nothing_else() {
    let build = || {
        let mut input = Input::new();
        let map = input.add_map("gameplay", 0);
        let jump = input.add_action(map, "jump", ActionKind::Button);
        let charge = input.add_action(map, "charge", ActionKind::Button);
        input.bind(jump, Bind::key(KeyCode::Space));
        input.bind(
            charge,
            Bind::key(KeyCode::KeyE).interact(Interaction::Hold { ms: 100 }),
        );
        (input, jump)
    };
    let (mut first, jump) = build();
    let (mut second, _) = build();
    assert_eq!(first.digest(), second.digest());

    // The same calls keep two layers in step, tick after tick.
    for layer in [&mut first, &mut second] {
        key(layer, KeyCode::KeyE, true);
        layer.update(TICK);
        layer.update(TICK);
    }
    assert_eq!(first.digest(), second.digest());

    // Anything that changes what happens next changes the digest: a key
    // not yet ticked, a hold timer one tick further on, a binding.
    let before = first.digest();
    key(&mut first, KeyCode::Space, true);
    assert_ne!(first.digest(), before, "raw device state counts");
    key(&mut second, KeyCode::Space, true);
    first.update(TICK);
    assert_ne!(first.digest(), second.digest(), "timers count");
    second.update(TICK);
    assert_eq!(first.digest(), second.digest());
    let binding = BindingRef {
        action: jump,
        index: 0,
    };
    first
        .rebind(binding, Part::Main, Control::Key(KeyCode::KeyJ))
        .unwrap();
    assert_ne!(first.digest(), second.digest(), "bindings count");
    // Reading does not.
    let before = second.digest();
    let _ = (
        second.pressed(P0, jump),
        second.notices(),
        second.join_request(),
    );
    assert_eq!(second.digest(), before);
}

#[test]
fn a_packed_command_is_a_handful_of_bytes_and_reads_back_the_same() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let steer = input.add_action(map, "move", ActionKind::Axis2);
    let aim = input.add_action(map, "aim", ActionKind::Axis1);
    let charge = input.add_action(map, "charge", ActionKind::Axis1);
    let buttons: Vec<_> = [
        "kick", "chip", "tackle", "grab", "sprint", "flop", "taunt", "call", "up",
    ]
    .iter()
    .map(|name| input.add_action(map, name, ActionKind::Button))
    .collect();
    input.bind(steer, raw_stick());
    input.bind(aim, Bind::axis(GamepadAxis::RightStickX));
    input.bind(charge, Bind::axis(GamepadAxis::RightTrigger));
    input.bind(buttons[0], Bind::pad(GamepadButton::West));
    input.bind(buttons[8], Bind::pad(GamepadButton::South));
    let mut layout = CommandLayout::new()
        .axis2(steer)
        .coarse()
        .axis(charge)
        .coarse()
        .axis(aim);
    for action in &buttons {
        layout = layout.button(*action);
    }
    // Two coarse stick axes, a coarse trigger, a fine aim, nine buttons.
    assert_eq!(layout.packed_len(), 2 + 1 + 2 + 2);

    axis(&mut input, PAD0, GamepadAxis::LeftStickX, 0.37);
    axis(&mut input, PAD0, GamepadAxis::LeftStickY, -1.0);
    axis(&mut input, PAD0, GamepadAxis::RightStickX, -0.123);
    axis(&mut input, PAD0, GamepadAxis::RightTrigger, 0.8);
    button(&mut input, PAD0, GamepadButton::West, true);
    button(&mut input, PAD0, GamepadButton::South, true);
    input.update(TICK);
    let command = input.command(P0, &layout, 41);
    assert_eq!(command.buttons, 0b1_0000_0001);

    let mut wire = Vec::new();
    layout.pack(&command, &mut wire);
    assert_eq!(wire.len(), layout.packed_len());
    // What arrives is exactly what was sent, coarse axes included: the
    // command already carried the values a receiver can reconstruct.
    assert_eq!(layout.unpack(&wire, 41), Some(command));
    let [x, y] = layout.axis2_value(&command, steer);
    assert!(
        (x - q16::milli(370)).abs() < ONE / 127 && y == -ONE,
        "{x} {y}"
    );

    // The wrong length is refused; stray button bits are dropped.
    assert_eq!(layout.unpack(&wire[1..], 41), None);
    wire[1] |= 0x80;
    assert_eq!(
        layout.unpack(&wire, 41).map(|read| read.buttons),
        Some(command.buttons)
    );
}

#[test]
fn rumble_goes_to_the_pad_the_player_is_holding() {
    let mut input = Input::new();
    let map = input.add_map("gameplay", 0);
    let jump = input.add_action(map, "jump", ActionKind::Button);
    input.bind(jump, Bind::pad(GamepadButton::South));
    let mut requests = Vec::new();
    let thud = RumbleEffect::Decay {
        low: 60_000,
        high: 20_000,
        ms: 40,
    };

    // On the keyboard: the effect plays out and nothing is asked for.
    input.rumble(P0, thud);
    ticks(&mut input, 6);
    input.drain_rumble(&mut requests);
    assert!(requests.is_empty(), "{requests:?}");

    // Pick up pad 1: the next effect goes there, dies away, and stops.
    let pad = GamepadId(1);
    button(&mut input, pad, GamepadButton::South, true);
    input.update(TICK);
    input.rumble(P0, thud);
    for _ in 0..6 {
        ticks(&mut input, 1);
        input.drain_rumble(&mut requests);
    }
    assert!(requests.iter().all(|request| request.pad == pad));
    assert_eq!((requests[0].low, requests[0].high), (60_000, 20_000));
    assert!(requests.windows(2).all(|pair| pair[1].low < pair[0].low));
    assert_eq!(requests.last().map(|request| request.duration_ms), Some(0));

    // Rumble turned off in the options: silence.
    requests.clear();
    input.set_rumble_scale(P0, 0);
    input.rumble(P0, thud);
    ticks(&mut input, 6);
    input.drain_rumble(&mut requests);
    assert!(requests.is_empty(), "{requests:?}");
}
