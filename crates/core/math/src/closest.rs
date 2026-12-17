//! Closest-point and barycentric queries on segments and triangles —
//! the kernels under picking, snapping, trails and proximity tests.

use crate::{Vec2, Vec3, clamp01};

/// Where along the segment `a..b` the point nearest to `point` lies, as
/// a fraction in `[0, 1]`. A zero-length segment answers zero.
#[must_use]
pub fn segment_parameter(point: Vec3, a: Vec3, b: Vec3) -> f32 {
    let ab = b - a;
    let length_squared = ab.length_squared();
    if length_squared > 0.0 {
        clamp01((point - a).dot(ab) / length_squared)
    } else {
        0.0
    }
}

/// The point of the segment `a..b` nearest to `point`.
#[must_use]
pub fn closest_point_on_segment(point: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    a + (b - a) * segment_parameter(point, a, b)
}

/// The 2D form of [`segment_parameter`].
#[must_use]
pub fn segment_parameter_2d(point: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let length_squared = ab.length_squared();
    if length_squared > 0.0 {
        clamp01((point - a).dot(ab) / length_squared)
    } else {
        0.0
    }
}

/// The point of the 2D segment `a..b` nearest to `point`.
#[must_use]
pub fn closest_point_on_segment_2d(point: Vec2, a: Vec2, b: Vec2) -> Vec2 {
    a + (b - a) * segment_parameter_2d(point, a, b)
}

/// The nearest pair of points between the segments `p1..q1` and
/// `p2..q2`, as fractions `(s, t)` along each. Parallel segments have
/// many nearest pairs; one of them is returned.
#[must_use]
pub fn closest_segment_parameters(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (f32, f32) {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let a = d1.length_squared();
    let e = d2.length_squared();
    let f = d2.dot(r);
    if a <= 0.0 && e <= 0.0 {
        // Both segments are points.
        return (0.0, 0.0);
    }
    if a <= 0.0 {
        return (0.0, clamp01(f / e));
    }
    let c = d1.dot(r);
    if e <= 0.0 {
        return (clamp01(-c / a), 0.0);
    }
    let b = d1.dot(d2);
    // Non-negative by Cauchy-Schwarz; zero when the lines are parallel.
    let denominator = a * e - b * b;
    let mut s = if denominator > 1e-12 * a * e {
        clamp01((b * f - c * e) / denominator)
    } else {
        0.0
    };
    // The point on the second line nearest to that one; if it falls off
    // the second segment, clamp it and recompute the first.
    let mut t = (b * s + f) / e;
    if t < 0.0 {
        t = 0.0;
        s = clamp01(-c / a);
    } else if t > 1.0 {
        t = 1.0;
        s = clamp01((b - c) / a);
    }
    (s, t)
}

/// The nearest pair of points between two segments: the first on
/// `p1..q1`, the second on `p2..q2`.
#[must_use]
pub fn closest_points_on_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let (s, t) = closest_segment_parameters(p1, q1, p2, q2);
    (p1 + (q1 - p1) * s, p2 + (q2 - p2) * t)
}

/// The point of the triangle `a, b, c` (edges and interior) nearest to
/// `point`.
///
/// Classifies `point` against the triangle's vertex, edge and face
/// regions, so no square root or division happens until the region is
/// known and degenerate triangles fall back to their edges.
#[must_use]
pub fn closest_point_on_triangle(point: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = point - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = point - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    // Each edge region is taken only for an edge of some length: a
    // collapsed edge is a single point and would claim every point over
    // it, where the remaining edge is the nearer answer.
    let span = d1 - d3;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 && span > 0.0 {
        return a + ab * (d1 / span);
    }
    let cp = point - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    let span = d2 - d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 && span > 0.0 {
        return a + ac * (d2 / span);
    }
    let va = d3 * d6 - d5 * d4;
    let span = (d4 - d3) + (d5 - d6);
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 && span > 0.0 {
        return b + (c - b) * ((d4 - d3) / span);
    }
    let total = va + vb + vc;
    if total > 0.0 {
        a + ab * (vb / total) + ac * (vc / total)
    } else {
        // A degenerate triangle that passed every edge test by rounding.
        closest_point_on_segment(point, a, b)
    }
}

