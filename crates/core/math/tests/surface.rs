//! The convenience surface: constructors, operator forms, accessors and
//! the short helpers around the core routines, each checked against the
//! value it promises (worked by hand) and the edge cases its
//! documentation names — zero, negative, non-finite, degenerate.

use core::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use renew_math::{
    Aabb3, Affine2, Capsule, Color, Frustum, IVec2, JitterRng, Mat3, Mat4, Obb, Plane, Quat, Ray,
    Rect, Sphere, SphericalHarmonics9, Transform, TriangleRay, UVec2, Vec2, Vec3, Vec4,
    closest_point_on_triangle, closest_segment_parameters, segment_parameter_2d, smooth_damp, step,
    unpack_unorm16,
};

const EPS: f32 = 1e-5;

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= EPS * (1.0 + b.abs())
}

fn near2(a: Vec2, b: Vec2) -> bool {
    near(a.x, b.x) && near(a.y, b.y)
}

fn near3(a: Vec3, b: Vec3) -> bool {
    near(a.x, b.x) && near(a.y, b.y) && near(a.z, b.z)
}

// ---------------------------------------------------------------- vectors

#[test]
fn rounding_and_sign_per_component() {
    let v = Vec3::new(-1.5, 2.5, -0.25);
    assert_eq!(v.floor(), Vec3::new(-2.0, 2.0, -1.0));
    assert_eq!(v.ceil(), Vec3::new(-1.0, 3.0, -0.0));
    // Halves round away from zero.
    assert_eq!(v.round(), Vec3::new(-2.0, 3.0, -0.0));
    assert_eq!(v.signum(), Vec3::new(-1.0, 1.0, -1.0));
    // Signed zero keeps its sign; NaN stays NaN.
    let s = Vec2::new(0.0, -0.0).signum();
    assert_eq!((s.x, s.y), (1.0, -1.0));
    assert!(Vec2::new(f32::NAN, 1.0).signum().x.is_nan());
}

#[test]
fn component_division_and_its_assigning_form() {
    let v = Vec3::new(6.0, -3.0, 1.0);
    assert_eq!(
        v.component_div(Vec3::new(2.0, 3.0, 4.0)),
        Vec3::new(3.0, -1.0, 0.25)
    );
    // Division by zero is IEEE: signed infinities.
    let by_zero = Vec2::new(1.0, -1.0).component_div(Vec2::ZERO);
    assert_eq!((by_zero.x, by_zero.y), (f32::INFINITY, f32::NEG_INFINITY));

    let mut w = Vec4::new(8.0, 4.0, 2.0, 1.0);
    w /= Vec4::new(2.0, 4.0, 8.0, -1.0);
    assert_eq!(w, Vec4::new(4.0, 1.0, 0.25, -1.0));
}

#[test]
fn normalize_or_zero_reflection_and_projection() {
    assert_eq!(Vec3::ZERO.normalize_or_zero(), Vec3::ZERO);
    assert!(near3(
        Vec3::new(0.0, 3.0, 4.0).normalize_or_zero(),
        Vec3::new(0.0, 0.6, 0.8)
    ));

    // Off a floor, the vertical part turns over.
    assert_eq!(Vec2::new(3.0, -2.0).reflect(Vec2::Y), Vec2::new(3.0, 2.0));
    assert_eq!(Vec2::new(3.0, -2.0).reflect(Vec2::X), Vec2::new(-3.0, -2.0));

    assert_eq!(
        Vec2::new(3.0, 4.0).project_onto(Vec2::new(2.0, 0.0)),
        Vec2::new(3.0, 0.0)
    );
    assert!(near2(
        Vec2::new(1.0, 0.0).project_onto(Vec2::new(1.0, 1.0)),
        Vec2::new(0.5, 0.5)
    ));
    // No direction to project onto: zero, not NaN.
    assert_eq!(Vec2::new(3.0, 4.0).project_onto(Vec2::ZERO), Vec2::ZERO);
}

#[test]
fn swizzles_drop_the_trailing_component() {
    assert_eq!(Vec3::new(1.0, 2.0, 3.0).xy(), Vec2::new(1.0, 2.0));
    assert_eq!(
        Vec4::new(1.0, 2.0, 3.0, 4.0).xyz(),
        Vec3::new(1.0, 2.0, 3.0)
    );
}

