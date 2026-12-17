//! A bounding volume hierarchy over triangles, for ray casts, overlap
//! tests and closest-point queries against static geometry.
//!
//! The tree is built once by the binned surface-area heuristic and holds
//! its own copy of the triangles, laid out in leaf order. Queries walk it
//! with a fixed-size stack and allocate nothing.

use renew_math::{Aabb3, Ray, Vec3};
use renew_mesh::MeshData;

use crate::util::{unit_or, usable, v3};

/// Bins per axis the builder sorts centroids into.
const BINS: usize = 16;
/// Largest leaf the builder leaves when a split would not pay.
const LEAF: u32 = 8;
/// Depth bound; also bounds the traversal stack.
const MAX_DEPTH: u32 = 56;
const STACK: usize = 64;

#[derive(Clone, Copy, Debug)]
struct Node {
    min: Vec3,
    max: Vec3,
    /// A leaf's first triangle, or an inner node's first child (the
    /// second follows it).
    first: u32,
    /// Triangles in a leaf; zero marks an inner node.
    count: u32,
}

/// Where a ray met the surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Distance from the ray's origin, in metres.
    pub distance: f32,
    /// The triangle's number in the index list the tree was built from.
    pub triangle: u32,
    /// The point of impact.
    pub position: Vec3,
    /// The triangle's unit geometric normal (its counter-clockwise side).
    pub normal: Vec3,
    /// Weights of the triangle's three corners at the point of impact,
    /// for interpolating vertex attributes.
    pub barycentric: [f32; 3],
    /// Whether the ray arrived from the triangle's front.
    pub front_face: bool,
}

/// The nearest point of the surface to a query point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceHit {
    /// The nearest point on the surface.
    pub position: Vec3,
    /// Its distance from the query point.
    pub distance: f32,
    /// The triangle it lies on, numbered as in the index list.
    pub triangle: u32,
    /// That triangle's unit geometric normal.
    pub normal: Vec3,
}

/// A triangle hierarchy for spatial queries.
#[derive(Clone, Debug, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    /// Triangle corners in leaf order.
    triangles: Vec<[Vec3; 3]>,
    /// The original number of each stored triangle.
    ids: Vec<u32>,
}

fn half_area(min: Vec3, max: Vec3) -> f32 {
    let d = max - min;
    d.x * d.y + d.y * d.z + d.z * d.x
}