/// The unit normal of the triangle `a, b, c`, facing the side from
/// which the corners appear counter-clockwise. A degenerate triangle
/// has no normal and answers zero.
#[must_use]
pub fn triangle_normal(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    (b - a).cross(c - a).normalize()
}

/// The area of the triangle `a, b, c`.
#[must_use]
pub fn triangle_area(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    (b - a).cross(c - a).length() * 0.5
}

/// The barycentric weights `(u, v, w)` of `point` with respect to the
/// triangle `a, b, c`: `point == a * u + b * v + c * w` for a point in
/// the triangle's plane, and the weights of its projection otherwise.
/// They sum to one; all three are in `[0, 1]` exactly when the point is
/// inside. A degenerate triangle answers `(1, 0, 0)`.
#[must_use]
pub fn barycentric(point: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = point - a;
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denominator = d00 * d11 - d01 * d01;
    if denominator.abs() <= 1e-12 * d00 * d11 || !denominator.is_finite() {
        return Vec3::X;
    }
    let v = (d11 * d20 - d01 * d21) / denominator;
    let w = (d00 * d21 - d01 * d20) / denominator;
    Vec3::new(1.0 - v - w, v, w)
}

/// The 2D form of [`barycentric`].
#[must_use]
pub fn barycentric_2d(point: Vec2, a: Vec2, b: Vec2, c: Vec2) -> Vec3 {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = point - a;
    let denominator = v0.perp_dot(v1);
    if denominator == 0.0 || !denominator.is_finite() {
        return Vec3::X;
    }
    let v = v2.perp_dot(v1) / denominator;
    let w = v0.perp_dot(v2) / denominator;
    Vec3::new(1.0 - v - w, v, w)
}

/// Whether a 2D point is inside or on the triangle `a, b, c`, whichever
/// way it is wound.
#[must_use]
pub fn point_in_triangle_2d(point: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let d0 = (b - a).perp_dot(point - a);
    let d1 = (c - b).perp_dot(point - b);
    let d2 = (a - c).perp_dot(point - c);
    let any_negative = d0 < 0.0 || d1 < 0.0 || d2 < 0.0;
    let any_positive = d0 > 0.0 || d1 > 0.0 || d2 > 0.0;
    !(any_negative && any_positive)
}

