//! Operations on finished meshes: normals and tangents, welding, merging,
//! texture projection, the smoothed-normal stream for outlines, and the
//! export of a collision triangle soup.
//!
//! Subdivision, simplification and cache optimisation live in their own
//! modules and are re-exported here, so `ops::` is the one place to look.
//!
//! Every operation answers for any mesh and any numbers. A mesh whose
//! index list does not describe whole triangles over its vertices is
//! returned as it is (or measured as nothing); a material run that
//! reaches past the index list, or is not whole triangles, is cut back
//! to the whole triangles it does cover. A scalar argument that is NaN
//! counts as zero. Positions that are themselves NaN or infinite are
//! carried through, not repaired: such vertices never weld, and what is
//! computed from them is NaN too.

use std::collections::HashMap;

use renew_math::{Aabb3, Mat4, Vec3};
use renew_mesh::{MeshData, Submesh};

use crate::GeomError;
pub use crate::bake::vertex_ambient_occlusion;
pub use crate::cut::{clip, slice};
pub use crate::optimize::{optimize_vertex_cache, optimize_vertex_fetch};
pub use crate::simplify::{Simplified, SimplifyOptions, lod_chain, simplify, simplify_measured};
pub use crate::subdivide::{subdivide_loop, subdivide_midpoint};
use crate::util::{
    TAU, arr, clamp, corners, finite_or, perpendicular, triangle_cross, unit_or, v3,
};

/// The bit pattern of a coordinate with negative zero folded into zero.
fn bits(x: f32) -> u32 {
    (x + 0.0).to_bits()
}

/// Numbers the distinct positions of a vertex list: returns each
/// vertex's position number and how many distinct positions there are.
/// Positions are the same only when bit-equal (zero's sign aside).
pub(crate) fn position_ids(positions: &[[f32; 3]]) -> (Vec<u32>, u32) {
    let mut seen: HashMap<[u32; 3], u32> = HashMap::with_capacity(positions.len());
    let mut ids = Vec::with_capacity(positions.len());
    for p in positions {
        let next = seen.len() as u32;
        ids.push(
            *seen
                .entry([bits(p[0]), bits(p[1]), bits(p[2])])
                .or_insert(next),
        );
    }
    (ids, seen.len() as u32)
}

/// Whether the index list is whole triangles over the mesh's vertices.
pub(crate) fn indices_valid(mesh: &MeshData) -> bool {
    let n = mesh.positions.len();
    mesh.indices.len().is_multiple_of(3) && mesh.indices.iter().all(|&i| (i as usize) < n)
}

/// Appends a copy of vertex `v` of `src`, stream by stream, to `dst`.
pub(crate) fn push_vertex(dst: &mut MeshData, src: &MeshData, v: usize) {
    dst.positions.push(src.positions[v]);
    if let Some(&x) = src.normals.get(v) {
        dst.normals.push(x);
    }
    if let Some(&x) = src.tangents.get(v) {
        dst.tangents.push(x);
    }
    if let Some(&x) = src.uv0.get(v) {
        dst.uv0.push(x);
    }
    if let Some(&x) = src.uv1.get(v) {
        dst.uv1.push(x);
    }
    if let Some(&x) = src.colors.get(v) {
        dst.colors.push(x);
    }
    if let Some(&x) = src.joints.get(v) {
        dst.joints.push(x);
    }
    if let Some(&x) = src.weights.get(v) {
        dst.weights.push(x);
    }
}

/// Duplicates vertex `v` of a mesh in place and returns the copy's index.
fn duplicate_vertex(mesh: &mut MeshData, v: usize) -> u32 {
    let at = mesh.positions.len() as u32;
    mesh.positions.push(mesh.positions[v]);
    macro_rules! copy {
        ($($stream:ident),+) => {$(
            if let Some(&x) = mesh.$stream.get(v) {
                mesh.$stream.push(x);
            }
        )+};
    }
    copy!(normals, tangents, uv0, uv1, colors, joints, weights);
    at
}

/// Appends to `dst` the weighted blend of some vertices of `src`. The
/// weights should sum to one. Normals and tangents are renormalised;
/// skin influences are merged and the strongest four kept.
pub(crate) fn push_blend(dst: &mut MeshData, src: &MeshData, parts: &[(u32, f32)]) {
    let n = src.positions.len();
    let mut p = Vec3::ZERO;
    for &(i, w) in parts {
        p += v3(src.positions[i as usize]) * w;
    }
    dst.positions.push(arr(p));
    if src.normals.len() == n {
        let mut sum = Vec3::ZERO;
        for &(i, w) in parts {
            sum += v3(src.normals[i as usize]) * w;
        }
        dst.normals
            .push(arr(unit_or(sum, v3(src.normals[parts[0].0 as usize]))));
    }
    if src.tangents.len() == n {
        let first = src.tangents[parts[0].0 as usize];
        let mut sum = Vec3::ZERO;
        for &(i, w) in parts {
            let t = src.tangents[i as usize];
            sum += Vec3::new(t[0], t[1], t[2]) * w;
        }
        let t = unit_or(sum, Vec3::new(first[0], first[1], first[2]));
        dst.tangents.push([t.x, t.y, t.z, first[3]]);
    }
    if src.uv0.len() == n {
        let mut sum = [0.0; 2];
        for &(i, w) in parts {
            sum[0] += src.uv0[i as usize][0] * w;
            sum[1] += src.uv0[i as usize][1] * w;
        }
        dst.uv0.push(sum);
    }
    if src.uv1.len() == n {
        let mut sum = [0.0; 2];
        for &(i, w) in parts {
            sum[0] += src.uv1[i as usize][0] * w;
            sum[1] += src.uv1[i as usize][1] * w;
        }
        dst.uv1.push(sum);
    }
    if src.colors.len() == n {
        let mut sum = [0.0; 4];
        for &(i, w) in parts {
            for (k, value) in sum.iter_mut().enumerate() {
                *value += src.colors[i as usize][k] * w;
            }
        }
        dst.colors.push(sum);
    }
    if src.joints.len() == n && src.weights.len() == n {
        let mut merged: Vec<(u16, f32)> = Vec::with_capacity(parts.len() * 4);
        for &(i, w) in parts {
            for k in 0..4 {
                let joint = src.joints[i as usize][k];
                let weight = src.weights[i as usize][k] * w;
                if weight <= 0.0 {
                    continue;
                }
                match merged.iter_mut().find(|entry| entry.0 == joint) {
                    Some(entry) => entry.1 += weight,
                    None => merged.push((joint, weight)),
                }
            }
        }
        merged.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        merged.truncate(4);
        let total: f32 = merged.iter().map(|entry| entry.1).sum();
        let mut joints = [0_u16; 4];
        let mut weights = [0.0_f32; 4];
        for (k, &(joint, weight)) in merged.iter().enumerate() {
            joints[k] = joint;
            weights[k] = if total > 0.0 { weight / total } else { 0.0 };
        }
        if total <= 0.0 {
            weights[0] = 1.0;
        }
        dst.joints.push(joints);
        dst.weights.push(weights);
    }
}

