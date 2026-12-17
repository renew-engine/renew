//! The planar vocabulary and the affine transform.

use renew_fixed::geometry::{
    point_in_polygon_2d, polygon_area_2d, ray_capsule_2d, ray_circle, ray_segment_2d,
};
use renew_fixed::{
    Aabb2, Affine3, Angle, Fixed, Mat2, Mat3, Quat, Ray2, Rot2, Transform2, Transform3, Vec2, Vec3,
};

fn p(x: i32, y: i32) -> Vec2 {
    Vec2::from_ints(x, y)
}

fn gap(a: Fixed, b: Fixed) -> i64 {
    (a.to_bits() - b.to_bits()).abs()
}

fn gap2(a: Vec2, b: Vec2) -> i64 {
    gap(a.x, b.x).max(gap(a.y, b.y))
}

fn gap3(a: Vec3, b: Vec3) -> i64 {
    gap(a.x, b.x).max(gap(a.y, b.y)).max(gap(a.z, b.z))
}

#[test]
fn planar_rotation_is_exact_at_the_quarters_and_tight_between() {
    let quarter = Rot2::from_angle(Angle::QUARTER);
    assert_eq!(quarter.rotate(p(3, 4)), p(-4, 3));
    assert_eq!(quarter.inverse_rotate(p(-4, 3)), p(3, 4));
    assert_eq!(Rot2::from_angle(Angle::HALF).rotate(p(3, 4)), p(-3, -4));
    assert_eq!(Rot2::IDENTITY.rotate(p(3, 4)), p(3, 4));
    assert_eq!((quarter.x_axis(), quarter.y_axis()), (Vec2::Y, -Vec2::X));

    // A lever arm of 47 000 units: there and back to a few raw units (the
    // sine and cosine are good to a few parts in 2^30 of that length), where
    // the tabulated sine would be tens of thousands of units out.
    let far = Vec2::new(Fixed::from_int(40_000), Fixed::from_int(-25_000));
    let rot = Rot2::from_angle(Angle::from_degrees(37));
    let back = rot.inverse_rotate(rot.rotate(far));
    assert!(gap2(back, far) <= 16, "{back:?}");
    assert!(gap(rot.rotate(far).length(), far.length()) <= 16);
    // At ordinary sizes the round trip is exact to the last place.
    let near = Vec2::new(Fixed::from_ratio(40, 3), Fixed::from_ratio(-25, 7));
    assert!(gap2(rot.inverse_rotate(rot.rotate(near)), near) <= 1);
    // The wide and narrow paths are the same function.
    let small = Vec2::new(Fixed::from_ratio(7, 3), Fixed::from_ratio(-9, 5));
    let scale = Fixed::from_int(1 << 20);
    let big = rot.rotate(small * scale);
    assert!(gap2(big, rot.rotate(small) * scale) <= 1 << 20);
}

#[test]
fn planar_poses_compose_exactly_in_rotation() {
    let a = Transform2::new(p(3, -2), Angle::from_degrees(40));
    let b = Transform2::new(p(-1, 5), Angle::from_degrees(-110));
    let point = Vec2::new(Fixed::from_ratio(5, 3), Fixed::from_int(-6));
    assert!(gap2((a * b).apply(point), a.apply(b.apply(point))) <= 2);
    assert!(gap2(a.inverse().apply(a.apply(point)), point) <= 2);
    assert!(gap2(a.inverse_apply(a.apply(point)), point) <= 1);
    assert_eq!((a * a.inverse()).rotation, Angle::ZERO);
    assert_eq!((a * b).rotation, a.rotation + b.rotation);
    assert_eq!(a.lerp(b, Fixed::ZERO), a);
    assert_eq!(a.lerp(b, Fixed::ONE), b);
    assert_eq!(Transform2::IDENTITY * a, a);

    // A slow spin still accumulates: a thousandth of a radian a second at
    // 1024 steps a second is below a Fixed radian's last place per step.
    let dt = Fixed::from_ratio(1, 1024);
    let mut pose = Transform2::IDENTITY;
    for _ in 0..1024 {
        pose = pose.integrate(Vec2::X, Fixed::from_milli(1), dt);
    }
    assert_eq!(pose.translation, Vec2::X);
    let turned = pose.rotation.to_radians();
    assert!(gap(turned, Fixed::from_milli(1)) <= 1, "turned {turned:?}");
    // And a whole turn in sixty-four steps comes back to where it began.
    let mut spin = Transform2::IDENTITY;
    for _ in 0..64 {
        spin = spin.integrate(Vec2::ZERO, Fixed::TAU, Fixed::from_ratio(1, 64));
    }
    assert!(
        spin.rotation.distance(Angle::ZERO).to_bits() < 4_000,
        "{:?}",
        spin.rotation
    );
}

