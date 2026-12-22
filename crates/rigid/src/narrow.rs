//! Narrowphase: contact manifolds between two placed shapes.
//!
//! Convex pairs find a contact normal first — by the separating-axis test
//! when both cores are polytopes, by GJK on the cores otherwise — and then
//! build up to four points by clipping one shape's supporting face against
//! the other's. Meshes and height fields are walked triangle by triangle
//! through their acceleration structure; planes are solved in closed form.

use crate::Aabb;
use crate::contact::{ContactPoint, Manifold};
use crate::gjk::{self, CYLINDER_LEVELS, Core, Proxy};
use crate::math::{bits, div, length, normalize, tangents};
use crate::mesh::Triangle;
use crate::shape::Shape;
use renew_fixed::{Fixed, Transform3, Vec3};

/// The largest speculative margin honoured, metres; larger requests are clamped.
const MAX_MARGIN: Fixed = Fixed::from_int(1 << 12);

/// Two bounded shapes whose origins are further apart than this along an axis cannot touch.
const MAX_REACH: Fixed = Fixed::from_int(1 << 16);

/// How far a contact normal may lean toward the back of a one-sided triangle and still count.
const BACK_TOLERANCE: Fixed = Fixed::from_ratio(1, 64);

/// A normal this well aligned with a face normal is taken to be that face normal.
const FACE_ALIGNED: Fixed = Fixed::from_ratio(9995, 10_000);

/// Working memory for the narrowphase.
#[derive(Clone, Debug, Default)]
pub(crate) struct NarrowScratch {
    buf_a: Vec<Vec3>,
    buf_b: Vec<Vec3>,
    clip: ClipScratch,
    per_triangle: Vec<Manifold>,
    sides: Vec<TriangleSide>,
    /// Every contact point each triangle found (the corners of its patch, before the
    /// patch was cut to four), and each triangle's index and range in it.
    tri_points: Vec<ContactPoint>,
    tri_ranges: Vec<(u32, u32, u32)>,
    merged: Vec<ContactPoint>,
}

impl NarrowScratch {
    /// The two vertex buffers, for callers that place proxies themselves.
    pub(crate) fn buffers(&mut self) -> (&mut Vec<Vec3>, &mut Vec<Vec3>) {
        (&mut self.buf_a, &mut self.buf_b)
    }
}

/// The plane of a triangle that produced a manifold, and which side of it the shape's centre is on.
#[derive(Clone, Copy, Debug)]
struct TriangleSide {
    normal: Vec3,
    corner: Vec3,
    /// The shape's centre is on or behind the plane: it is held only because it still reaches through.
    behind: bool,
}

#[derive(Clone, Debug, Default)]
struct ClipScratch {
    face_a: Vec<Vec3>,
    face_b: Vec<Vec3>,
    poly: Vec<(Vec3, u32)>,
    next: Vec<(Vec3, u32)>,
    candidates: Vec<ContactPoint>,
}

fn dot128(a: Vec3, b: Vec3) -> i128 {
    bits(a.x) * bits(b.x) + bits(a.y) * bits(b.y) + bits(a.z) * bits(b.z)
}

/// How far, in the contact plane, a candidate may lie off the hull of the others and still
/// count as on its edge (metres): half a millimetre.
const HULL_TOLERANCE: Fixed = Fixed::from_bits(33);

/// Reduces `candidates` to the corners of their convex hull in the contact plane (across
/// `normal`), dropping every point inside it or on one of its edges (to within
/// [`HULL_TOLERANCE`]); of points over the same spot the deepest is kept.
///
/// A body lying across a seam of a flat mesh gets points where its face crosses the seam,
/// on the straight edge between two corners. They carry no load the corners do not, and
/// the selection below, which starts from the deepest point, would trade a corner for one
/// of them whenever the body rocked by a hair: the patch would lose a corner and the body
/// would tip toward it. Points on a planar patch are deepest at a corner of the hull, so
/// no depth is lost. Gift wrapping in place: no memory beyond `candidates`.
fn keep_hull(candidates: &mut Vec<ContactPoint>, normal: Vec3) {
    let n = candidates.len();
    if n <= 4 {
        return;
    }
    let (t1, t2) = tangents(normal);
    let base = candidates[0].point;
    let flat = |c: &ContactPoint| -> (i128, i128) {
        let d = c.point - base;
        (bits(d.dot(t1)), bits(d.dot(t2)))
    };
    let tol = bits(HULL_TOLERANCE);
    let l1 = |p: (i128, i128), q: (i128, i128)| (p.0 - q.0).abs() + (p.1 - q.1).abs();
    // Start from the point farthest from the centroid: the farthest point of a set from any
    // point is a corner of its hull, never one in the middle of an edge (the lowest point in
    // some order can be: one a hair below a nearly level edge).
    let (mut cx, mut cy) = (0i128, 0i128);
    for c in candidates.iter() {
        let p = flat(c);
        cx += p.0;
        cy += p.1;
    }
    let count = n as i128;
    let (cx, cy) = (cx / count, cy / count);
    let reach = |c: &ContactPoint| {
        let p = flat(c);
        let (dx, dy) = (p.0 - cx, p.1 - cy);
        dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
    };
    let mut start = 0;
    for i in 1..n {
        if reach(&candidates[i]) > reach(&candidates[start]) {
            start = i;
        }
    }
    // Of the points over the start, the deepest stands for them.
    let origin = flat(&candidates[start]);
    for i in 0..n {
        if l1(flat(&candidates[i]), origin) <= tol
            && candidates[i].separation < candidates[start].separation
        {
            start = i;
        }
    }
    candidates.swap(0, start);
    let first = flat(&candidates[0]);
    let mut kept = 1;
    let mut current = first;
    for _ in 0..n {
        // The next corner: the point every other one lies to the left of (counter-clockwise
        // walk); of points in line with the edge, the farthest, then the deepest.
        let mut next: Option<usize> = None;
        for j in 0..n {
            let q = flat(&candidates[j]);
            // Points over the start stand for it; only the start itself closes the walk.
            if l1(q, current) <= tol || (j != 0 && l1(q, first) <= tol) {
                continue;
            }
            let Some(b) = next else {
                next = Some(j);
                continue;
            };
            let pb = flat(&candidates[b]);
            let (ex, ey) = (pb.0 - current.0, pb.1 - current.1);
            let cross = ex
                .saturating_mul(q.1 - current.1)
                .saturating_sub(ey.saturating_mul(q.0 - current.0));
            let reach = tol.saturating_mul(l1(pb, current));
            if cross < -reach {
                next = Some(j);
            } else if cross <= reach {
                let (far_q, far_b) = (l1(q, current), l1(pb, current));
                if far_q > far_b + tol
                    || (far_q + tol >= far_b && candidates[j].separation < candidates[b].separation)
                {
                    next = Some(j);
                }
            }
        }
        let Some(b) = next else {
            break;
        };
        if b < kept {
            // Back at a corner already taken: the walk has closed.
            break;
        }
        candidates.swap(kept, b);
        current = flat(&candidates[kept]);
        kept += 1;
    }
    candidates.truncate(kept);
}

/// Keeps at most four of `candidates`: the corners of their hull in the contact plane (see
/// [`keep_hull`]), and of more than four of those the deepest, then the ones that spread the
/// patch widest. Spread is measured in the contact plane (across `normal`), so a point that
/// is merely higher or lower than another adds nothing; between two points over the same
/// spot the deeper one is kept.
fn reduce_points(candidates: &mut Vec<ContactPoint>, normal: Vec3, manifold: &mut Manifold) {
    keep_hull(candidates, normal);
    if candidates.len() <= 4 {
        for c in candidates {
            manifold.push(*c);
        }
        return;
    }
    let (t1, t2) = tangents(normal);
    let base = candidates[0].point;
    let flat = |c: &ContactPoint| -> (i128, i128) {
        let d = c.point - base;
        (bits(d.dot(t1)), bits(d.dot(t2)))
    };
    let dist = |p: (i128, i128), q: (i128, i128)| -> i128 {
        let (x, y) = (p.0 - q.0, p.1 - q.1);
        x.saturating_mul(x).saturating_add(y.saturating_mul(y))
    };
    let deeper = |i: usize, j: usize| candidates[i].separation < candidates[j].separation;
    let mut chosen = [0usize; 4];
    for i in 1..candidates.len() {
        if deeper(i, chosen[0]) {
            chosen[0] = i;
        }
    }
    let p0 = flat(&candidates[chosen[0]]);
    let mut best = -1i128;
    for (i, c) in candidates.iter().enumerate() {
        let d = dist(flat(c), p0);
        if d > best || (d == best && deeper(i, chosen[1])) {
            best = d;
            chosen[1] = i;
        }
    }
    let p1 = flat(&candidates[chosen[1]]);
    let edge = (p1.0 - p0.0, p1.1 - p0.1);
    best = -1;
    chosen[2] = chosen[0];
    for (i, c) in candidates.iter().enumerate() {
        let q = flat(c);
        let area = edge
            .0
            .saturating_mul(q.1 - p0.1)
            .saturating_sub(edge.1.saturating_mul(q.0 - p0.0))
            .saturating_abs();
        if area > best || (area == best && deeper(i, chosen[2])) {
            best = area;
            chosen[2] = i;
        }
    }
    let p2 = flat(&candidates[chosen[2]]);
    best = -1;
    chosen[3] = chosen[0];
    for (i, c) in candidates.iter().enumerate() {
        if i == chosen[0] || i == chosen[1] || i == chosen[2] {
            continue;
        }
        let q = flat(c);
        let d = dist(q, p0).min(dist(q, p1)).min(dist(q, p2));
        if d > best || (d == best && deeper(i, chosen[3])) {
            best = d;
            chosen[3] = i;
        }
    }
    chosen.sort_unstable();
    let mut last = usize::MAX;
    for i in chosen {
        if i != last {
            manifold.push(candidates[i]);
            last = i;
        }
    }
}

fn point(point: Vec3, separation: Fixed, feature: u32) -> ContactPoint {
    ContactPoint {
        point,
        separation,
        normal_impulse: Fixed::ZERO,
        feature,
        local_a: Vec3::ZERO,
    }
}

// ---- planes ----

