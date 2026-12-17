//! Fixed-point arithmetic, for simulation code whose output has to reproduce
//! bit-for-bit on every target.
//!
//! # Why this crate exists
//!
//! Rust guarantees IEEE 754 semantics for `f32` and `f64` *operators*, and
//! that guarantee stops at the operators: `sin`, `cos` and their siblings are
//! the platform's maths library, and are permitted to differ between targets.
//! A simulation that calls them has no cross-target claim to make.
//!
//! Integer arithmetic is bit-identical everywhere, with nothing to police.
//! That is the whole argument.
//!
//! # Contract
//!
//! - **Q47.16 in an `i64`.** 16 fractional bits: a resolution of 2⁻¹⁶, and a
//!   range of ±2⁴⁷. See [`Fixed`] for why those numbers and not others.
//! - **No float arithmetic, anywhere.** Every operation — the transcendental
//!   functions, the rotations, the geometry kernels — is integer arithmetic.
//!   The only place an `f32` or `f64` appears is the boundary: `from_f32`,
//!   `to_f32` and their siblings, which exist for importing authored data and
//!   for handing finished state to presentation, and are never called inside
//!   a simulation step. Even those do no float arithmetic: they take the
//!   IEEE-754 bit pattern apart with shifts, so the crate-wide denial below
//!   stands without an exemption.
//! - **Every operation is deterministic and target-independent.** No operation
//!   here consults a clock, an allocator, an environment variable, or anything
//!   whose value could differ between two machines running the same build.
//! - **Overflow saturates, in every build profile, and is counted.** Never
//!   wraps, never differs between debug and release. See [`saturations`].
//!
//! # What is here
//!
//! - [`Fixed`], the scalar: arithmetic, rounding, `sqrt`, `exp`, `ln`, `pow`,
//!   and trigonometry in radians.
//! - [`Angle`], a binary fraction of a turn: `sin`, `cos`, `tan`, `atan2`,
//!   `asin`, `acos`, and conversion to and from radians and degrees.
//! - [`Vec2`], [`Vec3`], [`Quat`], [`Mat3`], [`Transform3`]: the spatial
//!   vocabulary a simulation is written in.
//! - [`Aabb3`], [`Ray3`], [`Plane3`] and the [`geometry`] kernels: closest
//!   points and ray tests, decided by exact integer arithmetic.
//! - [`Wide`], a product that has not been narrowed, for comparisons that
//!   must not round.
//! - [`Fine`], a Q31.32 scalar for reciprocals and small coefficients, with
//!   [`FineVec3`] and [`FineMat3`] for inverse inertias.
//! - [`FineQuat`], orientation state at Q62 that integrates slow turns a
//!   [`Quat`] is too coarse to hold.
//! - [`Affine3`] for transforms with scale, and the planar [`Transform2`],
//!   [`Rot2`], [`Aabb2`], [`Ray2`] and [`Mat2`].
//! - Bézier, Catmull–Rom and Hermite segments on the scalar and the vectors,
//!   and [`Ease`], the tween shapes.
//! - Decimal text: `"9.81".parse::<Fixed>()` and `Display`, by integer
//!   arithmetic.
//! - [`int`], overflow-free `mul_div` and directed division for plain
//!   integers.
//! - [`noise`], value and gradient noise that is a pure integer function of
//!   a seed and a position.
//! - [`Digest`], the FNV-1a hash a simulation folds its state into.

// This crate is arithmetic; it does not print. And it is the crate simulation
// arithmetic is written in, so a float operator here would defeat its only
// purpose — denied rather than left to review, and there is no `allow` below.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::float_arithmetic)]

mod affine;
mod angle;
mod convert;
mod curve;
mod digest;
mod fine;
mod fine_quat;
pub mod geometry;
pub mod int;
mod mat3;
pub mod noise;
mod numeric;
mod planar;
mod quat;
mod raw;
mod saturation;
mod scalar;
mod shapes;
mod text;
mod transform;
mod trig;
mod vector;
mod vector_ops;
mod wide;

pub use affine::Affine3;
pub use angle::Angle;
pub use curve::Ease;
pub use digest::Digest;
pub use fine::{Fine, FineMat3, FineVec3};
pub use fine_quat::FineQuat;
pub use mat3::Mat3;
pub use planar::{Aabb2, Mat2, Ray2, Rot2, Transform2};
pub use quat::Quat;
pub use saturation::{Saturations, saturations};
pub use scalar::Fixed;
pub use shapes::{Aabb3, Plane3, Ray3};
pub use text::ParseFixedError;
pub use transform::Transform3;
pub use vector::{Vec2, Vec3};
pub use wide::Wide;
