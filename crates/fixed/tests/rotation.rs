//! Rotations, inverse trigonometry and the scalar helpers: identity tests.
//!
//! Each test states a property that holds for the exact mathematics and
//! asserts it to a stated number of raw units. Where a transcendental needs a
//! reference, `f64` is the reference — on the one test that says so.

use renew_fixed::{Angle, Fixed, Mat3, Quat, Transform3, Vec3, saturations};

/// Raw units between two scalars.
fn gap(a: Fixed, b: Fixed) -> i64 {
    (a.to_bits() - b.to_bits()).abs()
}

/// The largest raw gap between two vectors' components.
fn vec_gap(a: Vec3, b: Vec3) -> i64 {
    gap(a.x, b.x).max(gap(a.y, b.y)).max(gap(a.z, b.z))
}

/// The largest raw gap between two rotations, whichever sign each has.
fn quat_gap(a: Quat, b: Quat) -> i64 {
    let direct = gap(a.x, b.x)
        .max(gap(a.y, b.y))
        .max(gap(a.z, b.z))
        .max(gap(a.w, b.w));
    let flipped = gap(a.x, -b.x)
        .max(gap(a.y, -b.y))
        .max(gap(a.z, -b.z))
        .max(gap(a.w, -b.w));
    direct.min(flipped)
}

/// Binary angle units between two angles, the short way round.
fn angle_gap(a: Angle, b: Angle) -> i64 {
    (a - b).signed_bits().abs()
}

/// A spread of rotations that are not aligned with anything.
fn sample_rotations() -> Vec<Quat> {
    let axes = [
        Vec3::from_ints(1, 2, 3),
        Vec3::from_ints(-4, 1, 0),
        Vec3::from_ints(0, -1, 5),
        Vec3::from_ints(7, 7, -2),
        Vec3::Y,
    ];
    let mut out = Vec::new();
    let mut turn = 3;
    for axis in axes {
        let unit = axis.normalize_or(Vec3::Y);
        for _ in 0..9 {
            out.push(Quat::from_axis_angle(unit, Angle::from_degrees(turn)));
            turn += 41;
        }
    }
    out
}

#[test]
fn a_rotation_times_its_inverse_is_the_identity() {
    for q in sample_rotations() {
        assert!(quat_gap(q * q.inverse(), Quat::IDENTITY) <= 1, "{q:?}");
        assert!(quat_gap(q.inverse() * q, Quat::IDENTITY) <= 1, "{q:?}");
        assert!(q.is_normalized(Fixed::from_bits(4)), "{q:?} is not unit");
        // The identity is a two-sided unit, bit for bit.
        assert_eq!(q * Quat::IDENTITY, q);
        assert_eq!(Quat::IDENTITY * q, q);
    }
}

#[test]
fn rotating_a_vector_agrees_with_the_matrix_and_keeps_its_length() {
    let v = Vec3::new(
        Fixed::from_ratio(37, 10),
        Fixed::from_ratio(-12, 5),
        Fixed::from_ratio(9, 4),
    );
    for q in sample_rotations() {
        let by_quat = q.rotate(v);
        let by_matrix = q.to_mat3() * v;
        // The matrix's nine elements are each rounded to half a unit, which
        // a vector of this size (|x| + |y| + |z| ≈ 8.4) multiplies up.
        assert!(
            vec_gap(by_quat, by_matrix) <= 5,
            "{q:?}: {by_quat:?} vs {by_matrix:?}"
        );
        assert!(
            gap(by_quat.length(), v.length()) <= 2,
            "{q:?} changed a length"
        );
        // And back again.
        assert!(vec_gap(q.inverse_rotate(by_quat), v) <= 8, "{q:?}");
        // The matrix goes back to the quaternion it came from.
        assert!(quat_gap(Quat::from_mat3(&q.to_mat3()), q) <= 2, "{q:?}");
        // A rotation matrix has unit determinant and its transpose inverts it.
        let m = q.to_mat3();
        assert!(gap(m.determinant(), Fixed::ONE) <= 4);
        let round_trip = m.transpose() * (m * v);
        assert!(vec_gap(round_trip, v) <= 8);
    }
}

#[test]
fn composition_applies_the_right_hand_rotation_first() {
    let quarter_about_y = Quat::from_axis_angle(Vec3::Y, Angle::QUARTER);
    let quarter_about_x = Quat::from_axis_angle(Vec3::X, Angle::QUARTER);
    // Right-handed: a quarter turn about +Y takes +Z to +X.
    assert!(vec_gap(quarter_about_y.rotate(Vec3::Z), Vec3::X) <= 1);
    // A quarter turn about +X takes +Y to +Z.
    assert!(vec_gap(quarter_about_x.rotate(Vec3::Y), Vec3::Z) <= 1);
    // (a * b) v == a (b v): Y first to Z by x, then Z to X by y.
    let both = quarter_about_y * quarter_about_x;
    assert!(vec_gap(both.rotate(Vec3::Y), Vec3::X) <= 2);
    assert!(
        vec_gap(
            both * Vec3::Y,
            quarter_about_y * (quarter_about_x * Vec3::Y)
        ) <= 2
    );
}

