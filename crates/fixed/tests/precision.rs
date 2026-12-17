//! Precision and contract guarantees at the edges of each function's range:
//! powers of small and large bases, slow rotations, mirrored transforms,
//! Euler angles at the poles, tangents next to their poles, rounding under
//! negation, and the limits of the range. Each test is named for what it
//! guards. Where a reference needs more than integers, `f64` is the
//! reference, on values it resolves far below the tolerance asserted.

use renew_fixed::{Affine3, Angle, FineQuat, Fixed, Quat, Vec3, saturations};

/// Raw units between two scalars.
fn gap(a: Fixed, b: Fixed) -> i64 {
    (a.to_bits() - b.to_bits()).abs()
}

/// `(raw / 2¹⁶)^exponent` at Q16, rounded to nearest, for a positive raw
/// base and a small negative exponent: `2^(16·(1 − exponent)) / raw^(−exponent)`.
fn exact_negative_power(raw: i128, exponent: u32) -> i128 {
    let numerator = 1i128 << (16 * (1 + exponent));
    let denominator = raw.pow(exponent);
    (numerator + denominator / 2) / denominator
}

#[test]
fn powi_with_a_negative_exponent_inverts_before_it_underflows() {
    let before = saturations();
    for (base, exponent) in [
        (Fixed::from_ratio(1, 100), 2u32),
        (Fixed::from_ratio(3, 1000), 2),
        (Fixed::from_ratio(2, 1000), 2),
        (Fixed::from_ratio(1, 10), 4),
        (Fixed::from_ratio(7, 3), 3),
        (Fixed::from_bits(1), 2),
    ] {
        let exponent_i32 = i32::try_from(exponent).unwrap_or(i32::MAX);
        let negative = -i32::try_from(exponent).unwrap_or(0);
        let expected = exact_negative_power(i128::from(base.to_bits()), exponent);
        let got = base.powi(negative);
        assert!(
            (i128::from(got.to_bits()) - expected).abs() <= 1,
            "{base:?}.powi({negative}) = {got:?}, exact {expected}"
        );
        // The whole-exponent path of `pow` is the same function.
        assert_eq!(base.pow(Fixed::from_int(negative)), got);
        let _ = exponent_i32;
    }
    assert_eq!(Fixed::HALF.powi(-20), Fixed::from_int(1 << 20));
    assert_eq!(
        Fixed::HALF.pow(Fixed::from_int(-20)),
        Fixed::from_int(1 << 20)
    );
    assert_eq!(saturations().0 - before.0, 0);
}

