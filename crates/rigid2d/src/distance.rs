//! Closest points: between two convex proxies (GJK with a warm-startable
//! simplex) and between two segments.
//!
//! GJK runs in A's frame with B's points moved into it once. Every decision
//! it takes (the Voronoi region of the origin, the search direction, whether
//! a new support point makes progress) is an exact sign test on full-width
//! products, so the iteration terminates as it would in exact arithmetic;
//! only the reported witness points are rounded, once each.

use core::cmp::Ordering;

use renew_fixed::{Fixed, Vec2, Wide};

use crate::geometry::{MAX_POLYGON_VERTICES, ShapeProxy};
use crate::math::{Xf, round_shift, sat64};

/// Most GJK iterations before the best simplex so far is reported.
const MAX_ITERATIONS: u32 = 20;

/// One in Q32.
const ONE_Q32: i128 = 1 << 32;

/// The simplex a GJK query ended on, by support indices: fed back into the
/// next query of the same pair to start from where this one finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SimplexCache {
    /// Vertices in use, 0 to 3; 0 starts from scratch.
    pub count: u8,
    /// Index of each vertex's support point on A.
    pub index_a: [u8; 3],
    /// Index of each vertex's support point on B.
    pub index_b: [u8; 3],
}

/// Two proxies, their poses, and whether to measure between the rounded
/// surfaces or the cores.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DistanceInput {
    pub proxy_a: ShapeProxy,
    pub proxy_b: ShapeProxy,
    pub xf_a: Xf,
    pub xf_b: Xf,
    pub use_radii: bool,
}

/// The closest points of two proxies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DistanceOutput {
    /// Closest point on A, world frame; on the rounded surface with radii.
    pub point_a: Vec2,
    /// Closest point on B, world frame; on the rounded surface with radii.
    pub point_b: Vec2,
    /// Unit direction from A toward B; zero when the cores overlap.
    pub normal: Vec2,
    /// The gap, never negative; zero when overlapping.
    pub distance: Fixed,
    /// GJK iterations taken.
    pub iterations: u32,
    /// Vertices of the final simplex.
    pub simplex_count: u32,
}

/// The closest points of two segments `p1 → q1` and `p2 → q2`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SegmentDistance {
    pub closest1: Vec2,
    pub closest2: Vec2,
    /// Where `closest1` lies along the first segment, 0 at `p1`, 1 at `q1`.
    pub fraction1: Fixed,
    /// Where `closest2` lies along the second segment.
    pub fraction2: Fixed,
    pub distance_squared: Fixed,
}

/// `numerator / denominator` rounded to nearest, ties away from zero; zero
/// for a zero denominator.
#[inline]
pub(crate) fn div_round(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (n, d) = if denominator < 0 {
        (numerator.saturating_neg(), denominator.saturating_neg())
    } else {
        (numerator, denominator)
    };
    let half = d / 2;
    if n >= 0 {
        n.saturating_add(half) / d
    } else {
        -(n.saturating_neg().saturating_add(half) / d)
    }
}

/// `v · numerator / denominator`, componentwise, rounded once.
#[inline]
pub(crate) fn scale_ratio(v: Vec2, numerator: i128, denominator: i128) -> Vec2 {
    let s = |c: Fixed| {
        Fixed::from_bits(sat64(div_round(
            i128::from(c.to_bits()).saturating_mul(numerator),
            denominator,
        )))
    };
    Vec2::new(s(v.x), s(v.y))
}

/// `numerator / denominator` as a Q32 fraction clamped to `[0, 1]`, for a
/// positive denominator.
pub(crate) fn unit_ratio_q32(numerator: i128, denominator: i128) -> i128 {
    if numerator <= 0 || denominator <= 0 {
        return 0;
    }
    if numerator >= denominator {
        return ONE_Q32;
    }
    let (mut n, mut d) = (numerator, denominator);
    while d >= 1 << 94 {
        n >>= 1;
        d >>= 1;
    }
    ((n << 32) + d / 2) / d
}

/// `p + d · fraction` for a Q32 fraction, rounded once.
#[inline]
fn advance_q32(p: Vec2, d: Vec2, fraction: i128) -> Vec2 {
    let s = |c: Fixed| Fixed::from_bits(sat64(round_shift(i128::from(c.to_bits()) * fraction, 32)));
    p + Vec2::new(s(d.x), s(d.y))
}