#[test]
fn the_arctangent_is_exact_on_the_axes_and_diagonals() {
    let one = Fixed::ONE;
    let zero = Fixed::ZERO;
    assert_eq!(Angle::atan2(zero, zero), Angle::ZERO);
    assert_eq!(Angle::atan2(zero, one), Angle::ZERO);
    assert_eq!(Angle::atan2(one, zero), Angle::QUARTER);
    assert_eq!(Angle::atan2(zero, -one), Angle::HALF);
    assert_eq!(Angle::atan2(-one, zero), Angle::THREE_QUARTERS);
    assert_eq!(Angle::atan2(one, one), Angle::from_turn_ratio(1, 8));
    assert_eq!(Angle::atan2(one, -one), Angle::from_turn_ratio(3, 8));
    assert_eq!(Angle::atan2(-one, -one), Angle::from_turn_ratio(5, 8));
    assert_eq!(Angle::atan2(-one, one), Angle::from_turn_ratio(7, 8));
    // Magnitude does not matter, at either end of the range.
    assert_eq!(Angle::atan2(Fixed::EPSILON, zero), Angle::QUARTER);
    assert_eq!(
        Angle::atan2(Fixed::MAX, Fixed::MAX),
        Angle::from_turn_ratio(1, 8)
    );
    assert_eq!(Angle::atan2(zero, Fixed::MIN), Angle::HALF);
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "f64::atan2 is the reference the integer arctangent is measured against"
)]
fn the_arctangent_matches_a_double_reference_in_every_quadrant() {
    let mut worst = 0.0f64;
    // A lattice that is deliberately irregular in both magnitude and angle.
    let mut y = -1_000_003i64;
    while y < 1_000_003 {
        let mut x = -999_983i64;
        while x < 999_983 {
            if x != 0 || y != 0 {
                let got = Angle::atan2(Fixed::from_bits(y), Fixed::from_bits(x));
                let want = (y as f64).atan2(x as f64) / std::f64::consts::TAU * 4_294_967_296.0;
                let want = Angle::from_signed_bits(want.round() as i64);
                let error = angle_gap(got, want) as f64;
                worst = worst.max(error);
            }
            x += 77_773;
        }
        y += 91_009;
    }
    // Tiny and huge magnitudes, same angle.
    for shift in [0u32, 7, 23, 40] {
        let got = Angle::atan2(Fixed::from_bits(3 << shift), Fixed::from_bits(4 << shift));
        let want = (3.0f64).atan2(4.0) / std::f64::consts::TAU * 4_294_967_296.0;
        worst = worst.max(angle_gap(got, Angle::from_signed_bits(want.round() as i64)) as f64);
    }
    assert!(worst <= 1.0, "worst arctangent error was {worst} units");
}

#[test]
fn arcsine_and_arccosine_undo_sine_and_cosine() {
    assert_eq!(Angle::asin(Fixed::ZERO), Angle::ZERO);
    assert_eq!(Angle::asin(Fixed::ONE), Angle::QUARTER);
    assert_eq!(Angle::asin(-Fixed::ONE), Angle::THREE_QUARTERS);
    assert_eq!(Angle::acos(Fixed::ONE), Angle::ZERO);
    assert_eq!(Angle::acos(Fixed::ZERO), Angle::QUARTER);
    assert_eq!(Angle::acos(-Fixed::ONE), Angle::HALF);
    // Out-of-range arguments clamp rather than fail.
    assert_eq!(Angle::asin(Fixed::from_int(5)), Angle::QUARTER);
    assert_eq!(Angle::acos(Fixed::from_int(-5)), Angle::HALF);

    // A sine is known to a raw unit, so its arcsine is known to that unit
    // divided by the cosine: the tolerance widens towards the quarter turn.
    for degrees in (-88..=88).step_by(4) {
        let angle = Angle::from_degrees(degrees);
        let (sin, cos) = angle.sin_cos_precise();
        let back = Angle::asin(sin);
        let unit = 10_431.0 / cos.to_f64();
        #[expect(clippy::cast_precision_loss, reason = "a small count of angle units")]
        let off = angle_gap(back, angle) as f64;
        assert!(
            off <= unit * 0.6 + 2.0,
            "asin(sin {degrees}°) was {off} units off"
        );
        // And asin + acos is a quarter turn, exactly or to a unit.
        assert!(angle_gap(Angle::asin(sin) + Angle::acos(sin), Angle::QUARTER) <= 1);
    }
    for degrees in (4..=176).step_by(4) {
        let angle = Angle::from_degrees(degrees);
        let (sin, cos) = angle.sin_cos_precise();
        let unit = 10_431.0 / sin.to_f64();
        #[expect(clippy::cast_precision_loss, reason = "a small count of angle units")]
        let off = angle_gap(Angle::acos(cos), angle) as f64;
        assert!(
            off <= unit * 0.6 + 2.0,
            "acos(cos {degrees}°) was {off} units off"
        );
    }
}

