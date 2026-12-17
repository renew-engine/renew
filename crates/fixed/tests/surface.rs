//! The convenience surface: constructors, operator forms, accessors and the
//! small helpers around the core kernels. Each is checked against the value
//! it promises, worked out by hand, and against the longer spelling it is
//! shorthand for.

use renew_fixed::geometry::{closest_point_on_aabb, closest_point_on_segment, ray_aabb};
use renew_fixed::{
    Aabb2, Aabb3, Affine3, Angle, Digest, Fine, FineMat3, FineQuat, FineVec3, Fixed, Mat2, Mat3,
    ParseFixedError, Plane3, Quat, Ray2, Ray3, Rot2, Transform2, Transform3, Vec2, Vec3, Wide,
};

fn int(v: i32) -> Fixed {
    Fixed::from_int(v)
}

fn ratio(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

/// Whether `a` and `b` are within `raw` units in the last place.
fn near(a: Fixed, b: Fixed, raw: i64) -> bool {
    (a.to_bits() - b.to_bits()).abs() <= raw
}

fn near2(a: Vec2, b: Vec2, raw: i64) -> bool {
    near(a.x, b.x, raw) && near(a.y, b.y, raw)
}

fn near3(a: Vec3, b: Vec3, raw: i64) -> bool {
    near(a.x, b.x, raw) && near(a.y, b.y, raw) && near(a.z, b.z, raw)
}

fn quarter_about_z() -> Quat {
    Quat::from_axis_angle(Vec3::Z, Angle::QUARTER)
}

// ---------------------------------------------------------------- scalars

#[test]
fn fine_min_max_and_assigning_operators() {
    let (quarter, half) = (Fine::from_ratio(1, 4), Fine::from_ratio(1, 2));
    assert_eq!(quarter.min(half), quarter);
    assert_eq!(half.min(quarter), quarter);
    assert_eq!(quarter.max(half), half);
    assert_eq!(half.max(quarter), half);
    // Equal operands: either is the answer, and they are the same value.
    assert_eq!(half.max(half), half);

    let mut sum = quarter;
    sum += half;
    assert_eq!(sum, Fine::from_ratio(3, 4));
    sum -= Fine::ONE;
    assert_eq!(sum, -quarter);
    // Q31.32: a quarter is exactly 2^30 raw.
    assert_eq!(quarter.to_bits(), 1 << 30);
}

#[test]
fn fine_from_fixed_is_exact_and_widens_by_sixteen_bits() {
    let value = Fixed::from_bits(-12_345);
    let fine: Fine = value.into();
    assert_eq!(fine.to_bits(), -12_345 << 16);
    assert_eq!(fine.to_fixed(), value);
    assert_eq!(Fine::from(Fixed::ZERO), Fine::ZERO);
}

#[test]
fn fine_vectors_and_matrices() {
    let quarter = FineVec3::splat(Fine::from_ratio(1, 4));
    assert_eq!(quarter, FineVec3::new(quarter.x, quarter.x, quarter.x));
    // A quarter of eight is two, exactly, on every axis; the sign carries.
    assert_eq!(quarter.mul_fixed(int(8)), Vec3::from_ints(2, 2, 2));
    assert_eq!(quarter.mul_fixed(int(-8)), Vec3::from_ints(-2, -2, -2));
    assert_eq!(quarter.mul_fixed(Fixed::ZERO), Vec3::ZERO);

    assert_eq!(FineMat3::default(), FineMat3::IDENTITY);
    let diagonal = FineMat3::from_diagonal(FineVec3::new(
        Fine::ONE,
        Fine::from_ratio(1, 2),
        -Fine::from_ratio(1, 4),
    ));
    assert_eq!(
        diagonal.mul_vec(Vec3::from_ints(3, 4, 8)),
        Vec3::from_ints(3, 2, -2)
    );
    assert_eq!(
        diagonal.to_mat3().row(1),
        Vec3::new(int(0), ratio(1, 2), int(0))
    );
}

#[test]
fn fixed_sum_over_references() {
    let values = [ratio(1, 2), ratio(1, 4), int(-2)];
    let total: Fixed = values.iter().sum();
    assert_eq!(total, ratio(-5, 4));
    let none: [Fixed; 0] = [];
    assert_eq!(none.iter().sum::<Fixed>(), Fixed::ZERO);
}

#[test]
fn wide_sign() {
    assert!(int(-3).wide_mul(int(2)).is_negative());
    assert!(!int(-3).wide_mul(int(-2)).is_negative());
    assert!(!Wide::ZERO.is_negative());
    // The smallest negative product is still negative: nothing rounds.
    assert!(
        Fixed::from_bits(-1)
            .wide_mul(Fixed::from_bits(1))
            .is_negative()
    );
}

#[test]
fn parse_errors_describe_themselves() {
    assert_eq!(
        "".parse::<Fixed>().unwrap_err().to_string(),
        "cannot read a number from an empty string"
    );
    assert_eq!(
        "1.2.3".parse::<Fixed>().unwrap_err().to_string(),
        "not a decimal number"
    );
    assert_eq!("1x".parse::<Fixed>().err(), Some(ParseFixedError::Invalid));
    assert_eq!(
        "1e300".parse::<Fixed>().err(),
        Some(ParseFixedError::OutOfRange)
    );
    assert_eq!(
        ParseFixedError::OutOfRange.to_string(),
        "number is outside the fixed-point range"
    );
}

#[test]
fn display_past_sixteen_digits_pads_with_zeros_and_keeps_the_sign() {
    assert_eq!(format!("{:.18}", ratio(-3, 2)), "-1.500000000000000000");
    assert_eq!(format!("{:.18}", ratio(3, 2)), "1.500000000000000000");
    // 2^-16 has exactly sixteen decimals; past that only zeros.
    assert_eq!(format!("{:.17}", Fixed::EPSILON), "0.00001525878906250");
}

#[test]
fn angle_from_f32_radians() {
    let half = Angle::from_radians_f32(core::f32::consts::PI);
    // One raw unit of Q16 radians is 2¹⁶/2π ≈ 10 430 units of a 2⁻³² turn;
    // the f32 and then the Q16 pattern round π, so within half of that.
    let off = half.to_bits().abs_diff(Angle::HALF.to_bits());
    assert!(off < 5216, "{off}");
    assert_eq!(Angle::from_radians_f32(0.0), Angle::ZERO);
    let back = Angle::from_radians_f32(-core::f32::consts::FRAC_PI_2);
    assert!(back.to_bits().abs_diff(Angle::THREE_QUARTERS.to_bits()) < 5216);
}

#[test]
fn vec2_from_f32_is_exact_on_binary_fractions() {
    assert_eq!(
        Vec2::from_f32([1.5, -2.25]),
        Vec2::new(ratio(3, 2), ratio(-9, 4))
    );
    assert_eq!(Vec2::from_f32([0.0, -0.0]), Vec2::ZERO);
    assert_eq!(Vec2::from_f32([1.5, -2.25]).to_f32(), [1.5, -2.25]);
}

// ---------------------------------------------------------------- curves

#[test]
fn scalar_cubic_bezier_and_catmull_rom() {
    let (zero, one) = (Fixed::ZERO, Fixed::ONE);
    // An ease-in-out shape: symmetric, so it passes through the middle.
    assert_eq!(
        Fixed::cubic_bezier(zero, zero, one, one, Fixed::HALF),
        Fixed::HALF
    );
    assert_eq!(Fixed::cubic_bezier(zero, zero, one, one, zero), zero);
    assert_eq!(Fixed::cubic_bezier(zero, zero, one, one, one), one);
    // At a quarter: 3·(1/4)²·(3/4) + (1/4)³ = 10/64.
    assert_eq!(
        Fixed::cubic_bezier(zero, zero, one, one, ratio(1, 4)),
        ratio(10, 64)
    );

    // On evenly spaced points the spline is the straight line.
    let (p0, p1, p2, p3) = (int(0), int(1), int(2), int(3));
    assert_eq!(Fixed::catmull_rom(p0, p1, p2, p3, zero), p1);
    assert_eq!(Fixed::catmull_rom(p0, p1, p2, p3, one), p2);
    assert_eq!(Fixed::catmull_rom(p0, p1, p2, p3, Fixed::HALF), ratio(3, 2));
    // A bump: 0, 1, 1, 0 peaks above one between the middle points.
    let peak = Fixed::catmull_rom(int(0), int(1), int(1), int(0), Fixed::HALF);
    assert_eq!(peak, ratio(9, 8));
}

// ---------------------------------------------------------------- digest

#[test]
fn digest_typed_writes_fold_the_documented_bytes() {
    let fold = |bytes: &[&[u8]]| {
        let mut d = Digest::new();
        for b in bytes {
            d.write_bytes(b);
        }
        d.finish()
    };
    assert_eq!(Digest::default(), Digest::new());

    let mut d = Digest::new();
    d.write_u16(0x0201);
    d.write_i32(-2);
    d.write_digest(7);
    assert_eq!(
        d.finish(),
        fold(&[&[1, 2], &(-2i32).to_le_bytes(), &7u64.to_le_bytes()])
    );

    let mut d = Digest::new();
    d.write_fine(Fine::from_bits(-5));
    d.write_angle(Angle::QUARTER);
    d.write_vec2(Vec2::new(Fixed::from_bits(1), Fixed::from_bits(2)));
    assert_eq!(
        d.finish(),
        fold(&[
            &(-5i64).to_le_bytes(),
            &(1u32 << 30).to_le_bytes(),
            &1i64.to_le_bytes(),
            &2i64.to_le_bytes(),
        ])
    );

    // Compound writes are their parts, in field order.
    let q = quarter_about_z();
    let mut d = Digest::new();
    d.write_quat(q);
    let mut parts = Digest::new();
    for c in [q.x, q.y, q.z, q.w] {
        parts.write_fixed(c);
    }
    assert_eq!(d.finish(), parts.finish());

    let fq = FineQuat::from_quat(q);
    let mut d = Digest::new();
    d.write_fine_quat(fq);
    let mut parts = Digest::new();
    for raw in fq.to_bits() {
        parts.write_i64(raw);
    }
    assert_eq!(d.finish(), parts.finish());

    let m = Mat3::from_quat(q);
    let pose = Transform3::new(Vec3::from_ints(1, 2, 3), q);
    let affine = Affine3::new(m, Vec3::from_ints(4, 5, 6));
    let planar = Transform2::new(Vec2::from_ints(7, 8), Angle::HALF);
    let mut d = Digest::new();
    d.write_mat3(&m);
    d.write_transform(&pose);
    d.write_transform2(&planar);
    d.write_affine(&affine);
    let mut parts = Digest::new();
    for col in m.cols {
        parts.write_vec3(col);
    }
    parts.write_vec3(pose.translation);
    parts.write_quat(pose.rotation);
    parts.write_vec2(planar.translation);
    parts.write_angle(planar.rotation);
    for col in affine.linear.cols {
        parts.write_vec3(col);
    }
    parts.write_vec3(affine.translation);
    assert_eq!(d.finish(), parts.finish());

    // And a different value is a different digest.
    let mut other = Digest::new();
    other.write_transform2(&Transform2::new(Vec2::from_ints(7, 8), Angle::QUARTER));
    let mut same = Digest::new();
    same.write_transform2(&planar);
    assert_ne!(other.finish(), same.finish());
}

// ---------------------------------------------------------------- vectors

#[test]
fn vec2_component_helpers() {
    let a = Vec2::from_ints(-3, 4);
    assert_eq!(
        a.component_mul(Vec2::from_ints(2, -1)),
        Vec2::from_ints(-6, -4)
    );
    assert_eq!(a.abs(), Vec2::from_ints(3, 4));
    assert_eq!(a.max_component(), int(4));
    assert_eq!(a.min_component(), int(-3));
    assert_eq!(a / int(2), Vec2::new(ratio(-3, 2), int(2)));
    assert_eq!(a.xz_from(), Vec3::from_ints(-3, 9, 4));
}

/// `to_xz` under a name that reads well in the assertion above.
trait XzFrom {
    fn xz_from(self) -> Vec3;
}

impl XzFrom for Vec2 {
    fn xz_from(self) -> Vec3 {
        self.to_xz(int(9))
    }
}

#[test]
fn vec2_normalising_forms() {
    let v = Vec2::from_ints(3, 4);
    let unit = Vec2::new(ratio(3, 5), ratio(4, 5));
    assert!(near2(v.normalize_or_zero(), unit, 1));
    assert_eq!(Vec2::ZERO.normalize_or_zero(), Vec2::ZERO);
    assert_eq!(Vec2::ZERO.normalize_or(Vec2::Y), Vec2::Y);
    assert!(near2(v.normalize_or(Vec2::Y), unit, 1));

    let (dir, len) = v.normalize_and_length().unwrap();
    assert!(near2(dir, unit, 1));
    assert_eq!(len, int(5));
    assert_eq!(Vec2::ZERO.normalize_and_length(), None);

    assert_eq!(Vec2::ZERO.unit_or(Vec2::X), Vec2::X);
    assert!(near2(v.unit_or(Vec2::X), unit, 1));
    let (dir, len) = v.unit_and_length().unwrap();
    assert!(near2(dir, unit, 1));
    assert_eq!(len, int(5));
    assert_eq!(Vec2::ZERO.unit_and_length(), None);
}

#[test]
fn vec2_projection_motion_and_products() {
    let v = Vec2::from_ints(3, 4);
    // Removing the x component leaves the y one, exactly.
    assert_eq!(v.reject_from_unit(Vec2::X), Vec2::from_ints(0, 4));
    assert_eq!(v.reject_from_unit(Vec2::Y), Vec2::from_ints(3, 0));

    // Within reach: lands on the target exactly.
    assert_eq!(Vec2::ZERO.move_towards(v, int(5)), v);
    assert_eq!(Vec2::ZERO.move_towards(v, int(9)), v);
    // Out of reach: one step along the line, never past the limit.
    let step = Vec2::ZERO.move_towards(v, int(1));
    assert!(near2(step, Vec2::new(ratio(3, 5), ratio(4, 5)), 1));
    assert!(step.length() <= int(1));
    // Zero or negative reach stays put.
    assert_eq!(v.move_towards(Vec2::ZERO, Fixed::ZERO), v);
    assert_eq!(v.move_towards(Vec2::ZERO, int(-1)), v);

    let w = Vec2::from_ints(-2, 5);
    assert_eq!(v.dot_wide(w), int(14).wide_mul(Fixed::ONE));
    assert_eq!(v.dot_fused(w), int(14));
    // Fused rounds once: 1.5·(2⁻¹⁶) twice is 3 units of 2⁻¹⁶, not 2+2.
    let half_ulp = Vec2::new(ratio(3, 2), ratio(3, 2));
    let tiny = Vec2::new(Fixed::EPSILON, Fixed::EPSILON);
    assert_eq!(half_ulp.dot_fused(tiny), Fixed::from_bits(3));
    assert_eq!(half_ulp.dot(tiny), Fixed::from_bits(4));
}

#[test]
fn vec3_helpers() {
    let v = Vec3::from_ints(2, -7, 5);
    assert_eq!(v.min_component(), int(-7));
    assert_eq!(Vec3::from_ints(1, 2, -9).min_component(), int(-9));
    assert_eq!(Vec3::from_ints(-9, 2, 1).min_component(), int(-9));
    assert_eq!(v.xz(), Vec2::from_ints(2, 5));
    assert_eq!(v / int(-2), Vec3::new(int(-1), ratio(7, 2), ratio(-5, 2)));

    let (dir, len) = Vec3::from_ints(0, 3, 4).normalize_and_length().unwrap();
    assert!(near3(dir, Vec3::new(int(0), ratio(3, 5), ratio(4, 5)), 1));
    assert_eq!(len, int(5));
    assert_eq!(Vec3::ZERO.normalize_and_length(), None);

    let w = Vec3::from_ints(1, 1, -1);
    assert_eq!(v.dot_fused(w), int(-10));
    assert_eq!(v.cross_fused(w), v.cross(w));
    assert_eq!(Vec3::X.cross_fused(Vec3::Y), Vec3::Z);
    // One rounding for the whole sum: three products of 1.5 ulp make 4.5,
    // which rounds to 5 (ties away), where three separate roundings give 6.
    let a = Vec3::splat(ratio(3, 2));
    let tiny = Vec3::splat(Fixed::EPSILON);
    assert_eq!(a.dot_fused(tiny), Fixed::from_bits(5));
    assert_eq!(a.dot(tiny), Fixed::from_bits(6));
}

#[test]
fn compound_assignment_and_sums_on_vectors() {
    let mut a = Vec2::from_ints(1, 2);
    a += Vec2::from_ints(3, 4);
    assert_eq!(a, Vec2::from_ints(4, 6));
    a -= Vec2::from_ints(1, 1);
    assert_eq!(a, Vec2::from_ints(3, 5));
    a *= int(2);
    assert_eq!(a, Vec2::from_ints(6, 10));
    a /= int(4);
    assert_eq!(a, Vec2::new(ratio(3, 2), ratio(5, 2)));

    let mut b = Vec3::from_ints(1, 2, 3);
    b += Vec3::ONE;
    assert_eq!(b, Vec3::from_ints(2, 3, 4));
    b -= Vec3::from_ints(2, 0, 0);
    assert_eq!(b, Vec3::from_ints(0, 3, 4));
    b *= int(-1);
    assert_eq!(b, Vec3::from_ints(0, -3, -4));
    b /= int(2);
    assert_eq!(b, Vec3::new(int(0), ratio(-3, 2), int(-2)));

    let total: Vec2 = [Vec2::X, Vec2::Y, Vec2::from_ints(-2, 0)].into_iter().sum();
    assert_eq!(total, Vec2::from_ints(-1, 1));
    let total: Vec3 = [Vec3::X, Vec3::Z, Vec3::Z].into_iter().sum();
    assert_eq!(total, Vec3::from_ints(1, 0, 2));
    assert_eq!(core::iter::empty::<Vec3>().sum::<Vec3>(), Vec3::ZERO);
}

#[test]
fn normalising_a_vec2_at_the_top_of_the_range() {
    // Components within a factor of four of the range's end: the length
    // itself would saturate, so the direction is taken from a quarter.
    let huge = Vec2::new(Fixed::MAX, Fixed::MAX);
    let unit = huge.normalize().unwrap();
    let diagonal = Fixed::from_bits(46_341); // √½ at Q16, rounded
    assert!(near2(unit, Vec2::new(diagonal, diagonal), 1), "{unit:?}");
    let along = Vec2::new(Fixed::MIN, Fixed::ZERO).normalize().unwrap();
    assert_eq!(along, Vec2::new(-Fixed::ONE, Fixed::ZERO));
}

// ---------------------------------------------------------------- matrices

#[test]
fn mat3_rows_defaults_and_negation() {
    assert_eq!(Mat3::default(), Mat3::IDENTITY);
    let m = Mat3::from_cols(
        Vec3::from_ints(1, 2, 3),
        Vec3::from_ints(4, 5, 6),
        Vec3::from_ints(7, 8, 9),
    );
    assert_eq!(m.row(0), Vec3::from_ints(1, 4, 7));
    assert_eq!(m.row(1), Vec3::from_ints(2, 5, 8));
    assert_eq!(m.row(2), Vec3::from_ints(3, 6, 9));
    let n = -m;
    assert_eq!(n.cols[0], Vec3::from_ints(-1, -2, -3));
    assert_eq!(n.cols[2], Vec3::from_ints(-7, -8, -9));
    assert_eq!(-(-m), m);

    let q = quarter_about_z();
    assert_eq!(Mat3::from_quat(q), q.to_mat3());
    // A quarter turn about +Z takes +X to +Y.
    assert!(near3(Mat3::from_quat(q) * Vec3::X, Vec3::Y, 2));
}

#[test]
#[should_panic(expected = "Mat3::row needs an index below three")]
fn mat3_row_out_of_range_panics() {
    let _ = Mat3::IDENTITY.row(3);
}

#[test]
fn mat2_default_is_identity() {
    assert_eq!(Mat2::default(), Mat2::IDENTITY);
    assert_eq!(
        Mat2::default().solve(Vec2::from_ints(3, -4)),
        Some(Vec2::from_ints(3, -4))
    );
}

// ---------------------------------------------------------------- rotations

#[test]
fn quat_default_and_compound_product() {
    assert_eq!(Quat::default(), Quat::IDENTITY);
    let q = quarter_about_z();
    let mut r = q;
    r *= q;
    assert_eq!(r, q * q);
    // Two quarter turns about +Z take +X to −X.
    assert!(near3(r.rotate(Vec3::X), -Vec3::X, 2));
}

#[test]
fn fine_quat_surface() {
    assert_eq!(FineQuat::default(), FineQuat::IDENTITY);
    let q = FineQuat::from(quarter_about_z());
    assert_eq!(q.inverse(), q.conjugate());
    assert!(near3(q.rotate(Vec3::X), Vec3::Y, 2));
    assert!(near3(q.inverse().rotate(Vec3::Y), Vec3::X, 2));

    let mut twice = q;
    twice *= q;
    assert_eq!(twice, q * q);
    assert!(near3(twice.rotate(Vec3::Y), -Vec3::Y, 2));

    // Through the coarse type and back: the same rotation.
    let coarse: Quat = q.into();
    assert_eq!(coarse, q.to_quat());
    assert!(near(coarse.z, quarter_about_z().z, 1));
}

// ---------------------------------------------------------------- poses

#[test]
fn transform3_surface() {
    assert_eq!(Transform3::default(), Transform3::IDENTITY);
    let t = Vec3::from_ints(1, 2, 3);
    let moved = Transform3::from_translation(t);
    assert_eq!(moved.rotation, Quat::IDENTITY);
    assert_eq!(moved * Vec3::ZERO, t);
    // Directions do not translate.
    assert_eq!(moved.apply_vector(Vec3::X), Vec3::X);

    let turned = Transform3::from_rotation(quarter_about_z());
    assert_eq!(turned.translation, Vec3::ZERO);
    assert!(near3(turned.apply_vector(Vec3::X), Vec3::Y, 2));
    assert!(near3(turned.inverse_apply_vector(Vec3::Y), Vec3::X, 2));

    let mut pose = moved;
    pose *= turned;
    assert_eq!(pose, moved * turned);
    // Rotate first, then translate.
    assert!(near3(pose * Vec3::X, Vec3::from_ints(1, 3, 3), 2));
}

#[test]
fn transform2_surface() {
    assert_eq!(Rot2::default(), Rot2::IDENTITY);
    let moved = Transform2::from_translation(Vec2::from_ints(5, -1));
    assert_eq!(moved.rotation, Angle::ZERO);
    assert_eq!(moved * Vec2::ZERO, Vec2::from_ints(5, -1));

    let turned = Transform2::from_rotation(Angle::QUARTER);
    assert_eq!(turned.translation, Vec2::ZERO);
    // Quarter turns are exact in the plane.
    assert_eq!(turned.x_axis(), Vec2::Y);
    assert_eq!(turned.y_axis(), -Vec2::X);
    assert_eq!(turned.inverse_apply_vector(Vec2::Y), Vec2::X);
    assert_eq!(moved.inverse_apply_vector(Vec2::Y), Vec2::Y);

    let mut pose = moved;
    pose *= turned;
    assert_eq!(pose, moved * turned);
    assert_eq!(pose * Vec2::X, Vec2::from_ints(5, 0));
}

#[test]
fn affine3_surface() {
    assert_eq!(Affine3::default(), Affine3::IDENTITY);
    let moved = Affine3::from_translation(Vec3::from_ints(1, 0, -1));
    assert_eq!(moved.linear, Mat3::IDENTITY);
    assert_eq!(moved * Vec3::ZERO, Vec3::from_ints(1, 0, -1));
    assert_eq!(moved.apply_vector(Vec3::X), Vec3::X);

    let scaled = Affine3::new(
        Mat3::from_cols(Vec3::from_ints(2, 0, 0), Vec3::from_ints(0, 3, 0), Vec3::Z),
        Vec3::ZERO,
    );
    assert_eq!(scaled.apply_vector(Vec3::ONE), Vec3::from_ints(2, 3, 1));
    let mut both = moved;
    both *= scaled;
    assert_eq!(both, moved * scaled);
    assert_eq!(both * Vec3::ONE, Vec3::from_ints(3, 3, 0));
}

// ---------------------------------------------------------------- boxes

#[test]
fn aabb2_set_operations() {
    let a = Aabb2::new(Vec2::from_ints(0, 0), Vec2::from_ints(4, 4));
    let far = Aabb2::new(Vec2::from_ints(5, 5), Vec2::from_ints(6, 6));
    assert_eq!(a.intersection(far), None);
    assert_eq!(
        a.intersection(Aabb2::new(Vec2::from_ints(2, 3), Vec2::from_ints(9, 9))),
        Some(Aabb2::new(Vec2::from_ints(2, 3), Vec2::from_ints(4, 4)))
    );

    let inner = Aabb2::new(Vec2::from_ints(1, 1), Vec2::from_ints(3, 4));
    assert!(a.contains_aabb(inner));
    assert!(!inner.contains_aabb(a));
    assert!(!a.contains_aabb(far));
    // Empty is inside anything non-empty, and nothing is inside empty.
    assert!(a.contains_aabb(Aabb2::EMPTY));
    assert!(!Aabb2::EMPTY.contains_aabb(Aabb2::EMPTY));
    assert!(!Aabb2::EMPTY.contains_aabb(a));

    assert_eq!(
        a.expand(int(1)),
        Aabb2::new(Vec2::from_ints(-1, -1), Vec2::from_ints(5, 5))
    );
    // A negative margin shrinks.
    assert_eq!(
        a.expand(int(-1)),
        Aabb2::new(Vec2::from_ints(1, 1), Vec2::from_ints(3, 3))
    );

    assert_eq!(
        a.translate(Vec2::from_ints(2, -3)),
        Aabb2::new(Vec2::from_ints(2, -3), Vec2::from_ints(6, 1))
    );
    // Empty is returned as it is: no sentinel arithmetic to saturate.
    assert_eq!(Aabb2::EMPTY.translate(Vec2::from_ints(1, 1)), Aabb2::EMPTY);
    assert_eq!(Aabb2::EMPTY.swept(Vec2::from_ints(1, 1)), Aabb2::EMPTY);
}

#[test]
fn aabb2_support_circle_ray_and_transform() {
    let a = Aabb2::new(Vec2::from_ints(-1, -2), Vec2::from_ints(3, 4));
    assert_eq!(a.support(Vec2::from_ints(1, -1)), Vec2::from_ints(3, -2));
    assert_eq!(a.support(Vec2::from_ints(-1, 1)), Vec2::from_ints(-1, 4));
    // Zero picks the minimum, on each axis.
    assert_eq!(a.support(Vec2::ZERO), Vec2::from_ints(-1, -2));

    assert!(a.intersects_circle(Vec2::from_ints(5, 0), int(2)));
    assert!(!a.intersects_circle(Vec2::from_ints(5, 0), ratio(19, 10)));
    assert!(!a.intersects_circle(Vec2::ZERO, int(-1)));
    assert!(!Aabb2::EMPTY.intersects_circle(Vec2::ZERO, int(100)));

    // Parallel to an axis and outside the slab: a miss, whatever the length.
    let beside = Ray2::new(Vec2::from_ints(-5, 6), Vec2::X);
    assert_eq!(a.ray_cast(&beside, int(100)), None);
    let below = Ray2::new(Vec2::from_ints(-5, -3), Vec2::X);
    assert_eq!(a.ray_cast(&below, int(100)), None);
    let through = Ray2::new(Vec2::from_ints(-5, 0), Vec2::X);
    assert_eq!(a.ray_cast(&through, int(100)), Some(int(4)));
    assert_eq!(a.ray_cast(&through, int(3)), None);

    let pose = Transform2::new(Vec2::from_ints(10, 0), Angle::QUARTER);
    assert_eq!(Aabb2::EMPTY.transformed(&pose), Aabb2::EMPTY);
    let turned = a.transformed(&pose);
    // Rotating (x, y) to (−y, x) and moving by 10: x in [6, 12], y in [−1, 3].
    assert!(turned.contains_aabb(Aabb2::new(Vec2::from_ints(6, -1), Vec2::from_ints(12, 3))));
    assert!(near2(turned.min, Vec2::from_ints(6, -1), 16), "{turned:?}");
    assert!(near2(turned.max, Vec2::from_ints(12, 3), 16), "{turned:?}");
}

#[test]
fn aabb3_set_operations_and_classification() {
    let a = Aabb3::new(Vec3::from_ints(0, 0, 0), Vec3::from_ints(4, 2, 1));
    let far = Aabb3::new(Vec3::from_ints(5, 0, 0), Vec3::from_ints(6, 1, 1));
    assert_eq!(a.intersection(far), None);
    assert!(!Aabb3::EMPTY.contains_aabb(a));
    assert!(!Aabb3::EMPTY.contains_aabb(Aabb3::EMPTY));
    assert!(a.contains_aabb(Aabb3::EMPTY));

    assert_eq!(a.longest_axis(), 0);
    assert_eq!(
        Aabb3::new(Vec3::ZERO, Vec3::from_ints(1, 3, 2)).longest_axis(),
        1
    );
    assert_eq!(
        Aabb3::new(Vec3::ZERO, Vec3::from_ints(1, 1, 2)).longest_axis(),
        2
    );
    // A cube: the lowest of equals.
    assert_eq!(Aabb3::new(Vec3::ZERO, Vec3::ONE).longest_axis(), 0);

    assert!(!a.intersects_sphere(Vec3::ZERO, int(-1)));
    assert!(!Aabb3::EMPTY.intersects_sphere(Vec3::ZERO, int(10)));
    assert!(a.intersects_sphere(Vec3::from_ints(6, 1, 0), int(2)));
    assert!(!a.intersects_sphere(Vec3::from_ints(6, 1, 0), ratio(199, 100)));

    let floor = Plane3::new(Vec3::Y, Fixed::ZERO);
    assert_eq!(Aabb3::EMPTY.side_of_plane(&floor), 0);
    assert_eq!(a.side_of_plane(&floor), 0); // touching the plane counts as through
    assert_eq!(
        Aabb3::new(Vec3::from_ints(0, 1, 0), Vec3::ONE * int(2)).side_of_plane(&floor),
        1
    );
    assert_eq!(
        Aabb3::new(Vec3::from_ints(0, -3, 0), Vec3::from_ints(1, -1, 1)).side_of_plane(&floor),
        -1
    );

    let stretch = Affine3::new(
        Mat3::from_cols(Vec3::from_ints(2, 0, 0), Vec3::Y, Vec3::Z),
        Vec3::ZERO,
    );
    assert_eq!(Aabb3::EMPTY.transformed_affine(&stretch), Aabb3::EMPTY);
    let wide = a.transformed_affine(&stretch);
    assert!(near3(wide.max, Vec3::from_ints(8, 2, 1), 16), "{wide:?}");
    assert!(wide.contains_aabb(Aabb3::new(Vec3::ZERO, Vec3::from_ints(8, 2, 1))));
}

#[test]
fn geometry_box_wrappers_agree_with_the_box_methods() {
    let b = Aabb3::new(Vec3::from_ints(-1, -1, -1), Vec3::ONE);
    let ray = Ray3::new(Vec3::from_ints(-5, 0, 0), Vec3::X);
    assert_eq!(ray_aabb(&ray, &b, int(100)), Some(int(4)));
    assert_eq!(ray_aabb(&ray, &b, int(3)), None);
    assert_eq!(ray_aabb(&ray, &b, int(100)), b.ray_cast(&ray, int(100)));

    assert_eq!(
        closest_point_on_aabb(Vec3::from_ints(5, 0, -7), &b),
        Vec3::from_ints(1, 0, -1)
    );
    // Inside: the point itself.
    let inside = Vec3::new(ratio(1, 2), ratio(-1, 3), Fixed::ZERO);
    assert_eq!(closest_point_on_aabb(inside, &b), inside);
}

#[test]
fn closest_point_on_segment_endpoints_and_middle() {
    let (a, b) = (Vec3::ZERO, Vec3::from_ints(4, 0, 0));
    assert_eq!(
        closest_point_on_segment(Vec3::from_ints(2, 3, 0), a, b),
        (Vec3::from_ints(2, 0, 0), Fixed::HALF)
    );
    assert_eq!(
        closest_point_on_segment(Vec3::from_ints(-2, 3, 0), a, b),
        (a, Fixed::ZERO)
    );
}

/// A triangle with collapsed corners is the segments it collapses to: its
/// nearest point must be the nearest point of those segments, whichever
/// corners coincide or line up.
#[test]
fn degenerate_triangles_are_their_segments() {
    use renew_fixed::geometry::closest_point_on_triangle;
    let line = |x: i32| Vec3::from_ints(x, 0, 0);
    let mut checked = 0;
    for xa in -2..=2 {
        for xb in -2..=2 {
            for xc in -2..=2 {
                for px in -3..=3 {
                    for py in 0..=1 {
                        let corners = [line(xa), line(xb), line(xc)];
                        let point = Vec3::from_ints(px, py, 0);
                        let (nearest, weights) =
                            closest_point_on_triangle(point, corners[0], corners[1], corners[2]);
                        let best = [0, 1, 2]
                            .map(|i| {
                                let (start, end) = (corners[i], corners[(i + 1) % 3]);
                                (closest_point_on_segment(point, start, end).0 - point).length()
                            })
                            .into_iter()
                            .min()
                            .unwrap();
                        assert!(
                            near((nearest - point).length(), best, 2),
                            "{point:?} on {corners:?}: got {nearest:?}"
                        );
                        // The weights rebuild the point and sum to one.
                        assert!(near(weights.iter().copied().sum(), Fixed::ONE, 2));
                        let rebuilt = corners[0] * weights[0]
                            + corners[1] * weights[1]
                            + corners[2] * weights[2];
                        assert!(near3(rebuilt, nearest, 4));
                        checked += 1;
                    }
                }
            }
        }
    }
    assert_eq!(checked, 125 * 14);

    // Two corners on top of each other, the third off the line through the
    // point's foot: the answer is on the remaining edge.
    let (point, w) = closest_point_on_triangle(
        Vec3::from_ints(1, 1, 0),
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::from_ints(2, 0, 0),
    );
    assert_eq!(point, Vec3::from_ints(1, 0, 0));
    assert_eq!(w[2], Fixed::HALF);
}

#[test]
fn ceiling_mul_div_rounds_up_and_refuses_a_zero_divisor() {
    use renew_fixed::int::mul_div_ceil;
    assert_eq!(mul_div_ceil(7, 3, 0), None);
    assert_eq!(mul_div_ceil(7, 3, 2), Some(11)); // 10.5 up
    assert_eq!(mul_div_ceil(-7, 3, 2), Some(-10)); // −10.5 up
    assert_eq!(mul_div_ceil(6, 3, 2), Some(9));
    // The product is formed wide: no overflow on the way.
    assert_eq!(mul_div_ceil(i64::MAX, 4, 4), Some(i64::MAX));
    assert_eq!(mul_div_ceil(i64::MAX, 4, 2), None);
}

#[test]
fn radian_sine_and_cosine() {
    assert_eq!(Fixed::ZERO.sin(), Fixed::ZERO);
    assert_eq!(Fixed::ZERO.cos(), Fixed::ONE);
    assert!(near(Fixed::HALF_PI.sin(), Fixed::ONE, 1));
    assert!(near(Fixed::PI.cos(), -Fixed::ONE, 1));
    // sin ½ = 0.479 425 5…, cos ½ = 0.877 582 5… at Q16.
    assert!(near(Fixed::HALF.sin(), Fixed::from_bits(31_420), 1));
    assert!(near(Fixed::HALF.cos(), Fixed::from_bits(57_513), 1));
    // Odd and even.
    assert_eq!((-Fixed::HALF).sin(), -Fixed::HALF.sin());
    assert_eq!((-Fixed::HALF).cos(), Fixed::HALF.cos());
    // Each is the matching half of `sin_cos`.
    let (s, c) = int(3).sin_cos();
    assert_eq!((int(3).sin(), int(3).cos()), (s, c));
}
