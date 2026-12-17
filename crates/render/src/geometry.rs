//! Vertex packing: a `MeshData` turned into the interleaved bytes the
//! static and skinned pipelines read.

use std::collections::HashMap;

use renew_math::{Aabb3, Vec3};
use renew_mesh::{MeshData, MeshDataError, Submesh};

use crate::xmath::any_perpendicular;

/// Choices made when a mesh is uploaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshOptions {
    /// Bake a second normal stream averaged across every vertex that
    /// shares a position, so a hard-edged mesh can be outlined without
    /// the hull splitting open along its creases. On by default, because
    /// outlines use that stream by default; turn it off for meshes that
    /// are never outlined to save one pass over the triangles at upload.
    pub smooth_outline_normals: bool,
    /// Derive tangents from the first texture coordinate set when the
    /// mesh has normals and coordinates but no tangents.
    pub generate_tangents: bool,
}

impl Default for MeshOptions {
    fn default() -> Self {
        Self {
            smooth_outline_normals: true,
            generate_tangents: true,
        }
    }
}

/// Bytes per vertex of a static mesh: position (12) at 0, normal (12) at
/// 12, tangent (16) at 24, uv0 (8) at 40, uv1 (8) at 48, colour (16) at
/// 56, outline normal (12) at 72.
pub(crate) const STATIC_STRIDE: u32 = 84;
/// Bytes per vertex of a skinned mesh: the static record, then four
/// `u16` joint indices at 84 and four `f32` weights at 92.
pub(crate) const SKINNED_STRIDE: u32 = 108;

/// A mesh ready to upload.
pub(crate) struct PackedMesh {
    /// Interleaved little-endian vertex records.
    pub vertices: Vec<u8>,
    /// Bytes per vertex.
    pub stride: u32,
    /// Whether the records carry joints and weights.
    pub skinned: bool,
    /// Triangle list.
    pub indices: Vec<u32>,
    /// Material runs; never empty.
    pub submeshes: Vec<Submesh>,
    /// The box around every position.
    pub bounds: Aabb3,
    /// One more than the highest joint index a weighted influence names.
    pub joint_count: u32,
}