#[test]
fn vector_smooth_damp_edges() {
    let (start, target) = (Vec2::ZERO, Vec2::new(10.0, 0.0));
    // No time passes: nothing moves, the velocity is kept.
    let velocity = Vec2::new(1.0, 2.0);
    assert_eq!(
        start.smooth_damp(target, velocity, 0.3, 100.0, 0.0),
        (start, velocity)
    );
    assert_eq!(
        start.smooth_damp(target, velocity, 0.3, 100.0, -1.0),
        (start, velocity)
    );

    // A fast run at the target that would carry it past lands on it and
    // stops there.
    let (position, velocity) =
        start.smooth_damp(target, Vec2::new(1000.0, 0.0), 0.1, f32::INFINITY, 0.5);
    assert_eq!(position, target);
    assert_eq!(velocity, Vec2::ZERO);

    // An ordinary step moves part of the way, never past.
    let (position, _) = Vec3::ZERO.smooth_damp(Vec3::X, Vec3::ZERO, 1.0, 10.0, 0.1);
    assert!(position.x > 0.0 && position.x < 1.0);
}

#[test]
fn rotating_towards_a_zero_target_shrinks_along_the_old_direction() {
    let v = Vec3::new(0.0, 4.0, 0.0);
    // Length moves toward zero by at most one, direction kept.
    assert!(near3(
        v.rotate_towards(Vec3::ZERO, 1.0, 1.0),
        Vec3::new(0.0, 3.0, 0.0)
    ));
    assert!(near3(v.rotate_towards(Vec3::ZERO, 1.0, 10.0), Vec3::ZERO));
    // From nothing toward something: grows along the target.
    assert!(near3(
        Vec3::ZERO.rotate_towards(v, 1.0, 1.0),
        Vec3::new(0.0, 1.0, 0.0)
    ));
}

// ---------------------------------------------------------------- integer vectors

#[test]
fn ivec2_component_operations() {
    let a = IVec2::from_array([3, -4]);
    assert_eq!(a, IVec2::new(3, -4));
    let b = IVec2::new(-1, 5);
    assert_eq!(a.min(b), IVec2::new(-1, -4));
    assert_eq!(a.max(b), IVec2::new(3, 5));
    assert_eq!(
        IVec2::new(9, -9).clamp(IVec2::splat(-2), IVec2::splat(2)),
        IVec2::new(2, -2)
    );
    assert_eq!(a.min_element(), -4);
    assert_eq!(a.dot(b), -23);
    assert_eq!(IVec2::new(-7, 0).signum(), IVec2::new(-1, 0));
    assert_eq!(IVec2::new(5, -5).signum(), IVec2::new(1, -1));

    assert_eq!(
        IVec2::new(i32::MAX, i32::MIN).saturating_add(IVec2::new(1, -1)),
        IVec2::new(i32::MAX, i32::MIN)
    );
    assert_eq!(
        IVec2::new(1, 2).saturating_add(IVec2::new(3, 4)),
        IVec2::new(4, 6)
    );

    assert_eq!(a - b, IVec2::new(4, -9));
    assert_eq!(a * b, IVec2::new(-3, -20));
    // Division truncates toward zero.
    assert_eq!(IVec2::new(7, -7) / 2, IVec2::new(3, -3));

    let mut c = IVec2::new(1, 1);
    c += IVec2::new(2, 3);
    assert_eq!(c, IVec2::new(3, 4));
    c -= IVec2::new(1, 1);
    assert_eq!(c, IVec2::new(2, 3));
    c *= -2;
    assert_eq!(c, IVec2::new(-4, -6));

    let from: IVec2 = [5, 6].into();
    assert_eq!(from, IVec2::new(5, 6));
    let back: [i32; 2] = from.into();
    assert_eq!(back, [5, 6]);
    let float: Vec2 = from.into();
    assert_eq!(float, Vec2::new(5.0, 6.0));
}

#[test]
fn uvec2_to_signed_clamps_at_the_top() {
    assert_eq!(UVec2::new(3, 4).as_ivec2(), IVec2::new(3, 4));
    assert_eq!(UVec2::new(u32::MAX, 7).as_ivec2(), IVec2::new(i32::MAX, 7));
    assert_eq!(UVec2::new(7, 1 << 31).as_ivec2(), IVec2::new(7, i32::MAX));
    // The largest value that fits passes through.
    assert_eq!(
        UVec2::splat(i32::MAX as u32).as_ivec2(),
        IVec2::splat(i32::MAX)
    );
}

