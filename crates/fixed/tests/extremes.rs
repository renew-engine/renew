//! Nothing here may panic, whatever it is handed.
//!
//! The crate's contract is that overflow saturates in every build profile.
//! Its transcendental, rotation and geometry code works on wide integers
//! whose bit budgets are argued in comments; this file is where those
//! arguments are checked. It runs in a debug profile, where an integer
//! overflow panics, and feeds every public function the corners of the
//! representable range. A budget that is one bit short fails here, rather
//! than silently wrapping in a release build and not in a debug one.

use renew_fixed::geometry::{
    barycentric, closest_point_on_segment, closest_point_on_segment_2d, closest_point_on_triangle,
    closest_points_on_segments, orient_2d, point_in_polygon_2d, point_in_triangle_2d,
    polygon_area_2d, ray_capsule, ray_capsule_2d, ray_circle, ray_segment_2d, ray_sphere,
    ray_triangle, segment_intersection_2d, segment_intersection_point_2d, triangle_normal,
};
use renew_fixed::{
    Aabb2, Aabb3, Affine3, Angle, Digest, Fine, FineMat3, FineVec3, Fixed, Mat2, Mat3, Plane3,
    Quat, Ray2, Ray3, Rot2, Transform2, Transform3, Vec2, Vec3,
};

/// The corners of the scalar range, and the awkward values just inside them.
fn scalars() -> Vec<Fixed> {
    let mut out = vec![
        Fixed::MIN,
        Fixed::MAX,
        Fixed::from_bits(i64::MIN + 1),
        Fixed::from_bits(i64::MAX - 1),
        Fixed::ZERO,
        Fixed::EPSILON,
        -Fixed::EPSILON,
        Fixed::ONE,
        -Fixed::ONE,
        Fixed::from_bits(65_537),
        Fixed::from_bits(-65_535),
        Fixed::from_int(3),
        Fixed::from_ratio(-22, 7),
    ];
    for shift in [20, 31, 32, 40, 46, 47, 55, 61, 62] {
        out.push(Fixed::from_bits(1 << shift));
        out.push(Fixed::from_bits(-(1 << shift) + 3));
    }
    out
}

/// A spread of vectors built from those scalars: every pairing would be
/// thousands, so each scalar takes each axis once beside two of its
/// neighbours.
fn vectors() -> Vec<Vec3> {
    let values = scalars();
    let count = values.len();
    let mut out = Vec::new();
    for index in 0..count {
        let (a, b, c) = (
            values[index],
            values[(index + 5) % count],
            values[(index + 11) % count],
        );
        out.push(Vec3::new(a, b, c));
        out.push(Vec3::new(c, a, a));
        out.push(Vec3::new(a, Fixed::ZERO, Fixed::ZERO));
    }
    out
}

