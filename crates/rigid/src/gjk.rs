//! Convex shapes placed in a working frame, and the distance between two of them.
//!
//! Every convex shape is a *core* (a point, segment, polytope or cylinder)
//! grown by a rounding radius. The distance algorithm (GJK) runs on the
//! cores, so the normal it finds stays well conditioned while the rounded
//! surfaces touch or overlap slightly.

use crate::hull::ConvexHull;
use crate::math::{bits, normalize, shr_round};
use crate::mesh::Triangle;
use crate::shape::Shape;
use renew_fixed::{Fixed, Mat3, Transform3, Vec3};

/// What the unrounded part of a convex shape is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Core {
    /// A single point (a ball).
    Point,
    /// A segment (a capsule).
    Segment,
    /// An oriented box with eight corners in `verts`.
    Box,
    /// One triangle of a mesh or height field.
    Triangle,
    /// A convex polyhedron.
    Hull,
    /// A cylinder along `axes` column Y, shrunk by the rounding radius.
    Cylinder,
}

/// A convex shape instantiated in some working frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Proxy<'a> {
    pub core: Core,
    /// Rounding radius around the core.
    pub radius: Fixed,
    /// Centre of the core.
    pub center: Vec3,
    /// Orientation: columns are the shape's local axes in the working frame.
    pub axes: Mat3,
    /// Box half extents; for a cylinder `(core radius, core half height, 0)`.
    pub half: Vec3,
    /// Core vertices in the working frame (empty for a cylinder).
    pub verts: &'a [Vec3],
    /// Topology for `Core::Hull`.
    pub hull: Option<&'a ConvexHull>,
    /// Front normal for `Core::Triangle`.
    pub tri_normal: Vec3,
    /// Active-edge bits for `Core::Triangle`.
    pub tri_edges: u8,
}

fn dot128(a: Vec3, b: Vec3) -> i128 {
    bits(a.x) * bits(b.x) + bits(a.y) * bits(b.y) + bits(a.z) * bits(b.z)
}

/// One, as a barycentric weight: weights carry 30 fractional bits so that the closest
/// point on a simplex kilometres across is still placed to a step of the position format.
const W_ONE: i64 = 1 << 30;

/// `num / den` as a weight in `[0, 1]`, for wide operands; zero when `den` is zero.
fn ratio(mut num: i128, mut den: i128) -> i64 {
    if den == 0 {
        return 0;
    }
    let top = 128 - num.unsigned_abs().max(den.unsigned_abs()).leading_zeros();
    if top > 96 {
        num >>= top - 96;
        den >>= top - 96;
        if den == 0 {
            return 0;
        }
    }
    ((num << 30) / den).clamp(0, i128::from(W_ONE)) as i64
}

/// `v` scaled by the weight `w`, as exact wide components with 30 extra fractional bits.
fn weighted(v: Vec3, w: i64) -> [i128; 3] {
    let w = i128::from(w);
    [bits(v.x) * w, bits(v.y) * w, bits(v.z) * w]
}

/// The point `sum(points[i] * weights[i])`.
fn blend(points: &[Vec3], weights: &[i64]) -> Vec3 {
    let mut sum = [0i128; 3];
    for (p, w) in points.iter().zip(weights) {
        let t = weighted(*p, *w);
        sum[0] += t[0];
        sum[1] += t[1];
        sum[2] += t[2];
    }
    Vec3::new(
        Fixed::from_bits(shr_round(sum[0], 30)),
        Fixed::from_bits(shr_round(sum[1], 30)),
        Fixed::from_bits(shr_round(sum[2], 30)),
    )
}

/// Brings three points into a range where products of their dot products fit an `i128`.
/// Barycentric weights do not depend on scale, so nothing is lost but excess precision.
fn tame(a: Vec3, b: Vec3, c: Vec3) -> (Vec3, Vec3, Vec3) {
    let mut top = 0u64;
    for p in [a, b, c] {
        for x in [p.x, p.y, p.z] {
            top = top.max(x.to_bits().unsigned_abs());
        }
    }
    let width = 64 - top.leading_zeros();
    if width <= 29 {
        return (a, b, c);
    }
    let s = width - 29;
    let cut = |p: Vec3| {
        Vec3::new(
            Fixed::from_bits(p.x.to_bits() >> s),
            Fixed::from_bits(p.y.to_bits() >> s),
            Fixed::from_bits(p.z.to_bits() >> s),
        )
    };
    (cut(a), cut(b), cut(c))
}

