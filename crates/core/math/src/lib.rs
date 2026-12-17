//! The `f32` mathematics of presentation: vectors, matrices, a
//! quaternion, transforms, intersection and culling shapes, linear
//! colour, data packing and a few lighting and jitter helpers — plus
//! [`Alpha`], the render interpolation factor, and
//! [`quantize_pointer`], the pointer's float-to-integer seam. Those
//! two live here because this is the crate a simulation is
//! mechanically forbidden from reaching.
//!
//! ```
//! use renew_math::{Aabb3, Frustum, Mat4, Ray, Rect, Sphere, Vec2, Vec3};
//!
//! // A camera, its projection, and what it can see.
//! let eye = Vec3::new(0.0, 2.0, 8.0);
//! let view = Mat4::look_at(eye, Vec3::ZERO, Vec3::Y);
//! let projection = Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1);
//! let frustum = Frustum::from_view_projection(&(projection * view));
//! let crate_box = Aabb3::new(Vec3::splat(-0.5), Vec3::splat(0.5));
//! assert!(frustum.intersects_aabb(crate_box));
//!
//! // Picking: the ray under the centre of a 1280x720 viewport, built
//! // from the projection and the camera transform kept apart.
//! let viewport = Rect::from_xywh(0.0, 0.0, 1280.0, 720.0);
//! let ray = Ray::from_camera_viewport(
//!     &projection.inverse().expect("a lens inverts"),
//!     &view.affine_inverse().expect("a view is rigid"),
//!     Vec2::new(640.0, 360.0),
//!     viewport,
//! )
//! .expect("a non-empty viewport");
//! // It starts on the near plane, 0.1 in front of the eye.
//! let hit = ray.intersect_sphere(Sphere::new(Vec3::ZERO, 1.0));
//! assert!(hit.is_some_and(|t| (t - (eye.length() - 0.1 - 1.0)).abs() < 1e-3));
//! ```
//!
//! # Contract
//!
//! - **Conventions.** Right-handed, +Y up. An object's local +Z is
//!   forward and -X is its right; a camera looks down its local -Z.
//!   Angles are radians. `a * b` applies `b` first.
//! - **Clip space.** [`Mat4::look_at`] is a rigid right-handed view;
//!   [`Mat4::perspective`], [`Mat4::perspective_infinite`] and
//!   [`Mat4::orthographic`] map it to the engine clip space the camera
//!   crate defines: reversed depth in `[0, 1]` (near is one, far is
//!   zero), view +Y at clip `-y`, and view +X at clip `-x`. The last
//!   clause is what makes an outward counter-clockwise triangle a front
//!   face, and it means **screen-right is view -X**: the picture on
//!   screen is the mirror image of the right-handed world (a viewer's
//!   right, `forward x up`, lands on the screen's left). That is the
//!   engine-wide convention today, reproduced here so one engine has one
//!   clip space; un-mirroring it is a coordinated change of `CLIP_X` in
//!   this crate, the camera crate's view basis and the rasteriser's
//!   front-face rule, and has not been made.
//! - **Precision far from the origin.** World-space `f32` coordinates
//!   are spaced about `|p| * 6e-8` apart. Anything derived from a
//!   combined view-projection matrix inherits that spacing at the eye's
//!   distance; [`Ray::from_camera_ndc`] and
//!   [`Frustum::camera_split_corners`] take the projection and the
//!   camera transform apart and work in view space instead.
//! - **Hostile numbers.** No function here panics in a release build,
//!   loops on a float, or allocates. NaN and infinite inputs produce the
//!   result each item documents (a miss, a fallback, `None`, or a
//!   propagated NaN where nothing better is defined). The one exception
//!   is integer-vector division, which keeps Rust's panics — by zero,
//!   and `i32::MIN` by -1 — and [`IVec2::checked_div`] and friends are
//!   the total forms.
//! - **Documented layout.** Types that reach a GPU are `#[repr(C)]`
//!   with their layout stated in their docs and held by compile-time
//!   assertions; [`Vec4`] and [`Mat4`] are 16-byte aligned.
//! - **Deterministic.** Pure scalar IEEE-754 arithmetic — bit-identical
//!   results for the same build on the same platform. No clock, no
//!   filesystem, no allocation and no global state anywhere in this
//!   crate.
//! - **Degenerate input has a defined answer.** [`Vec3::normalize`] of
//!   a vector with no direction is zero ([`Vec3::try_normalize`]
//!   reports it instead), inverses return `Option`, and look rotations
//!   and view matrices fall back to a finite basis. Where a
//!   precondition is asserted instead ([`Quat::normalize`],
//!   [`Quat::from_axis_angle`]) the item says so.
//! - **Colours are linear.** [`Color`] is linear RGB with straight
//!   alpha; authored encodings are converted with the exact sRGB
//!   transfer function.