/// Contacts between the half-space below `plane`'s local XZ plane and a convex shape.
/// The manifold normal points from the plane toward the shape.
///
/// Only the feature of the shape that faces the plane is offered (a face, an edge, a
/// rim or a point), so a shape thinner than `margin` is carried by its underside and
/// never by the corners of its far side.
fn plane_vs_convex(
    plane: &Transform3,
    shape: &Shape,
    pose: &Transform3,
    margin: Fixed,
    s: &mut NarrowScratch,
) -> Option<Manifold> {
    let n = plane.rotation.rotate(Vec3::Y);
    let origin = plane.translation;
    let mut manifold = Manifold {
        normal: n,
        ..Manifold::default()
    };
    let NarrowScratch { buf_a, clip, .. } = s;
    let ClipScratch {
        face_a, candidates, ..
    } = clip;
    candidates.clear();
    // `surface` is a point of the shape's surface; the contact sits halfway to the plane.
    let mut add = |surface: Vec3, feature: u32| {
        let d = (surface - origin).dot(n);
        if d <= margin {
            candidates.push(point(surface - n * (d * Fixed::HALF), d, feature));
        }
    };
    if let Shape::Cylinder {
        half_height,
        radius,
    } = shape
    {
        let axis = pose.rotation.rotate(Vec3::Y);
        let along = n.dot(axis);
        // The direction across the axis that reaches furthest into the plane.
        let radial = -(n - axis * along);
        let (u, v) = match normalize(radial) {
            Some((u, len)) if len > Fixed::from_ratio(1, 100) => (u, axis.cross(u)),
            _ => tangents(axis),
        };
        if along.abs() >= Fixed::from_ratio(7, 10) {
            // Standing: the rim of the cap that faces the plane, lowest point first.
            let (cap, base) = if along > Fixed::ZERO {
                (-*half_height, 0)
            } else {
                (*half_height, 4)
            };
            let c = pose.translation + axis * cap;
            for (k, dir) in [u, v, -u, -v].into_iter().enumerate() {
                add(c + dir * *radius, base + k as u32);
            }
        } else {
            // Lying: the lowest point of each rim.
            for (k, cap) in [-*half_height, *half_height].into_iter().enumerate() {
                add(pose.translation + axis * cap + u * *radius, 4 * k as u32);
            }
        }
    } else {
        let proxy = Proxy::new(shape, pose, buf_a)?;
        let (id, _) = supporting_feature(&proxy, -n, face_a);
        for (i, core) in face_a.iter().enumerate() {
            add(*core - n * proxy.radius, feature_vertex(&proxy, id, i));
        }
    }
    reduce_points(candidates, n, &mut manifold);
    (manifold.count > 0).then_some(manifold)
}

// ---- polytope features ----

const BOX_FACES: [[usize; 4]; 6] = [
    [0, 4, 6, 2], // -X
    [1, 3, 7, 5], // +X
    [0, 1, 5, 4], // -Y
    [2, 6, 7, 3], // +Y
    [0, 2, 3, 1], // -Z
    [4, 5, 7, 6], // +Z
];