/// Rebuilds an index list one material run at a time: `each` receives a
/// run's indices and appends what replaces them. Returns the new index
/// list and the runs over it (empty when the mesh states none).
pub(crate) fn per_run(
    mesh: &MeshData,
    mut each: impl FnMut(&[u32], &mut Vec<u32>),
) -> (Vec<u32>, Vec<Submesh>) {
    let mut out = Vec::with_capacity(mesh.indices.len());
    let mut runs = Vec::with_capacity(mesh.submeshes.len());
    // Only whole triangles are handed over, whatever a run claims.
    let whole = |low: usize, high: usize| &mesh.indices[low..low + (high - low) / 3 * 3];
    if mesh.submeshes.is_empty() {
        each(whole(0, mesh.indices.len()), &mut out);
        return (out, runs);
    }
    for run in &mesh.submeshes {
        let start = out.len();
        let low = (run.first_index as usize).min(mesh.indices.len());
        let high = low
            .saturating_add(run.index_count as usize)
            .min(mesh.indices.len());
        each(whole(low, high), &mut out);
        runs.push(Submesh {
            first_index: start as u32,
            index_count: (out.len() - start) as u32,
            material: run.material,
        });
    }
    (out, runs)
}

/// A new mesh holding the vertices `order` names, in that order, with the
/// index list given.
pub(crate) fn rebuilt(
    mesh: &MeshData,
    order: &[u32],
    indices: Vec<u32>,
    submeshes: Vec<Submesh>,
) -> MeshData {
    let mut out = MeshData::default();
    for &v in order {
        push_vertex(&mut out, mesh, v as usize);
    }
    out.indices = indices;
    out.submeshes = submeshes;
    out
}

/// The interior angle at corner `a` of the triangle `a, b, c`.
pub(crate) fn corner_angle(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    let (u, v) = (b - a, c - a);
    let denominator = (u.length_squared() * v.length_squared()).sqrt();
    if denominator > 0.0 {
        (u.dot(v) / denominator).clamp(-1.0, 1.0).acos()
    } else {
        0.0
    }
}

/// The axis-aligned box around the mesh's positions, or `None` for a mesh
/// without vertices.
#[must_use]
pub fn bounds(mesh: &MeshData) -> Option<Aabb3> {
    let (low, high) = mesh.bounds()?;
    Some(Aabb3::new(v3(low), v3(high)))
}

/// Gives every triangle corner its own vertex, so no vertex is shared.
pub fn unweld(mesh: &mut MeshData) {
    if !indices_valid(mesh) {
        return;
    }
    let order = mesh.indices.clone();
    let indices = (0..order.len() as u32).collect();
    *mesh = rebuilt(mesh, &order, indices, mesh.submeshes.clone());
}

/// Merges vertices that agree in every stream to within `tolerance`
/// (positions by distance, other streams per component; joints must be
/// equal), then drops triangles that collapsed. `0.0` merges only exact
/// duplicates.
pub fn weld(mesh: &mut MeshData, tolerance: f32) {
    if !indices_valid(mesh) {
        return;
    }
    // NaN and negative tolerances mean none. So does one too fine to
    // resolve at the mesh's size: its grid cells could not be numbered,
    // and nothing but exact duplicates would fall within it anyway.
    let extent = mesh.positions.iter().flatten().fold(0.0_f32, |m, c| {
        if c.is_finite() { m.max(c.abs()) } else { m }
    });
    let tol = tolerance.max(0.0);
    let tol = if extent / tol < 1.0e15 { tol } else { 0.0 };
    let n = mesh.positions.len();
    let key = |p: [f32; 3]| -> [i64; 3] {
        if tol > 0.0 {
            [
                (p[0] / tol).floor() as i64,
                (p[1] / tol).floor() as i64,
                (p[2] / tol).floor() as i64,
            ]
        } else {
            [
                i64::from(bits(p[0])),
                i64::from(bits(p[1])),
                i64::from(bits(p[2])),
            ]
        }
    };
    let reach: i64 = i64::from(tol > 0.0);
    let close = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol);
    let matches = |a: usize, b: usize| -> bool {
        let (pa, pb) = (v3(mesh.positions[a]), v3(mesh.positions[b]));
        (pa - pb).length_squared() <= tol * tol
            && (mesh.normals.len() != n || close(&mesh.normals[a], &mesh.normals[b]))
            && (mesh.tangents.len() != n || close(&mesh.tangents[a], &mesh.tangents[b]))
            && (mesh.uv0.len() != n || close(&mesh.uv0[a], &mesh.uv0[b]))
            && (mesh.uv1.len() != n || close(&mesh.uv1[a], &mesh.uv1[b]))
            && (mesh.colors.len() != n || close(&mesh.colors[a], &mesh.colors[b]))
            && (mesh.weights.len() != n || close(&mesh.weights[a], &mesh.weights[b]))
            && (mesh.joints.len() != n || mesh.joints[a] == mesh.joints[b])
    };
    let mut cells: HashMap<[i64; 3], Vec<u32>> = HashMap::with_capacity(n);
    let mut remap = vec![0_u32; n];
    let mut order: Vec<u32> = Vec::with_capacity(n);
    for v in 0..n {
        let k = key(mesh.positions[v]);
        let mut found = None;
        'search: for dx in -reach..=reach {
            for dy in -reach..=reach {
                for dz in -reach..=reach {
                    let near = [
                        k[0].saturating_add(dx),
                        k[1].saturating_add(dy),
                        k[2].saturating_add(dz),
                    ];
                    let Some(list) = cells.get(&near) else {
                        continue;
                    };
                    for &kept in list {
                        if matches(order[kept as usize] as usize, v) {
                            found = Some(kept);
                            break 'search;
                        }
                    }
                }
            }
        }
        remap[v] = found.unwrap_or_else(|| {
            let at = order.len() as u32;
            order.push(v as u32);
            cells.entry(k).or_default().push(at);
            at
        });
    }
    let (indices, runs) = per_run(mesh, |run, out| {
        for tri in run.as_chunks::<3>().0 {
            let (a, b, c) = (
                remap[tri[0] as usize],
                remap[tri[1] as usize],
                remap[tri[2] as usize],
            );
            if a != b && b != c && a != c {
                out.extend_from_slice(&[a, b, c]);
            }
        }
    });
    *mesh = rebuilt(mesh, &order, indices, runs);
}

/// Gives every triangle its own three vertices carrying the triangle's
/// geometric normal (faceted shading). Tangents, when the mesh has them,
/// are recomputed.
pub fn compute_flat_normals(mesh: &mut MeshData) {
    if !indices_valid(mesh) {
        return;
    }
    unweld(mesh);
    let mut normals = vec![[0.0, 1.0, 0.0]; mesh.positions.len()];
    for t in 0..mesh.indices.len() / 3 {
        let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
        let normal = arr(unit_or(triangle_cross(a, b, c), Vec3::Y));
        for k in 0..3 {
            normals[mesh.indices[t * 3 + k] as usize] = normal;
        }
    }
    mesh.normals = normals;
    refresh_tangents(mesh);
}

