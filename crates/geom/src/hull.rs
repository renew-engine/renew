//! Three-dimensional convex hulls by the quickhull method.

use std::collections::HashMap;

use renew_math::Vec3;
use renew_mesh::MeshData;

/// The convex hull of a point set as a closed triangle mesh.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConvexHull {
    /// The input points that are corners of the hull.
    pub positions: Vec<[f32; 3]>,
    /// Three indices into `positions` per triangle, counter-clockwise
    /// seen from outside.
    pub indices: Vec<u32>,
}

impl ConvexHull {
    /// The hull as a faceted mesh: one flat normal per triangle.
    #[must_use]
    pub fn to_mesh(&self) -> MeshData {
        let mut mesh = MeshData {
            positions: self.positions.clone(),
            indices: self.indices.clone(),
            ..MeshData::default()
        };
        crate::ops::compute_flat_normals(&mut mesh);
        mesh
    }

    /// The volume the hull encloses.
    #[must_use]
    pub fn volume(&self) -> f32 {
        let mesh = MeshData {
            positions: self.positions.clone(),
            indices: self.indices.clone(),
            ..MeshData::default()
        };
        crate::ops::signed_volume(&mesh)
    }
}

type P = [f64; 3];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: P, b: P) -> P {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

struct Face {
    v: [u32; 3],
    normal: P,
    offset: f64,
    /// The face across the edge `v[i] -> v[(i + 1) % 3]`.
    across: [u32; 3],
    /// Points not yet in the hull that see this face from outside.
    outside: Vec<u32>,
    alive: bool,
}

impl Face {
    fn new(points: &[P], v: [u32; 3]) -> Self {
        let (a, b, c) = (
            points[v[0] as usize],
            points[v[1] as usize],
            points[v[2] as usize],
        );
        let n = cross(sub(b, a), sub(c, a));
        let length = dot(n, n).sqrt();
        let normal = if length > 0.0 {
            [n[0] / length, n[1] / length, n[2] / length]
        } else {
            [0.0; 3]
        };
        Self {
            v,
            normal,
            offset: dot(normal, a),
            across: [u32::MAX; 3],
            outside: Vec::new(),
            alive: true,
        }
    }

    fn height(&self, p: P) -> f64 {
        dot(self.normal, p) - self.offset
    }
}

/// The convex hull of `points`, or `None` when they do not span a volume
/// (fewer than four, or all in one plane, to within a millionth of their
/// extent). Points with a coordinate that is NaN, infinite or beyond
/// 1e15 are ignored. Points that lie on a face or along an edge of the
/// hull are not among its vertices.
#[must_use]
pub fn convex_hull(points: &[Vec3]) -> Option<ConvexHull> {
    corners_only(build(points, usize::MAX)?, usize::MAX)
}

/// A convex hull of at most `max_vertices` corners (at least four), for
/// colliders with a vertex budget.
///
/// The hull is grown one corner at a time, always taking the point that
/// lies farthest outside it, and stops when the budget is spent. The
/// result is the exact hull when the budget allows, and otherwise a
/// convex shape inside it that keeps the most prominent corners — some
/// input points are then left outside.
#[must_use]
pub fn convex_hull_limited(points: &[Vec3], max_vertices: usize) -> Option<ConvexHull> {
    let budget = max_vertices.max(4);
    corners_only(build(points, budget)?, budget)
}

/// Rebuilds a hull from just the points that are corners of it.
///
/// Growing a hull point by point takes in points that later turn out to
/// lie in the middle of a face or along an edge. They change nothing
/// about the shape but cost a collider a vertex each, so they are
/// dropped: a vertex is a corner only if the faces around it face in
/// three independent directions.
fn corners_only(hull: ConvexHull, max_vertices: usize) -> Option<ConvexHull> {
    let point = |i: u32| hull.positions[i as usize].map(f64::from);
    let mut around: Vec<Vec<P>> = vec![Vec::new(); hull.positions.len()];
    for tri in hull.indices.as_chunks::<3>().0 {
        let (a, b, c) = (point(tri[0]), point(tri[1]), point(tri[2]));
        let n = cross(sub(b, a), sub(c, a));
        let length = dot(n, n).sqrt();
        if length > 0.0 {
            let unit = [n[0] / length, n[1] / length, n[2] / length];
            for &v in tri {
                around[v as usize].push(unit);
            }
        }
    }
    // Directions closer than this are one direction.
    let same = 1.0e-5;
    let corner = |normals: &Vec<P>| -> bool {
        let Some(&first) = normals.first() else {
            return false;
        };
        // The direction least like the first, then one out of the plane
        // of those two.
        let mut axis = [0.0; 3];
        let mut spread = 0.0;
        for &n in normals {
            let c = cross(first, n);
            let size = dot(c, c).sqrt();
            if size > spread {
                spread = size;
                axis = [c[0] / size, c[1] / size, c[2] / size];
            }
        }
        spread > same && normals.iter().any(|&n| dot(n, axis).abs() > same)
    };
    let kept: Vec<Vec3> = hull
        .positions
        .iter()
        .zip(&around)
        .filter(|(_, normals)| corner(normals))
        .map(|(p, _)| Vec3::new(p[0], p[1], p[2]))
        .collect();
    if kept.len() == hull.positions.len() {
        return Some(hull);
    }
    // Fewer than four corners can only be rounding at work on a sliver:
    // keep the hull as it was built.
    build(&kept, max_vertices).or(Some(hull))
}

fn build(points: &[Vec3], max_vertices: usize) -> Option<ConvexHull> {
    let source: Vec<u32> = (0..points.len() as u32)
        .filter(|&i| {
            let p = points[i as usize];
            crate::util::usable(p)
        })
        .collect();
    let pts: Vec<P> = source
        .iter()
        .map(|&i| {
            let p = points[i as usize];
            [f64::from(p.x), f64::from(p.y), f64::from(p.z)]
        })
        .collect();
    let n = pts.len();
    if n < 4 {
        return None;
    }
    // Extent, for a tolerance that scales with the input.
    let mut low = pts[0];
    let mut high = pts[0];
    for p in &pts {
        for k in 0..3 {
            low[k] = low[k].min(p[k]);
            high[k] = high[k].max(p[k]);
        }
    }
    let extent = sub(high, low);
    let scale = extent[0].max(extent[1]).max(extent[2]);
    if scale <= 0.0 {
        return None;
    }
    let eps = scale * 1e-9;
    let flat = scale * 1e-6;

    // A starting tetrahedron: the two points farthest apart along the
    // longest axis, the point farthest from their line, and the point
    // farthest from the plane of those three.
    let long = (0..3).max_by(|&a, &b| extent[a].total_cmp(&extent[b]))?;
    let i0 = (0..n).min_by(|&a, &b| pts[a][long].total_cmp(&pts[b][long]))?;
    let i1 = (0..n).max_by(|&a, &b| pts[a][long].total_cmp(&pts[b][long]))?;
    let line = sub(pts[i1], pts[i0]);
    let off_line = |i: usize| {
        let c = cross(line, sub(pts[i], pts[i0]));
        dot(c, c)
    };
    let i2 = (0..n).max_by(|&a, &b| off_line(a).total_cmp(&off_line(b)))?;
    if off_line(i2).sqrt() <= flat * dot(line, line).sqrt() {
        return None;
    }
    let plane = cross(line, sub(pts[i2], pts[i0]));
    let plane_length = dot(plane, plane).sqrt();
    let off_plane = |i: usize| dot(plane, sub(pts[i], pts[i0])) / plane_length;
    let i3 = (0..n).max_by(|&a, &b| off_plane(a).abs().total_cmp(&off_plane(b).abs()))?;
    if off_plane(i3).abs() <= flat {
        return None;
    }
    let (a, b, c, d) = (i0 as u32, i1 as u32, i2 as u32, i3 as u32);
    // Wind the base so the fourth point is behind it.
    let (b, c) = if off_plane(i3) > 0.0 { (c, b) } else { (b, c) };
    let mut faces = vec![
        Face::new(&pts, [a, b, c]),
        Face::new(&pts, [a, d, b]),
        Face::new(&pts, [b, d, c]),
        Face::new(&pts, [c, d, a]),
    ];
    // Neighbours of the tetrahedron, found by matching reversed edges.
    link(&mut faces, &[0, 1, 2, 3]);

    for i in 0..n as u32 {
        if [a, b, c, d].contains(&i) {
            continue;
        }
        for face in &mut faces {
            if face.height(pts[i as usize]) > eps {
                face.outside.push(i);
                break;
            }
        }
    }

    let mut work: Vec<u32> = (0..4).collect();
    let mut visible: Vec<u32> = Vec::new();
    let mut horizon: Vec<(u32, u32, u32)> = Vec::new();
    let mut orphans: Vec<u32> = Vec::new();
    let mut seen: Vec<bool> = Vec::new();
    let limited = max_vertices != usize::MAX;
    let mut corners = 4;
    loop {
        let f = if limited {
            if corners >= max_vertices {
                break;
            }
            // With a budget, the next corner is the point farthest
            // outside the whole hull, not just outside the next face.
            let mut choice = None;
            let mut farthest = 0.0;
            for (k, face) in faces.iter().enumerate() {
                if !face.alive {
                    continue;
                }
                for &p in &face.outside {
                    let h = face.height(pts[p as usize]);
                    if h > farthest {
                        farthest = h;
                        choice = Some(k as u32);
                    }
                }
            }
            match choice {
                Some(f) => f,
                None => break,
            }
        } else {
            match work.pop() {
                Some(f) => f,
                None => break,
            }
        };
        if !faces[f as usize].alive || faces[f as usize].outside.is_empty() {
            continue;
        }
        corners += 1;
        // The point farthest above this face joins the hull.
        let face = &faces[f as usize];
        let mut eye = face.outside[0];
        let mut best = f64::MIN;
        for &p in &face.outside {
            let h = face.height(pts[p as usize]);
            if h > best {
                best = h;
                eye = p;
            }
        }
        let eye_point = pts[eye as usize];
        // Flood out from the face over everything the point can see; the
        // edges where the flood stops are the horizon.
        visible.clear();
        horizon.clear();
        seen.clear();
        seen.resize(faces.len(), false);
        seen[f as usize] = true;
        let mut frontier = vec![f];
        while let Some(current) = frontier.pop() {
            visible.push(current);
            for k in 0..3 {
                let neighbour = faces[current as usize].across[k];
                let (from, to) = (
                    faces[current as usize].v[k],
                    faces[current as usize].v[(k + 1) % 3],
                );
                if neighbour == u32::MAX || seen[neighbour as usize] {
                    continue;
                }
                if faces[neighbour as usize].height(eye_point) > eps {
                    seen[neighbour as usize] = true;
                    frontier.push(neighbour);
                } else {
                    horizon.push((from, to, neighbour));
                }
            }
        }
        // A fan of new faces from the horizon to the point.
        orphans.clear();
        for &v in &visible {
            faces[v as usize].alive = false;
            orphans.append(&mut faces[v as usize].outside);
        }
        let first_new = faces.len() as u32;
        let mut starts: HashMap<u32, u32> = HashMap::with_capacity(horizon.len());
        for (k, &(from, to, behind)) in horizon.iter().enumerate() {
            let at = first_new + k as u32;
            let mut face = Face::new(&pts, [from, to, eye]);
            if face.normal == [0.0; 3] {
                // A sliver: borrow the plane of the face it folds onto.
                face.normal = faces[behind as usize].normal;
                face.offset = dot(face.normal, eye_point);
            }
            face.across[0] = behind;
            // The edge of `behind` that runs `to -> from` now borders
            // the new face.
            let other = &mut faces[behind as usize];
            for j in 0..3 {
                if other.v[j] == to && other.v[(j + 1) % 3] == from {
                    other.across[j] = at;
                }
            }
            starts.insert(from, at);
            faces.push(face);
        }
        for (k, edge) in horizon.iter().enumerate() {
            let at = first_new as usize + k;
            // Edge `to -> eye` borders the fan face that starts at `to`,
            // whose own edge `eye -> to` is its third.
            if let Some(&next) = starts.get(&edge.1) {
                faces[at].across[1] = next;
                faces[next as usize].across[2] = at as u32;
            }
        }
        for &p in &orphans {
            if p == eye {
                continue;
            }
            for k in 0..horizon.len() {
                let at = first_new as usize + k;
                if faces[at].height(pts[p as usize]) > eps {
                    faces[at].outside.push(p);
                    break;
                }
            }
        }
        for k in 0..horizon.len() {
            work.push(first_new + k as u32);
        }
    }

    // Gather the surviving faces and the points they use.
    let mut remap: HashMap<u32, u32> = HashMap::new();
    let mut hull = ConvexHull::default();
    for face in faces.iter().filter(|face| face.alive) {
        for &v in &face.v {
            let next = hull.positions.len() as u32;
            let at = *remap.entry(v).or_insert_with(|| {
                let p = points[source[v as usize] as usize];
                hull.positions.push([p.x, p.y, p.z]);
                next
            });
            hull.indices.push(at);
        }
    }
    Some(hull)
}

/// Fills in the neighbour links among `which` faces by matching each
/// edge with its reverse.
fn link(faces: &mut [Face], which: &[u32]) {
    let mut edges: HashMap<(u32, u32), u32> = HashMap::new();
    for &f in which {
        for k in 0..3 {
            let v = faces[f as usize].v;
            edges.insert((v[k], v[(k + 1) % 3]), f);
        }
    }
    for &f in which {
        for k in 0..3 {
            let v = faces[f as usize].v;
            if let Some(&other) = edges.get(&(v[(k + 1) % 3], v[k])) {
                faces[f as usize].across[k] = other;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{is_watertight, signed_volume};
    use crate::util::SplitMix;

    #[test]
    fn the_hull_of_a_cube_full_of_points_is_the_cube() {
        let mut rng = SplitMix(3);
        let mut points: Vec<Vec3> = (0..500)
            .map(|_| Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5) * 1.9)
            .collect();
        for corner in 0..8 {
            let s = |bit: u32| if corner & bit == 0 { -1.0 } else { 1.0 };
            points.push(Vec3::new(s(1), s(2), s(4)));
        }
        let hull = convex_hull(&points).unwrap();
        assert_eq!(hull.positions.len(), 8);
        assert_eq!(hull.indices.len(), 36);
        assert!((hull.volume() - 8.0).abs() < 1e-4);
        let mesh = hull.to_mesh();
        assert!(is_watertight(&mesh));
        assert!(signed_volume(&mesh) > 0.0);
    }

    #[test]
    fn every_point_is_inside_the_hull_of_a_random_cloud() {
        let mut rng = SplitMix(9);
        let points: Vec<Vec3> = (0..400)
            .map(|_| {
                // Points in a ball, so many lie on the hull.
                let p = Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5);
                p * (1.0 / p.length().max(0.2)) * (0.6 + 0.4 * rng.unit())
            })
            .collect();
        let hull = convex_hull(&points).unwrap();
        let mesh = hull.to_mesh();
        assert!(is_watertight(&mesh));
        for tri in hull.indices.as_chunks::<3>().0 {
            let p = |i: u32| {
                let q = hull.positions[i as usize];
                Vec3::new(q[0], q[1], q[2])
            };
            let (a, b, c) = (p(tri[0]), p(tri[1]), p(tri[2]));
            let normal = (b - a).cross(c - a).normalize();
            for &q in &points {
                assert!(normal.dot(q - a) < 1e-4, "a point lies outside a face");
            }
        }
        assert!(convex_hull(&[Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::new(1.0, 1.0, 0.0)]).is_none());

        // A budget keeps the hull closed and convex, inside the full one,
        // and spends the budget on the corners that matter most.
        let full = hull.volume();
        let mut previous = 0.0;
        for budget in [4, 8, 16, 32] {
            let small = convex_hull_limited(&points, budget).unwrap();
            assert_eq!(small.positions.len(), budget);
            assert!(is_watertight(&small.to_mesh()));
            let volume = small.volume();
            assert!(
                volume > previous && volume < full,
                "budget {budget}: {volume} of {full}"
            );
            previous = volume;
        }
        assert!(previous > 0.6 * full, "32 corners keep most of the volume");
        let all = convex_hull_limited(&points, 10_000).unwrap();
        assert_eq!(all.positions.len(), hull.positions.len());
    }
}
