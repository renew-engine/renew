# renew-camera

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/camera) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The presentation-side camera: where the eye stands, what it looks at,
the matrix that follows from it, and the rigs that move the eye from
one frame to the next. It is pure functions and small state structs
over the maths crate's value types, with no device, window or clock, so
every claim is testable on any machine. The manifest in `Cargo.toml` is
authoritative for maturity, dependencies and core status.

## Views and projections

- `View` — eye and target, as two points rather than accumulated angles,
  so the same values always produce the same matrix. `View::blend` is
  the display-rate smoothing seam: a lerp between two ticks' views by
  the frame loop's interpolation factor, bit-exactly the previous view
  at zero, never an input to simulation.
- `Projection` — a perspective under the engine conventions.
- `Camera` — the pair, with `view_projection()` and the `columns()`
  boundary shape a GPU-facing pack type consumes.
- `Orthographic` — a box of view space mapped to clip space with no
  perspective divide, under the same conventions. A directional
  light's projection: a sun does not foreshorten, so the region a
  shadow map covers is exactly this shape.
- `LightCamera` — `Camera`'s shape for a light (or any orthographic
  view): a `View` and an `Orthographic`, with the same
  `view_projection()` and `columns()`.
- `aspect_of` — width over height with a degenerate-extent fallback, so
  no infinity ever reaches a projection.
- `Shot` — a `View` plus a roll about the line of sight and a vertical
  field of view: what a rig hands a renderer once shake, kicks and
  blends have been applied.
- `matrices()` on `Shot`, `Camera` and `LightCamera` — the same picture
  as a separate view matrix and projection matrix in the maths crate's
  convention (right-handed view space looking down −Z), for consumers
  that take the two apart.

## Rigs

Each rig is a small state struct with a configuration, an input struct
and `update(dt, &input) -> View`; the field of view is read from the
rig. None of them owns the thing it follows, reads input devices, or
queries the world — positions, look deltas and collision answers are
handed in.

- `OrbitRig` — yaw, pitch and distance about a target, with limits,
  multiplicative zoom, screen-space pan and a coast after release.
  Set `OrbitInput::engaged` while the drag control is held: only it
  tells a pointer resting mid-drag from a release. Without it a drag
  still turns exactly as far as the pointer moved at any report rate
  (a frame without a report coasts, and the next report within 0.1 s
  takes the coast back), but a pointer held still after a drag glides
  on.
- `FollowRig` — a chase camera behind a moving target: lagged eye and
  heading, look-ahead, and `Envelope`s that open distance, height,
  look-ahead and field of view with speed. Optionally dodges whatever
  blocks its view of the target by rising, then pulling in.
- `ShoulderRig` — third-person over-the-shoulder orbit on a boom, with
  collision through a caller-supplied sphere cast: fast pull-in, slow
  recovery, a rise over the character's head when jammed short, and a
  flag to hide the character when the eye is inside it.
- `FirstPersonRig` — clamped pitch, eased eye height, and a head bob
  driven by distance walked.
- `TopDownRig` — a tilted camera over a point on the ground, perspective
  or orthographic (isometric): follow or pan (axes and screen edges),
  zoom toward the pointer, bounds, and a lift over obstacles.
- `Camera2d` — a rectangle of a flat world: dead zone and soft zone
  following, bounds, pixel snapping, parallax offsets, zoom, rotation.
- `DollyRig` over a `DollyPath` — a camera on a sampled path, moved by a
  set amount or by tracking a subject, with a damped aim.
- `FlyRig` — a free camera for editors, debugging and spectating.

After a rig: `Blend` and `ShotMixer` cross-fade between rigs with any
easing function, `Director` picks the live rig by priority and blends
on every switch by per-pair rules, `FovKick` punches the field of view, `LookAt` is a
damped aim with an optional dead zone that can also hold its subject at
a chosen point of the frame, and `Shot::shaken` applies a shake sample
(an offset and a rotation, as two vectors).

## Projection helpers

- `Shot::with_lens` gives a `ShotCamera`: the same helpers as below
  with the shot's **roll included**. A shaken or rolled shot must be
  projected, picked and culled through it — `Camera` cannot roll, and
  its helpers are right only for a level picture.
- On `Camera` and `LightCamera`: `world_to_ndc`, `world_to_screen`,
  `screen_to_ray` / `ndc_to_ray` for picking, `frustum`, and (camera)
  `frustum_corners`, `screen_to_world`, `projected_size`.