fn refresh_tangents(mesh: &mut MeshData) {
    if !mesh.tangents.is_empty() && mesh.uv0.len() == mesh.positions.len() {
        // Both streams are present, so the only refusal left is an index
        // list the callers have already checked.
        let _ = compute_tangents(mesh);
    }
}

/// Replaces the normals with the angle-weighted average of the faces
/// around each vertex. Faces are joined only through shared indices: a
/// vertex doubled for a texture seam keeps a seam in the shading too
/// (use [`compute_normals_crease`] to smooth by position instead).
pub fn compute_smooth_normals(mesh: &mut MeshData) {
    if !indices_valid(mesh) {
        return;
    }
    let mut sums = vec![Vec3::ZERO; mesh.positions.len()];
    for t in 0..mesh.indices.len() / 3 {
        let p = corners(&mesh.positions, &mesh.indices, t);
        let Some(normal) = triangle_cross(p[0], p[1], p[2]).try_normalize() else {
            continue;
        };
        for k in 0..3 {
            let angle = corner_angle(p[k], p[(k + 1) % 3], p[(k + 2) % 3]);
            sums[mesh.indices[t * 3 + k] as usize] += normal * angle;
        }
    }
    mesh.normals = sums.iter().map(|&s| arr(unit_or(s, Vec3::Y))).collect();
    refresh_tangents(mesh);
}