// ---------------------------------------------------------------- scalars

#[test]
fn step_is_zero_below_the_edge_and_one_from_it() {
    assert_eq!(step(0.5, 0.25), 0.0);
    assert_eq!(step(0.5, 0.5), 1.0);
    assert_eq!(step(0.5, 0.75), 1.0);
    // NaN is not below the edge.
    assert_eq!(step(0.5, f32::NAN), 1.0);
}

#[test]
fn scalar_smooth_damp_never_passes_the_target() {
    // Rushing at the target with a long step: land and stop.
    assert_eq!(
        smooth_damp(0.0, 1.0, 100.0, 0.1, f32::INFINITY, 0.5),
        (1.0, 0.0)
    );
    // Coming down from above, the same.
    assert_eq!(
        smooth_damp(1.0, 0.0, -100.0, 0.1, f32::INFINITY, 0.5),
        (0.0, 0.0)
    );
}

#[test]
fn unorm16_unpacks_to_the_unit_interval() {
    assert_eq!(unpack_unorm16(0), 0.0);
    assert_eq!(unpack_unorm16(u16::MAX), 1.0);
    assert!(near(unpack_unorm16(32_768), 32_768.0 / 65_535.0));
}

#[test]
fn degenerate_segments_and_parameters() {
    // A segment of no length: its one point, parameter zero.
    let a = Vec2::new(2.0, 3.0);
    assert_eq!(segment_parameter_2d(Vec2::new(9.0, 9.0), a, a), 0.0);

    // The infinite lines meet beyond the second segment's end: the
    // second clamps to its end and the first is re-solved against it.
    let (s, t) = closest_segment_parameters(
        Vec3::ZERO,
        Vec3::new(10.0, 0.0, 0.0),
        Vec3::new(5.0, 2.0, 0.0),
        Vec3::new(5.0, 1.0, 0.0),
    );
    assert!(near(s, 0.5) && near(t, 1.0), "{s} {t}");

    // A triangle collapsed to a segment still answers with its edge.
    let foot = closest_point_on_triangle(
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::new(2.0, 0.0, 0.0),
    );
    assert!(near3(foot, Vec3::new(1.0, 0.0, 0.0)), "{foot:?}");
}

// ---------------------------------------------------------------- matrices

#[test]
fn mat3_defaults_arithmetic_and_normal_matrix() {
    assert_eq!(Mat3::default(), Mat3::IDENTITY);
    let d = Mat3::from_diagonal(Vec3::new(2.0, 4.0, 1.0));
    assert_eq!(d * 0.5, Mat3::from_diagonal(Vec3::new(1.0, 2.0, 0.5)));
    assert_eq!(
        d + Mat3::IDENTITY,
        Mat3::from_diagonal(Vec3::new(3.0, 5.0, 2.0))
    );
    // Normals of a stretched surface shrink by the stretch.
    let n = d.normal_matrix().unwrap();
    assert!(near3(n * Vec3::ONE, Vec3::new(0.5, 0.25, 1.0)));
    assert_eq!(Mat3::ZERO.normal_matrix(), None);
}

#[test]
fn mat4_from_mat3_axis_angle_and_operators() {
    assert_eq!(Mat4::default(), Mat4::IDENTITY);
    let m3 = Mat3::from_diagonal(Vec3::new(2.0, 3.0, 4.0));
    let m4 = Mat4::from_mat3(&m3);
    assert_eq!(
        m4 * Vec4::new(1.0, 1.0, 1.0, 1.0),
        Vec4::new(2.0, 3.0, 4.0, 1.0)
    );
    // No translation: a direction and a point agree.
    assert_eq!(m4.translation(), Vec3::ZERO);

    let turn = Mat4::from_axis_angle(Vec3::Z, FRAC_PI_2);
    assert!(near3(turn.transform_vector(Vec3::X), Vec3::Y));
    let mut twice = turn;
    twice *= turn;
    assert_eq!(twice, turn * turn);
    assert!(near3(twice.transform_vector(Vec3::X), -Vec3::X));
}

