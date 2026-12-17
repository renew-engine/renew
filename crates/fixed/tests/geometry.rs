//! The shapes and the closest-point and ray kernels, against answers that can
//! be worked out by hand.

use renew_fixed::geometry::{
    barycentric, closest_point_on_segment, closest_point_on_segment_2d, closest_point_on_triangle,
    closest_points_on_segments, orient_2d, point_in_triangle_2d, ray_capsule, ray_sphere,
    ray_triangle, segment_intersection_2d, segment_intersection_point_2d, triangle_normal,
};
use renew_fixed::{Aabb3, Angle, Fixed, Plane3, Quat, Ray3, Transform3, Vec2, Vec3};

fn v(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::from_ints(x, y, z)
}

fn gap(a: Fixed, b: Fixed) -> i64 {
    (a.to_bits() - b.to_bits()).abs()
}

fn vec_gap(a: Vec3, b: Vec3) -> i64 {
    gap(a.x, b.x).max(gap(a.y, b.y)).max(gap(a.z, b.z))
}

#[test]
fn the_nearest_point_of_a_segment_is_clamped_to_its_ends() {
    let (a, b) = (v(0, 0, 0), v(10, 0, 0));
    assert_eq!(
        closest_point_on_segment(v(4, 3, 0), a, b),
        (v(4, 0, 0), Fixed::from_ratio(2, 5))
    );
    assert_eq!(
        closest_point_on_segment(v(-5, 3, 0), a, b),
        (a, Fixed::ZERO)
    );
    assert_eq!(closest_point_on_segment(v(50, 3, 9), a, b), (b, Fixed::ONE));
    assert_eq!(closest_point_on_segment(v(4, 3, 0), a, a), (a, Fixed::ZERO));

    // A long segment does not quantise the point by its parameter: a
    // hundred kilometres, and the answer is still good to a raw unit.
    let far = v(100_000, 0, 0);
    let p = Vec3::new(
        Fixed::from_ratio(100_000, 3),
        Fixed::from_int(7),
        Fixed::ZERO,
    );
    let (point, _) = closest_point_on_segment(p, a, far);
    assert!(
        vec_gap(point, Vec3::new(p.x, Fixed::ZERO, Fixed::ZERO)) <= 1,
        "{point:?}"
    );

    let (flat, t) = closest_point_on_segment_2d(
        Vec2::from_ints(3, 4),
        Vec2::from_ints(0, 0),
        Vec2::from_ints(0, 8),
    );
    assert_eq!((flat, t), (Vec2::from_ints(0, 4), Fixed::HALF));
}

#[test]
fn the_nearest_points_of_two_segments_cover_every_case() {
    // Skew lines crossing above one another.
    let (on_a, on_b, s, t) =
        closest_points_on_segments(v(-2, 0, 0), v(2, 0, 0), v(1, 3, -4), v(1, 3, 4));
    assert_eq!((on_a, on_b), (v(1, 0, 0), v(1, 3, 0)));
    assert_eq!((s, t), (Fixed::from_ratio(3, 4), Fixed::HALF));
    // The nearest point is past the end of one of them.
    let (on_a, on_b, _, _) =
        closest_points_on_segments(v(0, 0, 0), v(1, 0, 0), v(5, 2, -1), v(5, 2, 1));
    assert_eq!((on_a, on_b), (v(1, 0, 0), v(5, 2, 0)));
    // Parallel: any pair a constant distance apart.
    let (on_a, on_b, _, _) =
        closest_points_on_segments(v(0, 0, 0), v(4, 0, 0), v(1, 2, 0), v(3, 2, 0));
    assert_eq!((on_a - on_b).length(), Fixed::from_int(2));
    // A point against a segment, both ways round, and two points.
    let (on_a, on_b, _, _) =
        closest_points_on_segments(v(2, 5, 0), v(2, 5, 0), v(0, 0, 0), v(4, 0, 0));
    assert_eq!((on_a, on_b), (v(2, 5, 0), v(2, 0, 0)));
    let (on_a, on_b, _, _) =
        closest_points_on_segments(v(0, 0, 0), v(4, 0, 0), v(9, 5, 0), v(9, 5, 0));
    assert_eq!((on_a, on_b), (v(4, 0, 0), v(9, 5, 0)));
    let (on_a, on_b, s, t) =
        closest_points_on_segments(v(1, 1, 1), v(1, 1, 1), v(2, 2, 2), v(2, 2, 2));
    assert_eq!(
        (on_a, on_b, s, t),
        (v(1, 1, 1), v(2, 2, 2), Fixed::ZERO, Fixed::ZERO)
    );
}