/// Recomputes normals by position with a crease angle (radians): at each
/// corner, the faces around the same position whose normals are within
/// `crease_angle` of the corner's own face are averaged (angle-weighted).
/// Vertices are split where the result differs, so edges sharper than the
/// angle shade hard and everything else shades smooth, whatever the
/// original index sharing was. Tangents, when present, are recomputed.
pub fn compute_normals_crease(mesh: &mut MeshData, crease_angle: f32) {
    if !indices_valid(mesh) {
        return;
    }
    let tri_count = mesh.indices.len() / 3;
    let (ids, id_count) = position_ids(&mesh.positions);
    let limit = clamp(crease_angle, 0.0, core::f32::consts::PI).cos() - 1e-6;
    // Face normals and corner angles, then the corners around each position.
    let mut face = vec![Vec3::ZERO; tri_count];
    let mut angle = vec![0.0_f32; tri_count * 3];
    let mut start = vec![0_u32; id_count as usize + 1];
    for t in 0..tri_count {
        let p = corners(&mesh.positions, &mesh.indices, t);
        face[t] = unit_or(triangle_cross(p[0], p[1], p[2]), Vec3::ZERO);
        for k in 0..3 {
            angle[t * 3 + k] = corner_angle(p[k], p[(k + 1) % 3], p[(k + 2) % 3]);
            start[ids[mesh.indices[t * 3 + k] as usize] as usize + 1] += 1;
        }
    }
    for i in 0..id_count as usize {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut around = vec![0_u32; tri_count * 3];
    for corner in 0..tri_count * 3 {
        let id = ids[mesh.indices[corner] as usize] as usize;
        around[fill[id] as usize] = corner as u32;
        fill[id] += 1;
    }
    let mut out = MeshData::default();
    let mut emitted: HashMap<(u32, [i32; 3]), u32> = HashMap::with_capacity(mesh.positions.len());
    let mut indices = Vec::with_capacity(mesh.indices.len());
    for corner in 0..tri_count * 3 {
        let vertex = mesh.indices[corner];
        let id = ids[vertex as usize] as usize;
        let own = face[corner / 3];
        let mut sum = Vec3::ZERO;
        for &other in &around[start[id] as usize..start[id + 1] as usize] {
            let normal = face[other as usize / 3];
            if other as usize == corner || own.dot(normal) >= limit {
                sum += normal * angle[other as usize];
            }
        }
        let normal = unit_or(sum, unit_or(own, Vec3::Y));
        let quantised = [
            (normal.x * 16384.0).round() as i32,
            (normal.y * 16384.0).round() as i32,
            (normal.z * 16384.0).round() as i32,
        ];
        let at = *emitted.entry((vertex, quantised)).or_insert_with(|| {
            push_vertex(&mut out, mesh, vertex as usize);
            // The copied vertex brought its own entry along; replace it.
            out.normals.truncate(out.positions.len() - 1);
            out.normals.push(arr(normal));
            out.positions.len() as u32 - 1
        });
        indices.push(at);
    }
    out.indices = indices;
    out.submeshes.clone_from(&mesh.submeshes);
    *mesh = out;
    refresh_tangents(mesh);
}

/// Computes tangents from positions, normals and `uv0` the way
/// `MikkTSpace` does, so normal maps baked against that standard light
/// correctly:
///
/// - each face's tangent is the direction of increasing `u` across it,
///   and the face is *mirrored* when its texture coordinates wind the
///   other way from its positions;
/// - vertices that agree exactly in position, normal and texture
///   coordinate are treated as one, however the index list shares them;
/// - at each such vertex the tangents of the faces around it are
///   projected into the plane of the normal and summed, weighted by the
///   angle the face subtends there (measured in that plane), separately
///   for mirrored and unmirrored faces;
/// - `w` is `-1` on mirrored faces, and a vertex index used by faces of
///   both kinds is split in two.
///
/// Two refinements of the reference implementation are not reproduced:
/// it also keeps apart faces that meet at a vertex without sharing an
/// edge, and it borrows a tangent for faces whose texture coordinates
/// have no area (here such faces contribute nothing).
///
/// # Errors
///
/// [`GeomError::MissingStream`] without normals or `uv0`, and
/// [`GeomError::InvalidIndices`] for a broken index list.
pub fn compute_tangents(mesh: &mut MeshData) -> Result<(), GeomError> {
    let n = mesh.positions.len();
    if mesh.normals.len() != n {
        return Err(GeomError::MissingStream("normals"));
    }
    if mesh.uv0.len() != n {
        return Err(GeomError::MissingStream("uv0"));
    }
    if !indices_valid(mesh) {
        return Err(GeomError::InvalidIndices);
    }
    mesh.tangents.clear();
    // Vertices identical in position, normal and texture coordinate
    // share one tangent space.
    let mut seen: HashMap<[u32; 8], u32> = HashMap::with_capacity(n);
    let group: Vec<u32> = (0..n)
        .map(|v| {
            let (p, q, uv) = (mesh.positions[v], mesh.normals[v], mesh.uv0[v]);
            let key = [
                bits(p[0]),
                bits(p[1]),
                bits(p[2]),
                bits(q[0]),
                bits(q[1]),
                bits(q[2]),
                bits(uv[0]),
                bits(uv[1]),
            ];
            let next = seen.len() as u32;
            *seen.entry(key).or_insert(next)
        })
        .collect();
    let tri_count = mesh.indices.len() / 3;
    let mut sums = vec![[Vec3::ZERO; 2]; seen.len()];
    // Which kinds of face each vertex index is a corner of.
    let mut serves = vec![[false; 2]; n];
    let mut mirrored = vec![false; tri_count];
    for t in 0..tri_count {
        let i = [
            mesh.indices[t * 3],
            mesh.indices[t * 3 + 1],
            mesh.indices[t * 3 + 2],
        ];
        let p = corners(&mesh.positions, &mesh.indices, t);
        let uv = [
            mesh.uv0[i[0] as usize],
            mesh.uv0[i[1] as usize],
            mesh.uv0[i[2] as usize],
        ];
        let (e1, e2) = (p[1] - p[0], p[2] - p[0]);
        // `v` runs down the image; the tangent frame is built with it
        // running up, hence the negated differences.
        let (du1, dv1) = (uv[1][0] - uv[0][0], uv[0][1] - uv[1][1]);
        let (du2, dv2) = (uv[2][0] - uv[0][0], uv[0][1] - uv[2][1]);
        let det = du1 * dv2 - du2 * dv1;
        if det == 0.0 || !det.is_finite() {
            continue;
        }
        let Some(direction) = ((e1 * dv2 - e2 * dv1) * det.signum()).try_normalize() else {
            continue;
        };
        let side = usize::from(det < 0.0);
        mirrored[t] = det < 0.0;
        for k in 0..3 {
            let vertex = i[k] as usize;
            serves[vertex][side] = true;
            let normal = v3(mesh.normals[vertex]);
            let flatten = |v: Vec3| (v - normal * normal.dot(v)).try_normalize();
            let (Some(flat), Some(a), Some(b)) = (
                flatten(direction),
                flatten(p[(k + 1) % 3] - p[k]),
                flatten(p[(k + 2) % 3] - p[k]),
            ) else {
                continue;
            };
            let angle = a.dot(b).clamp(-1.0, 1.0).acos();
            sums[group[vertex] as usize][side] += flat * angle;
        }
    }
    // Split vertex indices that serve both orientations.
    let mut twin = vec![u32::MAX; n];
    for v in 0..n {
        if serves[v][0] && serves[v][1] {
            twin[v] = duplicate_vertex(mesh, v);
        }
    }
    for t in 0..tri_count {
        if mirrored[t] {
            for k in 0..3 {
                let v = mesh.indices[t * 3 + k] as usize;
                if twin[v] != u32::MAX {
                    mesh.indices[t * 3 + k] = twin[v];
                }
            }
        }
    }
    let mut tangents = vec![[1.0, 0.0, 0.0, 1.0]; mesh.positions.len()];
    for v in 0..n {
        let normal = unit_or(v3(mesh.normals[v]), Vec3::Y);
        let both = sums[group[v] as usize];
        // The orientation this index keeps: the one it serves, or for an
        // index no textured face uses, whichever its group has.
        let side = if serves[v][0] {
            0
        } else if serves[v][1] {
            1
        } else {
            usize::from(both[0].length_squared() == 0.0 && both[1].length_squared() > 0.0)
        };
        let t = both[side]
            .try_normalize()
            .unwrap_or_else(|| perpendicular(normal));
        tangents[v] = [t.x, t.y, t.z, if side == 0 { 1.0 } else { -1.0 }];
        if twin[v] != u32::MAX {
            let t = unit_or(both[1], t);
            tangents[twin[v] as usize] = [t.x, t.y, t.z, -1.0];
        }
    }
    mesh.tangents = tangents;
    Ok(())
}

/// The sign of the determinant of a matrix's upper-left 3×3: negative
/// when the transform mirrors.
fn handedness(matrix: &Mat4) -> f32 {
    let [x, y, z, _] = matrix.cols;
    x.truncate().dot(y.truncate().cross(z.truncate()))
}

/// Moves a mesh by an affine matrix: positions by the matrix, normals by
/// its inverse transpose, tangents by its linear part. A mirroring
/// matrix also reverses the winding and the tangents' sign, so the result
/// still faces outward.
pub fn transform(mesh: &mut MeshData, matrix: &Mat4) {
    let normal_matrix = matrix.normal_matrix().unwrap_or(*matrix);
    for p in &mut mesh.positions {
        *p = arr(matrix.transform_point(v3(*p)));
    }
    for n in &mut mesh.normals {
        *n = arr(unit_or(normal_matrix.transform_vector(v3(*n)), v3(*n)));
    }
    let mirror = handedness(matrix) < 0.0;
    for t in &mut mesh.tangents {
        let old = Vec3::new(t[0], t[1], t[2]);
        let moved = unit_or(matrix.transform_vector(old), old);
        *t = [moved.x, moved.y, moved.z, if mirror { -t[3] } else { t[3] }];
    }
    if mirror {
        for tri in mesh.indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }
}

/// Appends `other`, moved by `transform`, to `into`. Streams only one of
/// the two carries are filled with neutral values for the other's
/// vertices (white, zero coordinates, `+Y` normals, the first joint).
/// Material runs are kept: `other`'s follow `into`'s.
pub fn merge(into: &mut MeshData, other: &MeshData, transform_by: &Mat4) {
    let mut moved = other.clone();
    transform(&mut moved, transform_by);
    let (before, added) = (into.positions.len(), moved.positions.len());
    let index_base = into.indices.len() as u32;
    if !into.submeshes.is_empty() || !moved.submeshes.is_empty() {
        let mut runs = if before == 0 && into.indices.is_empty() {
            Vec::new()
        } else {
            into.runs()
        };
        for run in moved.runs() {
            runs.push(Submesh {
                first_index: run.first_index.saturating_add(index_base),
                ..run
            });
        }
        into.submeshes = runs;
    }
    macro_rules! join {
        ($stream:ident, $neutral:expr) => {
            let (here, there) = (
                into.$stream.len() == before && before > 0,
                !moved.$stream.is_empty(),
            );
            if here || there {
                if !here {
                    into.$stream = vec![$neutral; before];
                }
                if there {
                    into.$stream.append(&mut moved.$stream);
                } else {
                    into.$stream.resize(before + added, $neutral);
                }
            }
        };
    }
    join!(normals, [0.0, 1.0, 0.0]);
    join!(tangents, [1.0, 0.0, 0.0, 1.0]);
    join!(uv0, [0.0, 0.0]);
    join!(uv1, [0.0, 0.0]);
    join!(colors, [1.0, 1.0, 1.0, 1.0]);
    join!(joints, [0, 0, 0, 0]);
    join!(weights, [1.0, 0.0, 0.0, 0.0]);
    into.positions.append(&mut moved.positions);
    into.indices.extend(
        moved
            .indices
            .iter()
            .map(|&i| i.saturating_add(before as u32)),
    );
}

/// Reverses every triangle's winding and negates the normals (and the
/// tangents' sign), turning the surface inside out.
pub fn flip_winding(mesh: &mut MeshData) {
    for tri in mesh.indices.as_chunks_mut::<3>().0 {
        tri.swap(1, 2);
    }
    for n in &mut mesh.normals {
        *n = [-n[0], -n[1], -n[2]];
    }
    for t in &mut mesh.tangents {
        t[3] = -t[3];
    }
}

/// Where [`store_outline_normals`] writes the smoothed normals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineStream {
    /// Into `uv1`, octahedral-encoded ([`octahedral_encode`]) in the unit
    /// square. Leaves tangents free for normal mapping.
    Uv1,
    /// Into `tangents.xyz` as an object-space unit vector, with `w = 1`.
    /// For meshes that are not normal-mapped.
    Tangents,
}