#[test]
fn affine2_surface() {
    assert_eq!(Affine2::default(), Affine2::IDENTITY);
    // Skew by 45° along x: y = 1 moves x by tan 45° = 1.
    let skew = Affine2::from_skew(FRAC_PI_4, 0.0);
    assert!(near2(skew * Vec2::new(0.0, 1.0), Vec2::new(1.0, 1.0)));
    assert!(near2(skew * Vec2::new(1.0, 0.0), Vec2::new(1.0, 0.0)));
    let skew_y = Affine2::from_skew(0.0, FRAC_PI_4);
    assert!(near2(skew_y * Vec2::new(1.0, 0.0), Vec2::new(1.0, 1.0)));

    let a = Affine2::from_translation(Vec2::new(2.0, 0.0));
    let b = Affine2::from_scale(Vec2::new(4.0, 2.0));
    let half = a.lerp(b, 0.5);
    assert_eq!(half * Vec2::new(1.0, 1.0), Vec2::new(3.5, 1.5));
    assert_eq!(a.lerp(b, 0.0), a);
    assert_eq!(a.lerp(b, 1.0), b);

    let mut both = a;
    both *= b;
    assert_eq!(both, a * b);
    assert_eq!(both * Vec2::ONE, Vec2::new(6.0, 2.0));

    let array = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    let m: Affine2 = array.into();
    assert_eq!(m, Affine2::from_cols_array(&array));
    let back: [f32; 6] = m.into();
    assert_eq!(back, array);
}

#[test]
fn transform_surface() {
    assert_eq!(Transform::default(), Transform::IDENTITY);
    let scaled = Transform::from_scale(Vec3::new(2.0, 4.0, 8.0));
    assert_eq!(scaled.translation, Vec3::ZERO);
    assert_eq!(scaled.rotation, Quat::IDENTITY);
    assert_eq!(
        scaled.inverse_transform_vector(Vec3::new(2.0, 4.0, 8.0)),
        Vec3::ONE
    );

    let quarter = Quat::from_axis_angle(Vec3::Y, FRAC_PI_2);
    let t = Transform::IDENTITY
        .with_translation(Vec3::new(1.0, 2.0, 3.0))
        .with_rotation(quarter);
    assert_eq!(t.translation, Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(t.rotation, quarter);
    // Rotation then the inverse: back where it began.
    assert!(near3(
        t.inverse_transform_vector(t.transform_vector(Vec3::X)),
        Vec3::X
    ));

    let mut moving = Transform::from_rotation(quarter);
    moving.translate(Vec3::X);
    assert_eq!(moving.translation, Vec3::X);
    // A quarter turn about +Y takes local +Z to world +X.
    moving.translate_local(Vec3::Z);
    assert!(near3(moving.translation, Vec3::new(2.0, 0.0, 0.0)));

    let mut turning = Transform::IDENTITY;
    turning.rotate(quarter);
    turning.rotate(quarter);
    assert!(near3(turning.transform_vector(Vec3::Z), -Vec3::Z));
    let mut local = Transform::from_rotation(Quat::from_axis_angle(Vec3::X, FRAC_PI_2));
    local.rotate_local(quarter);
    // Local first: Y-quarter takes +Z to +X, then the X-quarter leaves +X.
    assert!(near3(local.transform_vector(Vec3::Z), Vec3::X));

    let mut looker = Transform::from_translation(Vec3::new(0.0, 0.0, 5.0));
    looker.look_at(Vec3::ZERO, Vec3::Y);
    // Local +Z is forward: toward the target.
    assert!(near3(looker.forward(), -Vec3::Z));

    let m: Mat4 = t.into();
    assert_eq!(m, t.to_mat4());
}

// ---------------------------------------------------------------- shapes

#[test]
fn aabb_point_queries() {
    let b = Aabb3::new(Vec3::ZERO, Vec3::ONE);
    assert!(b.contains_point(Vec3::splat(0.5)));
    assert!(b.contains_point(Vec3::ONE));
    assert!(!b.contains_point(Vec3::new(1.5, 0.5, 0.5)));
    assert_eq!(b.distance_squared_to_point(Vec3::splat(0.5)), 0.0);
    assert_eq!(b.distance_squared_to_point(Vec3::new(3.0, 0.5, -2.0)), 8.0);
}

#[test]
fn capsule_derived_shapes_and_obb_test() {
    let c = Capsule::new(Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 5.0, 0.0), 0.5);
    assert_eq!(c.center(), Vec3::new(0.0, 3.0, 0.0));
    let s = c.bounding_sphere();
    assert_eq!(s.center, Vec3::new(0.0, 3.0, 0.0));
    assert_eq!(s.radius, 2.5);

    let touching = Obb::new(Vec3::new(1.0, 3.0, 0.0), Vec3::splat(0.5), Quat::IDENTITY);
    let away = Obb::new(Vec3::new(1.1, 3.0, 0.0), Vec3::splat(0.5), Quat::IDENTITY);
    assert!(c.intersects_obb(touching));
    assert!(!c.intersects_obb(away));
    assert_eq!(c.intersects_obb(touching), touching.intersects_capsule(c));
}

