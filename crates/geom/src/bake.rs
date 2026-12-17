//! Baking light into vertices.

use renew_math::Vec3;
use renew_mesh::MeshData;

use crate::bvh::Bvh;
use crate::ops::outline_normals;
use crate::util::{SplitMix, TAU, perpendicular, unit_or, v3};

/// The most rays cast from one vertex.
const MAX_RAYS: u32 = 4096;

/// Ambient occlusion per vertex: how much of the sky each vertex can
/// see, from `1.0` (nothing in the way) down to `0.0` (shut in).
///
/// From every vertex `samples` rays (at least one, at most 4096) are
/// cast into the hemisphere about
/// its normal, more of them near the normal than near the horizon
/// (cosine weighting, which is how diffuse light arrives), and the open
/// fraction is returned. A ray counts as blocked when it meets anything
/// in `occluders` within `max_distance` metres — pass a tree built from
/// the mesh itself for self-occlusion, or from a whole scene.
///
/// The usual place to keep the result is the vertex colour (multiply it
/// into `colors`). The same `seed` always gives the same values. A mesh
/// without normals uses normals averaged from its faces.
#[must_use]
pub fn vertex_ambient_occlusion(
    mesh: &MeshData,
    occluders: &Bvh,
    samples: u32,
    max_distance: f32,
    seed: u64,
) -> Vec<f32> {
    let n = mesh.positions.len();
    let samples = samples.clamp(1, MAX_RAYS);
    // A reach that is not a positive number sees nothing in the way.
    let max_distance = if max_distance > 0.0 {
        max_distance
    } else {
        0.0
    };
    let normals = if mesh.normals.len() == n {
        mesh.normals.clone()
    } else {
        outline_normals(mesh)
    };
    // One stratified set of directions for every vertex, turned by a
    // different angle at each so neighbours do not share their noise.
    let mut rng = SplitMix(seed);
    let side = (samples as f32).sqrt().ceil() as u32;
    let rows = samples.div_ceil(side);
    let pattern: Vec<(f32, f32)> = (0..samples)
        .map(|k| {
            let (i, j) = (k % side, k / side);
            (
                (i as f32 + rng.unit()) / side as f32,
                (j as f32 + rng.unit()) / rows as f32,
            )
        })
        .collect();
    // Start a little off the surface so a ray cannot hit the triangles
    // its own vertex belongs to.
    let lift = (max_distance * 1e-3).max(1e-5);
    (0..n)
        .map(|v| {
            let normal = unit_or(v3(normals[v]), Vec3::Y);
            let tangent = perpendicular(normal);
            let bitangent = normal.cross(tangent);
            let origin = v3(mesh.positions[v]) + normal * lift;
            let turn = TAU * rng.unit();
            let mut open = 0_u32;
            for &(a, b) in &pattern {
                // Cosine-weighted: uniform on the disc, lifted onto the
                // hemisphere.
                let radius = a.sqrt();
                let (sin, cos) = (TAU * b + turn).sin_cos();
                let height = (1.0 - a).max(0.0).sqrt();
                let direction =
                    tangent * (radius * cos) + bitangent * (radius * sin) + normal * height;
                if !occluders.ray_any(origin, direction, max_distance) {
                    open += 1;
                }
            }
            open as f32 / samples as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ops, primitives};
    use renew_math::{Mat4, Vec2};

    #[test]
    fn a_floor_is_darker_under_a_box_than_in_the_open() {
        let mut scene = primitives::grid(Vec2::new(8.0, 8.0), 16, 16);
        let floor_vertices = scene.vertex_count();
        ops::merge(
            &mut scene,
            &primitives::cuboid(Vec3::new(2.0, 2.0, 2.0)),
            &Mat4::from_translation(Vec3::new(0.0, 1.2, 0.0)),
        );
        let bvh = Bvh::from_mesh(&scene);
        let ao = vertex_ambient_occlusion(&scene, &bvh, 64, 10.0, 1);
        assert_eq!(ao.len(), scene.vertex_count());
        assert_eq!(ao, vertex_ambient_occlusion(&scene, &bvh, 64, 10.0, 1));
        let at = |x: f32, z: f32| {
            (0..floor_vertices)
                .find(|&v| {
                    (scene.positions[v][0] - x).abs() < 1e-4
                        && (scene.positions[v][2] - z).abs() < 1e-4
                })
                .map(|v| ao[v])
                .unwrap()
        };
        // Directly under the box almost everything is blocked; at the
        // corner of the floor almost nothing is.
        assert!(at(0.0, 0.0) < 0.15, "under the box: {}", at(0.0, 0.0));
        assert!(at(4.0, 4.0) > 0.9, "at the corner: {}", at(4.0, 4.0));
        assert!(at(1.5, 0.0) < at(3.0, 0.0), "darker nearer the box");
        // The top of the box sees the whole sky.
        let top = (floor_vertices..scene.vertex_count())
            .find(|&v| scene.normals[v][1] > 0.9)
            .unwrap();
        assert!((ao[top] - 1.0).abs() < 1e-6);
    }
}
