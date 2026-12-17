//! Building convex hulls from point clouds.
//!
//! The builder is exhaustive rather than incremental: every triple of points
//! is tested as a supporting plane with exact integer predicates. That is
//! cubic-times-linear in the point count, which is why the count is capped,
//! and it cannot be fooled by the near-coplanar inputs that trip incremental
//! hulls in limited precision. Hulls are built once, at load time.

use crate::hull::{ConvexHull, HullFace};
use crate::math::{Fnv, Hi, HiMat3, bits, sat};
use crate::{Aabb, RigidError};
use renew_fixed::{Fixed, Vec3};

/// Most distinct points a hull may be built from.
pub const MAX_HULL_POINTS: usize = 128;

/// The furthest a hull point may lie from the origin along any axis, metres (2^12).
/// Within it every exact product the builder forms fits 128 bits.
const MAX_HULL_COORDINATE: Fixed = Fixed::from_int(1 << 12);

type Wide3 = [i128; 3];

fn raw(v: Vec3) -> Wide3 {
    [bits(v.x), bits(v.y), bits(v.z)]
}

fn sub(a: Wide3, b: Wide3) -> Wide3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: Wide3, b: Wide3) -> Wide3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: Wide3, b: Wide3) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The unit vector along an exact (unnormalised) normal.
fn unit(n: Wide3) -> Vec3 {
    let top = n.iter().map(|c| c.unsigned_abs()).max().unwrap_or(0);
    if top == 0 {
        return Vec3::Y;
    }
    // Bring the largest component to about 2^30 so the squares fit in 64 bits.
    let shift = 98 - top.leading_zeros() as i32;
    let scale = |c: i128| if shift >= 0 { c >> shift } else { c << -shift };
    let s = [scale(n[0]), scale(n[1]), scale(n[2])];
    let len = (dot(s, s) as u128).isqrt() as i128;
    if len == 0 {
        return Vec3::Y;
    }
    let comp = |c: i128| Fixed::from_bits(sat((c << 16) / len));
    Vec3::new(comp(s[0]), comp(s[1]), comp(s[2]))
}

/// The corners of the convex polygon spanned by coplanar `points`, counter-clockwise about `normal`.
fn face_loop(points: &[Wide3], ids: &[usize], normal: Wide3) -> Vec<usize> {
    // Start from the point furthest along an in-plane direction; it is certainly a corner.
    let first = points[ids[0]];
    let Some(other) = ids.iter().find(|i| points[**i] != first) else {
        return Vec::new();
    };
    let along = sub(points[*other], first);
    let across = cross(normal, along);
    let mut start = ids[0];
    for &i in ids {
        let (a, b) = (dot(points[i], along), dot(points[start], along));
        if a > b || (a == b && dot(points[i], across) > dot(points[start], across)) {
            start = i;
        }
    }
    let mut ring = vec![start];
    let mut current = start;
    loop {
        // The next corner keeps every other point on its left; among collinear candidates the furthest wins.
        let mut next = usize::MAX;
        for &candidate in ids {
            if candidate == current {
                continue;
            }
            if next == usize::MAX {
                next = candidate;
                continue;
            }
            let edge = sub(points[next], points[current]);
            let to = sub(points[candidate], points[current]);
            let turn = dot(normal, cross(edge, to));
            if turn < 0 || (turn == 0 && dot(to, to) > dot(edge, edge)) {
                next = candidate;
            }
        }
        if next == usize::MAX || next == start || ring.len() > ids.len() {
            break;
        }
        ring.push(next);
        current = next;
    }
    ring
}