/// For each vertex, the angle-weighted average of the face normals
/// around every vertex at the same position. Unlike the shading normals,
/// these are continuous across hard edges and seams, so pushing vertices
/// along them (the inverted-hull outline) opens no gaps at corners.
#[must_use]
pub fn outline_normals(mesh: &MeshData) -> Vec<[f32; 3]> {
    let n = mesh.positions.len();
    if !indices_valid(mesh) {
        return vec![[0.0, 1.0, 0.0]; n];
    }
    let (ids, id_count) = position_ids(&mesh.positions);
    let mut sums = vec![Vec3::ZERO; id_count as usize];
    for t in 0..mesh.indices.len() / 3 {
        let p = corners(&mesh.positions, &mesh.indices, t);
        let Some(normal) = triangle_cross(p[0], p[1], p[2]).try_normalize() else {
            continue;
        };
        for k in 0..3 {
            let angle = corner_angle(p[k], p[(k + 1) % 3], p[(k + 2) % 3]);
            sums[ids[mesh.indices[t * 3 + k] as usize] as usize] += normal * angle;
        }
    }
    (0..n)
        .map(|v| {
            let fallback = mesh.normals.get(v).map_or(Vec3::Y, |&x| v3(x));
            arr(unit_or(sums[ids[v] as usize], fallback))
        })
        .collect()
}

/// Computes [`outline_normals`] and writes them into the stream chosen.
pub fn store_outline_normals(mesh: &mut MeshData, stream: OutlineStream) {
    let normals = outline_normals(mesh);
    match stream {
        OutlineStream::Uv1 => {
            mesh.uv1 = normals.iter().map(|&n| octahedral_encode(v3(n))).collect();
        }
        OutlineStream::Tangents => {
            mesh.tangents = normals.iter().map(|n| [n[0], n[1], n[2], 1.0]).collect();
        }
    }
}

/// Packs a unit vector into the unit square (octahedral mapping, `+Z`
/// hemisphere in the centre diamond).
///
/// A shader undoes it with: `e = e * 2 - 1; n = vec3(e, 1 - |e.x| - |e.y|);
/// t = max(-n.z, 0); n.xy -= sign(n.xy) * t; n = normalize(n)`.
#[must_use]
pub fn octahedral_encode(n: Vec3) -> [f32; 2] {
    let sum = n.x.abs() + n.y.abs() + n.z.abs();
    if !(sum > 0.0 && sum.is_finite()) {
        return [0.5, 0.5];
    }
    let (mut x, mut y) = (n.x / sum, n.y / sum);
    if n.z < 0.0 {
        let (fx, fy) = ((1.0 - y.abs()).copysign(x), (1.0 - x.abs()).copysign(y));
        x = fx;
        y = fy;
    }
    [x * 0.5 + 0.5, y * 0.5 + 0.5]
}

/// The unit vector [`octahedral_encode`] packed.
#[must_use]
pub fn octahedral_decode(e: [f32; 2]) -> Vec3 {
    let (x, y) = (e[0] * 2.0 - 1.0, e[1] * 2.0 - 1.0);
    let z = 1.0 - x.abs() - y.abs();
    let t = (-z).max(0.0);
    unit_or(Vec3::new(x - t.copysign(x), y - t.copysign(y), z), Vec3::Z)
}

/// Sets `uv0` by projecting positions onto a plane: `u` and `v` are the
/// distances from `origin` along `u_axis` and `v_axis`, measured in units
/// of each axis's own length (so an axis two metres long maps two metres
/// to one texture repeat). Tangents, when present, are recomputed.
pub fn project_uv_planar(mesh: &mut MeshData, origin: Vec3, u_axis: Vec3, v_axis: Vec3) {
    let (lu, lv) = (u_axis.length_squared(), v_axis.length_squared());
    mesh.uv0 = mesh
        .positions
        .iter()
        .map(|&p| {
            let d = v3(p) - origin;
            [
                if lu > 0.0 { d.dot(u_axis) / lu } else { 0.0 },
                if lv > 0.0 { d.dot(v_axis) / lv } else { 0.0 },
            ]
        })
        .collect();
    refresh_tangents(mesh);
}

/// Sets `uv0` by box projection: every triangle is projected along the
/// axis its face normal is closest to, at `scale` texture repeats per
/// metre, unmirrored on all six sides. Vertices shared by triangles that
/// project along different axes are split.
pub fn project_uv_box(mesh: &mut MeshData, scale: f32) {
    if !indices_valid(mesh) {
        return;
    }
    let scale = finite_or(scale, 0.0);
    let mut out = MeshData::default();
    let mut emitted: HashMap<(u32, u8), u32> = HashMap::with_capacity(mesh.positions.len());
    let mut indices = Vec::with_capacity(mesh.indices.len());
    for t in 0..mesh.indices.len() / 3 {
        let p = corners(&mesh.positions, &mesh.indices, t);
        let normal = triangle_cross(p[0], p[1], p[2]);
        let (ax, ay, az) = (normal.x.abs(), normal.y.abs(), normal.z.abs());
        let side: u8 = if ax >= ay && ax >= az {
            u8::from(normal.x < 0.0)
        } else if ay >= az {
            2 + u8::from(normal.y < 0.0)
        } else {
            4 + u8::from(normal.z < 0.0)
        };
        for k in 0..3 {
            let vertex = mesh.indices[t * 3 + k];
            let at = *emitted.entry((vertex, side)).or_insert_with(|| {
                push_vertex(&mut out, mesh, vertex as usize);
                let q = p[k];
                let uv = match side {
                    0 => [-q.z, -q.y],
                    1 => [q.z, -q.y],
                    2 => [q.x, q.z],
                    3 => [q.x, -q.z],
                    4 => [q.x, -q.y],
                    _ => [-q.x, -q.y],
                };
                let uv = [uv[0] * scale, uv[1] * scale];
                // The copied vertex brought its own entry along; replace it.
                out.uv0.truncate(out.positions.len() - 1);
                out.uv0.push(uv);
                out.positions.len() as u32 - 1
            });
            indices.push(at);
        }
    }
    out.indices = indices;
    out.submeshes.clone_from(&mesh.submeshes);
    *mesh = out;
    refresh_tangents(mesh);
}