/// The rounding radius of a cylinder at its finest level: a few millimetres, so the shape
/// that collides is the cylinder itself to within the contact tolerance.
const CYLINDER_SKIN: Fixed = Fixed::from_ratio(1, 256);

/// How many rounding levels a cylinder has. Each level doubles the rounding radius, the
/// last one uses the coarsest; a pair is solved at the finest level whose cores are apart.
pub(crate) const CYLINDER_LEVELS: u32 = 8;

/// The rounding radius of a cylinder core at `level`.
fn cylinder_margin(half_height: Fixed, radius: Fixed, level: u32) -> Fixed {
    let zero = Fixed::ZERO;
    let small = half_height.min(radius).max(zero);
    let finest = CYLINDER_SKIN.min(small * Fixed::from_ratio(1, 8));
    let coarsest = (small * Fixed::from_ratio(3, 4))
        .min(radius.max(zero) * Fixed::HALF)
        .max(finest);
    if level + 1 >= CYLINDER_LEVELS {
        return coarsest;
    }
    Fixed::from_bits(finest.to_bits().saturating_mul(1i64 << level)).min(coarsest)
}

impl<'a> Proxy<'a> {
    /// Places a convex shape at `pose`. `buf` receives the core's vertices.
    /// `None` for shapes that are not convex and bounded.
    pub(crate) fn new(shape: &'a Shape, pose: &Transform3, buf: &'a mut Vec<Vec3>) -> Option<Self> {
        Self::with_level(shape, pose, buf, 0)
    }

    /// As [`Proxy::new`], with a cylinder's rim rounded at `level` (0 is the cylinder
    /// itself to within a few millimetres; see [`CYLINDER_LEVELS`]). Other shapes ignore it.
    pub(crate) fn with_level(
        shape: &'a Shape,
        pose: &Transform3,
        buf: &'a mut Vec<Vec3>,
        level: u32,
    ) -> Option<Self> {
        buf.clear();
        let axes = pose.rotation.to_mat3();
        let center = pose.translation;
        let mut proxy = Proxy {
            core: Core::Point,
            radius: Fixed::ZERO,
            center,
            axes,
            half: Vec3::ZERO,
            verts: &[],
            hull: None,
            tri_normal: Vec3::ZERO,
            tri_edges: 0,
        };
        match shape {
            Shape::Sphere { radius } => {
                proxy.radius = *radius;
                buf.push(center);
            }
            Shape::Capsule {
                half_height,
                radius,
            } => {
                proxy.core = Core::Segment;
                proxy.radius = *radius;
                let up = axes.cols[1] * *half_height;
                buf.push(center - up);
                buf.push(center + up);
            }
            Shape::Box { half_extents } => {
                proxy.core = Core::Box;
                proxy.half = *half_extents;
                let (x, y, z) = (
                    axes.cols[0] * half_extents.x,
                    axes.cols[1] * half_extents.y,
                    axes.cols[2] * half_extents.z,
                );
                for i in 0..8u32 {
                    let sx = if i & 1 == 0 { -x } else { x };
                    let sy = if i & 2 == 0 { -y } else { y };
                    let sz = if i & 4 == 0 { -z } else { z };
                    buf.push(center + sx + sy + sz);
                }
            }
            Shape::Cylinder {
                half_height,
                radius,
            } => {
                proxy.core = Core::Cylinder;
                let margin = cylinder_margin(*half_height, *radius, level);
                proxy.radius = margin;
                proxy.half = Vec3::new(*radius - margin, *half_height - margin, Fixed::ZERO);
            }
            Shape::Convex(hull) => {
                proxy.core = Core::Hull;
                proxy.hull = Some(hull);
                proxy.center = pose.apply(hull.center);
                for v in &hull.vertices {
                    buf.push(center + axes * *v);
                }
            }
            Shape::Mesh(_) | Shape::HeightField(_) | Shape::Plane => return None,
        }
        proxy.verts = buf;
        Some(proxy)
    }

