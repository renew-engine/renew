//! Property-based tests. Two strictly separated tiers:
//! - **bit-exact** properties, compared via `to_bits`, holding to the
//!   last bit **on the sampled domain** stated below;
//! - **tolerance** properties, where floating-point rounding is inherent,
//!   compared against an epsilon and labeled as such.
//!
//! Sampled domain, stated once and binding on every property here:
//! finite components in `(-1e6, 1e6)`. The strategy never generates NaN,
//! infinities, signed zero, or subnormals — outside that domain some
//! bit-exact laws genuinely fail (IEEE signed-zero cancellation: exact
//! cancellations produce `+0.0`, so `-(b × a)` and `0 · y` terms can flip
//! a zero's sign). Edge-domain behavior is covered by targeted unit tests
//! in the crate, not by these laws.

use core::num::NonZeroU64;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

use renew_math::{Aabb3, Alpha, Frustum, Mat4, Quat, Vec3, closest_point_on_triangle};

/// Finite, moderately sized components: large enough to explore, small
/// enough that tolerance properties are well-conditioned. See the module
/// docs for what this strategy deliberately excludes.
fn component() -> impl Strategy<Value = f32> {
    -1.0e6_f32..1.0e6_f32
}

fn vec3() -> impl Strategy<Value = Vec3> {
    (component(), component(), component()).prop_map(|(x, y, z)| Vec3::new(x, y, z))
}

fn unit_vec3() -> impl Strategy<Value = Vec3> {
    vec3().prop_filter_map("needs a direction", Vec3::try_normalize)
}

/// A scale with no component near zero, so the matrix it makes is
/// invertible and the inverse's arithmetic stays in a sane range.
///
/// **The floor is about the test, not about the type.** `affine_inverse`
/// deliberately refuses only an exactly-zero determinant, because a
/// bound on "small" would be a bound about units; a property that
/// sampled scales of `1e-30` would be measuring how much precision a
/// round trip loses rather than whether the inverse is the inverse.
fn invertible_scale() -> impl Strategy<Value = Vec3> {
    let axis = prop_oneof![-1e3f32..-1e-2f32, 1e-2f32..1e3f32];
    (axis.clone(), axis.clone(), axis).prop_map(|(x, y, z)| Vec3::new(x, y, z))
}

/// The shape a node transform actually is: scale, then rotate, then
/// translate.
fn affine() -> impl Strategy<Value = Mat4> {
    (vec3(), unit_vec3(), -3.0f32..3.0f32, invertible_scale()).prop_map(
        |(translation, axis, angle, scale)| {
            Mat4::from_translation(translation)
                * Mat4::from_quat(Quat::from_axis_angle(axis, angle))
                * Mat4::from_scale(scale)
        },
    )
}