fn axis_component(v: Vec3, i: usize) -> Fixed {
    match i {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// The index of the core vertex that slot `slot` of supporting feature `id` came from,
/// so a contact keeps its identity when the feature that carries it changes.
fn feature_vertex(p: &Proxy<'_>, id: u32, slot: usize) -> u32 {
    match p.core {
        Core::Box => BOX_FACES
            .get(id as usize)
            .and_then(|f| f.get(slot))
            .map_or(slot as u32, |v| *v as u32),
        Core::Hull => p
            .hull
            .and_then(|h| h.faces.get(id as usize).map(|f| h.face_loop(f)))
            .and_then(|l| l.get(slot))
            .map_or(slot as u32, |v| u32::from(*v)),
        _ => slot as u32,
    }
}

fn face_count(p: &Proxy<'_>) -> usize {
    match p.core {
        Core::Box => 3,
        Core::Triangle => 1,
        Core::Hull => p.hull.map_or(0, |h| h.faces.len()),
        // The cap and the side that look toward the other shape.
        Core::Cylinder => 2,
        _ => 0,
    }
}

/// Outward normal and plane offset of face `i`. For a box only the face of each
/// axis that looks toward `toward` is offered; for a cylinder, the cap and the
/// tangent plane of the side that do.
fn face_plane(p: &Proxy<'_>, i: usize, toward: Vec3) -> (Vec3, Fixed) {
    match p.core {
        Core::Cylinder => {
            let axis = p.axes.cols[1];
            let rel = toward - p.center;
            let along = rel.dot(axis);
            if i == 0 {
                let n = if along >= Fixed::ZERO { axis } else { -axis };
                (n, p.center.dot(n) + p.half.y)
            } else {
                let n = normalize(rel - axis * along).map_or(p.axes.cols[0], |(u, _)| u);
                (n, p.center.dot(n) + p.half.x)
            }
        }
        Core::Box => {
            let axis = p.axes.cols[i];
            let n = if (toward - p.center).dot(axis) >= Fixed::ZERO {
                axis
            } else {
                -axis
            };
            (n, p.center.dot(n) + axis_component(p.half, i))
        }
        Core::Triangle => (p.tri_normal, p.verts[0].dot(p.tri_normal)),
        _ => match p.hull {
            Some(h) => {
                let face = &h.faces[i];
                let n = p.axes * face.normal;
                let v = p.verts[h.face_loop(face)[0] as usize];
                (n, v.dot(n))
            }
            None => (Vec3::Y, Fixed::ZERO),
        },
    }
}

fn edge_count(p: &Proxy<'_>) -> usize {
    match p.core {
        Core::Segment => 1,
        Core::Box | Core::Triangle => 3,
        Core::Hull => p.hull.map_or(0, |h| h.edges.len()),
        _ => 0,
    }
}

/// The two ends of edge `i`. For a box, the edge along axis `i` that reaches furthest along `toward`.
fn edge_ends(p: &Proxy<'_>, i: usize, toward: Vec3) -> (Vec3, Vec3) {
    match p.core {
        Core::Segment => (p.verts[0], p.verts[1]),
        Core::Box => {
            let mut corner = 0usize;
            for k in 0..3 {
                if toward.dot(p.axes.cols[k]) > Fixed::ZERO {
                    corner |= 1 << k;
                }
            }
            (p.verts[corner & !(1 << i)], p.verts[corner | (1 << i)])
        }
        Core::Triangle => (p.verts[i], p.verts[(i + 1) % 3]),
        _ => match p.hull {
            Some(h) => (
                p.verts[h.edges[i][0] as usize],
                p.verts[h.edges[i][1] as usize],
            ),
            None => (p.center, p.center),
        },
    }
}

/// The core's supporting feature along `dir`: a face loop (counter-clockwise about its
/// outward normal), a segment, or a point. Returns the feature id and, for a face, its normal.
fn supporting_feature(p: &Proxy<'_>, dir: Vec3, out: &mut Vec<Vec3>) -> (u32, Option<Vec3>) {
    out.clear();
    match p.core {
        Core::Point => {
            out.push(p.center);
            (0, None)
        }
        Core::Segment => {
            out.push(p.verts[0]);
            out.push(p.verts[1]);
            (0, None)
        }
        Core::Box => {
            let mut best = 0usize;
            let mut best_dot = Fixed::MIN;
            for i in 0..3 {
                let d = dir.dot(p.axes.cols[i]);
                if d.abs() > best_dot {
                    best_dot = d.abs();
                    best = i * 2 + usize::from(d > Fixed::ZERO);
                }
            }
            for &v in &BOX_FACES[best] {
                out.push(p.verts[v]);
            }
            let axis = p.axes.cols[best / 2];
            (best as u32, Some(if best % 2 == 1 { axis } else { -axis }))
        }
        Core::Triangle => {
            if dir.dot(p.tri_normal) >= Fixed::ZERO {
                out.extend_from_slice(p.verts);
                (0, Some(p.tri_normal))
            } else {
                out.extend([p.verts[0], p.verts[2], p.verts[1]]);
                (1, Some(-p.tri_normal))
            }
        }
        Core::Hull => {
            let Some(h) = p.hull else {
                return (0, None);
            };
            let local = p.axes.transpose_mul_vec(dir);
            let mut best = 0usize;
            let mut best_dot = Fixed::MIN;
            for (i, face) in h.faces.iter().enumerate() {
                let d = face.normal.dot(local);
                if d > best_dot {
                    best_dot = d;
                    best = i;
                }
            }
            let Some(face) = h.faces.get(best) else {
                return (0, None);
            };
            for &v in h.face_loop(face) {
                out.push(p.verts[v as usize]);
            }
            (best as u32, Some(p.axes * face.normal))
        }
        Core::Cylinder => {
            let axis = p.axes.cols[1];
            let along = dir.dot(axis);
            if along.abs() >= Fixed::from_ratio(7, 10) {
                // A cap, as an octagon on the rim of the cylinder itself, with a corner where
                // the rim reaches furthest along `dir`. The points are handed out as core
                // points: stepped back by the rounding radius against `dir`, so that the
                // surface the caller rebuilds from them is the true cap however it is tilted.
                let up = along > Fixed::ZERO;
                let outward = if up { axis } else { -axis };
                let lean = normalize(dir).map_or(Vec3::ZERO, |(unit, _)| unit);
                let centre = p.center + outward * (p.half.y + p.radius) - lean * p.radius;
                let u = match normalize(dir - axis * along) {
                    Some((radial, len)) if len > Fixed::from_ratio(1, 100) => radial,
                    _ if up => p.axes.cols[2],
                    _ => p.axes.cols[0],
                };
                let v = outward.cross(u);
                let r = p.half.x + p.radius;
                let d = r * Fixed::from_ratio(46_341, 65_536);
                for (cu, cv) in [
                    (r, Fixed::ZERO),
                    (d, d),
                    (Fixed::ZERO, r),
                    (-d, d),
                    (-r, Fixed::ZERO),
                    (-d, -d),
                    (Fixed::ZERO, -r),
                    (d, -d),
                ] {
                    out.push(centre + u * cu + v * cv);
                }
                (u32::from(up), Some(outward))
            } else {
                let radial = dir - axis * along;
                let side = normalize(radial).map_or(Vec3::ZERO, |(u, _)| u * p.half.x);
                out.push(p.center + side - axis * p.half.y);
                out.push(p.center + side + axis * p.half.y);
                (2, None)
            }
        }
    }
}

// ---- separating axes ----

/// What a penetration or distance query found.
#[derive(Clone, Copy, Debug)]
struct Axis {
    /// Unit direction from A toward B.
    normal: Vec3,
    /// Gap between the cores along `normal`; negative when they overlap.
    separation: Fixed,
    /// A point of A's core on the contact.
    on_a: Vec3,
    /// A point of B's core on the contact.
    on_b: Vec3,
    /// Which shape's face should be the clipping reference: 0 either, 1 A, 2 B, 3 none (edge-edge: single point).
    reference: u8,
}

/// The largest magnitude among the raw components of `vs`, as a bit width.
fn width_of(vs: &[Vec3]) -> u32 {
    let mut top = 0u64;
    for v in vs {
        for x in [v.x, v.y, v.z] {
            top = top.max(x.to_bits().unsigned_abs());
        }
    }
    64 - top.leading_zeros()
}

/// `v` with its raw components shifted right by `s` bits.
fn shifted(v: Vec3, s: u32) -> Vec3 {
    Vec3::new(
        Fixed::from_bits(v.x.to_bits() >> s),
        Fixed::from_bits(v.y.to_bits() >> s),
        Fixed::from_bits(v.z.to_bits() >> s),
    )
}

/// Closest points between segments `p1q1` and `p2q2`.
fn closest_on_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let (d1, d2) = (q1 - p1, q2 - p2);
    // The parameters do not depend on scale: bring the vectors into 29 bits so that
    // products of their dot products fit, whatever the size of the shapes.
    let cut = width_of(&[d1, d2, p1 - p2]).saturating_sub(29);
    let (e1, e2, r) = (shifted(d1, cut), shifted(d2, cut), shifted(p1 - p2, cut));
    let (a, e, f) = (dot128(e1, e1), dot128(e2, e2), dot128(e2, r));
    let frac = |num: i128, den: i128| -> Fixed {
        if den <= 0 || num <= 0 {
            Fixed::ZERO
        } else if num >= den {
            Fixed::ONE
        } else {
            let top = 128 - num.unsigned_abs().max(den.unsigned_abs()).leading_zeros();
            let shift = top.saturating_sub(100);
            let d = den >> shift;
            if d == 0 {
                Fixed::ZERO
            } else {
                Fixed::from_bits((((num >> shift) << 16) / d) as i64)
            }
        }
    };
    if a == 0 && e == 0 {
        return (p1, p2);
    }
    let (s, t);
    if a == 0 {
        s = Fixed::ZERO;
        t = frac(f, e);
    } else {
        let c = dot128(e1, r);
        if e == 0 {
            t = Fixed::ZERO;
            s = frac(-c, a);
        } else {
            let b = dot128(e1, e2);
            let denom = a * e - b * b;
            let mut s0 = if denom > 0 {
                frac(b * f - c * e, denom)
            } else {
                Fixed::ZERO
            };
            let tn = bits(s0) * b + (f << 16);
            let t0;
            if tn <= 0 {
                t0 = Fixed::ZERO;
                s0 = frac(-c, a);
            } else if tn >= e << 16 {
                t0 = Fixed::ONE;
                s0 = frac(b - c, a);
            } else {
                t0 = frac(tn >> 16, e);
            }
            s = s0;
            t = t0;
        }
    }
    (p1 + d1 * s, p2 + d2 * t)
}

/// The direction across two edges, as a vector whose largest component is near `2^14`
/// (so it can be compared and normalised without loss whatever the edges' lengths).
/// `None` when the edges are parallel to within about a degree, or either has no length:
/// the test is on the angle between them, not on their size.
fn edge_axis(da: Vec3, db: Vec3) -> Option<Vec3> {
    let fit = |d: Vec3| -> [i128; 3] {
        let cut = width_of(&[d]).saturating_sub(30);
        [bits(d.x) >> cut, bits(d.y) >> cut, bits(d.z) >> cut]
    };
    let (a, b) = (fit(da), fit(db));
    let c = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let sq = |v: &[i128; 3]| v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    let (la, lb) = (sq(&a), sq(&b));
    // sin² of the angle between the edges, against 1 / 4096. An edge of no length has a
    // zero cross product and fails this test too.
    if sq(&c) <= (la * lb) >> 12 {
        return None;
    }
    let top = c[0]
        .unsigned_abs()
        .max(c[1].unsigned_abs())
        .max(c[2].unsigned_abs());
    let width = 128 - top.leading_zeros();
    let scale = |x: i128| -> Fixed {
        Fixed::from_bits(if width > 30 {
            (x >> (width - 30)) as i64
        } else {
            (x << (30 - width)) as i64
        })
    };
    Some(Vec3::new(scale(c[0]), scale(c[1]), scale(c[2])))
}

/// The axis of least overlap between two cores, or `None` if they are further apart than
/// `limit` along some axis.
///
/// Exact for polytopes. A cylinder core offers its cap and side planes only, which is
/// enough to push a deeply sunk cylinder out the right way.
///
/// `front` is the front normal of a one-sided triangle `b`: an axis that would push `a`
/// out through the back of it cannot be the contact, though it can still prove that the
/// two are apart.
fn separating_axis(
    a: &Proxy<'_>,
    b: &Proxy<'_>,
    limit: Fixed,
    front: Option<Vec3>,
) -> Option<Axis> {
    let back = |n: Vec3| front.is_some_and(|f| n.dot(f) > BACK_TOLERANCE);
    // Set when the two are apart along an axis that only pushes backward.
    let mut blocked = false;
    let mut best: Option<Axis> = None;
    let mut best_sep = Fixed::MIN;
    for i in 0..face_count(a) {
        let (n, offset) = face_plane(a, i, b.center);
        let deepest = b.support(-n);
        let sep = deepest.dot(n) - offset;
        if sep > limit {
            return None;
        }
        if back(n) {
            blocked |= sep > Fixed::ZERO;
            continue;
        }
        if sep > best_sep {
            best_sep = sep;
            best = Some(Axis {
                normal: n,
                separation: sep,
                on_a: deepest - n * sep,
                on_b: deepest,
                reference: 1,
            });
        }
    }
    // A face of B must beat A's best by a hair, an edge pair by more: near-ties would
    // otherwise flip the normal between steps. A triangle's face is the exception: it wins
    // a near-tie, so a body resting on a mesh is held along the surface's own normal, the
    // same on every triangle of a flat floor, rather than along its own tilting face.
    let face_bias = Fixed::from_ratio(1, 2000);
    let edge_bias = Fixed::from_ratio(1, 500);
    let mut threshold = match (&best, b.core) {
        (None, _) => Fixed::MIN,
        (Some(_), Core::Triangle) => best_sep - face_bias,
        (Some(_), _) => best_sep + face_bias,
    };
    for i in 0..face_count(b) {
        let (n, offset) = face_plane(b, i, a.center);
        let deepest = a.support(-n);
        let sep = deepest.dot(n) - offset;
        if sep > limit {
            return None;
        }
        // No face of B can push backward: only a triangle has a front, and its one face
        // plane is that front, which pushes A out of it.
        if sep > threshold {
            threshold = sep;
            best_sep = sep;
            best = Some(Axis {
                normal: -n,
                separation: sep,
                on_a: deepest,
                on_b: deepest - n * sep,
                reference: 2,
            });
        }
    }
    let centre = b.center - a.center;
    let mut edge_threshold = if best.is_some() {
        best_sep + edge_bias
    } else {
        Fixed::MIN
    };
    for i in 0..edge_count(a) {
        let (a0, a1) = edge_ends(a, i, Vec3::ZERO);
        let da = a1 - a0;
        for j in 0..edge_count(b) {
            let (b0, b1) = edge_ends(b, j, Vec3::ZERO);
            let Some(mut cross) = edge_axis(da, b1 - b0) else {
                continue;
            };
            if cross.dot(centre) < Fixed::ZERO {
                cross = -cross;
            }
            let pa = a.support(cross);
            let pb = b.support(-cross);
            // The separation times the axis length; compare squares so that the axis is only
            // normalised when it actually wins.
            let len_sq = dot128(cross, cross);
            let scaled = dot128(pb - pa, cross);
            let beyond = |bound: Fixed| -> bool {
                if bound == Fixed::MIN {
                    return true;
                }
                let lhs = scaled.checked_mul(scaled).unwrap_or(i128::MAX);
                let rhs = (bits(bound) * bits(bound))
                    .checked_mul(len_sq)
                    .unwrap_or(i128::MAX);
                match (scaled >= 0, bound >= Fixed::ZERO) {
                    (true, false) => true,
                    (false, true) => false,
                    (true, true) => lhs > rhs,
                    (false, false) => lhs < rhs,
                }
            };
            let apart = scaled > 0;
            if apart && limit >= Fixed::ZERO && beyond(limit) {
                return None;
            }
            // An axis that cannot win is skipped, unless it is the kind that can veto.
            let vetoes = apart && front.is_some();
            if !vetoes && !beyond(edge_threshold) {
                continue;
            }
            let Some((n, _)) = normalize(cross) else {
                continue;
            };
            let sep = (pb - pa).dot(n);
            if sep > limit {
                return None;
            }
            if back(n) {
                blocked |= sep > Fixed::ZERO;
                continue;
            }
            if sep > edge_threshold {
                edge_threshold = sep;
                let (ea0, ea1) = edge_ends(a, i, n);
                let (eb0, eb1) = edge_ends(b, j, -n);
                // For hulls the listed edge may not be the one that supports the axis; check before trusting it.
                let supports = |p: Vec3, q: Vec3, s: Vec3| {
                    (p - s).dot(n).abs() + (q - s).dot(n).abs() <= Fixed::from_ratio(1, 500)
                };
                let (on_a, on_b) = if supports(ea0, ea1, pa) && supports(eb0, eb1, pb) {
                    closest_on_segments(ea0, ea1, eb0, eb1)
                } else {
                    (pa, pb)
                };
                best = Some(Axis {
                    normal: n,
                    separation: sep,
                    on_a,
                    on_b,
                    reference: 3,
                });
            }
        }
    }
    if blocked && best.is_none_or(|found| found.separation <= Fixed::ZERO) {
        // Apart, and only from behind: nothing to hold.
        return None;
    }
    best
}

// ---- closed forms ----

/// The segment a faceless core is: a ball's centre twice, or a capsule's axis.
fn core_segment(p: &Proxy<'_>) -> Option<(Vec3, Vec3)> {
    match p.core {
        Core::Point => Some((p.center, p.center)),
        Core::Segment => match p.verts {
            [v0, v1, ..] => Some((*v0, *v1)),
            _ => None,
        },
        _ => None,
    }
}

/// How two cores that are points or segments meet. When they touch or cross (a ball
/// centred on a capsule's axis, two capsules along one line) there is no direction in
/// the geometry, and a fixed one is used: across both axes, else across the one axis
/// there is, else up; turned to point from A's centre toward B's.
fn segment_pair_axis(a: &Proxy<'_>, b: &Proxy<'_>) -> Option<Axis> {
    let (p1, q1) = core_segment(a)?;
    let (p2, q2) = core_segment(b)?;
    let (on_a, on_b) = closest_on_segments(p1, q1, p2, q2);
    if let Some((normal, separation)) = normalize(on_b - on_a) {
        if separation > Fixed::from_bits(2) {
            return Some(Axis {
                normal,
                separation,
                on_a,
                on_b,
                reference: 0,
            });
        }
    }
    let u1 = normalize(q1 - p1).map(|(u, _)| u);
    let u2 = normalize(q2 - p2).map(|(u, _)| u);
    let across = match (u1, u2) {
        (Some(u), Some(w)) => match normalize(u.cross(w)) {
            Some((c, len)) if len > Fixed::from_ratio(1, 64) => c,
            _ => tangents(u).0,
        },
        (Some(u), None) | (None, Some(u)) => tangents(u).0,
        (None, None) => Vec3::Y,
    };
    let normal = if across.dot(b.center - a.center) < Fixed::ZERO {
        -across
    } else {
        across
    };
    Some(Axis {
        normal,
        separation: Fixed::ZERO,
        on_a,
        on_b,
        reference: 0,
    })
}

/// How a point core meets a box core, exactly: the nearest point of the box when the
/// point is outside, the nearest face (lowest axis on a tie) when it is inside.
fn point_box_axis(centre: Vec3, bx: &Proxy<'_>, point_is_a: bool) -> Axis {
    let rel = centre - bx.center;
    let cols = bx.axes.cols;
    let q = [rel.dot(cols[0]), rel.dot(cols[1]), rel.dot(cols[2])];
    let h = [bx.half.x, bx.half.y, bx.half.z];
    // The offset from the nearest point of the box to the centre, in the box's frame.
    let mut out = Vec3::ZERO;
    for i in 0..3 {
        let excess = if q[i] > h[i] {
            q[i] - h[i]
        } else if q[i] < -h[i] {
            q[i] + h[i]
        } else {
            Fixed::ZERO
        };
        out += cols[i] * excess;
    }
    // `toward` points from the box to the ball; `gap` is negative when the centre is inside.
    let (toward, gap) = if let Some((unit, len)) = normalize(out) {
        (unit, len)
    } else {
        let mut face = 0;
        let mut depth = Fixed::MAX;
        for i in 0..3 {
            let d = h[i] - q[i].abs();
            if d < depth {
                depth = d;
                face = i;
            }
        }
        let unit = if q[face] >= Fixed::ZERO {
            cols[face]
        } else {
            -cols[face]
        };
        (unit, -depth)
    };
    let on_box = centre - toward * gap;
    if point_is_a {
        Axis {
            normal: -toward,
            separation: gap,
            on_a: centre,
            on_b: on_box,
            reference: 0,
        }
    } else {
        Axis {
            normal: toward,
            separation: gap,
            on_a: on_box,
            on_b: centre,
            reference: 0,
        }
    }
}

/// The pairs that need no search.
fn closed_form(a: &Proxy<'_>, b: &Proxy<'_>) -> Option<Axis> {
    match (a.core, b.core) {
        (Core::Point | Core::Segment, Core::Point | Core::Segment) => segment_pair_axis(a, b),
        (Core::Point, Core::Box) => Some(point_box_axis(a.center, b, true)),
        (Core::Box, Core::Point) => Some(point_box_axis(b.center, a, false)),
        _ => None,
    }
}

// ---- manifold construction ----

/// Clips the polygon, segment or point in `poly` against the half-space
/// `(p - origin) · outward <= 0`, tagging new vertices with the clipping edge.
fn clip_against(
    poly: &mut Vec<(Vec3, u32)>,
    next: &mut Vec<(Vec3, u32)>,
    origin: Vec3,
    outward: Vec3,
    edge: u32,
) {
    next.clear();
    let n = poly.len();
    let cut = |p: (Vec3, u32), q: (Vec3, u32), dp: Fixed, dq: Fixed, inside_tag: u32| {
        let t = div(dp, dp - dq);
        (
            p.0 + (q.0 - p.0) * t,
            0x100 | ((edge & 0xF) << 4) | (inside_tag & 0xF),
        )
    };
    // A single point falls to the polygon arm, which keeps it when it is inside.
    match n {
        0 => {}
        2 => {
            let (p, q) = (poly[0], poly[1]);
            let dp = (p.0 - origin).dot(outward);
            let dq = (q.0 - origin).dot(outward);
            match (dp <= Fixed::ZERO, dq <= Fixed::ZERO) {
                (true, true) => next.extend([p, q]),
                (true, false) => next.extend([p, cut(p, q, dp, dq, p.1)]),
                (false, true) => next.extend([cut(p, q, dp, dq, q.1), q]),
                (false, false) => {}
            }
        }
        _ => {
            for i in 0..n {
                let (p, q) = (poly[i], poly[(i + 1) % n]);
                let dp = (p.0 - origin).dot(outward);
                let dq = (q.0 - origin).dot(outward);
                let (p_in, q_in) = (dp <= Fixed::ZERO, dq <= Fixed::ZERO);
                if p_in {
                    next.push(p);
                }
                if p_in != q_in {
                    next.push(cut(p, q, dp, dq, if p_in { p.1 } else { q.1 }));
                }
            }
        }
    }
    core::mem::swap(poly, next);
}

/// Builds the manifold for a convex pair once the contact normal is known.
fn build_manifold(
    a: &Proxy<'_>,
    b: &Proxy<'_>,
    axis: &Axis,
    margin: Fixed,
    s: &mut ClipScratch,
) -> Option<Manifold> {
    let ClipScratch {
        face_a,
        face_b,
        poly,
        next,
        candidates,
    } = s;
    // Left holding every point of a clipped patch (see `convex_vs_triangles`), empty otherwise.
    candidates.clear();
    let mut found = *axis;
    let (id_a, normal_a) = supporting_feature(a, found.normal, face_a);
    let (id_b, normal_b) = supporting_feature(b, -found.normal, face_b);
    if found.reference == 0 {
        // A searched normal is only as good as the two nearby points it joins. Where a
        // flat face carries the contact, that face's own normal is the exact answer.
        let exact = match (normal_b, normal_a) {
            (Some(m), _) if -m.dot(found.normal) >= FACE_ALIGNED => Some((-m, false)),
            (_, Some(m)) if m.dot(found.normal) >= FACE_ALIGNED => Some((m, true)),
            _ => None,
        };
        if let Some((m, face_of_a)) = exact {
            let (pa, pb) = (a.support(m), b.support(-m));
            let separation = (pb - pa).dot(m);
            found = Axis {
                normal: m,
                separation,
                on_a: if face_of_a { pb - m * separation } else { pa },
                on_b: if face_of_a { pb } else { pa + m * separation },
                reference: 0,
            };
        }
    }
    let n = found.normal;
    let total_r = a.radius + b.radius;
    let mut manifold = Manifold {
        normal: n,
        ..Manifold::default()
    };
    let single = |manifold: &mut Manifold| {
        let separation = found.separation - total_r;
        if separation <= margin {
            let pa = found.on_a + n * a.radius;
            let pb = found.on_b - n * b.radius;
            manifold.push(point((pa + pb) * Fixed::HALF, separation, 0xFFFF));
        }
    };
    if a.core == Core::Point || b.core == Core::Point || found.reference == 3 {
        single(&mut manifold);
        return (manifold.count > 0).then_some(manifold);
    }
    let a_is_face = normal_a.is_some() && face_a.len() >= 3;
    let b_is_face = normal_b.is_some() && face_b.len() >= 3;
    if !a_is_face && !b_is_face {
        // Two segments (capsule sides, cylinder sides): two points when they run alongside each other.
        if face_a.len() == 2 && face_b.len() == 2 {
            let (a0, a1, b0, b1) = (face_a[0], face_a[1], face_b[0], face_b[1]);
            let da = a1 - a0;
            let len_sq = dot128(da, da);
            let cross = da.cross(b1 - b0);
            // Within about three degrees of parallel.
            let parallel = len_sq > 0
                && dot128(cross, cross).saturating_mul(400)
                    <= len_sq.saturating_mul(dot128(b1 - b0, b1 - b0)) >> 32;
            if parallel {
                let param = |p: Vec3| -> Fixed {
                    let num = dot128(p - a0, da);
                    Fixed::from_bits(crate::math::sat((num << 16) / len_sq))
                };
                let (t0, t1) = (param(b0), param(b1));
                let lo = t0.min(t1).max(Fixed::ZERO);
                let hi = t0.max(t1).min(Fixed::ONE);
                if lo < hi {
                    for (k, t) in [lo, hi].iter().enumerate() {
                        let pa = a0 + da * *t;
                        // The matching point on B's segment.
                        let tb = div(*t - t0, t1 - t0).max(Fixed::ZERO).min(Fixed::ONE);
                        let pb = b0 + (b1 - b0) * tb;
                        let separation = (pb - pa).dot(n) - total_r;
                        if separation <= margin {
                            let sa = pa + n * a.radius;
                            let sb = pb - n * b.radius;
                            manifold.push(point(
                                (sa + sb) * Fixed::HALF,
                                separation,
                                0x200 + k as u32,
                            ));
                        }
                    }
                    if manifold.count > 0 {
                        return Some(manifold);
                    }
                }
            }
        }
        single(&mut manifold);
        return (manifold.count > 0).then_some(manifold);
    }
    // Pick the reference face: the one the axis came from, else the one most square to the normal.
    let align_a = normal_a.map_or(Fixed::MIN, |m| m.dot(n));
    let align_b = normal_b.map_or(Fixed::MIN, |m| -m.dot(n));
    let ref_is_a = match found.reference {
        1 if a_is_face => true,
        2 if b_is_face => false,
        _ => a_is_face && (!b_is_face || align_a >= align_b),
    };
    let (reference, incident, ref_normal) = if ref_is_a {
        (&*face_a, &*face_b, normal_a.unwrap_or(n))
    } else {
        (&*face_b, &*face_a, normal_b.unwrap_or(-n))
    };
    poly.clear();
    for (i, v) in incident.iter().enumerate() {
        poly.push((*v, i as u32));
    }
    let count = reference.len();
    for i in 0..count {
        let (r0, r1) = (reference[i], reference[(i + 1) % count]);
        let outward = (r1 - r0).cross(ref_normal);
        clip_against(poly, next, r0, outward, i as u32);
    }
    // Distance of each surviving incident point from the reference plane, measured along the contact normal.
    let facing = if ref_is_a {
        n.dot(ref_normal)
    } else {
        -n.dot(ref_normal)
    };
    let facing = facing.max(Fixed::from_ratio(1, 10));
    candidates.clear();
    for &(p, tag) in poly.iter() {
        let gap = div((p - reference[0]).dot(ref_normal), facing);
        let separation = gap - total_r;
        if separation > margin {
            continue;
        }
        let feature = (id_a << 20) ^ (id_b << 10) ^ tag;
        // `p` lies on the incident core; step back along the normal to the reference core.
        let (on_a, on_b) = if ref_is_a {
            (p - n * gap, p)
        } else {
            (p, p + n * gap)
        };
        let sa = on_a + n * a.radius;
        let sb = on_b - n * b.radius;
        candidates.push(point((sa + sb) * Fixed::HALF, separation, feature));
    }
    if candidates.is_empty() {
        single(&mut manifold);
    } else {
        reduce_points(candidates, n, &mut manifold);
    }
    (manifold.count > 0).then_some(manifold)
}

/// For a contact against triangle `tri` with normal `n` (toward the triangle), whether the
/// triangle feature being hit may be hit from that direction. Faces always may; edges and
/// corners only if the mesh marked them as boundaries or convex creases.
fn triangle_feature_active(tri: &Proxy<'_>, n: Vec3) -> bool {
    let toward = -n;
    let d = [
        tri.verts[0].dot(toward),
        tri.verts[1].dot(toward),
        tri.verts[2].dot(toward),
    ];
    let top = d[0].max(d[1]).max(d[2]);
    let span = length(tri.verts[1] - tri.verts[0]).max(length(tri.verts[2] - tri.verts[0]));
    let tol = span * Fixed::from_ratio(1, 100) + Fixed::from_ratio(1, 1000);
    let near = [top - d[0] <= tol, top - d[1] <= tol, top - d[2] <= tol];
    let edge_active = |e: usize| tri.tri_edges & (1 << e) != 0;
    // Bits 3 to 5 mark a corner that lies on a border although neither of its edges in this
    // triangle does (a height-field corner on the field's edge, reached through the cell's
    // diagonal): a contact on that corner is a real one too.
    let corner_active = |v: usize| tri.tri_edges & (1 << (3 + v)) != 0;
    match (near[0], near[1], near[2]) {
        (true, true, true) => true,
        (true, true, false) => edge_active(0),
        (false, true, true) => edge_active(1),
        (true, false, true) => edge_active(2),
        (true, false, false) => edge_active(0) || edge_active(2) || corner_active(0),
        (false, true, false) => edge_active(0) || edge_active(1) || corner_active(1),
        _ => edge_active(1) || edge_active(2) || corner_active(2),
    }
}

/// How two convex proxies meet, before the manifold is built. `Err(())` asks the caller to
/// retry with a coarser rounding level (a cylinder core is overlapping); with `deep` set
/// the answer always comes from the separating-axis test and is never `Err`.
///
/// A triangle is one-sided, and which side a shape is on is read from the contact itself:
/// a shape wholly behind the triangle's plane passes; one that still reaches through to
/// the front is pushed out the front, however far its centre has sunk, if the pair was in
/// contact (`held`) the step before — otherwise it came through the back and passes; and a
/// contact whose only way out leads backward is dropped.
fn contact_axis(
    a: &Proxy<'_>,
    b: &Proxy<'_>,
    margin: Fixed,
    deep: bool,
    held: bool,
) -> Result<Option<Axis>, ()> {
    let total_r = a.radius + b.radius;
    let limit = margin + total_r;
    let sharp = |p: &Proxy<'_>| matches!(p.core, Core::Box | Core::Triangle | Core::Hull);
    let front = match (b.core, b.verts.first()) {
        (Core::Triangle, Some(corner)) => Some((b.tri_normal, *corner)),
        _ => None,
    };
    let mut lowest = a.center;
    if let Some((n, corner)) = front {
        let top = (a.support(n) - corner).dot(n) + a.radius;
        if top <= Fixed::ZERO {
            return Ok(None);
        }
        // A shape whose centre is behind the triangle and that was not against this surface
        // the step before came up through the back (a one-way platform): it passes. Only a
        // shape the surface held last step (one that sank in while resting, or arrived from
        // the front) is pushed back out however deep it is.
        if !held && (a.center - corner).dot(n) < Fixed::ZERO {
            return Ok(None);
        }
        // Cheap rejection of triangles the shape merely hovers over.
        lowest = a.support(-n);
        if (lowest - corner).dot(n) - a.radius > margin {
            return Ok(None);
        }
    }
    let front_normal = front.map(|(n, _)| n);
    let mut axis = if deep || (sharp(a) && sharp(b)) {
        separating_axis(a, b, limit, front_normal)
    } else if let Some(found) = closed_form(a, b) {
        (found.separation <= limit).then_some(found)
    } else {
        match gjk::closest(a, b) {
            Some(c) => (c.distance <= limit).then_some(Axis {
                normal: c.normal,
                separation: c.distance,
                on_a: c.on_a,
                on_b: c.on_b,
                reference: 0,
            }),
            None if a.is_polytope() && b.is_polytope() => {
                separating_axis(a, b, limit, front_normal)
            }
            None => return Err(()),
        }
    };
    if let (Some((n, corner)), Some(found)) = (front, &mut axis) {
        let facing = found.normal.dot(n);
        let backward = facing > BACK_TOLERANCE;
        // Reached from straight behind, the shape has sunk under this very triangle. Reached
        // from behind at a slant, it is under a neighbour or beyond the border.
        if backward && facing < FACE_ALIGNED {
            return Ok(None);
        }
        // An interior edge: the neighbouring triangle continues the surface, so use the face.
        if backward || (facing > -FACE_ALIGNED && !triangle_feature_active(b, found.normal)) {
            // Unless the shape's centre is behind this triangle's plane: then its extension
            // says nothing about where the surface is, and the neighbour carries the shape.
            if !backward && (a.center - corner).dot(n) < Fixed::ZERO {
                return Ok(None);
            }
            // No further than `limit` above the plane: the same test on the same point
            // already rejected the triangle above.
            let height = (lowest - corner).dot(n);
            *found = Axis {
                normal: -n,
                separation: height,
                on_a: lowest,
                on_b: lowest - n * height,
                reference: 2,
            };
        }
    }
    Ok(axis)
}

/// The manifold between two convex proxies in a common frame, normal from A to B.
fn convex_pair(
    a: &Proxy<'_>,
    b: &Proxy<'_>,
    margin: Fixed,
    deep: bool,
    held: bool,
    s: &mut ClipScratch,
) -> Result<Option<Manifold>, ()> {
    match contact_axis(a, b, margin, deep, held)? {
        Some(axis) => Ok(build_manifold(a, b, &axis, margin, s)),
        None => Ok(None),
    }
}

/// Contacts between two convex shapes at poses in a common frame.
fn convex_shapes(
    a: &Shape,
    pa: &Transform3,
    b: &Shape,
    pb: &Transform3,
    margin: Fixed,
    s: &mut NarrowScratch,
) -> Option<Manifold> {
    if let (Shape::Sphere { radius: ra }, Shape::Sphere { radius: rb }) = (a, b) {
        let delta = pb.translation - pa.translation;
        let (n, dist) = normalize(delta).unwrap_or((Vec3::Y, Fixed::ZERO));
        let separation = dist - *ra - *rb;
        if separation > margin {
            return None;
        }
        let mut manifold = Manifold {
            normal: n,
            ..Manifold::default()
        };
        manifold.push(point(
            pa.translation + n * (*ra + separation * Fixed::HALF),
            separation,
            0,
        ));
        return Some(manifold);
    }
    let NarrowScratch {
        buf_a, buf_b, clip, ..
    } = s;
    // A cylinder is tried as itself first; if its core is inside the other shape, with its
    // rim rounded more and more, and at the last with the separating-axis test alone.
    let mut last = None;
    let mut level = 0;
    loop {
        let proxy_a = Proxy::with_level(a, pa, buf_a, level)?;
        let proxy_b = Proxy::with_level(b, pb, buf_b, level)?;
        let radii = (proxy_a.radius, proxy_b.radius);
        let coarsest = level + 1 >= CYLINDER_LEVELS || last == Some(radii);
        if coarsest {
            return convex_pair(&proxy_a, &proxy_b, margin, true, true, clip)
                .ok()
                .flatten();
        }
        if let Ok(found) = convex_pair(&proxy_a, &proxy_b, margin, false, true, clip) {
            return found;
        }
        last = Some(radii);
        level += 1;
    }
}

/// Contacts between a convex shape and the triangles of a mesh or height field.
/// Manifold normals point from the convex shape toward the triangles.
///
/// Triangles whose contacts share a normal are merged into one manifold of at most four
/// points, so a body lying across many coplanar triangles is solved like a body on one face.
fn convex_vs_triangles(
    convex: &Shape,
    convex_pose: &Transform3,
    soup: &Shape,
    soup_pose: &Transform3,
    margin: Fixed,
    held: bool,
    s: &mut NarrowScratch,
    out: &mut Vec<Manifold>,
) {
    // Work in the triangle shape's orientation so the triangles are used as stored, but
    // centred on the convex shape so the numbers stay small wherever the mesh is.
    let relative = soup_pose.inverse() * *convex_pose;
    let bounds = convex.aabb(&relative).expanded(margin);
    let shift = relative.translation;
    let local = Transform3::new(Vec3::ZERO, relative.rotation);
    let NarrowScratch {
        buf_a,
        buf_b,
        clip,
        per_triangle,
        sides,
        tri_points,
        tri_ranges,
        merged,
    } = s;
    let Some(proxy) = Proxy::new(convex, &local, buf_a) else {
        return;
    };
    per_triangle.clear();
    sides.clear();
    tri_points.clear();
    tri_ranges.clear();
    let mut visit = |tri: &Triangle| {
        let near = Triangle {
            v: [tri.v[0] - shift, tri.v[1] - shift, tri.v[2] - shift],
            ..*tri
        };
        let tri_proxy = Proxy::triangle(&near);
        let mut found = convex_pair(&proxy, &tri_proxy, margin, false, held, clip);
        if found.is_err() {
            // A cylinder core is in the triangle: round its rim further, level by level.
            let mut last = proxy.radius;
            for level in 1..CYLINDER_LEVELS {
                let Some(deeper) = Proxy::with_level(convex, &local, buf_b, level) else {
                    break;
                };
                let coarsest = level + 1 == CYLINDER_LEVELS || deeper.radius == last;
                last = deeper.radius;
                found = convex_pair(&deeper, &tri_proxy, margin, coarsest, held, clip);
                if found.is_ok() {
                    break;
                }
            }
        }
        if let Ok(Some(mut m)) = found {
            m.sub = tri.index;
            // Merging below works from all the points of each triangle's patch: cut to four
            // per triangle first, a body lying across a seam could lose a corner of its
            // support to a point on the seam.
            let from = tri_points.len() as u32;
            if clip.candidates.is_empty() {
                tri_points.extend_from_slice(m.points());
            } else {
                tri_points.extend_from_slice(&clip.candidates);
            }
            tri_ranges.push((tri.index, from, tri_points.len() as u32));
            per_triangle.push(m);
            sides.push(TriangleSide {
                normal: near.normal,
                corner: near.v[0],
                behind: (proxy.center - near.v[0]).dot(near.normal) <= Fixed::ZERO,
            });
        }
    };
    match soup {
        Shape::Mesh(mesh) => mesh.triangles_in(&bounds, &mut visit),
        Shape::HeightField(field) => field.triangles_in(&bounds, &mut visit),
        _ => {}
    }
    if per_triangle.is_empty() {
        return;
    }
    // A sheet stored with both windings, or a thin wall with a face on each side, would hold
    // a shape that has sunk into it from both sides at once. A triangle that only holds the
    // shape because it reaches through from behind lets go when a triangle facing the other
    // way, lying at or behind its own plane, holds the shape from the side its centre is on.
    for i in 0..per_triangle.len() {
        if !sides[i].behind {
            continue;
        }
        for j in 0..per_triangle.len() {
            if j == i || per_triangle[j].count == 0 {
                continue;
            }
            let back_to_back = sides[i].normal.dot(sides[j].normal) < -FACE_ALIGNED
                && (sides[j].corner - sides[i].corner).dot(sides[i].normal)
                    <= Fixed::from_ratio(1, 1000);
            // Both reached from behind (the centre is inside the wall): the lower index keeps it.
            if back_to_back && (!sides[j].behind || per_triangle[j].sub < per_triangle[i].sub) {
                per_triangle[i].count = 0;
                break;
            }
        }
    }
    // Triangle indices are unique, so sorting both lists by them keeps them aligned.
    per_triangle.sort_unstable_by_key(|m| m.sub);
    tri_ranges.sort_unstable_by_key(|r| r.0);
    let to_world = soup_pose.rotation.to_mat3();
    // Merge triangles that push the same way.
    let same_normal = Fixed::from_ratio(999, 1000);
    // Points on a shared edge come out of both triangles within rounding of each other; points
    // further apart than that are kept for `keep_hull` to choose among (a corner and a point
    // two millimetres along its edge are not the same point).
    let same_point = Fixed::from_bits(8);
    for i in 0..per_triangle.len() {
        if per_triangle[i].count == 0 {
            continue;
        }
        let seed = per_triangle[i];
        merged.clear();
        let (_, from, to) = tri_ranges[i];
        merged.extend_from_slice(&tri_points[from as usize..to as usize]);
        for j in i + 1..per_triangle.len() {
            let other = &mut per_triangle[j];
            if other.count == 0 || other.normal.dot(seed.normal) < same_normal {
                continue;
            }
            let (_, from, to) = tri_ranges[j];
            for p in &tri_points[from as usize..to as usize] {
                let mut p = *p;
                p.feature ^= other.sub.wrapping_mul(0x9E37_79B9);
                merged.push(p);
            }
            other.count = 0;
        }
        // Neighbouring triangles report the points on their shared edges twice: keep one of
        // each. Sorted along X, a point need only be compared with the kept ones less than
        // `same_point` before it, so a body over thousands of triangles costs no square.
        merged.sort_unstable_by_key(|p| (p.point.x, p.point.z, p.point.y, p.feature));
        let mut kept = 0;
        for k in 0..merged.len() {
            let p = merged[k];
            let duplicate = merged[..kept]
                .iter()
                .rev()
                .take_while(|q| p.point.x - q.point.x <= same_point)
                .any(|q| {
                    (q.point.y - p.point.y).abs() <= same_point
                        && (q.point.z - p.point.z).abs() <= same_point
                });
            if !duplicate {
                merged[kept] = p;
                kept += 1;
            }
        }
        merged.truncate(kept);
        let mut manifold = Manifold {
            normal: to_world * seed.normal,
            sub: seed.sub,
            ..Manifold::default()
        };
        reduce_points(merged, seed.normal, &mut manifold);
        for p in &mut manifold.points[..manifold.count as usize] {
            p.point = convex_pose.translation + to_world * p.point;
        }
        out.push(manifold);
    }
}

fn flip(m: &mut Manifold) {
    m.normal = -m.normal;
}

/// Appends the contact manifolds between shape `a` at `pa` and shape `b` at `pb` to `out`.
///
/// Normals point from `a` toward `b`. Every point whose gap is at most `margin` is
/// reported, with that gap as its (positive) separation, so `margin` may include the
/// distance the pair can close in a step; it is clamped to `0 ..= 4096` metres. Convex
/// pairs produce at most one manifold; a mesh or height field produces one per distinct
/// contact normal, with `Manifold::sub` set to the lowest triangle index it covers.
///
/// The work is done in a frame centred on `a`, so poses anywhere in the number range are
/// safe: shapes too far apart to touch simply report nothing.
///
/// `held` says the pair was in contact the step before: only then does a one-sided
/// triangle that the shape reaches from behind push it back out the front (see
/// `contact_axis`). Queries, which have no history, pass true.
pub(crate) fn collide(
    a: &Shape,
    pa: &Transform3,
    b: &Shape,
    pb: &Transform3,
    margin: Fixed,
    held: bool,
    s: &mut NarrowScratch,
    out: &mut Vec<Manifold>,
) {
    let margin = margin.max(Fixed::ZERO).min(MAX_MARGIN);
    let origin = pa.translation;
    let la = Transform3::new(Vec3::ZERO, pa.rotation);
    let lb = Transform3::new(pb.translation - origin, pb.rotation);
    let first = out.len();
    let soup = |x: &Shape| matches!(x, Shape::Mesh(_) | Shape::HeightField(_));
    match (a, b) {
        (Shape::Plane, Shape::Plane) => {}
        (Shape::Plane, other) => {
            if other.is_convex() {
                out.extend(plane_vs_convex(&la, other, &lb, margin, s));
            }
        }
        (other, Shape::Plane) => {
            if other.is_convex() {
                if let Some(mut m) = plane_vs_convex(&lb, other, &la, margin, s) {
                    flip(&mut m);
                    out.push(m);
                }
            }
        }
        _ if soup(a) && soup(b) => {}
        _ if soup(b) => convex_vs_triangles(a, &la, b, &lb, margin, held, s, out),
        _ if soup(a) => {
            convex_vs_triangles(b, &lb, a, &la, margin, held, s, out);
            for m in &mut out[first..] {
                flip(m);
            }
        }
        _ => {
            let d = lb.translation;
            if d.x.abs() <= MAX_REACH && d.y.abs() <= MAX_REACH && d.z.abs() <= MAX_REACH {
                out.extend(convex_shapes(a, &la, b, &lb, margin, s));
            }
        }
    }
    for m in &mut out[first..] {
        for p in &mut m.points[..m.count as usize] {
            p.point += origin;
        }
    }
}

/// The distance between two convex shapes' surfaces, the unit direction from `a` to `b`,
/// and the closest point on each surface. `None` when they touch or overlap, or either
/// shape is not convex.
pub(crate) fn distance(
    a: &Shape,
    pa: &Transform3,
    b: &Shape,
    pb: &Transform3,
    s: &mut NarrowScratch,
) -> Option<(Fixed, Vec3, Vec3, Vec3)> {
    let NarrowScratch { buf_a, buf_b, .. } = s;
    // Centred on `a`, as in `collide`.
    let origin = pa.translation;
    let la = Transform3::new(Vec3::ZERO, pa.rotation);
    let lb = Transform3::new(pb.translation - origin, pb.rotation);
    let proxy_a = Proxy::new(a, &la, buf_a)?;
    let proxy_b = Proxy::new(b, &lb, buf_b)?;
    proxy_distance(&proxy_a, &proxy_b)
        .map(|(d, n, on_a, on_b)| (d, n, on_a + origin, on_b + origin))
}

/// As [`distance`], for proxies already placed in a common frame.
pub(crate) fn proxy_distance(a: &Proxy<'_>, b: &Proxy<'_>) -> Option<(Fixed, Vec3, Vec3, Vec3)> {
    let found = if let Some(axis) = closed_form(a, b) {
        axis
    } else {
        let c = gjk::closest(a, b)?;
        Axis {
            normal: c.normal,
            separation: c.distance,
            on_a: c.on_a,
            on_b: c.on_b,
            reference: 0,
        }
    };
    let d = found.separation - a.radius - b.radius;
    (d > Fixed::ZERO).then_some((
        d,
        found.normal,
        found.on_a + found.normal * a.radius,
        found.on_b - found.normal * b.radius,
    ))
}

/// The world bounds of `shape` at `pose` swept along `travel`.
pub(crate) fn swept_aabb(shape: &Shape, pose: &Transform3, travel: Vec3) -> Aabb {
    let at = shape.aabb(pose);
    Aabb {
        min: at.min.component_min(at.min + travel),
        max: at.max.component_max(at.max + travel),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConvexHull, HeightField, TriMesh};
    use renew_fixed::{Angle, Quat};
    use std::sync::Arc;

    /// A small deterministic generator, so the sweep is the same on every run.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        /// A raw offset of a few units of the number format either way.
        fn jitter(&mut self) -> Fixed {
            Fixed::from_bits((self.next() % 9) as i64 - 4)
        }

        fn pick<T: Clone>(&mut self, from: &[T]) -> T {
            from[(self.next() % from.len() as u64) as usize].clone()
        }
    }

    fn v(x: i32, y: i32, z: i32) -> Vec3 {
        Vec3::from_ints(x, y, z)
    }

    fn convex_shapes() -> Vec<Shape> {
        let tetra = ConvexHull::from_points(&[v(0, 0, 0), v(1, 0, 0), v(0, 1, 0), v(0, 0, 1)]);
        let slab = ConvexHull::from_points(&[
            v(-1, 0, -1),
            v(1, 0, -1),
            v(1, 0, 1),
            v(-1, 0, 1),
            Vec3::new(-Fixed::ONE, Fixed::from_bits(64), -Fixed::ONE),
            Vec3::new(Fixed::ONE, Fixed::from_bits(64), -Fixed::ONE),
            Vec3::new(Fixed::ONE, Fixed::from_bits(64), Fixed::ONE),
            Vec3::new(-Fixed::ONE, Fixed::from_bits(64), Fixed::ONE),
        ]);
        vec![
            Shape::Sphere {
                radius: Fixed::HALF,
            },
            Shape::Sphere {
                radius: Fixed::from_bits(1),
            },
            Shape::Capsule {
                half_height: Fixed::HALF,
                radius: Fixed::from_ratio(1, 4),
            },
            Shape::Capsule {
                half_height: Fixed::from_bits(1),
                radius: Fixed::from_ratio(1, 4),
            },
            Shape::Box {
                half_extents: Vec3::splat(Fixed::HALF),
            },
            Shape::Box {
                half_extents: Vec3::new(Fixed::ONE, Fixed::from_bits(16), Fixed::ONE),
            },
            Shape::Cylinder {
                half_height: Fixed::HALF,
                radius: Fixed::HALF,
            },
            Shape::Convex(Arc::new(tetra.unwrap())),
            Shape::Convex(Arc::new(slab.unwrap())),
        ]
    }

    fn rotations() -> Vec<Quat> {
        let turn =
            |axis: Vec3, degrees: i32| Quat::from_axis_angle(axis, Angle::from_degrees(degrees));
        vec![
            Quat::IDENTITY,
            turn(Vec3::Y, 90),
            turn(Vec3::X, 90),
            turn(Vec3::Z, 90),
            turn(Vec3::Y, 45),
            turn(Vec3::Z, 45),
            turn(Vec3::X, 180),
        ]
    }

    /// Offsets at which features meet exactly: coincident, face on face, edge on edge,
    /// corner on corner, for the unit-ish shapes above.
    fn offsets() -> Vec<Vec3> {
        let h = Fixed::HALF;
        let o = Fixed::ONE;
        let z = Fixed::ZERO;
        vec![
            Vec3::ZERO,
            Vec3::new(z, o, z),
            Vec3::new(o, z, z),
            Vec3::new(o, o, z),
            Vec3::new(o, o, o),
            Vec3::new(h, h, z),
            Vec3::new(z, h, z),
            Vec3::new(z, Fixed::from_ratio(3, 4), z),
            Vec3::new(h, o, h),
            Vec3::new(z, Fixed::from_ratio(3, 2), z),
        ]
    }

    fn check(out: &[Manifold], what: &str) {
        for m in out {
            let len = length(m.normal);
            assert!(
                (len - Fixed::ONE).abs() <= Fixed::from_ratio(1, 256),
                "{what}: normal of length {}",
                len.to_f32()
            );
            assert!(m.count as usize <= m.points.len());
            for p in &m.points[..m.count as usize] {
                assert!(
                    p.separation > -Fixed::from_int(4) && p.separation <= MAX_MARGIN,
                    "{what}: separation {}",
                    p.separation.to_f32()
                );
            }
        }
    }

    #[test]
    fn near_degenerate_convex_pairs_give_unit_normals_and_bounded_depths() {
        let shapes = convex_shapes();
        let rotations = rotations();
        let offsets = offsets();
        let mut rng = Lcg(0x5EED);
        let mut s = NarrowScratch::default();
        let mut out = Vec::new();
        let margin = Fixed::from_ratio(2, 100);
        for a in &shapes {
            for b in &shapes {
                for _ in 0..60 {
                    let ra = rng.pick(&rotations);
                    let rb = rng.pick(&rotations);
                    let base = rng.pick(&offsets);
                    let d = base + Vec3::new(rng.jitter(), rng.jitter(), rng.jitter());
                    let pa = Transform3::new(Vec3::from_ints(3, -2, 1), ra);
                    let pb = Transform3::new(pa.translation + d, rb);
                    out.clear();
                    collide(a, &pa, b, &pb, margin, true, &mut s, &mut out);
                    check(&out, "convex pair");
                    // Exactly coincident centres always overlap: there must be a contact.
                    if base == Vec3::ZERO {
                        assert!(!out.is_empty(), "{a:?} on {b:?} at one centre");
                    }
                }
            }
        }
    }

    #[test]
    fn near_degenerate_shapes_on_triangles_give_unit_normals_and_bounded_depths() {
        let sheet = TriMesh::new(
            vec![
                v(-2, 0, -2),
                v(2, 0, -2),
                v(2, 0, 2),
                v(-2, 0, 2),
                v(0, 1, 0),
            ],
            &[[0, 3, 2], [0, 2, 1], [0, 4, 1], [1, 4, 2]],
        )
        .unwrap();
        let field = HeightField::new(
            4,
            4,
            Vec3::splat(Fixed::ONE),
            vec![
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::ONE,
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::HALF,
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::ONE,
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::HALF,
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
            ],
        )
        .unwrap();
        let soups = [
            Shape::Mesh(Arc::new(sheet)),
            Shape::HeightField(Arc::new(field)),
        ];
        let shapes = convex_shapes();
        let rotations = rotations();
        let mut rng = Lcg(0xFACE);
        let mut s = NarrowScratch::default();
        let mut out = Vec::new();
        let margin = Fixed::from_ratio(2, 100);
        // Points on vertices, edges, the diagonal and the border, at, above and below the
        // surface, approached from the front and from behind.
        let spots = [
            (0, 0),
            (1, 1),
            (2, 2),
            (1, 0),
            (0, 1),
            (3, 3),
            (2, 1),
            (1, 2),
        ];
        let heights = [-2, -1, 0, 1, 2, 3, 4];
        for soup in &soups {
            for shape in &shapes {
                for _ in 0..80 {
                    let (x, z) = rng.pick(&spots);
                    let y = rng.pick(&heights);
                    let at = Vec3::new(
                        Fixed::from_ratio(x, 1) + rng.jitter(),
                        Fixed::from_ratio(y, 4) + rng.jitter(),
                        Fixed::from_ratio(z, 1) + rng.jitter(),
                    );
                    let pose = Transform3::new(at, rng.pick(&rotations));
                    let held = rng.next().is_multiple_of(2);
                    out.clear();
                    collide(
                        shape,
                        &pose,
                        soup,
                        &Transform3::IDENTITY,
                        margin,
                        held,
                        &mut s,
                        &mut out,
                    );
                    check(&out, "against triangles");
                    out.clear();
                    collide(
                        soup,
                        &Transform3::IDENTITY,
                        shape,
                        &pose,
                        margin,
                        held,
                        &mut s,
                        &mut out,
                    );
                    check(&out, "triangles first");
                }
            }
        }
    }

    fn rod() -> Shape {
        Shape::Capsule {
            half_height: Fixed::ONE,
            radius: Fixed::from_ratio(1, 4),
        }
    }

    /// One capsule along X on the ground, another above it turned `degrees` about Y and
    /// tilted `tilt` (in units of 1/1000 rad) about Z, resting `gap` above it.
    fn rods(degrees: i32, tilt: i32, gap: Fixed) -> Vec<Manifold> {
        rods_shifted(degrees, tilt, gap, Fixed::ZERO)
    }

    fn rods_shifted(degrees: i32, tilt: i32, gap: Fixed, shift: Fixed) -> Vec<Manifold> {
        let lying = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
        let pa = Transform3::new(Vec3::ZERO, lying);
        let turn = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(degrees))
            * Quat::from_axis_angle(Vec3::Z, Angle::from_radians(Fixed::from_ratio(tilt, 1000)));
        let pb = Transform3::new(
            Vec3::new(shift, Fixed::HALF + gap, Fixed::ZERO),
            (turn * lying).normalize(),
        );
        let mut out = Vec::new();
        collide(
            &rod(),
            &pa,
            &rod(),
            &pb,
            Fixed::from_ratio(2, 100),
            true,
            &mut NarrowScratch::default(),
            &mut out,
        );
        check(&out, "rods");
        out
    }

    #[test]
    fn nearly_parallel_capsules_keep_only_the_points_within_the_margin() {
        // Lying side by side and level: two points, one at each end of the overlap.
        let level = rods(0, 0, Fixed::ZERO);
        assert_eq!(level.len(), 1);
        assert_eq!(level[0].count, 2);
        assert!(level[0].normal.y > Fixed::from_ratio(99, 100));
        // Tilted by 0.04 rad about the touching end: the other end lifts 0.08 m, past the
        // margin, and only the touching end is kept.
        let tilted = rods(0, 40, Fixed::from_ratio(4, 100));
        assert_eq!(tilted.len(), 1);
        assert_eq!(tilted[0].count, 1, "{tilted:?}");
        // Every shallow crossing and tilt, at and around touching: one manifold of one or
        // two points, or nothing once clear of the margin.
        for degrees in -2..=2 {
            for tilt in (-50..=50).step_by(10) {
                for (gap, shift) in [
                    (-3, 0),
                    (0, 0),
                    (1, 0),
                    (2, 150),
                    (3, 190),
                    (5, 100),
                    (2, 0),
                    (3, 0),
                ] {
                    let found = rods_shifted(
                        degrees,
                        tilt,
                        Fixed::from_ratio(gap, 100),
                        Fixed::from_ratio(shift, 100),
                    );
                    assert!(found.len() <= 1);
                    if let Some(m) = found.first() {
                        assert!(m.count == 1 || m.count == 2);
                        assert!(m.normal.y > Fixed::from_ratio(9, 10));
                    }
                }
            }
        }
    }

    #[test]
    fn a_triangle_smaller_than_the_tolerance_counts_as_a_face_from_any_side() {
        // 8 mm on a side: the tolerance that decides edge from face is about 1 mm, so a
        // normal a few degrees off the face reaches all three corners within it.
        let s = Fixed::from_bits(512);
        let tiny = TriMesh::new(
            vec![
                Vec3::ZERO,
                Vec3::new(s, Fixed::ZERO, Fixed::ZERO),
                Vec3::new(Fixed::ZERO, Fixed::ZERO, -s),
            ],
            &[[0, 1, 2]],
        )
        .unwrap();
        let soup = Shape::Mesh(Arc::new(tiny));
        let ball = Shape::Sphere {
            radius: Fixed::HALF,
        };
        // Just past the triangle's edge x = 0, resting on that edge: the contact normal is
        // tilted about three degrees from the face normal.
        let at = Transform3::from_translation(Vec3::new(
            -Fixed::from_ratio(3, 100),
            Fixed::from_ratio(499, 1000),
            -Fixed::from_bits(256),
        ));
        let mut out = Vec::new();
        collide(
            &ball,
            &at,
            &soup,
            &Transform3::IDENTITY,
            Fixed::from_ratio(2, 100),
            true,
            &mut NarrowScratch::default(),
            &mut out,
        );
        check(&out, "tiny triangle");
        assert_eq!(out.len(), 1, "the triangle holds the ball");
        assert!(
            out[0].normal.y < Fixed::ZERO,
            "pushing the ball up, away from it"
        );
    }

    #[test]
    fn a_ball_just_under_a_seam_is_left_to_the_triangle_it_is_under() {
        let square = TriMesh::new(
            vec![v(-2, 0, -2), v(2, 0, -2), v(2, 0, 2), v(-2, 0, 2)],
            &[[0, 3, 2], [0, 2, 1]],
        )
        .unwrap();
        let soup = Shape::Mesh(Arc::new(square));
        let ball = Shape::Sphere {
            radius: Fixed::HALF,
        };
        let mut rng = Lcg(0xB0B);
        let mut s = NarrowScratch::default();
        for _ in 0..200 {
            // Centre a hair below the surface, a little off the shared diagonal x = z.
            let off = Fixed::from_ratio((rng.next() % 40) as i32 + 5, 100);
            let depth = Fixed::from_bits((rng.next() % 200) as i64 + 1);
            let at = Transform3::from_translation(Vec3::new(off, -depth, -off));
            let mut out = Vec::new();
            collide(
                &ball,
                &at,
                &soup,
                &Transform3::IDENTITY,
                Fixed::from_ratio(2, 100),
                true,
                &mut s,
                &mut out,
            );
            check(&out, "under a seam");
            // Whatever is reported pushes the ball up through the face, never sideways.
            for m in &out {
                assert!(m.normal.y < -Fixed::from_ratio(99, 100), "{m:?}");
            }
        }
    }

    #[test]
    fn crossed_box_edges_near_the_margin_either_touch_or_are_apart_consistently() {
        // Two cubes turned so that an edge of each meets: A's top edge along Z, B's bottom
        // edge along X. The gap between the edges is swept across the margin in raw steps.
        let cube = Shape::Box {
            half_extents: Vec3::splat(Fixed::HALF),
        };
        let qa = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(45));
        let qb = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(45));
        let reach = Fixed::from_bits(46_341); // half the diagonal of a unit face, 0.7071
        let margin = Fixed::from_ratio(2, 100);
        let mut s = NarrowScratch::default();
        for raw in -400..400i64 {
            let gap = margin + Fixed::from_bits(raw);
            let pb = Transform3::new(Vec3::new(Fixed::ZERO, reach + reach + gap, Fixed::ZERO), qb);
            let mut out = Vec::new();
            collide(
                &cube,
                &Transform3::new(Vec3::ZERO, qa),
                &cube,
                &pb,
                margin,
                true,
                &mut s,
                &mut out,
            );
            check(&out, "crossed edges");
            for m in &out {
                assert!(m.normal.y > Fixed::from_ratio(99, 100));
                for p in &m.points[..m.count as usize] {
                    assert!(p.separation <= margin + Fixed::from_bits(8));
                }
            }
            if raw < -200 {
                assert!(!out.is_empty(), "within the margin at {raw}");
            }
            if raw > 200 {
                assert_eq!(out.len(), 0, "past the margin at {raw}");
            }
        }
    }

    #[test]
    fn skewed_polytopes_at_the_edge_of_the_margin_agree_with_themselves() {
        // Random orientations; for each, the offset at which contact appears is found by
        // bisection in raw units, then the pair is tested a few units either side of it.
        let shapes = convex_shapes();
        let polytopes: Vec<&Shape> = shapes
            .iter()
            .filter(|s| matches!(s, Shape::Box { .. } | Shape::Convex(_)))
            .collect();
        let mut rng = Lcg(0xED6E);
        let mut s = NarrowScratch::default();
        let margin = Fixed::from_ratio(2, 100);
        let mut out = Vec::new();
        for _ in 0..120 {
            let mut random_turn = || {
                let axis = Vec3::new(
                    Fixed::from_bits((rng.next() % 65_536) as i64 - 32_768),
                    Fixed::from_bits((rng.next() % 65_536) as i64 - 32_768),
                    Fixed::from_bits((rng.next() % 65_536) as i64 + 1),
                );
                let axis = normalize(axis).map_or(Vec3::Y, |(u, _)| u);
                Quat::from_axis_angle(
                    axis,
                    Angle::from_radians(Fixed::from_bits((rng.next() % 400_000) as i64)),
                )
            };
            let (qa, qb) = (random_turn(), random_turn());
            let a = polytopes[(rng.next() % polytopes.len() as u64) as usize];
            let b = polytopes[(rng.next() % polytopes.len() as u64) as usize];
            let dir = normalize(Vec3::new(
                Fixed::from_bits((rng.next() % 65_536) as i64 - 32_768),
                Fixed::from_bits((rng.next() % 65_536) as i64 + 16_384),
                Fixed::from_bits((rng.next() % 65_536) as i64 - 32_768),
            ))
            .map_or(Vec3::Y, |(u, _)| u);
            let pa = Transform3::new(Vec3::ZERO, qa);
            let mut touches = |t: i64, out: &mut Vec<Manifold>| {
                out.clear();
                let pb = Transform3::new(dir * Fixed::from_bits(t), qb);
                collide(a, &pa, b, &pb, margin, true, &mut s, out);
                check(out, "skewed polytopes");
                !out.is_empty()
            };
            let (mut lo, mut hi) = (0i64, 5 << 16);
            assert!(touches(lo, &mut out), "one centre: they overlap");
            assert!(!touches(hi, &mut out), "five metres apart: they do not");
            while hi - lo > 1 {
                let mid = lo.midpoint(hi);
                if touches(mid, &mut out) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            for t in lo - 6..=hi + 6 {
                touches(t, &mut out);
                for m in &out {
                    for p in &m.points[..m.count as usize] {
                        assert!(p.separation <= margin + Fixed::from_bits(64));
                    }
                }
            }
        }
    }

    #[test]
    fn random_near_parallel_capsules_report_one_or_two_points_within_the_margin() {
        let mut rng = Lcg(0xCA95);
        let margin = Fixed::from_ratio(2, 100);
        for _ in 0..6000 {
            let mut signed =
                |range: u64| Fixed::from_bits((rng.next() % (2 * range + 1)) as i64 - range as i64);
            // Up to 0.05 rad of turn and tilt, up to 2.4 m of shift, and a gap within a few
            // raw units of the margin, where the end points and the axis can round apart.
            let (turn, tilt) = (signed(3277), signed(3277));
            let shift = signed(157_286);
            let gap = margin + signed(24);
            let lying = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
            let pa = Transform3::new(Vec3::ZERO, lying);
            let q = Quat::from_axis_angle(Vec3::Y, Angle::from_radians(turn))
                * Quat::from_axis_angle(Vec3::Z, Angle::from_radians(tilt));
            let pb = Transform3::new(
                Vec3::new(shift, Fixed::HALF + gap, Fixed::ZERO),
                (q * lying).normalize(),
            );
            let mut out = Vec::new();
            collide(
                &rod(),
                &pa,
                &rod(),
                &pb,
                margin,
                true,
                &mut NarrowScratch::default(),
                &mut out,
            );
            check(&out, "random rods");
            for m in &out {
                assert!(m.count == 1 || m.count == 2);
                for p in m.points() {
                    assert!(p.separation <= margin);
                }
            }
        }
    }

    #[test]
    fn shapes_too_far_apart_to_compute_with_report_nothing() {
        let ball = Shape::Sphere { radius: Fixed::ONE };
        let mut s = NarrowScratch::default();
        let mut out = Vec::new();
        let far = Transform3::from_translation(Vec3::new(
            Fixed::from_int(1 << 17),
            Fixed::ZERO,
            Fixed::ZERO,
        ));
        let big = Shape::Box {
            half_extents: Vec3::splat(Fixed::from_int(1 << 17)),
        };
        collide(
            &ball,
            &Transform3::IDENTITY,
            &big,
            &far,
            Fixed::ONE,
            true,
            &mut s,
            &mut out,
        );
        assert_eq!(out.len(), 0);
    }
}

#[test]
fn single_contact_respects_the_speculative_margin() -> Result<(), &'static str> {
    let ball = Shape::Sphere {
        radius: Fixed::HALF,
    };
    let other = Transform3::from_translation(Vec3::X * (Fixed::ONE + Fixed::HALF));
    let mut s = NarrowScratch::default();
    let a = Proxy::new(&ball, &Transform3::IDENTITY, &mut s.buf_a).ok_or("first sphere")?;
    let b = Proxy::new(&ball, &other, &mut s.buf_b).ok_or("second sphere")?;
    let axis = closed_form(&a, &b).ok_or("sphere axis")?;
    assert!(
        build_manifold(
            &a,
            &b,
            &axis,
            Fixed::HALF - Fixed::from_bits(1),
            &mut s.clip
        )
        .is_none()
    );
    let contact =
        build_manifold(&a, &b, &axis, Fixed::HALF, &mut s.clip).ok_or("contact at margin")?;
    assert_eq!(contact.count, 1);
    assert_eq!(contact.points[0].separation, Fixed::HALF);
    Ok(())
}