#[test]
fn the_nearest_point_of_a_triangle_lands_on_the_right_feature() {
    let (a, b, c) = (v(0, 0, 0), v(4, 0, 0), v(0, 4, 0));
    let weights = |wa: i32, wb: i32, wc: i32| {
        [
            Fixed::from_ratio(wa, 4),
            Fixed::from_ratio(wb, 4),
            Fixed::from_ratio(wc, 4),
        ]
    };
    // Over the face, straight down.
    assert_eq!(
        closest_point_on_triangle(v(1, 1, 5), a, b, c),
        (v(1, 1, 0), weights(2, 1, 1))
    );
    // Beyond each corner.
    assert_eq!(closest_point_on_triangle(v(-1, -1, 2), a, b, c).0, a);
    assert_eq!(
        closest_point_on_triangle(v(9, -1, 0), a, b, c),
        (b, weights(0, 4, 0))
    );
    assert_eq!(
        closest_point_on_triangle(v(-1, 9, 0), a, b, c),
        (c, weights(0, 0, 4))
    );
    // Beyond each edge.
    assert_eq!(
        closest_point_on_triangle(v(2, -3, 1), a, b, c),
        (v(2, 0, 0), weights(2, 2, 0))
    );
    assert_eq!(
        closest_point_on_triangle(v(-3, 1, 1), a, b, c),
        (v(0, 1, 0), weights(3, 0, 1))
    );
    assert_eq!(
        closest_point_on_triangle(v(4, 4, 0), a, b, c),
        (v(2, 2, 0), weights(0, 2, 2))
    );
    // A triangle with no area is its longest edge.
    let (point, w) = closest_point_on_triangle(v(3, 2, 0), a, b, v(8, 0, 0));
    assert_eq!(point, v(3, 0, 0));
    assert_eq!(w[0] + w[1] + w[2], Fixed::ONE);

    assert_eq!(barycentric(v(1, 1, 7), a, b, c), Some(weights(2, 1, 1)));
    assert_eq!(barycentric(b, a, b, c), Some(weights(0, 4, 0)));
    assert_eq!(barycentric(v(1, 1, 0), a, b, v(8, 0, 0)), None);
    assert_eq!(triangle_normal(a, b, c), Some(Vec3::Z));
    assert_eq!(triangle_normal(a, c, b), Some(-Vec3::Z));
    assert_eq!(triangle_normal(a, b, v(8, 0, 0)), None);
    // A triangle a few raw units across still has an exact normal.
    let tiny = |x: i64, y: i64| Vec3::new(Fixed::from_bits(x), Fixed::from_bits(y), Fixed::ZERO);
    assert_eq!(
        triangle_normal(tiny(0, 0), tiny(3, 0), tiny(0, 3)),
        Some(Vec3::Z)
    );
}

