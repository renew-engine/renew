# renew-rigid2d

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/rigid2d) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Deterministic 2D rigid-body dynamics in fixed point: shapes, contacts, joints, continuous
collision, queries and a character mover for platformers.

**At a glance**

- Static, kinematic and dynamic bodies; compound bodies; sleeping islands
- Shapes: circle, capsule, box and convex polygon (optionally rounded), segment, smooth
  one-sided chains for terrain
- A substepped soft-constraint solver with warm starting, restitution, friction, rolling
  resistance and conveyor speed; a 20-row pyramid stands and sleeps
- Joints: revolute, prismatic, distance, weld, wheel, motor, target (mouse) and rope, each
  breakable
- Continuous collision, sensors, contact and hit events, a pre-solve hook, one-way platforms
- Ray casts, shape casts, overlap and point queries; a kinematic move-and-slide mover
- `renew_fixed` arithmetic throughout and a `World::digest()` for comparing runs

Units are metres, seconds, kilograms and radians; +Y is up; angles are counter-clockwise
`renew_fixed::Angle`s. Density is per area (kg/m², default 1).

## What exists

- **World and bodies.** A `World` value holds bodies, shapes, chains and joints behind
  generational handles that iterate in index order. Bodies have damping, gravity scale, fixed
  rotation, a bullet flag, a sleep threshold, user data, forces, torques and impulses, and a
  kinematic move-to (`set_kinematic_target`). Mass, centre and inertia come from the shapes
  (sensors add none) or are set explicitly.
- **Shapes.** Circles, capsules, convex polygons of up to eight vertices built from any point
  cloud (`Polygon::from_points`, a convex hull) or as boxes, rounded polygons, segments, and
  chains: runs of one-sided segments that know their neighbours (ghost vertices) so shapes
  slide across the joins without catching. Each shape has its own material (friction,
  restitution, rolling resistance, tangent speed, combine rules), filter (layer, mask, group),
  sensor and one-way flags, and event switches. Exact mass properties for every shape,
  rounded polygons included.
- **Broadphase.** Three dynamic AABB trees (static, kinematic, dynamic) with fattened bounds,
  perimeter-heuristic insertion and rotations; new pairs come only from moved proxies and are
  created in ascending shape-index order.
- **Narrowphase.** Manifolds of up to two points with feature ids for warm starting: circles,
  capsule pairs (two points when parallel), polygon pairs by separating axes with clipping and
  rounded corners, the closest-feature case for separated rounded polygons, and the smooth
  chain routines that admit only normals inside a link's own cone. Points are reported up to
  the speculative distance ahead of touching.
- **Solver.** The soft step: per substep integrate velocities, warm start, solve with soft
  position feedback, integrate positions, relax without it; then restitution. Contact
  separations are rebuilt every substep from the body motion, so the manifold is computed once
  per step. Two-point manifolds are solved as a 2×2 block when both points share a softness,
  so a face meeting a face at speed stops square. All solver arithmetic is in `Fine` (Q31.32),
  so light bodies and small lever arms keep their impulses.
- **Joints.** Revolute (limits, motor, spring with a target angle), prismatic (limits, motor,
  spring), distance (spring, minimum and maximum length, motor), weld (rigid or soft), wheel
  (suspension spring, travel limits, drive motor), motor (drives B toward an offset from A),
  target (pulls a point toward a world target, for dragging) and rope. Any joint breaks above
  a force or torque and is reported.
- **Continuous collision.** Bodies that move more than half their thinnest extent in a step
  are swept against static shapes by time of impact (with rotation); bullets are also swept
  against kinematic and dynamic bodies at their end-of-step poses. A swept shape stops a
  linear slop short of contact, and the contact that follows stops it rigidly.
- **Sleep.** Islands of dynamic bodies connected by touching contacts and joints sleep together
  once every member has rested for `time_to_sleep`. They wake when something moving touches
  them, when a kinematic body they hang from or rest on moves, when their support is taken
  away, when a body of any kind is teleported out from under them or into them, and on any
  setter. A body created asleep stays asleep while shapes are added to it.
- **Events and hooks.** Contact begin and end (including contacts ended by removals, reported
  with the next step), hit events with the approach speed, sensor begin and end (sensors are
  evaluated at the end of each step by exact overlap), joint breaks. `ContactHooks` can veto
  new pairs and disable touching contacts for a step (pre-solve). One-way platforms are
  built in: solid only against shapes that arrive from the platform body's +Y side.
- **Queries.** Closest and all ray casts, shape casts of any geometry, AABB, shape and point
  overlaps, each with a layer mask, an ignored body and an optional sensor pass.
- **Character mover.** `CharacterMover` moves a capsule through the world without being a body
  in it: depenetration, move-and-slide against the planes it meets, walkable slopes, ceilings,
  one-way platforms and ground snapping.

## The contract

- `World::step(dt)` is a pure function of the world and `dt`. No clock, no threads, no hash
  maps. Bodies, shapes, contacts, joints and events are visited in index order; events are
  reported in ascending shape-index (or joint-index) order.
