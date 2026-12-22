# renew-curve

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/curve) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Motion over time: the functions and small state machines that make a
value move the way a designer wants. Easing, keyframed curves,
gradients, springs, tweens, timers and noise, all in `f32` on the
presentation side, depending only on the maths crate. The manifest in `Cargo.toml`
is authoritative for maturity, dependencies and core status.

**At a glance**

- Easing functions, keyframed curves and colour gradients
- Springs, smoothing, tweens, timers and cooldowns
- Value, gradient and simplex noise; trauma-driven shake
- Presentation-side `f32`, frame-rate independent, no allocation while evaluating

## What exists

- **Easing** (`ease`): the standard set — sine, quad, cubic, quart,
  quint, expo, circ, back, elastic, bounce, each in / out / in-out —
  plus smoothstep, CSS `cubic-bezier` and CSS `steps`. As an `Ease`
  value (plain data, storable) and as plain `fn(f32) -> f32`.
- **`Animatable`**: the trait behind everything generic here,
  implemented for `f32`, `Vec2`, `Vec3`, `Vec4`, `Quat` (shortest-arc
  slerp), `Color` and `[f32; 4]`.
- **`Curve<T>`**: keys with per-key interpolation (constant, linear,
  cubic Hermite with in/out tangents and weights), tangent modes (free,
  automatic, clamped, flat, linear), pre/post wrap (clamp, loop,
  ping-pong), seamless loops (`close_loop`), binary-search and
  cached-cursor evaluation, derivatives, baking to a table.
- **`Gradient`**: independent colour and alpha keys; blended, fixed
  (banded), or blended perceptually (Oklab).
  **`MinMaxCurve`** / **`MinMaxGradient`**: a parameter that is a
  constant, a range, a curve, or a range between two curves — the
  caller supplies the per-instance random number.
- **Springs and smoothing**: `exp_smooth`, `smooth_damp` (scalar, angle,
  vectors), `Spring<T>` and `SpringQuat` (any damping ratio, stepped in
  closed form), `SecondOrder<T>` (frequency, damping, response).
- **Tweens**: `Tween<T>` (from, to, duration, ease, delay, repeat, yoyo)
  reporting `TweenEvents`; `Sequence<T>` for typed chains; `Timeline`
  for sequences, parallel groups, labels and markers over untyped
  `Span`s.
- **Time**: `Timer`, `Cooldown` (with charges), `Stopwatch`, and
  `TimeScale` — a stack of scale layers with hit-stop and smooth
  restore.
- **Noise** (`noise`): value, improved gradient and simplex noise in
  2D/3D/4D (and 1D value/gradient), cellular noise with three metrics,
  fBm / ridged / turbulence, domain warping, gradient noise with its
  exact gradient, 2D and 3D curl noise built on it, and tileable
  variants. Hash based: a `Noise` is a seed.
- **`Shake`**: trauma-driven noise shake for position and rotation with
  decay, plus directional kicks on a spring.
- **Plain data**: `to_data` / `from_data` on `Curve`, `Gradient`,
  `MinMaxCurve`, `MinMaxGradient` and `Ease` — flat lists of `f32` any
  save format can carry, validated on the way back in.

## Contract

- **Presentation only.** Floats throughout; nothing here may feed a
  deterministic simulation.
- **The caller owns time and chance.** Every `update` takes `dt` in
  seconds; nothing reads a clock. Nothing draws random numbers: noise
  is a pure function of seed and position, and randomised parameters
  take the random number as an argument.
- **Frame-rate independent.** Springs, smoothing, tweens, timers and
  the time-scale integrate exactly: one step of `dt` equals many steps
  that sum to it, as long as the target does not change in between.
  `SecondOrder` is exact for an input that moves in a straight line
  across each step. The one exception: `smooth_damp` with its speed
  limit biting depends on the step by a few percent (it still never
  passes the target).
- **No allocation while evaluating.** `sample`, `update`, `evaluate`
  and every noise function are allocation-free; only builders and
  `to_data` allocate.
- **Ranges.** Easings map 0 to 0 and 1 to 1 (CSS steps excepted, as in
  CSS) and may overshoot in between where that is their purpose.
  Smooth noise returns `[-1, 1]`, ridged and turbulence `[0, 1]`,
  cellular distances are non-negative. Gradients take `[0, 1]`.
