//! Cutting a mesh with a plane.

use std::collections::HashMap;

use renew_math::{Vec2, Vec3};
use renew_mesh::{MeshData, Submesh};

use crate::ops::{indices_valid, per_run, push_blend, push_vertex};
use crate::triangulate::{signed_area, triangulate};
use crate::util::{arr, perpendicular, v3};

/// Keeps the part of a mesh on the side of a plane its `normal` points
/// to, cutting the triangles the plane passes through.
///
/// The plane passes through `point`. A triangle lying in the plane goes
/// with the side its solid is on, so a cut along a face of a box leaves
/// the whole box behind the plane and nothing in front. A plane that is
/// no plane — a normal of zero length, a point or normal that is not
/// finite — cuts nothing: the mesh comes back whole.
///
/// Vertices made by the cut have every
/// stream interpolated along the edge they lie on, so textures, colours
/// and skin weights run on unbroken up to the cut; material runs are
/// kept.
///
/// `cap` closes the cut with a flat face drawn with that material slot
/// (as one more run after the mesh's own), facing away from the kept
/// part. Capping needs a closed, consistently wound mesh: the outline of
/// the cut is traced from the cut edges, and outlines that do not close
/// are left open. Nested outlines (a cut through a hollow shape) become
/// holes. Cap vertices carry the cap's normal, a tangent, and texture
/// coordinates in metres across the cut plane; other streams are filled
/// with neutral values (white, the first joint).
#[must_use]
pub fn clip(mesh: &MeshData, point: Vec3, normal: Vec3, cap: Option<u32>) -> MeshData {
    let (Some(n), true, true) = (
        normal.try_normalize(),
        indices_valid(mesh),
        crate::util::usable(point),
    ) else {
        return mesh.clone();
    };
    let count = mesh.positions.len();
    // Signed distance of every vertex from the plane. A vertex within a
    // hair of the plane counts as on it: otherwise the cut would shave
    // slivers off beside such a vertex, with corners too close together
    // to tell apart.
    let reach = mesh
        .bounds()
        .map_or(0.0, |(low, high)| (v3(high) - v3(low)).length());
    let hair = reach * 1e-5;
    let side: Vec<f32> = mesh
        .positions
        .iter()
        .map(|&p| {
            let distance = n.dot(v3(p) - point);
            if distance.abs() <= hair {
                0.0
            } else {
                distance
            }
        })
        .collect();
    let mut out = MeshData::default();
    let mut remap = vec![u32::MAX; count];
    // Cut vertices by the edge they lie on: (kept end, dropped end).
    let mut cuts: HashMap<(u32, u32), u32> = HashMap::new();
    let (indices, runs) = per_run(mesh, |run, list| {
        for tri in run.as_chunks::<3>().0 {
            let inside = [
                side[tri[0] as usize] >= 0.0,
                side[tri[1] as usize] >= 0.0,
                side[tri[2] as usize] >= 0.0,
            ];
            let kept = inside.iter().filter(|&&x| x).count();
            if kept == 0 {
                continue;
            }
            // A cut through a vertex puts a cut vertex on top of it;
            // triangles that would have two corners in one place are
            // left out.
            let emit = |out: &MeshData, list: &mut Vec<u32>, corners: [u32; 3]| {
                let [a, b, c] = corners.map(|i| out.positions[i as usize]);
                if a != b && b != c && a != c {
                    list.extend_from_slice(&corners);
                }
            };
            let mut keep = |out: &mut MeshData, v: u32| -> u32 {
                if remap[v as usize] == u32::MAX {
                    remap[v as usize] = out.positions.len() as u32;
                    push_vertex(out, mesh, v as usize);
                }
                remap[v as usize]
            };
            if kept == 3 {
                // A triangle lying in the plane itself belongs to the
                // side its solid is on, which is the side it faces away
                // from; one without area belongs to neither.
                if tri.iter().all(|&v| side[v as usize] == 0.0) {
                    let [pa, pb, pc] = tri.map(|v| v3(mesh.positions[v as usize]));
                    if !((pb - pa).cross(pc - pa).dot(n) < 0.0) {
                        continue;
                    }
                }
                let (a, b, c) = (
                    keep(&mut out, tri[0]),
                    keep(&mut out, tri[1]),
                    keep(&mut out, tri[2]),
                );
                list.extend_from_slice(&[a, b, c]);
                continue;
            }
            let mut cut = |out: &mut MeshData, kept_end: u32, dropped_end: u32| -> u32 {
                *cuts.entry((kept_end, dropped_end)).or_insert_with(|| {
                    let (a, b) = (side[kept_end as usize], side[dropped_end as usize]);
                    let t = (a / (a - b)).clamp(0.0, 1.0);
                    push_blend(out, mesh, &[(kept_end, 1.0 - t), (dropped_end, t)]);
                    out.positions.len() as u32 - 1
                })
            };
            if kept == 1 {
                // Rotate so the kept corner comes first.
                let k = inside.iter().position(|&x| x).unwrap_or(0);
                let (v0, v1, v2) = (tri[k], tri[(k + 1) % 3], tri[(k + 2) % 3]);
                let a = keep(&mut out, v0);
                let p01 = cut(&mut out, v0, v1);
                let p02 = cut(&mut out, v0, v2);
                emit(&out, list, [a, p01, p02]);
            } else {
                // Rotate so the dropped corner comes first.
                let k = inside.iter().position(|&x| !x).unwrap_or(0);
                let (v0, v1, v2) = (tri[k], tri[(k + 1) % 3], tri[(k + 2) % 3]);
                let (a, b) = (keep(&mut out, v1), keep(&mut out, v2));
                let p20 = cut(&mut out, v2, v0);
                let p10 = cut(&mut out, v1, v0);
                emit(&out, list, [a, b, p20]);
                emit(&out, list, [a, p20, p10]);
            }
        }
    });
    out.indices = indices;
    out.submeshes = runs;
    if let Some(material) = cap {
        // The edges of what was kept that lie in the plane: between cut
        // vertices, or original vertices that were on the plane already.
        let mut on_plane = vec![false; out.positions.len()];
        for v in 0..count {
            if remap[v] != u32::MAX && side[v] == 0.0 {
                on_plane[remap[v] as usize] = true;
            }
        }
        for &made in cuts.values() {
            on_plane[made as usize] = true;
        }
        let mut in_plane: Vec<(u32, u32)> = Vec::new();
        for tri in out.indices.as_chunks::<3>().0 {
            for k in 0..3 {
                let (x, y) = (tri[k], tri[(k + 1) % 3]);
                if on_plane[x as usize] && on_plane[y as usize] {
                    in_plane.push((x, y));
                }
            }
        }
        add_cap(&mut out, mesh, &in_plane, n, material);
    }
    out
}