- `World::digest()` covers every field that can change a future step: bodies, shapes with
  their fattened broadphase bounds, joints with their impulses, chains, contacts with their
  manifolds, impulses and simplex caches, the slab layouts that decide future indices,
  pending removal events and the tick. Pending contact ends and sensor exits include the
  indices and generations of both shapes and both bodies, even after slot reuse.
  Mass overrides include the stored mass, centre and inertia even when the body is
  static or its rotation is locked.
  The digest leaves out the last step's event lists, scratch
  memory and the trees themselves, whose structure only orders work whose results are sorted.
  A cloned world steps identically.
- Contact normals point from shape A to shape B of the contact; the event and view types say
  which is which.
- Chains are solid to the right of their direction of travel: a terrain line listed left to
  right is walkable from above, a loop listed clockwise is a solid island.
- A rejected `World::set_mass_data` leaves the body and its connected island unchanged,
  including velocities and sleep state.
- Handles are checked; calls with a stale handle return `false`, `None` or an error.

## Measurements

Release build, one desktop CPU shared with other work, `examples/measure.rs`
(`cargo run -p renew-rigid2d --example measure --release`):

- A 20-row pyramid of 210 unit boxes on a box floor, 60 Hz, 4 substeps: every box asleep after
  49 steps (0.8 s), at 1.1 to 1.2 ms per step while awake. With sleep off it still stands after
  10 s (largest box displacement 4.5 cm, the top box 4.4 cm lower from contact compression),
  at 1.2 ms per step. About 0.25 ms of a step is the narrowphase and bookkeeping and
  0.22 ms each substep.
- 1000 mixed boxes, circles and capsules dropped into a bin and collapsed into a heap: 3.0 to
  3.2 ms per step with all 1000 awake (about 2000 touching contacts); the heap is asleep after
  363 steps (6 s). A body pinned between two nearly opposite point contacts can rock for a
  while, as it would without rolling friction, and keeps its island awake until it stops.
- A 10 cm box and a 10 cm bullet circle fired at 400 m/s (6.7 m per step) at a 2 cm static
  wall stop at the wall with no rebound; a bullet stops at and pushes a thin dynamic plank.
- Two runs of the same scene give identical digests at every step.

## Tuning notes

- `substeps` (default 4) is the main quality control. Contacts are soft at `contact_hertz`
  (default 30, capped at a quarter of the substep rate) against movable bodies and twice that
  against static ones; resting contacts sit about `linear_slop` (5 mm) deep.
- Joints' rigid rows are soft at `joint_hertz` (60) and `joint_damping_ratio` (2); zero hertz
  removes their position feedback and lets them drift. Springs are given in hertz and damping
  ratio, independent of mass.
- Masses and inertias are summed and inverted at 32 fractional bits, so small light shapes
  behave (a stack of ten 5 cm boxes of 2.5 g stands and sleeps); `Body::rotational_inertia`
  reports the value rounded to a `Fixed`, which for a 10 cm box at density 1 is one raw
  unit. Centres of mass and velocities are integrated at 32 fractional bits; poses and
  geometry are reported and collided at 16 (15 µm).
- Rotation is capped at an eighth of a turn (π/4) per substep, 188 rad/s at 60 Hz with 4
  substeps, and speed at `max_linear_speed` (400 m/s). The caps hold for constrained motion
  too: a joint motor set faster than the cap is held at it.
- Ranges: body positions within ±2³⁰ m (`MAX_POSITION`; positions beyond are brought in);
  shape coordinates and radii within 2²⁰ m; a dynamic body's mass and rotational inertia
  below 2³¹ kg and kg·m² (a 400 m square at density 1 is refused with `InvalidShape`, as is
  turning such a static body dynamic). Static and kinematic shapes have no mass limit.
- Compliance under load follows from the soft model. At the defaults a 10-box tower sinks
  2.5 cm, 20 boxes 11 cm, 40 boxes 43 cm (1.1 %); a 250 kg box on a 0.25 kg one presses 28 cm
  into it; ten revolute links holding a weight stretch 5 % at a 100:1 mass ratio, 47 % at
  1000:1, and come apart near 10⁴:1. Raise `substeps` first, then `contact_hertz` and
  `joint_hertz` (at most a quarter of the substep rate for contacts); keep mass ratios across
  a joint or contact below about 100:1.

## What is not there

- No block solve for more than two points, no reduced-coordinate articulation; long chains of
  light links under heavy loads stretch (see the compliance figures above).
- Continuous collision is time of impact against shapes at their end-of-step poses. Two
  non-bullet dynamic bodies are not swept against each other, nor two bullets, nor a
  non-bullet dynamic body against a kinematic one (a fast crate can pass a thin moving
  platform; make it a bullet).
- Sensors detect only non-sensor shapes; two static or kinematic bodies never form contacts.
- Changing `Joint::collide_connected` after creation does not create or remove contacts until
  the pair is next found by the broadphase.
- Shapes cannot be edited in place; remove and re-create them (materials, filters and density
  can be changed).
- No soft bodies, fluids or cloth; no multithreading.

## Using renew-rigid2d 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-rigid2d = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-rigid2d --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
