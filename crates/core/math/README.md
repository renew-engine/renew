# renew-math

Core crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/core/math) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The `f32` mathematics of presentation: everything rendering, geometry,
cameras, UI and effects compute with. Plain `Copy` data, no allocation,
no dependencies.

A simulation never uses this crate — it is mechanically forbidden from
reaching it — and takes its arithmetic from the fixed-point crate
instead. That is also why the two float seams the engine's edges need
live here: `Alpha` (the render interpolation factor) and
`quantize_pointer` (window coordinates to integers).

## What exists

| Area | Items |
| --- | --- |
| Vectors | `Vec2`, `Vec3`, `Vec4` with the full operator set, plus integer `IVec2`, `UVec2` |
| Rotation | `Quat`: axis-angle, Euler (yaw/pitch/roll), arcs, look rotations, slerp/nlerp |
| Matrices | `Mat3`, `Mat4` (column-major): TRS, view and projection matrices, general and affine inverse, decomposition; `Affine2` for 2D |
| Transforms | `Transform` (translation, rotation, scale) with composition and the object axes |
| Shapes | `Ray`, `Plane`, `Sphere`, `Aabb3`, `Obb`, `Capsule`, `Frustum`, `Rect` — containment, overlap, ray hits, closest points; `TriangleRay` for one ray against many triangles |
| Queries | closest points on segments and triangles, barycentric weights |
| Colour | `Color` (linear RGBA) with exact sRGB, hex, HSV, Oklab and premultiplication |
| Scalars | `lerp`, `remap`, `smoothstep`, `damp`, `smooth_damp`, `spring`, angle wrapping and interpolation |
| Packing | half floats, UNORM/SNORM, 10-10-10-2 words, octahedral normals |
| Lighting | `SphericalHarmonics9`: project radiance, read back irradiance |
| Jitter | `JitterRng`, coordinate hashes, the Halton sequence — presentation randomness only |

Per-item contracts are in the doc comments; the source is the reference.

## Contract

- **Conventions.** Right-handed, +Y up. An object's local +Z is forward
  and -X is its right; a camera looks down its local -Z. Angles are
  radians (colour hue is degrees). `a * b` applies `b` first.