/// The value interpolated across a triangle at barycentric `weights`
/// (as returned by [`barycentric`]).
#[must_use]
pub fn barycentric_interpolate(weights: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    a * weights.x + b * weights.y + c * weights.z
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn segments_clamp_to_their_ends() {
        let (a, b) = (Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0));
        assert!(close(
            closest_point_on_segment(Vec3::new(3.0, 4.0, 0.0), a, b),
            Vec3::new(3.0, 0.0, 0.0)
        ));
        assert!(close(
            closest_point_on_segment(Vec3::new(-3.0, 4.0, 0.0), a, b),
            a
        ));
        assert!(close(
            closest_point_on_segment(Vec3::new(30.0, 4.0, 0.0), a, b),
            b
        ));
        assert!(close(closest_point_on_segment(Vec3::ONE, a, a), a));
        assert_eq!(
            closest_point_on_segment_2d(Vec2::new(3.0, 4.0), Vec2::ZERO, Vec2::new(10.0, 0.0)),
            Vec2::new(3.0, 0.0)
        );
    }

    #[test]
    fn segment_pairs_find_their_nearest_points() {
        // Skew: crossing at right angles, one unit apart.
        let (c1, c2) = closest_points_on_segments(
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, -1.0),
            Vec3::new(0.0, 1.0, 1.0),
        );
        assert!(close(c1, Vec3::ZERO) && close(c2, Vec3::Y));
        // End to end: the nearest points are the facing ends.
        let (c1, c2) = closest_points_on_segments(
            Vec3::ZERO,
            Vec3::X,
            Vec3::new(3.0, 1.0, 0.0),
            Vec3::new(5.0, 1.0, 0.0),
        );
        assert!(close(c1, Vec3::X) && close(c2, Vec3::new(3.0, 1.0, 0.0)));
        // Parallel and overlapping: any pair one unit apart will do.
        let (c1, c2) = closest_points_on_segments(
            Vec3::ZERO,
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(3.0, 1.0, 0.0),
        );
        assert!((c1.distance(c2) - 1.0).abs() < 1e-5);
        // A point against a segment.
        let (c1, c2) = closest_points_on_segments(Vec3::Y, Vec3::Y, Vec3::ZERO, Vec3::X * 2.0);
        assert!(close(c1, Vec3::Y) && close(c2, Vec3::ZERO));
    }

    #[test]
    fn triangles_answer_from_the_right_region() {
        let (a, b, c) = (
            Vec3::ZERO,
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(0.0, 4.0, 0.0),
        );
        let cases = [
            (Vec3::new(1.0, 1.0, 5.0), Vec3::new(1.0, 1.0, 0.0)), // face
            (Vec3::new(-1.0, -1.0, 2.0), a),                      // vertex a
            (Vec3::new(9.0, -1.0, 0.0), b),                       // vertex b
            (Vec3::new(-1.0, 9.0, 0.0), c),                       // vertex c
            (Vec3::new(2.0, -3.0, 1.0), Vec3::new(2.0, 0.0, 0.0)), // edge ab
            (Vec3::new(-3.0, 2.0, 1.0), Vec3::new(0.0, 2.0, 0.0)), // edge ac
            (Vec3::new(4.0, 4.0, 0.0), Vec3::new(2.0, 2.0, 0.0)), // edge bc
        ];
        for (point, expected) in cases {
            let found = closest_point_on_triangle(point, a, b, c);
            assert!(
                close(found, expected),
                "{point:?} -> {found:?}, expected {expected:?}"
            );
        }
        // Degenerate triangles fall back to their extent.
        assert!(close(closest_point_on_triangle(Vec3::ONE, a, a, a), a));
        assert!(close(
            closest_point_on_triangle(Vec3::new(2.0, 5.0, 0.0), a, b, b * 0.5),
            Vec3::new(2.0, 0.0, 0.0)
        ));
    }

    #[test]
    fn barycentric_weights_rebuild_the_point() {
        let (a, b, c) = (
            Vec3::new(1.0, 0.0, 2.0),
            Vec3::new(4.0, 1.0, 0.0),
            Vec3::new(0.0, 5.0, 1.0),
        );
        let weights = Vec3::new(0.2, 0.3, 0.5);
        let point = barycentric_interpolate(weights, a, b, c);
        assert!(close(barycentric(point, a, b, c), weights));
        assert!(close(barycentric(a, a, b, c), Vec3::X));
        assert!(close(
            triangle_normal(Vec3::ZERO, Vec3::X, Vec3::Y),
            Vec3::Z
        ));
        assert_eq!(triangle_normal(a, a, b), Vec3::ZERO);
        assert!((triangle_area(Vec3::ZERO, Vec3::X * 4.0, Vec3::Y * 3.0) - 6.0).abs() < 1e-6);
        assert_eq!(barycentric(point, a, a, a), Vec3::X);
        let (a2, b2, c2) = (Vec2::ZERO, Vec2::new(4.0, 0.0), Vec2::new(0.0, 4.0));
        assert!(close(
            barycentric_2d(Vec2::new(1.0, 2.0), a2, b2, c2),
            Vec3::new(0.25, 0.25, 0.5)
        ));
        assert!(point_in_triangle_2d(Vec2::new(1.0, 1.0), a2, b2, c2));
        assert!(
            point_in_triangle_2d(Vec2::new(1.0, 1.0), a2, c2, b2),
            "either winding"
        );
        assert!(!point_in_triangle_2d(Vec2::new(3.0, 3.0), a2, b2, c2));
    }
}