/// Validates `data` and packs it, filling in the streams it lacks:
/// area-weighted normals, tangents derived from the first coordinate set,
/// zero coordinates, white colours. Values that are not finite in the
/// optional streams are replaced by those same defaults.
#[expect(clippy::too_many_lines, reason = "one vertex record, stream by stream")]
pub(crate) fn pack_mesh(
    data: &MeshData,
    options: MeshOptions,
) -> Result<PackedMesh, MeshDataError> {
    data.validate()?;
    if data.is_empty() {
        return Err(MeshDataError::IndexCount(0));
    }
    let count = data.positions.len();
    let position = |index: usize| {
        let p = data.positions[index];
        Vec3::new(p[0], p[1], p[2])
    };

    let normals: Vec<Vec3> = if data.normals.is_empty() {
        let mut sums = vec![Vec3::ZERO; count];
        for triangle in data.indices.as_chunks::<3>().0 {
            let [a, b, c] = [
                triangle[0] as usize,
                triangle[1] as usize,
                triangle[2] as usize,
            ];
            let face = (position(b) - position(a)).cross(position(c) - position(a));
            sums[a] += face;
            sums[b] += face;
            sums[c] += face;
        }
        sums.into_iter()
            .map(|sum| sum.try_normalize().unwrap_or(Vec3::Y))
            .collect()
    } else {
        data.normals
            .iter()
            .map(|n| {
                Vec3::new(n[0], n[1], n[2])
                    .try_normalize()
                    .unwrap_or(Vec3::Y)
            })
            .collect()
    };

    let outline = if options.smooth_outline_normals {
        welded_normals(data, &normals)
    } else {
        normals.clone()
    };

    // Generating tangents may split vertices that sit on a mirror seam of
    // the coordinates, so the packed mesh has its own vertex list
    // (`origin` names the source vertex of each) and its own indices.
    let mut origin: Vec<u32> = (0..u32::try_from(count).unwrap_or(u32::MAX)).collect();
    let mut indices = data.indices.clone();
    let tangents = tangents_of(
        data,
        &normals,
        options.generate_tangents,
        &mut origin,
        &mut indices,
    );

    let finite_or = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
    let skinned = data.is_skinned();
    let stride = if skinned {
        SKINNED_STRIDE
    } else {
        STATIC_STRIDE
    };
    let mut vertices = Vec::with_capacity(origin.len() * stride as usize);
    let mut joint_count = 0_u32;
    let put = |bytes: &mut Vec<u8>, values: &[f32]| {
        for value in values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    };
    for (vertex, &source) in origin.iter().enumerate() {
        let index = source as usize;
        put(&mut vertices, &data.positions[index]);
        let normal = normals[index];
        put(&mut vertices, &[normal.x, normal.y, normal.z]);
        put(&mut vertices, &tangents[vertex]);
        let uv0 = data
            .uv0
            .get(index)
            .map_or([0.0, 0.0], |uv| uv.map(|value| finite_or(value, 0.0)));
        put(&mut vertices, &uv0);
        let uv1 = data
            .uv1
            .get(index)
            .map_or(uv0, |uv| uv.map(|value| finite_or(value, 0.0)));
        put(&mut vertices, &uv1);
        let color = data
            .colors
            .get(index)
            .map_or([1.0; 4], |color| color.map(|value| finite_or(value, 1.0)));
        put(&mut vertices, &color);
        let hull = outline[index];
        put(&mut vertices, &[hull.x, hull.y, hull.z]);
        if skinned {
            let mut weights = data.weights[index].map(|weight| {
                if weight.is_finite() {
                    weight.max(0.0)
                } else {
                    0.0
                }
            });
            let mut joints = data.joints[index];
            let total: f32 = weights.iter().sum();
            if total > 1.0e-8 && total.is_finite() {
                for weight in &mut weights {
                    *weight /= total;
                }
            } else {
                weights = [1.0, 0.0, 0.0, 0.0];
                joints = [joints[0], 0, 0, 0];
            }
            for (joint, weight) in joints.iter_mut().zip(weights) {
                if weight > 0.0 {
                    joint_count = joint_count.max(u32::from(*joint) + 1);
                } else {
                    *joint = 0;
                }
            }
            for joint in joints {
                vertices.extend_from_slice(&joint.to_le_bytes());
            }
            put(&mut vertices, &weights);
        }
    }

    // The box around the positions; one that is not finite (the caller is
    // expected to have refused such a mesh) collapses to the origin.
    let (low, high) = data.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let finite = low.iter().chain(&high).all(|value| value.is_finite());
    let bounds = if finite {
        Aabb3::new(
            Vec3::new(low[0], low[1], low[2]),
            Vec3::new(high[0], high[1], high[2]),
        )
    } else {
        Aabb3::new(Vec3::ZERO, Vec3::ZERO)
    };
    Ok(PackedMesh {
        vertices,
        stride,
        skinned,
        indices,
        submeshes: data.runs(),
        bounds,
        joint_count,
    })
}

