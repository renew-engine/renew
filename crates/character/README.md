# renew-character

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/character) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Kinematic character movement over the rigid-body world: sweeps, sliding, steps, slopes, ground
snapping and moving platforms. Fixed point throughout and deterministic, built only on the public
query and impulse API of `renew-rigid`.

## What exists

Two layers. The first is usable on its own; the second is written only against the first's
public API, so a game can replace it.

- **`Character`, the collision core.** Capsule, sphere or box characters (a box turns with the
  facing). Collide-and-slide with a skin width and an iteration cap, sliding along up to four
  planes and their creases. Sweeps cover the whole motion, so nothing is tunnelled through at any
  speed. Ground state (grounded, sliding, airborne) with a slope limit: steep ground blocks the
  horizontal approach (no climbing) and lets gravity slide the character down it. Step-up over
  obstacles up to a height (refused onto steep or dynamic tops unless asked), ground snapping
  while walking down steps and over crests, ramp following at constant horizontal or total speed.
  Edges: the edge of a walkable face counts as ground; hanging further past an edge than a perch
  radius, with no ground under the axis within a step, slides the character off. Moving and
  rotating bodies (kinematic or dynamic) carry the character exactly by their pose change, turn
  its facing, and hand it their velocity when it leaves (all of it, the upward part only, or
  none). The velocity of kinematic bodies is the one that carried them over the last step, so
  platforms moved to kinematic targets and platforms moved by velocity behave alike. Overlaps are resolved by
  relaxation over the contacts with static geometry first: a moving body never pushes the
  character into or through static geometry, and a character pressed against it is reported
  `squeezed`; in a gap narrower than its width plus two skins it is centred. Dynamic bodies
  share overlaps by mass. Dynamic bodies run into are pushed with a force capped per tick
  (heavy ones do not move); a dynamic body under the character carries its weight and its rise
  carries the character; bodies that strike the proxy share the impulse, bounce included, over
  both masses (the character takes its share as velocity, the body keeps the rest of its
  momentum). Two steep slopes leaning on each other (a crevice) are ground. Shape changes
  (crouch, stand, anything) are refused when the new shape does not fit. Every surface met is reported with its body, collider, point, normal, kind
  and closing speed, and the impulse pushed into it. Collision filtering by the rigid layer mask.
  An arbitrary up direction is supported.
- **`Movement`, the movement layer.** Ground acceleration, braking and speed-proportional
  friction (optionally scaled by the surface material), air control, air braking and drag,
  gravity with a separate falling scale and a terminal speed, jumps with coyote time, buffering,
  variable height (hold time and release cut), air jumps and jumping off slopes, crouching with
  its own speed and anchors (feet on the ground, top in the air), turning at a rate toward the
  input or a given facing, per-state top speeds.
- `digest()` on both, covering every field that affects a later tick.

## The contract

- Per tick: move kinematic platforms (`set_kinematic_target`), `World::step(dt)`, then
  `Character::move_and_slide` (or `Movement::update`) once per character with the same `dt`. The
  ground's velocity is measured from its pose change over that step.
- The core applies no gravity. A character's own velocity is relative to its ground while it
  has ground under it. While walking, the part of the requested velocity along `up` is ignored
  unless it leaves the ground (more than 1 cm/s upward), which is how a jump is made.
- `position()` is the feet (bottom centre of the shape). Characters stand along `up`.
- The proxy is a kinematic body slightly smaller than the shape (2 cm inset by default) on layer
  bit 31 by default; it is what other bodies and queries see. Another character's proxy is
  recognised by its layer being exactly this character's proxy layer, and kept the inset plus a
  skin away, so two characters' shapes do not overlap. A sweep that must leave out another
  body as well as the proxy (the ground being ridden, a body being left) uses the rigid world's
  accept predicate.
- The step height is a hard limit, measured from the ground the character stands on to the
  surface it steps onto (1 mm rounding allowance). Ground within 1/1024 of the slope limit is
  walkable, the same through sweeps, contacts and rays.
- Same calls in the same order give the same digests. No hash maps, clocks, threads or floats.
- Nothing is allocated per tick once warm: the character keeps its hit, contact, impulse and target
  buffers and its own rigid query scratch (`tests/steady_state.rs` gates it: 0 allocations over
  64 ticks of four characters on stairs, a platform and a crate).

## Tuning notes

Measured by the scene tests (`cargo test -p renew-character --test scenes -- --nocapture`), at
64 ticks per second with the defaults (capsule 0.3 by 1.8 m, skin 1 cm, step 0.35 m, slope 45°):

- Stairs of 0.2 m risers: capsule, sphere and box climb eight steps and walk back down without an
  airborne tick (the box rises a whole step in one tick, the round shapes roll over the edges).
- Ramps of 20°, 40° and exactly 45° are walked up without leaving the ground; 50° and 70° are
  not climbed. A character dropped on 60° slides to the foot; one standing on 30° does not creep
  (0 mm in 4 s). Terrain steepening past 45° stops the character without lifting it (upward
  speed 0 at 5 and 9 m/s). A crevice of two 60° slopes is ground (grounded every tick).
- A step of 0.35 m is climbed, 0.356 m is not (capsules of radius 0.3 and 0.5, box).
- A platform moving at 2 m/s: no lag after 2 s, and jumping off keeps 2.000 m/s. A turntable:
  the radius holds at 1.5000 m over half a turn and the facing turns 179.99°. A lift rising at
  2 m/s: a jump leaves it at 7.5 m/s.
- Pushing for 3 s at 5 m/s: a 20 kg crate moves 12.6 m, 50 kg 9.6 m, 2000 kg not at all (400 N
  push force against 0.5 friction). An 800 kg box sliding in at 3 m/s shoves the character 2.1 m.
  A box striking a free character keeps the pair's momentum with restitution 0 and 0.5.
- A slab descending onto a character on a 0.1 m floor, and a wall closing on one against a
  static wall: never below the floor or into the wall, `squeezed` reported (163 and 13 ticks).
- A dynamic platform rising at 2 or 3 m/s carries the character (gap 1 cm, never airborne).
- Corridors 5 to 11 mm wider than the character are walked at full speed, centred.
- 300 m/s into a 5 cm wall stops in front of it; a 300 m/s fall lands on the floor.
- In a release build, about 7 µs per character per tick with 16 or 128 capsules on stairs among
  64 dynamic boxes (measured on a machine shared with other builds).

## What is not there

- Characters push each other only as kinematic obstacles: one character cannot shove another.
- The proxy follows the character one world step behind (the next step moves it to the new
  pose), so a character standing on another rides one tick behind it.
- No swimming, flying, ladders or climbing modes and no root-motion input; a game builds these on
  the core by passing the velocity it wants.
- Turning a box character is not swept: turning against a wall overlaps it for a tick and the
  next move pushes it out.
- No per-contact callbacks or one-way surfaces beyond what `renew-rigid` provides.
- Overlaps are resolved at the start of each move, so a kinematic body thinner than its own
  travel in one step can pass through a standing character (a 5 cm wall at 40 m/s does; at
  20 m/s it pushes the character ahead).
- A kinematic body that sinks past the middle of a crushed character pushes it out on the far
  side (on top of a descending slab, for instance); the move reports `squeezed` meanwhile.

## Using renew-character 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-character = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-character --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
