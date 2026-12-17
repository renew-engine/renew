//! The convenience layer: guarded division, smoothing, precise unit vectors,
//! angles between vectors, and the small linear solve.

use renew_fixed::{Angle, Fixed, Mat3, Quat, Vec2, Vec3};

fn gap(a: Fixed, b: Fixed) -> i64 {
    (a.to_bits() - b.to_bits()).abs()
}

fn vec_gap(a: Vec3, b: Vec3) -> i64 {
    gap(a.x, b.x).max(gap(a.y, b.y)).max(gap(a.z, b.z))
}

fn angle_gap(a: Angle, b: Angle) -> i64 {
    (a - b).signed_bits().abs()
}

#[test]
fn guarded_arithmetic_answers_where_the_operators_refuse() {
    let (six, three) = (Fixed::from_int(6), Fixed::from_int(3));
    assert_eq!(six.div_or(three, Fixed::ONE), Fixed::TWO);
    assert_eq!(six.div_or(Fixed::ZERO, Fixed::ONE), Fixed::ONE);
    assert_eq!(Fixed::MAX.div_or(Fixed::EPSILON, Fixed::ONE), Fixed::ONE);
    assert_eq!(six.div_or_zero(Fixed::ZERO), Fixed::ZERO);
    assert_eq!(Fixed::from_int(-4).sqrt_or_zero(), Fixed::ZERO);
    assert_eq!(Fixed::from_int(9).sqrt_or_zero(), three);

    assert_eq!(
        Fixed::from_int(5).remap(
            Fixed::ZERO,
            Fixed::from_int(10),
            Fixed::from_int(100),
            Fixed::from_int(200)
        ),
        Fixed::from_int(150)
    );
    assert_eq!(six.remap(three, three, Fixed::ONE, Fixed::TWO), Fixed::ONE);
    assert_eq!(
        Fixed::from_int(370).wrap(Fixed::ZERO, Fixed::from_int(360)),
        Fixed::from_int(10)
    );
    assert_eq!(
        Fixed::from_int(-190).wrap(Fixed::from_int(-180), Fixed::from_int(180)),
        Fixed::from_int(170)
    );
    assert_eq!(Fixed::from_int(7).ping_pong(Fixed::from_int(5)), three);
    assert_eq!(
        Fixed::from_int(-2).ping_pong(Fixed::from_int(5)),
        Fixed::TWO
    );
}

#[test]
fn smoothing_is_independent_of_the_step_and_settles() {
    let (start, target, rate) = (Fixed::ZERO, Fixed::from_int(10), Fixed::from_int(3));
    let whole = start.damp(target, rate, Fixed::from_ratio(1, 2));
    let halves = start.damp(target, rate, Fixed::from_ratio(1, 4)).damp(
        target,
        rate,
        Fixed::from_ratio(1, 4),
    );
    assert!(gap(whole, halves) <= 4, "{whole:?} vs {halves:?}");
    // 1 − e^(−1.5) of the way there.
    assert!(
        gap(
            whole,
            Fixed::from_int(10) - Fixed::from_int(10) * Fixed::from_ratio(-3, 2).exp()
        ) <= 2
    );
    assert_eq!(start.damp(target, rate, Fixed::ZERO), start);

    // The spring starts from rest, never overshoots, and arrives.
    let (mut value, mut velocity) = (Fixed::ZERO, Fixed::ZERO);
    let dt = Fixed::from_ratio(1, 64);
    for _ in 0..400 {
        let (next, speed) = value.smooth_damp(target, velocity, Fixed::HALF, dt);
        assert!(next >= value && next <= target, "{next:?} left the path");
        (value, velocity) = (next, speed);
    }
    assert!(gap(value, target) <= 64, "settled at {value:?}");
    assert_eq!(
        value.smooth_damp(target, velocity, Fixed::ZERO, dt),
        (target, Fixed::ZERO)
    );
    // One step of a second is the same curve as sixty-four of a sixty-fourth.
    let (coarse, _) = Fixed::ZERO.smooth_damp(target, Fixed::ZERO, Fixed::TWO, Fixed::ONE);
    let (mut fine, mut speed) = (Fixed::ZERO, Fixed::ZERO);
    for _ in 0..64 {
        (fine, speed) = fine.smooth_damp(target, speed, Fixed::TWO, dt);
    }
    assert!(gap(coarse, fine) <= 64, "{coarse:?} vs {fine:?}");
}