fn bits(v: Vec3) -> [u32; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

proptest! {
    // Fixed RNG seed: the suite explores the same inputs on every run
    // and every machine, so a property failure anywhere reproduces
    // everywhere. Fresh exploration is a deliberate act (change the
    // seed), never an ambient one.
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(0x00D1_A600),
        ..ProptestConfig::default()
    })]

    // ---- bit-exact tier ----------------------------------------------

    #[test]
    fn addition_commutes_bitwise(a in vec3(), b in vec3()) {
        prop_assert_eq!(bits(a + b), bits(b + a));
    }

    #[test]
    fn dot_products_commute_bitwise(a in vec3(), b in vec3()) {
        prop_assert_eq!(a.dot(b).to_bits(), b.dot(a).to_bits());
    }

    #[test]
    fn double_negation_is_the_identity_bitwise(a in vec3()) {
        prop_assert_eq!(bits(-(-a)), bits(a));
    }

    #[test]
    fn cross_products_anticommute_bitwise(a in vec3(), b in vec3()) {
        // Domain-dependent: for parallel inputs the components cancel
        // exactly and IEEE gives +0.0 on both sides of the negation,
        // where negating flips the sign bit — the sampled domain makes
        // exact cancellation unreachable (see module docs).
        prop_assert_eq!(bits(a.cross(b)), bits(-(b.cross(a))));
    }

    #[test]
    fn identity_matrix_transforms_bitwise(a in vec3()) {
        // Domain-dependent: a -0.0 component would come back +0.0 through
        // the 0·y terms; the sampled domain excludes signed zero.
        prop_assert_eq!(bits(Mat4::IDENTITY.transform_point(a)), bits(a));
        prop_assert_eq!(bits(Mat4::IDENTITY.transform_vector(a)), bits(a));
    }

    #[test]
    fn identity_quaternion_rotates_bitwise(a in vec3()) {
        prop_assert_eq!(bits(Quat::IDENTITY.rotate(a)), bits(a));
    }

    #[test]
    fn min_and_max_bound_their_inputs_bitwise(a in vec3(), b in vec3()) {
        let low = a.min(b);
        let high = a.max(b);
        // min/max pick one of the two inputs per component, exactly.
        for (component_low, (component_a, component_b)) in
            [(low.x, (a.x, b.x)), (low.y, (a.y, b.y)), (low.z, (a.z, b.z))]
        {
            prop_assert!(
                component_low.to_bits() == component_a.to_bits()
                    || component_low.to_bits() == component_b.to_bits()
            );
        }
        prop_assert!(low.x <= high.x && low.y <= high.y && low.z <= high.z);
    }

    #[test]
    fn boxes_contain_what_built_them(points in prop::collection::vec(vec3(), 1..16)) {
        let bounds = Aabb3::from_points(&points).expect("non-empty input");
        for point in &points {
            prop_assert!(bounds.contains(*point));
        }
    }

    #[test]
    fn union_contains_both_operands(a in vec3(), b in vec3(), c in vec3(), d in vec3()) {
        let first = Aabb3::new(a.min(b), a.max(b));
        let second = Aabb3::new(c.min(d), c.max(d));
        let union = first.union(second);
        prop_assert!(union.contains(first.min()) && union.contains(first.max()));
        prop_assert!(union.contains(second.min()) && union.contains(second.max()));
        prop_assert!(union.intersects(first) && union.intersects(second));
    }

    #[test]
    fn lerp_endpoints_are_exact(a in vec3(), b in vec3()) {
        // t = 0 must return `self` exactly: a + (b - a) * 0 == a + 0.
        // (Exact because x * 0 = ±0 for finite x and x + ±0 = x, except
        // x = -0; the strategy's range keeps signed zero unreachable.)
        prop_assert_eq!(bits(a.lerp(b, 0.0)), bits(a));
    }

    // ---- tolerance tier ----------------------------------------------

    #[test]
    fn normalized_vectors_have_unit_length(v in unit_vec3()) {
        prop_assert!((v.length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn rotation_preserves_length(axis in unit_vec3(), angle in -10.0f32..10.0, v in vec3()) {
        let q = Quat::from_axis_angle(axis, angle);
        let rotated = q.rotate(v);
        let scale = v.length().max(1.0);
        prop_assert!((rotated.length() - v.length()).abs() / scale < 1e-4);
    }

    #[test]
    fn conjugate_undoes_rotation(axis in unit_vec3(), angle in -10.0f32..10.0, v in vec3()) {
        let q = Quat::from_axis_angle(axis, angle);
        let round_trip = q.conjugate().rotate(q.rotate(v));
        let scale = v.length().max(1.0);
        prop_assert!((round_trip - v).length() / scale < 1e-4);
    }

    #[test]
    fn matrix_and_quaternion_rotation_agree(
        axis in unit_vec3(),
        angle in -10.0f32..10.0,
        v in vec3(),
    ) {
        let q = Quat::from_axis_angle(axis, angle);
        let m = Mat4::from_quat(q);
        let scale = v.length().max(1.0);
        prop_assert!((m.transform_vector(v) - q.rotate(v)).length() / scale < 1e-4);
    }

    #[test]
    fn matrix_multiplication_is_associative_within_tolerance(
        a_axis in unit_vec3(),
        a_angle in -10.0f32..10.0,
        b_axis in unit_vec3(),
        b_angle in -10.0f32..10.0,
        translation in vec3(),
        point in vec3(),
    ) {
        // Well-conditioned inputs: rotations and a translation, applied
        // to a moderate point — float multiplication is not associative
        // in general, so this is a tolerance law by nature.
        let a = Mat4::from_quat(Quat::from_axis_angle(a_axis, a_angle));
        let b = Mat4::from_quat(Quat::from_axis_angle(b_axis, b_angle));
        let c = Mat4::from_translation(translation * 1e-3);
        let left = (a * b) * c;
        let right = a * (b * c);
        let scale = point.length().max(1.0);
        prop_assert!(
            (left.transform_point(point) - right.transform_point(point)).length() / scale
                < 1e-3
        );
    }
}

// ---------------------------------------------------------------------
// Alpha — the render interpolation factor.
//
// These two properties moved here with the type. They used to live in
// the frame crate and be driven through a `FrameLoop`, which could only
// reach the (timestep, remainder) pairs a loop actually produces. Stated
// directly against the constructor they cover the whole domain,
// including pairs no loop can build — which is the domain the type's
// contract is written over.
// ---------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4096,
        rng_algorithm: proptest::test_runner::RngAlgorithm::ChaCha,
        ..ProptestConfig::default()
    })]

    /// The contract, over every representable pair: never below zero,
    /// never at or above one. The interesting region is one nanosecond
    /// short of a whole step, where a naive `f32` division returns
    /// exactly `1.0` — a renderer drawing a full tick ahead of the state
    /// it interpolates from.
    #[test]
    fn alpha_stays_in_the_unit_interval_for_every_timestep_and_remainder(
        step in 1u64..=u64::MAX,
        fraction in 0u64..=u64::MAX,
    ) {
        let remainder = fraction % step;
        let alpha = Alpha::new(remainder, NonZeroU64::new(step).expect("nonzero")).get();
        prop_assert!(alpha >= 0.0, "step {} rem {} gave {}", step, remainder, alpha);
        prop_assert!(alpha < 1.0, "step {} rem {} gave {}", step, remainder, alpha);
    }

    /// The clamp holds where the caller does not: a remainder at or past
    /// the step still cannot escape the range. The frame loop never
    /// produces this, and a type whose whole contract is a range must not
    /// depend on its caller to keep it.
    #[test]
    fn alpha_cannot_escape_the_range_even_on_an_out_of_contract_remainder(
        step in 1u64..=u64::MAX,
        remainder in 0u64..=u64::MAX,
    ) {
        let alpha = Alpha::new(remainder, NonZeroU64::new(step).expect("nonzero")).get();
        prop_assert!((0.0..1.0).contains(&alpha), "step {} rem {} gave {}", step, remainder, alpha);
    }

    /// Monotone in the remainder: interpolating further between two
    /// steps never moves the renderer backwards. Stated at the type
    /// rather than through a loop, so it covers pairs a loop cannot
    /// reach.
    #[test]
    fn alpha_never_decreases_as_the_remainder_grows(
        step in 2u64..=1_000_000_000,
        fraction in 0u64..=u64::MAX,
    ) {
        let step_nz = NonZeroU64::new(step).expect("nonzero");
        let low = fraction % step;
        let high = low.max(step / 2);
        prop_assert!(Alpha::new(high, step_nz) >= Alpha::new(low, step_nz));
    }

    /// A pure function of its two arguments — the property the frame
    /// digest's exclusion of alpha rests on. Same pair, same bits, every
    /// time, with no state anywhere to carry a difference.
    #[test]
    fn alpha_is_a_pure_function_of_its_two_arguments(
        step in 1u64..=u64::MAX,
        fraction in 0u64..=u64::MAX,
    ) {
        let step_nz = NonZeroU64::new(step).expect("nonzero");
        let remainder = fraction % step;
        prop_assert_eq!(
            Alpha::new(remainder, step_nz).get().to_bits(),
            Alpha::new(remainder, step_nz).get().to_bits()
        );
    }
}