- Viewports as pixel `Rect`s: `pixel_to_ndc`, `ndc_to_pixel`,
  `letterbox`, `split_screen`, `grid_cell`, `viewport_aspect`.
- Framing: `fit_distance`, `frame_points`, and `keep_in_view` — the
  hard rule that turns a view just enough to keep a subject's points
  inside a safe zone of the picture.
- Lenses: `fov_x_from_y`, `fov_y_from_x`, `fov_y_for_aspect`,
  `fov_y_from_focal_length`.
- Shadows for a directional light: `cascade_splits` (practical split
  scheme), `fit_cascade` / `fit_cascades` / `fit_light_to_points` with a
  stable (bounding-sphere, texel-snapped) or tight (light-space box)
  fit, and `LightCamera::texture_matrix`.

## Contract

The engine's clip conventions, each pinned by a test because each
produces a *plausible* wrong picture when violated:

- **Clip `y` points down.** World up is screen `-y`; the projection
  carries an explicit minus.
- **Clip `z` runs `[0, 1]` REVERSED: near is one, far is zero.** Depth
  clears to zero and the compare keeps the larger value — the engine's
  single depth convention, chosen so the perspective hyperbola's dense
  end and the float format's dense end coincide and the far field keeps
  distinct depth values.
- **The matrix goes to the GPU; the divide happens there.** A caller
  transforming its own vertices would have to clip polygons against the
  near plane itself.
- **`View` has no roll.** World up is fixed for a `View` and everything
  built on it. Roll lives beside it in `Shot`, whose matrix equals the
  view's when the roll is zero.
- **Screen right is `View::axes().0`.** Looking along +Z, world +X is on
  the right of the picture. Every rig's "right", every pan and every
  yaw is expressed against that one basis.
- **Angles.** Yaw turns about world up, is zero looking along +Z and
  grows toward +X, and every rig keeps it wrapped in (−π, π]. Yaw
  *inputs* turn toward screen right, with the sign read from
  `View::axes` rather than assumed. Pitch is the elevation of the line of sight,
  positive up (the top-down rig's pitch is its tilt below the horizon).
- **Screen space** is pixels from the top-left with `y` down; a
  viewport is a rectangle in those pixels.
- **Time comes from the caller.** `update` takes `dt` in seconds. Lags
  are exponential time constants, so a rig settles at the same pace at
  any frame rate — exactly toward a goal that holds still, and to
  within about half a frame of the goal's travel toward one that
  moves. No `update` allocates.
- **Total for every number.** Configuration and inputs are plain
  floats a caller may set to anything. A time step that is not finite
  or is negative counts as zero; an input that is not finite is ignored
  for that frame; limits in the wrong order resolve in favour of the
  upper one; a lens is limited to a usable field of view where its
  matrix is built. Nothing panics or hangs, and a rig handed one bad
  frame is healthy on the next (state that settings have poisoned is
  rebuilt as after a cut).
- **The poles are out of reach.** A view has no roll, so it has no
  upright when it looks straight up or down. Every rig stops its pitch
  a thousandth of a radian short — the angle it keeps, not only the
  view made from it, so a limit configured beyond the pole has no dead
  band on the way back — and a blend between two shots turns
  by heading and pitch rather than along the shortest arc, which for
  opposite-facing cameras runs through the floor. A true straight-down
  view with a free heading needs an up vector on `View`.
- **Floats, by design.** This crate is presentation-side. Simulation
  state never passes through it, and the workspace structure check is
  what enforces that direction mechanically.

## What this deliberately is not

Not an input layer: rigs take look deltas and pan axes already scaled
by sensitivity, and never see a device. Not a collision system: the
shoulder, follow and top-down rigs ask questions through closures and
the caller's world answers. Not a scene graph: transforms belong
elsewhere. Not a viewport manager: one camera is one matrix, and a
caller with two viewports calls it twice (the split-screen helpers only
compute rectangles). Not authoritative: a rig's state exists for the
picture and must never feed simulation.

Not here yet: spline tracks with banking, depth of field, oblique or
off-centre projections, and blends that keep the outgoing rig live
through a `Director` switch (it freezes the outgoing picture; `Blend`
mixes two live rigs by hand).

## Using renew-camera 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-camera = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-camera --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