/// Rewrites `uv0` from one wrapped `u` and one `v` per vertex, doubling
/// vertices along the seam where `u` wraps from one back to zero. A
/// vertex flagged in `pole` sits on the projection's axis, where `u` has
/// no meaning: it takes, per triangle, the middle of the other two
/// corners' `u`.
fn apply_wrapped_uv(mesh: &mut MeshData, uv: &[[f32; 2]], pole: &[bool]) {
    let mut out = MeshData::default();
    let mut emitted: HashMap<(u32, i32), u32> = HashMap::with_capacity(mesh.positions.len());
    let mut indices = Vec::with_capacity(mesh.indices.len());
    for tri in mesh.indices.as_chunks::<3>().0 {
        let mut u = [
            uv[tri[0] as usize][0],
            uv[tri[1] as usize][0],
            uv[tri[2] as usize][0],
        ];
        let on_pole = [
            pole[tri[0] as usize],
            pole[tri[1] as usize],
            pole[tri[2] as usize],
        ];
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for k in 0..3 {
            if !on_pole[k] {
                low = low.min(u[k]);
                high = high.max(u[k]);
            }
        }
        if high - low > 0.5 {
            for value in &mut u {
                if *value < 0.5 {
                    *value += 1.0;
                }
            }
        }
        for k in 0..3 {
            if on_pole[k] {
                let (a, b) = ((k + 1) % 3, (k + 2) % 3);
                u[k] = match (on_pole[a], on_pole[b]) {
                    (false, false) => f32::midpoint(u[a], u[b]),
                    (false, true) => u[a],
                    (true, false) => u[b],
                    (true, true) => 0.0,
                };
            }
        }
        for k in 0..3 {
            let vertex = tri[k];
            let key = (vertex, (u[k] * 65536.0).round() as i32);
            let at = *emitted.entry(key).or_insert_with(|| {
                push_vertex(&mut out, mesh, vertex as usize);
                let value = [u[k], uv[vertex as usize][1]];
                // The copied vertex brought its own entry along; replace it.
                out.uv0.truncate(out.positions.len() - 1);
                out.uv0.push(value);
                out.positions.len() as u32 - 1
            });
            indices.push(at);
        }
    }
    out.indices = indices;
    out.submeshes.clone_from(&mesh.submeshes);
    *mesh = out;
    refresh_tangents(mesh);
}

/// Sets `uv0` by cylindrical projection about the line through the
/// bounds' centre along `axis`: `u` is the angle around it and `v` runs
/// from the top of the mesh (along the axis) to the bottom. Vertices are
/// doubled along the seam.
pub fn project_uv_cylindrical(mesh: &mut MeshData, axis: Vec3) {
    let Some(aabb) = bounds(mesh) else {
        return;
    };
    if !indices_valid(mesh) {
        return;
    }
    let axis = unit_or(axis, Vec3::Y);
    let centre = aabb.center();
    // A frame whose "forward" plays the part +Z plays for the upright
    // case, so `u` runs the same way round as on the generated shapes.
    let forward = if axis.dot(Vec3::Z).abs() < 0.99 {
        unit_or(Vec3::Z - axis * axis.dot(Vec3::Z), Vec3::Z)
    } else {
        perpendicular(axis)
    };
    let side = axis.cross(forward);
    let heights: Vec<f32> = mesh
        .positions
        .iter()
        .map(|&p| (v3(p) - centre).dot(axis))
        .collect();
    let low = heights.iter().copied().fold(f32::MAX, f32::min);
    let high = heights.iter().copied().fold(f32::MIN, f32::max);
    let uv: Vec<[f32; 2]> = mesh
        .positions
        .iter()
        .zip(&heights)
        .map(|(&p, &h)| {
            let d = v3(p) - centre;
            let mut u = d.dot(side).atan2(d.dot(forward)) / TAU;
            if u < 0.0 {
                u += 1.0;
            }
            [
                u,
                if high > low {
                    (high - h) / (high - low)
                } else {
                    0.0
                },
            ]
        })
        .collect();
    let reach = (aabb.max() - aabb.min()).length_squared();
    let pole: Vec<bool> = mesh
        .positions
        .iter()
        .map(|&p| {
            let d = v3(p) - centre;
            (d - axis * d.dot(axis)).length_squared() <= 1e-12 * reach
        })
        .collect();
    apply_wrapped_uv(mesh, &uv, &pole);
}

/// Sets `uv0` by spherical projection about the bounds' centre: `u` is
/// the longitude about `+Y` and `v` the angle down from `+Y`, the same
/// mapping the generated spheres carry. Vertices are doubled along the
/// seam.
pub fn project_uv_spherical(mesh: &mut MeshData) {
    let Some(aabb) = bounds(mesh) else {
        return;
    };
    if !indices_valid(mesh) {
        return;
    }
    let centre = aabb.center();
    let uv: Vec<[f32; 2]> = mesh
        .positions
        .iter()
        .map(|&p| {
            let d = unit_or(v3(p) - centre, Vec3::Y);
            let mut u = d.x.atan2(d.z) / TAU;
            if u < 0.0 {
                u += 1.0;
            }
            [u, d.y.clamp(-1.0, 1.0).acos() / core::f32::consts::PI]
        })
        .collect();
    let pole: Vec<bool> = mesh
        .positions
        .iter()
        .map(|&p| {
            let d = v3(p) - centre;
            d.x * d.x + d.z * d.z <= 1e-12 * d.length_squared()
        })
        .collect();
    apply_wrapped_uv(mesh, &uv, &pole);
}

/// Splits a mesh into one mesh per material: every run drawn with the
/// same material slot is gathered, with just the vertices it uses, into
/// a mesh of its own (which states no runs). Returned in order of
/// material slot, each with its slot number. A mesh without runs comes
/// back whole as slot zero.
#[must_use]
pub fn split_by_material(mesh: &MeshData) -> Vec<(u32, MeshData)> {
    if !indices_valid(mesh) {
        return Vec::new();
    }
    let runs = mesh.runs();
    let mut slots: Vec<u32> = runs.iter().map(|run| run.material).collect();
    slots.sort_unstable();
    slots.dedup();
    slots
        .into_iter()
        .map(|slot| {
            let mut remap = vec![u32::MAX; mesh.positions.len()];
            let mut order = Vec::new();
            let mut indices = Vec::new();
            for run in runs.iter().filter(|run| run.material == slot) {
                let start = (run.first_index as usize).min(mesh.indices.len());
                let end = (start + run.index_count as usize).min(mesh.indices.len());
                for &i in &mesh.indices[start..end] {
                    if remap[i as usize] == u32::MAX {
                        remap[i as usize] = order.len() as u32;
                        order.push(i);
                    }
                    indices.push(remap[i as usize]);
                }
            }
            indices.truncate(indices.len() / 3 * 3);
            (slot, rebuilt(mesh, &order, indices, Vec::new()))
        })
        .collect()
}

