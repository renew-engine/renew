//! The geometry kernels against independent double-precision references,
//! over a few thousand generated cases each.
//!
//! **This file uses floating point deliberately.** The kernels are integer
//! code with region logic that a handful of hand-worked cases cannot cover;
//! the references here are the textbook formulas written the plain way in
//! `f64`, sharing nothing with the code under test but the problem. Where a
//! closest point is not unique the comparison is on the distance.
//!
//! The cases come from a fixed linear congruential sequence, so a failure
//! reproduces.

use renew_fixed::geometry::{
    barycentric, closest_point_on_segment, closest_point_on_triangle, closest_points_on_segments,
    point_in_polygon_2d, ray_capsule, ray_segment_2d, ray_sphere, ray_triangle,
    segment_intersection_point_2d,
};
use renew_fixed::{Aabb3, Fixed, Ray2, Ray3, Vec2, Vec3};

type V = [f64; 3];

/// A fixed pseudo-random sequence.
struct Sequence(u64);

impl Sequence {
    /// The next value in `[-range, range]` raw units.
    fn raw(&mut self, range: i64) -> i64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let span = (2 * range + 1).unsigned_abs();
        ((self.0 >> 33) % span).cast_signed() - range
    }

    /// A vector with components within `units` of zero, on a coarse lattice
    /// some of the time so that exact coincidences and degeneracies occur.
    fn vec3(&mut self, units: i64) -> Vec3 {
        let coarse = self.raw(3) == 0;
        let mut component = || {
            let raw = self.raw(units << 16);
            Fixed::from_bits(if coarse { (raw >> 16) << 16 } else { raw })
        };
        Vec3::new(component(), component(), component())
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "raw patterns here are far below 2^53"
)]
fn real(v: Vec3) -> V {
    [
        v.x.to_bits() as f64 / 65536.0,
        v.y.to_bits() as f64 / 65536.0,
        v.z.to_bits() as f64 / 65536.0,
    ]
}

#[expect(
    clippy::cast_precision_loss,
    reason = "raw patterns here are far below 2^53"
)]
fn scalar(value: Fixed) -> f64 {
    value.to_bits() as f64 / 65536.0
}

fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add_scaled(a: V, b: V, t: f64) -> V {
    [a[0] + b[0] * t, a[1] + b[1] * t, a[2] + b[2] * t]
}

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[expect(
    clippy::disallowed_methods,
    reason = "the reference is double precision"
)]
fn length(a: V) -> f64 {
    dot(a, a).sqrt()
}

/// The distance from a point to a segment, the plain way.
fn point_segment(p: V, a: V, b: V) -> f64 {
    let edge = sub(b, a);
    let squared = dot(edge, edge);
    let t = if squared == 0.0 {
        0.0
    } else {
        (dot(sub(p, a), edge) / squared).clamp(0.0, 1.0)
    };
    length(sub(p, add_scaled(a, edge, t)))
}

/// The distance from a point to a triangle: over the face if the projection
/// is inside, otherwise the nearest edge.
fn point_triangle(p: V, a: V, b: V, c: V) -> f64 {
    let mut best = point_segment(p, a, b)
        .min(point_segment(p, b, c))
        .min(point_segment(p, c, a));
    let normal = cross(sub(b, a), sub(c, a));
    let area = dot(normal, normal);
    if area > 0.0 {
        let offset = dot(sub(p, a), normal) / area;
        let foot = add_scaled(p, normal, -offset);
        let inside = dot(cross(sub(b, a), sub(foot, a)), normal) >= 0.0
            && dot(cross(sub(c, b), sub(foot, b)), normal) >= 0.0
            && dot(cross(sub(a, c), sub(foot, c)), normal) >= 0.0;
        if inside {
            best = best.min(length(sub(p, foot)));
        }
    }
    best
}

