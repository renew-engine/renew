# renew-geom

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/geom) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Geometry construction: building and transforming meshes in code, and asking spatial questions of them.

**At a glance**

- Over twenty primitives with normals, tangents and texture coordinates
- Curves, paths with rotation-minimising frames, sweeps, extrusion and lathes
- Mesh operations: normals, welding, clipping, subdivision, simplification and LOD chains
- Height-field terrain in chunks, Poisson-disc scattering, a triangle BVH and convex hulls

Everything here produces, edits or queries a `renew_mesh::MeshData` (indexed triangles with optional
attribute streams). The crate is `f32`, presentation-side, and depends only on `renew-math` and
`renew-mesh`. Its manifest is in `Cargo.toml` (`[package.metadata.renew]`).

## What exists

| Module | What it gives you |
|---|---|
| `primitives` | Box, subdivided box, rounded box, quad, plane, grid, UV sphere, icosphere, hemisphere, cylinder, cone, frustum, capsule, torus, disc, annulus, prism, pyramid, wedge, stairs, tube (hollow cylinder), arrow — each with normals, tangents and `uv0`. |
| `curve` | The `Curve` trait (position, derivative; tangent, length and closest parameter provided) and its curves: line, polyline, circular arc (also through three points), quadratic and cubic Bézier (with splitting), Bézier spline with per-knot handles, Hermite, Catmull-Rom (centripetal by default), uniform cubic B-spline, helix, catenary (a hanging rope); `ArcLengthTable` for parameter ↔ distance. |
| `path` | `Path`: a curve sampled into oriented frames and measured in metres. Rotation-minimising frames, authored roll (banking) about the centre line or a pivot line, sampling by distance, closest point with lateral and vertical offsets (over the whole path or within a window of distance, for paths that pass over themselves), curvature, split, slice, join, append, offset (parallel) curves, reversal, in-place rebuild. `PathBuilder`: composite paths from analytic segments — straight, turn, pitch, crest, dip, rise, bumps, S-bend, vertical loop, helix, twist, corkscrew, or any custom shape — with frames continuous across every join. |
| `sweep` | `Profile` (2D cross-sections with per-vertex normal, `u` and colour; hard or smooth corners; several pieces in one) swept along a path with caps, taper, twist, colour along the length, texture `v` by distance, sub-ranges, dashes and resampling; into a fresh mesh or a kept one. Corners are mitred (the section laid in the plane halving the turn, so legs of any lengths meet squarely), and the inside of a bend too tight for the profile pinches instead of folding; capped ends close on the walls wherever they stop. Also `extrude` and flat `polygon` (both with holes), `lathe` (closed profiles, capped part turns), `loft`, and `bend` / `bend_repeated`, which lay an existing mesh (a fence panel, a railing section) along a path. |
| `triangulate` | Ear-clipping triangulation of polygons with holes. |
| `ops` | Flat, smooth (angle-weighted) and crease-angle normals; tangents; weld and unweld; merge with a transform; transform; flip winding; bounds; split by material; cut by a plane (`clip`, `slice`) with the cut capped; midpoint and Loop subdivision; simplification by quadric error metrics (with the error of the result) and LOD chains; smoothed outline normals; planar, box, cylindrical and spherical UV projection; vertex ambient occlusion; vertex-cache and vertex-fetch optimisation; collision triangle soup; watertightness, volume, surface area and centre of mass. |
| `bvh` | A triangle bounding volume hierarchy (binned surface-area heuristic): closest-hit and any-hit ray casts, sphere and box overlap, closest point, point-inside test. |
| `hull` | 3D convex hull (quickhull), exact or within a vertex budget. |
| `terrain` | `Heightfield`: grid of heights (floats, or 8/16-bit samples) → mesh with normals, chunks with levels of detail and skirts, height and normal lookup, ray cast by walking the grid. |
| `scatter` | Seeded Poisson-disc and jittered-grid point sets over a rectangle or polygon; area-uniform and Poisson-disc points over a mesh surface. |

```rust
use renew_geom::path::PathBuilder;
use renew_geom::sweep::{Profile, SweepOptions, sweep};
use renew_geom::bvh::Bvh;
use renew_math::Vec3;

// A banked road: straight, a left-hand bend, then over a hill.
let road = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
    .straight(20.0)
    .bank(-0.3)
    .turn(30.0, 1.2)
    .bank(0.0)
    .crest(40.0, 6.0)
    .build();
let mesh = sweep(
    &Profile::ribbon(8.0),
    &road,
    &SweepOptions { uv_per_metre: 0.25, ..SweepOptions::default() },
);
// Where does a point dropped from above land on it?
let bvh = Bvh::from_mesh(&mesh);
let hit = bvh.ray_cast(Vec3::new(0.0, 50.0, 10.0), -Vec3::Y, 100.0);
assert!(hit.is_some());
```

## Contract

- **Space.** Right-handed, `+Y` up, metres, radians. Triangles wind counter-clockwise seen from their front.
- **Texture coordinates.** Origin at the image's top left; `v` runs down. Generated primitives map each
  surface unmirrored as seen from outside.
- **Tangents.** `xyz` points along increasing `u`; `w` is the sign for which `cross(normal, tangent) * w`
  points toward decreasing `v` — the glTF convention. `ops::compute_tangents` follows MikkTSpace: per-face
  tangents, vertices that agree in position, normal and texture coordinate treated as one, sums weighted
  by the angle each face subtends in the normal's plane, and a split where mirrored and unmirrored faces
  share a vertex. It does not reproduce two refinements of the reference implementation (keeping apart
  faces that touch at a vertex without sharing an edge, and borrowing tangents for faces whose texture
  coordinates have no area), so results match it on ordinary meshes but are not guaranteed bit-identical.
