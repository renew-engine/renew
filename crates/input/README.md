# renew-input

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/input) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Keyboard, mouse and gamepad input mapped to named actions, so a game
asks "is the player jumping" and "which way are they steering" and this
crate answers from whatever device is bound.

Two things live here:

- **`Input`** — the action layer: maps of actions with buttons, axes and
  vectors, bound to keyboard, mouse and controllers, for one player or
  several.
- **`InputMap<A>`** — the original small map of keys and mouse buttons
  to a caller's own action type, with press and release edges. Unchanged,
  and still the right size for a tool or a sample.

## Contract

- **Nothing here reads a clock.** Time is whatever the caller passes to
  `Input::update`; the crate cannot behave differently on a slow frame.
- **Integer arithmetic only.** Every value is Q16.16 in an `i32` (`ONE` is
  65536), and every processor — dead zones, response curves, smoothing —
  is computed in integers. Floats enter and leave only by their bit
  pattern (`q16::from_f32`, `q16::to_f32`). The same events and the same
  tick durations give the same action state, bit for bit, on any machine.
- **Readings change only at `update`.** Feed events as they arrive; state
  moves once per tick.
- **A press is never lost.** A control pressed and released between two
  ticks counts as down for one tick. More than one change of a button
  between two ticks (two taps, or a held key let go and pressed again) is
  shown one change per tick on the ticks that follow, so every press
  fires; at most 64 changes wait, and past that each button takes the
  state it was last reported in.
- **Hostile numbers are sanitised.** Any event payload and any processor
  parameter is accepted: NaN reads as nought, infinities and values past
  the range saturate (a control's value is at most ±32767 in Q16.16, so
  mouse motion past 32767 counts in one tick reads as 32767), and dead
  zones with reversed or negative edges are read as stated on
  `Processor::AxialDeadZone`.
- **Order is defined.** No hash maps; maps are evaluated by priority and
  then by the order they were added, bindings in the order bound.
- **Unknown ids read as idle.** A stale `ActionId` or a `PlayerId` that
  does not exist never panics.

## The action layer

```rust
use renew_event::{GamepadButton, KeyCode};
use renew_input::{ActionKind, Bind, Input, PlayerId, Processor, Stick, q16};

let mut input = Input::new();                       // player 0 reads every device
let gameplay = input.add_map("gameplay", 0);
let jump = input.add_action(gameplay, "jump", ActionKind::Button);
let steer = input.add_action(gameplay, "move", ActionKind::Axis2);
input.bind(jump, Bind::key(KeyCode::Space));
input.bind(jump, Bind::pad(GamepadButton::South));
input.bind(steer, Bind::keys2(KeyCode::KeyW, KeyCode::KeyS, KeyCode::KeyA, KeyCode::KeyD)
    .with(Processor::ClampMagnitude(q16::ONE)));
input.bind(steer, Bind::stick(Stick::Left)        // starts with STICK_DEAD_ZONE;
    .with(Processor::RadialDeadZone { inner: q16::milli(200), outer: q16::milli(950) })); // this replaces it

// each tick: input.window_event(event); input.gamepad_event(event);
input.update(16_667);                                // microseconds
let player = PlayerId(0);
if input.pressed(player, jump) { /* … */ }
let [x, y] = input.axis2(player, steer);             // Q16.16
```

**Bindings.** A binding reads one control, two as the ends of an axis,
four as a vector, or two analog controls as a vector. Controls are keys,
mouse buttons, pointer motion, pointer position, the wheel and its two
directions (`WheelUp`, `WheelDown`: buttons pressed and released once per
notch, so three quick notches fire three times), controller buttons, controller axes,
half of a controller axis ("stick pushed up"), and `Control::Unbound`
(nothing). `KeyCode::Unidentified` — every key outside the vocabulary —
is not a control: it is never heard, bound from text or reported.
Several bindings on one action combine: a button is on while any is, an
axis takes whichever is pushed furthest. A stick is read from one
controller: a player on several pads gets the pad pushed furthest, not
a mix of their axes. `Bind::stick` starts with `STICK_DEAD_ZONE` (radial,
0.125 to 0.925), because platforms report sticks raw.

**Processors** shape a binding's value, or an action's after its
bindings combine: axial and radial dead zones (rescaled, so the value
still starts from nothing), scale, inversion, a response exponent applied
to the length, exponential smoothing with a time constant, normalise,
clamp, clamp-magnitude. A binding of keys and buttons counts as down
when they are, whatever its processors do to the value; an analog
binding is judged after its processors, so its dead zone decides.