#[test]
fn radians_round_trip_and_the_precise_sine_is_exact_on_the_axes() {
    for raw in [-205_887i64, -100_000, -1, 0, 1, 65_536, 102_944, 205_887] {
        let radians = Fixed::from_bits(raw);
        assert_eq!(Angle::from_radians(radians).to_radians(), radians);
    }
    assert_eq!(Angle::HALF.to_radians(), Fixed::PI);
    assert_eq!(Angle::QUARTER.to_radians(), Fixed::HALF_PI);
    assert_eq!(Angle::THREE_QUARTERS.to_radians(), -Fixed::HALF_PI);
    // Wrapping: a whole number of turns later is (nearly) the same angle.
    let far = Angle::from_radians(Fixed::TAU * Fixed::from_int(1000) + Fixed::ONE);
    assert!(angle_gap(far, Angle::from_radians(Fixed::ONE)) < 3_000_000);

    assert_eq!(Angle::ZERO.sin_cos_precise(), (Fixed::ZERO, Fixed::ONE));
    assert_eq!(Angle::QUARTER.sin_cos_precise(), (Fixed::ONE, Fixed::ZERO));
    assert_eq!(Angle::HALF.sin_cos_precise(), (Fixed::ZERO, -Fixed::ONE));
    assert_eq!(
        Angle::THREE_QUARTERS.sin_cos_precise(),
        (-Fixed::ONE, Fixed::ZERO)
    );
    // The precise kernel and the table agree to the table's own bound.
    for step in 0..360 {
        let angle = Angle::from_degrees(step) + Angle::from_bits(12_345);
        let (sin, cos) = angle.sin_cos_precise();
        assert!(gap(sin, angle.sin()) <= 2 && gap(cos, angle.cos()) <= 2);
    }
    assert_eq!(Angle::from_turn_ratio(1, 8).tan(), Fixed::ONE);
    assert_eq!(Angle::QUARTER.signed_turns(), Fixed::from_ratio(1, 4));
    assert_eq!(
        Angle::THREE_QUARTERS.signed_turns(),
        Fixed::from_ratio(-1, 4)
    );
    assert_eq!(Angle::QUARTER.scale(Fixed::from_int(-2)), Angle::HALF);
    assert_eq!(
        Angle::from_degrees(350).lerp_shortest(Angle::from_degrees(10), Fixed::HALF),
        Angle::ZERO
    );
    assert_eq!(Angle::QUARTER.to_degrees(), Fixed::from_int(90));
}

#[test]
fn transforms_compose_and_invert() {
    let a = Transform3::new(
        Vec3::from_ints(3, -2, 7),
        Quat::from_euler_yxz(
            Angle::from_degrees(40),
            Angle::from_degrees(-25),
            Angle::from_degrees(70),
        ),
    );
    let b = Transform3::new(
        Vec3::new(
            Fixed::from_ratio(1, 2),
            Fixed::from_int(4),
            Fixed::from_int(-1),
        ),
        Quat::from_axis_angle(
            Vec3::from_ints(1, 1, 1).normalize().expect("non-zero"),
            Angle::from_degrees(200),
        ),
    );
    let p = Vec3::new(
        Fixed::from_ratio(5, 3),
        Fixed::from_int(-6),
        Fixed::from_ratio(9, 2),
    );

    let (composed, stepped) = ((a * b).apply(p), a.apply(b.apply(p)));
    assert!(
        vec_gap(composed, stepped) <= 24,
        "{composed:?} vs {stepped:?}"
    );
    assert!(vec_gap(a.inverse().apply(a.apply(p)), p) <= 12);
    assert!(vec_gap(a.inverse_apply(a.apply(p)), p) <= 8);
    let identity = a * a.inverse();
    assert!(vec_gap(identity.translation, Vec3::ZERO) <= 8);
    assert!(quat_gap(identity.rotation, Quat::IDENTITY) <= 1);
    assert!(vec_gap((a * a.relative_to(b)).translation, b.translation) <= 12);
    assert_eq!(Transform3::IDENTITY * a, a);
    assert_eq!(a.lerp(b, Fixed::ZERO), a);
    assert_eq!(a.lerp(b, Fixed::ONE), b);
    // The basis the conventions promise.
    assert_eq!(Transform3::IDENTITY.forward(), Vec3::Z);
    assert_eq!(Transform3::IDENTITY.up(), Vec3::Y);
    assert_eq!(Transform3::IDENTITY.right(), -Vec3::X);
}

