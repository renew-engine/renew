# renew-rigid

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/rigid) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Deterministic rigid-body dynamics in fixed-point 3D: bodies, colliders, contacts, joints, the
solver that steps them, and the queries a game asks of the result.

**At a glance**

- Dynamic, kinematic and static bodies; sleeping islands; continuous collision
- Colliders: sphere, capsule, box, cylinder, convex hull, triangle mesh, height field, plane
- Joints: fixed, spherical, hinge, prismatic, distance and a six-axis joint with an angular drive;
  closed welds form rigid clusters, with load sharing for breakable frames
- Ray casts, shape casts, overlaps, contact and trigger events
- Q47.16 fixed point throughout, with a `World::digest()` for comparing runs

All arithmetic is `renew_fixed` (Q47.16) with wider intermediates where the solver needs them. The
same calls in the same order produce the same `World::digest()` on every machine, and a cloned
`World` replays identically, which is what rollback needs.

Units are metres, seconds, kilograms and radians; +Y is up; rotations are `renew_fixed::Quat`.

## What exists

- **World and bodies.** Dynamic, kinematic and static bodies behind generational handles that
  iterate in index order. Mass, centre of mass and the full inertia tensor are computed from the
  colliders and their densities (or set explicitly). Linear and angular velocity, damping, gravity
  scale, per-axis locks, per-body speed caps, user data, forces / torques / impulses at a point,
  kinematic move-to with derived velocity (and the velocity a body moved with over the last step,
  `Body::step_velocity_at_point`). Islands of resting bodies sleep and wake together.
- **Colliders.** Sphere, capsule, box, cylinder, convex hull (built from a point cloud), static
  triangle mesh (bounding-volume hierarchy, interior edges smoothed), height field, infinite plane.
  Many colliders per body with local poses make a compound. Per-collider material (friction,
  restitution, combine rule, rolling and spinning resistance), layer / mask filter, no-collision
  groups, per-body-pair ignore, sensors.
- **Collision detection.** Sweep-and-prune over moving colliders plus a static tree, pairs in
  ascending collider-index order. Manifolds of up to four points with feature ids, kept from step to
  step for warm starting: separating axes for boxes / hulls / triangles, GJK on rounded cores for
  spheres, capsules and cylinders, closed form for planes and ball pairs, per-triangle against meshes
  with triangles that push the same way merged into one manifold. A body resting on a mesh face
  is held along the face's own normal, and a patch merged from several triangles keeps the
  corners of its hull, so a plank lying or sliding across the seams of a flat mesh is supported
  as on one face. Points found only thanks to a fast pair's extended reach are kept only if a
  sweep of the pair's relative motion over the step meets the other shape.
- **Solver.** Substepped soft constraints: each substep integrates, solves with position correction
  and relaxes without. Contacts, joint limits and motors are swept row by row (Gauss-Seidel, in
  alternating directions). The rows that hold joints together and every joint spring and drive are
  solved per connected group of jointed bodies as one implicit system, factored once per step in
  fixed point and solved exactly, then alternated with the contacts
  (`joint_iterations` rounds); the relax pass refines that solve until the joints are rigid in
  every direction they determine. Once one of a joint's bodies has turned a seventieth of a
  degree within the step, the joint is re-measured from the bodies' poses after every
  substep's integration (lever arms, distance directions, exact anchor errors) and its group
  refactored, so the relax pass and the next solve act at the poses the bodies have. Every row
  of a joint pushes both bodies at one point, so a jointed assembly turning freely keeps its
  angular momentum. A group closes drifted joints by no more than turns its bodies a tenth of
  a radian in a substep and keeps the second-order drift of that turn under a quarter of the
  error it closes; beyond that the correction is spread over several substeps. Dynamic
  bodies held together by closed welds (`JointKind::Fixed`) are
  gathered each step into a cluster solved as one rigid body (combined mass, inertia,
  momentum and loads; the parts keep their poses relative to each other as the welds'
  frames say). Internal contacts never apply impulses. Overlapping parts can still
  report contacts when collision filters permit them. A joint suppresses reports between
  its own endpoints unless `collide_connected` is set. A continuous collision sweep that
  stops one part translates the whole cluster by the same correction. Parts with axis locks, individual speed caps or scaled masses, and welds
  open by more than 1 mm or 0.01 rad, use joint rows instead. A removed or broken weld
  stops holding the cluster together on the next step. Breakable welds in a cluster report
  the mean force and torque over the step. The solver balances the change in each part's
  momentum against external forces, joint impulses and contact impulses. A tree has a unique
  load distribution. Moments use the midpoint of the weld's starting and ending arms
  to account for rotation during the step. In a loop, 16 passes redistribute loads along cycles to reduce the
  sum of squared forces and moments about the cluster centre. The load split in a redundant
  frame is approximate. An unbreakable weld inside a cluster reports zero.
  Coulomb friction on a friction circle with
  torsional friction over the contact patch, restitution above a speed threshold, position
  correction that adds no energy.