/// Per-vertex tangents with the bitangent sign in `w`, one per entry of
/// `origin`.
///
/// The convention is glTF's: the tangent points along increasing `u`, and
/// `cross(normal, tangent.xyz) * w` points along increasing `v` of an
/// image whose origin is its bottom left — which, with this engine's
/// top-left coordinates, is *decreasing* `v`. Normal maps authored for
/// that convention (`+Y` up) therefore shade correctly.
///
/// When the mesh has no tangents they are built from the first coordinate
/// set the way the `MikkTSpace` construction describes: at each corner of
/// a triangle, the triangle's `u` direction is laid into the plane of the
/// vertex normal, made unit length, weighted by the corner's angle in
/// that plane and summed at the vertex. A vertex shared by triangles whose
/// coordinates are mirrored against each other (a mirror seam) would sum
/// two opposite tangents to nothing, so such a vertex is split: `origin`
/// gains a copy and the mirrored triangles' entries in `indices` are
/// pointed at it. Not reproduced: welding vertices whose data is equal
/// but whose indices differ, splitting fans around a vertex that share no
/// edge, and the reference implementation's handling of degenerate
/// triangles; and nothing here has been compared with its output. A mesh
/// whose normal maps were baked against a specific tangent basis should
/// carry its own tangents, which are used unchanged.
#[expect(
    clippy::too_many_lines,
    reason = "one accumulation over the triangles, then one pass over the vertices"
)]
fn tangents_of(
    data: &MeshData,
    normals: &[Vec3],
    generate: bool,
    origin: &mut Vec<u32>,
    indices: &mut [u32],
) -> Vec<[f32; 4]> {
    let count = data.positions.len();
    if !data.tangents.is_empty() {
        return data
            .tangents
            .iter()
            .zip(normals)
            .map(|(tangent, normal)| {
                let axis = Vec3::new(tangent[0], tangent[1], tangent[2])
                    .try_normalize()
                    .unwrap_or_else(|| any_perpendicular(*normal));
                [
                    axis.x,
                    axis.y,
                    axis.z,
                    if tangent[3] < 0.0 { -1.0 } else { 1.0 },
                ]
            })
            .collect();
    }
    let fallback = |normal: Vec3| {
        let axis = any_perpendicular(normal);
        [axis.x, axis.y, axis.z, 1.0]
    };
    if !generate || data.uv0.is_empty() {
        return normals.iter().map(|normal| fallback(*normal)).collect();
    }
    let position = |index: usize| {
        let p = data.positions[index];
        Vec3::new(p[0], p[1], p[2])
    };
    // Which way round each vertex's coordinates run (set by the first
    // triangle that uses it), and its copy for the other way round.
    let mut handed: Vec<Option<bool>> = vec![None; count];
    let mut twin: Vec<Option<u32>> = vec![None; count];
    let mut along_u = vec![Vec3::ZERO; count];
    let mut along_v = vec![Vec3::ZERO; count];
    for triangle in indices.as_chunks_mut::<3>().0 {
        let corners = [
            triangle[0] as usize,
            triangle[1] as usize,
            triangle[2] as usize,
        ];
        let [a, b, c] = corners;
        let (edge1, edge2) = (position(b) - position(a), position(c) - position(a));
        let (uv_a, uv_b, uv_c) = (data.uv0[a], data.uv0[b], data.uv0[c]);
        let (du1, dv1) = (uv_b[0] - uv_a[0], uv_b[1] - uv_a[1]);
        let (du2, dv2) = (uv_c[0] - uv_a[0], uv_c[1] - uv_a[1]);
        let determinant = du1 * dv2 - du2 * dv1;
        if determinant.abs() < 1.0e-12 || !determinant.is_finite() {
            continue;
        }
        let scale = 1.0 / determinant;
        let face_tangent = (edge1 * dv2 - edge2 * dv1) * scale;
        let face_bitangent = (edge2 * du1 - edge1 * du2) * scale;
        let mirrored = determinant < 0.0;
        for corner in 0..3 {
            let source = corners[corner];
            let here = position(source);
            // Everything a corner adds is first laid into the plane of its
            // vertex normal: the face's directions, and the two edges whose
            // angle weights them.
            let normal = normals[source];
            let flat = |v: Vec3| (v - normal * normal.dot(v)).try_normalize();
            let to_next = flat(position(corners[(corner + 1) % 3]) - here);
            let to_last = flat(position(corners[(corner + 2) % 3]) - here);
            let angle = match (to_next, to_last) {
                (Some(next), Some(last)) => next.dot(last).clamp(-1.0, 1.0).acos(),
                _ => 0.0,
            };
            let tangent = flat(face_tangent).unwrap_or(Vec3::ZERO);
            let bitangent = flat(face_bitangent).unwrap_or(Vec3::ZERO);
            // The vertex this corner accumulates into: the source one when
            // its coordinates run the same way, its twin otherwise.
            let target = match handed[source] {
                None => {
                    handed[source] = Some(mirrored);
                    source
                }
                Some(way) if way == mirrored => source,
                Some(_) => {
                    let copy = *twin[source].get_or_insert_with(|| {
                        let copy = u32::try_from(origin.len()).unwrap_or(u32::MAX);
                        origin.push(u32::try_from(source).unwrap_or(u32::MAX));
                        along_u.push(Vec3::ZERO);
                        along_v.push(Vec3::ZERO);
                        copy
                    });
                    triangle[corner] = copy;
                    copy as usize
                }
            };
            along_u[target] += tangent * angle;
            along_v[target] += bitangent * angle;
        }
    }
    origin
        .iter()
        .enumerate()
        .map(|(vertex, &source)| {
            let normal = normals[source as usize];
            let tangent = along_u[vertex] - normal * normal.dot(along_u[vertex]);
            match tangent.try_normalize() {
                Some(tangent) => {
                    // `along_v` follows increasing top-left `v`; the
                    // convention's bitangent follows decreasing `v`.
                    let sign = if normal.cross(tangent).dot(along_v[vertex]) > 0.0 {
                        -1.0
                    } else {
                        1.0
                    };
                    [tangent.x, tangent.y, tangent.z, sign]
                }
                None => fallback(normal),
            }
        })
        .collect()
}