- **Clip space is the engine's, as the camera crate defines it.**
  `Mat4::look_at` is a rigid right-handed view. `Mat4::perspective`,
  `perspective_infinite` and `orthographic` map it to reversed depth in
  `[0, 1]` (near is one, far is zero), view +Y to clip -y, and view +X
  to clip -x — so their product with `look_at` equals the camera
  crate's view-projection, and outward counter-clockwise triangles are
  front faces. Screen-right is therefore view -X, and the picture is
  the mirror image of the right-handed world (a viewer's right,
  `forward x up`, lands on the screen's left). That is the engine's
  convention today; whether to un-mirror it is an open engine-level
  decision, not made here. `Mat4::screen_space` is the projection for
  pixel-space 2D. A unit test restates the camera crate's formulas and
  holds the two together.
- **Documented layout.** Types that reach a GPU or a file are
  `#[repr(C)]` with their layout in their docs and held by compile-time
  assertions: `Vec2` 8 bytes, `Vec3` 12, `Vec4`, `Quat`, `Color`,
  `Rect`, `Plane` and `Sphere` 16, `Aabb3` 24, `Affine2` 24, `Mat3` 36,
  `Mat4` 64, `SphericalHarmonics9` 108; `Vec4` and `Mat4` are 16-byte
  aligned. `Transform`, `Obb`, `Capsule`, `Ray` and `Frustum` are not
  `#[repr(C)]` and are not for raw upload.
- **Total on hostile numbers.** No function panics in a release build,
  loops on a float, or allocates. NaN, infinities, zero and reversed
  ranges give the answer each item documents: ray tests miss,
  inverses answer `None` (never a `Some` with infinities), helpers fall
  back to a stated value. Integer-vector `/`, `div_euclid` and
  `rem_euclid` keep Rust's panics — by zero, and `i32::MIN` by -1 —
  even in release builds; `checked_div`, `checked_div_euclid` and
  `checked_rem_euclid` are the total forms. `clamp_total` clamps against bounds that come
  from data without `f32::clamp`'s panic.
- **Precision at game scale.** Ray–sphere and ray–capsule tests work
  from perpendicular offsets, so they stay exact at any distance;
  `Ray::intersect_triangle` is watertight (a ray through a shared edge
  or vertex hits one of its triangles; `TriangleRay` does its per-ray
  set-up once for mesh and tree loops). `Sphere::transformed` bounds
  the largest stretch of any basis, sheared ones included, from above.
  World-space `f32` points are
  spaced about `|p| * 6e-8` apart: `Ray::from_ndc` and
  `Frustum::split_corners` read directions from the combined matrix in
  homogeneous form and reach that floor, and
  `Ray::from_camera_ndc` / `Frustum::camera_split_corners` take the
  projection and the camera transform apart, work in view space, and
  are what a camera kilometres from the origin should use.
- **Deterministic.** Pure scalar IEEE-754 arithmetic: the same build on
  the same platform gives the same bits. No clock, no filesystem, no
  allocation, no global state — the first two are rejected at lint time
  by [clippy.toml](https://github.com/renew-engine/renew/blob/main/crates/core/math/clippy.toml).
- **Degenerate input has a defined answer.** `normalize` of a vector
  with no direction is zero (`try_normalize` reports it instead), and
  very long or very short vectors still normalize; inverses return
  `Option` and judge singularity without units; `decompose` keeps the
  pose of a node scaled to zero; look rotations and view matrices fall
  back to a finite basis rather than producing NaN. The exceptions are
  stated where they occur: `Quat::normalize` and `Quat::from_axis_angle`
  assert their preconditions in debug builds.
- **Colours are linear.** `Color` holds linear RGB with straight alpha.
  Hex codes, 8-bit pixels and HSV are sRGB-encoded and are converted
  with the exact piecewise transfer function, not a 2.2 power.
- **Containment rules.** `Aabb3` includes its boundary. `Rect::contains`
  is half-open (minimum edges in, maximum edges out) and
  `Rect::intersects` needs shared area, so adjacent rectangles never
  both claim a point.

## Thread safety

Everything is `Copy` plain data with no interior state, so every type
is `Send + Sync`: sharing is copying.

## Testing

Unit tests beside each type pin the identities that catch real
mistakes: matrix inverse and decompose/recompose, quaternion round
trips, the projection conventions on hand-computed points, frustum
containment, ray hits, colour and half-float round trips — and the
cases that fail at game scale: spheres and capsules thousands of radii
away, picking rays and cascade slices with the camera kilometres from
the origin, rays through terrain-grid vertices and shared edges.
`tests/properties.rs` adds property tests in two tiers — bit-exact laws
on a stated domain, and labelled tolerance properties.
`tests/hostile.rs` calls every module with NaN, infinities, zero,
negative and reversed arguments. The crate-level example is a
doc-test.

## What is not here

- Double-precision types, and any SIMD beyond what the compiler
  vectorizes from the aligned layouts.
- `Transform` cannot represent shear: composing a non-uniformly scaled
  parent with a rotated child, or inverting such a transform, is exact
  only through `Mat4`.
- Curves, splines, easing families and coherent noise (the curve crate
  has them).
- Swept (continuous) queries, and convex shapes beyond boxes, spheres
  and capsules. No front-face-only or segment (maximum distance) form
  of the triangle test, and no ray form with a precomputed inverse
  direction for box slabs in tree traversal (triangles have
  `TriangleRay`).
- Colour spaces beyond linear/sRGB, HSV and Oklab (no HSL, no wide gamuts).
- Anything a simulation may use: see the fixed-point crate.

## Status

The type surface is what the presentation crates build against;
breaking it is avoided and additions arrive with a consumer. The
`[package.metadata.renew]` table in
[Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/core/math/Cargo.toml)
is authoritative for maturity and manifest metadata.

## Key decisions

- **One clip space, defined once.** The projections here reproduce the
  camera crate's clip space, including the sign of clip X, rather than
  the textbook right-handed form — two cameras in one engine that
  disagree by a mirror is worse than either convention. The sign lives
  in one constant (`CLIP_X` in `mat4.rs`); changing the engine's
  handedness on screen is that constant, the camera crate's view basis
  and the rasteriser's front-face rule, together.
- **A defined answer over a debug assertion** for the inputs
  presentation code meets every frame: a zero velocity normalizes to
  zero, an eye at its target still yields a view matrix.
- **Scalar code, SIMD-ready shape.** Portable SIMD is not available on
  the stable toolchain; the aligned layouts and single-pass kernels are
  what compilers already vectorize, and they keep the intrinsics door
  open.
- **Column-major matrices**, matching the graphics APIs the engine
  targets; `a * b` applies `b` first.
- **`f32` only.** Double precision arrives with a consumer that needs
  it.
- **Shapes take `impl Borrow`** on ray and frustum tests, so a shape
  can be passed by value or by reference without a second method.
- **Camera-relative forms beside the combined-matrix ones.** Picking
  and cascade fitting take the projection and the camera transform
  apart rather than a double-precision type: the view-space numbers
  are the size of the lens, and only one rigid transform touches world
  scale.

## Using renew-math 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-math = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-math --open` for the API reference.
This crate is at `internal` maturity. Its API can change between releases.