- **Joints.** Fixed, spherical (swing and twist limits, asymmetric), hinge (limits, motor, spring),
  prismatic (limits, motor, spring), distance (rod, rope, spring) and a six-degree-of-freedom joint
  with per-axis lock / limit / free and an implicit angular drive toward a target orientation
  (spring, damper, torque cap). Break force and torque. Jointed bodies do not collide unless asked.
- **Articulated figures.** `Figure` builds a jointed body tree from bone descriptions, takes local
  target rotations with per-bone strength, blends between driven and limp, and reads bone poses back.
- **Queries.** Ray cast (closest / all), shape cast for any convex shape, shape and point overlap,
  closest point, and contact enumeration for a shape at a pose (for character controllers). Shape
  queries come in forms that reuse a caller's working memory (`_with`), and every query in
  one that takes a predicate on body and collider for exclusions a filter cannot express
  (`_where`).
- **Events.** Contact begin / persist / end with the step's normal impulse, the closing speed
  before the solve, contact point and normal; sensor enter / exit; joint breaks. All in ascending collider-pair (or joint) order.
  Contacts ended by removing a body or collider are reported with the next step.
- **Continuous collision.** Bodies flagged `ccd` are swept to their first time of impact when they
  move further than their thinnest collider in a step.

## The contract

- `World::step(dt)` is a pure function of the world and `dt`. No clock, no threads, no randomness,
  no hash maps. Bodies, colliders, joints, pairs and events are visited in index order.
- `World::digest()` covers every field that can change a future step (bodies, colliders, joints,
  persistent contact impulses, the tick). It leaves out the event lists, reusable scratch memory and
  the query acceleration structures, which are rebuilt from the colliders.
- Contact normals point from collider `a` to collider `b`; `a` is the lower collider index.
- A joint frame's X axis is the joint axis (hinge, slider, twist); Y and Z are the swing axes.
  Capsules and cylinders run along local Y. The plane's solid side is below its local XZ plane.
- Mesh and height-field triangles are one-sided: counter-clockwise is the front. Build a thin
  sheet that must stop things from both sides with `TriMesh::two_sided`, or use a thin box. A
  body reaching a triangle from behind passes through it (a one-way platform); one that was
  already in contact with the mesh and has sunk past a triangle is pushed back out the front.
- Handles are checked: every call that takes one reports a stale handle instead of acting on it.

## Tuning notes

- `WorldConfig::substeps` (default 4) sets the base rate. The solver can subdivide only the
  connected bodies that need it. A moving kinematic body, drive, hinge or spring keeps
  its component on the requested rate. Every joint row
  is soft (its compliance is never below 2⁻¹² of its own diagonal), so the system of a group is
  positive definite even when joints are redundant (a closed loop, a door on two ball joints),
  and redundant rows share their load. Held to energy and joint-gap bounds over thousands of
  steps at the default settings (`tests/joint_sweep.rs`, `tests/solver_fixes.rs`): closed
  hinge loops dropped on the ground, a door on two ball joints, hanging ropes of 60 and 100
  links pushed at 1–5 m/s (gaps about 1 mm), a hanging rope pushed at 0.1 m/s (no energy
  gained), chains of 40, 60 and 100 light links released horizontal, ropes whose
  links alternate 10:1 and 100:1 in mass, a 65-link welded chain, a body carrying 63 welded or
  100 ball-jointed children, and driven or sprung chains at mass ratios up to 500:1.
- A jointed assembly turning freely keeps its angular momentum to a few parts in ten
  thousand over 10 s (welded, ball-jointed, hinged and rod-linked pairs, a welded propeller
  in one no-collision group, a wheel hinged 5 cm off its centre on a fixed axle), at any
  speed below the angular speed cap. Its joints stretch by the drift of one substep's turn,
  about `r (ω h)² / 2` for a part at radius `r` (`h` the substep length), so its turning rate
  reads slightly low: two 1 kg bars welded and spun at 20 / 60 / 90 rad/s turn at 19.9 / 57.1
  / 81.1 rad/s from the first step on, at 16 substeps 59.7 at 60 rad/s. A joint torn open by
  more than 10 cm pushes each body at its own anchor and keeps angular momentum only
  approximately. Contacts between parts of one assembly use the poses of the start of the
  step: a fast-spinning assembly whose parts nearly touch (blades within the speculative
  margin of each other) must keep them in one no-collision group, or those contacts brake it.
