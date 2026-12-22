# renew-anim

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/anim) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Deterministic skeletal animation: skeletons, clips, blending, state machines and inverse kinematics.

**At a glance**

- Skeletons, poses and keyframed clips, all in fixed point
- Blending, layers and an animation state-machine graph
- Inverse kinematics and procedural adjustment
- Hand-over between animation and physics, and retargeting between skeletons
- Skinning palettes produced as `f32` matrices for the renderer

Everything is fixed-point (`renew-fixed`), so a pose is the same bits on every machine. A simulation
can consume poses directly — a physically driven character tracking its animation, a lockstep game
checking where a hand is — and a renderer converts to `f32` once, at the edge.

## What exists

**Skeleton and poses**
- `Skeleton`: joints in parent-before-child order, with names, rest pose (translation, rotation,
  scale), inverse bind matrices (supplied or derived from the rest pose), lookup by name, and named
  attachment `Socket`s, with a validated binary form (`encode` / `decode`). `JointMask` is a weight in `0..=1` per
  joint (clamped when written): a sub-skeleton, an arm, a feathered spine.
- `Pose`: one local `Trs` per joint. The caller owns it and reuses it; nothing here allocates per tick.
- `ModelPose`: local transforms multiplied out to model space as `Affine3` matrices (the shared
  `renew_fixed::Affine3`, re-exported; a model matrix is bit for bit the product of its ancestors'
  `Trs::to_affine()` matrices). `palette` writes
  the skinning matrices (model × inverse bind) and `matrix_f32` a single joint's matrix, both as
  column-major `[f32; 16]`. A hierarchy of separate meshes parented to joints uses `matrix_f32` and
  never needs inverse binds; a skinned mesh uses `palette` (or `palette_3x4`). Sockets resolve the same
  way, and `bounds` gives a box around the joints for culling.

**Clips**
- Per-joint translation, rotation and scale channels with step, linear and cubic-spline interpolation
  (glTF semantics, including the in-tangent / value / out-tangent layout), named scalar curves, and
  events at times.
- `ClipBuilder` takes raw arrays of times and values, as `Fixed` or as importer `f32`, so a file
  importer needs no knowledge of this crate's internals and this crate knows no file format.
- Sampling writes only what the clip animates. `ClipCursor` makes forward playback O(1) per distinct
  time array; channels that share a time array share the search. `ClipPlayer` wraps time, speed, loop
  mode and cursor for playing one clip without a graph.
- `LoopMode`: clamp, loop, ping-pong. `RootMotion` extraction with whole loops counted, and stripping
  to an in-place pose. `TimeWarp` (monotone remap, applied live or baked). `to_additive` against a
  reference pose. `reduced` (drop keys interpolation reproduces within a tolerance) and `quantised`.
  `trimmed` cuts a sub-range out as its own clip (splitting one long take into actions) and `resampled`
  re-keys at a fixed rate.
- `encode` / `decode`: a compact binary form. Each key array is stored at the narrowest integer width
  its values need, so quantising shrinks the file; decoding validates every count, index, ordering
  rule and a trailing checksum, and refuses anything else.

**Blending**
- `blend`, `blend_in_place` (with a mask), `blend_weighted` (N-way), `add` / `difference` (additive).
- `BlendSpace1D`, and `BlendSpace2D` by gradient bands in Cartesian or directional (speed × direction)
  form — no triangulation, full weight at each sample.
- `CrossFade` with a `FadeCurve`; `SyncTrack` to keep clips of different lengths in step marker to
  marker; `Inertializer` for pop-free switches that evaluate one source instead of two, and
  `InertialFilter`, which keeps the pose history and only needs to be told when the source switched.

**Animation graph**
- `Graph` (immutable, shared) built with `GraphBuilder`: number / flag / trigger parameters; state
  machines whose states play a clip, a 1D or 2D blend space, a directly weighted mix, a clip scrubbed
  by a parameter, or a nested machine; transitions with
  conditions, exit time, duration, fade curve, start offset, interruption source and optional phase
  synchronisation (two gaits as separate states stay in step while they cross-fade); any-state
  transitions; layers with masks, weights and override or additive mode; optional root motion.
- `Animator` (one per character): `update(dt)` advances time, takes transitions and returns the clip
  events that fired; `evaluate` produces the pose and changes nothing (`evaluate_cached` does the same
  through per-character cursors); `curve` reads a named curve
  blended as the poses are; `snapshot` / `restore` / `digest` for rollback and comparison.

**Inverse kinematics and procedural adjustment**
- `two_bone_ik`: analytic, with pole target, soft reach limit, optional stretch and tip orientation.
- `aim_chain`: look-at / aim across a chain with per-joint weights and angle limits.
- `fabrik` and `ccd` for chains of any length.
- `FootPlacement`: ground height and normal per foot → smoothed pelvis offset, leg IK, ankle tilt.
- `WeightRamp` for easing a reach in and out; `SpringChain` for jiggle bones.
- `rotate_in_model`, `set_model_rotation`, `translate_in_model`: edit one joint in model space, the
  building blocks for animation written in code.

**Physics hand-over**
- `drive_targets` / `drive_velocities`: a pose as joint-drive targets, relative to the nearest
  ancestor that has a body. `adopt_bodies`: rigid-body transforms read back into a pose.
  `blend_physical`: animated and physical poses mixed per joint. `ModelPose::velocities` gives each
  joint's model-space velocity between two ticks.

