//! Convex polyhedra: the data the narrowphase reads.

use crate::Aabb;
use crate::math::{Hi, HiMat3};
use renew_fixed::{Fixed, Vec3};

/// One face of a hull: its supporting plane and its vertex loop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HullFace {
    /// Outward unit normal.
    pub normal: Vec3,
    /// Plane offset: `normal · p == offset` for points on the face.
    pub offset: Fixed,
    /// First slot of the face's loop in `face_vertices`.
    pub first: u32,
    /// Number of vertices in the loop.
    pub count: u32,
}

/// A convex polyhedron with its faces, edges and mass properties precomputed.
///
/// Immutable once built; share it between colliders with `Arc`.
#[derive(Clone, Debug)]
pub struct ConvexHull {
    /// Corner positions in the hull's local frame.
    pub(crate) vertices: Vec<Vec3>,
    /// Faces with outward normals; coplanar triangles are merged into one polygon.
    pub(crate) faces: Vec<HullFace>,
    /// Vertex indices of every face loop, counter-clockwise seen from outside.
    pub(crate) face_vertices: Vec<u16>,
    /// Every undirected edge once.
    pub(crate) edges: Vec<[u16; 2]>,
    /// Local bounds.
    pub(crate) aabb: Aabb,
    /// Largest distance from the local origin to a vertex.
    pub(crate) bounding_radius: Fixed,
    /// Smallest distance from the centroid to a face plane.
    pub(crate) inner_radius: Fixed,
    /// Volume in cubic metres.
    pub(crate) volume: Hi,
    /// Centroid.
    pub(crate) center: Vec3,
    /// Inertia about the centroid per unit mass.
    pub(crate) unit_inertia: HiMat3,
    /// Hash of vertices and topology.
    pub(crate) digest: u64,
}

impl ConvexHull {
    /// The hull's corner positions in its local frame.
    #[must_use]
    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }

    /// The vertex loop of face `face`.
    pub(crate) fn face_loop(&self, face: &HullFace) -> &[u16] {
        &self.face_vertices[face.first as usize..(face.first + face.count) as usize]
    }
}
