//! Closest-point and ray kernels: the inner steps of collision detection,
//! navigation and picking.
//!
//! # How they stay exact
//!
//! Every kernel subtracts its points and forms its dot and cross products on
//! raw integers at full width, where they are exact. Region tests — which
//! side of an edge, which feature is nearest, whether a ray passes inside a
//! triangle — are therefore decided by the true sign, not by a rounded one.
//! The only rounding is the final division that produces a parameter or a
//! point.
//!
//! Two consequences a caller can rely on:
//!
//! - **Ray–triangle is watertight** for coordinates within ±2³⁹ raw
//!   (8.4 million units): a ray that passes exactly through an edge or a
//!   vertex shared by two triangles hits at least one of them. Beyond that the
//!   vectors are scaled down per triangle and a ray through a shared edge can
//!   miss both.
//! - **Points are not quantised by their parameter.** A closest point on a
//!   kilometre-long segment is accurate to a raw unit, not to a 65 536th of
//!   the segment: parameters are carried at 62 bits until the point is formed.
//!
//! Parameters returned as [`Fixed`] are rounded copies for the caller's
//! convenience; recomputing a point from one loses that precision.
//!
//! All rays take a `max_t` and treat their shapes as **solid**: a ray that
//! starts inside reports a hit at zero.
//!
//! # Example
//!
//! ```
//! use renew_fixed::geometry::{closest_point_on_triangle, ray_triangle};
//! use renew_fixed::{Fixed, Ray3, Vec3};
//!
//! let (a, b, c) = (
//!     Vec3::from_ints(0, 0, 0),
//!     Vec3::from_ints(4, 0, 0),
//!     Vec3::from_ints(0, 4, 0),
//! );
//!
//! // Straight down onto the triangle from five units above it.
//! let ray = Ray3::new(Vec3::from_ints(1, 1, 5), Vec3::from_ints(0, 0, -1));
//! let (t, weights) = ray_triangle(&ray, a, b, c, Fixed::from_int(100)).unwrap();
//! assert_eq!(t, Fixed::from_int(5));
//! assert_eq!(ray.at(t), Vec3::from_ints(1, 1, 0));
//! assert_eq!(weights[0] + weights[1] + weights[2], Fixed::ONE);
//!
//! // The nearest point to something off one corner is that corner.
//! let (nearest, _) = closest_point_on_triangle(Vec3::from_ints(9, -2, 1), a, b, c);
//! assert_eq!(nearest, b);
//! ```

use crate::raw::{
    ONE_Q62, Raw3, along, cross, dot, excess, fixed, fraction_q62, q62_to_fixed, ratio_q16,
    ratio_shifted, raw, shr, sub, vec,
};
use crate::{Aabb3, Fixed, Ray2, Ray3, Vec2, Vec3, Wide};

/// The point of segment `a`–`b` nearest to `p`, and its parameter in
/// `[0, 1]` (0 at `a`). A zero-length segment answers `(a, 0)`.
#[must_use]
pub fn closest_point_on_segment(p: Vec3, a: Vec3, b: Vec3) -> (Vec3, Fixed) {
    let start = raw(a);
    let (edge, to_point) = (sub(raw(b), start), sub(raw(p), start));
    let shift = excess(&[edge, to_point], 62);
    let (scaled_edge, scaled_point) = (shr(edge, shift), shr(to_point, shift));
    let fraction = fraction_q62(
        dot(scaled_point, scaled_edge),
        dot(scaled_edge, scaled_edge),
    );
    (vec(along(start, edge, fraction)), q62_to_fixed(fraction))
}