#[test]
fn powi_is_exact_where_the_power_is_representable() {
    assert_eq!(
        Fixed::from_int(3).powi(29),
        Fixed::from_bits(68_630_377_364_883 << 16)
    );
    assert_eq!(Fixed::from_int(2).powi(46), Fixed::from_bits(1 << 62));
    assert_eq!(Fixed::from_int(-2).powi(3), Fixed::from_int(-8));
    assert_eq!(Fixed::from_int(-2).powi(4), Fixed::from_int(16));
    assert_eq!(Fixed::from_ratio(3, 2).powi(3), Fixed::from_ratio(27, 8));
    assert_eq!(Fixed::ZERO.powi(0), Fixed::ONE);
    assert_eq!(Fixed::ZERO.powi(5), Fixed::ZERO);
    assert_eq!(Fixed::HALF.powi(17), Fixed::from_bits(1)); // 2^-17 rounds up
    assert_eq!(Fixed::HALF.powi(18), Fixed::ZERO);
    let before = saturations();
    assert_eq!(Fixed::ZERO.powi(-1), Fixed::MAX);
    assert_eq!(Fixed::from_int(2).powi(48), Fixed::MAX);
    assert_eq!(Fixed::MIN.powi(i32::MIN), Fixed::ZERO);
    assert_eq!(Fixed::from_int(-2).powi(i32::MAX), Fixed::MIN);
    assert_eq!(saturations().0 - before.0, 3);
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn pow_with_a_whole_exponent_matches_its_fractional_neighbours() {
    let base = Fixed::from_ratio(101, 100);
    let stored = f64::from(u32::try_from(base.to_bits()).unwrap_or(0)) / 65_536.0;
    for exponent in [10, 100, 1000] {
        let whole = base.pow(Fixed::from_int(exponent));
        let reference = (f64::from(exponent) * stored.ln()).exp() * 65_536.0;
        let error =
            (f64::from(i32::try_from(whole.to_bits()).unwrap_or(i32::MAX)) - reference).abs();
        assert!(
            error <= 0.6,
            "1.01^{exponent}: {whole:?}, reference {reference}"
        );
        // One raw unit either side of the whole exponent takes the
        // fractional path: the three are in order.
        let below = base.pow(Fixed::from_int(exponent) - Fixed::EPSILON);
        let above = base.pow(Fixed::from_int(exponent) + Fixed::EPSILON);
        assert!(
            below <= whole && whole <= above,
            "{below:?} {whole:?} {above:?}"
        );
    }
}

#[test]
fn a_small_mirrored_affine_decomposes_as_mirrored() {
    let tilt = Quat::from_axis_angle(
        Vec3::new(Fixed::ONE, Fixed::TWO, Fixed::HALF),
        Angle::from_degrees(37),
    );
    for rotation in [Quat::IDENTITY, tilt] {
        for scale in [
            Fixed::ONE,
            Fixed::from_ratio(1, 10),
            Fixed::from_ratio(1, 50),
            Fixed::from_ratio(1, 100),
            Fixed::from_ratio(1, 1000),
        ] {
            let mirrored = Vec3::new(-scale, scale, scale);
            let affine = Affine3::from_scale_rotation_translation(mirrored, rotation, Vec3::ZERO);
            let decomposed = affine.scale();
            assert!(decomposed.x < Fixed::ZERO, "scale {scale}: {decomposed}");
            let recomposed =
                Affine3::from_scale_rotation_translation(decomposed, affine.rotation(), Vec3::ZERO);
            for (a, b) in affine.linear.cols.iter().zip(recomposed.linear.cols.iter()) {
                // The sign of every element survives; the size is good to the
                // rotation's resolution times the scale.
                assert!(
                    gap(a.x, b.x) <= 2 && gap(a.y, b.y) <= 2 && gap(a.z, b.z) <= 2,
                    "scale {scale}: {affine:?} recomposed as {recomposed:?}"
                );
            }
        }
    }
}

/// The angle in radians between a fine rotation and the exact rotation of
/// `angle` radians about the unit axis `(ax, ay, az)`.
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    clippy::many_single_char_names,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn error_radians(q: FineQuat, axis: [f64; 3], angle: f64) -> f64 {
    let [x, y, z, w] = q.to_bits().map(|c| c as f64 / (1u64 << 62) as f64);
    let (s, c) = (angle / 2.0).sin_cos();
    let e = [axis[0] * s, axis[1] * s, axis[2] * s, c];
    // conj(e) ⊗ q: its vector part's length is sin of half the error.
    let vx = e[3] * x - e[0] * w - e[1] * z + e[2] * y;
    let vy = e[3] * y - e[1] * w - e[2] * x + e[0] * z;
    let vz = e[3] * z - e[2] * w - e[0] * y + e[1] * x;
    2.0 * (vx * vx + vy * vy + vz * vz).sqrt().asin()
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn fine_orientation_integrates_slow_turns_at_their_rate_about_their_axis() {
    let dt = Fixed::from_ratio(1, 60);
    let dt_exact = dt.to_bits() as f64 / 65_536.0;
    let steps = 36_000; // ten minutes
    let direction = [0.27, 0.53, -0.80];
    for degrees_per_second in [0.05, 0.1, 0.2, 1.0, 5.0, 90.0] {
        let rate = degrees_per_second * core::f64::consts::PI / 180.0;
        let omega = Vec3::from_f32(direction.map(|c: f64| (c * rate) as f32));
        let stored = omega.to_f32().map(f64::from);
        let length = (stored[0] * stored[0] + stored[1] * stored[1] + stored[2] * stored[2]).sqrt();
        let axis = stored.map(|c| c / length);
        let mut fine = FineQuat::IDENTITY;
        for _ in 0..steps {
            fine = fine.integrate(omega, dt);
        }
        let error = error_radians(fine, axis, length * dt_exact * f64::from(steps));
        assert!(
            error < 1e-7,
            "{degrees_per_second} deg/s: {error} rad off after ten minutes"
        );
    }
}

#[test]
fn fine_orientation_steps_below_a_quats_resolution() {
    // One raw unit of rate for one raw unit of time: 2^-32 radians.
    let omega = Vec3::new(Fixed::ZERO, Fixed::EPSILON, Fixed::ZERO);
    let once = FineQuat::IDENTITY.integrate(omega, Fixed::EPSILON);
    assert_ne!(once, FineQuat::IDENTITY);
    let mut q = FineQuat::IDENTITY;
    for _ in 0..1000 {
        q = q.integrate(omega, Fixed::EPSILON);
    }
    let error = error_radians(q, [0.0, 1.0, 0.0], 1000.0 / 4_294_967_296.0);
    assert!(error < 1e-15, "{error}");
    // Local and world integration agree about the body's own axis.
    let spin = Vec3::new(
        Fixed::from_ratio(1, 3),
        Fixed::ZERO,
        Fixed::from_ratio(-1, 7),
    );
    let start = FineQuat::from_quat(Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(30)));
    let world = start.integrate(start.to_quat().rotate(spin), Fixed::from_ratio(1, 64));
    let local = start.integrate_local(spin, Fixed::from_ratio(1, 64));
    assert!(world.angle_to(local).to_bits() < 1 << 12);
}

#[test]
fn fine_rotate_towards_never_stalls_and_arrives_on_time() {
    let axis = Vec3::new(
        Fixed::from_ratio(27, 100),
        Fixed::from_ratio(53, 100),
        Fixed::from_ratio(-80, 100),
    );
    let target = FineQuat::from_quat(Quat::from_axis_angle(axis, Angle::QUARTER));
    let total = FineQuat::IDENTITY.angle_to(target).to_bits();
    for limit in [1u32, 13_671, 20_000, 68_000] {
        let limit_angle = Angle::from_bits(limit);
        let mut q = FineQuat::IDENTITY;
        let mut steps = 0u32;
        let expected = total.div_ceil(limit);
        let first = q.rotate_towards(target, limit_angle);
        assert_ne!(first, q, "a limit of {limit} units must move");
        let moved = q.angle_to(first).to_bits();
        assert!(moved.abs_diff(limit) <= 1, "limit {limit} moved {moved}");
        if limit == 1 {
            continue;
        }
        while q != target && steps <= expected + 2 {
            q = q.rotate_towards(target, limit_angle);
            steps += 1;
        }
        assert_eq!(q, target);
        assert!(
            steps.abs_diff(expected) <= 1,
            "limit {limit}: {steps} steps, expected {expected}"
        );
    }
}

#[test]
fn fine_orientation_converts_and_survives_hostile_input() {
    let q = Quat::from_euler_yxz(
        Angle::from_degrees(40),
        Angle::from_degrees(-20),
        Angle::from_degrees(75),
    );
    let fine = FineQuat::from_quat(q);
    let back = fine.to_quat();
    for (a, b) in [(q.x, back.x), (q.y, back.y), (q.z, back.z), (q.w, back.w)] {
        assert!(gap(a, b) <= 1);
    }
    assert_eq!(FineQuat::from_bits(fine.to_bits()), fine);
    assert_eq!((fine * FineQuat::IDENTITY), fine);
    assert_eq!(FineQuat::from_bits([0; 4]), FineQuat::IDENTITY);
    let huge = FineQuat::from_bits([i64::MIN; 4]);
    assert_eq!(FineQuat::from_bits(huge.to_bits()), huge);
    for omega in [Vec3::splat(Fixed::MAX), Vec3::splat(Fixed::MIN), Vec3::ZERO] {
        for dt in [Fixed::MAX, Fixed::MIN, Fixed::ZERO, Fixed::EPSILON] {
            let moved = fine.integrate(omega, dt).integrate_local(omega, dt);
            assert_eq!(FineQuat::from_bits(moved.to_bits()), moved);
        }
    }
    let far = FineQuat::from_scaled_axis(Vec3::splat(Fixed::MAX));
    assert_eq!(FineQuat::from_bits(far.to_bits()), far);
    assert_eq!(fine.rotate_towards(-fine, Angle::ZERO), -fine);
    assert_eq!(
        fine.rotate_towards(FineQuat::IDENTITY, Angle::HALF),
        FineQuat::IDENTITY
    );
    // The largest unsigned limit is one unit short of a full turn: read
    // signed, that is a step backwards, which does not move.
    assert_eq!(
        fine.rotate_towards(FineQuat::IDENTITY, Angle::from_bits(u32::MAX)),
        fine
    );
}

#[test]
fn rotate_towards_reads_a_negative_limit_as_its_published_reading() {
    let start = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(10));
    let target = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(50));
    // The fine form reads the limit signed, like `Angle::approach`: a
    // negative limit is zero.
    let fine = FineQuat::from_quat(start);
    let fine_target = FineQuat::from_quat(target);
    assert_eq!(
        fine.rotate_towards(fine_target, Angle::from_degrees(-1)),
        fine
    );
    assert_eq!(
        Angle::from_degrees(10).approach(Angle::from_degrees(50), Angle::from_degrees(-1)),
        Angle::from_degrees(10)
    );
    let stepped = fine.rotate_towards(fine_target, Angle::from_degrees(5));
    assert!(
        fine.angle_to(stepped)
            .to_bits()
            .abs_diff(Angle::from_degrees(5).to_bits())
            <= 1
    );
    // `Quat` keeps the unsigned reading it was published with: the same
    // limit is nearly a full turn, and arrives.
    assert_eq!(
        start.rotate_towards(target, Angle::from_degrees(-1)),
        target
    );
}