#[test]
fn a_ray_crosses_a_triangle_from_either_side_and_cannot_slip_through_an_edge() {
    let (a, b, c) = (v(0, 0, 0), v(4, 0, 0), v(0, 4, 0));
    let down = Ray3::new(v(1, 1, 5), v(0, 0, -1));
    let far = Fixed::from_int(100);
    let (distance, weights) = ray_triangle(&down, a, b, c, far).expect("a hit");
    assert_eq!(distance, Fixed::from_int(5));
    assert_eq!(
        weights,
        [
            Fixed::HALF,
            Fixed::from_ratio(1, 4),
            Fixed::from_ratio(1, 4)
        ]
    );
    // From behind.
    let up = Ray3::new(v(1, 1, -3), v(0, 0, 2));
    assert_eq!(
        ray_triangle(&up, a, b, c, far).map(|hit| hit.0),
        Some(Fixed::from_ratio(3, 2))
    );
    // Out of reach, pointing away, alongside, and in the plane.
    assert_eq!(ray_triangle(&down, a, b, c, Fixed::from_int(4)), None);
    assert_eq!(
        ray_triangle(&Ray3::new(v(1, 1, 5), v(0, 0, 1)), a, b, c, far),
        None
    );
    assert_eq!(
        ray_triangle(&Ray3::new(v(3, 3, 5), v(0, 0, -1)), a, b, c, far),
        None
    );
    assert_eq!(
        ray_triangle(&Ray3::new(v(-1, 1, 0), v(1, 0, 0)), a, b, c, far),
        None
    );

    // Two triangles sharing the diagonal: rays aimed exactly at points of it,
    // at an angle, must hit one or the other.
    let d = v(4, 4, 0);
    for step in 0..=16 {
        let on_edge = Vec3::new(
            Fixed::from_ratio(step, 4),
            Fixed::from_int(4) - Fixed::from_ratio(step, 4),
            Fixed::ZERO,
        );
        let origin = v(-3, 7, 11);
        let ray = Ray3::between(origin, on_edge);
        let hit = ray_triangle(&ray, a, b, c, far).or(ray_triangle(&ray, b, d, c, far));
        assert!(
            hit.is_some(),
            "slipped through the shared edge at {on_edge:?}"
        );
    }
}

#[test]
fn a_ray_enters_spheres_and_capsules_where_the_geometry_says() {
    let far = Fixed::from_int(1000);
    let along_x = Ray3::new(v(-10, 0, 0), Vec3::X);
    assert_eq!(
        ray_sphere(&along_x, Vec3::ZERO, Fixed::from_int(2), far),
        Some(Fixed::from_int(8))
    );
    // A direction twice as long halves the parameter.
    let fast = Ray3::new(v(-10, 0, 0), v(2, 0, 0));
    assert_eq!(
        ray_sphere(&fast, Vec3::ZERO, Fixed::from_int(2), far),
        Some(Fixed::from_int(4))
    );
    // 3-4-5: offset 3 from a radius-5 sphere enters 4 before the centre.
    let offset = Ray3::new(v(-10, 3, 0), Vec3::X);
    assert_eq!(
        ray_sphere(&offset, Vec3::ZERO, Fixed::from_int(5), far),
        Some(Fixed::from_int(6))
    );
    assert_eq!(
        ray_sphere(&offset, Vec3::ZERO, Fixed::from_int(2), far),
        None
    );
    assert_eq!(
        ray_sphere(&along_x, Vec3::ZERO, Fixed::from_int(2), Fixed::from_int(7)),
        None
    );
    assert_eq!(
        ray_sphere(
            &Ray3::new(v(-10, 0, 0), -Vec3::X),
            Vec3::ZERO,
            Fixed::TWO,
            far
        ),
        None
    );
    assert_eq!(
        ray_sphere(&Ray3::new(v(1, 0, 0), Vec3::X), Vec3::ZERO, Fixed::TWO, far),
        Some(Fixed::ZERO)
    );
    // Far from the origin, where a narrow product would have saturated.
    let distant = Ray3::new(v(2_000_000, 0, 0), -Vec3::X);
    assert_eq!(
        ray_sphere(
            &distant,
            v(1_000_000, 0, 0),
            Fixed::from_int(10),
            Fixed::MAX
        ),
        Some(Fixed::from_int(999_990))
    );

    // A capsule along y from 0 to 6, radius 2.
    let (bottom, top, radius) = (v(0, 0, 0), v(0, 6, 0), Fixed::TWO);
    let side = Ray3::new(v(-10, 3, 0), Vec3::X);
    assert_eq!(
        ray_capsule(&side, bottom, top, radius, far),
        Some(Fixed::from_int(8))
    );
    // Down the axis: the top cap.
    let cap = Ray3::new(v(0, 20, 0), -Vec3::Y);
    assert_eq!(
        ray_capsule(&cap, bottom, top, radius, far),
        Some(Fixed::from_int(12))
    );
    // Level with the rounded end, off to one side of the axis: 3-4-5 again
    // would need radius 5; with radius 2 at height 7 the cap is 1 above its
    // centre, so the chord half-width is √3.
    let high = Ray3::new(v(-10, 7, 0), Vec3::X);
    let t = ray_capsule(&high, bottom, top, radius, far).expect("the cap is hit");
    assert!(
        gap(t, Fixed::from_int(10) - Fixed::from_int(3).sqrt()) <= 2,
        "{t:?}"
    );
    assert_eq!(
        ray_capsule(&Ray3::new(v(-10, 9, 0), Vec3::X), bottom, top, radius, far),
        None
    );
    assert_eq!(
        ray_capsule(&Ray3::new(v(1, 3, 0), Vec3::X), bottom, top, radius, far),
        Some(Fixed::ZERO)
    );
    // Diagonal into the side.
    let diagonal = Ray3::new(v(-5, 0, 0), v(1, 1, 0));
    assert_eq!(
        ray_capsule(&diagonal, bottom, top, radius, far),
        Some(Fixed::from_int(3))
    );
    // A capsule with no length is a sphere.
    assert_eq!(
        ray_capsule(&along_x, Vec3::ZERO, Vec3::ZERO, radius, far),
        Some(Fixed::from_int(8))
    );
}