fn axis(v: Vec3, k: usize) -> f32 {
    match k {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// The point of triangle `a, b, c` nearest to `p`.
#[must_use]
pub fn closest_point_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return a + ab * (d1 / (d1 - d3));
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return a + ac * (d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let sum = va + vb + vc;
    if sum == 0.0 {
        return a;
    }
    a + ab * (vb / sum) + ac * (vc / sum)
}

/// A ray made ready for casting: its origin, its unit direction, and the
/// shear that lays that direction along one axis.
///
/// Triangles are tested in the ray's own space. Each vertex is moved by
/// the origin and sheared so the ray becomes an axis; what is left is a
/// flat question — is the origin inside the triangle's shadow? — settled
/// by the signs of three edge functions. A vertex shared by two
/// triangles is transformed identically for both, and the edge function
/// of a shared edge is the same pair of products with the opposite sign,
/// so a ray cannot pass between two triangles that share an edge,
/// however far away or small they are. An edge function that comes out
/// exactly zero is settled in double precision, where those products
/// are exact.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shot {
    pub(crate) origin: Vec3,
    pub(crate) direction: Vec3,
    /// The axis the direction is longest along, and the other two.
    kz: usize,
    kx: usize,
    ky: usize,
    /// Shear of the other two axes per unit of the long one, and the
    /// reciprocal of the direction along the long one.
    sx: f32,
    sy: f32,
    sz: f32,
    /// Reciprocal of the direction, for box tests.
    inverse: Vec3,
    /// Largest coordinate magnitude of the origin.
    reach: f32,
}

impl Shot {
    /// A ray from `origin` along `direction` (any length), or `None`
    /// when the origin is not a usable point or the direction is not a
    /// direction (zero, NaN, infinite).
    pub(crate) fn new(origin: Vec3, direction: Vec3) -> Option<Self> {
        if !usable(origin) {
            return None;
        }
        let direction = direction.try_normalize()?;
        let (ax, ay, az) = (direction.x.abs(), direction.y.abs(), direction.z.abs());
        let kz = if ax >= ay && ax >= az {
            0
        } else if ay >= az {
            1
        } else {
            2
        };
        let (kx, ky) = ((kz + 1) % 3, (kz + 2) % 3);
        let long = axis(direction, kz);
        Some(Self {
            origin,
            direction,
            kz,
            kx,
            ky,
            sx: axis(direction, kx) / long,
            sy: axis(direction, ky) / long,
            sz: 1.0 / long,
            inverse: Vec3::new(1.0 / direction.x, 1.0 / direction.y, 1.0 / direction.z),
            reach: origin.x.abs().max(origin.y.abs()).max(origin.z.abs()),
        })
    }

    /// Where the ray crosses triangle `a, b, c` within `0 ..= limit`:
    /// the distance and the weights of `b` and `c`. Both faces are hit;
    /// a triangle seen edge-on, or without area, is not.
    pub(crate) fn triangle(&self, limit: f32, tri: &[Vec3; 3]) -> Option<(f32, f32, f32)> {
        let local = |p: Vec3| {
            let d = p - self.origin;
            let z = axis(d, self.kz);
            (
                axis(d, self.kx) - self.sx * z,
                axis(d, self.ky) - self.sy * z,
                z,
            )
        };
        let (ax, ay, az) = local(tri[0]);
        let (bx, by, bz) = local(tri[1]);
        let (cx, cy, cz) = local(tri[2]);
        // Edge functions: twice the signed areas of the origin with each
        // edge, in the sheared plane.
        let products = [cx * by, cy * bx, ax * cy, ay * cx, bx * ay, by * ax];
        let u = products[0] - products[1];
        let v = products[2] - products[3];
        let w = products[4] - products[5];
        let exact = |p: f32, q: f32, r: f32, s: f32| {
            f64::from(p) * f64::from(q) - f64::from(r) * f64::from(s)
        };
        let (su, sv, sw) = if u == 0.0 || v == 0.0 || w == 0.0 {
            (
                exact(cx, by, cy, bx),
                exact(ax, cy, ay, cx),
                exact(bx, ay, by, ax),
            )
        } else {
            (f64::from(u), f64::from(v), f64::from(w))
        };
        if (su < 0.0 || sv < 0.0 || sw < 0.0) && (su > 0.0 || sv > 0.0 || sw > 0.0) {
            return None;
        }
        // Edge-on, the three areas are what rounding left of nothing.
        let det = u + v + w;
        let scale = products.iter().fold(0.0_f32, |m, p| m.max(p.abs()));
        if !(det.abs() > 4.0 * f32::EPSILON * scale) {
            return None;
        }
        let t = (u * az + v * bz + w * cz) * self.sz / det;
        (t >= 0.0 && t <= limit).then_some((t, v / det, w / det))
    }

    /// Entry distance of the ray into a box grown by `pad` on every
    /// side, if it passes through within `limit`.
    fn enters(&self, limit: f32, min: Vec3, max: Vec3, pad: f32) -> Option<f32> {
        let mut near = 0.0_f32;
        let mut far = limit;
        for k in 0..3 {
            let (o, i) = (axis(self.origin, k), axis(self.inverse, k));
            let (low, high) = (axis(min, k) - pad, axis(max, k) + pad);
            if i.is_infinite() {
                // Parallel to this pair of faces: inside the slab for the
                // whole ray or outside it for the whole ray.
                if o < low || o > high {
                    return None;
                }
                continue;
            }
            let (t1, t2) = ((low - o) * i, (high - o) * i);
            near = near.max(t1.min(t2));
            far = far.min(t1.max(t2));
        }
        // Slack for the rounding of these few operations: a triangle in
        // the face of its own box must not be lost.
        (near <= far * (1.0 + 16.0 * f32::EPSILON)).then_some(near)
    }

    /// How far to grow the boxes of a tree whose root is `min ..= max`:
    /// moving a vertex by the origin rounds it by up to this much, and
    /// the triangle test sees the vertex where that rounding puts it.
    fn pad(&self, min: Vec3, max: Vec3) -> f32 {
        let far = min.abs().max(max.abs());
        4.0 * f32::EPSILON * (self.reach + far.x.max(far.y).max(far.z))
    }
}

/// Where the ray `origin + t * direction` crosses triangle `a, b, c`
/// within `0 ..= limit`: see [`Shot::triangle`].
#[cfg(test)]
pub(crate) fn ray_triangle(
    origin: Vec3,
    direction: Vec3,
    limit: f32,
    tri: &[Vec3; 3],
) -> Option<(f32, f32, f32)> {
    Shot::new(origin, direction)?.triangle(limit, tri)
}

fn point_box_distance_squared(p: Vec3, min: Vec3, max: Vec3) -> f32 {
    (p.max(min).min(max) - p).length_squared()
}

/// Whether a triangle touches an axis-aligned box (separating axes).
fn triangle_box(tri: &[Vec3; 3], min: Vec3, max: Vec3) -> bool {
    let centre = (min + max) * 0.5;
    let half = (max - min) * 0.5;
    let v = [tri[0] - centre, tri[1] - centre, tri[2] - centre];
    // The box's own axes.
    for k in 0..3 {
        let (a, b, c) = (axis(v[0], k), axis(v[1], k), axis(v[2], k));
        let h = axis(half, k);
        if a.min(b).min(c) > h || a.max(b).max(c) < -h {
            return false;
        }
    }
    let edges = [v[1] - v[0], v[2] - v[1], v[0] - v[2]];
    // The triangle's plane.
    let normal = edges[0].cross(edges[1]);
    let reach = half.x * normal.x.abs() + half.y * normal.y.abs() + half.z * normal.z.abs();
    if normal.dot(v[0]).abs() > reach {
        return false;
    }
    // Cross products of box axes and triangle edges.
    for edge in edges {
        for k in 0..3 {
            let unit = match k {
                0 => Vec3::X,
                1 => Vec3::Y,
                _ => Vec3::Z,
            };
            let separating = unit.cross(edge);
            let (p0, p1, p2) = (
                separating.dot(v[0]),
                separating.dot(v[1]),
                separating.dot(v[2]),
            );
            let reach = half.x * separating.x.abs()
                + half.y * separating.y.abs()
                + half.z * separating.z.abs();
            if p0.min(p1).min(p2) > reach || p0.max(p1).max(p2) < -reach {
                return false;
            }
        }
    }
    true
}

impl Bvh {
    /// Builds a tree over the triangles of an index list. Triangles that
    /// name a missing vertex, or have a coordinate that is NaN, infinite
    /// or beyond 1e15, are left out, and so are trailing indices that do
    /// not make a whole triangle.
    #[must_use]
    pub fn build(positions: &[[f32; 3]], indices: &[u32]) -> Self {
        let mut corners: Vec<[Vec3; 3]> = Vec::with_capacity(indices.len() / 3);
        let mut ids: Vec<u32> = Vec::with_capacity(indices.len() / 3);
        for (t, tri) in indices.as_chunks::<3>().0.iter().enumerate() {
            let get = |i: u32| positions.get(i as usize).map(|&p| v3(p));
            let (Some(a), Some(b), Some(c)) = (get(tri[0]), get(tri[1]), get(tri[2])) else {
                continue;
            };
            if [a, b, c].iter().all(|&p| usable(p)) {
                corners.push([a, b, c]);
                ids.push(t as u32);
            }
        }
        let n = corners.len();
        if n == 0 {
            return Self::default();
        }
        let boxes: Vec<(Vec3, Vec3)> = corners
            .iter()
            .map(|t| (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2])))
            .collect();
        let centroids: Vec<Vec3> = boxes.iter().map(|&(lo, hi)| (lo + hi) * 0.5).collect();
        let mut order: Vec<u32> = (0..n as u32).collect();
        let bounds_of = |order: &[u32]| -> (Vec3, Vec3) {
            let mut lo = Vec3::splat(f32::MAX);
            let mut hi = Vec3::splat(f32::MIN);
            for &t in order {
                lo = lo.min(boxes[t as usize].0);
                hi = hi.max(boxes[t as usize].1);
            }
            (lo, hi)
        };
        let (lo, hi) = bounds_of(&order);
        let mut nodes = vec![Node {
            min: lo,
            max: hi,
            first: 0,
            count: n as u32,
        }];
        let mut pending: Vec<(usize, u32)> = vec![(0, 0)];
        while let Some((at, depth)) = pending.pop() {
            let node = nodes[at];
            let (first, count) = (node.first as usize, node.count as usize);
            if count <= 2 || depth >= MAX_DEPTH {
                continue;
            }
            let slice = &order[first..first + count];
            let mut c_lo = Vec3::splat(f32::MAX);
            let mut c_hi = Vec3::splat(f32::MIN);
            for &t in slice {
                c_lo = c_lo.min(centroids[t as usize]);
                c_hi = c_hi.max(centroids[t as usize]);
            }
            // Best binned split over the three axes.
            let mut best: Option<(f32, usize, usize)> = None;
            for k in 0..3 {
                let (low, extent) = (axis(c_lo, k), axis(c_hi, k) - axis(c_lo, k));
                if extent <= 0.0 {
                    continue;
                }
                let scale = BINS as f32 / extent;
                let mut bin_count = [0_u32; BINS];
                let mut bin_lo = [Vec3::splat(f32::MAX); BINS];
                let mut bin_hi = [Vec3::splat(f32::MIN); BINS];
                for &t in slice {
                    let bin =
                        (((axis(centroids[t as usize], k) - low) * scale) as usize).min(BINS - 1);
                    bin_count[bin] += 1;
                    bin_lo[bin] = bin_lo[bin].min(boxes[t as usize].0);
                    bin_hi[bin] = bin_hi[bin].max(boxes[t as usize].1);
                }
                // Cost of everything left of each boundary, then right.
                let mut left_cost = [0.0_f32; BINS];
                let (mut lo, mut hi, mut seen) =
                    (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0_u32);
                for bin in 0..BINS - 1 {
                    if bin_count[bin] > 0 {
                        lo = lo.min(bin_lo[bin]);
                        hi = hi.max(bin_hi[bin]);
                        seen += bin_count[bin];
                    }
                    // Bin 0 holds the lowest centroid, so `seen` is never zero.
                    left_cost[bin] = half_area(lo, hi) * seen as f32;
                }
                let (mut lo, mut hi, mut seen) =
                    (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0_u32);
                for bin in (1..BINS).rev() {
                    if bin_count[bin] > 0 {
                        lo = lo.min(bin_lo[bin]);
                        hi = hi.max(bin_hi[bin]);
                        seen += bin_count[bin];
                    }
                    // The last bin holds the highest centroid, so `seen`
                    // is never zero.
                    let cost = left_cost[bin - 1] + half_area(lo, hi) * seen as f32;
                    if best.is_none_or(|(c, _, _)| cost < c) {
                        best = Some((cost, k, bin - 1));
                    }
                }
            }
            let parent_area = half_area(node.min, node.max);
            let leaf_cost = parent_area * count as f32;
            let mid = match best {
                Some((cost, k, boundary))
                    if cost + parent_area < leaf_cost || count as u32 > LEAF =>
                {
                    let (low, extent) = (axis(c_lo, k), axis(c_hi, k) - axis(c_lo, k));
                    let scale = BINS as f32 / extent;
                    let slice = &mut order[first..first + count];
                    let (mut i, mut j) = (0, count);
                    while i < j {
                        let bin = (((axis(centroids[slice[i] as usize], k) - low) * scale)
                            as usize)
                            .min(BINS - 1);
                        if bin <= boundary {
                            i += 1;
                        } else {
                            j -= 1;
                            slice.swap(i, j);
                        }
                    }
                    if i == 0 || i == count { count / 2 } else { i }
                }
                // Centroids all coincide: halve an oversized leaf blindly.
                None if count as u32 > LEAF => count / 2,
                _ => continue,
            };
            let child = nodes.len();
            for (start, len) in [(first, mid), (first + mid, count - mid)] {
                let (lo, hi) = bounds_of(&order[start..start + len]);
                nodes.push(Node {
                    min: lo,
                    max: hi,
                    first: start as u32,
                    count: len as u32,
                });
            }
            nodes[at].first = child as u32;
            nodes[at].count = 0;
            pending.push((child, depth + 1));
            pending.push((child + 1, depth + 1));
        }
        Self {
            nodes,
            triangles: order.iter().map(|&t| corners[t as usize]).collect(),
            ids: order.iter().map(|&t| ids[t as usize]).collect(),
        }
    }

    /// Builds a tree over a mesh's triangles.
    #[must_use]
    pub fn from_mesh(mesh: &MeshData) -> Self {
        Self::build(&mesh.positions, &mesh.indices)
    }

    /// How many triangles the tree holds.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// The box around everything in the tree, or `None` when it is empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        self.nodes
            .first()
            .map(|root| Aabb3::new(root.min, root.max))
    }

    /// Walks the tree along a ray. Returns the stored triangle hit, the
    /// distance and the weights of its second and third corners.
    fn walk_ray(&self, shot: &Shot, limit: f32, any: bool) -> Option<(usize, f32, f32, f32)> {
        let root = self.nodes.first()?;
        let pad = shot.pad(root.min, root.max);
        let mut limit = limit;
        shot.enters(limit, root.min, root.max, pad)?;
        let mut best = None;
        let mut stack = [(0_u32, 0.0_f32); STACK];
        let mut depth = 0;
        let mut at = 0_u32;
        loop {
            let node = &self.nodes[at as usize];
            if node.count > 0 {
                let first = node.first as usize;
                for (offset, tri) in self.triangles[first..first + node.count as usize]
                    .iter()
                    .enumerate()
                {
                    if let Some((t, u, v)) = shot.triangle(limit, tri) {
                        limit = t;
                        best = Some((first + offset, t, u, v));
                        if any {
                            return best;
                        }
                    }
                }
            } else {
                let (left, right) = (node.first, node.first + 1);
                let (l, r) = (&self.nodes[left as usize], &self.nodes[right as usize]);
                let hit_left = shot.enters(limit, l.min, l.max, pad);
                let hit_right = shot.enters(limit, r.min, r.max, pad);
                match (hit_left, hit_right) {
                    (Some(a), Some(b)) => {
                        let (near, far, far_entry) = if a <= b {
                            (left, right, b)
                        } else {
                            (right, left, a)
                        };
                        if depth < STACK {
                            stack[depth] = (far, far_entry);
                            depth += 1;
                        }
                        at = near;
                        continue;
                    }
                    (Some(_), None) => {
                        at = left;
                        continue;
                    }
                    (None, Some(_)) => {
                        at = right;
                        continue;
                    }
                    (None, None) => {}
                }
            }
            // Next subtree still worth entering.
            loop {
                if depth == 0 {
                    return best;
                }
                depth -= 1;
                let (next, entry) = stack[depth];
                if entry <= limit {
                    at = next;
                    break;
                }
            }
        }
    }

    /// The nearest intersection of a ray with the surface within
    /// `max_distance` metres (infinity for no limit). `direction` need
    /// not be unit length; both faces of a triangle are hit (see
    /// [`RayHit::front_face`]), and a ray cannot slip between two
    /// triangles that share an edge.
    ///
    /// `None` also for a ray that is no ray: an origin that is NaN,
    /// infinite or beyond 1e15, a direction that is zero or not finite,
    /// or a `max_distance` that is NaN or negative.
    #[must_use]
    pub fn ray_cast(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Option<RayHit> {
        let shot = Shot::new(origin, direction)?;
        if !(max_distance >= 0.0) {
            return None;
        }
        let (i, t, u, v) = self.walk_ray(&shot, max_distance, false)?;
        let tri = &self.triangles[i];
        let normal = unit_or((tri[1] - tri[0]).cross(tri[2] - tri[0]), Vec3::Y);
        Some(RayHit {
            distance: t,
            triangle: self.ids[i],
            position: origin + shot.direction * t,
            normal,
            barycentric: [1.0 - u - v, u, v],
            front_face: normal.dot(shot.direction) < 0.0,
        })
    }

    /// [`Bvh::ray_cast`] for a [`Ray`].
    #[must_use]
    pub fn cast(&self, ray: &Ray, max_distance: f32) -> Option<RayHit> {
        self.ray_cast(ray.origin, ray.direction, max_distance)
    }

    /// Whether anything lies along the ray within `max_distance` metres.
    /// Stops at the first triangle found, so it is the cheaper call for
    /// line-of-sight and shadow tests.
    #[must_use]
    pub fn ray_any(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> bool {
        max_distance >= 0.0
            && Shot::new(origin, direction)
                .is_some_and(|shot| self.walk_ray(&shot, max_distance, true).is_some())
    }

    /// Visits the leaves whose boxes pass `touches`, calling `each` with
    /// every stored triangle in them.
    fn walk(&self, touches: impl Fn(Vec3, Vec3) -> bool, mut each: impl FnMut(usize)) {
        let Some(root) = self.nodes.first() else {
            return;
        };
        if !touches(root.min, root.max) {
            return;
        }
        let mut stack = [0_u32; STACK];
        let mut depth = 0;
        let mut at = 0_u32;
        loop {
            let node = &self.nodes[at as usize];
            if node.count > 0 {
                for i in node.first as usize..(node.first + node.count) as usize {
                    each(i);
                }
            } else {
                for child in [node.first + 1, node.first] {
                    let c = &self.nodes[child as usize];
                    if depth < STACK && touches(c.min, c.max) {
                        stack[depth] = child;
                        depth += 1;
                    }
                }
            }
            if depth == 0 {
                return;
            }
            depth -= 1;
            at = stack[depth];
        }
    }

    /// Appends to `out` the number of every triangle that touches the
    /// sphere (`out` is not cleared, so one buffer can serve many
    /// queries). A centre that is not finite, or a radius that is NaN or
    /// negative, touches nothing.
    pub fn overlap_sphere(&self, center: Vec3, radius: f32, out: &mut Vec<u32>) {
        if !(radius >= 0.0) {
            return;
        }
        let limit = radius * radius;
        self.walk(
            |min, max| point_box_distance_squared(center, min, max) <= limit,
            |i| {
                let t = &self.triangles[i];
                if (closest_point_on_triangle(center, t[0], t[1], t[2]) - center).length_squared()
                    <= limit
                {
                    out.push(self.ids[i]);
                }
            },
        );
    }

    /// Appends to `out` the number of every triangle that touches the
    /// axis-aligned box from `min` to `max`.
    pub fn overlap_aabb(&self, min: Vec3, max: Vec3, out: &mut Vec<u32>) {
        self.walk(
            |lo, hi| {
                lo.x <= max.x
                    && hi.x >= min.x
                    && lo.y <= max.y
                    && hi.y >= min.y
                    && lo.z <= max.z
                    && hi.z >= min.z
            },
            |i| {
                if triangle_box(&self.triangles[i], min, max) {
                    out.push(self.ids[i]);
                }
            },
        );
    }

    /// Whether `point` is inside the closed surface the tree holds.
    ///
    /// A point is inside when a ray from it to infinity crosses the
    /// surface an odd number of times. Three rays in unrelated directions
    /// vote, so a ray that happens to graze an edge or a corner does not
    /// decide the answer alone. Meaningful only for a watertight mesh;
    /// which way its triangles wind does not matter.
    #[must_use]
    pub fn contains(&self, point: Vec3) -> bool {
        // Directions with no simple relation to the axes or each other.
        const DIRECTIONS: [(f32, f32, f32); 3] = [
            (0.5371, 0.7193, 0.4402),
            (-0.6247, 0.3119, 0.7158),
            (0.1523, -0.9087, -0.3888),
        ];
        let Some(root) = self.nodes.first() else {
            return false;
        };
        let mut inside = 0;
        for (x, y, z) in DIRECTIONS {
            // `None` for a point that is not finite: inside nothing.
            let Some(shot) = Shot::new(point, Vec3::new(x, y, z)) else {
                return false;
            };
            let pad = shot.pad(root.min, root.max);
            let mut crossings = 0_u32;
            self.walk(
                |min, max| shot.enters(f32::INFINITY, min, max, pad).is_some(),
                |i| {
                    if shot.triangle(f32::INFINITY, &self.triangles[i]).is_some() {
                        crossings += 1;
                    }
                },
            );
            inside += crossings % 2;
        }
        inside >= 2
    }

    /// The point of the surface nearest to `point`, if one lies within
    /// `max_distance` metres (infinity for no limit). `None` for a point
    /// that is not finite and for a `max_distance` that is NaN or
    /// negative.
    #[must_use]
    pub fn closest_point(&self, point: Vec3, max_distance: f32) -> Option<SurfaceHit> {
        let root = self.nodes.first()?;
        if !(max_distance >= 0.0) || !usable(point) {
            return None;
        }
        let mut limit = max_distance * max_distance;
        if point_box_distance_squared(point, root.min, root.max) > limit {
            return None;
        }
        let mut best: Option<(usize, Vec3)> = None;
        let mut stack = [(0_u32, 0.0_f32); STACK];
        let mut depth = 0;
        let mut at = 0_u32;
        loop {
            let node = &self.nodes[at as usize];
            if node.count > 0 {
                let first = node.first as usize;
                for (offset, t) in self.triangles[first..first + node.count as usize]
                    .iter()
                    .enumerate()
                {
                    let nearest = closest_point_on_triangle(point, t[0], t[1], t[2]);
                    let d = (nearest - point).length_squared();
                    if d <= limit {
                        limit = d;
                        best = Some((first + offset, nearest));
                    }
                }
            } else {
                let (left, right) = (node.first, node.first + 1);
                let (l, r) = (&self.nodes[left as usize], &self.nodes[right as usize]);
                let dl = point_box_distance_squared(point, l.min, l.max);
                let dr = point_box_distance_squared(point, r.min, r.max);
                let (near, dn, far, df) = if dl <= dr {
                    (left, dl, right, dr)
                } else {
                    (right, dr, left, dl)
                };
                if df <= limit && depth < STACK {
                    stack[depth] = (far, df);
                    depth += 1;
                }
                if dn <= limit {
                    at = near;
                    continue;
                }
            }
            loop {
                if depth == 0 {
                    return best.map(|(i, position)| {
                        let t = &self.triangles[i];
                        SurfaceHit {
                            position,
                            distance: limit.sqrt(),
                            triangle: self.ids[i],
                            normal: unit_or((t[1] - t[0]).cross(t[2] - t[0]), Vec3::Y),
                        }
                    });
                }
                depth -= 1;
                let (next, entry) = stack[depth];
                if entry <= limit {
                    at = next;
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;
    use crate::util::{SplitMix, corners};

    fn scene() -> MeshData {
        let mut mesh = primitives::torus(3.0, 1.0, 48, 24);
        crate::ops::merge(
            &mut mesh,
            &primitives::icosphere(1.0, 3),
            &renew_math::Mat4::from_translation(Vec3::new(0.5, 0.2, -0.3)),
        );
        crate::ops::merge(
            &mut mesh,
            &primitives::cuboid(Vec3::new(1.0, 4.0, 1.0)),
            &renew_math::Mat4::from_translation(Vec3::new(-3.0, 0.0, 1.0)),
        );
        mesh
    }

    fn random_point(rng: &mut SplitMix, reach: f32) -> Vec3 {
        Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5) * (2.0 * reach)
    }

    #[test]
    fn points_are_inside_exactly_where_the_solid_is() {
        let torus = primitives::torus(3.0, 1.0, 48, 24);
        let bvh = Bvh::from_mesh(&torus);
        let mut rng = SplitMix(21);
        let (mut inside, mut total) = (0, 0);
        for _ in 0..4000 {
            let p = random_point(&mut rng, 4.5);
            // Distance from the ring that runs through the tube's middle.
            let ring = Vec3::new(p.x, 0.0, p.z);
            let radial = (ring.length() - 3.0).hypot(p.y);
            // Skip the thin shell where the faceted torus and the ideal
            // one disagree.
            if (radial - 1.0).abs() < 0.03 {
                continue;
            }
            total += 1;
            inside += u32::from(radial < 1.0);
            assert_eq!(bvh.contains(p), radial < 1.0, "{p:?} at {radial}");
        }
        assert!(inside > 100 && total - inside > 1000);
    }

    #[test]
    fn ray_casts_match_brute_force() {
        let mesh = scene();
        let bvh = Bvh::from_mesh(&mesh);
        assert_eq!(bvh.triangle_count(), mesh.triangle_count());
        let mut rng = SplitMix(7);
        let mut hits = 0;
        for _ in 0..2000 {
            let origin = random_point(&mut rng, 6.0);
            let direction = (random_point(&mut rng, 1.0) - origin * 0.2)
                .try_normalize()
                .unwrap_or(Vec3::X);
            let limit = 4.0 + rng.unit() * 12.0;
            let mut brute: Option<(f32, usize)> = None;
            for t in 0..mesh.triangle_count() {
                let tri = corners(&mesh.positions, &mesh.indices, t);
                let reach = brute.map_or(limit, |b| b.0);
                if let Some((d, _, _)) = ray_triangle(origin, direction, reach, &tri)
                    && brute.is_none_or(|b| d < b.0)
                {
                    brute = Some((d, t));
                }
            }
            let fast = bvh.ray_cast(origin, direction, limit);
            assert_eq!(fast.is_some(), brute.is_some());
            assert_eq!(bvh.ray_any(origin, direction, limit), brute.is_some());
            if let (Some(fast), Some((distance, _))) = (fast, brute) {
                hits += 1;
                assert!((fast.distance - distance).abs() <= 1e-5 * distance.max(1.0));
                let tri = corners(&mesh.positions, &mesh.indices, fast.triangle as usize);
                let w = fast.barycentric;
                let rebuilt = tri[0] * w[0] + tri[1] * w[1] + tri[2] * w[2];
                assert!((rebuilt - fast.position).length() < 1e-3);
            }
        }
        assert!(hits > 300, "only {hits} of the rays hit anything");
    }

    #[test]
    fn overlaps_and_closest_points_match_brute_force() {
        let mesh = scene();
        let bvh = Bvh::from_mesh(&mesh);
        let mut rng = SplitMix(11);
        let mut found = Vec::new();
        for _ in 0..300 {
            let point = random_point(&mut rng, 5.0);
            let radius = 0.2 + rng.unit() * 1.5;
            // Closest point.
            let mut best = f32::INFINITY;
            for t in 0..mesh.triangle_count() {
                let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
                best = best.min((closest_point_on_triangle(point, a, b, c) - point).length());
            }
            let hit = bvh.closest_point(point, f32::INFINITY).unwrap();
            assert!(
                (hit.distance - best).abs() < 1e-4,
                "{} vs {best}",
                hit.distance
            );
            assert_eq!(bvh.closest_point(point, best * 0.5).is_some(), best == 0.0);
            // Sphere overlap.
            found.clear();
            bvh.overlap_sphere(point, radius, &mut found);
            found.sort_unstable();
            let brute: Vec<u32> = (0..mesh.triangle_count())
                .filter(|&t| {
                    let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
                    (closest_point_on_triangle(point, a, b, c) - point).length_squared()
                        <= radius * radius
                })
                .map(|t| t as u32)
                .collect();
            assert_eq!(found, brute);
            // Box overlap.
            let half = Vec3::new(radius, radius * 0.5, radius * 0.75);
            found.clear();
            bvh.overlap_aabb(point - half, point + half, &mut found);
            found.sort_unstable();
            let brute: Vec<u32> = (0..mesh.triangle_count())
                .filter(|&t| {
                    triangle_box(
                        &corners(&mesh.positions, &mesh.indices, t),
                        point - half,
                        point + half,
                    )
                })
                .map(|t| t as u32)
                .collect();
            assert_eq!(found, brute);
        }
    }

    #[test]
    fn a_box_and_a_triangle_separate_on_the_right_axes() {
        let (min, max) = (Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0));
        let through = [
            Vec3::new(-3.0, 0.0, 0.0),
            Vec3::new(3.0, 0.1, 0.2),
            Vec3::new(0.0, 3.0, 0.0),
        ];
        assert!(triangle_box(&through, min, max));
        // Near a corner but beyond it: only an edge cross-product axis
        // separates the two.
        let corner = [
            Vec3::new(2.3, 0.0, 0.0),
            Vec3::new(0.0, 2.3, 0.0),
            Vec3::new(2.3, 2.3, 0.5),
        ];
        assert!(!triangle_box(&corner, min, max));
        let above = [
            Vec3::new(-3.0, 1.5, -3.0),
            Vec3::new(3.0, 1.5, -3.0),
            Vec3::new(0.0, 1.5, 3.0),
        ];
        assert!(!triangle_box(&above, min, max));
    }
}