// ---------------------------------------------------------------------
// The affine inverse.
//
// **Tolerance tier, and not by preference.** An inverse divides by a
// determinant and multiplies the result through, so a round trip is
// three roundings deep before it is compared. A bit-exact law here would
// be a law about this order of operations rather than about inversion.
// ---------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(0x00D1_A601),
        ..ProptestConfig::default()
    })]

    /// **An inverse returns what its matrix moved**, for every affine
    /// transform a node can carry.
    ///
    /// The named cases beside the type check a handful of shapes. This
    /// says it of translations, rotations and non-uniform scales in
    /// composition — including the ones with a scale of a hundredth on
    /// one axis and a thousand on another, which is where a wrong
    /// adjugate stops looking like the right one.
    #[test]
    fn an_affine_inverse_returns_the_point_its_matrix_moved(
        m in affine(),
        p in vec3(),
    ) {
        let inverse = m.affine_inverse().expect("an invertible scale was sampled");
        let there = m.transform_point(p);
        let back = inverse.transform_point(there);
        // Relative, because a translation of a million and a point of a
        // million put the round trip's error where an absolute epsilon
        // would call it a failure of inversion rather than of f32.
        let scale = p.length().max(there.length()).max(1.0);
        prop_assert!(
            (back - p).length() <= 1e-3 * scale,
            "round trip moved the point by {} at scale {scale}",
            (back - p).length()
        );
    }

    /// **A normal matrix keeps a normal perpendicular to its surface**,
    /// for every affine transform and every surface.
    ///
    /// This is the property the named case pins at one angle and one
    /// scale. Transforming a normal as a direction satisfies it only
    /// when the transform is a rotation, which is why a suite of rigid
    /// fixtures cannot tell the two apart.
    #[test]
    fn a_normal_matrix_keeps_normals_perpendicular(
        m in affine(),
        a in unit_vec3(),
        b in unit_vec3(),
    ) {
        // Any two directions in a surface; their cross product is its
        // normal. Skip the pair that names no surface.
        let normal = a.cross(b);
        prop_assume!(normal.length() > 1e-3);

        let moved_tangent = m.transform_vector(a);
        let moved_normal = m
            .normal_matrix()
            .expect("an invertible scale was sampled")
            .transform_vector(normal);
        prop_assume!(moved_tangent.length() > 1e-3 && moved_normal.length() > 1e-3);

        let cosine = moved_tangent.dot(moved_normal)
            / (moved_tangent.length() * moved_normal.length());
        prop_assert!(
            cosine.abs() < 1e-3,
            "the transformed normal is {cosine} off perpendicular to its transformed surface"
        );
    }

    /// **A basis with a zero axis has no inverse**, wherever the zero is
    /// and whatever else the transform does.
    #[test]
    fn a_flattened_basis_never_inverts(
        translation in vec3(),
        axis in unit_vec3(),
        angle in -3.0f32..3.0f32,
        which in 0usize..3,
        other in 1e-2f32..1e3f32,
    ) {
        let mut scale = [other, other, other];
        scale[which] = 0.0;
        let m = Mat4::from_translation(translation)
            * Mat4::from_quat(Quat::from_axis_angle(axis, angle))
            * Mat4::from_scale(Vec3::new(scale[0], scale[1], scale[2]));
        prop_assert_eq!(m.affine_inverse(), None);
        prop_assert_eq!(m.normal_matrix(), None);
    }
}