#[test]
fn boxes_bound_combine_and_stop_rays() {
    let unit = Aabb3::new(v(0, 0, 0), v(2, 2, 2));
    let other = Aabb3::new(v(2, 1, 1), v(5, 3, 3));
    assert!(unit.intersects(other), "touching counts");
    assert!(!unit.intersects(other.translate(Vec3::new(Fixed::EPSILON, Fixed::ZERO, Fixed::ZERO))));
    assert_eq!(unit.union(other), Aabb3::new(v(0, 0, 0), v(5, 3, 3)));
    assert_eq!(
        unit.intersection(other),
        Some(Aabb3::new(v(2, 1, 1), v(2, 2, 2)))
    );
    assert_eq!(Aabb3::EMPTY.union(unit), unit);
    assert!(Aabb3::EMPTY.is_empty() && !Aabb3::EMPTY.intersects(unit));
    assert!(unit.contains(v(2, 0, 1)) && !unit.contains(v(3, 0, 1)));
    assert!(unit.contains_aabb(Aabb3::new(v(1, 1, 1), v(2, 2, 2))));
    assert_eq!(unit.center(), v(1, 1, 1));
    assert_eq!(unit.half_extents(), v(1, 1, 1));
    assert_eq!(unit.closest_point(v(5, 1, -3)), v(2, 1, 0));
    assert_eq!(unit.distance_squared(v(5, 1, -4)), Fixed::from_int(25));
    assert_eq!(unit.surface_area(), Fixed::from_int(24));
    assert_eq!(
        Aabb3::from_points(&[v(1, 5, 0), v(-2, 0, 3)]),
        Aabb3::new(v(-2, 0, 0), v(1, 5, 3))
    );
    assert_eq!(
        unit.expand(Fixed::ONE),
        Aabb3::new(v(-1, -1, -1), v(3, 3, 3))
    );

    let far = Fixed::from_int(100);
    let ray = Ray3::new(v(-4, 1, 1), Vec3::X);
    assert_eq!(
        unit.ray_cast_range(&ray, far),
        Some((Fixed::from_int(4), Fixed::from_int(6)))
    );
    assert_eq!(unit.ray_cast(&ray, Fixed::from_int(3)), None);
    assert_eq!(
        unit.ray_cast(&Ray3::new(v(1, 1, 1), Vec3::Y), far),
        Some(Fixed::ZERO)
    );
    assert_eq!(unit.ray_cast(&Ray3::new(v(-4, 5, 1), Vec3::X), far), None);
    assert_eq!(unit.ray_cast(&Ray3::new(v(-4, 1, 1), -Vec3::X), far), None);
    let diagonal = Ray3::new(v(-3, -3, -3), v(1, 1, 1));
    assert_eq!(unit.ray_cast(&diagonal, far), Some(Fixed::from_int(3)));

    assert_eq!(
        Aabb3::from_sphere(v(1, 2, 3), Fixed::TWO),
        Aabb3::new(v(-1, 0, 1), v(3, 4, 5))
    );
    assert_eq!(
        Aabb3::from_capsule(v(0, 0, 0), v(0, 6, 0), Fixed::ONE),
        Aabb3::new(v(-1, -1, -1), v(1, 7, 1))
    );
    assert_eq!(unit.corners()[0], v(0, 0, 0));
    assert_eq!(unit.corners()[5], v(2, 0, 2));
    assert_eq!(unit.corners()[7], v(2, 2, 2));
    assert_eq!(unit.support(v(1, -1, 3)), v(2, 0, 2));
    assert_eq!(Aabb3::new(v(0, 0, 0), v(1, 5, 5)).longest_axis(), 1);
    assert!(
        unit.intersects_sphere(v(4, 1, 1), Fixed::TWO),
        "touching counts"
    );
    assert!(!unit.intersects_sphere(v(4, 1, 1), Fixed::TWO - Fixed::EPSILON));
    // Off a corner the distance is diagonal: 3-4-5 from (2, 2, 2).
    assert!(unit.intersects_sphere(v(5, 6, 2), Fixed::from_int(5)));
    assert!(!unit.intersects_sphere(v(5, 6, 2), Fixed::from_int(5) - Fixed::EPSILON));
    let ground = Plane3::new(Vec3::Y, Fixed::ZERO);
    assert_eq!(unit.side_of_plane(&ground), 0, "resting on it");
    assert_eq!(unit.translate(v(0, 1, 0)).side_of_plane(&ground), 1);
    assert_eq!(unit.translate(v(0, -3, 0)).side_of_plane(&ground), -1);
    assert_eq!(unit.translate(v(0, -1, 0)).side_of_plane(&ground), 0);

    // A transformed bound contains every transformed corner.
    let pose = Transform3::new(
        v(10, -4, 3),
        Quat::from_euler_yxz(
            Angle::from_degrees(33),
            Angle::from_degrees(-58),
            Angle::from_degrees(71),
        ),
    );
    let big = Aabb3::new(v(-300, -20, -7), v(450, 80, 9));
    let bound = big.transformed(&pose);
    for corner in 0..8 {
        let pick = |bit: i32, low: Fixed, high: Fixed| if corner & bit == 0 { low } else { high };
        let local = Vec3::new(
            pick(1, big.min.x, big.max.x),
            pick(2, big.min.y, big.max.y),
            pick(4, big.min.z, big.max.z),
        );
        assert!(
            bound.contains(pose.apply(local)),
            "corner {corner} escaped {bound:?}"
        );
    }
    // And is not much larger than it needs to be: within a hundredth of a unit.
    let tight = Aabb3::from_points(&[
        pose.apply(big.min),
        pose.apply(big.max),
        pose.apply(Vec3::new(big.min.x, big.max.y, big.min.z)),
        pose.apply(Vec3::new(big.max.x, big.min.y, big.min.z)),
        pose.apply(Vec3::new(big.min.x, big.min.y, big.max.z)),
        pose.apply(Vec3::new(big.max.x, big.max.y, big.min.z)),
        pose.apply(Vec3::new(big.max.x, big.min.y, big.max.z)),
        pose.apply(Vec3::new(big.min.x, big.max.y, big.max.z)),
    ]);
    assert!(vec_gap(bound.min, tight.min) < 700 && vec_gap(bound.max, tight.max) < 700);
    assert_eq!(Aabb3::EMPTY.transformed(&pose), Aabb3::EMPTY);
}

