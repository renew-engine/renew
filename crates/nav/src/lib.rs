//! Deterministic navigation: grids, graphs, navigation meshes, path search and local avoidance.
//!
//! # Contract
//!
//! - **Fixed-point only.** Every position, cost and velocity is a
//!   [`renew_fixed::Fixed`]; nothing here computes with a float.
//! - **Defined order.** Ids are dense `u32`s, containers are iterated in index
//!   order, and every tie in a search or a neighbour query is broken by id, so
//!   the same inputs give the same paths and the same crowd on every run.
//! - **Caller-owned scratch.** Searches take a reusable state object
//!   ([`Search`], [`JumpSearch`]) so a steady stream of queries does not
//!   allocate.
//! - **Digests.** State that changes over time ([`Grid`], [`WaypointGraph`],
//!   [`NavMesh`], [`PathService`], [`Crowd`]) has `digest()`.
//!
//! 2D navigation happens in a plane. For a 3D world that plane is XZ:
//! [`to_plane`] and [`from_plane`] convert.

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]
// Ids are `u32` by contract and container lengths are bounded where the
// containers are built, so conversions between `u32`, `i32` and `usize` are
// routine here rather than exceptional.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

mod bake;
mod crowd;
mod graph;
mod grid;
mod math;
mod navmesh;
mod orca;
mod search;
mod service;
mod steer;
mod surface;

use renew_fixed::{Fixed, Vec2, Vec3};

pub use bake::{BakeConfig, bake_polygons};
pub use crowd::{AgentId, AgentParams, AgentState, Crowd, CrowdConfig, MAX_NEIGHBOURS};
pub use graph::{MAX_TABLE_NODES, NextHopTable, WAYPOINT_AREAS, WaypointGraph};
pub use grid::{Cell, Connectivity, FlowField, Grid, GridGraph, JumpSearch};
pub use navmesh::{
    AreaFilter, LinkInfo, NAV_AREAS, NavMesh, NavMeshConfig, NavMeshGraph, NavMeshSurface,
    PathPoint, PathPointKind, PolygonInput, RayHit,
};
pub use orca::{OrcaAgent, OrcaLine, orca_agent_line, orca_segment_line, orca_solve};
pub use search::{DistanceField, Graph, ReverseGraph, Search, SearchStatus};
pub use service::{PathOutcome, PathResult, PathService, PathStatus, PathTicket};
pub use steer::{
    Neighbour, alignment, approach_velocity, arrive, cohesion, evade, flee, pursue, seek,
    separation, wander,
};
pub use surface::{Corner, GridSurface, OpenPlane, PathQuery, PathScratch, PathStep, Surface};

/// The id that means "no node", "no cell" or "no polygon".
pub const NONE: u32 = u32::MAX;

/// What can go wrong while building navigation data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavError {
    /// A polygon has fewer than three vertices, more than 255, no area, or is
    /// not convex when seen from above.
    InvalidPolygon {
        /// Index of the polygon in the input.
        index: usize,
    },
    /// A node, vertex or edge index does not exist.
    IndexOutOfRange,
    /// The structure has more nodes than its tables can address.
    TooManyNodes,
    /// The input holds nothing to build from.
    EmptyInput,
}

impl core::fmt::Display for NavError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidPolygon { index } => {
                write!(f, "polygon {index} is degenerate or not convex")
            }
            Self::IndexOutOfRange => f.write_str("index out of range"),
            Self::TooManyNodes => f.write_str("too many nodes for the table"),
            Self::EmptyInput => f.write_str("nothing to build from"),
        }
    }
}

impl std::error::Error for NavError {}

/// A world point projected onto the navigation plane: `(x, z)`.
#[must_use]
pub fn to_plane(point: Vec3) -> Vec2 {
    math::xz(point)
}

/// A navigation-plane point lifted back into the world at height `y`.
#[must_use]
pub fn from_plane(point: Vec2, y: Fixed) -> Vec3 {
    Vec3::new(point.x, y, point.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_went_wrong() {
        assert_eq!(
            NavError::InvalidPolygon { index: 3 }.to_string(),
            "polygon 3 is degenerate or not convex"
        );
        assert_eq!(NavError::IndexOutOfRange.to_string(), "index out of range");
        assert_eq!(
            NavError::TooManyNodes.to_string(),
            "too many nodes for the table"
        );
        assert_eq!(NavError::EmptyInput.to_string(), "nothing to build from");
    }
}
