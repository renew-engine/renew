//! Geometry construction: primitives, curves and paths, sweeps, mesh
//! operations and spatial queries.
//!
//! Everything here builds, edits or questions a [`renew_mesh::MeshData`]:
//! indexed triangles with optional attribute streams. The crate is pure
//! `f32` arithmetic on the presentation side — it never reads a clock,
//! touches a file or spawns a thread, and the same inputs always give the
//! same mesh.
//!
//! # Conventions
//!
//! - Right-handed, `+Y` up, metres. Triangles wind counter-clockwise seen
//!   from their front.
//! - Texture coordinates have their origin at the image's top left: `u`
//!   runs right, `v` runs down.
//! - A tangent's `xyz` points along increasing `u`; its `w` is the sign
//!   for which `cross(normal, tangent) * w` points toward *decreasing* `v`
//!   (the image's up), which is the glTF convention.
//! - Something riding a path looks along the frame's tangent (its local
//!   `+Z`), has the frame's normal as its up (`+Y`), and the frame's
//!   binormal `tangent × normal` on its right (`-X`).
//! - Every public function returns, in bounded time and memory, for any
//!   argument values; none panics. Sizes mean their magnitude; numbers
//!   that are NaN or infinite count as zero (or the point, ray or key
//!   they belong to is left out); counts are raised to the fewest that
//!   make the shape and lowered to stay within [`MAX_VERTICES`] and
//!   [`MAX_SAMPLES`]. Each function says what it does with bad input.
//!
//! # Example
//!
//! ```
//! use renew_geom::bvh::Bvh;
//! use renew_geom::ops;
//! use renew_geom::path::PathBuilder;
//! use renew_geom::sweep::{Profile, SweepOptions, sweep};
//! use renew_math::{Vec2, Vec3};
//!
//! // A road: straight, a banked left-hand bend, over a hill, round a loop.
//! let road = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
//!     .straight(20.0)
//!     .bank(-0.3)
//!     .turn(30.0, 1.2)
//!     .bank(0.0)
//!     .crest(40.0, 6.0)
//!     .vertical_loop(12.0, 10.0)
//!     .build();
//!
//! // Its surface: a deck eight metres wide with a red kerb on the right.
//! let deck = Profile::ribbon(8.0);
//! let kerb = Profile::polyline(&[Vec2::new(4.0, 0.0), Vec2::new(4.0, 0.3), Vec2::new(4.4, 0.3)])
//!     .with_color([1.0, 0.2, 0.2, 1.0]);
//! let options = SweepOptions {
//!     uv_per_metre: 0.25,
//!     ..SweepOptions::default()
//! };
//! let mesh = sweep(&deck.combined(&kerb), &road, &options);
//! assert_eq!(mesh.validate(), Ok(()));
//!
//! // Something riding it, 35 metres along, and where a stray point is
//! // relative to the road.
//! let rider = road.sample(35.0);
//! assert!((rider.tangent.length() - 1.0).abs() < 1e-4);
//! let near = road.closest_point(Vec3::new(1.0, 2.0, 12.0));
//! assert!((near.distance_along - 12.0).abs() < 1e-3 && (near.up - 2.0).abs() < 1e-3);
//!
//! // Queries against the surface, and the collider to hand to physics.
//! let bvh = Bvh::from_mesh(&mesh);
//! let ground = bvh.ray_cast(Vec3::new(0.0, 50.0, 10.0), -Vec3::Y, 100.0);
//! assert!(ground.is_some_and(|hit| hit.position.y.abs() < 1e-4));
//! let collider = ops::collision_soup(&mesh);
//! assert!(!collider.indices.is_empty());
//! ```
//!
//! # What is not here
//!
//! Boolean (constructive solid geometry) operations: union, difference
//! and intersection of meshes are out of scope.

#![forbid(unsafe_code)]
#![deny(clippy::print_stdout, clippy::print_stderr)]
#![warn(missing_docs)]
// Mesh construction is index arithmetic over `f32` data: counts become
// coordinates and coordinates become cell numbers on nearly every line,
// always within ranges a mesh can hold (indices are `u32`, vertex counts
// far below `f32`'s exact integer range matter only as ratios). The
// short names are the subject's own: `u`, `v`, `i`, `j`, `a`, `b`, `c`.
// Exact float comparisons are deliberate: predicates test for the very
// same stored coordinate, never for a computed near-equality. So are
// negated ones: `!(x > 0.0)` is how a NaN is sent down the refusing
// branch along with zero and the negatives, which `x <= 0.0` would not
// do.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::float_cmp,
    clippy::neg_cmp_op_on_partial_ord
)]

mod bake;
pub mod bvh;
pub mod curve;
mod cut;
#[cfg(test)]
mod hostile;
pub mod hull;
pub mod ops;
mod optimize;
pub mod path;
pub mod primitives;
pub mod scatter;
mod simplify;
#[cfg(test)]
mod smoke;
mod subdivide;
pub mod sweep;
pub mod terrain;
pub mod triangulate;
mod util;

/// The most vertices one generated mesh may hold. A request that would
/// exceed it has its counts scaled down to fit (primitives, lathes) or
/// its cross-sections thinned (sweeps). It does not limit a
/// heightfield's samples (see `terrain::MAX_FIELD_SAMPLES`), only what
/// one of its meshes may hold: `Heightfield::to_mesh` gives an empty
/// mesh for a field larger than this, which is drawn chunk by chunk with
/// `Heightfield::chunk_mesh` instead. About four million vertices: a few
/// hundred megabytes of streams and indices at the outside.
pub const MAX_VERTICES: usize = 1 << 22;

/// The most samples one call may take along a curve or a path, and the
/// most points one scattering call may return; larger requests are
/// lowered to it.
pub const MAX_SAMPLES: usize = 1 << 20;

/// Why an operation could not be carried out on the mesh it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeomError {
    /// A vertex stream the operation reads is absent.
    MissingStream(&'static str),
    /// The index list does not describe whole triangles over the vertices.
    InvalidIndices,
    /// The input has no extent in a direction the operation needs.
    Degenerate,
    /// The request would produce more than the stated limit allows
    /// (a point set too dense for its region, say). Nothing was built.
    TooLarge {
        /// About how many items the request amounts to.
        asked: u64,
        /// The most that are allowed.
        limit: u64,
    },
}

impl core::fmt::Display for GeomError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::MissingStream(stream) => {
                write!(
                    f,
                    "the mesh has no `{stream}` stream, which this operation reads"
                )
            }
            Self::InvalidIndices => {
                f.write_str("the index list does not describe whole triangles over the vertices")
            }
            Self::Degenerate => f.write_str("the input is degenerate: it has no usable extent"),
            Self::TooLarge { asked, limit } => {
                write!(
                    f,
                    "the request amounts to about {asked} items where at most {limit} are allowed"
                )
            }
        }
    }
}

impl std::error::Error for GeomError {}