- Swinging assemblies hold their energy without the numerical damping a coarser solve
  adds: the energy of a pendulum-like swing oscillates by about a percent at 4 substeps (less
  with more substeps) around a slowly falling mean; it does not grow.
- A long rope of light links released from horizontal whips its free end to tens of metres per
  second and its last links turn at the angular speed cap. At 4 substeps the joints near the
  free end open for a moment while the whip passes and close again after it: 0.2 kg links
  0.2 m long, worst gap 3.9 cm for 40 links, 7.5 cm for 60, 16 cm for 100, 22 cm for 150. After
  it the 40- to 100-link ropes close to under a centimetre; the 150-link one keeps about 17 cm
  open while it swings.
- A chain of free ball joints uses at least 8 substeps for a mass ratio of 25:1 between
  neighbours, 16 from 257:1 and 32 from 1025:1. A group of 32 or more such joints with
  both lever arms at most 4 cm on one joint uses at least 8. This keeps fast turns small
  enough that the drift correction can close the gap. At 60 Hz with the default settings,
  100 links of 5 cm and 50 g released from horizontal opened by at most 7.4 cm and closed
  to within 2 mm. On 60 links of 20 cm and 200 g, end weights of 20, 50 and 200 kg gave
  maximum gaps of 6, 25 and 7 mm over 10 s. The heaviest swing gained up to 127 J
  (about 0.5% of its drop energy). Swung at 3 m/s from vertical, 20 links with 50 kg,
  40 with 200 kg and 10 with 1000 kg held within 10 mm over 30 s. These bounds describe
  the measured cases. The solver still caps the substep count for very short ticks.
- A group is factored either over its rows (an envelope Cholesky, the cheapest for chains,
  ropes and small trees) or over its bodies and rows together (a sparse factorisation in a
  minimum-degree order, whose cost follows the joint graph: linear in the joints of any tree,
  however many joints share one body), whichever its structure makes cheaper. A body carrying
  20, 60 or 100 ball-jointed children costs about 0.5, 1.6 and 2.5 ms per step, one carrying 64
  welded children 2.5 ms (each was 1 to 45 ms with the row factor alone, cubic in the rows).
  A 14 x 14 hanging panel of 1 kg blocks welded to their right and lower neighbours
  with break thresholds took about 0.9 ms per step. Standing on the ground and struck
  by a 30 kg ball it took about 1 ms. Groups of other joint types with many loops cost
  more. A sparse factor may hold 1,048,576 entries and an envelope 131,072. A group
  that fits neither
  falls back to conjugate gradients, which carry no stability guarantee.
- Parts of one jointed assembly that overlap or press on parts they are not jointed to must
  share a no-collision group when they are joined by anything but closed welds: stiff
  joints fighting their contacts can diverge. Parts welded into one cluster need nothing.
- In a release build with sleep disabled, ten 15-bone figures plus 50 boxes (200 dynamic
  bodies, 140 joints) took about 5 ms of CPU time per step when driven and 3 ms when limp.
  These are medians of six runs of 300 steps on one performance core of an i7-14700K.
  The same test with the earlier solver took 5.9 ms driven and 2.5 ms limp. The cost
  of keeping a limp figure awake increased because moving joints are remeasured and
  refactored more often to preserve spin. With sleep enabled, resting figures stop solving.
  Other desktop measurements gave about 0.7 ms for 200 boxes in two layers and 2.5 to 3 ms
  for 200 bodies awake on a bumpy 50,000-triangle mesh. A mesh that size builds in about
  70 ms and a ray against it costs about 2 µs.
- Joints are soft constraints of `joint_hertz` (default 1000 Hz) on each row's own effective
  mass: a tonne hanging from a 1 kg link stretches its joints by about half a millimetre, a 16-link
  welded cantilever of 2 kg links sags 5 cm at the tip. Joint limits use the same frequency capped
  at a quarter of the substep rate.
- A figure that carries its whole weight through bodies much lighter than itself (a 67 kg figure
  on 1 kg feet) is the hard case for the contacts, which are still iterative: it stands at 4
  substeps with 2 `joint_iterations` and falls with fewer of either.