/// The nearest pair of points between segments `a0`–`a1` and `b0`–`b1`:
/// `(on_a, on_b, s, t)` with `s` and `t` the parameters in `[0, 1]`.
///
/// Parallel segments have many nearest pairs; the one returned starts from
/// `a0`'s end. Zero-length segments are handled as points.
#[must_use]
pub fn closest_points_on_segments(
    a0: Vec3,
    a1: Vec3,
    b0: Vec3,
    b1: Vec3,
) -> (Vec3, Vec3, Fixed, Fixed) {
    let (start_a, start_b) = (raw(a0), raw(b0));
    let (edge_a, edge_b) = (sub(raw(a1), start_a), sub(raw(b1), start_b));
    let between = sub(start_a, start_b);
    // Thirty-bit vectors keep every product of two dot products under 2^125.
    let shift = excess(&[edge_a, edge_b, between], 30);
    let (dir_a, dir_b, gap) = (shr(edge_a, shift), shr(edge_b, shift), shr(between, shift));
    let (len_a, len_b) = (dot(dir_a, dir_a), dot(dir_b, dir_b));
    let (gap_on_b, gap_on_a) = (dot(dir_b, gap), dot(dir_a, gap));

    let (on_a, on_b) = if len_a == 0 && len_b == 0 {
        (0, 0)
    } else if len_a == 0 {
        (0, fraction_q62(gap_on_b, len_b))
    } else if len_b == 0 {
        (fraction_q62(-gap_on_a, len_a), 0)
    } else {
        let alignment = dot(dir_a, dir_b);
        // Zero exactly when the segments are parallel.
        let denominator = len_a * len_b - alignment * alignment;
        let first = if denominator > 0 {
            fraction_q62(alignment * gap_on_b - gap_on_a * len_b, denominator)
        } else {
            0
        };
        // The point on B nearest to that point on A — and if it falls off
        // either end of B, the point on A nearest to that end.
        let numerator = crate::numeric::round_shift_by(alignment * first, 62) + gap_on_b;
        if numerator <= 0 {
            (fraction_q62(-gap_on_a, len_a), 0)
        } else if numerator >= len_b {
            (fraction_q62(alignment - gap_on_a, len_a), ONE_Q62)
        } else {
            (first, fraction_q62(numerator, len_b))
        }
    };
    (
        vec(along(start_a, edge_a, on_a)),
        vec(along(start_b, edge_b, on_b)),
        q62_to_fixed(on_a),
        q62_to_fixed(on_b),
    )
}

