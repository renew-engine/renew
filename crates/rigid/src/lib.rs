//! Deterministic rigid-body dynamics in fixed-point 3D.
//!
//! A [`World`] holds bodies, colliders and joints and advances them with
//! [`World::step`]. All arithmetic is `renew_fixed` fixed point: the same
//! calls in the same order give the same [`World::digest`] on every machine,
//! and a cloned world replays identically, which is what rollback needs.
//!
//! Units are metres, seconds, kilograms and radians; +Y is up.
//!
//! ```
//! use renew_fixed::{Fixed, Vec3};
//! use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};
//!
//! let mut world = World::new(WorldConfig::default());
//! let ground = world.create_body(&BodyDesc::fixed());
//! world.create_collider(ground, &ColliderDesc::plane()).unwrap();
//! let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, 2, 0)));
//! world.create_collider(ball, &ColliderDesc::sphere(Fixed::HALF)).unwrap();
//! for _ in 0..120 {
//!     world.step(Fixed::from_ratio(1, 60));
//! }
//! let height = world.body(ball).unwrap().position().y;
//! assert!(height > Fixed::from_ratio(4, 10) && height < Fixed::from_ratio(6, 10));
//! ```

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::print_stdout, clippy::print_stderr)]
// Fixed-point kernels are dense in deliberate integer casts and short
// mathematical names; these pedantic lints would bury the code in attributes.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::module_name_repetitions,
    clippy::needless_range_loop,
    clippy::collapsible_if,
    clippy::struct_excessive_bools
)]

mod body;
mod bvh;
mod ccd;
mod cluster;
mod collider;
mod contact;
mod direct;
mod figure;
mod gjk;
mod handle;
mod hull;
mod hull_build;
mod joint;
mod math;
mod mesh;
mod narrow;
mod query;
mod raycast;
mod row;
mod shape;
mod solver;
mod step;
mod weld;
mod world;

pub use body::{AxisLocks, Body, BodyDesc, BodyKind, MassProperties};
pub use collider::{Collider, ColliderDesc, Combine, Material};
pub use contact::{ContactEvent, ContactPair, ContactPhase, ContactPoint, Manifold, TriggerEvent};
pub use figure::{BoneDesc, Figure, FigureDesc};
pub use handle::{BodyHandle, ColliderHandle, JointHandle};
pub use hull::ConvexHull;
pub use hull_build::MAX_HULL_POINTS;
pub use joint::{
    AngularDrive, AxisMotion, Joint, JointDesc, JointKind, Limit, Motor, SixDof, Spring,
};
pub use mesh::{HeightField, TriMesh};
pub use query::{PointHit, QueryFilter, QueryScratch, RayHit, ShapeContact, ShapeHit};
pub use renew_physics3d::{Aabb, Filter};
pub use shape::Shape;
pub use world::{Diagnostics, World, WorldConfig};

use renew_fixed::Fixed;

/// π, as used for shape volumes.
pub(crate) const PI: Fixed = Fixed::PI;

/// What can go wrong when building things in a [`World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RigidError {
    /// The body handle does not name a live body.
    StaleBody,
    /// The collider handle does not name a live collider.
    StaleCollider,
    /// The joint handle does not name a live joint.
    StaleJoint,
    /// The shape has a non-positive size or too few vertices.
    InvalidShape,
    /// Meshes, height fields and planes can only be attached to static or kinematic bodies.
    ShapeNeedsStaticBody,
    /// The points given for a convex hull do not span a volume.
    DegenerateHull,
    /// The mesh has an out-of-range index or no usable triangle.
    InvalidMesh,
    /// The height field's dimensions and data do not agree.
    InvalidHeightField,
    /// A joint needs two different bodies.
    SameBody,
    /// The articulated-figure description is inconsistent (bad parent index, no bones).
    InvalidFigure,
}

impl core::fmt::Display for RigidError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::StaleBody => "the body handle does not name a live body",
            Self::StaleCollider => "the collider handle does not name a live collider",
            Self::StaleJoint => "the joint handle does not name a live joint",
            Self::InvalidShape => "the shape has a non-positive size or too few vertices",
            Self::ShapeNeedsStaticBody => {
                "meshes, height fields and planes need a static or kinematic body"
            }
            Self::DegenerateHull => "the points do not span a volume",
            Self::InvalidMesh => "the mesh has an out-of-range index or no usable triangle",
            Self::InvalidHeightField => "the height field's dimensions and data do not agree",
            Self::SameBody => "a joint needs two different bodies",
            Self::InvalidFigure => "the figure description is inconsistent",
        })
    }
}

impl std::error::Error for RigidError {}