/// The index of the point farthest along `direction`; the first on ties.
pub(crate) fn support(points: &[Vec2], direction: Vec2) -> usize {
    let mut best = 0;
    let mut best_dot = points.first().map_or(Wide::ZERO, |p| p.dot_wide(direction));
    for (i, p) in points.iter().enumerate().skip(1) {
        let d = p.dot_wide(direction);
        if d > best_dot {
            best = i;
            best_dot = d;
        }
    }
    best
}

/// A vertex of the Minkowski difference B − A, with the points it came from.
#[derive(Clone, Copy, Debug, Default)]
struct Vertex {
    wa: Vec2,
    wb: Vec2,
    w: Vec2,
    ia: u8,
    ib: u8,
}

impl Vertex {
    fn new(a: &[Vec2], b: &[Vec2], ia: usize, ib: usize) -> Self {
        Self {
            wa: a[ia],
            wb: b[ib],
            w: b[ib] - a[ia],
            ia: ia as u8,
            ib: ib as u8,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Simplex {
    v: [Vertex; 3],
    count: usize,
}

impl Simplex {
    fn from_cache(cache: SimplexCache, a: &[Vec2], b: &[Vec2]) -> Self {
        let mut s = Self {
            v: [Vertex::default(); 3],
            count: 0,
        };
        let count = usize::from(cache.count).min(3);
        for i in 0..count {
            let (ia, ib) = (usize::from(cache.index_a[i]), usize::from(cache.index_b[i]));
            if ia >= a.len() || ib >= b.len() {
                s.count = 0;
                break;
            }
            s.v[i] = Vertex::new(a, b, ia, ib);
            s.count = i + 1;
        }
        if s.count == 0 {
            s.v[0] = Vertex::new(a, b, 0, 0);
            s.count = 1;
        }
        s
    }

    /// Keeps the part of a segment simplex nearest the origin.
    fn solve2(&mut self) {
        let (w1, w2) = (self.v[0].w, self.v[1].w);
        let e12 = w2 - w1;
        if -w1.dot_wide(e12) <= Wide::ZERO {
            self.count = 1;
        } else if w2.dot_wide(e12) <= Wide::ZERO {
            self.v[0] = self.v[1];
            self.count = 1;
        }
    }

    /// Keeps the part of a triangle simplex nearest the origin, or all of it
    /// when the origin is inside.
    fn solve3(&mut self) {
        let (w1, w2, w3) = (self.v[0].w, self.v[1].w, self.v[2].w);
        let zero = Wide::ZERO;
        let e12 = w2 - w1;
        let (d12_1, d12_2) = (w2.dot_wide(e12), -w1.dot_wide(e12));
        let e13 = w3 - w1;
        let (d13_1, d13_2) = (w3.dot_wide(e13), -w1.dot_wide(e13));
        let e23 = w3 - w2;
        let (d23_1, d23_2) = (w3.dot_wide(e23), -w2.dot_wide(e23));
        // Signs of the triangle's barycentric coordinates, scaled by its
        // orientation.
        let n = e12.cross_wide(e13).signum();
        let d123_1 = n * w2.cross_wide(w3).signum();
        let d123_2 = n * w3.cross_wide(w1).signum();
        let d123_3 = n * w1.cross_wide(w2).signum();

        if d12_2 <= zero && d13_2 <= zero {
            self.count = 1;
        } else if d12_1 > zero && d12_2 > zero && d123_3 <= 0 {
            self.count = 2;
        } else if d13_1 > zero && d13_2 > zero && d123_2 <= 0 {
            self.v[1] = self.v[2];
            self.count = 2;
        } else if d12_1 <= zero && d23_2 <= zero {
            self.v[0] = self.v[1];
            self.count = 1;
        } else if d13_1 <= zero && d23_1 <= zero {
            self.v[0] = self.v[2];
            self.count = 1;
        } else if d23_1 > zero && d23_2 > zero && d123_1 <= 0 {
            self.v[0] = self.v[2];
            self.count = 2;
        }
        // Otherwise the origin is inside: keep all three.
    }

    /// The direction from the simplex toward the origin, exact, or `None`
    /// when the origin lies on the simplex.
    fn search_direction(&self) -> Option<Vec2> {
        let w1 = self.v[0].w;
        if self.count == 1 {
            return (w1 != Vec2::ZERO).then_some(-w1);
        }
        let e12 = self.v[1].w - w1;
        let side = e12.cross_wide(-w1);
        match side.cmp(&Wide::ZERO) {
            Ordering::Greater => Some(Vec2::new(-e12.y, e12.x)),
            Ordering::Less => Some(Vec2::new(e12.y, -e12.x)),
            Ordering::Equal => None,
        }
    }

    /// The unit direction from A toward B for a separated simplex.
    fn normal(&self) -> Vec2 {
        self.search_direction()
            .and_then(|d| (-d).normalize())
            .unwrap_or(Vec2::ZERO)
    }

    /// The closest points on A and on B, in A's frame.
    fn witness_points(&self) -> (Vec2, Vec2) {
        let [v1, v2, v3] = self.v;
        match self.count {
            2 => {
                let e = v2.w - v1.w;
                let den = e.length_squared_wide().to_bits();
                let num = (-v1.w.dot_wide(e)).to_bits();
                (
                    v1.wa + scale_ratio(v2.wa - v1.wa, num, den),
                    v1.wb + scale_ratio(v2.wb - v1.wb, num, den),
                )
            }
            3 => {
                let n = (v2.w - v1.w).cross_wide(v3.w - v1.w).to_bits();
                if n == 0 {
                    return (v1.wa, v1.wb);
                }
                let l2 = v3.w.cross_wide(v1.w).to_bits();
                let l3 = v1.w.cross_wide(v2.w).to_bits();
                let p =
                    v1.wa + scale_ratio(v2.wa - v1.wa, l2, n) + scale_ratio(v3.wa - v1.wa, l3, n);
                (p, p)
            }
            _ => (v1.wa, v1.wb),
        }
    }
}

/// The closest points of two convex proxies by GJK, starting from and
/// updating `cache`.
///
/// When the cores overlap or touch, the distance is zero and the normal is
/// zero. With `use_radii`, the distance is between the rounded surfaces and
/// the points lie on them; surfaces that overlap report zero distance with
/// both points at the midpoint of the core witness points.
pub(crate) fn shape_distance(input: &DistanceInput, cache: &mut SimplexCache) -> DistanceOutput {
    distance_with_limit(input, cache, MAX_ITERATIONS)
}

fn distance_with_limit(
    input: &DistanceInput,
    cache: &mut SimplexCache,
    max_iterations: u32,
) -> DistanceOutput {
    let na = input.proxy_a.count.clamp(1, MAX_POLYGON_VERTICES);
    let nb = input.proxy_b.count.clamp(1, MAX_POLYGON_VERTICES);
    let a = &input.proxy_a.points[..na];
    let rel = input.xf_a.inv_mul(&input.xf_b);
    let mut b_local = [Vec2::ZERO; MAX_POLYGON_VERTICES];
    for (out, p) in b_local.iter_mut().zip(&input.proxy_b.points[..nb]) {
        *out = rel.apply(*p);
    }
    let b = &b_local[..nb];

    let mut s = Simplex::from_cache(*cache, a, b);
    let mut iterations = 0u32;
    let mut touching = false;
    // Each pass solves the simplex first, so it is always solved on exit.
    loop {
        let saved = s;
        match s.count {
            2 => s.solve2(),
            3 => s.solve3(),
            _ => {}
        }
        if s.count == 3 {
            touching = true;
            break;
        }
        let Some(d) = s.search_direction() else {
            touching = true;
            break;
        };
        if iterations == max_iterations {
            break;
        }
        let vertex = Vertex::new(a, b, support(a, -d), support(b, d));
        iterations += 1;
        let repeated = saved.v[..saved.count]
            .iter()
            .any(|v| v.ia == vertex.ia && v.ib == vertex.ib);
        // No point of B − A lies farther toward the origin than the simplex:
        // it already holds the closest point.
        if repeated || vertex.w.dot_wide(d) <= s.v[0].w.dot_wide(d) {
            break;
        }
        s.v[s.count] = vertex;
        s.count += 1;
    }

    let (mut pa, mut pb) = s.witness_points();
    let (normal, mut distance) = if touching {
        (Vec2::ZERO, Fixed::ZERO)
    } else {
        (s.normal(), (pb - pa).length())
    };
    if input.use_radii {
        let (ra, rb) = (input.proxy_a.radius, input.proxy_b.radius);
        if distance > ra + rb && normal != Vec2::ZERO {
            distance -= ra + rb;
            pa += normal * ra;
            pb -= normal * rb;
        } else {
            let mid = pa + (pb - pa) * Fixed::HALF;
            pa = mid;
            pb = mid;
            distance = Fixed::ZERO;
        }
    }
    cache.count = s.count as u8;
    for i in 0..3 {
        cache.index_a[i] = if i < s.count { s.v[i].ia } else { 0 };
        cache.index_b[i] = if i < s.count { s.v[i].ib } else { 0 };
    }

    DistanceOutput {
        point_a: input.xf_a.apply(pa),
        point_b: input.xf_a.apply(pb),
        normal: input.xf_a.rotate(normal),
        distance,
        iterations,
        simplex_count: s.count as u32,
    }
}

/// The closest points of the segments `p1 → q1` and `p2 → q2`.
///
/// Exact to one rounding of each output: the fractions are found as exact
/// ratios of full-width products. Parallel segments report the pair nearest
/// `p1`'s end of their overlap; a segment of zero length acts as a point.
pub(crate) fn segment_distance(p1: Vec2, q1: Vec2, p2: Vec2, q2: Vec2) -> SegmentDistance {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let dd1 = d1.length_squared_wide().to_bits();
    let dd2 = d2.length_squared_wide().to_bits();
    let rd1 = r.dot_wide(d1).to_bits();
    let rd2 = r.dot_wide(d2).to_bits();

    let (f1, f2) = if dd1 == 0 && dd2 == 0 {
        (0, 0)
    } else if dd2 == 0 {
        (unit_ratio_q32(-rd1, dd1), 0)
    } else if dd1 == 0 {
        (0, unit_ratio_q32(rd2, dd2))
    } else {
        let d12 = d1.dot_wide(d2).to_bits();
        // Where the infinite lines cross, clamped to the first segment.
        let c = d1.cross_wide(d2).to_bits();
        let f1 = if c == 0 {
            0
        } else {
            let n = (-r).cross_wide(d2).to_bits();
            if c < 0 {
                unit_ratio_q32(-n, -c)
            } else {
                unit_ratio_q32(n, c)
            }
        };
        // The point of the second segment nearest that, then the point of
        // the first nearest the clamped one.
        let num = d12
            .saturating_mul(f1)
            .saturating_add(rd2.saturating_mul(ONE_Q32));
        let den = dd2.saturating_mul(ONE_Q32);
        if num <= 0 {
            (unit_ratio_q32(-rd1, dd1), 0)
        } else if num >= den {
            (unit_ratio_q32(d12 - rd1, dd1), ONE_Q32)
        } else {
            (f1, unit_ratio_q32(num, den))
        }
    };

    let closest1 = advance_q32(p1, d1, f1);
    let closest2 = advance_q32(p2, d2, f2);
    SegmentDistance {
        closest1,
        closest2,
        fraction1: Fixed::from_bits(sat64(round_shift(f1, 16))),
        fraction2: Fixed::from_bits(sat64(round_shift(f2, 16))),
        distance_squared: (closest2 - closest1)
            .length_squared_wide()
            .saturating_narrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Circle, Geometry, Polygon};
    use renew_fixed::Angle;

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::from_ints(x, y)
    }

    fn close(actual: Fixed, expected: Fixed, tolerance_raw: i64) {
        assert!(
            (actual - expected).abs() <= Fixed::from_bits(tolerance_raw),
            "{actual:?} is not within {tolerance_raw} raw of {expected:?}"
        );
    }

    fn input(a: &Geometry, xa: Xf, b: &Geometry, xb: Xf, use_radii: bool) -> DistanceInput {
        DistanceInput {
            proxy_a: a.proxy(),
            proxy_b: b.proxy(),
            xf_a: xa,
            xf_b: xb,
            use_radii,
        }
    }

    /// A deterministic stream of test configurations.
    struct Stream(u64);

    impl Stream {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        /// Thousandths in `[low, high)`.
        fn milli(&mut self, low: i32, high: i32) -> Fixed {
            Fixed::from_milli(low + (self.next() % (high - low) as u32) as i32)
        }

        fn polygon(&mut self) -> Polygon {
            loop {
                let n = 3 + (self.next() % 6) as usize;
                let points: Vec<Vec2> = (0..n)
                    .map(|_| Vec2::new(self.milli(-1000, 1000), self.milli(-1000, 1000)))
                    .collect();
                if let Ok(p) = Polygon::from_points(&points, Fixed::ZERO) {
                    return p;
                }
            }
        }

        fn pose(&mut self) -> Xf {
            let p = Vec2::new(self.milli(-2500, 2500), self.milli(-2500, 2500));
            Xf::new(p, Angle::from_bits(self.next() << 1))
        }
    }

    fn inside(p: Vec2, ring: &[Vec2]) -> bool {
        let n = ring.len();
        (0..n).all(|i| (ring[(i + 1) % n] - ring[i]).cross_wide(p - ring[i]) >= Wide::ZERO)
    }

    #[test]
    fn gjk_matches_brute_force_on_random_polygons() {
        let mut stream = Stream(7);
        let mut separated = 0;
        for _ in 0..400 {
            let (a, b) = (stream.polygon(), stream.polygon());
            let (xa, xb) = (stream.pose(), stream.pose());
            let ga = Geometry::Polygon(a);
            let gb = Geometry::Polygon(b);
            let out = shape_distance(
                &input(&ga, xa, &gb, xb, false),
                &mut SimplexCache::default(),
            );
            let wa: Vec<Vec2> = a.vertices().iter().map(|p| xa.apply(*p)).collect();
            let wb: Vec<Vec2> = b.vertices().iter().map(|p| xb.apply(*p)).collect();
            let mut brute = Fixed::MAX;
            for i in 0..wa.len() {
                for j in 0..wb.len() {
                    let s = segment_distance(
                        wa[i],
                        wa[(i + 1) % wa.len()],
                        wb[j],
                        wb[(j + 1) % wb.len()],
                    );
                    brute = brute.min((s.closest2 - s.closest1).length());
                }
            }
            if inside(wa[0], &wb) || inside(wb[0], &wa) {
                brute = Fixed::ZERO;
            }
            close(out.distance, brute, 6);
            if out.distance > Fixed::from_milli(10) {
                separated += 1;
                close(out.normal.length(), Fixed::ONE, 4);
                close((out.point_b - out.point_a).length(), out.distance, 4);
                close((out.point_b - out.point_a).dot(out.normal), out.distance, 6);
            }
        }
        assert!(separated > 100, "too few separated cases: {separated}");
    }

    #[test]
    fn separated_boxes() {
        let unit = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let i = input(
            &unit,
            Xf::IDENTITY,
            &unit,
            Xf::new(v(3, 0), Angle::ZERO),
            true,
        );
        let mut cache = SimplexCache::default();
        let out = shape_distance(&i, &mut cache);
        assert_eq!(out.distance, Fixed::TWO);
        assert_eq!(out.normal, Vec2::X);
        assert_eq!(out.point_a.x, Fixed::HALF);
        assert_eq!(out.point_b.x, Fixed::from_ratio(5, 2));
        // Warm-started from the cache, the same answer.
        let again = shape_distance(&i, &mut cache);
        assert_eq!(again.distance, out.distance);
        assert!(again.iterations <= out.iterations);
    }

    #[test]
    fn turned_box_corner_to_box_face() {
        let unit = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let xb = Xf::new(v(0, 3), Angle::from_degrees(45));
        let out = shape_distance(
            &input(&unit, Xf::IDENTITY, &unit, xb, false),
            &mut SimplexCache::default(),
        );
        // The diamond's lowest corner is at 3 − √2/2 = 2.292893.
        close(
            out.distance,
            Fixed::from_milli(1793) - Fixed::from_bits(7),
            3,
        );
        close(out.normal.y, Fixed::ONE, 2);
        close(out.point_b.x, Fixed::ZERO, 2);
    }

    #[test]
    fn circle_to_box_with_radii() {
        let unit = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let xb = Xf::new(v(2, 2), Angle::ZERO);
        let out = shape_distance(
            &input(&unit, Xf::IDENTITY, &ball, xb, true),
            &mut SimplexCache::default(),
        );
        // Corner (0.5, 0.5) to the centre (2, 2) is 1.5·√2 = 2.121320, less
        // the radius.
        close(
            out.distance,
            Fixed::from_milli(1621) + Fixed::from_bits(21),
            3,
        );
        assert_eq!(out.point_a, Vec2::new(Fixed::HALF, Fixed::HALF));
        close(out.normal.x, out.normal.y, 1);
    }

    #[test]
    fn overlapping_cores_report_zero() {
        let unit = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let xb = Xf::new(Vec2::new(Fixed::HALF, Fixed::ZERO), Angle::from_degrees(10));
        let out = shape_distance(
            &input(&unit, Xf::IDENTITY, &unit, xb, false),
            &mut SimplexCache::default(),
        );
        assert_eq!(out.distance, Fixed::ZERO);
        assert_eq!(out.normal, Vec2::ZERO);
        assert_eq!(out.simplex_count, 3);
    }

    #[test]
    fn segments_crossing() {
        let s = segment_distance(v(-1, 0), v(1, 0), v(0, -1), v(0, 1));
        assert_eq!(s.distance_squared, Fixed::ZERO);
        assert_eq!(s.fraction1, Fixed::HALF);
        assert_eq!(s.fraction2, Fixed::HALF);
        assert_eq!(s.closest1, Vec2::ZERO);
    }

    #[test]
    fn segments_skew_and_parallel() {
        // The end of one segment nearest the interior of the other.
        let s = segment_distance(v(0, 0), v(4, 0), v(2, 1), v(3, 5));
        assert_eq!(s.closest1, v(2, 0));
        assert_eq!(s.closest2, v(2, 1));
        assert_eq!(s.fraction2, Fixed::ZERO);
        assert_eq!(s.distance_squared, Fixed::ONE);
        // Parallel and overlapping: distance is the gap between the lines.
        let p = segment_distance(v(0, 0), v(4, 0), v(2, 2), v(6, 2));
        assert_eq!(p.distance_squared, Fixed::from_int(4));
        assert_eq!(p.closest1.y, Fixed::ZERO);
        assert_eq!(p.closest2.y, Fixed::TWO);
        // Parallel and disjoint along the line.
        let q = segment_distance(v(0, 0), v(1, 0), v(3, 0), v(5, 0));
        assert_eq!(q.closest1, v(1, 0));
        assert_eq!(q.closest2, v(3, 0));
    }

    #[test]
    fn segments_degenerate() {
        let point_to_segment = segment_distance(v(1, 3), v(1, 3), v(0, 0), v(4, 0));
        assert_eq!(point_to_segment.closest2, v(1, 0));
        assert_eq!(point_to_segment.distance_squared, Fixed::from_int(9));
        let segment_to_point = segment_distance(v(0, 0), v(4, 0), v(6, 1), v(6, 1));
        assert_eq!(segment_to_point.closest1, v(4, 0));
        assert_eq!(segment_to_point.fraction1, Fixed::ONE);
        let points = segment_distance(v(0, 0), v(0, 0), v(3, 4), v(3, 4));
        assert_eq!(points.distance_squared, Fixed::from_int(25));
    }

    #[test]
    fn stale_cache_and_collapsed_simplex_do_not_invent_contacts() {
        assert_eq!(div_round(9, 0), 0);
        assert_eq!(unit_ratio_q32(1 << 108, 1 << 110), 1 << 30);
        let a = [Vec2::ZERO];
        let b = [v(-1, 1), v(1, 1), v(0, 2)];
        let stale = SimplexCache {
            count: 2,
            index_a: [0, 1, 0],
            index_b: [0, 1, 0],
        };
        let one = Simplex::from_cache(stale, &a, &b);
        assert_eq!(one.count, 1);
        assert_eq!(one.witness_points(), (a[0], b[0]));
        let mut simplex = Simplex {
            count: 3,
            v: std::array::from_fn(|i| Vertex::new(&a, &b, 0, i)),
        };
        simplex.solve3();
        assert_eq!(simplex.count, 2);
        assert_eq!(simplex.witness_points(), (Vec2::ZERO, Vec2::Y));
        let b = [v(2, -1), v(1, 0), v(2, 1)];
        simplex = Simplex {
            count: 3,
            v: std::array::from_fn(|i| Vertex::new(&a, &b, 0, i)),
        };
        simplex.solve3();
        assert_eq!(simplex.count, 1);
        assert_eq!(simplex.witness_points(), (Vec2::ZERO, Vec2::X));
        simplex.v = [simplex.v[0]; 3];
        simplex.count = 3;
        assert_eq!(simplex.witness_points(), (Vec2::ZERO, Vec2::X));
    }

    #[test]
    fn early_stop_keeps_a_simplex_that_can_be_refined() {
        let unit = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let query = input(
            &unit,
            Xf::IDENTITY,
            &unit,
            Xf::new(v(3, 0), Angle::ZERO),
            true,
        );
        let mut cache = SimplexCache::default();
        let partial = distance_with_limit(&query, &mut cache, 1);
        assert_eq!(partial.iterations, 1);
        assert!(partial.distance >= Fixed::TWO);
        let converged = shape_distance(&query, &mut cache);
        assert_eq!(converged.distance, Fixed::TWO);
        assert_eq!(converged.normal, Vec2::X);
    }
}