/// Cuts a mesh in two with a plane: the part on the side the `normal`
/// points to, and the part behind it. See [`clip`]; with `cap`, both
/// parts are closed.
#[must_use]
pub fn slice(mesh: &MeshData, point: Vec3, normal: Vec3, cap: Option<u32>) -> (MeshData, MeshData) {
    (
        clip(mesh, point, normal, cap),
        clip(mesh, point, -normal, cap),
    )
}

/// Closes the cut of `out` with a face looking against `n`. `in_plane`
/// lists the edges of the kept triangles that lie in the cutting plane;
/// the ones no other kept triangle runs back along are the rim of the
/// hole the cut left, and the cap runs along them the other way.
fn add_cap(out: &mut MeshData, source: &MeshData, in_plane: &[(u32, u32)], n: Vec3, material: u32) {
    // Join vertices by position: a texture seam doubles them.
    let mut ids: HashMap<[u32; 3], u32> = HashMap::new();
    let mut place: Vec<Vec3> = Vec::new();
    let mut id_of = |vertex: u32, out: &MeshData| -> u32 {
        let p = out.positions[vertex as usize];
        let key = [
            (p[0] + 0.0).to_bits(),
            (p[1] + 0.0).to_bits(),
            (p[2] + 0.0).to_bits(),
        ];
        *ids.entry(key).or_insert_with(|| {
            place.push(v3(p));
            place.len() as u32 - 1
        })
    };
    let directed: Vec<(u32, u32)> = in_plane
        .iter()
        .map(|&(a, b)| (id_of(a, out), id_of(b, out)))
        .filter(|&(a, b)| a != b)
        .collect();
    let present: std::collections::HashSet<(u32, u32)> = directed.iter().copied().collect();
    let edges: Vec<(u32, u32)> = directed
        .iter()
        .filter(|&&(a, b)| !present.contains(&(b, a)))
        .map(|&(a, b)| (b, a))
        .collect();
    // Follow the edges round into loops.
    let mut leaving: Vec<Vec<u32>> = vec![Vec::new(); place.len()];
    for (k, &(a, _)) in edges.iter().enumerate() {
        leaving[a as usize].push(k as u32);
    }
    let mut used = vec![false; edges.len()];
    let mut loops: Vec<Vec<u32>> = Vec::new();
    for first in 0..edges.len() {
        if used[first] {
            continue;
        }
        let start = edges[first].0;
        let mut ring = Vec::new();
        let mut edge = first;
        let closed = loop {
            used[edge] = true;
            ring.push(edges[edge].0);
            let end = edges[edge].1;
            if end == start {
                break true;
            }
            match leaving[end as usize].iter().find(|&&k| !used[k as usize]) {
                Some(&next) => edge = next as usize,
                None => break false,
            }
        };
        if closed && ring.len() >= 3 {
            loops.push(ring);
        }
    }
    if loops.is_empty() {
        return;
    }
    // Flatten into the plane, seen from the side the cap faces.
    let u = perpendicular(n);
    let v = (-n).cross(u);
    // Measured from a point of the cut itself, not from wherever the
    // plane was anchored, which may be far away.
    let anchor = place[loops[0][0] as usize];
    let flat = |id: u32| {
        let d = place[id as usize] - anchor;
        Vec2::new(d.dot(u), d.dot(v))
    };
    let rings: Vec<Vec<Vec2>> = loops
        .iter()
        .map(|ring| ring.iter().map(|&id| flat(id)).collect())
        .collect();
    let areas: Vec<f32> = rings.iter().map(|ring| signed_area(ring)).collect();
    // Counter-clockwise loops are outlines; each clockwise loop is a hole
    // in the smallest outline that contains it.
    let mut holes_of: Vec<Vec<usize>> = vec![Vec::new(); rings.len()];
    for (h, hole) in rings.iter().enumerate() {
        if areas[h] >= 0.0 {
            continue;
        }
        let owner = (0..rings.len())
            .filter(|&o| areas[o] > 0.0 && crate::scatter::point_in_polygon(hole[0], &rings[o]))
            .min_by(|&a, &b| areas[a].total_cmp(&areas[b]));
        if let Some(owner) = owner {
            holes_of[owner].push(h);
        }
    }
    let first_index = out.indices.len() as u32;
    let total = source.positions.len();
    let face = -n;
    for (o, ring) in rings.iter().enumerate() {
        if areas[o] <= 0.0 {
            continue;
        }
        let holes: Vec<Vec<Vec2>> = holes_of[o].iter().map(|&h| rings[h].clone()).collect();
        let cap = triangulate(ring, &holes);
        // The triangulation lists the outline's points, then each hole's:
        // the same order as the loops they came from.
        let origin: Vec<u32> = loops[o]
            .iter()
            .chain(holes_of[o].iter().flat_map(|&h| loops[h].iter()))
            .copied()
            .collect();
        let base = out.positions.len() as u32;
        for (k, q) in cap.points.iter().enumerate() {
            out.positions.push(arr(place[origin[k] as usize]));
            if source.normals.len() == total {
                out.normals.push(arr(face));
            }
            if source.tangents.len() == total {
                out.tangents.push([u.x, u.y, u.z, 1.0]);
            }
            if source.uv0.len() == total {
                out.uv0.push([q.x, -q.y]);
            }
            if source.uv1.len() == total {
                out.uv1.push([0.0, 0.0]);
            }
            if source.colors.len() == total {
                out.colors.push([1.0; 4]);
            }
            if source.joints.len() == total {
                out.joints.push([0; 4]);
            }
            if source.weights.len() == total {
                out.weights.push([1.0, 0.0, 0.0, 0.0]);
            }
        }
        out.indices.extend(cap.indices.iter().map(|&i| base + i));
    }
    let added = out.indices.len() as u32 - first_index;
    if added == 0 || (out.submeshes.is_empty() && material == 0) {
        return;
    }
    if out.submeshes.is_empty() {
        out.submeshes.push(Submesh {
            first_index: 0,
            index_count: first_index,
            material: 0,
        });
    }
    out.submeshes.push(Submesh {
        first_index,
        index_count: added,
        material,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{is_watertight, signed_volume};
    use crate::primitives;
    use crate::util::{corners, triangle_cross};

    fn closed_and_outward(name: &str, mesh: &MeshData) {
        assert_eq!(mesh.validate(), Ok(()), "{name}");
        assert!(is_watertight(mesh), "{name} is open");
        for t in 0..mesh.triangle_count() {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            let face = triangle_cross(a, b, c);
            let normal = v3(mesh.normals[mesh.indices[t * 3] as usize]);
            assert!(
                face.length() == 0.0 || normal.dot(face) > 0.0,
                "{name}: triangle {t} of {} faces in: {a:?} {b:?} {c:?} normal {normal:?} face {face:?}",
                mesh.triangle_count()
            );
        }
    }

    #[test]
    fn a_capped_cut_leaves_closed_halves_that_add_up() {
        let size = Vec3::new(2.0, 1.0, 3.0);
        let shapes = [
            (
                "box",
                primitives::cuboid_subdivided(size, [3, 2, 4]),
                Vec3::new(0.25, 0.1, -0.3),
                Vec3::new(1.0, 0.4, 0.2),
            ),
            (
                "sphere",
                primitives::uv_sphere(1.0, 24, 12),
                Vec3::new(0.1, 0.2, 0.0),
                Vec3::new(0.3, 1.0, -0.2),
            ),
            // Through the axis: the cut is two separate discs.
            (
                "torus",
                primitives::torus(2.0, 0.5, 32, 16),
                Vec3::ZERO,
                Vec3::new(0.0, 0.05, 1.0),
            ),
            // Across a pipe: the cut is a ring, an outline with a hole.
            (
                "tube",
                primitives::tube(1.0, 0.6, 2.0, 24),
                Vec3::new(0.0, 0.3, 0.0),
                Vec3::new(0.1, 1.0, 0.05),
            ),
        ];
        for (name, mesh, point, normal) in &shapes {
            let whole = signed_volume(mesh);
            let (front, back) = slice(mesh, *point, *normal, Some(0));
            closed_and_outward(&format!("{name} front"), &front);
            closed_and_outward(&format!("{name} back"), &back);
            let (a, b) = (signed_volume(&front), signed_volume(&back));
            assert!(a > 0.0 && b > 0.0, "{name}: {a} and {b}");
            assert!(
                (a + b - whole).abs() < 1e-3 * whole,
                "{name}: {a} + {b} vs {whole}"
            );
            // Nothing of the front part lies behind the plane.
            let n = normal.normalize();
            for p in &front.positions {
                assert!(n.dot(v3(*p) - *point) > -1e-4, "{name}");
            }
        }
    }

    #[test]
    fn an_uncapped_cut_keeps_textures_and_a_cap_gets_its_own_run() {
        let sphere = primitives::uv_sphere(1.0, 24, 12);
        let dome = clip(&sphere, Vec3::ZERO, Vec3::Y, None);
        assert_eq!(dome.validate(), Ok(()));
        assert!(!is_watertight(&dome));
        assert_eq!(dome.submeshes.len(), 0);
        // Half the sphere's rings, cut exactly along the equator row.
        let (low, high) = dome.bounds().unwrap();
        assert!(low[1].abs() < 1e-6 && (high[1] - 1.0).abs() < 1e-6);
        // Cut vertices lie on the cut and carry interpolated coordinates.
        let tilted = clip(
            &sphere,
            Vec3::new(0.0, 0.3, 0.0),
            Vec3::new(0.2, 1.0, 0.1),
            None,
        );
        let n = Vec3::new(0.2, 1.0, 0.1).normalize();
        for (p, uv) in tilted.positions.iter().zip(&tilted.uv0) {
            assert!(n.dot(v3(*p) - Vec3::new(0.0, 0.3, 0.0)) > -1e-5);
            assert!(uv[0] >= 0.0 && uv[0] <= 1.0 && uv[1] >= 0.0 && uv[1] <= 0.5);
        }
        // A cap with its own material becomes a second run.
        let capped = clip(&sphere, Vec3::ZERO, Vec3::Y, Some(5));
        assert_eq!(capped.submeshes.len(), 2);
        assert_eq!(
            (capped.submeshes[0].material, capped.submeshes[1].material),
            (0, 5)
        );
        let run = capped.submeshes[1];
        for &i in &capped.indices[run.first_index as usize..] {
            assert_eq!(capped.normals[i as usize], [0.0, -1.0, 0.0]);
        }
        assert_eq!(capped.validate(), Ok(()));
        // A plane that misses returns the mesh, or nothing.
        assert_eq!(
            clip(&sphere, Vec3::new(0.0, -5.0, 0.0), Vec3::Y, Some(0)).triangle_count(),
            sphere.triangle_count()
        );
        assert_eq!(
            clip(&sphere, Vec3::new(0.0, 5.0, 0.0), Vec3::Y, Some(0)).triangle_count(),
            0
        );
    }
}