- **Colours are linear RGBA with straight alpha.**
- **An empty curve is not an error**: it evaluates to the type's rest
  value (zero, identity rotation, white).
- **Total for every number.** Times, durations and parameters are
  floats a caller or a data file may set to anything. A time step that
  is not finite or is negative counts as zero and changes nothing; a
  duration that is not a number or is negative counts as zero, and an
  infinite one never ends; a normalised position that is not a number
  reads as 0 (so `age / lifetime` with both zero is the start of a
  gradient); a sample time that is not a number reads as the start of
  the curve; a noise coordinate that is not finite reads as 0. Nothing
  panics or hangs, no count handed back exceeds a million per call, and
  an object given one bad number is healthy afterwards: a spring or
  second-order follower ignores a kick, target or target velocity that
  is not finite, and repairs a value written into it that is not.
- **Finite in, finite out.** Finite keys give finite tangents, samples
  and derivatives, and their plain data loads back: slopes and sums
  that would overflow `f32` (values near its limits, key times a hair
  apart) are worked in `f64` and saturate at the largest finite value.
  The same holds for gradient blends, min–max values and springs.

## Notes on behaviour

- Tangents are slopes in value per unit time. A weight of one third is
  the ordinary Hermite; other weights make the segment a Bézier in
  (time, value), solved for time at evaluation.
- Rotation curves keep consecutive keys in the same quaternion
  hemisphere; cubic rotation segments blend components and renormalise.
- `Gradient` in fixed mode holds each key's value *up to* that key's
  time.
- Every smooth noise is normalised by its peak, found by searching
  positions and gradient choices, so the bases share the range
  `[-1, 1]`; simplex noise still spends more time near its extremes
  than gradient noise does, and 4D gradient noise reaches its peak so
  rarely that ordinary samples stay within about ±0.73. Simplex
  contributions vanish at the faces
  of their simplices (a reach of one half, squared), so the field has
  no creases. The tileable fractal sums use gradient noise where
  simplex is asked for, because the simplex lattice does not wrap on
  whole cells; `simplex2_tiled` tiles by a torus embedding instead.
- Cellular noise finds the two nearest points exactly at every jitter.
- Noise coordinates are `f32`: keep them within a few thousand cells of
  the origin. The field looks stepped near 1e5 and is constant from
  1.7e7.
- A seed is hashed once when a `Noise` is made; no simple relation
  between two seeds gives related fields.
- `smooth_damp` is exact without a speed limit; while the limit bites
  its result depends on the step by a few percent, and one call travels
  at most `max_speed × smooth_time`.
- A looping curve owns `[start, end)`: its value at the end is its
  value at the start. Two keys at one time are a step, and the curve on
  either side does not bend toward the other half.
- A tween of no length starts and finishes in its first update. A
  tween's clock is a whole number of cycles plus the seconds into the
  current one, so a million-fold repeat runs at the same pace in its
  last cycle as in its first, and an endless one after a week. A chain
  that ends in an endless hold plays the moves before it.
- `Timeline::update` reports each cue once, in the order it happened;
  at one instant, running clips finish before labels, markers and clip
  starts, and a clip of no length starts before it finishes. Seeking
  re-arms the cues at and after the playhead; adding something that
  reaches past the end of a finished timeline wakes it (a label or
  marker exactly at its end does not, so `Finished` is not reported
  twice). Building a timeline costs time linear in its size.
- `SecondOrder` is solved in terms of how far the input moved over the
  step, never of a speed divided out of it, so a vanishing step is as
  safe as a long one.
- Weighted (Bézier) curve segments and CSS `cubic-bezier` easing solve
  for time to `f32` precision; for a hot loop over many instances bake
  the curve into a table (`Curve::bake_into`).

## What is not here

- Animation clips, skeletons and blending of poses — that is the
  animation crate's business; a `Curve<T>` is one channel, not a clip.
- A tween *manager* that owns targets and writes into them. Tweens are
  values the caller keeps and reads; nothing here holds a reference to
  what it animates.
- Splines through space with arc-length parameterisation (the camera
  crate has a sampled path for its dolly rig).
- Analytic derivatives for value, simplex and cellular noise (gradient
  noise has them, and curl noise is built on those).
- Text formats. `to_data` is numbers only; naming and file layout
  belong to the save layer.

## Using renew-curve 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-curve = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-curve --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
