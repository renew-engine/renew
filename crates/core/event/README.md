# renew-event

Core crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/core/event) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The engine's event vocabulary: what happened, as plain data. The
enums (`WindowEvent`, `KeyCode`, `PointerButton`, `TouchPhase`) plus
`EVERY_EVENT_SHAPE` and `shape_index` over them. (This list names the
enums instead of counting them, because a count here went stale once.)

No dependencies. Nothing here can make anything happen.

## What is here

- **The recorded window vocabulary** — `WindowEvent`, `KeyCode`,
  `PointerButton`, `TouchPhase`. Exhaustive on purpose: the formats that
  record it match every shape, so it changes only with them. `KeyCode`
  covers the standard board including the numeric keypad, Caps/Num/
  Scroll Lock, Print Screen, Pause, the platform keys, the context-menu
  key, F1 to F24 and the three international keys; everything else
  arrives as `KeyCode::Unidentified`, which names no one key and is not
  something a binding can mean.
- **The extended window vocabulary** — `ExtendedEvent` (a scroll as
  `ScrollDelta` in lines or pixels, the cursor entering and leaving,
  the window being covered) and `CursorShape`. Non-exhaustive, so it can
  grow without breaking a consumer; the trace format records only the
  cursor leaving.
- **The gamepad vocabulary** — the standard layout as `GamepadButton`
  (four face buttons named by position, bumpers, stick clicks, d-pad,
  start, select, guide) and `GamepadAxis` (two sticks from -1 to 1 with
  +Y up, two triggers from 0 to 1), `GamepadEvent` (connected,
  disconnected, button, axis), `GamepadId` for the slot, `GamepadInfo`
  and `GamepadPower` for what a pad can do and how it is powered, and
  `RumbleRequest` (two motor strengths and a duration, so a request
  cannot outlive whoever made it).

Not here: media and language keys or F25 and beyond in `KeyCode`,
gyroscopes and touchpads on controllers, pen pressure, file drops, text
composition. Every `KeyCode` has a name in the trace format from its
version 4; a recording in an older version wrote the keypad, lock,
system, F13–F24 and international keys as unidentified, and replays them
that way.

## Contract

**This crate must never acquire a way to observe the outside world.**
A crate declaring that its output depends only on build, seed and input
may depend on this one, and adding a dependency here would defeat that
for every such crate at once. The manifest declares no dependencies and
must keep declaring none.

**Both directions are enforced.** The reverse edge is impossible by
construction: `renew-platform` depends on this crate, so this crate
cannot depend on it — a dependency cycle is rejected. The forward
direction is checked by the workspace structure rules: a crate that
promises determinism is refused any dependency path back to
`renew-platform`, at any depth and in any dependency kind. An earlier
version of this paragraph said the forward rule was drafted but not in
force; it is in force, and this contract is now a property a gate
enforces rather than an obligation review maintains.

## Why it is a separate crate

The vocabulary used to be a module inside the platform crate, beside the
clock, the filesystem and thread spawning, marked *"deliberately not
behind the `window` feature"*.

That comment was describing the right instinct with the wrong mechanism.
A feature gate is a convention — whoever writes the next manifest can
forget it, and nothing that inspects the dependency graph can see it.
**A crate boundary is a fact that graph can read.** The isolation it
describes only became real, rather than intended, when the boundary
moved.

The types are also not a platform capability in the first place. A key
code describes something that happened; it cannot cause anything. It sat
next to three doorways to non-determinism because everything in that
crate was "platform-ish", and that shared address was the entire reason
the dependency edge could not simply be forbidden.

## Thread safety

Every type here is a plain `Copy` value with no interior mutability and
no shared state. They are `Send` and `Sync` by construction, and there is
nothing to synchronise.

## Relationship to `renew-platform`

`renew-platform` re-exports this crate as its `event` module, so every
path a consumer already uses keeps working. Code that *produces* these
values from the operating system lives there and does need a windowing
library; the vocabulary itself does not.

**The re-export makes `renew-platform` a downstream crate of enums it
used to define.** The enums are exhaustive, so adding a variant breaks
every match on one — inside this workspace and outside it. That is the
cost, and it is paid deliberately: the shape list and its index are
written so the compiler names every place that has to be revisited.

## Testing

Unit tests cover the one invariant with a way to go wrong: that
`EVERY_EVENT_SHAPE` lists each shape exactly once and in the order
`shape_index` returns.

Not applicable, recorded rather than skipped silently:

- **Property tests** — not math, containers, or allocators.
- **Fuzz target** — nothing here parses external data. These values are
  built by translation from an OS event, never decoded from bytes, so
  the untrusted-input obligation does not reach this crate.
- **Determinism test** — no state and no clock; the crate declares
  `simulation = false` precisely because it has no simulation to run.

## Manifest

`Cargo.toml` is authoritative for maturity, core status, dependencies
and extension points. Read it there rather than here.

## Using renew-event 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-event = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-event --open` for the API reference.
This crate is at `internal` maturity. Its API can change between releases.