#[test]
fn scalar_functions_accept_the_whole_range() {
    let values = scalars();
    for &x in &values {
        let _ = (x.floor(), x.ceil(), x.round(), x.round_int(), x.ceil_int());
        let _ = (
            x.recip(),
            x.squared(),
            x.exp(),
            x.ln(),
            x.log2(),
            x.checked_ln(),
        );
        let _ = (x.sin_cos(), x.tan(), x.asin(), x.acos());
        let _ = (x.powi(3), x.powi(-2), x.powi(i32::MIN), x.powi(i32::MAX));
        let _ = (x.to_f32(), x.to_f64());
        let _ = (
            Angle::from_radians(x),
            Angle::asin(x),
            Angle::acos(x),
            Angle::atan(x),
        );
        let _ = Angle::from_degrees_fixed(x);
        for &y in &values {
            let _ = (
                x.lerp(y, Fixed::HALF),
                x.lerp_unclamped(y, y),
                x.rem_euclid(y),
            );
            let _ = (x.approach(y, x), x.approach(y, y), x.pow(y), x.atan2(y));
            let _ = (Angle::atan2(x, y), Fixed::smoothstep(x, y, Fixed::ONE));
            let _ = (x.inverse_lerp(y, x), x.mul_div(y, x), x.mul_div(x, y));
            let _ = x.wide_mul(y).ratio(y.wide_mul(y));
            let _ = x.wide_mul(y).div_fixed(x);
            let _ = (
                x.div_or(y, x),
                x.div_or_zero(y),
                x.wrap(y, x),
                x.ping_pong(y),
            );
            let _ = (
                x.remap(y, x, x, y),
                x.damp(y, x, y),
                x.smooth_damp(y, x, y, x),
            );
            let _ = (x.sqrt_or_zero(), Angle::from_radians_wide(x.wide_mul(y)));
            let (fine_x, fine_y) = (Fine::from_fixed(x), Fine::from_bits(y.to_bits()));
            let _ = (fine_x * fine_y, fine_x + fine_y, fine_x - fine_y, -fine_y);
            let _ = (
                fine_y.mul_fixed(x),
                fine_y.scale(x),
                fine_x.checked_div(fine_y),
            );
            let _ = (
                fine_y.recip(),
                fine_y.recip_to_fixed(),
                fine_y.sqrt(),
                fine_y.abs(),
            );
            let _ = (Fine::recip_of(x), fine_y.to_fixed(), fine_y.to_f64());
            let _ = Fine::from_ratio(x.to_bits(), y.to_bits());
            let _ = Angle::from_radians(x).scale(y);
            let _ = Angle::from_radians(x).lerp_shortest(Angle::from_radians(y), x);
        }
    }
    for bits in [0u32, 1, 1 << 29, (1 << 30) - 1, 1 << 30, 1 << 31, u32::MAX] {
        let angle = Angle::from_bits(bits);
        let _ = (
            angle.sin_cos_precise(),
            angle.tan(),
            angle.to_radians(),
            angle.to_degrees(),
        );
        let _ = (
            angle.signed_turns(),
            angle.distance(Angle::HALF),
            angle.approach(Angle::HALF, angle),
        );
    }
    for value in [
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        -0.0,
        f64::EPSILON,
        1.0e19,
        -9.3e18,
    ] {
        let _ = Fixed::from_f64(value);
    }
    for value in [f32::MAX, f32::MIN, f32::MIN_POSITIVE, -0.0, 1.0e19] {
        let _ = Fixed::from_f32(value);
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a flat list of every function, one call each, reads best unbroken"
)]
fn rotations_and_matrices_accept_the_whole_range() {
    let values = scalars();
    let vectors = vectors();
    let mut quats = vec![Quat::IDENTITY, -Quat::IDENTITY];
    for window in values.windows(4) {
        quats.push(Quat::new(window[0], window[1], window[2], window[3]));
    }
    for &q in &quats {
        let _ = (
            q.normalize(),
            q.conjugate(),
            q.inverse(),
            q.length_squared(),
            q.canonical(),
        );
        let _ = (
            q.to_mat3(),
            q.to_scaled_axis(),
            q.to_axis_angle(),
            q.to_euler_yxz(),
            q.to_f32(),
        );
        let _ = Quat::from_mat3(&q.to_mat3());
        for &other in &quats {
            let _ = (q * other, q.dot(other), q.angle_to(other));
            let _ = (
                q.nlerp(other, Fixed::HALF),
                q.slerp(other, Fixed::from_ratio(1, 3)),
            );
            let _ = q.rotate_towards(other, Angle::from_degrees(5));
        }
        for &v in &vectors {
            let _ = (q.rotate(v), q.inverse_rotate(v), q.swing_twist(v));
            let _ = (q.integrate(v, Fixed::MAX), q.integrate(v, Fixed::EPSILON));
            let _ = q.integrate_local(v, Fixed::from_ratio(1, 60));
            let pose = Transform3::new(v, q);
            let _ = (
                pose.apply(v),
                pose.inverse(),
                pose.inverse_apply(v),
                pose * pose,
            );
            let _ = (
                pose.forward(),
                pose.up(),
                pose.right(),
                pose.relative_to(pose),
            );
            let _ = Aabb3::new(v, -v).transformed(&pose);
        }
    }
    for &a in &vectors {
        let _ = (
            Quat::from_scaled_axis(a),
            Quat::from_axis_angle(a, Angle::QUARTER),
        );
        let _ = (
            a.any_orthonormal_pair(),
            a.clamp_length(Fixed::ONE),
            a.normalize_or_zero(),
        );
        let _ = (a.abs(), a.max_component(), a.to_f32(), Mat3::skew(a));
        for &b in &vectors {
            let _ = (Quat::from_rotation_arc(a, b), Quat::look_rotation(a, b));
            let _ = (a.reflect(b), a.project_onto_unit(b), a.reject_from_unit(b));
            let _ = (
                a.move_towards(b, Fixed::ONE),
                a.component_mul(b),
                a.dot_wide(b),
            );
            let _ = (
                a.unit(),
                a.unit_and_length(),
                a.cross_unit(b),
                a.angle_between(b),
            );
            let _ = (a.signed_angle_about(b, a), a.signed_angle_about(b, Vec3::Y));
            let _ = Transform3::looking_at(a, b, Vec3::Y);
            let m = Mat3::from_cols(a, b, a.cross(b));
            let _ = (
                m.determinant(),
                m.inverse(),
                m.transpose(),
                m * m,
                m * a,
                m + m,
                m - m,
            );
            let _ = (
                m.transpose_mul_vec(b),
                m.abs(),
                m * Fixed::MAX,
                Mat3::outer(a, b),
            );
            let _ = (m.solve(a), m.solve(b), m.similarity(&m), m.trace());
            let fine = FineMat3::from_mat3(&m);
            let _ = (
                FineMat3::inverse_of(&m),
                fine.mul_vec(a),
                fine.mul_vec_fine(b),
            );
            let _ = (
                fine.similarity(&m),
                fine.scale(a.x),
                fine + fine,
                fine.to_mat3(),
            );
            let _ = (FineVec3::from_vec3(a).dot(b), FineVec3::recip_of_or_zero(a));
            let affine = Affine3::new(m, b);
            let _ = (
                affine.apply(a),
                affine.inverse(),
                affine.scale(),
                affine.rotation(),
            );
            let _ = (affine * affine, affine.to_cols_f32(), affine.to_transform());
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a flat list of every function, one call each, reads best unbroken"
)]
fn shapes_and_kernels_accept_the_whole_range() {
    let values = scalars();
    let vectors = vectors();
    let step = 3;
    for (index, &a) in vectors.iter().enumerate() {
        let b = vectors[(index + 7) % vectors.len()];
        let c = vectors[(index + 13) % vectors.len()];
        let _ = (triangle_normal(a, b, c), Plane3::from_points(a, b, c));
        let bound = Aabb3::new(a.component_min(b), a.component_max(b));
        let _ = (
            bound.center(),
            bound.half_extents(),
            bound.size(),
            bound.surface_area(),
        );
        let _ = (
            bound.volume(),
            bound.expand(Fixed::MAX),
            bound.translate(c),
            bound.swept(c),
        );
        let _ = (
            bound.closest_point(c),
            bound.distance_squared(c),
            bound.contains(c),
        );
        let _ = Aabb3::EMPTY.center();
        for &p in vectors.iter().step_by(step) {
            let _ = closest_point_on_segment(p, a, b);
            let _ = closest_points_on_segments(p, a, b, c);
            let _ = closest_point_on_triangle(p, a, b, c);
            let _ = barycentric(p, a, b, c);
            let ray = Ray3::new(p, c);
            let _ = ray.at(Fixed::MAX);
            let plane = Plane3::new(a, values[index % values.len()]);
            let _ = (
                plane.signed_distance(p),
                plane.project(p),
                plane.ray_cast(&ray),
            );
            for &reach in &[Fixed::MAX, Fixed::ONE, Fixed::ZERO, Fixed::MIN] {
                let _ = ray_triangle(&ray, a, b, c, reach);
                let _ = ray_sphere(&ray, a, b.x, reach);
                let _ = ray_capsule(&ray, a, b, c.y, reach);
                let _ = bound.ray_cast_range(&ray, reach);
            }
        }
    }
    let flat: Vec<Vec2> = vectors.iter().map(|vector| vector.xy()).collect();
    for (index, &a) in flat.iter().enumerate() {
        let b = flat[(index + 7) % flat.len()];
        let c = flat[(index + 13) % flat.len()];
        let _ = (
            a.angle(),
            a.clamp_length(Fixed::ONE),
            a.reflect(b),
            a.to_f32(),
        );
        let _ = (
            a.unit(),
            a.signed_angle_to(b),
            a.cross_wide(b),
            a.extend(a.x),
        );
        let rot = Rot2::from_angle(a.angle());
        let _ = (
            rot.rotate(b),
            rot.inverse_rotate(b),
            rot.x_axis(),
            rot.y_axis(),
        );
        let pose = Transform2::new(a, b.angle());
        let _ = (
            pose.apply(c),
            pose.inverse(),
            pose.inverse_apply(c),
            pose * pose,
        );
        let _ = (
            pose.lerp(pose.inverse(), a.x),
            pose.integrate(b, c.x, c.y),
            pose.to_f32(),
        );
        let bound = Aabb2::new(a.component_min(b), a.component_max(b));
        let _ = (
            bound.center(),
            bound.half_extents(),
            bound.size(),
            bound.area(),
        );
        let _ = (
            bound.perimeter(),
            bound.transformed(&pose),
            bound.distance_squared(c),
        );
        let matrix = Mat2::from_cols(a, b);
        let _ = (
            matrix.determinant(),
            matrix.inverse(),
            matrix.solve(c),
            matrix * matrix,
        );
        let ray = Ray2::new(a, c);
        let _ = (polygon_area_2d(&[a, b, c]), ray.at(a.x));
        for &reach in &[Fixed::MAX, Fixed::ONE, Fixed::MIN] {
            let _ = (
                ray_circle(&ray, b, c.x, reach),
                ray_segment_2d(&ray, b, c, reach),
            );
            let _ = (
                ray_capsule_2d(&ray, b, c, a.y, reach),
                bound.ray_cast_range(&ray, reach),
            );
        }
        for &p in flat.iter().step_by(step) {
            let _ = (orient_2d(p, a, b), point_in_triangle_2d(p, a, b, c));
            let _ = point_in_polygon_2d(p, &[a, b, c, p]);
            let _ = closest_point_on_segment_2d(p, a, b);
            let _ = segment_intersection_2d(p, a, b, c);
            let _ = segment_intersection_point_2d(p, a, b, c);
        }
    }
    let mut digest = Digest::new();
    digest.write_vec3(vectors[0]);
    digest.write_str("state");
    let _ = digest.finish();
}