#[test]
fn slerp_hits_its_ends_and_moves_at_constant_speed() {
    let from = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(10));
    let to = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(130));
    assert_eq!(from.slerp(to, Fixed::ZERO), from);
    assert_eq!(from.slerp(to, Fixed::ONE), to);
    assert_eq!(from.nlerp(to, Fixed::ZERO), from);
    assert_eq!(from.nlerp(to, Fixed::ONE), to);
    for (num, degrees) in [(1, 40), (2, 70), (3, 100)] {
        let got = from.slerp(to, Fixed::from_ratio(num, 4));
        let want = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(degrees));
        assert!(
            quat_gap(got, want) <= 2,
            "slerp at {num}/4: {got:?} vs {want:?}"
        );
    }
    // The short way round, whichever sign the far end carries.
    let mid = from.slerp(-to, Fixed::HALF);
    assert!(quat_gap(mid, Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(70))) <= 2);
    // Small angles take the nlerp path and still land in the middle.
    let near = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(14));
    let half = from.slerp(near, Fixed::HALF);
    assert!(
        quat_gap(
            half,
            Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(12))
        ) <= 2
    );
    // The angle between the ends is what was asked for.
    assert!(angle_gap(from.angle_to(to), Angle::from_degrees(120)) <= 40_000);
    assert_eq!(from.angle_to(from), Angle::ZERO);
}

#[test]
fn integration_keeps_unit_length_and_turns_at_the_stated_rate() {
    // A sixty-fourth of a second is exact; a sixtieth is not, and the test
    // would be measuring that.
    let dt = Fixed::from_ratio(1, 64);
    // One radian a second about a tilted axis, for 10 000 steps.
    let axis = Vec3::from_ints(2, 3, -1).normalize().expect("non-zero");
    let mut q = Quat::IDENTITY;
    let before = saturations();
    for _ in 0..10_000 {
        q = q.integrate(axis, dt);
        assert!(q.is_normalized(Fixed::from_bits(6)), "drifted to {q:?}");
    }
    assert_eq!(saturations(), before, "integration saturated");
    // 10 000 / 64 radians about the axis, wrapped. The axis is unit to a
    // part in 10⁵ and each step rounds the components once, so the allowance
    // is that fraction of 156 radians plus a random walk of half-units.
    let total = Fixed::from_int(10_000) / Fixed::from_int(64);
    let want = Quat::from_axis_angle(axis, Angle::from_radians(total));
    assert!(quat_gap(q, want) <= 160, "{q:?} vs {want:?}");

    // A fast spin about one axis: a full turn in 64 steps, back to the start.
    let spin = Vec3::new(Fixed::ZERO, Fixed::TAU, Fixed::ZERO);
    let mut turn = Quat::IDENTITY;
    for _ in 0..64 {
        turn = turn.integrate(spin, dt);
    }
    assert!(quat_gap(turn, Quat::IDENTITY) <= 16, "{turn:?}");
    // Local and world angular velocity agree when the axis is the body's own.
    let local = Quat::IDENTITY.integrate_local(spin, dt);
    assert_eq!(local, Quat::IDENTITY.integrate(spin, dt));
    // Nothing in, nothing out.
    assert_eq!(q.integrate(Vec3::ZERO, dt), q);
}

#[test]
fn the_rotation_vector_maps_are_inverse_to_each_other() {
    for v in [
        Vec3::new(
            Fixed::from_ratio(1, 2),
            Fixed::from_ratio(-1, 3),
            Fixed::from_ratio(1, 5),
        ),
        Vec3::new(
            Fixed::from_int(2),
            Fixed::from_int(1),
            Fixed::from_ratio(-3, 2),
        ),
        Vec3::new(
            Fixed::from_bits(40),
            Fixed::from_bits(-25),
            Fixed::from_bits(9),
        ),
        Vec3::ZERO,
    ] {
        let q = Quat::from_scaled_axis(v);
        assert!(q.is_normalized(Fixed::from_bits(4)));
        assert!(
            vec_gap(q.to_scaled_axis(), v) <= 8,
            "{v:?} came back as {:?}",
            q.to_scaled_axis()
        );
    }
    let (axis, angle) = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(100)).to_axis_angle();
    assert!(vec_gap(axis, Vec3::Z) <= 1);
    assert!(angle_gap(angle, Angle::from_degrees(100)) <= 30_000);
    assert_eq!(Quat::IDENTITY.to_axis_angle(), (Vec3::X, Angle::ZERO));
}