/// For every vertex, the angle-weighted average of the face normals of
/// every triangle touching any vertex at the same position.
fn welded_normals(data: &MeshData, normals: &[Vec3]) -> Vec<Vec3> {
    let key = |index: usize| {
        let p = data.positions[index];
        // Negative zero and zero are the same place.
        [
            (p[0] + 0.0).to_bits(),
            (p[1] + 0.0).to_bits(),
            (p[2] + 0.0).to_bits(),
        ]
    };
    let position = |index: usize| {
        let p = data.positions[index];
        Vec3::new(p[0], p[1], p[2])
    };
    let mut sums: HashMap<[u32; 3], Vec3> = HashMap::with_capacity(data.positions.len());
    for triangle in data.indices.as_chunks::<3>().0 {
        let corners = [
            triangle[0] as usize,
            triangle[1] as usize,
            triangle[2] as usize,
        ];
        let Some(face) = (position(corners[1]) - position(corners[0]))
            .cross(position(corners[2]) - position(corners[0]))
            .try_normalize()
        else {
            continue;
        };
        for corner in 0..3 {
            let here = position(corners[corner]);
            let to_next = (position(corners[(corner + 1) % 3]) - here).try_normalize();
            let to_last = (position(corners[(corner + 2) % 3]) - here).try_normalize();
            let (Some(to_next), Some(to_last)) = (to_next, to_last) else {
                continue;
            };
            let angle = to_next.dot(to_last).clamp(-1.0, 1.0).acos();
            let sum = sums.entry(key(corners[corner])).or_insert(Vec3::ZERO);
            *sum += face * angle;
        }
    }
    (0..data.positions.len())
        .map(|index| {
            sums.get(&key(index))
                .and_then(|sum| sum.try_normalize())
                .unwrap_or(normals[index])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_vec3(bytes: &[u8], at: usize) -> Vec3 {
        let f = |o: usize| f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        Vec3::new(f(at), f(at + 4), f(at + 8))
    }

    fn hard_cube() -> MeshData {
        let mut mesh = MeshData::default();
        let faces: [(Vec3, Vec3, Vec3); 6] = [
            (Vec3::X, Vec3::Y, Vec3::Z),
            (-Vec3::X, Vec3::Z, Vec3::Y),
            (Vec3::Y, Vec3::Z, Vec3::X),
            (-Vec3::Y, Vec3::X, Vec3::Z),
            (Vec3::Z, Vec3::X, Vec3::Y),
            (-Vec3::Z, Vec3::Y, Vec3::X),
        ];
        for (normal, u, v) in faces {
            let base = u32::try_from(mesh.positions.len()).unwrap();
            for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let p = normal + u * su + v * sv;
                mesh.positions.push([p.x, p.y, p.z]);
                mesh.normals.push([normal.x, normal.y, normal.z]);
            }
            mesh.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        mesh
    }

    #[test]
    fn a_hard_cube_gets_one_outline_normal_per_corner() {
        let cube = hard_cube();
        let options = MeshOptions {
            smooth_outline_normals: true,
            ..MeshOptions::default()
        };
        let packed = pack_mesh(&cube, options).unwrap();
        assert_eq!(packed.vertices.len(), 24 * STATIC_STRIDE as usize);
        assert!(!packed.skinned);
        for vertex in 0..24 {
            let at = vertex * STATIC_STRIDE as usize;
            let position = read_vec3(&packed.vertices, at);
            let hull = read_vec3(&packed.vertices, at + 72);
            assert!(
                (hull - position.normalize()).length() < 1.0e-4,
                "{hull:?} at {position:?}"
            );
            assert!((read_vec3(&packed.vertices, at + 12).length() - 1.0).abs() < 1.0e-5);
        }
    }

    #[test]
    fn a_quad_gets_a_tangent_along_u_and_normals_when_it_has_none() {
        let mesh = MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            // Top-left origin: v grows downward, so the top edge (y = 1) has v = 0.
            uv0: vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        let normal = read_vec3(&packed.vertices, 12);
        let tangent = read_vec3(&packed.vertices, 24);
        let sign = f32::from_le_bytes(packed.vertices[36..40].try_into().unwrap());
        assert!((normal - Vec3::Z).length() < 1.0e-5);
        assert!((tangent - Vec3::X).length() < 1.0e-5);
        // Bitangent = cross(n, t) * w must point up the image (+Y here).
        assert!(((normal.cross(tangent) * sign) - Vec3::Y).length() < 1.0e-5);
    }

    #[test]
    fn skin_weights_are_normalised_and_joints_counted() {
        let mesh = MeshData {
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            joints: vec![[0, 5, 9, 9], [2, 0, 0, 0], [0, 0, 0, 0]],
            weights: vec![[2.0, 2.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0; 4]],
            indices: vec![0, 1, 2],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        assert!(packed.skinned);
        assert_eq!(packed.joint_count, 6);
        let weight = f32::from_le_bytes(packed.vertices[92..96].try_into().unwrap());
        assert!((weight - 0.5).abs() < 1.0e-6);
        let third = 2 * SKINNED_STRIDE as usize + 92;
        let weight = f32::from_le_bytes(packed.vertices[third..third + 4].try_into().unwrap());
        assert!((weight - 1.0).abs() < 1.0e-6);
    }
    #[test]
    fn the_default_options_weld_outline_normals() {
        let packed = pack_mesh(&hard_cube(), MeshOptions::default()).unwrap();
        for vertex in 0..24 {
            let at = vertex * STATIC_STRIDE as usize;
            let position = read_vec3(&packed.vertices, at);
            let hull = read_vec3(&packed.vertices, at + 72);
            assert!((hull - position.normalize()).length() < 1.0e-4);
        }
    }

    #[test]
    fn a_coordinate_mirror_seam_splits_its_vertices_instead_of_cancelling() {
        // Two triangles sharing the edge x = 0; the right one's u runs
        // backwards, as on a mesh textured with a mirrored half.
        let mesh = MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            uv0: vec![[0.0, 1.0], [0.0, 0.0], [1.0, 1.0], [1.0, 1.0]],
            indices: vec![0, 1, 2, 0, 3, 1],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        let vertex_count = packed.vertices.len() / STATIC_STRIDE as usize;
        assert_eq!(vertex_count, 6, "the two seam vertices are split");
        assert_eq!(&packed.indices[..3], &[0, 1, 2]);
        assert!(packed.indices[3] >= 4 && packed.indices[5] >= 4 && packed.indices[4] == 3);
        let tangent = |vertex: u32| {
            let at = vertex as usize * STATIC_STRIDE as usize + 24;
            let sign = f32::from_le_bytes(packed.vertices[at + 12..at + 16].try_into().unwrap());
            (read_vec3(&packed.vertices, at), sign)
        };
        // Left triangle: u grows towards -X. Right triangle: u grows towards +X.
        let (left, left_sign) = tangent(0);
        let (right, right_sign) = tangent(packed.indices[3]);
        assert!(
            (left - Vec3::new(-1.0, 0.0, 0.0)).length() < 1.0e-4,
            "{left:?}"
        );
        assert!(
            (right - Vec3::new(1.0, 0.0, 0.0)).length() < 1.0e-4,
            "{right:?}"
        );
        assert!(
            (left_sign + right_sign).abs() < 1.0e-6,
            "the two halves have opposite handedness"
        );
        // Both bitangents point up the image (+Y here).
        for (axis, sign) in [(left, left_sign), (right, right_sign)] {
            assert!(((Vec3::Z.cross(axis) * sign) - Vec3::Y).length() < 1.0e-4);
        }
    }

    #[test]
    fn hostile_optional_streams_pack_to_finite_values() {
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e30];
        for &value in &bad {
            let mesh = MeshData {
                positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                normals: vec![[value; 3]; 3],
                uv0: vec![[value; 2]; 3],
                uv1: vec![[value; 2]; 3],
                colors: vec![[value; 4]; 3],
                joints: vec![[0, 1, 2, 3]; 3],
                weights: vec![[value; 4]; 3],
                indices: vec![0, 1, 2],
                ..MeshData::default()
            };
            let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
            let floats = SKINNED_STRIDE as usize / 4;
            for vertex in 0..3 {
                for slot in 0..floats {
                    // Joint indices occupy two float-sized slots at byte 84.
                    if slot == 21 || slot == 22 {
                        continue;
                    }
                    let at = vertex * SKINNED_STRIDE as usize + slot * 4;
                    let number =
                        f32::from_le_bytes(packed.vertices[at..at + 4].try_into().unwrap());
                    assert!(number.is_finite(), "{value}: slot {slot} is {number}");
                }
            }
        }
    }

    #[test]
    fn an_empty_mesh_is_refused() {
        assert_eq!(
            pack_mesh(&MeshData::default(), MeshOptions::default()).err(),
            Some(MeshDataError::IndexCount(0))
        );
    }

    #[test]
    fn without_smoothing_the_outline_follows_the_face_normals() {
        let options = MeshOptions {
            smooth_outline_normals: false,
            ..MeshOptions::default()
        };
        let packed = pack_mesh(&hard_cube(), options).unwrap();
        for vertex in 0..24 {
            let at = vertex * STATIC_STRIDE as usize;
            let normal = read_vec3(&packed.vertices, at + 12);
            let hull = read_vec3(&packed.vertices, at + 72);
            assert!(
                (hull - normal).length() < 1.0e-6,
                "{hull:?} against {normal:?}"
            );
        }
    }

    #[test]
    fn a_box_that_is_not_finite_collapses_to_the_origin() {
        let mesh = MeshData {
            positions: vec![[0.0; 3], [f32::INFINITY, 0.0, 0.0], [0.0, 1.0, 0.0]],
            indices: vec![0, 1, 2],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        assert_eq!(packed.bounds.min(), Vec3::ZERO);
        assert_eq!(packed.bounds.max(), Vec3::ZERO);
    }

    #[test]
    fn tangents_a_mesh_carries_are_used_and_a_zero_one_is_made_perpendicular() {
        let mesh = MeshData {
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: vec![
                [0.0, 2.0, 0.0, -1.0],
                [0.0, 0.0, 0.0, 1.0],
                [3.0, 0.0, 0.0, 0.5],
            ],
            uv0: vec![[0.0, 1.0], [1.0, 1.0], [0.0, 0.0]],
            indices: vec![0, 1, 2],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        let tangent = |vertex: usize| {
            let at = vertex * STATIC_STRIDE as usize + 24;
            let sign = f32::from_le_bytes(packed.vertices[at + 12..at + 16].try_into().unwrap());
            (read_vec3(&packed.vertices, at), sign)
        };
        // Kept as given, made unit length; the sign is only ever one or minus one.
        assert_eq!(tangent(0), (Vec3::Y, -1.0));
        assert_eq!(tangent(2), (Vec3::X, 1.0));
        let (made, sign) = tangent(1);
        assert!((made.length() - 1.0).abs() < 1.0e-6 && made.dot(Vec3::Z).abs() < 1.0e-6);
        assert_eq!(sign, 1.0);
    }

    #[test]
    fn slivers_add_nothing_to_tangents_or_outlines_and_leave_them_finite() {
        // A triangle with two corners in one place, and one whose far
        // edge is longer than a float can hold: the corners at its ends
        // have no direction to weight.
        let mesh = MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                [3.0e38, 0.0, 1.0],
                [-3.0e38, 1.0, 1.0],
            ],
            uv0: vec![
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 0.0],
                [0.0, 0.0],
                [1.0, 0.0],
                [0.0, 1.0],
            ],
            indices: vec![0, 1, 2, 3, 4, 5],
            ..MeshData::default()
        };
        let packed = pack_mesh(&mesh, MeshOptions::default()).unwrap();
        let floats = packed.vertices.len() / 4;
        for slot in 0..floats {
            let at = slot * 4;
            let value = f32::from_le_bytes(packed.vertices[at..at + 4].try_into().unwrap());
            assert!(value.is_finite(), "float {slot} is {value}");
        }
        for vertex in 0..packed.vertices.len() / STATIC_STRIDE as usize {
            let at = vertex * STATIC_STRIDE as usize;
            let tangent = read_vec3(&packed.vertices, at + 24);
            let hull = read_vec3(&packed.vertices, at + 72);
            assert!(
                (tangent.length() - 1.0).abs() < 1.0e-4,
                "{vertex}: {tangent:?}"
            );
            assert!((hull.length() - 1.0).abs() < 1.0e-4, "{vertex}: {hull:?}");
        }
    }
}