#[test]
fn obbs_separated_only_along_an_edge_cross_axis() {
    // Two unit cubes tipped 45° about different axes, placed along the
    // cross product of one edge of each: no face separates them, the
    // edge-edge axis does.
    let a = Obb::new(
        Vec3::ZERO,
        Vec3::ONE,
        Quat::from_axis_angle(Vec3::X, FRAC_PI_4),
    );
    let b_rotation = Quat::from_axis_angle(Vec3::Y, FRAC_PI_4);
    let axis = Vec3::new(1.0, 1.0, -1.0).normalize();
    // Each cube reaches 1/√3 + 2/√6 ≈ 1.394 along that axis.
    let apart = Obb::new(axis * 2.9, Vec3::ONE, b_rotation);
    assert!(!a.intersects_obb(apart));
    assert!(!apart.intersects_obb(a));
    let overlapping = Obb::new(axis * 2.7, Vec3::ONE, b_rotation);
    assert!(a.intersects_obb(overlapping));
}

#[test]
fn sphere_union_and_bounds() {
    let small = Sphere::new(Vec3::new(1.0, 0.0, 0.0), 1.0);
    let big = Sphere::new(Vec3::ZERO, 5.0);
    // Either order: the one that holds the other.
    assert_eq!(small.union(big), big);
    assert_eq!(big.union(small), big);
    let b = small.aabb();
    assert_eq!(b.min(), Vec3::new(0.0, -1.0, -1.0));
    assert_eq!(b.max(), Vec3::new(2.0, 1.0, 1.0));
}

#[test]
fn plane_flipped_faces_the_other_way() {
    let floor = Plane::new(Vec3::Y, -2.0);
    let ceiling = floor.flipped();
    assert_eq!(ceiling, Plane::new(-Vec3::Y, 2.0));
    let p = Vec3::new(4.0, 5.0, 6.0);
    assert_eq!(ceiling.signed_distance(p), -floor.signed_distance(p));
    assert_eq!(ceiling.flipped(), floor);
}

#[test]
fn rect_surface() {
    let r = Rect::from_min_size(Vec2::new(1.0, 2.0), Vec2::new(3.0, 4.0));
    assert_eq!(
        r,
        Rect::from_min_max(Vec2::new(1.0, 2.0), Vec2::new(4.0, 6.0))
    );
    assert_eq!((r.x(), r.y()), (1.0, 2.0));
    assert_eq!(r.area(), 12.0);
    // An inverted rectangle has no area, not a negative one.
    assert_eq!(Rect::from_min_max(Vec2::ONE, Vec2::ZERO).area(), 0.0);
    assert_eq!(
        Rect::from_min_max(Vec2::ZERO, Vec2::new(-1.0, 5.0)).area(),
        0.0
    );

    assert_eq!(
        Rect::from_corners(Vec2::new(4.0, 2.0), Vec2::new(1.0, 6.0)),
        r
    );
    assert_eq!(
        r.corners(),
        [
            Vec2::new(1.0, 2.0),
            Vec2::new(4.0, 2.0),
            Vec2::new(4.0, 6.0),
            Vec2::new(1.0, 6.0)
        ]
    );
    assert_eq!(
        r.including(Vec2::new(0.0, 10.0)),
        Rect::from_min_max(Vec2::new(0.0, 2.0), Vec2::new(4.0, 10.0))
    );
    assert_eq!(r.including(Vec2::new(2.0, 3.0)), r);
    assert_eq!(
        r.expand(1.0),
        Rect::from_min_max(Vec2::new(0.0, 1.0), Vec2::new(5.0, 7.0))
    );
    assert_eq!(r.expand(-1.0), r.inset(1.0));
    // A negative factor mirrors; the corners are put back in order.
    assert_eq!(
        r.scale(Vec2::new(-1.0, 2.0)),
        Rect::from_min_max(Vec2::new(-4.0, 4.0), Vec2::new(-1.0, 12.0))
    );
    let other = Rect::from_min_max(Vec2::ZERO, Vec2::ONE);
    assert_eq!(r.lerp(other, 0.0), r);
    assert_eq!(r.lerp(other, 1.0), other);
    assert_eq!(
        r.lerp(other, 0.5),
        Rect::from_min_max(Vec2::new(0.5, 1.0), Vec2::new(2.5, 3.5))
    );
}