#[test]
fn arcs_look_rotations_and_euler_angles_do_what_they_say() {
    let from = Vec3::from_ints(1, 2, -2).normalize().expect("non-zero");
    let to = Vec3::from_ints(-3, 1, 4).normalize().expect("non-zero");
    assert!(vec_gap(Quat::from_rotation_arc(from, to).rotate(from), to) <= 6);
    assert_eq!(Quat::from_rotation_arc(from, from), Quat::IDENTITY);
    // Opposite vectors: a half turn about something perpendicular.
    let flip = Quat::from_rotation_arc(Vec3::Y, -Vec3::Y);
    assert!(vec_gap(flip.rotate(Vec3::Y), -Vec3::Y) <= 2);

    let forward = Vec3::from_ints(3, 1, -2).normalize().expect("non-zero");
    let look = Quat::look_rotation(forward, Vec3::Y);
    assert!(vec_gap(look.rotate(Vec3::Z), forward) <= 4);
    assert!(look.rotate(Vec3::Y).y > Fixed::HALF, "up should stay up");
    assert!(look.rotate(Vec3::X).y.to_bits().abs() <= 4, "no roll");
    assert_eq!(Quat::look_rotation(Vec3::Z, Vec3::Y), Quat::IDENTITY);
    // Looking straight up has no preferred roll and still points the right way.
    assert!(
        vec_gap(
            Quat::look_rotation(Vec3::Y, Vec3::Y).rotate(Vec3::Z),
            Vec3::Y
        ) <= 4
    );

    let (yaw, pitch, roll) = (
        Angle::from_degrees(50),
        Angle::from_degrees(-30),
        Angle::from_degrees(15),
    );
    let q = Quat::from_euler_yxz(yaw, pitch, roll);
    let (y2, p2, r2) = q.to_euler_yxz();
    assert!(angle_gap(y2, yaw) <= 80_000 && angle_gap(p2, pitch) <= 80_000);
    assert!(angle_gap(r2, roll) <= 80_000);
    // Yaw alone turns forward towards +X.
    let yawed = Quat::from_euler_yxz(Angle::QUARTER, Angle::ZERO, Angle::ZERO);
    assert!(vec_gap(yawed.rotate(Vec3::Z), Vec3::X) <= 1);

    // Swing and twist recompose, and the twist is about its axis.
    let (swing, twist) = q.swing_twist(Vec3::Y);
    assert!(quat_gap(swing * twist, q) <= 3);
    assert!(twist.x.to_bits().abs() <= 1 && twist.z.to_bits().abs() <= 1);
    assert!(vec_gap(twist.rotate(Vec3::Y), Vec3::Y) <= 2);

    let (a, b) = forward.any_orthonormal_pair();
    assert!(vec_gap(a.cross(b), forward) <= 4);
    assert!(a.dot(forward).to_bits().abs() <= 3 && b.dot(forward).to_bits().abs() <= 3);
}

#[test]
fn matrices_invert_at_every_scale() {
    let m = Mat3::from_cols(
        Vec3::from_ints(2, 1, 0),
        Vec3::from_ints(-1, 3, 1),
        Vec3::from_ints(0, 2, 4),
    );
    assert_eq!(m.determinant(), Fixed::from_int(24));
    let inverse = m.inverse().expect("invertible");
    let product = m * inverse;
    for i in 0..3 {
        assert!(
            vec_gap(product.col(i), Mat3::IDENTITY.col(i)) <= 3,
            "{product:?}"
        );
    }
    assert_eq!(Mat3::ZERO.inverse(), None);
    assert_eq!(m.transpose().transpose(), m);
    assert_eq!(m.row(1), Vec3::from_ints(1, 3, 2));

    // A small inertia tensor: thousandths in, thousands out, no loss.
    let tiny = Mat3::from_diagonal(Vec3::new(
        Fixed::from_milli(2),
        Fixed::from_milli(5),
        Fixed::from_milli(8),
    ));
    let big = tiny.inverse().expect("invertible");
    assert!(gap(big.cols[0].x, Fixed::from_milli(2).recip()) <= 1);
    assert!(gap(big.cols[2].z, Fixed::from_milli(8).recip()) <= 1);
    // And a huge one comes back without overflowing on the way.
    let huge = Mat3::from_diagonal(Vec3::splat(Fixed::from_int(2_000_000_000)));
    let before = saturations();
    assert!(huge.inverse().is_some());
    assert_eq!(saturations(), before);

    let v = Vec3::from_ints(1, -2, 3);
    let w = Vec3::from_ints(4, 0, -5);
    assert_eq!(Mat3::skew(v) * w, v.cross(w));
    assert_eq!(Mat3::outer(v, w) * v, v * w.dot(v));
    assert_eq!((m + m) - m, m);
    assert_eq!(m * Fixed::TWO, m + m);
}