#[test]
fn multiplying_by_either_identity_is_exact() {
    let negated_identity = -Quat::IDENTITY;
    let mut random = Lcg(23);
    for _ in 0..20_000 {
        let q = Quat::new(
            Fixed::from_bits(random.next(1 << 17)),
            Fixed::from_bits(random.next(1 << 17)),
            Fixed::from_bits(random.next(1 << 17)),
            Fixed::from_bits(random.next(1 << 17)),
        )
        .normalize();
        assert_eq!(q * negated_identity, -q);
        assert_eq!(negated_identity * q, -q);
        for identity in [Quat::IDENTITY, negated_identity] {
            assert_eq!((-identity) * q, -(identity * q));
            assert_eq!((-q) * identity, -(q * identity));
        }
    }
}

/// An `Angle` measured the short way round, in degrees.
fn signed_degrees(angle: Angle) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a signed angle unit count is far below 2^53"
    )]
    let units = angle.signed_bits() as f64;
    units * 360.0 / 4_294_967_296.0
}

#[test]
fn roll_free_orientations_read_back_without_roll_at_every_pitch() {
    // A camera that keeps yaw and pitch and rebuilds without roll must get
    // its orientation back, right up to the pole: a Q16 quaternion cannot
    // resolve roll from yaw there, and its rounding is not a roll.
    for hundredths in [0, 6_000, 8_900, 8_990, 8_995, 8_999, 9_000, -8_999, -8_990] {
        let pitch = Angle::from_degrees_fixed(Fixed::from_ratio(hundredths, 100));
        for step in 0..52 {
            let yaw = Angle::from_bits(step * 82_595_525 + 3_579_139);
            let q = Quat::from_euler_yxz(yaw, pitch, Angle::ZERO);
            let (yaw_back, pitch_back, roll) = q.to_euler_yxz();
            assert_eq!(roll, Angle::ZERO, "pitch {hundredths}, yaw step {step}");
            let rebuilt = Quat::from_euler_yxz(yaw_back, pitch_back, Angle::ZERO);
            // 0.002°: the quaternions' own resolution (it was 6.7° at 89.99°).
            assert!(
                q.angle_to(rebuilt).to_bits() < 24_000,
                "pitch {hundredths}, yaw step {step}: moved {}",
                q.angle_to(rebuilt).to_bits()
            );
        }
    }
    // A real roll next to the pole still survives the round trip.
    let mut random = Lcg(31);
    for _ in 0..4_000 {
        let pitch =
            Angle::from_bits((1 << 30) - u32::try_from(random.next(1 << 20).abs()).unwrap_or(0));
        let yaw = Angle::from_bits(u32::try_from(random.next(1 << 32).abs()).unwrap_or(0));
        let roll = Angle::from_bits(u32::try_from(random.next(1 << 32).abs()).unwrap_or(0));
        let q = Quat::from_euler_yxz(yaw, pitch, roll);
        let (y, p, r) = q.to_euler_yxz();
        let rebuilt = Quat::from_euler_yxz(y, p, r);
        // 2⁻¹³ rad for folding an unresolved roll into yaw, plus rounding.
        assert!(
            q.angle_to(rebuilt).to_bits() < 90_000,
            "{}",
            q.angle_to(rebuilt).to_bits()
        );
    }
    // The test is relative to |q|²: a short quaternion keeps its roll.
    let q = Quat::from_euler_yxz(
        Angle::from_degrees(30),
        Angle::from_degrees(10),
        Angle::from_degrees(40),
    );
    let short = Quat::new(
        Fixed::from_bits(q.x.to_bits() / 2000),
        Fixed::from_bits(q.y.to_bits() / 2000),
        Fixed::from_bits(q.z.to_bits() / 2000),
        Fixed::from_bits(q.w.to_bits() / 2000),
    );
    let roll = signed_degrees(short.to_euler_yxz().2);
    assert!((roll - 40.0).abs() < 1.0, "{roll}");
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn the_radian_tangent_is_rounded_once_up_to_its_poles() {
    // Every Fixed within 0.05 rad of ±π/2 and 3π/2 (where an Angle's 2⁻³²
    // turn used to put 6 × 10⁻⁵ relative error into the result), and a
    // sweep elsewhere: half a unit, plus 2⁻⁵⁰ relative for f64's own error
    // on the large values.
    let mut checked = 0;
    for centre in [102_944_i64, -102_944, 308_831] {
        for offset in -3_277..=3_277 {
            let raw = centre + offset;
            let x = raw as f64 / 65_536.0;
            let reference = x.tan() * 65_536.0;
            if reference.abs() > 1e15 {
                continue;
            }
            let got = Fixed::from_bits(raw).tan().to_bits() as f64;
            assert!(
                (got - reference).abs() <= 0.5 + reference.abs() * 2f64.powi(-50),
                "tan({raw} raw) = {got}, reference {reference}"
            );
            checked += 1;
        }
    }
    assert!(checked > 19_000);
    let mut random = Lcg(41);
    for _ in 0..50_000 {
        let raw = random.next(1 << 24);
        let reference = (raw as f64 / 65_536.0).tan() * 65_536.0;
        let got = Fixed::from_bits(raw).tan().to_bits() as f64;
        assert!(
            (got - reference).abs() <= 0.5 + reference.abs() * 2f64.powi(-50),
            "tan({raw} raw) = {got}, reference {reference}"
        );
    }
    assert_eq!(Fixed::ZERO.tan(), Fixed::ZERO);
    assert_eq!(Fixed::from_int(-3).tan(), -Fixed::from_int(3).tan());
}

/// `(raw / 2¹⁶)^n` at Q16 for small bases, exactly, rounded to nearest
/// with ties away from zero: the reference the fast path must equal.
fn exact_power(raw: i64, n: i32) -> i128 {
    let base = i128::from(raw);
    let count = n.unsigned_abs();
    let power = (0..count).fold(1i128, |product, _| product * base);
    let (numerator, denominator) = if n > 0 {
        (power, 1i128 << (16 * (count - 1)))
    } else {
        (1i128 << (16 * (count + 1)), power)
    };
    let quotient = numerator.abs() / denominator.abs();
    let remainder = numerator.abs() % denominator.abs();
    let magnitude = quotient + i128::from(2 * remainder >= denominator.abs());
    if (numerator < 0) == (denominator < 0) {
        magnitude
    } else {
        -magnitude
    }
}

#[test]
fn small_powers_are_rounded_once() {
    let mut random = Lcg(53);
    for _ in 0..20_000 {
        // Bases from a raw unit to a few hundred units, either sign.
        let raw = random.next(1 << 26) - (1 << 25);
        if raw == 0 {
            continue;
        }
        let base = Fixed::from_bits(raw);
        for n in [-4, -3, -2, 3, 4] {
            let expected = exact_power(raw, n);
            if let Ok(expected) = i64::try_from(expected) {
                assert_eq!(base.powi(n).to_bits(), expected, "{raw} raw ^ {n}");
            }
        }
        // The squares and the reciprocal keep their single-rounding forms.
        assert_eq!(base.powi(2), base * base);
        assert_eq!(base.powi(-1), base.recip());
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_possible_truncation,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn a_large_fine_step_is_exact_to_its_last_places() {
    // Steps up to the top of the series' range (|ω·dt/2| near π/4 per
    // component), checked to f64's own resolution.
    let axis: [f64; 3] = [0.27, 0.53, -0.80];
    for turn in [1e-3, 0.01, 0.3, 0.7, 1.4, 1.9] {
        let omega = Vec3::from_f32(axis.map(|c: f64| (c * turn) as f32));
        let stored = omega.to_f32().map(f64::from);
        let size = (stored[0] * stored[0] + stored[1] * stored[1] + stored[2] * stored[2]).sqrt();
        let unit = stored.map(|c| c / size);
        let q = FineQuat::IDENTITY.integrate(omega, Fixed::ONE);
        let error = error_radians(q, unit, size);
        assert!(error < 1e-15, "a step of {turn} rad: {error} rad off");
    }
}

#[test]
fn a_large_diagonal_element_does_not_round_the_small_ones_away() {
    use renew_fixed::{FineMat3, Mat3};
    let m = Mat3::from_diagonal(Vec3::new(
        Fixed::from_int(5_000_000),
        Fixed::from_ratio(3, 1000),
        Fixed::ONE,
    ));
    // 5e6 · (197 / 2^16) · 1, exactly.
    assert_eq!(m.determinant().to_bits(), 5_000_000 * 197);
    let inverse = m.inverse().unwrap_or(Mat3::ZERO);
    let exact = ((1i64 << 32) + 98) / 197;
    assert!(
        (inverse.cols[1].y.to_bits() - exact).abs() <= 1,
        "{inverse:?}"
    );
    let spread = Mat3::from_diagonal(Vec3::new(
        Fixed::from_bits(1 << 40),
        Fixed::from_bits(1),
        Fixed::from_bits(1 << 20),
    ));
    assert_eq!(spread.determinant(), Fixed::from_int(4096));
    assert!(spread.inverse().is_some());
    assert!(spread.solve(Vec3::ONE).is_some());
    assert!(FineMat3::inverse_of(&spread).is_some());
}

#[test]
fn euler_angles_round_trip_near_the_poles() {
    for pitch_tenths in [0, 300, 600, 800, 880, 893, 895, 897, 899, -899, -895, -880] {
        let pitch = Angle::from_degrees_fixed(Fixed::from_ratio(pitch_tenths, 10));
        let q = Quat::from_euler_yxz(Angle::from_degrees(30), pitch, Angle::from_degrees(-20));
        let (yaw, pitch_back, roll) = q.to_euler_yxz();
        let rebuilt = Quat::from_euler_yxz(yaw, pitch_back, roll);
        // 0.003°: the Q16 quaternions' own resolution, where it was 1.3°.
        assert!(
            q.angle_to(rebuilt).to_bits() < 40_000,
            "pitch {pitch_tenths}: {}",
            q.angle_to(rebuilt).to_bits()
        );
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn damping_keeps_the_decay_factor_fine() {
    let dt = Fixed::from_ratio(1, 60);
    let dt_exact = dt.to_bits() as f64 / 65_536.0;
    for start in [200, -200, 1, 7_000] {
        let x = Fixed::from_int(start).damp(Fixed::ZERO, Fixed::ONE, dt);
        let reference = f64::from(start) * (-dt_exact).exp() * 65_536.0;
        assert!(
            (x.to_bits() as f64 - reference).abs() <= 0.51,
            "{start}: {x:?} against {reference}"
        );
    }
    assert_eq!(
        Fixed::from_int(3).damp(Fixed::ONE, -Fixed::ONE, dt),
        Fixed::from_int(3)
    );
    assert_eq!(
        Fixed::from_int(3).damp(Fixed::ONE, Fixed::MAX, Fixed::MAX),
        Fixed::ONE
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn the_tangent_stays_relative_near_its_poles() {
    for below in [1u32, 2, 100, 10_000, 1_000_000] {
        let angle = Angle::from_bits((1 << 30) - below);
        let radians = f64::from(below) * core::f64::consts::TAU / 4_294_967_296.0;
        let reference = 1.0 / radians.tan();
        let got = angle.tan().to_bits() as f64 / 65_536.0;
        // The final rounding (half of 2^-16), or 1e-9 relative for the
        // huge values next to the pole.
        let allowed = (0.51 / 65_536.0f64).max(reference * 1e-9);
        assert!(
            (got - reference).abs() < allowed,
            "{below}: {got} against {reference}"
        );
        assert_eq!(Angle::from_bits((1 << 30) + below).tan(), -angle.tan());
    }
    assert_eq!(Angle::QUARTER.tan(), Fixed::MAX);
    assert_eq!(Angle::THREE_QUARTERS.tan(), Fixed::MIN);
}

/// A small deterministic generator for the sweeps below.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, span: i64) -> i64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        i64::try_from(self.0 >> 20).unwrap_or(0) % span
    }
}

#[test]
fn rotation_and_unit_rounding_is_symmetric_under_negation() {
    let long = Vec3::new(
        Fixed::from_bits(-11_388_421),
        Fixed::from_bits(196_242),
        Fixed::from_bits(-38_274_548_780),
    );
    assert_eq!(long.unit().map(|u| -u), (-long).unit());
    let q = Quat::new(
        Fixed::from_bits(31_850),
        Fixed::from_bits(24_465),
        Fixed::from_bits(26_487),
        Fixed::from_bits(44_502),
    );
    let offset = Vec3::new(
        Fixed::from_bits(-5_092_826),
        Fixed::from_bits(4_698_470),
        Fixed::from_bits(-2_796_003),
    );
    assert_eq!(q.rotate(-offset), -q.rotate(offset));
    let mut random = Lcg(7);
    for _ in 0..20_000 {
        let v = Vec3::new(
            Fixed::from_bits(random.next(1 << 40)),
            Fixed::from_bits(random.next(1 << 30)),
            Fixed::from_bits(random.next(1 << 36)),
        );
        assert_eq!(v.unit().map(|u| -u), (-v).unit());
        let axis = Vec3::new(
            Fixed::from_bits(random.next(1 << 17)),
            Fixed::from_bits(random.next(1 << 17)),
            Fixed::ONE,
        );
        let angle = Angle::from_bits(u32::try_from(random.next(1 << 31).abs()).unwrap_or(0) | 1);
        let first = Quat::from_axis_angle(axis, angle);
        assert_eq!(Quat::from_axis_angle(axis, -angle), first.conjugate());
        let second = Quat::from_axis_angle(
            Vec3::new(
                Fixed::ONE,
                Fixed::from_bits(random.next(1 << 16)),
                Fixed::ZERO,
            ),
            angle,
        );
        assert_eq!((-first) * second, -(first * second));
        let point = Vec3::new(
            Fixed::from_bits(random.next(1 << 30)),
            Fixed::from_bits(random.next(1 << 30)),
            Fixed::from_bits(random.next(1 << 30)),
        );
        assert_eq!(first.rotate(-point), -first.rotate(point));
    }
}

/// An `Angle` in degrees, as `f64`.
fn degrees(angle: Angle) -> f64 {
    f64::from(angle.to_bits()) * 360.0 / 4_294_967_296.0
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 is the reference this result is checked against; nothing computed here reaches shipped code or a digest"
)]
fn angles_between_vectors_hold_for_short_and_long_vectors() {
    let short = Vec3::new(Fixed::from_bits(2), Fixed::from_bits(1), Fixed::ZERO);
    let other = Vec3::new(
        Fixed::from_bits(1),
        Fixed::from_bits(1),
        Fixed::from_bits(1),
    );
    let reference = (3.0f64 / (5.0f64.sqrt() * 3.0f64.sqrt()))
        .acos()
        .to_degrees();
    assert!((degrees(short.angle_between(other)) - reference).abs() < 1e-6);
    // Long vectors about a long axis: within a few angle units of f64.
    let a = Vec3::from_ints(1000, 37, -250);
    let b = Vec3::from_ints(-300, 700, 410);
    let n = Vec3::from_ints(20, 500, -90);
    let [af, bf, nf] = [a, b, n].map(|v| v.to_f32().map(f64::from));
    let cross = |u: [f64; 3], v: [f64; 3]| {
        [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]
    };
    let dot = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let length = dot(nf, nf).sqrt();
    let sine = dot(nf, cross(af, bf)) / length;
    let cosine = dot(af, bf) - dot(af, nf) * dot(bf, nf) / (length * length);
    let expected = sine.atan2(cosine) * 4_294_967_296.0 / core::f64::consts::TAU;
    let got = a.signed_angle_about(b, n).signed_bits() as f64;
    assert!((got - expected).abs() < 64.0, "{got} against {expected}");
}

#[test]
fn look_rotation_takes_a_short_up_as_a_direction() {
    let short_up = Vec3::new(Fixed::ZERO, Fixed::from_bits(6), Fixed::ZERO);
    assert_eq!(
        Quat::look_rotation(Vec3::Z, short_up),
        Quat::look_rotation(Vec3::Z, Vec3::Y)
    );
    assert_eq!(Quat::look_rotation(Vec3::Z, Vec3::Y), Quat::IDENTITY);
    // Parallel and zero ups still give a rotation that looks the right way.
    for up in [Vec3::Z, -Vec3::Z, Vec3::ZERO] {
        let q = Quat::look_rotation(Vec3::Z, up);
        assert!(gap(q.rotate(Vec3::Z).z, Fixed::ONE) <= 2);
    }
}

#[test]
fn contracts_hold_at_the_edges_of_the_range() {
    let before = saturations();
    assert_eq!(Fixed::MIN.lerp(Fixed::MAX, Fixed::ONE), Fixed::MAX);
    let (low, high) = (Fixed::from_bits(-(1 << 62)), Fixed::from_bits(1 << 62));
    assert_eq!(low.lerp(high, Fixed::ONE), high);
    assert_eq!(low.lerp(high, Fixed::HALF), Fixed::ZERO);
    assert_eq!(saturations().0 - before.0, 0);
    assert_eq!(
        Fixed::from_int(5).wrap(Fixed::from_int(3), Fixed::ONE),
        Fixed::ONE
    );
    assert_eq!(
        Fixed::from_int(5).wrap(Fixed::ONE, Fixed::from_int(3)),
        Fixed::ONE
    );
    let mut random = Lcg(11);
    for _ in 0..20_000 {
        let v = Vec3::new(
            Fixed::from_bits(random.next(1 << 40)),
            Fixed::from_bits(random.next(1 << 40)),
            Fixed::from_bits(random.next(1 << 20)),
        );
        let max = Fixed::from_bits(random.next(1 << 30).abs());
        let clamped = v.clamp_length(max);
        assert!(
            clamped.length_squared_wide() <= max.wide_mul(max),
            "{v:?} {max:?}"
        );
        let flat = renew_fixed::Vec2::new(v.x, v.y).clamp_length(max);
        assert!(flat.length_squared_wide() <= max.wide_mul(max));
    }
    let diagonal = Vec3::new(Fixed::MAX, Fixed::MAX, Fixed::ZERO)
        .normalize()
        .unwrap_or(Vec3::ZERO);
    assert!(
        gap(diagonal.x, Fixed::from_ratio(7071, 10_000)) < 8 && diagonal.x == diagonal.y,
        "{diagonal:?}"
    );
    for raw in (0..=65_536).step_by(97) {
        for ease in [
            renew_fixed::Ease::BounceIn,
            renew_fixed::Ease::BounceOut,
            renew_fixed::Ease::BounceInOut,
        ] {
            let value = ease.apply(Fixed::from_bits(raw));
            assert!(
                value >= Fixed::ZERO && value <= Fixed::ONE,
                "{ease:?} at {raw}: {value:?}"
            );
        }
    }
}

#[test]
fn an_empty_box_moves_without_saturating() {
    let before = saturations();
    let moved = renew_fixed::Aabb3::EMPTY
        .translate(Vec3::ONE)
        .swept(Vec3::ONE);
    assert!(moved.is_empty());
    let flat = renew_fixed::Aabb2::EMPTY
        .translate(renew_fixed::Vec2::ONE)
        .swept(renew_fixed::Vec2::ONE);
    assert!(flat.is_empty());
    assert_eq!(saturations().0 - before.0, 0);
}

#[test]
fn small_conversions_and_constants_are_as_documented() {
    let raw = (1i64 << 60) + (1 << 36) + 1;
    assert_eq!(Fixed::from_bits(raw).to_f32().to_bits(), 0x5580_0001);
    assert_eq!(
        Fixed::from_bits(-raw).to_f32(),
        -Fixed::from_bits(raw).to_f32()
    );
    assert_eq!(Fixed::from_ratio(3, 2).to_f32(), 1.5);
    assert_eq!(
        Angle::HALF.to_bits() - Angle::from_radians(Fixed::PI).to_bits(),
        4341
    );
}

#[test]
fn a_point_crosses_the_segment_it_lies_on() {
    use renew_fixed::Vec2;
    use renew_fixed::geometry::segment_intersection_2d;
    let point = Vec2::new(Fixed::ONE, Fixed::ONE);
    let (b0, b1) = (
        Vec2::ZERO,
        Vec2::new(Fixed::from_int(4), Fixed::from_int(4)),
    );
    assert_eq!(
        segment_intersection_2d(point, point, b0, b1),
        Some((Fixed::ZERO, Fixed::from_ratio(1, 4)))
    );
    assert_eq!(
        segment_intersection_2d(b0, b1, point, point),
        Some((Fixed::from_ratio(1, 4), Fixed::ZERO))
    );
    assert_eq!(
        segment_intersection_2d(point, point, point, point),
        Some((Fixed::ZERO, Fixed::ZERO))
    );
    let off = Vec2::new(Fixed::ONE, Fixed::TWO);
    assert_eq!(segment_intersection_2d(off, off, b0, b1), None);
    let beyond = Vec2::new(Fixed::from_int(5), Fixed::from_int(5));
    assert_eq!(segment_intersection_2d(beyond, beyond, b0, b1), None);
}

#[test]
fn a_negative_angle_limit_does_not_move() {
    let start = Angle::from_degrees(10);
    let target = Angle::from_degrees(50);
    assert_eq!(start.approach(target, Angle::from_degrees(-1)), start);
    assert_eq!(
        start.approach(target, Angle::from_degrees(5)),
        Angle::from_degrees(15)
    );
    assert_eq!(start.approach(target, Angle::HALF), target);
}