/// The point of triangle `a b c` nearest to `p`, and its barycentric
/// weights `[wa, wb, wc]` (non-negative, summing to one).
///
/// Decided by which vertex, edge or face region `p` lies over, with the
/// region tests exact. A degenerate triangle (collinear or coincident
/// corners) is treated as the segments it collapses to.
#[must_use]
#[expect(
    clippy::similar_names,
    reason = "the edges and regions are named for the corners they belong to"
)]
pub fn closest_point_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [Fixed; 3]) {
    let (corner_a, corner_b, corner_c) = (raw(a), raw(b), raw(c));
    let (edge_ab, edge_ac) = (sub(corner_b, corner_a), sub(corner_c, corner_a));
    let to_p = sub(raw(p), corner_a);
    let shift = excess(&[edge_ab, edge_ac, to_p], 30);
    let (ab, ac, ap) = (shr(edge_ab, shift), shr(edge_ac, shift), shr(to_p, shift));
    let weights = |towards_b: i128, towards_c: i128| {
        split_weights(q62_to_fixed(towards_b), q62_to_fixed(towards_c))
    };

    // Vertex A.
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0 && d2 <= 0 {
        return (a, weights(0, 0));
    }
    // Vertex B.
    let bp = sub(ap, ab);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0 && d4 <= d3 {
        return (b, weights(ONE_Q62, 0));
    }
    // Edge AB. `d1 − d3` is |AB|²: an edge of no length is no edge, and
    // would otherwise claim every point over its one corner.
    let area_c = d1 * d4 - d3 * d2;
    if area_c <= 0 && d1 >= 0 && d3 <= 0 && d1 > d3 {
        let fraction = fraction_q62(d1, d1 - d3);
        return (
            vec(along(corner_a, edge_ab, fraction)),
            weights(fraction, 0),
        );
    }
    // Vertex C.
    let cp = sub(ap, ac);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0 && d5 <= d6 {
        return (c, weights(0, ONE_Q62));
    }
    // Edge AC.
    let area_b = d5 * d2 - d1 * d6;
    if area_b <= 0 && d2 >= 0 && d6 <= 0 {
        let fraction = fraction_q62(d2, d2 - d6);
        return (
            vec(along(corner_a, edge_ac, fraction)),
            weights(0, fraction),
        );
    }
    // Edge BC.
    let area_a = d3 * d6 - d5 * d4;
    if area_a <= 0 && d4 - d3 >= 0 && d5 - d6 >= 0 {
        let fraction = fraction_q62(d4 - d3, (d4 - d3) + (d5 - d6));
        return (
            vec(along(corner_b, sub(corner_c, corner_b), fraction)),
            weights(ONE_Q62 - fraction, fraction),
        );
    }
    // The face.
    let denominator = area_a + area_b + area_c;
    if denominator > 0 {
        let towards_b = fraction_q62(area_b, denominator);
        let towards_c = fraction_q62(area_c, denominator);
        let on_ab = along(corner_a, edge_ab, towards_b);
        return (
            vec(along(on_ab, edge_ac, towards_c)),
            weights(towards_b, towards_c),
        );
    }
    // No area: the nearest point of the three edges.
    let (on_ab, t_ab) = closest_point_on_segment(p, a, b);
    let (on_bc, t_bc) = closest_point_on_segment(p, b, c);
    let (on_ca, t_ca) = closest_point_on_segment(p, c, a);
    let distance = |candidate: Vec3| (candidate - p).length_squared_wide();
    let (best_ab, best_bc, best_ca) = (distance(on_ab), distance(on_bc), distance(on_ca));
    if best_ab <= best_bc && best_ab <= best_ca {
        (on_ab, [Fixed::ONE - t_ab, t_ab, Fixed::ZERO])
    } else if best_bc <= best_ca {
        (on_bc, [Fixed::ZERO, Fixed::ONE - t_bc, t_bc])
    } else {
        (on_ca, [t_ca, Fixed::ZERO, Fixed::ONE - t_ca])
    }
}