#[test]
fn the_exponential_and_the_logarithm_are_inverse() {
    assert_eq!(Fixed::ZERO.exp(), Fixed::ONE);
    assert_eq!(Fixed::ONE.exp(), Fixed::E);
    assert_eq!(Fixed::ONE.ln(), Fixed::ZERO);
    assert!(gap(Fixed::E.ln(), Fixed::ONE) <= 1);
    assert_eq!(Fixed::TWO.ln(), Fixed::LN_2);
    assert_eq!(Fixed::from_int(8).log2(), Fixed::from_int(3));
    for raw in [
        -400_000i64,
        -65_536,
        -1,
        1,
        30_000,
        65_536,
        300_000,
        1_000_000,
    ] {
        let x = Fixed::from_bits(raw);
        // d(ln y)/dy = 1/y: a rounded exponential of size y is half a unit
        // off, which is half a unit over y in the logarithm.
        let y = x.exp();
        let slack = 1 + (1 << 16) / y.to_bits().max(1);
        assert!(gap(y.ln(), x) <= slack, "ln(exp({x:?})) = {:?}", y.ln());
    }
    // Saturating at the top, zero at the bottom, and counted only at the top.
    let before = saturations();
    assert_eq!(Fixed::from_int(-40).exp(), Fixed::ZERO);
    assert_eq!(saturations(), before);
    assert_eq!(Fixed::from_int(40).exp(), Fixed::MAX);
    assert_eq!(Fixed::ZERO.checked_ln(), None);

    assert_eq!(Fixed::from_int(3).powi(4), Fixed::from_int(81));
    assert_eq!(Fixed::TWO.powi(-2), Fixed::from_ratio(1, 4));
    assert_eq!(Fixed::from_int(9).pow(Fixed::HALF), Fixed::from_int(3));
    assert_eq!(
        Fixed::from_int(-2).pow(Fixed::from_int(3)),
        Fixed::from_int(-8)
    );
    assert!(
        gap(
            Fixed::TWO.pow(Fixed::from_ratio(3, 2)),
            Fixed::from_bits(185_364)
        ) <= 1
    );
    assert_eq!(Fixed::from_int(5).pow(Fixed::ZERO), Fixed::ONE);
}

#[test]
fn the_scalar_helpers_round_and_step_the_way_they_say() {
    assert_eq!(Fixed::from_milli(1500), Fixed::from_ratio(3, 2));
    assert_eq!(Fixed::from_milli(-250), Fixed::from_ratio(-1, 4));
    let x = Fixed::from_ratio(-7, 2);
    assert_eq!(x.floor(), Fixed::from_int(-4));
    assert_eq!(x.ceil(), Fixed::from_int(-3));
    assert_eq!(x.round(), Fixed::from_int(-4));
    assert_eq!(Fixed::from_ratio(5, 2).round(), Fixed::from_int(3));
    assert_eq!(Fixed::from_ratio(9, 4).round(), Fixed::from_int(2));
    assert_eq!(x.round_int(), -4);
    assert_eq!(x.ceil_int(), -3);
    assert_eq!(
        Fixed::from_int(-7).rem_euclid(Fixed::from_int(3)),
        Fixed::from_int(2)
    );
    assert_eq!(Fixed::ONE.rem_euclid(Fixed::ZERO), Fixed::ZERO);
    assert_eq!(Fixed::from_int(4).recip(), Fixed::from_ratio(1, 4));
    assert_eq!(Fixed::ZERO.recip(), Fixed::MAX);
    assert_eq!(
        Fixed::ZERO.lerp(Fixed::from_int(10), Fixed::from_ratio(1, 4)),
        Fixed::from_ratio(5, 2)
    );
    assert_eq!(
        Fixed::ZERO.lerp(Fixed::from_int(10), Fixed::from_int(7)),
        Fixed::from_int(10)
    );
    assert_eq!(
        Fixed::ZERO.approach(Fixed::from_int(5), Fixed::TWO),
        Fixed::TWO
    );
    assert_eq!(
        Fixed::from_int(4).approach(Fixed::from_int(5), Fixed::TWO),
        Fixed::from_int(5)
    );
    assert_eq!(
        Fixed::ZERO.approach(Fixed::from_int(-5), Fixed::TWO),
        -Fixed::TWO
    );
    assert_eq!(
        Fixed::smoothstep(Fixed::ZERO, Fixed::TWO, Fixed::ONE),
        Fixed::HALF
    );
    assert_eq!(
        Fixed::smoothstep(Fixed::ZERO, Fixed::TWO, Fixed::from_int(9)),
        Fixed::ONE
    );
    assert_eq!(
        Fixed::smoothstep(Fixed::ONE, Fixed::ONE, Fixed::ZERO),
        Fixed::ZERO
    );
    assert_eq!(
        Fixed::MAX.mul_div(Fixed::from_int(3), Fixed::from_int(3)),
        Fixed::MAX,
        "the product may not overflow on the way"
    );
    let mut total = Fixed::ONE;
    total += Fixed::TWO;
    total *= Fixed::TWO;
    total -= Fixed::ONE;
    total /= Fixed::from_int(5);
    assert_eq!(total, Fixed::ONE);
    assert_eq!(
        [Fixed::ONE, Fixed::TWO, Fixed::HALF]
            .into_iter()
            .sum::<Fixed>(),
        Fixed::from_ratio(7, 2)
    );

    let long = Vec3::from_ints(3, 0, 4);
    assert_eq!(long.clamp_length(Fixed::from_int(10)), long);
    assert!(gap(long.clamp_length(Fixed::ONE).length(), Fixed::ONE) <= 2);
    assert_eq!(Vec3::ZERO.normalize_or_zero(), Vec3::ZERO);
    assert_eq!(Vec3::ZERO.normalize_or(Vec3::Y), Vec3::Y);
    assert_eq!(long.reject_from_unit(Vec3::X), Vec3::from_ints(0, 0, 4));
    assert_eq!(
        long.component_mul(Vec3::splat(Fixed::TWO)),
        Vec3::from_ints(6, 0, 8)
    );
}