/// Positions and triangle indices only: what a physics engine consumes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TriangleSoup {
    /// Distinct positions, in metres.
    pub positions: Vec<[f32; 3]>,
    /// Three indices into `positions` per triangle, counter-clockwise
    /// seen from the front.
    pub indices: Vec<u32>,
}

/// The mesh as a collision triangle soup: vertices at the same position
/// are merged whatever their other attributes, and triangles without
/// area are dropped.
#[must_use]
pub fn collision_soup(mesh: &MeshData) -> TriangleSoup {
    let mut soup = TriangleSoup::default();
    if !indices_valid(mesh) {
        return soup;
    }
    let (ids, id_count) = position_ids(&mesh.positions);
    soup.positions = vec![[0.0; 3]; id_count as usize];
    for (v, &id) in ids.iter().enumerate() {
        soup.positions[id as usize] = mesh.positions[v];
    }
    for tri in mesh.indices.as_chunks::<3>().0 {
        let (a, b, c) = (
            ids[tri[0] as usize],
            ids[tri[1] as usize],
            ids[tri[2] as usize],
        );
        if a == b || b == c || a == c {
            continue;
        }
        let area = triangle_cross(
            v3(soup.positions[a as usize]),
            v3(soup.positions[b as usize]),
            v3(soup.positions[c as usize]),
        );
        if area.length_squared() > 0.0 {
            soup.indices.extend_from_slice(&[a, b, c]);
        }
    }
    soup
}

/// Whether the surface is closed and consistently wound: joining
/// vertices by position, every edge is used by exactly two triangles, in
/// opposite directions.
#[must_use]
pub fn is_watertight(mesh: &MeshData) -> bool {
    if mesh.indices.is_empty() || !indices_valid(mesh) {
        return false;
    }
    let (ids, _) = position_ids(&mesh.positions);
    let mut edges: HashMap<(u32, u32), u32> = HashMap::with_capacity(mesh.indices.len());
    for tri in mesh.indices.as_chunks::<3>().0 {
        for k in 0..3 {
            let (a, b) = (ids[tri[k] as usize], ids[tri[(k + 1) % 3] as usize]);
            if a == b {
                return false;
            }
            *edges.entry((a, b)).or_insert(0) += 1;
        }
    }
    edges
        .iter()
        .all(|(&(a, b), &count)| count == 1 && edges.get(&(b, a)) == Some(&1))
}

/// The volume enclosed by a closed mesh, positive when its triangles
/// face outward. Meaningless for an open surface.
#[must_use]
pub fn signed_volume(mesh: &MeshData) -> f32 {
    if !indices_valid(mesh) {
        return 0.0;
    }
    // Measured from the mesh's first vertex, in double precision: the
    // sum is of terms the size of the mesh's distance from the origin
    // cubed, and has to come out as the mesh's own size cubed.
    let Some(&first) = mesh.positions.first() else {
        return 0.0;
    };
    let origin = first.map(f64::from);
    let local = |p: Vec3| {
        [
            f64::from(p.x) - origin[0],
            f64::from(p.y) - origin[1],
            f64::from(p.z) - origin[2],
        ]
    };
    let mut six = 0.0_f64;
    for t in 0..mesh.indices.len() / 3 {
        let [a, b, c] = corners(&mesh.positions, &mesh.indices, t).map(local);
        six += a[0] * (b[1] * c[2] - b[2] * c[1])
            + a[1] * (b[2] * c[0] - b[0] * c[2])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
    }
    (six / 6.0) as f32
}

/// The total area of the mesh's triangles, in square metres.
#[must_use]
pub fn surface_area(mesh: &MeshData) -> f32 {
    if !indices_valid(mesh) {
        return 0.0;
    }
    let mut twice = 0.0_f64;
    for t in 0..mesh.indices.len() / 3 {
        let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
        twice += f64::from(triangle_cross(a, b, c).length());
    }
    (twice * 0.5) as f32
}