#[test]
fn unit_vectors_are_rounded_to_nearest_at_every_magnitude() {
    assert_eq!(
        Vec3::from_ints(3, 0, 4).unit(),
        Some(Vec3::new(
            Fixed::from_ratio(3, 5),
            Fixed::ZERO,
            Fixed::from_ratio(4, 5),
        ))
    );
    assert_eq!(Vec3::ZERO.unit(), None);
    assert_eq!(Vec3::ZERO.unit_or(Vec3::Y), Vec3::Y);
    // One raw unit long, and the top of the range: the same direction.
    let tiny = Vec3::new(Fixed::ZERO, Fixed::EPSILON, Fixed::ZERO);
    assert_eq!(tiny.unit(), Some(Vec3::Y));
    assert_eq!(
        Vec3::new(Fixed::MIN, Fixed::ZERO, Fixed::ZERO).unit(),
        Some(-Vec3::X)
    );
    let (unit, length) = Vec3::from_ints(0, -7, 0)
        .unit_and_length()
        .expect("non-zero");
    assert_eq!((unit, length), (-Vec3::Y, Fixed::from_int(7)));
    assert_eq!(
        Vec2::from_ints(-5, 12).unit(),
        Some(Vec2::new(
            Fixed::from_ratio(-5, 13),
            Fixed::from_ratio(12, 13),
        ))
    );
    // The squared length of a unit vector is one to a couple of raw units.
    for v in [
        Vec3::from_ints(1, 2, 3),
        Vec3::from_ints(-70, 3, 11),
        Vec3::new(
            Fixed::from_bits(5),
            Fixed::from_bits(-3),
            Fixed::from_bits(9),
        ),
    ] {
        let unit = v.unit().expect("non-zero");
        assert!(gap(unit.length_squared(), Fixed::ONE) <= 3, "{unit:?}");
    }
    // An exact cross product of two short edges still has a direction.
    let (a, b) = (
        Vec3::new(Fixed::from_bits(3), Fixed::ZERO, Fixed::ZERO),
        Vec3::new(Fixed::from_bits(1), Fixed::from_bits(2), Fixed::ZERO),
    );
    assert_eq!(a.cross(b), Vec3::ZERO, "the rounded product has lost it");
    assert_eq!(a.cross_unit(b), Some(Vec3::Z));
    assert_eq!(a.cross_unit(a), None);
}

#[test]
fn angles_between_vectors_are_exact_where_they_can_be() {
    let (x, y) = (Vec3::X, Vec3::Y);
    assert_eq!(x.angle_between(y), Angle::QUARTER);
    assert_eq!(x.angle_between(-x), Angle::HALF);
    assert_eq!(x.angle_between(x * Fixed::from_int(9)), Angle::ZERO);
    assert_eq!(
        Vec3::from_ints(1, 1, 0).angle_between(x),
        Angle::from_turn_ratio(1, 8)
    );
    assert_eq!(Vec3::ZERO.angle_between(x), Angle::ZERO);
    // A hair apart: the arccosine route would report zero.
    let near = Vec3::new(Fixed::from_int(100), Fixed::EPSILON, Fixed::ZERO);
    assert!(near.angle_between(Vec3::from_ints(100, 0, 0)).to_bits() > 0);

    assert_eq!(x.signed_angle_about(y, Vec3::Z), Angle::QUARTER);
    assert_eq!(y.signed_angle_about(x, Vec3::Z), Angle::THREE_QUARTERS);
    // The component along the axis is ignored, and the axis need not be unit.
    let lifted = Vec3::from_ints(0, 4, 9);
    assert_eq!(
        x.signed_angle_about(lifted, Vec3::from_ints(0, 0, 5)),
        Angle::QUARTER
    );
    assert_eq!(
        Vec3::Z.signed_angle_about(x, y),
        Angle::QUARTER,
        "yaw turns +Z towards +X"
    );

    let (flat_x, flat_y) = (Vec2::X, Vec2::Y);
    assert_eq!(flat_x.signed_angle_to(flat_y), Angle::QUARTER);
    assert_eq!(flat_y.signed_angle_to(flat_x), Angle::THREE_QUARTERS);
    assert_eq!(flat_x.cross_wide(flat_y).signum(), 1);
    assert_eq!(Vec2::from_ints(2, 2).angle(), Angle::from_turn_ratio(1, 8));
    let (sin, cos) = Angle::from_degrees(30).sin_cos();
    assert_eq!(
        Vec2::from_angle(Angle::from_degrees(30)),
        Vec2::new(cos, sin)
    );
}