**Retargeting**
- `Retargeter`: joint-name mapping between skeletons with rest-pose compensation in model space.
  `MirrorMap`: left/right mirroring that tolerates differing local axes, of a pose each tick or of a
  whole clip once (`mirror_clip`).

## Contract

- **Determinism.** No float arithmetic, clocks, threads, files or hashed containers. The same inputs
  give the same bits. Floats exist only in the `_f32` builder methods (import) and the `[f32; 16]`
  exports (render), both converting through `renew-fixed`.
- **Joint order.** A joint's parent always has a lower index. Every loop relies on it.
- **Who owns what.** `Skeleton`, `Clip` and `Graph` are immutable and shared. `Pose`, `ModelPose`,
  cursors and scratch buffers belong to the caller. `Animator`, `FootPlacement`, `SpringChain`,
  `Inertializer` and `ClipPlayer` hold per-character state and each has a `digest()` over everything
  that can affect its future; accelerators (cursors, scratch) are left out.
- **`update` is the simulation step; `evaluate` is a pure function of the animator.** A server that
  never evaluates a pose stays in step with a client that does.
- **Events** fire from every playing state on every layer, including ones at zero weight;
  `FiredEvent::weight` says how much the clip was contributing, so the game decides what to ignore.
  An event fires when playback reaches or passes it, in either direction, once per crossing:
  each update covers a half-open stretch of playback (the point it reaches, not the point it
  started from), so every event fires once per pass however the ticks fall. At a loop's wrap the
  end of one pass and the start of the next both belong to the update that reaches the wrap; a
  ping-pong turn is one crossing. Blend-space states follow the same rule.
- **Nothing the graph waits for is lost.** An exit time on a state that plays once (or an exit time
  counted in passes) is a level: once reached it stays reached until the transition can be taken. On
  a looping state an exit time within one pass comes round every loop. A trigger stays set until an
  update in which a transition uses it, and is cleared at the end of that update.
- **Time.** Playback keeps the fraction of a tick its stored time cannot hold, so a state advances
  exactly on average at any rate. A negative time step is treated as zero everywhere (`update`,
  `ClipPlayer::advance`, `CrossFade::advance`, the solvers). Playing backwards is a negative speed,
  not a negative step: clips then run backwards, but fades — including those of a machine nested in
  a state played backwards — still run forwards and finish.
- **Every entry point is total.** Indices out of range, poses of the wrong length, reversed limits and
  extreme numbers are skipped, clamped or refused with an error as each function's documentation says;
  none panics, and solver passes, resampled keys and loop counts are bounded.
- **Layers.** On an override layer above the base, a state with nothing to play contributes nothing:
  the layers below show through, and fading into an action fades the layer in.
- **Spaces.** IK targets and poles are in model space. Right-handed, +Y up, `a * b` applies `b` first.
- **Rotation interpolation** is a normalised lerp along the shorter arc when keys are close and a true
  slerp when they are far apart (more than about 35° of rotation), chosen per key pair.
- **Untrusted bytes.** `Clip::decode`, `Skeleton::decode` and `Animator::restore` return an error for anything that is not
  exactly what `encode` / `snapshot` produce for a compatible clip or graph; they never panic. The
  two decoders take time about `n log n` in the input's size and reserve memory at most a small
  multiple of it (about ten times, as decoded values widen to `Fixed`).
- **Cost.** 100 characters of 60 joints, each sampling two clips, blending, converting to model space
  and writing a palette, take 0.8 ms on one otherwise idle performance core of the development machine
  (release build) and up to 1.5 ms with the machine busy; the same work driven through the graph
  measures the same within a tenth. A twelve-sample directional blend space costs 0.5 µs a query.

## What is not there

- No file formats: an importer builds skeletons and clips through the builders.
- Precision is 2⁻¹⁶ per component. A hierarchy with a very small scale high up (a 0.01 root scale from
  a centimetre-authored file) keeps about three significant digits in everything below it; bake the
  unit scale into translations at import instead.
- Solvers compose rotations along the chain and ignore non-uniform scale above the solved joints.
- Joint limits exist only as the per-joint angle limits of `aim_chain` and `SpringBone`; FABRIK and
  CCD are unconstrained.
- A nested machine has one runtime state. When its state is left and re-entered while the old
  instance is still fading out, both show the same nested machine: it advances once per update,
  carries on rather than restarting, and the two do not cross-fade with each other.
- A machine blends at most eight outgoing states at once. A ninth interruption inside one fade drops
  the weakest of them, which can move the pose by up to that state's share in one tick.
- `fabrik` and `ccd` make at most 64 passes; `resampled` and `mirror_clip` refuse to make more than
  65 536 keys in a track or 1 048 576 keys in all (about 80 MB at most while they work; trim a long
  take first); `events_over` follows a ping-pong span for at most four passes, and reports a looping
  span as long as the clip or longer as one pass.
- The graph itself cross-fades; for inertialised transitions give transitions zero duration and run
  the evaluated pose through an `InertialFilter`, switching when `transition_started` is true.
- Retargeting keeps the target's bone lengths and does not re-plant hands or feet; run foot placement
  or IK afterwards where contact matters.
- Blend spaces mix clips, not other blend spaces; layers are not synchronised with each other; a
  layer's weight is set from code, not bound to a parameter.
- No motion matching, no animation compression beyond key reduction and quantisation, no blend-shape
  storage (scalar curves carry the weights; the mesh side owns the shapes).

## Using renew-anim 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-anim = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-anim --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