#[test]
fn rectangles_and_planar_rays_behave_like_their_solid_cousins() {
    let unit = Aabb2::new(p(0, 0), p(2, 2));
    let other = Aabb2::new(p(2, 1), p(5, 3));
    assert!(unit.intersects(other));
    assert_eq!(unit.union(other), Aabb2::new(p(0, 0), p(5, 3)));
    assert_eq!(unit.intersection(other), Some(Aabb2::new(p(2, 1), p(2, 2))));
    assert_eq!(Aabb2::EMPTY.union(unit), unit);
    assert!(unit.contains(p(2, 0)) && !unit.contains(p(3, 0)));
    assert_eq!((unit.center(), unit.half_extents()), (p(1, 1), p(1, 1)));
    assert_eq!(
        (unit.area(), unit.perimeter()),
        (Fixed::from_int(4), Fixed::from_int(8))
    );
    assert_eq!(unit.distance_squared(p(5, -4)), Fixed::from_int(25));
    assert_eq!(
        Aabb2::from_points(&[p(1, 5), p(-2, 0)]),
        Aabb2::new(p(-2, 0), p(1, 5))
    );

    assert_eq!(
        Aabb2::from_circle(p(1, 2), Fixed::TWO),
        Aabb2::new(p(-1, 0), p(3, 4))
    );
    assert_eq!(unit.corners(), [p(0, 0), p(2, 0), p(2, 2), p(0, 2)]);
    assert_eq!(unit.support(p(-1, 3)), p(0, 2));
    assert_eq!(Aabb2::new(p(0, 0), p(1, 5)).longest_axis(), 1);
    assert!(
        unit.intersects_circle(p(5, 6), Fixed::from_int(5)),
        "3-4-5 from the corner"
    );
    assert!(!unit.intersects_circle(p(5, 6), Fixed::from_int(5) - Fixed::EPSILON));

    let far = Fixed::from_int(100);
    let ray = Ray2::new(p(-4, 1), Vec2::X);
    assert_eq!(
        unit.ray_cast_range(&ray, far),
        Some((Fixed::from_int(4), Fixed::from_int(6)))
    );
    assert_eq!(unit.ray_cast(&Ray2::new(p(-4, 5), Vec2::X), far), None);
    assert_eq!(
        unit.ray_cast(&Ray2::new(p(1, 1), Vec2::Y), far),
        Some(Fixed::ZERO)
    );

    let pose = Transform2::new(p(10, -4), Angle::from_degrees(33));
    let wide = Aabb2::new(p(-300, -20), p(450, 80));
    let bound = wide.transformed(&pose);
    for corner in [
        wide.min,
        wide.max,
        Vec2::new(wide.min.x, wide.max.y),
        Vec2::new(wide.max.x, wide.min.y),
    ] {
        assert!(
            bound.contains(pose.apply(corner)),
            "{corner:?} escaped {bound:?}"
        );
    }

    assert_eq!(ray_circle(&ray, p(0, 1), Fixed::TWO, far), Some(Fixed::TWO));
    assert_eq!(ray_circle(&ray, p(0, 9), Fixed::TWO, far), None);
    assert_eq!(
        ray_capsule_2d(&ray, p(3, -5), p(3, 5), Fixed::ONE, far),
        Some(Fixed::from_int(6))
    );
    assert_eq!(
        ray_segment_2d(&ray, p(1, -5), p(1, 5), far),
        Some(Fixed::from_int(5))
    );
    assert_eq!(
        ray_segment_2d(&ray, p(1, 1), p(1, 5), far),
        Some(Fixed::from_int(5)),
        "an end counts"
    );
    assert_eq!(ray_segment_2d(&ray, p(1, 2), p(1, 5), far), None);
    assert_eq!(
        ray_segment_2d(&ray, p(-9, -5), p(-9, 5), far),
        None,
        "behind"
    );
    assert_eq!(
        ray_segment_2d(&ray, p(1, -5), p(1, 5), Fixed::from_int(4)),
        None
    );
    assert_eq!(
        ray_segment_2d(&ray, p(0, 1), p(9, 1), far),
        None,
        "parallel"
    );
    assert_eq!(ray.at(Fixed::from_int(5)), p(1, 1));
}

#[test]
fn polygons_know_their_inside_and_their_area() {
    // An L: concave at (2, 2).
    let shape = [p(0, 0), p(4, 0), p(4, 2), p(2, 2), p(2, 4), p(0, 4)];
    assert!(point_in_polygon_2d(p(1, 1), &shape));
    assert!(point_in_polygon_2d(p(1, 3), &shape));
    assert!(
        !point_in_polygon_2d(p(3, 3), &shape),
        "the notch is outside"
    );
    assert!(point_in_polygon_2d(p(2, 3), &shape), "an edge is inside");
    assert!(point_in_polygon_2d(p(4, 2), &shape), "a corner is inside");
    assert!(!point_in_polygon_2d(p(5, 2), &shape));
    assert!(
        !point_in_polygon_2d(p(-1, 0), &shape),
        "level with an edge, outside it"
    );
    let reversed: Vec<Vec2> = shape.iter().rev().copied().collect();
    assert!(point_in_polygon_2d(p(1, 3), &reversed) && !point_in_polygon_2d(p(3, 3), &reversed));
    assert!(!point_in_polygon_2d(p(0, 0), &shape[..2]));

    assert_eq!(polygon_area_2d(&shape), Fixed::from_int(12));
    assert_eq!(polygon_area_2d(&reversed), Fixed::from_int(-12));
    assert_eq!(polygon_area_2d(&[]), Fixed::ZERO);
    // Far from the origin the area is the same.
    let moved: Vec<Vec2> = shape
        .iter()
        .map(|&corner| corner + p(900_000, -700_000))
        .collect();
    assert_eq!(polygon_area_2d(&moved), Fixed::from_int(12));
}