#[test]
fn a_linear_solve_matches_the_inverse_and_survives_scale() {
    let m = Mat3::from_cols(
        Vec3::from_ints(2, 1, 0),
        Vec3::from_ints(-1, 3, 1),
        Vec3::from_ints(0, 2, 4),
    );
    let x = Vec3::new(
        Fixed::from_ratio(7, 3),
        Fixed::from_int(-2),
        Fixed::from_ratio(1, 9),
    );
    let solved = m.solve(m * x).expect("invertible");
    assert!(vec_gap(solved, x) <= 2, "{solved:?}");
    assert_eq!(Mat3::ZERO.solve(x), None);
    assert_eq!(Mat3::IDENTITY.solve(x), Some(x));
    // A stiff block: tiny diagonal, large right-hand side.
    let stiff = Mat3::from_diagonal(Vec3::splat(Fixed::from_milli(4)));
    let answer = stiff.solve(Vec3::from_ints(1, 2, 3)).expect("invertible");
    assert!(
        gap(answer.y, Fixed::from_int(2) / Fixed::from_milli(4)) <= 2,
        "{answer:?}"
    );

    assert_eq!(m.at(1, 2), Fixed::from_int(2));
    assert_eq!(m.trace(), Fixed::from_int(9));
    // A diagonal tensor turned a quarter about z exchanges its x and y.
    let inertia = Mat3::from_diagonal(Vec3::from_ints(1, 2, 3));
    let turned = inertia.similarity(&Quat::from_axis_angle(Vec3::Z, Angle::QUARTER).to_mat3());
    assert!(
        vec_gap(turned.diagonal(), Vec3::from_ints(2, 1, 3)) <= 2,
        "{turned:?}"
    );

    // The rotation between two orientations is what integrates one to the other.
    let from = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(20));
    let to = Quat::from_euler_yxz(
        Angle::from_degrees(50),
        Angle::from_degrees(10),
        Angle::ZERO,
    );
    let step = from.scaled_axis_to(to);
    let reached = from.integrate(step, Fixed::ONE);
    assert!(
        angle_gap(reached.angle_to(to), Angle::ZERO) <= 60_000,
        "{reached:?} vs {to:?}"
    );
}

