# renew-fixed

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/fixed) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Fixed-point arithmetic for simulation code whose output has to reproduce
bit-for-bit on every target.

**Status: `bootstrap`.** Interface churn expected. See
[`Cargo.toml`](https://github.com/renew-engine/renew/blob/main/crates/fixed/Cargo.toml) for the machine-readable manifest — maturity,
dependencies and core status live there, not here.

## Why this exists

Rust guarantees IEEE 754 semantics for `f32` and `f64` *operators*, and the
guarantee stops there. `sin`, `cos` and their siblings come from the platform's
maths library and may differ between targets by an ulp. A simulation that calls
them cannot claim to reproduce across machines.

Integer arithmetic is bit-identical everywhere, with nothing to police. That is
the entire argument, and it is why physics is written in this type rather than
in floats.

## The representation

`Q47.16` in an `i64`: 16 fractional bits, resolution 2⁻¹⁶ ≈ 0.0000153, range
±2⁴⁷ ≈ ±1.4 × 10¹⁴.

Sixteen rather than thirty-two fractional bits **because physics squares
things**. A squared value has to fit the type that stores it, so the range that
matters is not what is representable but what is *squarable* — the square root
of the representable range:

| | representable | squarable |
|---|---|---|
| Q47.16 | ±1.4 × 10¹⁴ | **±1.2 × 10⁷** |
| Q32.32 | ±2.1 × 10⁹ | **±4.6 × 10⁴** |

Two hundred and fifty-six times the working room, for a resolution already
finer than anything a game perceives.

## What the API refuses

**No float arithmetic, anywhere.** Every function here — the transcendentals,
the rotations, the geometry kernels — is integer arithmetic, and the crate root
denies `clippy::float_arithmetic` with no exemption below it.

**That rule asks two questions, because one is not enough.** The first is
whether a crate denies `clippy::float_arithmetic`, and that deny flags
operators. It does not flag method calls: `a.mul_add(b, c)` and `a.sin()`
compile clean under it, which was measured rather than assumed. So the second
question is whether the crate also bans those methods by name in its
`clippy.toml`, beside the bans for the clock and the filesystem. **`mul_add` is
the reason the second question exists** — whether the multiply and the add
round once or twice is a property of the target and the lowering rather than of
the source. **This repository has measured it**: `tests/angles.rs` in this crate
records a sine reference built with `mul_add` that differed between machines,
passing the accuracy test on one platform and failing on another.

Values are constructed from integers: `from_int`, `from_ratio` (how `9.81` is
written without a float ever existing — `from_ratio(981, 100)`), `from_milli`,
and `from_bits` for serialisation. All are `const fn`, because game constants
are written at compile time.

Values also come from text. `"9.81".parse::<Fixed>()` reads decimal digits by
integer arithmetic, correctly rounded, so a tuning table loaded from a file
gives the same bits on every machine without a float parser in the path.
`Display` prints the shortest decimal that reads back as the same value;
`Debug` prints the raw pattern.

### The float boundary

`from_f32`, `to_f32`, `from_f64`, `to_f64` exist on `Fixed`, with array forms
on `Vec2`, `Vec3`, `Quat` and `Transform3`. **They are for import and
presentation only** — bringing an authored mesh or animation clip in, handing a
finished pose to a renderer — and are never called inside a simulation step.

They do no float arithmetic either. A conversion is a change of representation:
the IEEE-754 bit pattern is taken apart, or put together, with integer shifts,
which is exact and identical on every target. `from_f64` rounds to nearest with
ties away from zero, like every other rounding here; NaN becomes zero and
infinities saturate. `to_f64` is exact for any value below 1.3 × 10¹¹.

## Two behaviours worth knowing before you use it

**Multiplication rounds to nearest, ties away from zero — not by shifting.**
The obvious implementation, `(a as i128 * b as i128) >> 16`, uses an arithmetic
shift, which rounds toward negative infinity and is therefore *asymmetric under
negation*: `(-a) * b` and `-(a * b)` differ for some inputs. Deterministic, and
still wrong for physics, because a body moving left and the same body moving
right would then accumulate different error. There is a property test for this,
and it fails against the shift — verified by swapping one in.

**Overflow saturates, in every build profile, and is counted.** It never wraps
and never differs between debug and release: behaviour that differed by profile
would mean the release behaviour is the one no test ever exercises. Saturation
is silent by itself, so `saturations()` reports how many times it happened on
this thread, and a test asserts zero the way the frame loop's allocation gate
does. The counter is thread-local, which is both what the threading standard
already sanctions and the right shape — simulation is single-threaded, so
per-thread is per-simulation.

## Vectors

`Vec2` and `Vec3` over `Fixed`, as two concrete types rather than one generic
over dimension — the same choice the physics contract makes for the same
reason: a dimension-generic vocabulary infects every signature with a bound,
and writing `dot` twice costs less than every caller reading one.

`unit` is the normalisation for new code: rounded to nearest (half a raw unit
per component) at any magnitude, in 64-bit arithmetic, with `cross_unit` for a
normal taken from an exact cross product. `normalize` keeps the bits existing
code reproduces against. `angle_between` and `signed_angle_to` go through the
arctangent of exact products, so they stay accurate near zero and near a half
turn, where the arccosine of a dot product does not.

Beyond the operators: `dot`, `cross`, `length`, `distance`, `lerp`,
`component_min/max/mul`, `abs`, `clamp_length`, `move_towards`, `reflect`,
`project_onto_unit`, `reject_from_unit` (also spelled `slide_along`, the inner
step of move-and-slide), `any_orthonormal_pair`, and `dot_wide` /
`length_squared_wide`, which return a `Wide` that cannot overflow or round —
the forms to compare with.

`normalize` is fallible, because the zero vector is a value a simulation
legitimately produces and an assertion on a path that runs every frame is the
wrong shape; `normalize_or_zero` and `normalize_or` say what to do instead.
**The result is unit-length only to the type's resolution** — four parts in
65536 — so compare squared lengths against a tolerance rather than expecting
exactly one.

`Vec2::perpendicular` is a quarter turn and is **exact** (a swap and a
negation); `Vec2::rotate` by an `Angle` rounds.

`dot` and `cross` round each product, as they always have. `dot_fused`,
`cross_fused` and the general `Fixed::sum_of_products` add the products at
full width and round once: half a raw unit of error instead of up to one and a
half, and less work. They are what the matrix products are built from.

## Curves and easing

Cubic and quadratic Bézier, Catmull–Rom and Hermite segments, on `Fixed`,
`Vec2` and `Vec3`. The weights are formed as exact integers and the sum is
rounded once, so a segment passes through its end points bit for bit and a
curve moved far from the origin is the same curve — the weights sum to exactly
one.

`Ease` is the usual set of thirty-one tween shapes as a plain enum, so a
transition can be named in data and hashed with the state it belongs to. Every
shape is exactly 0 at 0 and 1 at 1, and each `Out` shape is exactly its `In`
shape turned about the centre.

## Angles

`Angle` is a binary angle: **a full turn is 2³² units**, so an angle is a
`u32` and wrapping is exact integer overflow. That is the reason for the
representation rather than a convenience. In radians the modulus is 2π, which
is irrational and therefore not representable, so every wrap would lose
precision and two machines wrapping at different moments would drift apart.
Here, adding a full turn is the identity, exactly, forever — and `from_degrees`
lands on the cardinal angles exactly.

Radians exist where a formula needs them: `Angle::from_radians` /
`to_radians`, and `Fixed::sin`, `cos`, `tan`, `atan2`, `asin`, `acos` taking
and returning radians. Note that `Fixed::PI` is the nearest representable
value to π and not π: `Angle::from_radians(Fixed::PI)` is 4 341 units short of
`Angle::HALF`. Fractions of a turn are written with the `Angle` constants.

## Rotations and poses

`Quat` is a unit quaternion, `Mat3` a 3×3 matrix stored by columns, and
`Transform3` a rotation plus a translation with no scale. Right-handed, +Y up,
local +Z forward and −X right; `a * b` applies `b` first.

**Unit length is an invariant, not a hope.** Every operation that returns a
`Quat` computes its four components from exact products at full width and
rounds once, in the same step that brings the result to unit length. `Mul`,
`nlerp`, `slerp` and `integrate` all end there, so ten thousand products later
a rotation is exactly as unit as when it was built — a test integrates for
10 000 steps and checks.

- `integrate` uses the exponential map, not the first-order `q + ½ωq·dt`, so
  a constant spin's step is the right size at any step size — but see below
  for what rounding that step to sixteen bits does to a slow one.
- `slerp` takes the short way round and *is* `nlerp` when the two rotations
  are within about three and a half degrees: there the two differ by a
  thirtieth of a raw unit.
- `rotate` and `to_mat3` divide out whatever the stored quaternion lacks of
  unit length, so a rotated vector keeps its length to the final rounding.
- `Mat3::inverse` is the exact adjugate over the exact determinant with one
  rounding per element, so an inertia tensor of a few thousandths inverts as
  accurately as one of a few million. Exact while every element is below
  2³⁸ raw (4.2 million units); past that each column is scaled by its own
  power of two, so a diagonal tensor stays exact at any spread of sizes and
  small elements sharing a column with a huge one lose low bits. A rotated
  tensor shares every column, and with a wide spread the loss can be total:
  a rotated `diag(1e9, 1e-4, 1e-4)` inverts more than 100 % off and still
  returns `Some`. Invert a world-frame tensor in its local frame and rotate
  the result — `FineMat3::inverse_of` on the diagonal, then `similarity`.
- `to_euler_yxz` decomposes exactly where yaw and roll can be told apart.
  Next to the poles a quaternion rounded to 2⁻¹⁶ cannot tell them apart, so a
  roll it does not resolve from zero is reported as zero and folded into yaw
  (moving the rotation by at most 2⁻¹³ rad): a rotation built without roll
  reads back without roll at every pitch, which is what a camera that keeps
  yaw and pitch needs.

**What sixteen fractional bits cost.** A quaternion's components resolve about
3 × 10⁻⁵ radians. Rotating a vector therefore lands within a raw unit or two
per unit of its length of the exact answer: rotate local offsets, not world
positions. Composing three rotations in the two possible groupings differs by
up to about 70 raw units on positions within ±10 and 0.1 units within ±1 000.

**A `Quat` cannot accumulate a slow rotation.** `integrate` and
`rotate_towards` round all four components to 2⁻¹⁶ every step, and a step
whose effect on a component is under half of that is lost, so the damage
reaches well above the 2⁻¹⁶-radian step itself. Measured over ten minutes at
sixty steps a second about a tilted axis: at 0.05°/s the rotation does not
move at all; 0.1°/s ends 22° off, 0.2°/s 15° off, 1°/s 5° off, and even
90°/s a quarter of a degree off; at low rates it turns about the wrong axis. `rotate_towards` with a limit
under 2 × 10⁻⁵ radians a call never arrives. **Integrated orientation belongs
in a `FineQuat`.**

### Orientation state: `FineQuat`

`FineQuat` is a unit quaternion with its components at Q62, the state form
beside the `Quat` interchange form — the same split as `Fine` beside `Fixed`.
`integrate` forms the half step `ω·dt/2` exactly (the product of two `Fixed`
values is exact at Q32, and Q62 holds it) and takes its exponential at Q62, so
any non-zero `ω·dt` moves the orientation, at its rate and about its axis; the
rounding is 2⁻⁶² a step. Ten minutes at sixty steps a second ends within about
10⁻¹⁴ radians of the exact rotation at every rate from 0.05°/s to 90°/s
(measured; the test asserts 10⁻⁷). The series behind the exponential takes
only the terms the step needs and multiplies by stored coefficients, so a step
costs about a fifth more than `Quat::integrate`. `rotate_towards` steps by exactly the limit about the axis
to the target, so a limit of one `Angle` unit still moves and the number of
calls to arrive is the angle over the limit, rounded up; its limit is read
signed, like `Angle::approach` (a negative limit does not move), where
`Quat::rotate_towards` keeps the unsigned reading it was published with. `to_quat` rounds each
component to nearest for rotating vectors, building matrices and handing poses
on; `from_quat` normalises a `Quat` exactly. `to_bits`/`from_bits` are the
serialised form and `Digest::write_fine_quat` digests it.

`Affine3` is a `Mat3` and a translation, for what a rigid pose cannot hold:
scale, and the shear that non-uniform scale under rotation produces. It
composes, inverts, and comes apart into scale and rotation again.

## Two dimensions

In the plane a rotation is one number, and the type for it already exists.
`Transform2` stores an `Angle`: composing poses adds angles with no rounding
at all, there is nothing to renormalise, and a turn too small for a `Fixed`
radian still accumulates (`Transform2::integrate` forms it from the full-width
product). `Rot2` is that angle's sine and cosine at thirty fractional bits,
taken once and applied to many vectors. `Aabb2`, `Ray2` and `Mat2` mirror
their 3D counterparts, `Mat2::solve` included.

## The fine scalar

`Fixed` trades fractional bits for range, which is right for positions and
velocities and wrong for a reciprocal. The inverse mass of a one-tonne body
is 0.001 — 65.5 raw units, so rounded to one part in 131, and the body then
answers every impulse as though it weighed 0.8% more or less than it does.

`Fine` is the same idea with the point moved: Q31.32, resolution 2.3 × 10⁻¹⁰,
range ±2.1 × 10⁹. It holds that inverse mass to four parts in a million.
Products of a `Fine` and a `Fixed` come back as a `Fixed` rounded once, so
state stays in `Fixed` and only the coefficients a simulation multiplies *by*
— inverse masses, inverse inertias, compliances, decay factors — are carried
finer. `FineVec3` and `FineMat3` do the same for inverse inertia tensors:
`FineMat3::inverse_of` inverts a `Mat3` exactly and keeps the result fine, and
`similarity` takes it from the body frame to the world frame.

## Geometry

`Ray3`, `Plane3`, `Aabb3`, and the kernels in `geometry`: closest point on a
segment, between two segments, on a triangle and on a box; barycentric
weights; ray against triangle, sphere, capsule and box; and in two dimensions
orientation, point-in-triangle, point-in-polygon, polygon area, segment
crossing, and rays against circles, capsules and segments.

**They work on raw integers at full width**, where differences and products
are exact, so every region and sign test is decided by the true sign rather
than a rounded one; only the final division rounds. Two things follow:

- **Ray–triangle is watertight** for coordinates within ±2³⁹ raw
  (8.4 million units): a ray through an edge or corner shared by two
  triangles hits at least one. Beyond that the operands are scaled down per
  triangle and the guarantee lapses.
- **Points are not quantised by their parameter.** The closest point on a
  hundred-kilometre segment is good to a raw unit; the parameter is carried at
  62 bits until the point is formed.

`Aabb3::ray_cast` rounds its entry down and its exit up, and
`Aabb3::transformed` rounds outward: both are conservative, which is what a
bounding-volume hierarchy needs. Rays treat shapes as solid — an origin inside
hits at zero.

## Noise

`noise` has value noise, gradient noise and their fractal sums in two and
three dimensions, as pure integer functions of a seed and a position. A
simulation that generates part of its world — heights that bodies collide
with, deposits an economy counts — gets the same world on every machine.
Results are in `[-1, 1]`; gradient noise is zero at every lattice point and
has no visible grid. `noise::cell_hash` is the per-cell hash on its own.

## Plain integers

`int::mul_div` and its floor and ceiling forms scale an `i64` by a ratio with
the product taken in 128 bits, and `int::div_floor`, `div_ceil` and
`div_round` divide with a stated rounding. None of them panics; a zero divisor
or a result that does not fit is `None`.

## Digest

`Digest` is standard FNV-1a 64 with typed writers (`write_fixed`,
`write_vec3`, `write_quat`, …). Integers go in little-endian at their declared
width on every target, and lengths as 64 bits (`write_len`), so a digest never
depends on the pointer width. A simulation's `digest()` writes every field
that can change future behaviour, in index order.

## Error bounds

Measured by `tests/angles.rs`, `tests/accuracy.rs` and `tests/differential.rs`
over irregular sweeps against a double-precision reference. The quaternion
rows are against the exact operation on the rotations the stored quaternions
represent. "Unit" is one in the last place of the
result: 2⁻¹⁶ for a `Fixed`, 2⁻³² of a turn for an `Angle`.

| Function | Worst error | How |
|---|---|---|
| `Fixed` `*`, `/`, `mul_div`, `from_ratio` | 0.5 unit | exact, rounded to nearest, ties away from zero |
| `Fixed::sqrt`, `Wide::sqrt`, `length` | below 1 unit, never above the true value | `isqrt`, floor |
| `Angle::sin`, `cos`, `sin_cos` | 1.03 units | 513-entry quarter-turn table, rounded linear interpolation |
| `Angle::sin_cos_precise`, `Fixed::sin`, `cos` | 0.5000 unit | Taylor series at Q30 after folding to an octant |
| `Angle::tan` | 0.5001 unit where `|cos| ≥ ½`; nearer the poles, half a unit plus 2⁻⁵⁸ relative | quotient of the Q30 sine and cosine; near a pole the cotangent of the distance to it at Q62 |
| `Fixed::tan` (radians) | half a unit plus 2⁻⁵⁸ relative at every angle, the last ones before a pole included | reduced to a Q80 fraction of a turn (not through an `Angle`), then the Q62 tangent or, near a pole, cotangent |
| `Angle::atan2` | 0.5012 unit; exact on the axes and diagonals | 40 shift-and-add rotations at 61 bits |
| `Angle::asin`, `acos` | 0.5011 unit; exact at −1, 0, 1 | `atan2` of the argument and its cofunction at Q48 |
| `Fixed::asin`, `acos`, `atan2` (radians) | 0.5000 unit | the above, converted |
| `Fixed::exp` | 0.5000 unit up to x = 26; then half a unit plus 2⁻⁵⁸ relative, 6.5 units at the top of the range | `2ᵏ·eʳ`, 18-term series at Q62 |
| `Fixed::ln`, `log2` | 0.5000 unit | `k·ln2 + 2·atanh` series at Q62 |
| `Fixed::pow` (fractional exponent) | 0.50 unit for results below 10¹⁶ raw; tens of units near the top of the range | `exp(y·ln x)` carried at Q62 between the two |
| `Fixed::powi`, `pow` (whole exponent) | 0.5 unit (rounded once) when `|raw|^|n|` fits 126 bits (and `|n| ≤ 6` for a negative `n`); else exact when the power fits 64 bits, and otherwise 0.5 unit plus about `|n|·2⁻⁶³` relative | the exact integer power rounded once; else squaring on a 64-bit mantissa with its own exponent, a negative power inverted before the one rounding |
| `Fixed::damp` | within a raw unit of the closed form | the decay factor kept at Q62 |
| `FineQuat::integrate`, `*` | 1.6 units of 2⁻⁶² per component per step (the exponential, against a 60-digit reference) | exact half step, exponential at Q62 (series to 2⁻⁶⁴), one rounding |
| `Vec2`/`Vec3::normalize` | unit to 4 parts in 65 536 | scaled up before the root |
| `Quat` normalisation, `Quat * Quat` | 0.500 unit per component | exact product, scaled to 30 bits, one rounded division |
| `Quat::slerp`, `from_scaled_axis` | 0.500 unit per component | Q30 weights on exact components, same normalisation |
| `Quat::rotate` | 0.83 unit of vector error (measured to length 17; about one more per 2³⁰ of length) | full-width products, `1 / |q|²` divided out |
| `Vec2`/`Vec3::unit` | 0.5 unit per component | scaled to 30 bits, one rounded division |

The tabulated `Angle::sin` and `cos` are kept as they are — existing
simulations reproduce against them — and remain the cheap choice. The precise
kernel costs a short polynomial instead of a table read and is what the
rotation types use internally.

## What is not here

- **Projection and 4×4 matrices.** `Affine3` covers scale and shear;
  perspective belongs to presentation and its float maths.
- **Oriented boxes, convex hulls, GJK/EPA, swept tests.** The kernels here are
  the building blocks; narrow-phase algorithms belong to the physics crates.
- **Two-dimensional inverse-inertia types.** `Fine` is a scalar, which is
  all a planar body's inverse inertia is; there is no `FineMat2`.
- **`f32` vectors.** Presentation maths lives in `renew-math`.

## Extension points

None. This is a value type; it has no trait to implement and no runtime
polymorphism. Growing it means adding operations here.

## Using renew-fixed 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-fixed = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-fixed --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
