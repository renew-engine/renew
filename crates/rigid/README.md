# renew-rigid

*Part of [renew](https://github.com/renew-engine/renew), a free and open-source game engine in Rust with a deterministic fixed-point simulation, a Vulkan renderer, and a command line with JSON output. Early development: APIs change between releases.*

API reference: `cargo doc -p renew-rigid --open` · [Engine overview](https://github.com/renew-engine/renew#readme) · [Website](https://renew-engine.github.io/renew/)

Deterministic rigid-body dynamics in fixed-point 3D: bodies, colliders, contacts, joints, the
solver that steps them, and the queries a game asks of the result.

**At a glance**

- Dynamic, kinematic and static bodies; sleeping islands; continuous collision
- Colliders: sphere, capsule, box, cylinder, convex hull, triangle mesh, height field, plane
- Joints: fixed, spherical, hinge, prismatic, distance and a six-axis joint with an angular drive;
  moving bodies welded without a break threshold are solved as one rigid body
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
  bodies held together by welds (`JointKind::Fixed`) that have no break threshold are
  gathered each step into a cluster solved as one rigid body (combined mass, inertia,
  momentum and loads; the parts keep their poses relative to each other as the welds'
  frames say), so a welded wall or frame costs one body and its parts never collide with
  each other. A weld with a break threshold, a part with axis locks, speed caps of its own,
  continuous collision or a scaled mass, and a weld not yet closed (over 1 mm or 0.01 rad)
  are solved as joints; removing a weld splits the cluster from the next step. A weld inside
  a cluster reports no force. Coulomb friction on a friction circle with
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

- `WorldConfig::substeps` (default 4) is the main quality control for contacts; cost grows a little
  slower than linearly with it. Joints do not need more substeps to stay stable. Every joint row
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
  open while it swings. Ropes hanging and pushed hold within a millimetre. That envelope is
  narrower for other links: at 4 substeps 30 links of 5 cm and 50 g hold (2.3 cm) and 60 open
  by 9 cm, but 100 such links tear (6 m); a 4 kg weight on the end of 60 links of 0.2 kg holds
  (6 cm), 20 kg opens the joints near it by up to 25 cm (11 cm still open after 10 s) and 200 kg
  tears the rope; hanging links of 0.2 kg swung with a 50 kg or heavier end weight stretch
  without bound (20 links and 50 kg: 2.8 m at 15 s). 8 substeps hold the 5 cm links and the
  20 kg end (1.8 cm, 0.4 cm). The cause of the heavy-end failures: the linearised correction
  of a taut chain with a heavy end can close a few millimetres of gap only through an
  alternating spin of its light links (tens of rad/s), so the correction limit above scales
  the whole group's correction down to a fraction of a percent and the gaps open faster than
  they close.
- A group is factored either over its rows (an envelope Cholesky, the cheapest for chains,
  ropes and small trees) or over its bodies and rows together (a sparse factorisation in a
  minimum-degree order, whose cost follows the joint graph: linear in the joints of any tree,
  however many joints share one body), whichever its structure makes cheaper. A body carrying
  20, 60 or 100 ball-jointed children costs about 0.5, 1.6 and 2.5 ms per step, one carrying 64
  welded children 2.5 ms (each was 1 to 45 ms with the row factor alone, cubic in the rows).
  Groups with many loops cost more: a hanging panel of 1 kg blocks each welded to its right
  and lower neighbour is one rigid body (about 0.1 to 0.4 ms per step at 6 x 6 to 20 x 20);
  the same grid held by breakable welds, or by other joints, is a group whose factor fills
  in and is rebuilt after every substep while its blocks turn (14 x 14: 50 to 60 ms per step
  hanging, more standing). A sparse factor may hold 1,048,576 entries and
  an envelope 131,072; a group that fits neither (a welded wall of several hundred pieces)
  falls back to conjugate gradients, which carry no stability guarantee.
- Parts of one jointed assembly that overlap or press on parts they are not jointed to must
  share a no-collision group when they are joined by anything but unbreakable welds: stiff
  joints fighting their contacts can diverge. Parts welded into one cluster need nothing.
- Cost, measured on a busy desktop CPU in a release build with sleeping off, per step at the
  default: ten driven 15-bone figures plus 50 boxes (200 dynamic bodies, 140 joints) about 4.5
  ms driven and 3 ms limp, most of it factoring and solving the figures' joint systems,
  which are refactored after every substep once a bone has turned (the
  relax pass stops refining a drive row once its residual is within two steps of its impulse
  unit, which saved about a sixth of the driven cost; the row-by-row joint solver this
  replaced took 0.8 ms in the same scene, and diverged on chains); 200 boxes in
  two layers about 0.7 ms; 200 bodies awake on a bumpy 50,000-triangle mesh about 2.5 to 3 ms (a
  mesh that size builds in about 70 ms; a ray against it costs about 2 µs).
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
- Contacts between a heavy body resting on a light one hold up to about 10:1 at the default 4
  substeps; from about 30:1 the upper body jitters and may not sleep, and 100:1 sinks through;
  8 substeps hold 100:1. Contacts are swept one row at a time.
- A limp figure lying on the ground can keep twitching instead of sleeping: a limb pinched
  between a joint limit and the ground (a foot turned against its swing limit by the floor)
  flips its limit row on and off within a few milliradians and rocks at up to about 1 rad/s.
  The 15-bone humanoid of the tests does not sleep in 20 s; the same figure with its limbs
  posed off their limits, or with limits wide enough not to be reached, comes to rest.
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