/// The barycentric weights `[wa, wb, wc]` of `p` with respect to triangle
/// `a b c`: `p ≈ wa·a + wb·b + wc·c` with the weights summing to one.
///
/// `p` is projected onto the triangle's plane first; weights outside
/// `[0, 1]` mean it lies outside the triangle. `None` for a triangle with
/// no area.
#[must_use]
pub fn barycentric(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<[Fixed; 3]> {
    let corner = raw(a);
    let (edge_b, edge_c, to_p) = (
        sub(raw(b), corner),
        sub(raw(c), corner),
        sub(raw(p), corner),
    );
    let shift = excess(&[edge_b, edge_c, to_p], 30);
    let (edge_b, edge_c, to_p) = (shr(edge_b, shift), shr(edge_c, shift), shr(to_p, shift));
    let (bb, bc, cc) = (
        dot(edge_b, edge_b),
        dot(edge_b, edge_c),
        dot(edge_c, edge_c),
    );
    let (pb, pc) = (dot(to_p, edge_b), dot(to_p, edge_c));
    let denominator = bb * cc - bc * bc;
    if denominator <= 0 {
        return None;
    }
    let wb = fixed(ratio_q16(cc * pb - bc * pc, denominator));
    let wc = fixed(ratio_q16(bb * pc - bc * pb, denominator));
    Some([Fixed::ONE - wb - wc, wb, wc])
}

/// The unit normal of triangle `a b c`, facing the side from which the
/// corners appear counter-clockwise. `None` for a triangle with no area.
///
/// The cross product is taken exactly and normalised from full width, so a
/// millimetre-sized triangle has as good a normal as a metre-sized one.
#[must_use]
pub fn triangle_normal(a: Vec3, b: Vec3, c: Vec3) -> Option<Vec3> {
    crate::shapes::unit_normal(a, b, c)
}

/// Where a ray crosses triangle `a b c`: its parameter `t` in `[0, max_t]`
/// and the barycentric weights `[wa, wb, wc]` of the crossing. Two-sided.
/// `None` for a miss, or for a ray lying in the triangle's plane.
///
/// **Watertight** while the ray and the triangle are within ±2³⁹ raw
/// (8.4 million units) of the origin: the inside test is exact, edges and
/// corners included, so a ray cannot slip between two triangles that share
/// an edge. Further out the operands are scaled down per triangle and that
/// guarantee lapses.
#[must_use]
pub fn ray_triangle(
    ray: &Ray3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
    max_t: Fixed,
) -> Option<(Fixed, [Fixed; 3])> {
    let corner = raw(a);
    let direction = raw(ray.direction);
    let (edge_b, edge_c) = (sub(raw(b), corner), sub(raw(c), corner));
    let offset = sub(raw(ray.origin), corner);
    // Forty-bit vectors keep each scalar triple product under 2^123. The
    // direction is scaled separately from the positions so that a unit
    // direction keeps all of its bits beside a very large triangle.
    let direction_shift = excess(&[direction], 40);
    let position_shift = excess(&[edge_b, edge_c, offset], 40);
    let direction = shr(direction, direction_shift);
    let (edge_b, edge_c, offset) = (
        shr(edge_b, position_shift),
        shr(edge_c, position_shift),
        shr(offset, position_shift),
    );

    let across = cross(direction, edge_c);
    let determinant = dot(edge_b, across);
    if determinant == 0 {
        return None;
    }
    let sign = determinant.signum();
    let determinant = determinant.abs();
    let towards_b = sign * dot(offset, across);
    if towards_b < 0 || towards_b > determinant {
        return None;
    }
    let around = cross(offset, edge_b);
    let towards_c = sign * dot(direction, around);
    if towards_c < 0 || towards_b + towards_c > determinant {
        return None;
    }
    let distance = sign * dot(edge_c, around);
    if distance < 0 {
        return None;
    }
    let t = fixed(ratio_shifted(
        distance,
        determinant,
        16 + shift_difference(position_shift, direction_shift),
    ));
    if t > max_t {
        return None;
    }
    let wb = fixed(ratio_q16(towards_b, determinant));
    let wc = fixed(ratio_q16(towards_c, determinant));
    Some((t, split_weights(wb, wc)))
}

/// Barycentric weights `[wa, wb, wc]` from the two that were computed, for a
/// point known to be inside: non-negative and summing to exactly one.
///
/// Each of the two is rounded on its own, so on the edge opposite `a` they
/// can come to one raw unit more than one between them. The excess is taken
/// back off the last, rather than left as a negative first weight.
fn split_weights(wb: Fixed, wc: Fixed) -> [Fixed; 3] {
    let wc = wc.min(Fixed::ONE - wb);
    [Fixed::ONE - wb - wc, wb, wc]
}

/// `positions − directions` as a signed shift: what a parameter computed
/// from separately scaled positions and directions is multiplied back by.
fn shift_difference(positions: u32, directions: u32) -> i32 {
    // Both are at most 128.
    i32::try_from(positions).unwrap_or(i32::MAX) - i32::try_from(directions).unwrap_or(i32::MAX)
}

/// Where a ray enters a solid sphere: its parameter in `[0, max_t]`, zero
/// when the origin is inside. `None` for a miss.
#[must_use]
pub fn ray_sphere(ray: &Ray3, center: Vec3, radius: Fixed, max_t: Fixed) -> Option<Fixed> {
    if max_t < Fixed::ZERO {
        return None;
    }
    let direction = raw(ray.direction);
    let offset = sub(raw(ray.origin), raw(center));
    let radius = i128::from(radius.to_bits().max(0));
    // Thirty-bit vectors keep b² and a·c under 2^124.
    let direction_shift = excess(&[direction], 30);
    let position_shift = excess(&[offset, [radius, 0, 0]], 30);
    let direction = shr(direction, direction_shift);
    let offset = shr(offset, position_shift);
    let radius = radius >> position_shift;

    // |o + t·d − c|² = r²  ⇒  speed·t² + 2·closing·t + outside = 0.
    let speed = dot(direction, direction);
    let closing = dot(offset, direction);
    let outside = dot(offset, offset) - radius * radius;
    if outside <= 0 {
        return Some(Fixed::ZERO);
    }
    if speed == 0 || closing >= 0 {
        return None;
    }
    let discriminant = closing * closing - speed * outside;
    if discriminant < 0 {
        return None;
    }
    let t = fixed(ratio_shifted(
        -closing - root(discriminant),
        speed,
        16 + shift_difference(position_shift, direction_shift),
    ));
    (t <= max_t).then_some(t)
}

/// The floor of the square root of a non-negative value.
fn root(value: i128) -> i128 {
    i128::try_from(value.unsigned_abs().isqrt()).unwrap_or(i128::MAX)
}

/// The earlier of two optional hits.
fn earlier(first: Option<Fixed>, second: Option<Fixed>) -> Option<Fixed> {
    match (first, second) {
        (Some(one), Some(other)) => Some(one.min(other)),
        (one, other) => one.or(other),
    }
}

/// Where a ray enters a solid capsule — every point within `radius` of the
/// segment `a`–`b`: its parameter in `[0, max_t]`, zero when the origin is
/// inside. `None` for a miss.
#[must_use]
pub fn ray_capsule(ray: &Ray3, a: Vec3, b: Vec3, radius: Fixed, max_t: Fixed) -> Option<Fixed> {
    if max_t < Fixed::ZERO {
        return None;
    }
    // A capsule is two spheres and the cylinder between them, and the first
    // hit of a union is the earliest first hit of its parts. The cylinder's
    // flat ends lie inside the spheres, so only its side needs testing.
    let ends = earlier(
        ray_sphere(ray, a, radius, max_t),
        ray_sphere(ray, b, radius, max_t),
    );
    earlier(ends, ray_cylinder_side(ray, a, b, radius, max_t))
}

/// Where a ray enters the curved side of the cylinder of `radius` about
/// segment `a`–`b`, between the two end planes. Zero when the origin is
/// inside that slab of the cylinder.
fn ray_cylinder_side(ray: &Ray3, a: Vec3, b: Vec3, radius: Fixed, max_t: Fixed) -> Option<Fixed> {
    let start = raw(a);
    let direction = raw(ray.direction);
    let (axis, offset) = (sub(raw(b), start), sub(raw(ray.origin), start));
    let radius = i128::from(radius.to_bits().max(0));
    let direction_shift = excess(&[direction], 30);
    let position_shift = excess(&[axis, offset, [radius, 0, 0]], 30);
    let direction = shr(direction, direction_shift);
    let (axis, offset) = (shr(axis, position_shift), shr(offset, position_shift));
    let radius = radius >> position_shift;

    let axis_length = dot(axis, axis);
    if axis_length == 0 {
        return None;
    }
    let (offset_on_axis, direction_on_axis) = (dot(offset, axis), dot(direction, axis));
    let outside = dot(offset, offset) - radius * radius;
    // The squared distance from the axis, scaled by |axis|², as a quadratic
    // in t: speed·t² + 2·closing·t + clearance.
    let speed = axis_length * dot(direction, direction) - direction_on_axis * direction_on_axis;
    let closing = axis_length * dot(offset, direction) - direction_on_axis * offset_on_axis;
    let clearance = axis_length * outside - offset_on_axis * offset_on_axis;
    if clearance <= 0 && offset_on_axis >= 0 && offset_on_axis <= axis_length {
        return Some(Fixed::ZERO);
    }
    // The three coefficients are products of two 62-bit sums; their own
    // products would not fit, and a quadratic keeps its roots when all three
    // are scaled together.
    let largest = speed
        .unsigned_abs()
        .max(closing.unsigned_abs())
        .max(clearance.unsigned_abs());
    let scale = (128 - largest.leading_zeros()).saturating_sub(62);
    let (speed, closing, clearance) = (speed >> scale, closing >> scale, clearance >> scale);
    if speed <= 0 || closing >= 0 {
        // Parallel to the axis, or moving away from it while outside.
        return None;
    }
    let discriminant = closing * closing - speed * clearance;
    if discriminant < 0 {
        return None;
    }
    let distance = -closing - root(discriminant);
    if distance < 0 {
        return None;
    }
    // Along the axis the hit is at (offset + t·direction)·axis / |axis|²,
    // which must be in [0, 1]; multiplied through by `speed`.
    let along_axis = offset_on_axis * speed + distance * direction_on_axis;
    if along_axis < 0 || along_axis > axis_length * speed {
        return None;
    }
    let t = fixed(ratio_shifted(
        distance,
        speed,
        16 + shift_difference(position_shift, direction_shift),
    ));
    (t <= max_t).then_some(t)
}

/// Where a ray first touches a box. See [`Aabb3::ray_cast`].
#[must_use]
pub fn ray_aabb(ray: &Ray3, aabb: &Aabb3, max_t: Fixed) -> Option<Fixed> {
    aabb.ray_cast(ray, max_t)
}

/// The point of a box nearest to `p`. See [`Aabb3::closest_point`].
#[must_use]
pub const fn closest_point_on_aabb(p: Vec3, aabb: &Aabb3) -> Vec3 {
    aabb.closest_point(p)
}

/// A 2D point as raw patterns with a zero third coordinate.
fn raw2(v: Vec2) -> Raw3 {
    [i128::from(v.x.to_bits()), i128::from(v.y.to_bits()), 0]
}

/// The 2D cross product of two raw vectors.
const fn cross2(a: Raw3, b: Raw3) -> i128 {
    a[0] * b[1] - a[1] * b[0]
}

/// The point of 2D segment `a`–`b` nearest to `p`, and its parameter in
/// `[0, 1]`.
#[must_use]
pub fn closest_point_on_segment_2d(p: Vec2, a: Vec2, b: Vec2) -> (Vec2, Fixed) {
    let start = raw2(a);
    let (edge, to_point) = (sub(raw2(b), start), sub(raw2(p), start));
    let shift = excess(&[edge, to_point], 62);
    let (scaled_edge, scaled_point) = (shr(edge, shift), shr(to_point, shift));
    let fraction = fraction_q62(
        dot(scaled_point, scaled_edge),
        dot(scaled_edge, scaled_edge),
    );
    let point = along(start, edge, fraction);
    (
        Vec2::new(fixed(point[0]), fixed(point[1])),
        q62_to_fixed(fraction),
    )
}

/// Which way the path `a → b → c` turns: `1` counter-clockwise, `-1`
/// clockwise, `0` for collinear points.
///
/// **Exact** for any coordinates a world reaches (differences below 2⁴⁵
/// units): the sign is that of an integer determinant, never of a rounded
/// one, so three points cannot be reported as turning both ways by two
/// different call orders.
#[must_use]
pub fn orient_2d(a: Vec2, b: Vec2, c: Vec2) -> i32 {
    let origin = raw2(a);
    let (ab, ac) = (sub(raw2(b), origin), sub(raw2(c), origin));
    let shift = excess(&[ab, ac], 62);
    let turn = cross2(shr(ab, shift), shr(ac, shift));
    i32::from(turn > 0) - i32::from(turn < 0)
}

/// Whether `p` is inside or on the boundary of 2D triangle `a b c`, for
/// either winding. Exact, like [`orient_2d`].
#[must_use]
pub fn point_in_triangle_2d(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let (first, second, third) = (orient_2d(a, b, p), orient_2d(b, c, p), orient_2d(c, a, p));
    let any_left = first > 0 || second > 0 || third > 0;
    let any_right = first < 0 || second < 0 || third < 0;
    !(any_left && any_right)
}

/// Where 2D segments `a0`–`a1` and `b0`–`b1` cross: the parameters
/// `(s, t)` along each, both in `[0, 1]`. Touching at an end counts.
/// `None` when they miss, and when they are parallel (collinear overlap
/// included — there is no single crossing to report). A segment of zero
/// length is a point: it crosses the other where it lies on it, with its own
/// parameter zero.
#[must_use]
pub fn segment_intersection_2d(a0: Vec2, a1: Vec2, b0: Vec2, b1: Vec2) -> Option<(Fixed, Fixed)> {
    let (on_a, on_b) = segment_crossing_q62(a0, a1, b0, b1)?;
    Some((q62_to_fixed(on_a), q62_to_fixed(on_b)))
}

/// The point where 2D segments `a0`–`a1` and `b0`–`b1` cross, formed from
/// the full-precision parameter. `None` as for [`segment_intersection_2d`].
#[must_use]
pub fn segment_intersection_point_2d(a0: Vec2, a1: Vec2, b0: Vec2, b1: Vec2) -> Option<Vec2> {
    let (on_a, _) = segment_crossing_q62(a0, a1, b0, b1)?;
    let start = raw2(a0);
    let point = along(start, sub(raw2(a1), start), on_a);
    Some(Vec2::new(fixed(point[0]), fixed(point[1])))
}

/// The crossing parameters of two 2D segments, in Q62.
fn segment_crossing_q62(a0: Vec2, a1: Vec2, b0: Vec2, b1: Vec2) -> Option<(i128, i128)> {
    let (start_a, start_b) = (raw2(a0), raw2(b0));
    let (edge_a, edge_b) = (sub(raw2(a1), start_a), sub(raw2(b1), start_b));
    let between = sub(start_b, start_a);
    let shift = excess(&[edge_a, edge_b, between], 62);
    let (edge_a, edge_b, between) = (shr(edge_a, shift), shr(edge_b, shift), shr(between, shift));
    let denominator = cross2(edge_a, edge_b);
    if denominator == 0 {
        return point_crossing_q62(edge_a, edge_b, between);
    }
    let sign = denominator.signum();
    let denominator = denominator.abs();
    let on_a = sign * cross2(between, edge_b);
    let on_b = sign * cross2(between, edge_a);
    if on_a < 0 || on_a > denominator || on_b < 0 || on_b > denominator {
        return None;
    }
    Some((
        fraction_q62(on_a, denominator),
        fraction_q62(on_b, denominator),
    ))
}

/// The crossing of two segments when one or both has no length: a point
/// crosses a segment it lies on (its own parameter is zero), and two points
/// cross when they coincide. Two parallel segments with length do not cross.
fn point_crossing_q62(edge_a: Raw3, edge_b: Raw3, between: Raw3) -> Option<(i128, i128)> {
    let (a_point, b_point) = (edge_a == [0, 0, 0], edge_b == [0, 0, 0]);
    // Where a point sits along a segment, if it lies on it.
    let on_segment = |offset: Raw3, edge: Raw3| -> Option<i128> {
        if cross2(offset, edge) != 0 {
            return None;
        }
        let along = offset[0] * edge[0] + offset[1] * edge[1];
        let squared = edge[0] * edge[0] + edge[1] * edge[1];
        (0..=squared)
            .contains(&along)
            .then(|| fraction_q62(along, squared))
    };
    match (a_point, b_point) {
        (true, true) => (between == [0, 0, 0]).then_some((0, 0)),
        // a0 on b: the offset from b0 to a0 is −between.
        (true, false) => on_segment(between.map(|c| -c), edge_b).map(|t| (0, t)),
        (false, true) => on_segment(between, edge_a).map(|s| (s, 0)),
        (false, false) => None,
    }
}

/// A planar ray lifted into the z = 0 plane.
fn lifted(ray: &Ray2) -> Ray3 {
    Ray3::new(
        ray.origin.extend(Fixed::ZERO),
        ray.direction.extend(Fixed::ZERO),
    )
}

/// Where a 2D ray enters a solid circle: its parameter in `[0, max_t]`, zero
/// when the origin is inside. `None` for a miss.
#[must_use]
pub fn ray_circle(ray: &Ray2, center: Vec2, radius: Fixed, max_t: Fixed) -> Option<Fixed> {
    ray_sphere(&lifted(ray), center.extend(Fixed::ZERO), radius, max_t)
}

/// Where a 2D ray enters a solid capsule — every point within `radius` of
/// segment `a`–`b`: its parameter in `[0, max_t]`, zero when the origin is
/// inside. `None` for a miss.
#[must_use]
pub fn ray_capsule_2d(ray: &Ray2, a: Vec2, b: Vec2, radius: Fixed, max_t: Fixed) -> Option<Fixed> {
    ray_capsule(
        &lifted(ray),
        a.extend(Fixed::ZERO),
        b.extend(Fixed::ZERO),
        radius,
        max_t,
    )
}

/// Where a 2D ray crosses segment `a`–`b`: its parameter in `[0, max_t]`.
/// Touching either end counts. `None` for a miss, and for a ray parallel to
/// the segment (lying along it included).
#[must_use]
pub fn ray_segment_2d(ray: &Ray2, a: Vec2, b: Vec2, max_t: Fixed) -> Option<Fixed> {
    let origin = raw2(ray.origin);
    let (direction, edge) = (raw2(ray.direction), sub(raw2(b), raw2(a)));
    let between = sub(raw2(a), origin);
    let shift = excess(&[direction, edge, between], 62);
    let (direction, edge, between) = (shr(direction, shift), shr(edge, shift), shr(between, shift));
    let denominator = cross2(direction, edge);
    if denominator == 0 {
        return None;
    }
    let sign = denominator.signum();
    let denominator = denominator.abs();
    let along_ray = sign * cross2(between, edge);
    let along_edge = sign * cross2(between, direction);
    if along_ray < 0 || along_edge < 0 || along_edge > denominator {
        return None;
    }
    let t = fixed(ratio_q16(along_ray, denominator));
    (t <= max_t).then_some(t)
}

/// Whether `p` is inside or on the boundary of a simple polygon given by its
/// corners in order, for either winding and for concave shapes. Exact, like
/// [`orient_2d`]. Fewer than three corners contain nothing.
#[must_use]
pub fn point_in_polygon_2d(p: Vec2, polygon: &[Vec2]) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = polygon[polygon.len() - 1];
    for &current in polygon {
        let side = orient_2d(previous, current, p);
        if side == 0
            && p.x >= previous.x.min(current.x)
            && p.x <= previous.x.max(current.x)
            && p.y >= previous.y.min(current.y)
            && p.y <= previous.y.max(current.y)
        {
            return true;
        }
        // A ray from `p` towards +x crosses this edge when the edge spans
        // p's height and p is on the side of it that faces −x.
        if (previous.y > p.y) != (current.y > p.y) && (current.y > previous.y) == (side > 0) {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

/// The signed area of a simple polygon given by its corners in order:
/// positive when they run counter-clockwise. Summed exactly and rounded once;
/// saturating.
#[must_use]
pub fn polygon_area_2d(polygon: &[Vec2]) -> Fixed {
    let Some(&anchor) = polygon.first() else {
        return Fixed::ZERO;
    };
    // The shoelace sum taken about the first corner, which keeps the terms
    // the size of the polygon rather than of its distance from the origin.
    let mut doubled = Wide::ZERO;
    for pair in polygon.windows(2) {
        doubled = doubled + (pair[0] - anchor).cross_wide(pair[1] - anchor);
    }
    fixed(crate::numeric::round_shift_by(doubled.to_bits(), 17))
}