#[test]
fn planes_measure_project_and_stop_rays() {
    let floor = Plane3::from_points(v(0, 2, 0), v(0, 2, 1), v(1, 2, 0)).expect("not collinear");
    assert_eq!(floor, Plane3::new(Vec3::Y, Fixed::from_int(2)));
    assert_eq!(floor.signed_distance(v(7, 5, -3)), Fixed::from_int(3));
    assert_eq!(floor.signed_distance(v(7, 0, -3)), Fixed::from_int(-2));
    assert_eq!(floor.project(v(7, 5, -3)), v(7, 2, -3));
    assert_eq!(
        floor.flipped().signed_distance(v(0, 5, 0)),
        Fixed::from_int(-3)
    );
    let falling = Ray3::new(v(1, 10, 1), v(0, -2, 0));
    assert_eq!(floor.ray_cast(&falling), Some(Fixed::from_int(4)));
    assert_eq!(floor.ray_cast(&Ray3::new(v(1, 10, 1), Vec3::Y)), None);
    assert_eq!(floor.ray_cast(&Ray3::new(v(1, 10, 1), Vec3::X)), None);
    assert_eq!(
        floor.ray_cast(&Ray3::new(v(1, 2, 1), -Vec3::Y)),
        Some(Fixed::ZERO)
    );
    assert_eq!(
        Plane3::from_points(v(0, 0, 0), v(1, 1, 1), v(2, 2, 2)),
        None
    );
    assert_eq!(falling.at(Fixed::from_int(4)), v(1, 2, 1));
}