#[test]
fn the_fine_scalar_holds_what_a_reciprocal_needs() {
    use renew_fixed::{Fine, FineMat3, FineVec3};

    // A one-tonne body. At sixteen fractional bits its inverse mass is one
    // part in 131 out; at thirty-two, a few parts in a million.
    let mass = Fixed::from_int(1000);
    let coarse = mass.recip();
    let fine = Fine::recip_of(mass);
    let impulse = Fixed::from_int(50_000);
    assert_eq!(fine.mul_fixed(impulse), Fixed::from_int(50));
    assert!(
        gap(coarse * impulse, Fixed::from_int(50)) > 10_000,
        "the reason this type exists"
    );
    assert_eq!(fine, Fine::from_ratio(1, 1000));
    assert!(gap(fine.recip_to_fixed(), mass) <= 16);
    assert_eq!(Fine::recip_of_or_zero(Fixed::ZERO), Fine::ZERO);
    assert_eq!(Fine::recip_of_or_zero(Fixed::from_int(-3)), Fine::ZERO);
    assert_eq!(Fine::recip_of(Fixed::ZERO), Fine::MAX);

    assert_eq!(
        Fine::from_fixed(Fixed::from_ratio(-7, 4)).to_fixed(),
        Fixed::from_ratio(-7, 4)
    );
    assert_eq!(Fine::ONE.scale(Fixed::HALF), Fine::from_ratio(1, 2));
    assert_eq!(
        Fine::from_ratio(3, 2) * Fine::from_ratio(1, 2),
        Fine::from_ratio(3, 4)
    );
    assert_eq!(Fine::from_ratio(1, 4).sqrt(), Fine::from_ratio(1, 2));
    assert_eq!(Fine::from_ratio(1, 4).recip(), Fine::from_ratio(4, 1));
    assert_eq!(Fine::ONE.checked_div(Fine::ZERO), None);
    assert_eq!(
        Fine::ONE.checked_div(Fine::from_ratio(4, 1)),
        Some(Fine::from_ratio(1, 4))
    );
    assert_eq!(Fine::MAX + Fine::ONE, Fine::MAX);
    assert_eq!(
        (Fine::ONE - Fine::from_ratio(1, 4)).to_f64().to_bits(),
        0.75f64.to_bits()
    );
    assert_eq!(
        [Fine::ONE, Fine::ONE].into_iter().sum::<Fine>(),
        Fine::from_ratio(2, 1)
    );

    // An inertia tensor of thousands inverts to elements of thousandths.
    let inertia = Mat3::from_diagonal(Vec3::from_ints(1000, 2000, 4000));
    let inverse = FineMat3::inverse_of(&inertia).expect("invertible");
    assert_eq!(inverse.cols[0].x, Fine::from_ratio(1, 1000));
    assert_eq!(inverse.cols[2].z, Fine::from_ratio(1, 4000));
    assert_eq!(inverse.cols[1].x, Fine::ZERO);
    let torque = Vec3::from_ints(3000, 3000, 3000);
    assert_eq!(
        inverse.mul_vec(torque),
        Vec3::new(
            Fixed::from_int(3),
            Fixed::from_ratio(3, 2),
            Fixed::from_ratio(3, 4),
        )
    );
    // Kept fine, the same product shows the reciprocal's own rounding: a
    // thousandth is not a binary fraction, and 3000 of them are 3 less a
    // few parts in ten million.
    let kept = inverse.mul_vec_fine(torque).dot(Vec3::X);
    assert!(
        (kept.to_bits() - Fine::from_ratio(3, 1).to_bits()).abs() <= 3000,
        "{kept:?}"
    );
    assert_eq!(FineMat3::inverse_of(&Mat3::ZERO), None);
    // A full matrix against the rounded inverse.
    let full = Mat3::from_cols(
        Vec3::from_ints(2, 1, 0),
        Vec3::from_ints(-1, 3, 1),
        Vec3::from_ints(0, 2, 4),
    );
    let fine_inverse = FineMat3::inverse_of(&full).expect("invertible").to_mat3();
    let plain_inverse = full.inverse().expect("invertible");
    for i in 0..3 {
        assert!(vec_gap(fine_inverse.col(i), plain_inverse.col(i)) <= 1);
    }

    // Turned a quarter about z, the x and y inverse inertias change places.
    let turned = inverse.similarity(&Quat::from_axis_angle(Vec3::Z, Angle::QUARTER).to_mat3());
    assert!((turned.cols[0].x.to_bits() - Fine::from_ratio(1, 2000).to_bits()).abs() <= 2);
    assert!((turned.cols[1].y.to_bits() - Fine::from_ratio(1, 1000).to_bits()).abs() <= 2);
    assert_eq!(turned.cols[2].z, Fine::from_ratio(1, 4000));
    assert_eq!(FineMat3::IDENTITY.mul_vec(torque), torque);
    assert_eq!(
        FineVec3::recip_of_or_zero(Vec3::from_ints(4, 0, -1)).component_mul(torque),
        Vec3::new(Fixed::from_int(750), Fixed::ZERO, Fixed::ZERO,)
    );
    let doubled = (inverse + inverse - inverse).scale(Fixed::TWO).cols[0].x;
    assert!((doubled.to_bits() - Fine::from_ratio(1, 500).to_bits()).abs() <= 1);
}

