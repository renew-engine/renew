//! Midpoint and Loop subdivision.

use std::collections::HashMap;

use renew_math::Vec3;
use renew_mesh::MeshData;

use crate::ops::{
    compute_tangents, corner_angle, indices_valid, per_run, position_ids, push_blend, push_vertex,
};
use crate::util::{arr, corners, triangle_cross, unit_or, v3};

/// Splits every triangle into four by its edge midpoints, without moving
/// anything: the surface is unchanged and four times as dense. All
/// streams are interpolated; material runs are kept.
#[must_use]
pub fn subdivide_midpoint(mesh: &MeshData) -> MeshData {
    if !indices_valid(mesh) {
        return mesh.clone();
    }
    let mut out = MeshData::default();
    for v in 0..mesh.positions.len() {
        push_vertex(&mut out, mesh, v);
    }
    let mut mids: HashMap<(u32, u32), u32> = HashMap::with_capacity(mesh.indices.len());
    let (indices, runs) = per_run(mesh, |run, list| {
        for tri in run.as_chunks::<3>().0 {
            let mut mid = |a: u32, b: u32| -> u32 {
                *mids.entry((a.min(b), a.max(b))).or_insert_with(|| {
                    push_blend(&mut out, mesh, &[(a.min(b), 0.5), (a.max(b), 0.5)]);
                    out.positions.len() as u32 - 1
                })
            };
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            let (ab, bc, ca) = (mid(a, b), mid(b, c), mid(c, a));
            list.extend_from_slice(&[a, ab, ca, b, bc, ab, c, ca, bc, ab, bc, ca]);
        }
    });
    out.indices = indices;
    out.submeshes = runs;
    out
}