// ---------------------------------------------------------------------
// The wider surface: general inverse, decomposition, rotations, the
// projection conventions and the frustum built from them.
//
// **Tolerance tier throughout**, on a domain a scene actually uses:
// positions within a few hundred units, scales between a hundredth and a
// hundred, lenses between twenty and a hundred and twenty degrees.
// ---------------------------------------------------------------------

/// A position at the scale of a scene rather than of the float range.
fn position() -> impl Strategy<Value = Vec3> {
    (-200.0f32..200.0, -200.0f32..200.0, -200.0f32..200.0).prop_map(|(x, y, z)| Vec3::new(x, y, z))
}

/// A unit rotation, uniformly enough for these laws.
fn rotation() -> impl Strategy<Value = Quat> {
    (unit_vec3(), -3.1f32..3.1f32).prop_map(|(axis, angle)| Quat::from_axis_angle(axis, angle))
}

/// A camera: a view matrix and a perspective projection.
fn camera() -> impl Strategy<Value = (Mat4, Mat4)> {
    (
        position(),
        unit_vec3(),
        0.35f32..2.1f32,
        0.5f32..2.5f32,
        0.05f32..1.0f32,
        50.0f32..2000.0f32,
    )
        .prop_map(|(eye, direction, fov, aspect, near, far)| {
            (
                Mat4::look_to(eye, direction, Vec3::Y),
                Mat4::perspective(fov, aspect, near, far),
            )
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(0x00D1_A602),
        ..ProptestConfig::default()
    })]

    /// **The general inverse agrees with the affine one** wherever both
    /// apply, and undoes a projective matrix the affine one refuses.
    #[test]
    fn the_general_inverse_undoes_affine_and_projective_matrices(
        translation in position(),
        rotation in rotation(),
        scale in (1e-2f32..1e2f32, 1e-2f32..1e2f32, 1e-2f32..1e2f32),
        (view, projection) in camera(),
        p in position(),
        ndc in (-1.0f32..1.0, -1.0f32..1.0, 0.05f32..1.0),
    ) {
        let m = Mat4::from_trs(translation, rotation, Vec3::new(scale.0, scale.1, scale.2));
        let inverse = m.inverse().expect("a positive scale was sampled");
        let there = m.transform_point(p);
        let size = p.length().max(there.length()).max(1.0);
        prop_assert!((inverse.transform_point(there) - p).length() <= 2e-3 * size);

        let view_projection = projection * view;
        prop_assert_eq!(view_projection.affine_inverse(), None);
        let unproject = view_projection.inverse().expect("a camera is invertible");
        let ndc = Vec3::new(ndc.0, ndc.1, ndc.2);
        let back = view_projection.project_point(unproject.project_point(ndc));
        prop_assert!((back - ndc).length() < 3e-2, "{:?} came back {:?}", ndc, back);
    }

    /// **Decomposition and composition are inverses** for every
    /// translation, rotation and positive scale.
    #[test]
    fn decompose_returns_what_from_trs_was_given(
        translation in position(),
        rotation in rotation(),
        scale in (1e-2f32..1e2f32, 1e-2f32..1e2f32, 1e-2f32..1e2f32),
    ) {
        let scale = Vec3::new(scale.0, scale.1, scale.2);
        let (t, r, s) = Mat4::from_trs(translation, rotation, scale)
            .decompose()
            .expect("no axis is flat");
        prop_assert!((t - translation).length() <= 1e-4 * translation.length().max(1.0));
        prop_assert!(((s - scale) / scale).length() < 1e-3, "{:?} vs {:?}", s, scale);
        prop_assert!(r.dot(rotation).abs() > 1.0 - 1e-4, "{:?} vs {:?}", r, rotation);
    }

    /// **Every way of writing a rotation down reads back as the same
    /// rotation**: Euler angles, axis and angle, the rotation vector.
    #[test]
    fn rotations_survive_every_representation(q in rotation(), v in unit_vec3()) {
        let (yaw, pitch, roll) = q.to_euler_yxz();
        let by_euler = Quat::from_euler_yxz(yaw, pitch, roll);
        // Compared by what they do to a vector: near the poles the
        // angles are ill-conditioned but the rotation is not.
        prop_assert!((by_euler.rotate(v) - q.rotate(v)).length() < 5e-3);
        let (axis, angle) = q.to_axis_angle();
        prop_assert!((0.0..=core::f32::consts::PI + 1e-5).contains(&angle));
        prop_assert!((Quat::from_axis_angle(axis, angle).rotate(v) - q.rotate(v)).length() < 1e-4);
        prop_assert!((Quat::from_scaled_axis(q.to_scaled_axis()).rotate(v) - q.rotate(v)).length() < 1e-4);
        prop_assert!((q.inverse().rotate(q.rotate(v)) - v).length() < 1e-4);
    }

    /// **Spherical interpolation stays on the sphere and divides the
    /// angle in proportion**, whichever hemisphere the ends are named on.
    #[test]
    fn slerp_divides_the_angle_in_proportion(a in rotation(), b in rotation(), t in 0.0f32..1.0) {
        let between = a.slerp(b, t);
        prop_assert!((between.length() - 1.0).abs() < 1e-4);
        let whole = a.angle_between(b);
        prop_assert!((a.angle_between(between) - whole * t).abs() < 2e-3);
        prop_assert!((a.slerp(-b, t).angle_between(between)).abs() < 2e-3);
    }

    /// **A look rotation points local +Z where it was told to**, for
    /// every direction and every up hint, including useless ones.
    #[test]
    fn a_look_rotation_faces_forward(forward in unit_vec3(), up in vec3()) {
        let q = Quat::look_rotation(forward, up);
        prop_assert!((q.length() - 1.0).abs() < 1e-4);
        prop_assert!((q.rotate(Vec3::Z) - forward).length() < 1e-4);
        let arc = Quat::from_rotation_arc(Vec3::Z, forward);
        prop_assert!((arc.rotate(Vec3::Z) - forward).length() < 1e-4);
    }

    /// **The frustum is the set the projection keeps.** A point whose
    /// normalized coordinates are inside the clip volume is inside the
    /// frustum's six planes, one pushed out through any face is not, and
    /// what the lens sees maps to reversed depth between zero and one.
    #[test]
    fn the_frustum_agrees_with_the_projection(
        (view, projection) in camera(),
        ndc in (-0.97f32..0.97, -0.97f32..0.97, 0.03f32..0.97),
        face in 0usize..6,
    ) {
        let view_projection = projection * view;
        let unproject = view_projection.inverse().expect("a camera is invertible");
        let frustum = Frustum::from_view_projection(&view_projection);
        let inside = unproject.project_point(Vec3::new(ndc.0, ndc.1, ndc.2));
        prop_assert!(frustum.contains_point(inside));
        let depth = view_projection.project_point(inside).z;
        prop_assert!((0.0..=1.0).contains(&depth));

        let mut pushed = [ndc.0, ndc.1, ndc.2];
        match face {
            0 => pushed[0] = -1.1,
            1 => pushed[0] = 1.1,
            2 => pushed[1] = -1.1,
            3 => pushed[1] = 1.1,
            4 => pushed[2] = 1.1,
            _ => pushed[2] = -0.1,
        }
        // Past the far plane the unprojection passes through infinity
        // for a distant far plane; only finite points are meaningful.
        let outside = unproject.project_point(Vec3::new(pushed[0], pushed[1], pushed[2]));
        prop_assume!(outside.is_finite() && view_projection.transform(outside.extend(1.0)).w > 0.0);
        prop_assert!(!frustum.contains_point(outside), "face {} kept {:?}", face, outside);
    }

    /// **The closest point on a triangle is no farther than any of its
    /// corners or its centroid**, and moving along the triangle from it
    /// never gets closer.
    #[test]
    fn nothing_on_a_triangle_is_closer_than_its_closest_point(
        a in position(), b in position(), c in position(), p in position(),
        weights in (0.0f32..1.0, 0.0f32..1.0),
    ) {
        let closest = closest_point_on_triangle(p, a, b, c);
        let best = closest.distance(p);
        let slack = 1e-3 * best.max(1.0);
        for corner in [a, b, c, (a + b + c) / 3.0] {
            prop_assert!(best <= corner.distance(p) + slack);
        }
        // An arbitrary point of the triangle, by folding two weights
        // into the unit simplex.
        let (u, v) = if weights.0 + weights.1 > 1.0 {
            (1.0 - weights.0, 1.0 - weights.1)
        } else {
            weights
        };
        let on_triangle = a + (b - a) * u + (c - a) * v;
        prop_assert!(best <= on_triangle.distance(p) + slack);
    }
}