impl ConvexHull {
    /// The convex hull of a set of points, with faces, edges and mass properties.
    ///
    /// Interior and duplicate points are dropped; coplanar points are merged into polygon
    /// faces. At most [`MAX_HULL_POINTS`] distinct points are accepted, each within
    /// 4,096 m of the origin along every axis, and the hull may have at most 255 corners.
    ///
    /// # Errors
    ///
    /// [`RigidError::DegenerateHull`] if the points do not span a volume, and
    /// [`RigidError::InvalidShape`] if there are too many of them or one lies out of range.
    /// Both limits are checked point by point, so an oversized input is refused as soon as
    /// it is seen to be oversized.
    pub fn from_points(points: &[Vec3]) -> Result<Self, RigidError> {
        let too_far = |c: Fixed| c.abs() > MAX_HULL_COORDINATE;
        let mut unique: Vec<Vec3> = Vec::new();
        for p in points {
            if too_far(p.x) || too_far(p.y) || too_far(p.z) {
                return Err(RigidError::InvalidShape);
            }
            if !unique.contains(p) {
                if unique.len() == MAX_HULL_POINTS {
                    return Err(RigidError::InvalidShape);
                }
                unique.push(*p);
            }
        }
        if unique.len() < 4 {
            return Err(RigidError::DegenerateHull);
        }
        let exact: Vec<Wide3> = unique.iter().map(|p| raw(*p)).collect();
        let n = exact.len();
        // Every plane through three points that has all the others on one side is a face.
        let mut faces: Vec<(Vec<usize>, Wide3)> = Vec::new();
        for i in 0..n {
            for j in i + 1..n {
                for k in j + 1..n {
                    let normal = cross(sub(exact[j], exact[i]), sub(exact[k], exact[i]));
                    if normal == [0, 0, 0] {
                        continue;
                    }
                    let (mut above, mut below) = (false, false);
                    let mut on_plane = Vec::new();
                    for (m, p) in exact.iter().enumerate() {
                        let side = dot(normal, sub(*p, exact[i]));
                        match side.cmp(&0) {
                            core::cmp::Ordering::Greater => above = true,
                            core::cmp::Ordering::Less => below = true,
                            core::cmp::Ordering::Equal => on_plane.push(m),
                        }
                        if above && below {
                            break;
                        }
                    }
                    if above && below {
                        continue;
                    }
                    if !above && !below {
                        // Every point lies in this plane.
                        return Err(RigidError::DegenerateHull);
                    }
                    // Only the triple made of the plane's three lowest indices records the face.
                    if on_plane[0] != i || on_plane[1] != j {
                        continue;
                    }
                    if faces.iter().any(|(ids, _)| *ids == on_plane) {
                        continue;
                    }
                    let outward = if above {
                        [-normal[0], -normal[1], -normal[2]]
                    } else {
                        normal
                    };
                    faces.push((on_plane, outward));
                }
            }
        }
        if faces.len() < 4 {
            return Err(RigidError::DegenerateHull);
        }
        // Face loops over the original indices, then compact to the corners actually used.
        let mut loops: Vec<(Vec<usize>, Wide3)> = Vec::with_capacity(faces.len());
        let mut used = vec![false; n];
        for (ids, normal) in &faces {
            let ring = face_loop(&exact, ids, *normal);
            if ring.len() < 3 {
                return Err(RigidError::DegenerateHull);
            }
            for &v in &ring {
                used[v] = true;
            }
            loops.push((ring, *normal));
        }
        let mut remap = vec![u16::MAX; n];
        let mut vertices = Vec::new();
        for (i, keep) in used.iter().enumerate() {
            if *keep {
                remap[i] = u16::try_from(vertices.len()).map_err(|_| RigidError::InvalidShape)?;
                vertices.push(unique[i]);
            }
        }
        if vertices.len() < 4 || vertices.len() > 255 {
            return Err(if vertices.len() < 4 {
                RigidError::DegenerateHull
            } else {
                RigidError::InvalidShape
            });
        }

        let mut hull_faces = Vec::with_capacity(loops.len());
        let mut face_vertices: Vec<u16> = Vec::new();
        let mut edges: Vec<[u16; 2]> = Vec::new();
        let mut hash = Fnv::new();
        for v in &vertices {
            hash.vec3(*v);
        }
        for (ring, normal) in &loops {
            let unit_normal = unit(*normal);
            let first = u32::try_from(face_vertices.len()).unwrap_or(u32::MAX);
            for (slot, &v) in ring.iter().enumerate() {
                let (a, b) = (remap[v], remap[ring[(slot + 1) % ring.len()]]);
                face_vertices.push(a);
                edges.push([a.min(b), a.max(b)]);
                hash.u32(u32::from(a));
            }
            hash.u32(u32::MAX);
            hull_faces.push(HullFace {
                normal: unit_normal,
                offset: unit_normal.dot(unique[ring[0]]),
                first,
                count: u32::try_from(ring.len()).unwrap_or(0),
            });
        }
        edges.sort_unstable();
        edges.dedup();

        // Volume, centroid and second moments from tetrahedra fanned out of a reference point.
        let reference = exact[loops[0].0[0]];
        // The sums below multiply five offsets together. Offsets are held to 24 bits for
        // that: a hull more than 256 m across drops its lowest bits here (`scale` of them),
        // far below what the results keep, and the results are scaled back afterwards.
        let mut span = 0u128;
        for (ring, _) in &loops {
            for &v in ring {
                for c in sub(exact[v], reference) {
                    span = span.max(c.unsigned_abs());
                }
            }
        }
        let scale = (128 - span.leading_zeros()).saturating_sub(24);
        let offset_of = |v: usize| {
            let d = sub(exact[v], reference);
            [d[0] >> scale, d[1] >> scale, d[2] >> scale]
        };
        let mut det_sum = 0i128; // six times the volume, Q32 (before `scale`)
        let mut centroid_sum = [0i128; 3]; // Q48
        let mut second = [[0i128; 3]; 3]; // Q64, times 120
        for (ring, _) in &loops {
            let a = offset_of(ring[0]);
            for w in 1..ring.len() - 1 {
                let b = offset_of(ring[w]);
                let c = offset_of(ring[w + 1]);
                let det = dot(a, cross(b, c)) >> 16;
                det_sum += det;
                let total = [a[0] + b[0] + c[0], a[1] + b[1] + c[1], a[2] + b[2] + c[2]];
                for x in 0..3 {
                    centroid_sum[x] += det * total[x];
                    for y in 0..3 {
                        let diagonal = a[x] * a[y] + b[x] * b[y] + c[x] * c[y];
                        second[x][y] += det * (diagonal + total[x] * total[y]);
                    }
                }
            }
        }
        if det_sum <= 0 {
            return Err(RigidError::DegenerateHull);
        }
        // Centroid relative to the reference point, Q16 (before `scale`).
        let offset = [
            centroid_sum[0] / (4 * det_sum),
            centroid_sum[1] / (4 * det_sum),
            centroid_sum[2] / (4 * det_sum),
        ];
        let center = Vec3::new(
            Fixed::from_bits(sat(reference[0] + (offset[0] << scale))),
            Fixed::from_bits(sat(reference[1] + (offset[1] << scale))),
            Fixed::from_bits(sat(reference[2] + (offset[2] << scale))),
        );
        // Second moments per unit volume about the reference point (Q32), shifted to the centroid.
        let mut moments = [[0i128; 3]; 3];
        for x in 0..3 {
            for y in 0..3 {
                moments[x][y] =
                    (second[x][y] / (20 * det_sum) - offset[x] * offset[y]) << (2 * scale);
            }
        }
        let trace = moments[0][0] + moments[1][1] + moments[2][2];
        let mut unit_inertia = HiMat3::ZERO;
        for x in 0..3 {
            for y in 0..3 {
                unit_inertia.m[x][y] = sat(if x == y {
                    trace - moments[x][y]
                } else {
                    -moments[x][y]
                });
            }
        }

        let mut aabb = Aabb::point(vertices[0]);
        let mut bounding_radius = Fixed::ZERO;
        for v in &vertices {
            aabb.min = aabb.min.component_min(*v);
            aabb.max = aabb.max.component_max(*v);
            bounding_radius = bounding_radius.max(crate::math::length(*v));
        }
        let mut inner_radius = Fixed::MAX;
        for face in &hull_faces {
            inner_radius = inner_radius.min(face.offset - face.normal.dot(center));
        }
        Ok(Self {
            vertices,
            faces: hull_faces,
            face_vertices,
            edges,
            aabb,
            bounding_radius,
            inner_radius: inner_radius.max(Fixed::ZERO),
            volume: Hi(sat((det_sum / 6) << (3 * scale))),
            center,
            unit_inertia,
            digest: hash.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cube_with_extra_points_becomes_six_quads() {
        let mut points = Vec::new();
        for x in [-1, 1] {
            for y in [-1, 1] {
                for z in [-1, 1] {
                    points.push(Vec3::from_ints(x, y, z));
                }
            }
        }
        // Interior, face-centre and edge-midpoint points must all vanish.
        points.push(Vec3::ZERO);
        points.push(Vec3::from_ints(1, 0, 0));
        points.push(Vec3::from_ints(1, 1, 0));
        let hull = ConvexHull::from_points(&points).unwrap();
        assert_eq!(hull.vertices.len(), 8);
        assert_eq!(hull.faces.len(), 6);
        assert!(hull.faces.iter().all(|f| f.count == 4));
        assert_eq!(hull.edges.len(), 12);
        assert_eq!(hull.volume.to_fixed(), Fixed::from_int(8));
        assert_eq!(hull.center, Vec3::ZERO);
        // A 2 m cube: I / m = (2^2 + 2^2) / 12 = 2/3 on every axis.
        let i = Hi(hull.unit_inertia.m[1][1]).to_fixed();
        assert!((i - Fixed::from_ratio(2, 3)).abs() < Fixed::from_ratio(1, 1000));
        assert_eq!(hull.inner_radius, Fixed::ONE);
        // Loops are counter-clockwise about their outward normals.
        for face in &hull.faces {
            let ring = hull.face_loop(face);
            let (a, b, c) = (
                hull.vertices[ring[0] as usize],
                hull.vertices[ring[1] as usize],
                hull.vertices[ring[2] as usize],
            );
            assert!((b - a).cross(c - b).dot(face.normal) > Fixed::ZERO);
        }
        let flat = [
            Vec3::ZERO,
            Vec3::X,
            Vec3::Z,
            Vec3::from_ints(1, 0, 1),
            Vec3::from_ints(2, 0, 3),
        ];
        assert_eq!(
            ConvexHull::from_points(&flat).unwrap_err(),
            RigidError::DegenerateHull
        );
    }

    #[test]
    fn repeated_points_count_once() {
        let corners = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z];
        let mut repeated = corners.to_vec();
        repeated.extend_from_slice(&corners);
        let hull = ConvexHull::from_points(&repeated).unwrap();
        assert_eq!(
            hull.vertices.len(),
            4,
            "a tetrahedron, whatever the repeats"
        );
        assert_eq!(hull.faces.len(), 4);
        // Three distinct points, however often repeated, span no volume.
        let three = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::X, Vec3::ZERO];
        assert_eq!(
            ConvexHull::from_points(&three).unwrap_err(),
            RigidError::DegenerateHull
        );
    }
}