#[test]
fn curve_segments_hit_their_ends_and_move_with_their_points() {
    let points = [
        Vec3::from_ints(0, 0, 0),
        Vec3::from_ints(2, 5, -1),
        Vec3::from_ints(6, 5, 3),
        Vec3::from_ints(8, 0, 4),
    ];
    let [p0, p1, p2, p3] = points;
    let (zero, one) = (Fixed::ZERO, Fixed::ONE);
    assert_eq!(Vec3::cubic_bezier(p0, p1, p2, p3, zero), p0);
    assert_eq!(Vec3::cubic_bezier(p0, p1, p2, p3, one), p3);
    // The midpoint of a cubic is (p0 + 3p1 + 3p2 + p3) / 8, exactly here.
    assert_eq!(
        Vec3::cubic_bezier(p0, p1, p2, p3, Fixed::HALF),
        Vec3::new(
            Fixed::from_int(4),
            Fixed::from_ratio(15, 4),
            Fixed::from_ratio(5, 4),
        )
    );
    assert_eq!(
        Vec3::cubic_bezier_tangent(p0, p1, p2, p3, zero),
        (p1 - p0) * Fixed::from_int(3)
    );
    assert_eq!(
        Vec3::cubic_bezier_tangent(p0, p1, p2, p3, one),
        (p3 - p2) * Fixed::from_int(3)
    );
    assert_eq!(
        Vec3::quadratic_bezier(p0, p1, p2, Fixed::HALF),
        Vec3::new(
            Fixed::from_ratio(5, 2),
            Fixed::from_ratio(15, 4),
            Fixed::from_ratio(1, 4),
        )
    );
    assert_eq!(Vec3::catmull_rom(p0, p1, p2, p3, zero), p1);
    assert_eq!(Vec3::catmull_rom(p0, p1, p2, p3, one), p2);
    // Through collinear, evenly spaced points the spline is the line.
    let line = |index: i32| Vec2::from_ints(index * 3, index * -2);
    assert_eq!(
        Vec2::catmull_rom(line(0), line(1), line(2), line(3), Fixed::from_ratio(1, 4)),
        Vec2::new(Fixed::from_ratio(15, 4), Fixed::from_ratio(-5, 2))
    );
    assert_eq!(Vec3::hermite(p0, p1, p2, p3, zero), p0);
    assert_eq!(Vec3::hermite(p0, p1, p2, p3, one), p2);
    assert_eq!(
        Fixed::hermite(zero, zero, one, zero, Fixed::HALF),
        Fixed::HALF
    );

    // Moving every control point moves the curve by exactly as much, however
    // far that is: the weights sum to one as integers.
    let offset = Vec3::from_ints(3_000_000, -7_000_000, 11_000_000);
    for step in 1..16 {
        let t = Fixed::from_ratio(step, 16) + Fixed::from_bits(step.into());
        let near = Vec3::cubic_bezier(p0, p1, p2, p3, t);
        let far = Vec3::cubic_bezier(p0 + offset, p1 + offset, p2 + offset, p3 + offset, t);
        assert!(vec_gap(far - offset, near) <= 1, "{t:?}");
        let near = Vec3::catmull_rom(p0, p1, p2, p3, t);
        let far = Vec3::catmull_rom(p0 + offset, p1 + offset, p2 + offset, p3 + offset, t);
        assert!(vec_gap(far - offset, near) <= 1, "{t:?}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one pass over every shape and every family, kept together"
)]
fn easing_shapes_start_at_zero_end_at_one_and_mirror_each_other() {
    use renew_fixed::Ease;
    let (zero, one, half) = (Fixed::ZERO, Fixed::ONE, Fixed::HALF);
    for shape in Ease::ALL {
        assert_eq!(shape.apply(zero), zero, "{shape:?}");
        assert_eq!(shape.apply(one), one, "{shape:?}");
        assert_eq!(
            shape.apply(Fixed::from_int(-3)),
            zero,
            "{shape:?} clamps below"
        );
        assert_eq!(
            shape.apply(Fixed::from_int(7)),
            one,
            "{shape:?} clamps above"
        );
        // Close to the ends the curve is close to them too: no jump.
        let near = Fixed::from_bits(40);
        assert!(
            shape.apply(near).abs() <= Fixed::from_bits(4_000),
            "{shape:?} jumps at 0"
        );
        assert!(
            (shape.apply(one - near) - one).abs() <= Fixed::from_bits(4_000),
            "{shape:?} jumps at 1"
        );
    }
    assert_eq!(Ease::default(), Ease::Linear);
    assert_eq!(
        Ease::Linear.apply(Fixed::from_ratio(3, 8)),
        Fixed::from_ratio(3, 8)
    );
    assert_eq!(Ease::QuadIn.apply(half), Fixed::from_ratio(1, 4));
    assert_eq!(Ease::QuadOut.apply(half), Fixed::from_ratio(3, 4));
    assert_eq!(Ease::CubicIn.apply(half), Fixed::from_ratio(1, 8));
    assert_eq!(Ease::QuintIn.apply(half), Fixed::from_ratio(1, 32));
    // 3-4-5: three fifths along, a quarter circle has risen one fifth.
    assert!(
        gap(
            Ease::CircIn.apply(Fixed::from_ratio(3, 5)),
            Fixed::from_ratio(1, 5)
        ) <= 2
    );
    assert!(
        gap(
            Ease::SineIn.apply(half),
            one - Fixed::from_ratio(1, 2).sqrt()
        ) <= 2
    );
    assert!(
        Ease::BackIn.apply(Fixed::from_ratio(1, 4)) < zero,
        "back pulls back first"
    );
    assert!(
        Ease::BackOut.apply(Fixed::from_ratio(3, 4)) > one,
        "and overshoots on the way out"
    );
    assert!(
        Ease::ElasticOut.apply(Fixed::from_ratio(1, 8)) > one,
        "elastic rings past the end"
    );
    assert_eq!(
        Ease::BounceOut
            .apply(Fixed::from_ratio(4, 11) - Fixed::EPSILON)
            .round(),
        one
    );
    assert_eq!(
        Ease::QuadIn.interpolate(Fixed::from_int(10), Fixed::from_int(20), half),
        Fixed::from_ratio(25, 2)
    );

    let mut t = Fixed::from_bits(1_111);
    while t < one {
        for (ease_in, ease_out, ease_in_out) in [
            (Ease::QuadIn, Ease::QuadOut, Ease::QuadInOut),
            (Ease::CubicIn, Ease::CubicOut, Ease::CubicInOut),
            (Ease::QuartIn, Ease::QuartOut, Ease::QuartInOut),
            (Ease::QuintIn, Ease::QuintOut, Ease::QuintInOut),
            (Ease::SineIn, Ease::SineOut, Ease::SineInOut),
            (Ease::ExpoIn, Ease::ExpoOut, Ease::ExpoInOut),
            (Ease::CircIn, Ease::CircOut, Ease::CircInOut),
            (Ease::BackIn, Ease::BackOut, Ease::BackInOut),
            (Ease::ElasticIn, Ease::ElasticOut, Ease::ElasticInOut),
            (Ease::BounceIn, Ease::BounceOut, Ease::BounceInOut),
        ] {
            // Out is In turned about the centre, exactly.
            assert_eq!(
                ease_out.apply(t),
                one - ease_in.apply(one - t),
                "{ease_out:?} at {t:?}"
            );
            // InOut passes through the middle and is its own mirror.
            assert_eq!(ease_in_out.apply(half), half, "{ease_in_out:?}");
            assert_eq!(
                ease_in_out.apply(t),
                one - ease_in_out.apply(one - t),
                "{ease_in_out:?} at {t:?}"
            );
        }
        // The shapes that do not overshoot stay in range and never go back.
        let next = t + Fixed::from_bits(2_003);
        for shape in [
            Ease::QuadIn,
            Ease::CubicOut,
            Ease::QuintInOut,
            Ease::SineInOut,
            Ease::ExpoIn,
            Ease::CircOut,
            Ease::BounceOut,
        ] {
            let value = shape.apply(t);
            assert!(
                value >= zero && value <= one,
                "{shape:?} left the range at {t:?}"
            );
            if shape != Ease::BounceOut && next < one {
                assert!(
                    shape.apply(next) >= value,
                    "{shape:?} went backwards at {t:?}"
                );
            }
        }
        t = next;
    }
}