#[test]
fn flat_orientation_and_crossings_are_exact() {
    let p = Vec2::from_ints;
    assert_eq!(orient_2d(p(0, 0), p(1, 0), p(0, 1)), 1);
    assert_eq!(orient_2d(p(0, 0), p(0, 1), p(1, 0)), -1);
    assert_eq!(orient_2d(p(0, 0), p(2, 2), p(5, 5)), 0);
    // One raw unit off a long line is still a turn, and the right one.
    let nudged = Vec2::new(
        Fixed::from_int(50_000),
        Fixed::from_int(50_000) + Fixed::EPSILON,
    );
    assert_eq!(orient_2d(p(0, 0), p(100_000, 100_000), nudged), 1);

    assert!(point_in_triangle_2d(p(1, 1), p(0, 0), p(4, 0), p(0, 4)));
    assert!(
        point_in_triangle_2d(p(1, 1), p(0, 0), p(0, 4), p(4, 0)),
        "either winding"
    );
    assert!(
        point_in_triangle_2d(p(2, 2), p(0, 0), p(4, 0), p(0, 4)),
        "the edge is inside"
    );
    assert!(!point_in_triangle_2d(p(3, 3), p(0, 0), p(4, 0), p(0, 4)));

    let crossing = segment_intersection_2d(p(0, 0), p(4, 4), p(0, 4), p(4, 0));
    assert_eq!(crossing, Some((Fixed::HALF, Fixed::HALF)));
    assert_eq!(
        segment_intersection_point_2d(p(0, 0), p(4, 4), p(0, 4), p(4, 0)),
        Some(p(2, 2))
    );
    assert_eq!(
        segment_intersection_2d(p(0, 0), p(4, 0), p(4, 0), p(4, 9)),
        Some((Fixed::ONE, Fixed::ZERO)),
        "touching at an end counts"
    );
    assert_eq!(
        segment_intersection_2d(p(0, 0), p(1, 1), p(0, 4), p(4, 0)),
        None
    );
    assert_eq!(
        segment_intersection_2d(p(0, 0), p(4, 0), p(0, 1), p(4, 1)),
        None
    );
    assert_eq!(
        segment_intersection_2d(p(0, 0), p(4, 0), p(2, 0), p(6, 0)),
        None
    );
}