- **Frames.** A path frame's tangent is the rider's forward (`+Z`), its normal the rider's up (`+Y`), and
  its binormal `tangent × normal` the rider's right (`-X`). Positive roll leans the up vector to the
  right. A sweep profile's `x` lies along the binormal and its `y` along the normal.
- **Texture `v` on sweeps** is distance along the path times `SweepOptions::uv_per_metre`, measured from
  the path's start whatever range is swept, so one path swept in several ranges tiles without a break.
- **Watertight by position.** Closed primitives, capped sweeps, extrusions and lathes put vertices that
  must be doubled (hard edges, texture seams) at bit-identical positions, so welding by position — which
  `ops::collision_soup`, `ops::is_watertight`, Loop subdivision and simplification all do — recovers a
  closed surface.
- **Total for any arguments.** Every public function returns, in bounded time and memory, whatever
  numbers and meshes it is given; none panics. What happens to bad input is decided, and stated on each
  function:
  - A size, radius, height or length means its magnitude, and one that is NaN or infinite counts as zero.
  - Counts are raised to the fewest that make the shape, lowered to `primitives::MAX_COUNT` (4096) each,
    and scaled down together so that no generated mesh exceeds `MAX_VERTICES` (2²² vertices). Sweeps thin
    their cross-sections to fit. A heightfield is not bound by that: `Heightfield::from_fn` builds any
    field up to `terrain::MAX_FIELD_SAMPLES` (8193 × 8193) as asked and samples a larger one more
    coarsely over the same extent; a field too large for one mesh gives an empty `to_mesh` and is drawn
    in chunks. Samples along curves and paths, and points per scattering call, are limited to
    `MAX_SAMPLES` (2²⁰).
  - A primitive whose sizes leave it without area or volume (a zero size it needs, a cone of no height,
    a torus whose tube reaches its axis) is an empty mesh, never a broken one.
  - A path keeps only points it can measure between (finite, within 1e15), so its length is always
    finite; a distance that is NaN counts as zero.
  - A ray that is no ray (origin not finite, direction zero or not finite, reach NaN or negative) hits
    nothing. Infinity is the reach that means "no limit".
  - A point set too dense for its region is refused with `GeomError::TooLarge` rather than returned
    empty, which would read as "no room".
  - Operations that read a mesh's index list leave a mesh with a broken one untouched; a material run
    that is not whole triangles is cut back to the ones it holds. Positions that are already NaN are
    carried through, not repaired.
- **Rays do not leak.** Ray casts test triangles in the ray's own sheared space, where the edge two
  triangles share is evaluated identically for both: a ray cannot pass between them at any distance.
- **Origin-independent.** Orientation, area and volume are computed relative to the geometry itself, in
  double precision, so a metre-sized footprint kilometres from the origin is treated like one at it.
- **Deterministic.** No clock, no filesystem, no threads, no global state. The same inputs give the same
  output; scattering takes an explicit seed.
- **Allocation.** Builders and operations allocate their results; that is construction-time work. The
  two things meant to run every frame do not: `Path::set_points` rebuilds a path in place and
  `sweep::sweep_into` refills a kept mesh from kept working memory, so a rope or cable re-swept each frame
  allocates nothing once its buffers have grown. BVH queries never allocate (overlap queries append to a
  buffer the caller keeps).
- **Outline normals.** `ops::store_outline_normals` writes, per vertex, the normal averaged over every
  vertex at the same position. `OutlineStream::Uv1` stores it octahedral-encoded in `uv1` (decode shown on
  `ops::octahedral_encode`); `OutlineStream::Tangents` stores it in `tangents.xyz` with `w = 1`, for meshes
  that are not normal-mapped.
- **Simplification** only removes vertices, never moves them, so every stream of the survivors is intact.
  It collapses by position, keeps seams and hard edges on their lines, never pulls an open boundary inward,
  and refuses collapses that would flip a face, turn one more than sixty degrees from its original
  facing, fold a solid flat, or pinch the surface. Its error measure is geometric
  distance only; texture stretch is not measured.

## Two crates touch meshes

`renew_mesh::MeshData` has a few inherent operations of its own (normals, tangents, transform, weld,
append). They are separate implementations from the ones in `ops` here, and the two tangent constructions
do not give the same per-vertex result: tangents for a mesh must come from the same one its normal map
was baked against. This crate's is the angle-weighted construction described above.

## Seeing it

`cargo run -p renew-geom --example world -- out.png` builds a road, terrain, props and primitives with
this crate and draws them with the scene renderer, offscreen. The renderer and the image writer are
development dependencies of that example only.

## What is not there

- **Boolean (CSG) operations.** Union, difference and intersection of meshes are out of scope. (Cutting by
  a single plane is there: `ops::clip` and `ops::slice`.)
- Curves with rational weights (NURBS), bevels and chamfers, and remeshing. An arch or a curved
  staircase is a sweep (a rectangle along an arc) rather than a primitive of its own.
- Attribute-aware simplification error (texture and normal deviation), and simplification that repositions
  vertices.
- Acceleration structures for moving geometry: the BVH is built once and not refitted.
- Heightfield holes, overhangs, and stitched (crack-free without skirts) LOD transitions.
- Texture atlas generation (unwrapping) and lightmap UV packing.

## Using renew-geom 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-geom = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-geom --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