**Tuning at run time.** `set_binding_processors`, `set_interaction`,
`set_press_point` and `set_action_processors` replace a binding's or an
action's shaping (a sensitivity slider, invert-Y, hold-or-toggle);
`unbind` leaves a binding reading nothing (`none` in text, each part
`none` in a composite) while keeping its place, and `reset_binding` brings
the default back. A stick binding keeps its default dead zone through
`set_binding_processors` unless the new list has a dead zone of its own,
so a sensitivity slider does not bring drift back. Tuning is the game's
setting to store; the binding text holds controls only.

**Interactions** decide when an action fires: `Press`, `Release`,
`Hold { ms }`, `Tap { max_ms }` (shorter than `max_ms`, so a tap and a
hold on one threshold never both fire), `DoubleTap { .. }`, `Toggle` (a
hold made into a switch), and `Repeat { delay_ms, interval_ms }` for a
held menu direction. Up to two
modifiers make a chord, and a control in use by a chord does not also
fire its plain binding. `reading().progress` is how far a hold has got.
An analog control counts as down from its press point (half by default)
until it falls back below three quarters of it, so a trigger resting on
the threshold does not chatter.

**Maps** are contexts. A higher-priority map sees input first and, by
default, hides every control it binds from the maps below
(`MapConsume::Bound`); `MapConsume::All` makes it modal. Hiding is per
control, not per binding: a vector whose up and down keys a ladder map
took still reads left and right; a chord's key is taken only while the
chord's modifiers are down; and a whole controller axis and its two
halves overlap (a menu bound to the stick hides "stick pushed right"
below it, and a menu bound to "pushed right" leaves "pushed left"). Maps
are enabled and disabled for everyone or per player.

**A control that was already down when a binding became able to read it
does not fire it.** When a map is enabled, or a chord above a key ends,
whatever is still held counts as held — a sprint key keeps sprinting —
but presses, holds, taps and repeats need a press of their own. A
pattern cut short by its map going away is cancelled, not completed.
The same holds for a player just added or reassigned: the button that
joined does not fire their actions. `suppress_held` goes further and
ignores everything that is down until it is released;
`suppress_held_on(devices)` does so for one player's devices only.

**Focus.** Losing focus releases the keyboard and mouse and, unless
`set_background_pads(true)`, the controllers, which then read as let go
until focus returns. What a controller reports meanwhile is still
followed, so a stick or button held through the change reads as held
again when focus returns, and whatever is down then counts as held but
fires nothing until it is pressed again. `release_pads` and
`release_all` let go of everything on demand. The platform layer drops
the presses the window system replays on focus gain for keys still held,
so a key held while focus returns is not down until it is pressed again
(a modifier held through the change included). Feed a frame's
`Focused(true)` before its controller events, or a button pressed in
that frame counts as held rather than pressed.

**Players.** `add_player(Devices::…)` and `assign` give a player the
keyboard and mouse, one controller, both, or everything. Two players on
one keyboard use binding groups: `Bind::group(n)` puts a binding in a
group and `set_groups(player, mask)` says which groups a player reads.
`join_request()` reports a press on a device nobody owns, and
`any_pressed(player)` the first control that went down this tick, bound
or not.
`last_device(player)` is the device in use, and a `Notice::DeviceChanged`
says when it changes, so prompts can switch glyphs; `prompt_for(player,
action)` is the binding to draw the glyph for. `Notice::DeviceLost` says
a controller a player relied on was disconnected.

**Buffering.** `set_buffer(action, ms)` remembers each firing;
`take_buffered` returns it once, any time within that window.

**Rebinding.** `start_rebind` listens for the next control (a key, a
button, the wheel turned, a pushed stick; for a part that holds a whole
analog control, a controller axis, a clear mouse movement or the wheel),
with a cancel control (heard only on the listened-to devices),
exclusions, a timeout and a conflict policy (allow, refuse, swap). A part
left unbound is judged analog or not by what it was first bound to. Only
players on the listened-to devices go quiet while it listens. `conflicts` lists who else uses a control (overlapping
controls count); `rebind` sets one directly; `reset_binding`,
`reset_action` and `reset_all` go back to what was first bound.