#[test]
fn small_matrices_invert_and_solve() {
    let m = Mat2::from_cols(p(2, 1), p(-1, 3));
    assert_eq!(m.determinant(), Fixed::from_int(7));
    let inverse = m.inverse().expect("invertible");
    let product = m * inverse;
    assert!(gap2(product.cols[0], Vec2::X) <= 2 && gap2(product.cols[1], Vec2::Y) <= 2);
    let x = Vec2::new(Fixed::from_ratio(7, 3), Fixed::from_int(-2));
    assert!(gap2(m.solve(m * x).expect("invertible"), x) <= 1);
    assert_eq!(Mat2::ZERO.inverse(), None);
    assert_eq!(Mat2::from_cols(p(1, 2), p(2, 4)).solve(x), None);
    assert_eq!(m.transpose().transpose(), m);
    assert_eq!((m + m) - m, m);
    assert_eq!(m * Fixed::TWO, m + m);
    assert_eq!(Mat2::from_angle(Angle::QUARTER) * p(3, 4), p(-4, 3));
    let stiff = Mat2::from_diagonal(Vec2::splat(Fixed::from_milli(4)));
    let answer = stiff.solve(p(1, 2)).expect("invertible");
    assert!(
        gap(answer.y, Fixed::TWO / Fixed::from_milli(4)) <= 2,
        "{answer:?}"
    );
}

#[test]
fn affine_transforms_carry_scale_and_come_apart_again() {
    let rotation = Quat::from_euler_yxz(
        Angle::from_degrees(40),
        Angle::from_degrees(-25),
        Angle::from_degrees(70),
    );
    let scale = Vec3::new(Fixed::TWO, Fixed::from_ratio(1, 2), Fixed::from_int(3));
    let translation = Vec3::from_ints(3, -2, 7);
    let affine = Affine3::from_scale_rotation_translation(scale, rotation, translation);
    let point = Vec3::new(
        Fixed::from_ratio(5, 3),
        Fixed::from_int(-6),
        Fixed::from_ratio(9, 2),
    );

    // Scale, then rotate, then translate.
    let by_hand = rotation.rotate(point.component_mul(scale)) + translation;
    assert!(
        gap3(affine.apply(point), by_hand) <= 12,
        "{:?} vs {by_hand:?}",
        affine.apply(point)
    );
    let inverse = affine.inverse().expect("invertible");
    assert!(gap3(inverse.apply(affine.apply(point)), point) <= 16);
    assert!(gap3((affine * inverse).translation, Vec3::ZERO) <= 16);
    assert!(gap3(affine.scale(), scale) <= 4, "{:?}", affine.scale());
    let back = affine.rotation();
    assert!(
        back.angle_to(rotation).to_bits() <= 200_000,
        "{back:?} vs {rotation:?}"
    );
    assert_eq!(affine.to_transform().translation, translation);

    // A rigid pose goes in and out unchanged in what it does.
    let pose = Transform3::new(translation, rotation);
    let rigid = Affine3::from(pose);
    assert!(gap3(rigid.apply(point), pose.apply(point)) <= 5);
    assert!(gap3((rigid * rigid).apply(point), pose.apply(pose.apply(point))) <= 40);
    // A mirror is reported in the scale, not hidden in the rotation.
    let mirror = Affine3::new(Mat3::from_diagonal(Vec3::from_ints(-1, 1, 1)), Vec3::ZERO);
    assert_eq!(mirror.scale(), Vec3::from_ints(-1, 1, 1));
    assert_eq!(mirror.rotation(), Quat::IDENTITY);
    assert_eq!(Affine3::new(Mat3::ZERO, Vec3::ZERO).inverse(), None);

    // A box under the affine map is bounded by its transformed bound.
    let bound = renew_fixed::Aabb3::new(Vec3::from_ints(-30, -2, -7), Vec3::from_ints(45, 8, 9));
    let image = bound.transformed_affine(&affine);
    for corner in bound.corners() {
        assert!(
            image.contains(affine.apply(corner)),
            "{corner:?} escaped {image:?}"
        );
    }
    let tight =
        renew_fixed::Aabb3::from_points(&bound.corners().map(|corner| affine.apply(corner)));
    assert!(gap3(image.min, tight.min) < 400 && gap3(image.max, tight.max) < 400);

    let columns = affine.to_cols_f32();
    assert_eq!(
        (columns[3], columns[7], columns[11], columns[15]),
        (0.0, 0.0, 0.0, 1.0)
    );
    assert_eq!([columns[12], columns[13], columns[14]], [3.0, -2.0, 7.0]);
    assert_eq!(Affine3::from_cols_f32(&columns), affine);
}