    /// A triangle given directly in the working frame.
    pub(crate) fn triangle(tri: &'a Triangle) -> Self {
        Proxy {
            core: Core::Triangle,
            radius: Fixed::ZERO,
            center: (tri.v[0] + tri.v[1] + tri.v[2]) * Fixed::from_ratio(1, 3),
            axes: Mat3::IDENTITY,
            half: Vec3::ZERO,
            verts: &tri.v,
            hull: None,
            tri_normal: tri.normal,
            tri_edges: tri.active_edges,
        }
    }

    /// Whether the core is a set of vertices the separating-axis test can handle.
    pub(crate) fn is_polytope(&self) -> bool {
        self.core != Core::Cylinder
    }

    /// The core point furthest along `d` (which need not be unit).
    pub(crate) fn support(&self, d: Vec3) -> Vec3 {
        match self.core {
            Core::Point => self.center,
            Core::Box => {
                let mut i = 0usize;
                if d.dot(self.axes.cols[0]) > Fixed::ZERO {
                    i |= 1;
                }
                if d.dot(self.axes.cols[1]) > Fixed::ZERO {
                    i |= 2;
                }
                if d.dot(self.axes.cols[2]) > Fixed::ZERO {
                    i |= 4;
                }
                self.verts[i]
            }
            Core::Cylinder => {
                let axis = self.axes.cols[1];
                let along = d.dot(axis);
                let cap = if along > Fixed::ZERO {
                    axis * self.half.y
                } else {
                    -(axis * self.half.y)
                };
                let radial = d - axis * along;
                match normalize(radial) {
                    Some((unit, len)) if len > Fixed::from_bits(8) => {
                        self.center + cap + unit * self.half.x
                    }
                    _ => self.center + cap,
                }
            }
            Core::Segment | Core::Triangle | Core::Hull => {
                let Some((first, rest)) = self.verts.split_first() else {
                    return self.center;
                };
                let mut best = *first;
                let mut best_dot = dot128(best, d);
                for v in rest {
                    let s = dot128(*v, d);
                    if s > best_dot {
                        best_dot = s;
                        best = *v;
                    }
                }
                best
            }
        }
    }
}

/// The closest points between two separated cores.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Closest {
    /// Distance between the cores (not counting rounding radii).
    pub distance: Fixed,
    /// Unit direction from A toward B.
    pub normal: Vec3,
    /// Closest point on A's core.
    pub on_a: Vec3,
    /// Closest point on B's core.
    pub on_b: Vec3,
}

#[derive(Clone, Copy, Debug, Default)]
struct Vertex {
    /// Point of the Minkowski difference, `a - b`.
    w: Vec3,
    a: Vec3,
    b: Vec3,
}

/// Barycentric weights of the point of segment `ab` closest to the origin.
fn closest_on_segment(a: Vec3, b: Vec3) -> [i64; 2] {
    let ab = b - a;
    let num = -dot128(a, ab);
    let den = dot128(ab, ab);
    if num <= 0 || den == 0 {
        [W_ONE, 0]
    } else if num >= den {
        [0, W_ONE]
    } else {
        let t = ratio(num, den);
        [W_ONE - t, t]
    }
}