#[test]
fn floats_cross_the_boundary_and_come_back() {
    for value in [
        0.0f32,
        1.0,
        -1.0,
        0.5,
        3.25,
        -1234.5,
        0.000_015_258_789,
        100_000.75,
    ] {
        assert_eq!(
            Fixed::from_f32(value).to_f32().to_bits(),
            value.to_bits(),
            "{value}"
        );
    }
    assert_eq!(Fixed::from_f32(1.5), Fixed::from_ratio(3, 2));
    assert_eq!(Fixed::from_f64(-0.25), Fixed::from_ratio(-1, 4));
    assert_eq!(
        Fixed::from_ratio(-7, 8).to_f64().to_bits(),
        (-0.875f64).to_bits()
    );
    // Rounds to nearest, ties away from zero, in both directions.
    assert_eq!(Fixed::from_f64(1.5 / 65536.0), Fixed::from_bits(2));
    assert_eq!(Fixed::from_f64(-1.5 / 65536.0), Fixed::from_bits(-2));
    assert_eq!(Fixed::from_f64(0.4 / 65536.0), Fixed::ZERO);
    // The values a float has and a number does not.
    assert_eq!(Fixed::from_f32(f32::NAN), Fixed::ZERO);
    assert_eq!(Fixed::from_f32(f32::INFINITY), Fixed::MAX);
    assert_eq!(Fixed::from_f32(f32::NEG_INFINITY), Fixed::MIN);
    assert_eq!(Fixed::from_f64(1.0e300), Fixed::MAX);
    assert_eq!(Fixed::from_f64(-1.0e300), Fixed::MIN);
    assert_eq!(Fixed::from_f64(1.0e-300), Fixed::ZERO);
    assert_eq!(Fixed::from_f64(f64::from_bits(1)), Fixed::ZERO);

    assert_eq!(
        Vec3::from_f32([1.0, -2.5, 0.25]).to_f32(),
        [1.0, -2.5, 0.25]
    );
    assert_eq!(Quat::from_f32([0.0, 0.0, 0.0, 1.0]), Quat::IDENTITY);
    assert_eq!(Quat::from_f32([0.0, 0.0, 0.0, 0.0]), Quat::IDENTITY);
    assert_eq!(
        Quat::from_f32([0.0, 3.0, 0.0, 0.0]),
        Quat::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO, Fixed::ZERO)
    );
    let pose = Transform3::from_f32([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(pose.to_f32(), ([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0]));
}

#[test]
fn the_awkward_rotations_are_handled() {
    // Long rotation vectors go through the halve-and-square path: they must
    // agree with the axis-angle construction for the same turn.
    let axis = Vec3::from_ints(1, -2, 2).normalize_or(Vec3::Y);
    for tenths in [1, 5, 14, 31, 47, 63, 100, 250, 1000] {
        let radians = Fixed::from_ratio(tenths, 10);
        let by_vector = Quat::from_scaled_axis(axis * radians);
        let by_angle = Quat::from_axis_angle(axis, Angle::from_radians(radians));
        // The axis is unit to a part in 10^5, which the angle multiplies.
        let allowed = 3 + i64::from(tenths) / 4;
        assert!(
            quat_gap(by_vector, by_angle) <= allowed,
            "{radians:?} rad: {by_vector:?} vs {by_angle:?}"
        );
    }

    // Half turns: the real part vanishes and every branch of the matrix
    // conversion is exercised.
    for axis in [
        Vec3::X,
        Vec3::Y,
        Vec3::Z,
        Vec3::from_ints(1, 1, 0),
        Vec3::from_ints(-1, 2, 3),
    ] {
        let unit = axis.normalize_or(Vec3::Y);
        let half = Quat::from_axis_angle(unit, Angle::HALF);
        assert_eq!(half.w, Fixed::ZERO, "a half turn has no real part");
        assert!(
            quat_gap(Quat::from_mat3(&half.to_mat3()), half) <= 2,
            "{half:?}"
        );
        assert!(angle_gap(half.angle_to(Quat::IDENTITY), Angle::HALF) <= 2);
        let (back_axis, back_angle) = half.to_axis_angle();
        assert!(vec_gap(back_axis, unit) <= 2 && angle_gap(back_angle, Angle::HALF) <= 2);
        assert!(gap(half.to_scaled_axis().length(), Fixed::PI) <= 4);
    }

    // Interpolating between opposite ends of a half turn picks a side and
    // stays unit; between a rotation and its negation it does not move.
    let from = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(-90));
    let to = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(90));
    for quarter in 1..4 {
        let t = Fixed::from_ratio(quarter, 4);
        assert!(from.slerp(to, t).is_normalized(Fixed::from_bits(4)));
        assert!(from.nlerp(to, t).is_normalized(Fixed::from_bits(4)));
        assert!(quat_gap(from.slerp(-from, t), from) <= 1);
    }
    let middle = from.slerp(to, Fixed::HALF);
    assert!(quat_gap(middle, Quat::IDENTITY) <= 2, "{middle:?}");

    // Looking straight up and straight down: pitch saturates, yaw carries on.
    for pitch in [Angle::QUARTER, Angle::THREE_QUARTERS] {
        let q = Quat::from_euler_yxz(Angle::from_degrees(30), pitch, Angle::ZERO);
        let (yaw, back, roll) = q.to_euler_yxz();
        assert!(angle_gap(back, pitch) <= 3_000_000, "{back:?}");
        let rebuilt = Quat::from_euler_yxz(yaw, back, roll);
        assert!(
            angle_gap(rebuilt.angle_to(q), Angle::ZERO) <= 3_000_000,
            "{rebuilt:?} vs {q:?}"
        );
    }

    // A swing that reverses the twist axis leaves no twist to report.
    let reversed = Quat::from_axis_angle(Vec3::X, Angle::HALF);
    let (swing, twist) = reversed.swing_twist(Vec3::Y);
    assert_eq!(twist, Quat::IDENTITY);
    assert!(quat_gap(swing, reversed) <= 1);
    // A pure twist is all twist.
    let spin = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(77));
    let (swing, twist) = spin.swing_twist(Vec3::Y);
    assert!(quat_gap(twist, spin) <= 1 && quat_gap(swing, Quat::IDENTITY) <= 1);

    // A look rotation is orthonormal from any direction, including ones the
    // up vector is nearly parallel to.
    for forward in [
        Vec3::from_ints(0, 1000, 1),
        Vec3::from_ints(3, -4, 12),
        -Vec3::Y,
        -Vec3::Z,
    ] {
        let unit = forward.normalize_or(Vec3::Z);
        let m = Quat::look_rotation(unit, Vec3::Y).to_mat3();
        assert!(vec_gap(m.cols[2], unit) <= 4, "{forward:?}");
        assert!(gap(m.determinant(), Fixed::ONE) <= 4);
        assert!(m.cols[0].dot(m.cols[1]).to_bits().abs() <= 3);
    }

    // A furious spin integrates without losing its length or its axis.
    let mut q = Quat::IDENTITY;
    for _ in 0..200 {
        q = q.integrate(
            Vec3::new(Fixed::ZERO, Fixed::from_int(700), Fixed::ZERO),
            Fixed::from_ratio(1, 64),
        );
        assert!(q.is_normalized(Fixed::from_bits(6)));
        assert!(
            q.x.to_bits().abs() <= 2 && q.z.to_bits().abs() <= 2,
            "{q:?}"
        );
    }
}