/// The distance between two segments by dense sampling of one against the
/// exact point-segment distance to the other: crude, independent, and good
/// to the sampling step.
fn segment_segment(a0: V, a1: V, b0: V, b1: V) -> f64 {
    let mut best = f64::MAX;
    let steps = 2000;
    for step in 0..=steps {
        let t = f64::from(step) / f64::from(steps);
        best = best.min(point_segment(add_scaled(a0, sub(a1, a0), t), b0, b1));
        best = best.min(point_segment(add_scaled(b0, sub(b1, b0), t), a0, a1));
    }
    best
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "points and parameters keep the names the formulas give them"
)]
fn closest_points_match_the_plain_formulas() {
    let mut sequence = Sequence(0x5eed);
    for case in 0..3000 {
        let (p, a, b, c) = (
            sequence.vec3(40),
            sequence.vec3(40),
            sequence.vec3(40),
            sequence.vec3(40),
        );
        let (rp, ra, rb, rc) = (real(p), real(a), real(b), real(c));

        let (on_segment, t) = closest_point_on_segment(p, a, b);
        let got = length(sub(rp, real(on_segment)));
        let want = point_segment(rp, ra, rb);
        assert!(
            (got - want).abs() < 1.0e-4,
            "case {case}: segment {got} vs {want}"
        );
        assert!((0.0..=1.0).contains(&scalar(t)));

        let (on_triangle, weights) = closest_point_on_triangle(p, a, b, c);
        let got = length(sub(rp, real(on_triangle)));
        let want = point_triangle(rp, ra, rb, rc);
        assert!(
            (got - want).abs() < 2.0e-4,
            "case {case}: triangle {got} vs {want}"
        );
        assert_eq!(weights[0] + weights[1] + weights[2], Fixed::ONE);
        assert!(weights.iter().all(|weight| *weight >= Fixed::ZERO));
        // The weights rebuild the point (to their own sixteen bits, times
        // the size of the triangle).
        let rebuilt = add_scaled(
            add_scaled(
                add_scaled([0.0; 3], ra, scalar(weights[0])),
                rb,
                scalar(weights[1]),
            ),
            rc,
            scalar(weights[2]),
        );
        assert!(
            length(sub(rebuilt, real(on_triangle))) < 2.0e-3,
            "case {case}: weights"
        );

        if let Some(weights) = barycentric(p, a, b, c) {
            let normal = cross(sub(rb, ra), sub(rc, ra));
            let area = dot(normal, normal);
            // Skip slivers, where a sixteen-bit weight cannot say much.
            if area > 1.0 {
                let want = dot(cross(sub(rb, ra), sub(rp, ra)), normal) / area;
                assert!(
                    (scalar(weights[2]) - want).abs() < 1.0e-3,
                    "case {case}: barycentric"
                );
            }
        }
    }

    for case in 0..400 {
        let (a0, a1, b0, b1) = (
            sequence.vec3(20),
            sequence.vec3(20),
            sequence.vec3(20),
            sequence.vec3(20),
        );
        let (on_a, on_b, s, t) = closest_points_on_segments(a0, a1, b0, b1);
        let got = length(sub(real(on_a), real(on_b)));
        let want = segment_segment(real(a0), real(a1), real(b0), real(b1));
        // The sampled reference can only overestimate, by up to its step.
        assert!(
            got <= want + 1.0e-4,
            "case {case}: {got} is not the least ({want})"
        );
        assert!(
            got >= want - 0.03,
            "case {case}: {got} is below the sampled {want}"
        );
        // The returned points are where the returned parameters say.
        let from_s = add_scaled(real(a0), sub(real(a1), real(a0)), scalar(s));
        let from_t = add_scaled(real(b0), sub(real(b1), real(b0)), scalar(t));
        assert!(
            length(sub(from_s, real(on_a))) < 2.0e-3 && length(sub(from_t, real(on_b))) < 2.0e-3
        );
    }
}

/// A ray against a sphere, the plain way: the entry parameter, zero inside.
#[expect(
    clippy::disallowed_methods,
    reason = "the reference is double precision"
)]
fn reference_ray_sphere(origin: V, direction: V, center: V, radius: f64) -> Option<f64> {
    let offset = sub(origin, center);
    let outside = dot(offset, offset) - radius * radius;
    if outside <= 0.0 {
        return Some(0.0);
    }
    let speed = dot(direction, direction);
    let closing = dot(offset, direction);
    if speed == 0.0 || closing >= 0.0 {
        return None;
    }
    let discriminant = closing * closing - speed * outside;
    (discriminant >= 0.0).then(|| (-closing - discriminant.sqrt()) / speed)
}

/// A ray against a capsule by marching: the first sample within the radius
/// of the segment, refined by bisection.
fn reference_ray_capsule(
    origin: V,
    direction: V,
    a: V,
    b: V,
    radius: f64,
    max_t: f64,
) -> Option<f64> {
    let inside = |t: f64| point_segment(add_scaled(origin, direction, t), a, b) <= radius;
    if inside(0.0) {
        return Some(0.0);
    }
    let steps = 4000;
    let mut previous = 0.0;
    for step in 1..=steps {
        let t = max_t * f64::from(step) / f64::from(steps);
        if inside(t) {
            let (mut low, mut high) = (previous, t);
            for _ in 0..50 {
                let middle = f64::midpoint(low, high);
                if inside(middle) {
                    high = middle;
                } else {
                    low = middle;
                }
            }
            return Some(high);
        }
        previous = t;
    }
    None
}