- The angular rows of a joint whose anchors are pinned (fixed, spherical, hinge, and the generic
  joint with locked translation) are solved about the anchor rather than about each centre of
  mass, so limits and drives hold in one pass however long the lever arm. Joint anchors are
  re-measured exactly after every substep once a body has turned; angular errors follow the
  motion within a step to first order, so cap the angular speed of jointed bodies
  (`set_velocity_limits`) at a few tens of rad/s where limits and drives must be precise.
- Resting contacts sit about `linear_slop` (5 mm) deep, or half the inner radius of the thinner
  shape if that is less, and a little more under load: a stack of ten boxes ends about 9 cm lower
  than its nominal height. The speculative margin (2 cm, grown with the closing speed) is absolute.
- Speculative contacts reach ahead by the distance a pair can close in the step (up to
  `max_speculative_travel`, 1 m), so a fast body is stopped at a surface instead of found beyond
  it. Points found only thanks to that extra reach are checked by sweeping the pair's relative
  motion over the step (its velocity and what gravity and applied forces add; translation only)
  and dropped if the sweep misses, so a fast body
  passing a corner or edge is not stopped on the extended plane of the face beside it. Within
  the plain speculative margin (2 cm) points are kept unchecked: a body grazing an edge closer
  than that can still be slowed by the face's plane, and a body turning by more than a quarter
  of that margin in a step keeps its points unchecked.
- In a stack resting on a static support, with no joints or moving platforms, a mass ratio
  of 17:1 or more across a contact triggers at least eight substeps, eight contact sweeps
  per pass and triple the contact frequency before capping. At 60 Hz, a 100 kg box
  resting on a 1 kg box sank about 15 mm in total over 20 s with sleep disabled. A tonne
  on the same support sank 58 mm. A tonne on three 1 kg boxes still collapsed.
- At low speed a limp figure with angular stops resting on the ground gets four more
  relaxation sweeps per substep to resolve the stops and the floor together. With sleep
  enabled, a slow spin opposed by those constraints is reduced to the component of the
  step's mean turn along the spin axis. This can only reduce the residual speed. A
  15-bone figure dropped from six heights up to 2 m slept between steps 230 and 781.
- Stacks taller than about a dozen boxes stand only because their islands sleep; with sleeping
  off, 15 unit boxes topple after about ten seconds.
- Inverse masses and inertias are kept with 32 fractional bits, so bodies from a few grams to
  hundreds of tonnes keep their proportions; each constraint row counts its impulse in its own
  binary unit, so the angular rows of a 50 g part are not rounded away. Velocities have 16
  fractional bits: a body lighter than about ten grams feels contact forces in visible steps.
  Orientations are integrated at 62 fractional bits and rounded for `Body::rotation`, so slow
  rotation is not frozen by the 16-bit quaternion.

## What is not there

- One friction coefficient per material (no separate static and dynamic values); no anisotropic
  friction.
- No gyroscopic torque term: a body turning about an axis that is not one of its principal axes
  keeps its angular velocity instead of precessing, so its angular momentum turns with it (joints
  between bodies keep the momentum they exchange). No conveyor-belt or one-way contact
  modifiers; no per-contact callbacks.
- Swing limits are a range per swing axis (a pyramid), not an elliptical cone. Penetration of
  cylinders deeper than their rounding margin is resolved approximately (there is no EPA).
- Two bodies that are both kinematic or static never generate contacts or contact events with each
  other (sensors still see them).
- Convex hulls are built from at most 128 points by an exhaustive method meant for load time.
  Hull-against-hull tests every edge pair, which is fine for tens of edges and slow for hundreds.
- Continuous collision sweeps translation only (no rotational tunnelling protection); other moving
  bodies are swept along their own travel of the step, as straight-line motion.
- Hinge angles are measured in (-pi, pi]; limits beyond half a turn are not supported.
- Shape queries (`cast_shape`, `overlap_shape`, `closest_point`, `shape_contacts`) allocate a few
  small buffers per call; their `_with` forms take a caller-owned `QueryScratch` and allocate
  nothing once it is warm. Ray casts and the step itself do not allocate in steady state.
  Every query has a `_where` form taking a predicate on body and collider. Each query visits
  every moving collider whose box it touches without a tree: a short ray costs about 13 µs
  among 5,000 awake bodies.
- Planks on a curved height field (gently rolling, cells of half a metre) can keep rocking
  instead of sleeping; on flat meshes they rest.
- No soft bodies, cloth, fluids or reduced-coordinate articulations; no 2D mode.

## Using renew-rigid 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-rigid = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-rigid --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
