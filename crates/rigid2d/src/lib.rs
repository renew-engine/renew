//! Deterministic 2D rigid-body dynamics in fixed point: shapes, contacts,
//! joints, continuous collision and queries.
//!
//! A [`World`] holds bodies, shapes and joints and advances them with
//! [`World::step`]. All arithmetic is `renew_fixed` fixed point: the same
//! calls in the same order give the same [`World::digest`] on every machine,
//! and a cloned world replays identically, which is what rollback needs.
//!
//! Units are metres, seconds, kilograms and radians; +Y is up; angles are
//! counter-clockwise [`renew_fixed::Angle`]s.
//!
//! ```
//! use renew_fixed::{Fixed, Vec2};
//! use renew_rigid2d::{BodyDesc, ShapeDesc, World, WorldConfig};
//!
//! let mut world = World::new(WorldConfig::default());
//! let ground = world.create_body(&BodyDesc::fixed());
//! world
//!     .create_shape(ground, &ShapeDesc::segment(Vec2::from_ints(-20, 0), Vec2::from_ints(20, 0)))
//!     .unwrap();
//! let crate_ = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 4)));
//! world.create_shape(crate_, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF)).unwrap();
//! for _ in 0..120 {
//!     world.step(Fixed::from_ratio(1, 60));
//! }
//! let height = world.body(crate_).unwrap().position().y;
//! assert!((height - Fixed::HALF).abs() < Fixed::from_ratio(1, 100));
//! ```

#![forbid(unsafe_code)]
#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]
#![warn(missing_docs)]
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
    clippy::struct_excessive_bools,
    clippy::missing_panics_doc
)]

mod body;
mod cast;
mod distance;
mod events;
mod geometry;
mod handle;
mod hull;
mod joint;
mod manifold;
mod mass;
mod math;
mod mover;
mod query;
mod raycast;
mod shape;
mod solver;
mod step;
mod step_context;
mod tree;
mod world;

pub use body::{Body, BodyDesc, BodyKind};
pub use events::{
    ContactBeginEvent, ContactEndEvent, ContactHitEvent, ContactHooks, JointBreakEvent,
    PreSolveContact, SensorEvent,
};
pub use geometry::{
    Capsule, ChainSegment, Circle, Geometry, MAX_POLYGON_VERTICES, MassData, Polygon, Segment,
};
pub use handle::{BodyHandle, ChainHandle, JointHandle, ShapeHandle};
pub use joint::*;
pub use manifold::{Manifold, ManifoldPoint};
pub use mover::*;
pub use query::*;
pub use shape::{ChainDesc, Combine, Filter, Material, Shape, ShapeDesc};
pub use world::{ContactView, Counters, MAX_POSITION, World, WorldConfig};

/// What can go wrong when building things in a [`World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rigid2dError {
    /// The body handle does not name a live body.
    StaleBody,
    /// The shape handle does not name a live shape.
    StaleShape,
    /// The joint handle does not name a live joint.
    StaleJoint,
    /// The chain handle does not name a live chain.
    StaleChain,
    /// The geometry has a non-positive or out-of-range size.
    InvalidShape,
    /// The points given for a polygon do not enclose an area, or there are
    /// more than the most a polygon may have.
    DegeneratePolygon,
    /// A chain needs at least two points (three for a loop) with no two
    /// consecutive points closer than the linear slop.
    InvalidChain,
    /// A joint needs two different bodies.
    SameBody,
    /// A joint parameter is out of range (a negative length, a limit whose
    /// lower bound exceeds its upper one).
    InvalidJoint,
}

impl core::fmt::Display for Rigid2dError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::StaleBody => "the body handle does not name a live body",
            Self::StaleShape => "the shape handle does not name a live shape",
            Self::StaleJoint => "the joint handle does not name a live joint",
            Self::StaleChain => "the chain handle does not name a live chain",
            Self::InvalidShape => "the geometry has a non-positive or out-of-range size",
            Self::DegeneratePolygon => "the polygon points do not enclose an area or are too many",
            Self::InvalidChain => "the chain has too few points or points closer than the slop",
            Self::SameBody => "a joint needs two different bodies",
            Self::InvalidJoint => "a joint parameter is out of range",
        })
    }
}

impl std::error::Error for Rigid2dError {}