#[test]
#[expect(
    clippy::many_single_char_names,
    clippy::too_many_lines,
    reason = "four shapes against one stream of rays, with the names the formulas use"
)]
fn rays_match_the_plain_formulas() {
    let mut sequence = Sequence(0xca57);
    let far = Fixed::from_int(1000);
    let (mut sphere_hits, mut triangle_hits, mut capsule_hits, mut box_hits) = (0, 0, 0, 0);
    for case in 0..4000 {
        let origin = sequence.vec3(30);
        let target = sequence.vec3(8);
        let ray = Ray3::between(origin, target + sequence.vec3(4));
        let (ro, rd) = (real(ray.origin), real(ray.direction));

        // Sphere.
        let center = sequence.vec3(8);
        let radius = Fixed::from_bits(sequence.raw(5 << 16).abs());
        let got = ray_sphere(&ray, center, radius, far).map(scalar);
        let want = reference_ray_sphere(ro, rd, real(center), scalar(radius));
        match (got, want) {
            (Some(got), Some(want)) => {
                sphere_hits += 1;
                // A grazing hit moves a long way along the ray for a small
                // change in the root; allow for the direction's length.
                let slack = 2.0e-3 / length(rd).max(1.0e-3) + 2.0e-3;
                assert!(
                    (got - want).abs() < slack,
                    "case {case}: sphere {got} vs {want}"
                );
            }
            (None, None) => {}
            // Disagreement is allowed only at a graze, where the reference's
            // own discriminant is rounding noise.
            (got, want) => {
                let offset = sub(ro, real(center));
                let closing = dot(offset, rd);
                let outside = dot(offset, offset) - scalar(radius) * scalar(radius);
                let discriminant = closing * closing - dot(rd, rd) * outside;
                let scale = closing * closing + 1.0;
                assert!(
                    discriminant.abs() < 1.0e-3 * scale || want.is_some_and(|t| t > 999.9),
                    "case {case}: sphere {got:?} vs {want:?}"
                );
            }
        }

        // Triangle, against Möller–Trumbore in doubles.
        let (a, b, c) = (sequence.vec3(10), sequence.vec3(10), sequence.vec3(10));
        let (ra, rb, rc) = (real(a), real(b), real(c));
        let (edge_b, edge_c) = (sub(rb, ra), sub(rc, ra));
        let across = cross(rd, edge_c);
        let determinant = dot(edge_b, across);
        if determinant.abs() > 1.0e-3 {
            let offset = sub(ro, ra);
            let u = dot(offset, across) / determinant;
            let around = cross(offset, edge_b);
            let v = dot(rd, around) / determinant;
            let t = dot(edge_c, around) / determinant;
            let margin = 1.0e-6;
            let clearly_in = u > margin && v > margin && u + v < 1.0 - margin && t > margin;
            let clearly_out = u < -margin || v < -margin || u + v > 1.0 + margin || t < -margin;
            let got = ray_triangle(&ray, a, b, c, far);
            if clearly_in && t < 999.0 {
                triangle_hits += 1;
                let (got_t, weights) = got.expect("a clear hit");
                assert!(
                    (scalar(got_t) - t).abs() < 1.0e-4 + t * 1.0e-9,
                    "case {case}: triangle t"
                );
                assert!(
                    (scalar(weights[1]) - u).abs() < 1.0e-4
                        && (scalar(weights[2]) - v).abs() < 1.0e-4
                );
            } else if clearly_out {
                assert!(
                    got.is_none(),
                    "case {case}: triangle hit where there is none"
                );
            }
        }

        // Box, against the slab test in doubles.
        let (corner, size) = (sequence.vec3(8), sequence.vec3(6).abs());
        let bound = Aabb3::new(corner, corner + size);
        let (low, high) = (real(bound.min), real(bound.max));
        let (mut entry, mut exit, mut parallel_miss) = (0.0f64, 1000.0f64, false);
        for axis in 0..3 {
            if rd[axis] == 0.0 {
                parallel_miss |= ro[axis] < low[axis] || ro[axis] > high[axis];
            } else {
                let (t0, t1) = (
                    (low[axis] - ro[axis]) / rd[axis],
                    (high[axis] - ro[axis]) / rd[axis],
                );
                entry = entry.max(t0.min(t1));
                exit = exit.min(t0.max(t1));
            }
        }
        let got = bound.ray_cast(&ray, far).map(scalar);
        if !parallel_miss && entry <= exit - 1.0e-4 {
            box_hits += 1;
            let got = got.expect("a clear box hit");
            assert!(
                (got - entry).abs() < 1.0e-4,
                "case {case}: box {got} vs {entry}"
            );
        } else if parallel_miss || entry > exit + 1.0e-4 {
            assert!(got.is_none(), "case {case}: box hit where there is none");
        }

        // Capsule, against marching. Fewer cases: the reference is slow.
        if case % 8 == 0 {
            let (end_a, end_b) = (sequence.vec3(8), sequence.vec3(8));
            let reach = Fixed::from_int(3);
            let got = ray_capsule(&ray, end_a, end_b, radius, reach).map(scalar);
            let want = reference_ray_capsule(ro, rd, real(end_a), real(end_b), scalar(radius), 3.0);
            match (got, want) {
                (Some(got), Some(want)) => {
                    capsule_hits += 1;
                    assert!(
                        (got - want).abs() < 2.0e-3,
                        "case {case}: capsule {got} vs {want}"
                    );
                }
                (None, None) => {}
                // The march can step over a graze thinner than its step, and
                // a hit within a step of the end of the reach can fall
                // either side.
                (Some(got), None) => {
                    let depth = scalar(radius)
                        - point_segment(add_scaled(ro, rd, got + 1.0e-3), real(end_a), real(end_b));
                    assert!(
                        depth < 2.0e-2 || got > 2.99,
                        "case {case}: capsule {got} vs none"
                    );
                }
                (None, Some(want)) => {
                    assert!(want > 2.99, "case {case}: capsule missed a hit at {want}");
                }
            }
        }
    }
    // The generator has to have produced real work, or the test proves nothing.
    assert!(
        sphere_hits > 300 && triangle_hits > 100 && box_hits > 100 && capsule_hits > 30,
        "{sphere_hits} {triangle_hits} {box_hits} {capsule_hits}"
    );
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "points and parameters keep the names the formulas give them"
)]
fn planar_crossings_and_polygons_match_the_plain_formulas() {
    let mut sequence = Sequence(0xf1a7);
    let flat = |v: Vec3| Vec2::new(v.x, v.y);
    let mut crossings = 0;
    for case in 0..4000 {
        let (a0, a1, b0, b1) = (
            flat(sequence.vec3(20)),
            flat(sequence.vec3(20)),
            flat(sequence.vec3(20)),
            flat(sequence.vec3(20)),
        );
        let point = |v: Vec2| [scalar(v.x), scalar(v.y)];
        let (p, r) = (point(a0), [scalar(a1.x - a0.x), scalar(a1.y - a0.y)]);
        let (q, s) = (point(b0), [scalar(b1.x - b0.x), scalar(b1.y - b0.y)]);
        let denominator = r[0] * s[1] - r[1] * s[0];
        if denominator.abs() < 1.0e-6 {
            continue;
        }
        let between = [q[0] - p[0], q[1] - p[1]];
        let t = (between[0] * s[1] - between[1] * s[0]) / denominator;
        let u = (between[0] * r[1] - between[1] * r[0]) / denominator;
        let margin = 1.0e-9;
        let clearly_in = t > margin && t < 1.0 - margin && u > margin && u < 1.0 - margin;
        let clearly_out = t < -margin || t > 1.0 + margin || u < -margin || u > 1.0 + margin;
        let got = segment_intersection_point_2d(a0, a1, b0, b1);
        let along_ray = ray_segment_2d(&Ray2::between(a0, a1), b0, b1, Fixed::ONE);
        if clearly_in {
            crossings += 1;
            let got = point(got.expect("a clear crossing"));
            let want = [p[0] + r[0] * t, p[1] + r[1] * t];
            assert!(
                (got[0] - want[0]).abs() < 1.0e-4 && (got[1] - want[1]).abs() < 1.0e-4,
                "case {case}"
            );
            assert!((scalar(along_ray.expect("a clear crossing")) - t).abs() < 1.0e-4);
        } else if clearly_out {
            assert!(
                got.is_none() && along_ray.is_none(),
                "case {case}: a crossing where there is none"
            );
        }
    }
    assert!(crossings > 300, "{crossings}");

    // Point in polygon, against the winding number of a star-shaped polygon
    // (which is simple by construction).
    for case in 0..300 {
        let corners: Vec<Vec2> = (0..7)
            .map(|index| {
                let angle = renew_fixed::Angle::from_turn_ratio(index, 7);
                let reach = Fixed::from_bits(sequence.raw(8 << 16).abs() + (2 << 16));
                Vec2::from_angle(angle) * reach
            })
            .collect();
        for _ in 0..20 {
            let p = flat(sequence.vec3(12));
            // Inside a star-shaped polygon about the origin exactly when the
            // point is on the origin's side of the edge its direction meets.
            let mut inside = false;
            let mut on_edge = false;
            for index in 0..corners.len() {
                let (a, b) = (corners[index], corners[(index + 1) % corners.len()]);
                let in_wedge = a.cross_wide(p).signum() >= 0 && p.cross_wide(b).signum() >= 0;
                if in_wedge {
                    let side = (b - a).cross_wide(p - a).signum();
                    inside |= side > 0;
                    on_edge |= side == 0;
                }
            }
            if !on_edge {
                assert_eq!(
                    point_in_polygon_2d(p, &corners),
                    inside,
                    "case {case}: {p:?}"
                );
            }
        }
    }
}