// ---------------------------------------------------------------- colour

#[test]
fn colour_surface() {
    assert_eq!(Color::default(), Color::WHITE);
    assert_eq!(
        Color::from_linear_rgba8([255, 0, 51, 255]),
        Color::rgba(1.0, 0.0, 0.2, 1.0)
    );
    assert_eq!(
        Color::from_linear_rgba8(Color::rgba(1.0, 0.0, 0.2, 1.0).to_linear_rgba8()),
        Color::rgba(1.0, 0.0, 0.2, 1.0)
    );

    let c = Color::rgba(0.1, 0.2, 0.3, 0.4);
    assert_eq!(c.to_vec4(), Vec4::new(0.1, 0.2, 0.3, 0.4));
    assert_eq!(Color::from_vec4(c.to_vec4()), c);
    let array: [f32; 4] = c.into();
    assert_eq!(array, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(Color::from(array), c);

    assert_eq!(
        Color::rgba(1.0, 0.5, 0.0, 0.5) + Color::rgba(0.5, 0.5, 0.25, 0.5),
        Color::rgba(1.5, 1.0, 0.25, 1.0)
    );
    let wild = Color::rgba(-1.0, 0.5, 2.0, f32::INFINITY).clamped();
    assert_eq!(wild, Color::rgba(0.0, 0.5, 1.0, 1.0));

    // Green is a third of the way round the wheel.
    let (hue, saturation, value) = Color::GREEN.to_hsv();
    assert!(near(hue, 120.0) && near(saturation, 1.0) && near(value, 1.0));
    let (hue, _, _) = Color::CYAN.to_hsv();
    assert!(near(hue, 180.0), "{hue}");
}

// ---------------------------------------------------------------- the rest

#[test]
fn spherical_harmonics_default_and_accumulate() {
    assert_eq!(SphericalHarmonics9::default(), SphericalHarmonics9::ZERO);
    let mut sum = SphericalHarmonics9::from_ambient(Vec3::ONE);
    sum += SphericalHarmonics9::from_ambient(Vec3::new(1.0, 0.0, 2.0));
    let expected = SphericalHarmonics9::from_ambient(Vec3::new(2.0, 1.0, 3.0));
    for (got, want) in sum.coefficients.iter().zip(expected.coefficients) {
        assert!(near3(*got, want));
    }
}

#[test]
fn jitter_unit_circle_points_are_unit_and_spread() {
    let mut rng = JitterRng::new(7);
    let mut sum = Vec2::ZERO;
    for _ in 0..256 {
        let p = rng.on_unit_circle();
        assert!((p.length() - 1.0).abs() < 1e-5);
        sum += p;
    }
    // Uniform angles average near the centre.
    assert!(sum.length() / 256.0 < 0.15, "{sum:?}");
}

#[test]
fn quat_compound_product() {
    let q = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2);
    let mut r = q;
    r *= q;
    assert_eq!(r, q * q);
    assert!(near3(r * Vec3::X, -Vec3::X));
}

#[test]
fn triangle_behind_the_ray_is_missed() {
    let ray = Ray::new(Vec3::ZERO, Vec3::Z);
    let (a, b, c) = (
        Vec3::new(-1.0, -1.0, -2.0),
        Vec3::new(1.0, -1.0, -2.0),
        Vec3::new(0.0, 1.0, -2.0),
    );
    let prepared = TriangleRay::new(ray);
    assert_eq!(prepared.intersect(a, b, c), None);
    assert_eq!(prepared.intersect_barycentric(a, c, b), None);
    // The same triangle in front is hit at its distance.
    let front = |p: Vec3| Vec3::new(p.x, p.y, -p.z);
    assert_eq!(prepared.intersect(front(a), front(b), front(c)), Some(2.0));
}

/// The same homogeneous matrix with every element negated.
fn negated(matrix: &Mat4) -> Mat4 {
    let cols = matrix.cols.map(|col| -col);
    Mat4::from_cols(cols[0], cols[1], cols[2], cols[3])
}