// Diagnostics are not this crate's job; the standard output macros are
// banned by construction, not convention.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Every public item says what it does and in which units or convention.
#![warn(missing_docs)]
// Formulas here are written in the letters their derivations use — `a`,
// `b`, `c` for a triangle, `x`, `y`, `z`, `w` for components, `s` and `t`
// for parameters. Renaming them to satisfy a length rule would make the
// code harder to check against the mathematics, not easier.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "mathematical notation; see the comment above"
)]

mod aabb;
mod affine2;
mod alpha;
mod capsule;
mod closest;
mod color;
mod frustum;
mod ivec;
mod jitter;
mod mat3;
mod mat4;
mod obb;
mod pack;
mod planar;
mod plane;
mod quantize;
mod quat;
mod ray;
mod rect;
mod scalar;
mod sh;
mod sphere;
mod transform;
mod vec;

pub use aabb::Aabb3;
pub use affine2::Affine2;
pub use alpha::Alpha;
pub use capsule::Capsule;
pub use closest::{
    barycentric, barycentric_2d, barycentric_interpolate, closest_point_on_segment,
    closest_point_on_segment_2d, closest_point_on_triangle, closest_points_on_segments,
    closest_segment_parameters, point_in_triangle_2d, segment_parameter, segment_parameter_2d,
    triangle_area, triangle_normal,
};
pub use color::{Color, linear_to_srgb, srgb_to_linear};
pub use frustum::Frustum;
pub use ivec::{IVec2, UVec2};
pub use jitter::{JitterRng, halton, hash_2d, hash_3d, hash_combine, hash_to_unit, hash_u32};
pub use mat3::Mat3;
pub use mat4::{Mat4, perspective_depth, perspective_distance};
pub use obb::Obb;
pub use pack::{
    f16_to_f32, f32_to_f16, octahedral_decode, octahedral_encode, pack_octahedral_snorm16,
    pack_rgb10a2, pack_rgb10a2_snorm, pack_snorm8, pack_snorm16, pack_unorm8, pack_unorm16,
    unpack_octahedral_snorm16, unpack_rgb10a2, unpack_rgb10a2_snorm, unpack_snorm8, unpack_snorm16,
    unpack_unorm8, unpack_unorm16,
};
pub use planar::{
    line_intersection_2d, point_in_polygon, polygon_centroid, polygon_signed_area,
    segment_intersection_2d, segment_intersection_parameters_2d,
};
pub use plane::Plane;
pub use quantize::quantize_pointer;
pub use quat::Quat;
pub use ray::{Ray, TriangleRay};
pub use rect::Rect;
pub use scalar::{
    approx_eq, clamp_total, clamp01, damp, delta_angle, inverse_lerp, lerp, lerp_angle,
    move_towards, move_towards_angle, ping_pong, remap, remap_clamped, repeat, smooth_damp,
    smootherstep, smoothstep, spring, step, wrap_angle,
};
pub use sh::SphericalHarmonics9;
pub use sphere::Sphere;
pub use transform::Transform;
pub use vec::{Vec2, Vec3, Vec4};

// Every layout the documentation states, held at compile time (the
// vectors and matrices hold their own beside their definitions).
// `Transform`, `Obb`, `Capsule`, `Ray` and `Frustum` are not `#[repr(C)]`:
// the compiler may order their fields, so they are not for raw upload.
const _: () = {
    use core::mem::{align_of, size_of};
    assert!(size_of::<Quat>() == 16 && align_of::<Quat>() == 4);
    assert!(size_of::<Aabb3>() == 24 && align_of::<Aabb3>() == 4);
    assert!(size_of::<Color>() == 16 && align_of::<Color>() == 4);
    assert!(size_of::<Rect>() == 16 && align_of::<Rect>() == 4);
    assert!(size_of::<Plane>() == 16 && align_of::<Plane>() == 4);
    assert!(size_of::<Sphere>() == 16 && align_of::<Sphere>() == 4);
    assert!(size_of::<SphericalHarmonics9>() == 108 && align_of::<SphericalHarmonics9>() == 4);
    assert!(size_of::<IVec2>() == 8 && size_of::<UVec2>() == 8);
};