/// A quaternion as doubles, `x, y, z, w`.
type Q = [f64; 4];

fn quat(q: renew_fixed::Quat) -> Q {
    [scalar(q.x), scalar(q.y), scalar(q.z), scalar(q.w)]
}

#[expect(
    clippy::disallowed_methods,
    reason = "the reference is double precision"
)]
fn unit(q: Q) -> Q {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]
}

fn product(a: Q, b: Q) -> Q {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn turn(q: Q, v: V) -> V {
    let u = [q[0], q[1], q[2]];
    let t = cross(u, v);
    let t = [2.0 * t[0], 2.0 * t[1], 2.0 * t[2]];
    let twice = cross(u, t);
    [
        v[0] + q[3] * t[0] + twice[0],
        v[1] + q[3] * t[1] + twice[1],
        v[2] + q[3] * t[2] + twice[2],
    ]
}

/// The largest componentwise difference between two rotations, in raw units,
/// whichever sign each quaternion has.
fn quat_units(got: Q, want: Q) -> f64 {
    let direct = (0..4).map(|i| (got[i] - want[i]).abs()).fold(0.0, f64::max);
    let flipped = (0..4).map(|i| (got[i] + want[i]).abs()).fold(0.0, f64::max);
    direct.min(flipped) * 65536.0
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::many_single_char_names,
    reason = "the references are the double-precision formulas, with their names"
)]
fn rotations_match_the_plain_formulas() {
    use renew_fixed::{Angle, Quat};
    let mut sequence = Sequence(0x0707);
    let angle = |sequence: &mut Sequence| {
        Angle::from_bits(
            u32::try_from(sequence.raw(i64::from(u32::MAX) / 2).unsigned_abs() * 2).unwrap_or(0),
        )
    };
    let (mut worst_product, mut worst_turn, mut worst_slerp, mut worst_exp) =
        (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for case in 0..3000 {
        let a = Quat::from_euler_yxz(
            angle(&mut sequence),
            angle(&mut sequence),
            angle(&mut sequence),
        );
        let b = Quat::from_euler_yxz(
            angle(&mut sequence),
            angle(&mut sequence),
            angle(&mut sequence),
        );
        let v = sequence.vec3(10);
        let (ra, rb, rv) = (unit(quat(a)), unit(quat(b)), real(v));

        // Composition: the exact product of the stored quaternions, made unit.
        worst_product = worst_product.max(quat_units(quat(a * b), unit(product(quat(a), quat(b)))));

        // Rotating a vector: the rotation along the stored quaternion's
        // direction, whatever its length is off by.
        let got = real(a.rotate(v));
        let want = turn(ra, rv);
        worst_turn = worst_turn.max(length(sub(got, want)) * 65536.0);
        // And the matrix is the same rotation.
        let by_matrix = real(a.to_mat3() * v);
        assert!(
            length(sub(by_matrix, want)) * 65536.0
                < 0.6 * (rv[0].abs() + rv[1].abs() + rv[2].abs()) + 2.0
        );

        // Spherical interpolation.
        let t = Fixed::from_bits(sequence.raw(1 << 15) + (1 << 15));
        let cosine: f64 = (0..4).map(|i| ra[i] * rb[i]).sum();
        let (rb_near, cosine) = if cosine < 0.0 {
            ([-rb[0], -rb[1], -rb[2], -rb[3]], -cosine)
        } else {
            (rb, cosine)
        };
        let theta = cosine.min(1.0).acos();
        if theta > 1.0e-3 && theta < 1.55 {
            let s = scalar(t);
            let (wa, wb) = (
                ((1.0 - s) * theta).sin() / theta.sin(),
                (s * theta).sin() / theta.sin(),
            );
            let want: Q = core::array::from_fn(|i| ra[i] * wa + rb_near[i] * wb);
            worst_slerp = worst_slerp.max(quat_units(quat(a.slerp(b, t)), unit(want)));
        }

        // The exponential map and its inverse.
        let spin = sequence.vec3(3);
        let rs = real(spin);
        let size = length(rs);
        if size > 1.0e-3 {
            let half = size / 2.0;
            let want = [
                rs[0] / size * half.sin(),
                rs[1] / size * half.sin(),
                rs[2] / size * half.sin(),
                half.cos(),
            ];
            let exp = Quat::from_scaled_axis(spin);
            worst_exp = worst_exp.max(quat_units(quat(exp), want));
            if size < 3.1 {
                let back = real(exp.to_scaled_axis());
                assert!(
                    length(sub(back, rs)) * 65536.0 < 6.0,
                    "case {case}: log of exp"
                );
            }
            // One step of integration is that exponential applied on the left.
            let stepped = a.integrate(spin, Fixed::ONE);
            assert!(
                quat_units(quat(stepped), unit(product(want, quat(a)))) < 1.6,
                "case {case}: integrate"
            );
        }

        // The angle between two rotations.
        let relative = product([-ra[0], -ra[1], -ra[2], ra[3]], rb);
        let want = 2.0 * length([relative[0], relative[1], relative[2]]).atan2(relative[3].abs());
        let got = f64::from(a.angle_to(b).to_bits()) / 4_294_967_296.0 * std::f64::consts::TAU;
        assert!(
            (got - want).abs() < 1.0e-8,
            "case {case}: angle_to {got} vs {want}"
        );
    }
    println!(
        "quat product worst {worst_product:.3} units; rotate worst {worst_turn:.3}; slerp worst {worst_slerp:.3}; exp worst {worst_exp:.3}"
    );
    assert!(worst_product <= 0.51, "product: {worst_product}");
    assert!(worst_turn <= 1.0, "rotate: {worst_turn}");
    assert!(worst_slerp <= 0.58, "slerp: {worst_slerp}");
    assert!(worst_exp <= 0.51, "exp: {worst_exp}");
}

/// A 3×3 matrix as rows of doubles.
type M = [[f64; 3]; 3];

fn matrix(m: &renew_fixed::Mat3) -> M {
    core::array::from_fn(|row| core::array::from_fn(|col| scalar(m.at(row, col))))
}

fn determinant(m: &M) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// The solution of `m · x = b` by Cramer's rule in doubles.
fn solve(m: &M, b: V) -> V {
    let det = determinant(m);
    core::array::from_fn(|col| {
        let mut replaced = *m;
        for row in 0..3 {
            replaced[row][col] = b[row];
        }
        determinant(&replaced) / det
    })
}

#[test]
#[expect(
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::needless_range_loop,
    reason = "matrices, vectors and their solutions keep the names and indices the formulas give them"
)]
fn linear_algebra_matches_the_plain_formulas() {
    use renew_fixed::{Affine3, Fine, FineMat3, Mat2, Mat3, Quat, Rot2, Transform2};
    let mut sequence = Sequence(0x11a1);
    let mut checked = 0;
    for case in 0..2000 {
        let m = Mat3::from_cols(sequence.vec3(6), sequence.vec3(6), sequence.vec3(6));
        let (b, v) = (sequence.vec3(20), sequence.vec3(20));
        let rm = matrix(&m);
        let det = determinant(&rm);
        assert!(
            (scalar(m.determinant()) - det).abs() < 1.0e-4,
            "case {case}: determinant"
        );
        let product = real(m * v);
        for row in 0..3 {
            assert!(
                (product[row] - dot(rm[row], real(v))).abs() < 1.0e-5,
                "case {case}: m·v"
            );
        }
        // Only matrices that are comfortably invertible: the answer of a
        // nearly singular system is its rounding.
        if det.abs() < 8.0 {
            assert!(det.abs() > 1.0e-9 || m.inverse().is_none() || det != 0.0);
            continue;
        }
        checked += 1;
        let want = solve(&rm, real(b));
        let got = real(m.solve(b).expect("invertible"));
        assert!(
            length(sub(got, want)) < 1.0e-4,
            "case {case}: solve {got:?} vs {want:?}"
        );
        // The inverse applied to b is the same answer, less tightly.
        let inverse = m.inverse().expect("invertible");
        assert!(
            length(sub(real(inverse * b), want)) < 2.0e-2,
            "case {case}: inverse"
        );
        // The fine inverse is the same matrix with sixteen more bits.
        let fine = FineMat3::inverse_of(&m).expect("invertible");
        assert!(
            length(sub(real(fine.mul_vec(b)), want)) < 1.0e-4,
            "case {case}: fine inverse"
        );
        for col in 0..3 {
            let column = fine.cols[col];
            let exact = solve(
                &rm,
                core::array::from_fn(|row| f64::from(u8::from(row == col))),
            );
            for (row, element) in [column.x, column.y, column.z].into_iter().enumerate() {
                assert!(
                    (element.to_f64() - exact[row]).abs() < 1.0e-9,
                    "case {case}: fine element"
                );
            }
        }
        // An affine map and its inverse undo each other.
        let affine = Affine3::new(m, b);
        let there = affine.apply(v);
        let back = affine.inverse().expect("invertible").apply(there);
        assert!(
            length(sub(real(back), real(v))) < 5.0e-2,
            "case {case}: affine inverse"
        );

        // A rotated tensor is the same tensor in another frame: its
        // quadratic form is unchanged.
        let q = Quat::from_scaled_axis(sequence.vec3(3));
        let turned = fine.similarity(&q.to_mat3());
        let n = sequence.vec3(1);
        let before = dot(real(n), real(fine.mul_vec(n)));
        let after = dot(real(q.rotate(n)), real(turned.mul_vec(q.rotate(n))));
        assert!(
            (before - after).abs() < 2.0e-3 * (1.0 + before.abs()),
            "case {case}: similarity"
        );
    }
    assert!(checked > 800, "{checked}");
    assert_eq!(
        Fine::recip_of(Fixed::from_int(8)).to_f64().to_bits(),
        0.125f64.to_bits()
    );

    // Two dimensions.
    let flat = |v: Vec3| Vec2::new(v.x, v.y);
    for case in 0..2000 {
        let m = Mat2::from_cols(flat(sequence.vec3(6)), flat(sequence.vec3(6)));
        let b = flat(sequence.vec3(20));
        let (a00, a10) = (scalar(m.cols[0].x), scalar(m.cols[0].y));
        let (a01, a11) = (scalar(m.cols[1].x), scalar(m.cols[1].y));
        let det = a00 * a11 - a01 * a10;
        assert!((scalar(m.determinant()) - det).abs() < 1.0e-4);
        if det.abs() > 4.0 {
            let (bx, by) = (scalar(b.x), scalar(b.y));
            let want = [(bx * a11 - by * a01) / det, (by * a00 - bx * a10) / det];
            let got = m.solve(b).expect("invertible");
            assert!(
                (scalar(got.x) - want[0]).abs() < 1.0e-4
                    && (scalar(got.y) - want[1]).abs() < 1.0e-4,
                "case {case}"
            );
        }
        // A planar pose against its matrix.
        let angle = renew_fixed::Angle::from_bits(
            u32::try_from(sequence.raw(1 << 31).unsigned_abs()).unwrap_or(0),
        );
        let pose = Transform2::new(b, angle);
        let p = flat(sequence.vec3(30));
        let by_matrix = Mat2::from_angle(angle) * p + b;
        let by_pose = pose.apply(p);
        assert!(
            (by_pose - by_matrix).length() < Fixed::from_bits(64),
            "case {case}: {by_pose:?} vs {by_matrix:?}"
        );
        assert!(
            (Rot2::from_angle(angle).inverse_rotate(pose.apply_vector(p)) - p).length()
                <= Fixed::from_bits(2)
        );
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::many_single_char_names,
    clippy::manual_midpoint,
    reason = "the references are the double-precision formulas, written as the textbooks write them"
)]
fn curves_and_easing_match_the_plain_formulas() {
    use renew_fixed::Ease;
    let mut sequence = Sequence(0xbe21);
    for case in 0..1500 {
        let (p0, p1, p2, p3) = (
            sequence.vec3(50),
            sequence.vec3(50),
            sequence.vec3(50),
            sequence.vec3(50),
        );
        let t = Fixed::from_bits(sequence.raw(1 << 15) + (1 << 15));
        let (r0, r1, r2, r3, s) = (real(p0), real(p1), real(p2), real(p3), scalar(t));
        let blend = |weights: [f64; 4]| -> V {
            core::array::from_fn(|i| {
                r0[i] * weights[0] + r1[i] * weights[1] + r2[i] * weights[2] + r3[i] * weights[3]
            })
        };
        let u = 1.0 - s;
        let bezier = blend([u * u * u, 3.0 * u * u * s, 3.0 * u * s * s, s * s * s]);
        assert!(
            length(sub(real(Vec3::cubic_bezier(p0, p1, p2, p3, t)), bezier)) < 3.0e-5,
            "case {case}: bezier"
        );
        let (s2, s3) = (s * s, s * s * s);
        let spline = blend([
            (-s + 2.0 * s2 - s3) / 2.0,
            (2.0 - 5.0 * s2 + 3.0 * s3) / 2.0,
            (s + 4.0 * s2 - 3.0 * s3) / 2.0,
            (-s2 + s3) / 2.0,
        ]);
        assert!(
            length(sub(real(Vec3::catmull_rom(p0, p1, p2, p3, t)), spline)) < 3.0e-5,
            "case {case}: catmull-rom"
        );
        let hermite = blend([
            2.0 * s3 - 3.0 * s2 + 1.0,
            s3 - 2.0 * s2 + s,
            -2.0 * s3 + 3.0 * s2,
            s3 - s2,
        ]);
        assert!(
            length(sub(real(Vec3::hermite(p0, p1, p2, p3, t)), hermite)) < 3.0e-5,
            "case {case}: hermite"
        );
        let tangent: V = core::array::from_fn(|i| {
            3.0 * (u * u * (r1[i] - r0[i])
                + 2.0 * u * s * (r2[i] - r1[i])
                + s * s * (r3[i] - r2[i]))
        });
        assert!(
            length(sub(
                real(Vec3::cubic_bezier_tangent(p0, p1, p2, p3, t)),
                tangent
            )) < 1.0e-4,
            "case {case}: tangent"
        );

        // The easing shapes against their usual closed forms.
        let pi = std::f64::consts::PI;
        let bounce = |x: f64| {
            let (n, d) = (7.5625, 2.75);
            if x < 1.0 / d {
                n * x * x
            } else if x < 2.0 / d {
                n * (x - 1.5 / d) * (x - 1.5 / d) + 0.75
            } else if x < 2.5 / d {
                n * (x - 2.25 / d) * (x - 2.25 / d) + 0.9375
            } else {
                n * (x - 2.625 / d) * (x - 2.625 / d) + 0.984_375
            }
        };
        let expected = [
            (Ease::QuadIn, s * s),
            (Ease::CubicOut, 1.0 - u * u * u),
            (Ease::QuartIn, s2 * s2),
            (Ease::QuintOut, 1.0 - u.powi(5)),
            (Ease::SineIn, 1.0 - (s * pi / 2.0).cos()),
            (Ease::SineOut, (s * pi / 2.0).sin()),
            (Ease::SineInOut, -((pi * s).cos() - 1.0) / 2.0),
            (Ease::CircIn, 1.0 - (1.0 - s2).sqrt()),
            (Ease::BackIn, 2.701_58 * s3 - 1.701_58 * s2),
            (Ease::BounceOut, bounce(s)),
            (
                Ease::ElasticIn,
                -(2.0f64.powf(10.0 * s - 10.0)) * ((s * 10.0 - 10.75) * (2.0 * pi / 3.0)).sin(),
            ),
            // The exponential is rescaled so that it starts from exactly zero.
            (
                Ease::ExpoIn,
                (2.0f64.powf(10.0 * s - 10.0) - 1.0 / 1024.0) / (1.0 - 1.0 / 1024.0),
            ),
        ];
        for (shape, want) in expected {
            // The ends are exactly 0 and 1 by definition, where the elastic
            // formula on its own is half a thousandth off.
            if t == Fixed::ZERO || t == Fixed::ONE {
                continue;
            }
            let got = scalar(shape.apply(t));
            assert!(
                (got - want).abs() < 2.0e-4,
                "case {case}: {shape:?} at {s}: {got} vs {want}"
            );
        }
    }
}