/// Barycentric weights of the point of triangle `abc` closest to the origin.
fn closest_on_triangle(a: Vec3, b: Vec3, c: Vec3) -> [i64; 3] {
    const ONE: i64 = W_ONE;
    const ZERO: i64 = 0;
    let (a, b, c) = tame(a, b, c);
    let (ab, ac) = (b - a, c - a);
    let d1 = -dot128(ab, a);
    let d2 = -dot128(ac, a);
    if d1 <= 0 && d2 <= 0 {
        return [ONE, ZERO, ZERO];
    }
    let d3 = -dot128(ab, b);
    let d4 = -dot128(ac, b);
    if d3 >= 0 && d4 <= d3 {
        return [ZERO, ONE, ZERO];
    }
    // After `tame` every dot product is below 2^61, so the products and their sums fit.
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0 && d1 >= 0 && d3 <= 0 {
        let v = ratio(d1, d1 - d3);
        return [ONE - v, v, ZERO];
    }
    let d5 = -dot128(ab, c);
    let d6 = -dot128(ac, c);
    if d6 >= 0 && d5 <= d6 {
        return [ZERO, ZERO, ONE];
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0 && d2 >= 0 && d6 <= 0 {
        let w = ratio(d2, d2 - d6);
        return [ONE - w, ZERO, w];
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0 && d4 - d3 >= 0 && d5 - d6 >= 0 {
        let w = ratio(d4 - d3, (d4 - d3) + (d5 - d6));
        return [ZERO, ONE - w, w];
    }
    let sum = va + vb + vc;
    if sum <= 0 {
        return [ONE, ZERO, ZERO];
    }
    let v = ratio(vb.max(0), sum);
    let w = ratio(vc.max(0), sum).min(ONE - v);
    [ONE - v - w, v, w]
}

/// The sign of the triple product `u · (v × w)`, widened so small tetrahedra keep their sign.
fn triple(u: Vec3, v: Vec3, w: Vec3) -> i128 {
    // Only the sign is used, so very large operands can drop low bits to stay in range.
    let (u, v, w) = tame(u, v, w);
    let cx = bits(v.y) * bits(w.z) - bits(v.z) * bits(w.y);
    let cy = bits(v.z) * bits(w.x) - bits(v.x) * bits(w.z);
    let cz = bits(v.x) * bits(w.y) - bits(v.y) * bits(w.x);
    bits(u.x) * cx + bits(u.y) * cy + bits(u.z) * cz
}

/// Reduces the simplex to the feature closest to the origin and returns that closest point.
/// `None` when the origin is inside a tetrahedron (the cores overlap).
fn reduce(simplex: &mut [Vertex; 4], n: &mut usize, weights: &mut [i64; 4]) -> Option<Vec3> {
    match *n {
        1 => {
            weights[0] = W_ONE;
        }
        2 => {
            let w = closest_on_segment(simplex[0].w, simplex[1].w);
            keep(simplex, n, weights, &[0, 1], &w);
        }
        3 => {
            let w = closest_on_triangle(simplex[0].w, simplex[1].w, simplex[2].w);
            keep(simplex, n, weights, &[0, 1, 2], &w);
        }
        _ => {
            let p = [simplex[0].w, simplex[1].w, simplex[2].w, simplex[3].w];
            // Each face with the index of the vertex opposite it.
            let faces: [([usize; 3], usize); 4] = [
                ([0, 1, 2], 3),
                ([0, 2, 3], 1),
                ([0, 3, 1], 2),
                ([1, 3, 2], 0),
            ];
            let mut best: Option<(i128, [usize; 3], [i64; 3])> = None;
            for (face, opposite) in faces {
                let (a, b, c) = (p[face[0]], p[face[1]], p[face[2]]);
                let side_origin = triple(-a, b - a, c - a);
                let side_vertex = triple(p[opposite] - a, b - a, c - a);
                let outside =
                    side_vertex == 0 || (side_origin > 0) != (side_vertex > 0) && side_origin != 0;
                if !outside {
                    continue;
                }
                let w = closest_on_triangle(a, b, c);
                let q = blend(&[a, b, c], &w);
                let d = dot128(q, q);
                if best.as_ref().is_none_or(|(bd, _, _)| d < *bd) {
                    best = Some((d, face, w));
                }
            }
            let (_, face, w) = best?;
            keep(simplex, n, weights, &face, &w);
        }
    }
    let points = [simplex[0].w, simplex[1].w, simplex[2].w, simplex[3].w];
    Some(blend(&points[..*n], &weights[..*n]))
}

/// Keeps the listed vertices that have a non-zero weight, compacting the simplex.
fn keep(
    simplex: &mut [Vertex; 4],
    n: &mut usize,
    weights: &mut [i64; 4],
    ids: &[usize],
    w: &[i64],
) {
    let old = *simplex;
    let mut count = 0;
    for (slot, id) in ids.iter().enumerate() {
        if w[slot] > 0 {
            simplex[count] = old[*id];
            weights[count] = w[slot];
            count += 1;
        }
    }
    if count == 0 {
        simplex[0] = old[ids[0]];
        weights[0] = W_ONE;
        count = 1;
    }
    *n = count;
}

/// The closest points between the cores of `a` and `b` (GJK).
///
/// `None` when the cores touch or overlap, and also when the search stalls at the
/// resolution of the number format without proving a gap; the caller then uses a
/// penetration method, which is exact for both cases.
pub(crate) fn closest(a: &Proxy<'_>, b: &Proxy<'_>) -> Option<Closest> {
    let mut simplex = [Vertex::default(); 4];
    let mut weights = [0i64; 4];
    let mut n = 0usize;
    let mut v = a.center - b.center;
    if v == Vec3::ZERO {
        v = Vec3::X;
    }
    // A stalled search is only believed if the last support point proves at least half
    // of the distance it claims: `v · w >= |v|² / 2`.
    let proven = |v: Vec3, w: Vec3| dot128(v, w) * 2 >= dot128(v, v);
    let mut best = i128::MAX;
    let mut settled = false;
    for _ in 0..32 {
        let pa = a.support(-v);
        let pb = b.support(v);
        let w = pa - pb;
        if n > 0 {
            // `w` is no closer to the origin along `v` than the simplex already is: done.
            let vv = dot128(v, v);
            let vw = dot128(v, w);
            if vv - vw <= (vv >> 14).max(2) {
                settled = true;
                break;
            }
            if simplex[..n].iter().any(|s| s.w == w) {
                // The same support point again although the bound is still loose: the
                // simplex is as good as the format allows. Without proof of a gap the
                // origin may just as well be inside.
                if !proven(v, w) {
                    return None;
                }
                settled = true;
                break;
            }
        }
        simplex[n] = Vertex { w, a: pa, b: pb };
        n += 1;
        let saved = (simplex, weights, n);
        let next = reduce(&mut simplex, &mut n, &mut weights)?;
        let d = dot128(next, next);
        if d >= best {
            // Rounding stopped the descent; the previous simplex was the answer, if it
            // is an answer at all.
            if !proven(v, w) {
                return None;
            }
            (simplex, weights, n) = saved;
            n = (n - 1).max(1);
            settled = true;
            break;
        }
        best = d;
        v = next;
        if n == 4 {
            return None;
        }
    }
    if !settled && !proven(v, a.support(-v) - b.support(v)) {
        return None;
    }
    let on_a = blend(
        &[simplex[0].a, simplex[1].a, simplex[2].a, simplex[3].a][..n],
        &weights[..n],
    );
    let on_b = blend(
        &[simplex[0].b, simplex[1].b, simplex[2].b, simplex[3].b][..n],
        &weights[..n],
    );
    let (normal, distance) = normalize(on_b - on_a)?;
    if distance <= Fixed::from_bits(6) {
        return None;
    }
    Some(Closest {
        distance,
        normal,
        on_a,
        on_b,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_fixed::Quat;

    #[test]
    fn distance_between_a_ball_and_a_rotated_box() {
        let ball = Shape::Sphere {
            radius: Fixed::HALF,
        };
        let cube = Shape::Box {
            half_extents: Vec3::splat(Fixed::ONE),
        };
        let (mut ba, mut bb) = (Vec::new(), Vec::new());
        let pa = Proxy::new(
            &ball,
            &Transform3::from_translation(Vec3::from_ints(0, 4, 0)),
            &mut ba,
        )
        .unwrap();
        let pb = Proxy::new(&cube, &Transform3::IDENTITY, &mut bb).unwrap();
        let c = closest(&pa, &pb).unwrap();
        // Ball centre is 4 above the origin, the box top is at 1: the cores are 3 apart.
        assert!((c.distance - Fixed::from_int(3)).abs() < Fixed::from_ratio(1, 1000));
        assert!(c.normal.y < -Fixed::from_ratio(999, 1000));

        // Two boxes edge to edge: one turned 45 degrees about Y, 3 to the side.
        let turned = Transform3::new(
            Vec3::from_ints(3, 0, 0),
            Quat::from_axis_angle(Vec3::Y, renew_fixed::Angle::from_degrees(45)),
        );
        let (mut bc, mut bd) = (Vec::new(), Vec::new());
        let pc = Proxy::new(&cube, &turned, &mut bc).unwrap();
        let pd = Proxy::new(&cube, &Transform3::IDENTITY, &mut bd).unwrap();
        let c = closest(&pc, &pd).unwrap();
        // 3 - sqrt(2) - 1 = 0.5858
        assert!((c.distance - Fixed::from_ratio(5858, 10_000)).abs() < Fixed::from_ratio(2, 1000));
        // Overlapping boxes report no separation.
        let (mut be, mut bf) = (Vec::new(), Vec::new());
        let pe = Proxy::new(
            &cube,
            &Transform3::from_translation(Vec3::from_ints(1, 0, 0)),
            &mut be,
        )
        .unwrap();
        let pf = Proxy::new(&cube, &Transform3::IDENTITY, &mut bf).unwrap();
        assert!(closest(&pe, &pf).is_none());
    }

    #[test]
    fn ratios_are_weights_and_a_zero_denominator_weighs_nothing() {
        assert_eq!(ratio(1, 4), W_ONE / 4);
        // Operands far past the working width are brought down together.
        let big = 1i128 << 110;
        assert_eq!(ratio(3 * big, 4 * big), W_ONE / 4 * 3);
        assert_eq!(ratio(5, 0), 0);
        assert_eq!(ratio(5, 1), W_ONE, "clamped to one");
    }

    #[test]
    fn the_closest_point_of_a_segment_is_an_end_when_the_origin_lies_beyond_it() {
        let (a, b) = (Vec3::from_ints(1, 0, 0), Vec3::from_ints(2, 0, 0));
        assert_eq!(closest_on_segment(a, b), [W_ONE, 0]);
        assert_eq!(closest_on_segment(b, a), [0, W_ONE]);
        assert_eq!(
            closest_on_segment(a, a),
            [W_ONE, 0],
            "a point is its own closest"
        );
        let across = closest_on_segment(Vec3::from_ints(-1, 1, 0), Vec3::from_ints(1, 1, 0));
        assert_eq!(across, [W_ONE / 2, W_ONE / 2]);
    }

    #[test]
    fn a_triangle_with_no_area_falls_back_to_its_first_corner() {
        // Three points on the line y = 1, the origin below the middle one: there is no
        // area to share the weight by, and no division by it is attempted.
        let w = closest_on_triangle(
            Vec3::from_ints(-1, 1, 0),
            Vec3::from_ints(1, 1, 0),
            Vec3::from_ints(0, 1, 0),
        );
        assert_eq!(w.iter().sum::<i64>(), W_ONE);
    }

    #[test]
    fn distances_to_a_cylinder_at_random_poses_are_bounded_by_the_centre_distance() {
        let cylinder = Shape::Cylinder {
            half_height: Fixed::ONE,
            radius: Fixed::HALF,
        };
        let others = [
            Shape::Box {
                half_extents: Vec3::new(Fixed::ONE, Fixed::HALF, Fixed::from_ratio(1, 4)),
            },
            Shape::Cylinder {
                half_height: Fixed::HALF,
                radius: Fixed::ONE,
            },
            Shape::Capsule {
                half_height: Fixed::ONE,
                radius: Fixed::from_ratio(1, 8),
            },
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |range: i64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as i64 % (2 * range + 1)) - range
        };
        let (mut ba, mut bb) = (Vec::new(), Vec::new());
        for i in 0..3000 {
            let mut turn = || {
                let axis = Vec3::new(
                    Fixed::from_bits(next(65_536)),
                    Fixed::from_bits(next(65_536)),
                    Fixed::from_bits(next(65_536) + 70_000),
                );
                let axis = crate::math::normalize(axis).map_or(Vec3::Y, |(u, _)| u);
                Quat::from_axis_angle(
                    axis,
                    renew_fixed::Angle::from_radians(Fixed::from_bits(next(300_000))),
                )
            };
            let (qa, qb) = (turn(), turn());
            let at = Vec3::new(
                Fixed::from_bits(next(4 << 16)),
                Fixed::from_bits(next(4 << 16)),
                Fixed::from_bits(next(4 << 16)),
            );
            let pa = Proxy::new(&cylinder, &Transform3::new(Vec3::ZERO, qa), &mut ba).unwrap();
            let pb = Proxy::new(&others[i % 3], &Transform3::new(at, qb), &mut bb).unwrap();
            if let Some(c) = closest(&pa, &pb) {
                assert!(c.distance > Fixed::ZERO);
                assert!(c.distance <= crate::math::length(at) + Fixed::from_ratio(1, 100));
                assert!(
                    (crate::math::length(c.normal) - Fixed::ONE).abs() <= Fixed::from_ratio(1, 256)
                );
            }
        }
    }

    #[test]
    fn only_convex_shapes_have_a_proxy() {
        let mut buf = Vec::new();
        assert!(Proxy::new(&Shape::Plane, &Transform3::IDENTITY, &mut buf).is_none());
    }
}