**Bindings as text.** `save_bindings`, `save_changed_bindings` and
`load_bindings` write and read one line per binding
(`gameplay/jump#0 = key:Space`). Only controls are stored; processors
and interactions stay in code. A file that cannot be parsed changes
nothing; a well-formed line that matches no binding, or names a control
this build does not know, is counted and skipped. A leading byte-order
mark is ignored, and map and action names are escaped (`%2F` for `/`), so
any name round-trips.

**The tick command.** `CommandLayout` assigns actions to the bits and
sixteen-bit axis slots of an `InputCommand` (tick, 32 button bits, 8
axes; 24 bytes little-endian). `Input::command` fills one after
`update`; the layout reads it back. It is the only thing a fixed-step
simulation, a replay, or a lockstep session needs of a player's input. A
button bit follows `pressed`: a control already down when its map was
enabled sets no bit until it is pressed again. Axes are quantised per
component, so a vector read from a peer's command can be up to √2 long;
clamp it in the simulation if its length matters. A layout holds 32
buttons and 8 axis slots; one more is a debug assertion.
`pack` and `unpack` are the wire form: only the bits and slots the
layout uses, and one byte instead of two for an axis marked `coarse()` —
a movement stick, an aim angle and nine buttons come to seven bytes.

**Digest.** `Input::digest()` is FNV-1a over everything that can affect
what the layer does next — bindings, device state, timers, smoothing
memory, buffers — fed field by field, integers little-endian at a stated
width, so the bytes do not depend on the machine or on what the standard
library's `Hash` happens to feed. Two layers given the same calls agree
on it.

**Rumble.** `rumble(player, RumbleEffect::{Constant, Pulse, Decay})`;
effects mix by maximum, scale by the player's intensity, and go to the
controller that player is holding, never to a disconnected one.
`drain_rumble` hands the resulting `RumbleRequest`s to whoever owns the
controllers; undrained, at most one request per pad waits.

## What it compiles against

`renew-event`, and nothing else: no windowing library, clock, filesystem
or thread can enter this crate's dependency graph. Reading devices and
driving motors is the platform crate's job; this crate consumes the
events it produces and emits the requests it carries out.

## Thread safety and ownership

No shared state, no interior mutability, no globals. An `Input` owns its
tables; it is `Send` and `Sync` and nothing synchronises because nothing
is shared. `update` allocates nothing once the scratch buffers have
grown to the size of the binding set.

## What is not here

- Touch and gestures as bindable controls; on-screen sticks.
- Keys outside the event vocabulary (media and language keys, F25 and
  beyond).
- Mouse motion past ±32767 counts in one tick (it saturates).
- Button glyphs or names for display — `Control`'s text form is for
  files, not for players.
- Per-player rebinding: players share one set of bindings and differ in
  devices, enabled maps and binding groups, so one player cannot rebind
  a control without the other seeing the change unless their bindings
  are in separate groups.
- Controller motion sensors, and rumble beyond two motors.
- Delta or run-length encoding of commands across ticks.

## Testing

Unit tests sit beside the arithmetic, the processors, the interaction
state machines, the control names and the rumble shapes. The action
layer is driven end to end by synthetic event streams in
`tests/action_layer.rs`: composites and dead zones, a tap inside a tick,
hold / tap / double-tap timing, map priority and consumption, chords,
buffering, rebinding and its text round trip, players and devices, the
command's bytes, and rumble routing. `tests/regressions.rs` holds one
scenario per behaviour that once went wrong, named for what it guards.
`tests/actions.rs` and
`tests/properties.rs` cover `InputMap`.

## Status

`bootstrap`; the `[package.metadata.renew]` table in
[Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/input/Cargo.toml)
is authoritative.

## Key decisions

- **State moves on the tick, not on the event.** Reporting a press the
  instant it arrives loses a tap that completes inside one tick and makes
  behaviour depend on how many events a frame delivered.
- **Fixed point, not floats.** Action values feed simulations that must
  agree across machines; computing them in integers means there is no
  rounding mode, fused multiply or maths library to disagree about.
- **Consumption is by binding, not by press.** A higher map hides a
  control because it *could* use it. Hiding it only while pressed would
  let the map below react on the tick before.
- **Text stores controls only.** A settings file from one version of a
  game must not change how the next version's stick feels.
- **Sorted vectors, not hash maps.** A hash map's iteration order is
  seeded per process; nothing here may depend on it.

## Using renew-input 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-input = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-input --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