#[test]
fn unprojection_does_not_depend_on_the_matrix_scale() {
    let view = Mat4::look_at(Vec3::new(1.0, 2.0, 5.0), Vec3::ZERO, Vec3::Y);
    let inverse = (Mat4::perspective(1.0, 1.5, 0.1, 100.0) * view)
        .inverse()
        .unwrap();
    // A homogeneous matrix and its negative are the same projection: the
    // picking ray and the cascade corners must not change with the sign.
    let ray = Ray::from_ndc(&inverse, 0.25, -0.5).unwrap();
    let flipped = Ray::from_ndc(&negated(&inverse), 0.25, -0.5).unwrap();
    assert!(near3(ray.origin, flipped.origin));
    assert!(near3(ray.direction, flipped.direction));

    let corners = Frustum::split_corners(&inverse, 1.0, 10.0).unwrap();
    let flipped = Frustum::split_corners(&negated(&inverse), 1.0, 10.0).unwrap();
    for (a, b) in corners.iter().zip(&flipped) {
        assert!((*a - *b).length() < 1e-3, "{a:?} {b:?}");
    }
}

#[test]
fn degenerate_unprojections_are_refused() {
    // Corner lines of sight that all lie in a plane through the eye have
    // no depth to measure a distance along.
    let flat = Mat4::from_cols(Vec4::X, Vec4::Y, Vec4::W, Vec4::W);
    assert_eq!(Frustum::split_corners(&flat, 1.0, 2.0), None);
    assert_eq!(
        Frustum::camera_split_corners(&flat, &Mat4::IDENTITY, 1.0, 2.0),
        None
    );

    // A matrix that sends the middle depth to infinity leaves the line
    // of sight's direction undecidable.
    let midpoint_at_infinity = Mat4::from_cols(
        Vec4::X,
        Vec4::Y,
        Vec4::new(0.0, 0.0, 0.0, 2.0),
        Vec4::new(1.0, 1.0, 0.0, -1.0),
    );
    assert_eq!(Ray::from_ndc(&midpoint_at_infinity, 0.0, 0.0), None);
}

/// A triangle whose corners coincide or line up is the segments it
/// collapses to, whichever corners they are.
#[test]
fn degenerate_triangles_answer_as_their_segments() {
    use renew_math::closest_point_on_segment;
    let line = |x: i8| Vec3::new(f32::from(x), 0.0, 0.0);
    for a in -2..=2 {
        for b in -2..=2 {
            for c in -2..=2 {
                for px in -3i8..=3 {
                    for py in 0i8..=1 {
                        let (a, b, c) = (line(a), line(b), line(c));
                        let p = Vec3::new(f32::from(px), f32::from(py), 0.0);
                        let got = (closest_point_on_triangle(p, a, b, c) - p).length();
                        let best = [(a, b), (b, c), (c, a)]
                            .map(|(s, e)| (closest_point_on_segment(p, s, e) - p).length())
                            .into_iter()
                            .fold(f32::INFINITY, f32::min);
                        assert!(
                            near(got, best),
                            "p {p:?} on {a:?} {b:?} {c:?}: {got} vs {best}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn components_are_writable_by_number() {
    let mut v = Vec4::ZERO;
    for (i, value) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
        v[i] = value;
    }
    assert_eq!(v, Vec4::new(1.0, 2.0, 3.0, 4.0));
    let mut p = Vec2::new(1.0, 2.0);
    p[1] += 3.0;
    assert_eq!(p, Vec2::new(1.0, 5.0));
    let mut q = Vec3::ZERO;
    q[2] = -1.0;
    assert_eq!((q[0], q[1], q[2]), (0.0, 0.0, -1.0));
}

/// Past the last component is a contract violation, caught by a debug
/// assertion; a release build answers the last component instead of
/// reading out of bounds.
#[cfg(not(debug_assertions))]
#[test]
fn an_index_past_the_end_answers_the_last_component_in_release() {
    let mut v = Vec3::new(1.0, 2.0, 3.0);
    assert_eq!(v[7], 3.0);
    v[9] = 5.0;
    assert_eq!(v, Vec3::new(1.0, 2.0, 5.0));
    assert_eq!(Vec2::new(1.0, 2.0)[2], 2.0);
    assert_eq!(Vec4::new(1.0, 2.0, 3.0, 4.0)[4], 4.0);
}