/// One step of Loop subdivision: every triangle becomes four and the
/// surface is smoothed toward its limit.
///
/// Connectivity is taken by position, so vertices doubled for texture
/// seams or hard edges stay together and the surface does not tear —
/// which also means hard edges are rounded. Open boundaries stay
/// boundaries and shrink only along themselves. Texture coordinates,
/// colours and skin weights are interpolated linearly; normals and
/// tangents, when the mesh has them, are recomputed.
#[must_use]
pub fn subdivide_loop(mesh: &MeshData) -> MeshData {
    if !indices_valid(mesh) {
        return mesh.clone();
    }
    let n = mesh.positions.len();
    let (ids, id_count) = position_ids(&mesh.positions);
    let id_count = id_count as usize;
    let mut pos = vec![Vec3::ZERO; id_count];
    for v in 0..n {
        pos[ids[v] as usize] = v3(mesh.positions[v]);
    }
    // Per undirected position edge: how many triangles use it, and the
    // sum of the positions opposite it.
    let mut edges: HashMap<(u32, u32), (u32, Vec3)> = HashMap::with_capacity(mesh.indices.len());
    for tri in mesh.indices.as_chunks::<3>().0 {
        let t = [
            ids[tri[0] as usize],
            ids[tri[1] as usize],
            ids[tri[2] as usize],
        ];
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
            continue;
        }
        for k in 0..3 {
            let (a, b, c) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
            let entry = edges.entry((a.min(b), a.max(b))).or_insert((0, Vec3::ZERO));
            entry.0 += 1;
            entry.1 += pos[c as usize];
        }
    }
    // Neighbour sums, gathered in triangle order so the arithmetic does
    // not depend on the map's iteration order.
    let mut valence = vec![0_u32; id_count];
    let mut ring = vec![Vec3::ZERO; id_count];
    let mut border_count = vec![0_u32; id_count];
    let mut border = vec![Vec3::ZERO; id_count];
    for tri in mesh.indices.as_chunks::<3>().0 {
        let t = [
            ids[tri[0] as usize],
            ids[tri[1] as usize],
            ids[tri[2] as usize],
        ];
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
            continue;
        }
        for k in 0..3 {
            let (a, b) = (t[k] as usize, t[(k + 1) % 3] as usize);
            valence[a] += 1;
            ring[a] += pos[b];
            let uses = edges
                .get(&((a.min(b)) as u32, (a.max(b)) as u32))
                .map_or(0, |e| e.0);
            if uses != 2 {
                border_count[a] += 1;
                border[a] += pos[b];
                border_count[b] += 1;
                border[b] += pos[a];
            }
        }
    }
    let moved: Vec<Vec3> = (0..id_count)
        .map(|i| {
            if border_count[i] > 0 {
                if border_count[i] == 2 {
                    pos[i] * 0.75 + border[i] * 0.125
                } else {
                    pos[i]
                }
            } else if valence[i] >= 3 {
                let count = valence[i] as f32;
                let beta = if valence[i] == 3 {
                    3.0 / 16.0
                } else {
                    3.0 / (8.0 * count)
                };
                pos[i] * (1.0 - count * beta) + ring[i] * beta
            } else {
                pos[i]
            }
        })
        .collect();

    let mut out = MeshData::default();
    let mut out_ids: Vec<u32> = Vec::with_capacity(n * 4);
    for v in 0..n {
        push_vertex(&mut out, mesh, v);
        out.positions[v] = arr(moved[ids[v] as usize]);
        out_ids.push(ids[v]);
    }
    let mut edge_ids: HashMap<(u32, u32), u32> = HashMap::with_capacity(edges.len());
    let mut mids: HashMap<(u32, u32), u32> = HashMap::with_capacity(mesh.indices.len());
    let (indices, runs) = per_run(mesh, |run, list| {
        for tri in run.as_chunks::<3>().0 {
            let mut mid = |a: u32, b: u32| -> u32 {
                let (lo, hi) = (a.min(b), a.max(b));
                *mids.entry((lo, hi)).or_insert_with(|| {
                    push_blend(&mut out, mesh, &[(lo, 0.5), (hi, 0.5)]);
                    let (pa, pb) = (ids[lo as usize], ids[hi as usize]);
                    let key = (pa.min(pb), pa.max(pb));
                    let ends = pos[key.0 as usize] + pos[key.1 as usize];
                    let point = match edges.get(&key) {
                        Some(&(2, opposite)) => ends * 0.375 + opposite * 0.125,
                        _ => ends * 0.5,
                    };
                    let at = out.positions.len() - 1;
                    out.positions[at] = arr(point);
                    let next = id_count as u32 + edge_ids.len() as u32;
                    out_ids.push(*edge_ids.entry(key).or_insert(next));
                    at as u32
                })
            };
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            let (ab, bc, ca) = (mid(a, b), mid(b, c), mid(c, a));
            list.extend_from_slice(&[a, ab, ca, b, bc, ab, c, ca, bc, ab, bc, ca]);
        }
    });
    out.indices = indices;
    out.submeshes = runs;

    if !mesh.normals.is_empty() {
        let mut sums = vec![Vec3::ZERO; id_count + edge_ids.len()];
        for t in 0..out.indices.len() / 3 {
            let p = corners(&out.positions, &out.indices, t);
            let Some(normal) = triangle_cross(p[0], p[1], p[2]).try_normalize() else {
                continue;
            };
            for k in 0..3 {
                let angle = corner_angle(p[k], p[(k + 1) % 3], p[(k + 2) % 3]);
                sums[out_ids[out.indices[t * 3 + k] as usize] as usize] += normal * angle;
            }
        }
        out.normals = out_ids
            .iter()
            .map(|&id| arr(unit_or(sums[id as usize], Vec3::Y)))
            .collect();
    }
    if !mesh.tangents.is_empty() && !mesh.normals.is_empty() && !mesh.uv0.is_empty() {
        // Normals and texture coordinates are present and the indices
        // were checked on entry, so there is nothing left to refuse.
        let _ = compute_tangents(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{is_watertight, signed_volume};
    use crate::primitives;

    #[test]
    fn midpoint_keeps_the_shape_and_loop_stays_closed() {
        let cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
        let dense = subdivide_midpoint(&cube);
        assert_eq!(dense.triangle_count(), 48);
        assert_eq!(dense.validate(), Ok(()));
        assert!((signed_volume(&dense) - 8.0).abs() < 1e-4);
        assert!(is_watertight(&dense));

        let mut smooth = cube;
        for _ in 0..3 {
            smooth = subdivide_loop(&smooth);
        }
        assert_eq!(smooth.triangle_count(), 12 * 64);
        assert_eq!(smooth.validate(), Ok(()));
        assert!(is_watertight(&smooth), "seams must not tear");
        // The cube shrinks toward a rounded blob, well inside its hull.
        let volume = signed_volume(&smooth);
        assert!(volume > 3.0 && volume < 7.0, "volume {volume}");
    }

    #[test]
    fn loop_subdivision_of_an_open_sheet_keeps_its_outline() {
        let sheet = primitives::grid(renew_math::Vec2::new(4.0, 2.0), 4, 2);
        let smooth = subdivide_loop(&sheet);
        let (low, high) = smooth.bounds().unwrap();
        // An open boundary moves only within itself: the sheet stays flat
        // and its long edges stay where they were.
        assert!(low[1].abs() < 1e-6 && high[1].abs() < 1e-6);
        assert!(high[0] <= 2.0 + 1e-6 && high[0] > 1.7);
    }
}