/// The centre of mass of the solid a closed mesh encloses, taking it to
/// be of uniform density, or `None` when it encloses no volume. This is
/// where the solid balances, which for an uneven shape is not the centre
/// of its bounds.
#[must_use]
pub fn center_of_mass(mesh: &MeshData) -> Option<Vec3> {
    if !indices_valid(mesh) {
        return None;
    }
    // Measured from the first vertex, so a mesh far from the origin
    // loses no precision to its position.
    let origin = v3(*mesh.positions.first()?);
    let mut six = 0.0_f64;
    let mut moment = [0.0_f64; 3];
    for t in 0..mesh.indices.len() / 3 {
        let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
        let (a, b, c) = (a - origin, b - origin, c - origin);
        // The tetrahedron from the reference point to this triangle.
        let volume = f64::from(a.dot(b.cross(c)));
        let sum = a + b + c;
        six += volume;
        moment[0] += volume * f64::from(sum.x);
        moment[1] += volume * f64::from(sum.y);
        moment[2] += volume * f64::from(sum.z);
    }
    if six.abs() <= f64::EPSILON {
        return None;
    }
    // Each tetrahedron's centroid is a quarter of its corner sum.
    let scale = 0.25 / six;
    Some(
        origin
            + Vec3::new(
                (moment[0] * scale) as f32,
                (moment[1] * scale) as f32,
                (moment[2] * scale) as f32,
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;
    use renew_math::Vec2;

    /// Closed, outward wound, and shaded outward at every corner.
    fn assert_closed(name: &str, mesh: &MeshData) {
        assert_eq!(mesh.validate(), Ok(()), "{name}");
        assert!(is_watertight(mesh), "{name} is not watertight");
        assert!(signed_volume(mesh) > 0.0, "{name} is inside out");
        assert_eq!(mesh.normals.len(), mesh.positions.len(), "{name}");
        assert_eq!(mesh.tangents.len(), mesh.positions.len(), "{name}");
        assert_eq!(mesh.uv0.len(), mesh.positions.len(), "{name}");
        for t in 0..mesh.triangle_count() {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            let face = triangle_cross(a, b, c);
            assert!(face.length() > 0.0, "{name} has a degenerate triangle");
            for k in 0..3 {
                let v = mesh.indices[t * 3 + k] as usize;
                let n = v3(mesh.normals[v]);
                assert!((n.length() - 1.0).abs() < 1e-4, "{name}: normal not unit");
                assert!(n.dot(face) > 0.0, "{name}: normal points inward");
                let tangent = mesh.tangents[v];
                let tv = Vec3::new(tangent[0], tangent[1], tangent[2]);
                assert!(tv.dot(n).abs() < 1e-3, "{name}: tangent not perpendicular");
            }
        }
    }

    #[test]
    fn closed_primitives_are_watertight_and_face_outward() {
        let size = Vec3::new(2.0, 1.0, 3.0);
        assert_closed("cuboid", &primitives::cuboid(size));
        assert_closed(
            "cuboid_subdivided",
            &primitives::cuboid_subdivided(size, [3, 2, 4]),
        );
        assert_closed("rounded_box", &primitives::rounded_box(size, 0.25, 4));
        assert_closed(
            "rounded_box (round)",
            &primitives::rounded_box(Vec3::new(1.0, 1.0, 1.0), 0.5, 3),
        );
        assert_closed("uv_sphere", &primitives::uv_sphere(1.5, 16, 8));
        assert_closed("icosphere", &primitives::icosphere(1.5, 2));
        assert_closed("cylinder", &primitives::cylinder(0.5, 2.0, 12, true));
        assert_closed("cone", &primitives::cone(0.5, 2.0, 12, true));
        assert_closed("frustum", &primitives::frustum(1.0, 0.4, 2.0, 12, 3, true));
        assert_closed("capsule", &primitives::capsule(0.5, 1.0, 12, 4));
        assert_closed("capsule (sphere)", &primitives::capsule(0.5, 0.0, 12, 4));
        assert_closed("torus", &primitives::torus(2.0, 0.5, 16, 8));
        assert_closed("hemisphere", &primitives::hemisphere(1.5, 16, 6, true));
        assert_closed("prism", &primitives::prism(6, 1.0, 2.0));
        assert_closed("pyramid", &primitives::pyramid(Vec2::new(2.0, 3.0), 2.0));
        assert_closed("wedge", &primitives::wedge(size));
        assert_closed("stairs", &primitives::stairs(size, 5));
        assert_closed("tube", &primitives::tube(1.0, 0.6, 2.0, 12));
        assert_closed("arrow", &primitives::arrow(2.0, 0.1, 0.5, 0.3, 12));
    }

    #[test]
    fn primitive_volumes_match_their_formulas() {
        let cube = primitives::cuboid(Vec3::new(2.0, 1.0, 3.0));
        assert!((signed_volume(&cube) - 6.0).abs() < 1e-4);
        let sphere = primitives::icosphere(1.0, 4);
        let exact = 4.0 / 3.0 * core::f32::consts::PI;
        assert!((signed_volume(&sphere) - exact).abs() < 0.02 * exact);
        let pyramid = primitives::pyramid(Vec2::new(2.0, 3.0), 2.0);
        assert!((signed_volume(&pyramid) - 4.0).abs() < 1e-4);
        let prism = primitives::prism(4, core::f32::consts::SQRT_2, 3.0);
        assert!((signed_volume(&prism) - 12.0).abs() < 1e-3);
        assert!((surface_area(&cube) - 22.0).abs() < 1e-4);
        assert!((surface_area(&primitives::quad(Vec2::new(2.0, 3.0))) - 6.0).abs() < 1e-5);
        // A cone balances a quarter of the way up from its base, wherever
        // it stands.
        let mut cone = primitives::cone(1.0, 4.0, 64, true);
        transform(
            &mut cone,
            &Mat4::from_translation(Vec3::new(100.0, 50.0, -30.0)),
        );
        let balance = center_of_mass(&cone).unwrap();
        assert!(
            (balance - Vec3::new(100.0, 49.0, -30.0)).length() < 1e-3,
            "{balance:?}"
        );
        assert!(center_of_mass(&primitives::quad(Vec2::new(1.0, 1.0))).is_none());
        let torus = primitives::torus(2.0, 0.5, 64, 32);
        let exact = 2.0 * core::f32::consts::PI.powi(2) * 2.0 * 0.25;
        assert!((signed_volume(&torus) - exact).abs() < 0.02 * exact);
    }

    #[test]
    fn generated_tangents_agree_with_computed_ones() {
        // The analytic tangents of a sphere and the tangents derived from
        // its texture coordinates must describe the same frame.
        let analytic = primitives::uv_sphere(1.0, 24, 12);
        let mut derived = analytic.clone();
        compute_tangents(&mut derived).unwrap();
        assert_eq!(
            derived.positions.len(),
            analytic.positions.len(),
            "no mirrored faces"
        );
        for (v, (a, d)) in analytic.tangents.iter().zip(&derived.tangents).enumerate() {
            // Pole rows have no well-defined tangent.
            let y = analytic.positions[v][1].abs();
            if y > 0.95 {
                continue;
            }
            let dot = a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
            assert!(dot > 0.95, "vertex {v}: {a:?} vs {d:?}");
            assert_eq!(a[3], d[3]);
        }
    }

    #[test]
    fn weld_unweld_and_crease_normals_round_trip() {
        let mut cube = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
        assert_eq!(cube.vertex_count(), 24);
        unweld(&mut cube);
        assert_eq!(cube.vertex_count(), 36);
        weld(&mut cube, 1e-6);
        assert_eq!(cube.vertex_count(), 24);
        // Smooth across everything: one normal per corner position, but
        // the three texture seams at each corner remain.
        compute_normals_crease(&mut cube, core::f32::consts::PI);
        let n = v3(cube.normals[0]);
        let p = unit_or(v3(cube.positions[0]), Vec3::Y);
        assert!(n.dot(p) > 0.99);
        // A crease angle under ninety degrees keeps the faces flat.
        compute_normals_crease(&mut cube, 0.5);
        for t in 0..cube.triangle_count() {
            let [a, b, c] = corners(&cube.positions, &cube.indices, t);
            let face = unit_or(triangle_cross(a, b, c), Vec3::Y);
            assert!(v3(cube.normals[cube.indices[t * 3] as usize]).dot(face) > 0.999);
        }
    }

    #[test]
    fn outline_normals_are_continuous_across_hard_edges() {
        let mut cube = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
        let outline = outline_normals(&cube);
        for (v, n) in outline.iter().enumerate() {
            let p = unit_or(v3(cube.positions[v]), Vec3::Y);
            assert!(
                v3(*n).dot(p) > 0.999,
                "corner normals point along the diagonal"
            );
        }
        store_outline_normals(&mut cube, OutlineStream::Uv1);
        for (v, &e) in cube.uv1.iter().enumerate() {
            assert!(octahedral_decode(e).dot(v3(outline[v])) > 0.9999);
        }
    }

    #[test]
    fn merge_offsets_indices_and_mirrors_keep_facing_out() {
        let mut scene = MeshData::default();
        let cube = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
        merge(
            &mut scene,
            &cube,
            &Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0)),
        );
        merge(
            &mut scene,
            &cube,
            &Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
        );
        assert_eq!(scene.validate(), Ok(()));
        assert_eq!(scene.vertex_count(), 48);
        assert!((signed_volume(&scene) - 2.0).abs() < 1e-4);
        let soup = collision_soup(&scene);
        assert_eq!(soup.positions.len(), 16);
        assert_eq!(soup.indices.len(), 72);
    }
}
