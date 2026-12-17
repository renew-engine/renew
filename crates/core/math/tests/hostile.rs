//! Hostile numbers, one test per public module: NaN, infinities, zero,
//! negative and reversed ranges. Every call must return — no panic, no
//! hang — with the answer its documentation promises for such input.
//!
//! Items whose bad input is a documented contract violation checked by a
//! debug assertion (`Aabb3::new` with reversed corners,
//! `Aabb3::from_points` with non-finite points, `Quat::normalize` and
//! `Quat::from_axis_angle` off their preconditions, out-of-range matrix
//! and vector indices) are exercised only in release builds, where they
//! must still return.

use renew_math::{
    Aabb3, Affine2, Alpha, Capsule, Color, Frustum, IVec2, JitterRng, Mat3, Mat4, Obb, Plane, Quat,
    Ray, Rect, Sphere, SphericalHarmonics9, Transform, TriangleRay, UVec2, Vec2, Vec3, Vec4,
};

const NAN: f32 = f32::NAN;
const INF: f32 = f32::INFINITY;

/// The values each scalar argument is tried with.
const HOSTILE: [f32; 8] = [NAN, INF, -INF, 0.0, -0.0, -1.0, f32::MAX, f32::MIN_POSITIVE];

fn hostile_vec3() -> impl Iterator<Item = Vec3> {
    HOSTILE
        .into_iter()
        .map(Vec3::splat)
        .chain([Vec3::new(NAN, 1.0, 0.0), Vec3::new(INF, -INF, 0.0)])
}

#[test]
fn scalars() {
    for a in HOSTILE {
        for b in HOSTILE {
            let _ = renew_math::lerp(a, b, a);
            let _ = renew_math::inverse_lerp(a, b, 1.0);
            let _ = renew_math::remap_clamped(1.0, a, b, 0.0, 1.0);
            let _ = renew_math::smoothstep(a, b, 0.5);
            let _ = renew_math::smootherstep(a, b, 0.5);
            assert!(
                !renew_math::move_towards(0.0, 1.0, a).is_nan(),
                "move_towards by {a}"
            );
            let _ = renew_math::move_towards_angle(0.0, 1.0, a);
            let _ = renew_math::damp(0.0, 1.0, a, b);
            let _ = renew_math::smooth_damp(0.0, 1.0, 0.0, a, b, 0.1);
            let _ = renew_math::spring(0.0, 0.0, 1.0, a, b, 0.1);
            let _ = renew_math::wrap_angle(a);
            let _ = renew_math::delta_angle(a, b);
            let _ = renew_math::lerp_angle(a, b, 0.5);
            let r = renew_math::repeat(a, b);
            assert!(r.is_finite() && r >= 0.0, "repeat({a}, {b}) = {r}");
            let p = renew_math::ping_pong(a, b);
            assert!(p.is_finite() && p >= 0.0, "ping_pong({a}, {b}) = {p}");
            let c = renew_math::clamp_total(1.0, a, b);
            assert!(!c.is_nan(), "clamp_total(1, {a}, {b})");
            assert!((0.0..=1.0).contains(&renew_math::clamp01(a)));
            let _ = renew_math::srgb_to_linear(a);
            let _ = renew_math::linear_to_srgb(a);
        }
    }
}

#[test]
fn vectors() {
    for v in hostile_vec3() {
        let unit = v.normalize();
        assert!(
            unit == Vec3::ZERO || (unit.length() - 1.0).abs() < 1e-5,
            "{v:?}"
        );
        assert!(v.normalize_or(Vec3::Y).is_finite(), "{v:?}");
        let _ = v.try_normalize();
        let _ = v.fract();
        for s in HOSTILE {
            let _ = v.clamp_length_max(s);
            let _ = v.move_towards(Vec3::ONE, s);
            let _ = v.damp(Vec3::ONE, s, 0.1);
            let _ = v.smooth_damp(Vec3::ONE, Vec3::ZERO, s, s, 0.1);
            let _ = v.slerp(Vec3::X, s);
            let _ = v.rotate_towards(Vec3::X, s, s);
            let _ = v.refract(Vec3::Y, s);
        }
        let _ = v.angle_between(Vec3::X);
        let _ = v.signed_angle(Vec3::X, Vec3::Y);
        let _ = v.any_orthonormal_pair();
        let _ = v.project_onto(Vec3::ZERO);
        let _ = v.reject_from(Vec3::ZERO);
    }
    for s in HOSTILE {
        let f = Vec2::splat(s).fract();
        assert!(nan_or_unit(f), "{f:?}");
        let _ = Vec2::from_angle(s).angle();
        let _ = Vec4::splat(s).project();
    }
}

/// Every component NaN (a NaN in, propagated) or in `[0, 1)`.
fn nan_or_unit(v: Vec2) -> bool {
    [v.x, v.y]
        .iter()
        .all(|c| c.is_nan() || (0.0..1.0).contains(c))
}

#[test]
fn integer_vectors() {
    for s in HOSTILE {
        let _ = IVec2::floor(Vec2::splat(s));
        let _ = IVec2::round(Vec2::splat(s));
    }
    assert_eq!(IVec2::new(1, 2).checked_div(0), None);
    assert_eq!(IVec2::new(i32::MIN, 0).checked_div_euclid(-1), None);
    assert_eq!(IVec2::new(1, 2).checked_rem_euclid(0), None);
    assert_eq!(UVec2::new(1, 2).checked_div(0), None);
    assert_eq!(UVec2::new(8, 8).mip_size(u32::MAX), UVec2::ONE);
    assert_eq!(UVec2::ZERO.mip_count(), 1);
    let _ = IVec2::new(i32::MIN, i32::MAX).manhattan_distance(IVec2::new(i32::MAX, i32::MIN));
    let _ = UVec2::new(u32::MAX, 0).aspect();
}

#[test]
fn quaternions() {
    for v in hostile_vec3() {
        for s in HOSTILE {
            let _ = Quat::from_rotation_arc(v, Vec3::X);
            let q = Quat::look_rotation(v, Vec3::Y);
            assert!(q.is_normalized(), "look_rotation({v:?}) = {q:?}");
            let _ = Quat::from_scaled_axis(v);
            let _ = Quat::from_euler_yxz(s, s, s).to_euler_yxz();
            let _ = Quat::IDENTITY.slerp(Quat::from_rotation_y(1.0), s);
            let _ = Quat::IDENTITY.rotate_towards(Quat::from_rotation_y(1.0), s);
            let _ = Quat::IDENTITY.damp(Quat::from_rotation_y(1.0), s, 0.1);
            let _ = Quat::new(s, s, s, s).normalize_or_identity();
            let _ = Quat::new(s, s, s, s).try_normalize();
            let _ = Quat::new(s, 0.0, 0.0, 1.0).swing_twist(v);
            let inverse = Quat::new(s, s, 0.0, s).inverse();
            assert!(
                inverse.to_array().iter().all(|c| c.is_finite()),
                "{s}: {inverse:?}"
            );
            let arc = Quat::from_rotation_arc(v * s, Vec3::Y);
            assert!(arc.is_normalized(), "{v:?} * {s}: {arc:?}");
        }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = Quat::new(NAN, 0.0, 0.0, 0.0).normalize();
        let _ = Quat::from_axis_angle(Vec3::ZERO, 1.0);
    }
}

#[test]
fn matrices() {
    for s in HOSTILE {
        let m = Mat4::from_trs(Vec3::splat(s), Quat::from_rotation_y(s), Vec3::splat(s));
        for inverse in [m.inverse(), m.affine_inverse()].into_iter().flatten() {
            assert!(inverse.cols.iter().all(|c| c.is_finite()), "{s}");
        }
        if let Some(inverse) = Mat3::from_mat4(&m).inverse() {
            assert!(inverse.cols.iter().all(|c| c.is_finite()), "{s}");
        }
        let _ = m.decompose();
        let _ = Transform::from_mat4(&m);
        let _ = m.normal_matrix();
        let _ = Mat4::perspective(s, s, s, s);
        let _ = Mat4::perspective_infinite(s, s, s);
        let _ = Mat4::orthographic(s, -s, s, -s, s, s);
        let _ = Mat4::look_at(Vec3::splat(s), Vec3::ZERO, Vec3::Y);
        let _ = Mat4::screen_space(s, s);
        let _ = m.project_to_viewport(Vec3::ONE, Rect::from_xywh(0.0, 0.0, s, s));
        let _ = m.jittered(Vec2::splat(s));
        let _ = renew_math::perspective_depth(s, s, s);
        let _ = renew_math::perspective_distance(s, s, s);
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = Mat4::IDENTITY.col(9);
        let _ = Mat4::IDENTITY.row(9);
        let _ = Mat3::IDENTITY.col(9);
        let _ = Vec3::ONE[7];
    }
}

#[test]
fn transforms_and_affine2() {
    for s in HOSTILE {
        let t = Transform::from_trs(Vec3::splat(s), Quat::IDENTITY, Vec3::splat(s));
        let _ = t.inverse();
        let _ = t.inverse_transform_point(Vec3::ONE);
        let _ = t.lerp(Transform::IDENTITY, s);
        let _ = Transform::looking_at(Vec3::splat(s), Vec3::ZERO, Vec3::Y);
        let a = Affine2::from_scale_rotation_translation(Vec2::splat(s), s, Vec2::splat(s));
        if let Some(inverse) = a.inverse() {
            let _ = inverse.transform_point(Vec2::ONE);
            assert!(
                inverse.to_cols_array().iter().all(|e| e.is_finite()),
                "{s}: {inverse:?}"
            );
        }
        let _ = Affine2::from_rect_to_rect(Rect::ZERO, Rect::from_xywh(s, s, s, s));
        let _ = a.scale_factors();
        let _ = a.rotation();
        let _ = a.transform_rect(Rect::UNIT);
    }
}

#[test]
fn shapes() {
    let infinite = Aabb3 {
        min: Vec3::splat(-INF),
        max: Vec3::splat(INF),
    };
    let nan = Aabb3 {
        min: Vec3::splat(NAN),
        max: Vec3::splat(NAN),
    };
    let transformed = infinite.transformed(&Mat4::from_rotation_y(0.5));
    assert!(
        !transformed.min.x.is_nan() && !transformed.max.z.is_nan(),
        "{transformed:?}"
    );
    for v in hostile_vec3() {
        for b in [infinite, nan, Aabb3::from_center_half_extents(v, v)] {
            let _ = b.transformed(&Mat4::from_rotation_y(0.5));
            let _ = b.intersects_triangle(v, Vec3::X, Vec3::Y);
            let _ = b.closest_point(v);
            let _ = b.bounding_sphere();
            let _ = b.expanded(v.x);
        }
        for s in HOSTILE {
            let sphere = Sphere::new(v, s);
            let _ = sphere.union(Sphere::new(Vec3::ONE, s));
            let _ = sphere.transformed(&Mat4::from_scale(v));
            let _ = sphere.closest_point(Vec3::ONE);
            let capsule = Capsule::new(v, Vec3::ONE, s);
            let _ = capsule.closest_point(Vec3::ZERO);
            let _ = capsule.intersects_capsule(Capsule::new(Vec3::ZERO, v, s));
            let _ = capsule.intersects_aabb(infinite);
            let obb = Obb::new(v, Vec3::splat(s), Quat::IDENTITY);
            let _ = obb.intersects_obb(Obb::from_aabb(nan));
            let _ = obb.distance_squared_to_segment(v, Vec3::ONE);
            let _ = obb.closest_point(Vec3::ONE);
            let plane = Plane::new(v, s);
            let _ = plane.normalized();
            let _ = plane.transformed(&Mat4::from_scale(v));
            if let Some((t, point)) = plane.intersect_segment(v, Vec3::ONE) {
                assert!(
                    (0.0..=1.0).contains(&t) && point.is_finite(),
                    "{t} {point:?}"
                );
            }
            if let Some(point) = Plane::intersect_three(plane, Plane::XZ, Plane::new(Vec3::Z, 1.0))
            {
                assert!(point.is_finite());
            }
        }
        let around = Sphere::from_points(&[v, Vec3::ONE, -v]);
        assert_eq!(around.is_some(), v.is_finite(), "{v:?}: {around:?}");
        let _ = Plane::try_from_points(v, Vec3::X, Vec3::Y);
    }
    // Answers decided for hostile input rather than left to fall out.
    assert_eq!(Sphere::from_points(&[Vec3::ZERO, Vec3::splat(NAN)]), None);
    let unit = Aabb3::new(-Vec3::ONE, Vec3::ONE);
    assert_eq!(unit.expanded(NAN), unit);
    assert_eq!(
        Plane::XZ.intersect_segment(Vec3::new(0.0, NAN, 0.0), Vec3::new(0.0, -1.0, 0.0)),
        None
    );
    #[cfg(not(debug_assertions))]
    {
        let _ = Aabb3::new(Vec3::ONE, -Vec3::ONE);
        let _ = Aabb3::from_points(&[Vec3::splat(NAN)]);
    }
}

#[test]
fn rays() {
    let shapes_hit_nothing = |ray: Ray| {
        assert_eq!(ray.intersect_sphere(Sphere::new(Vec3::ZERO, 1.0)), None);
        assert_eq!(
            ray.intersect_aabb(Aabb3::from_center_half_extents(Vec3::ZERO, Vec3::ONE)),
            None
        );
        assert_eq!(
            ray.intersect_capsule(Capsule::new(Vec3::ZERO, Vec3::Y, 1.0)),
            None
        );
        assert_eq!(
            ray.intersect_obb(Obb::new(Vec3::ZERO, Vec3::ONE, Quat::IDENTITY)),
            None
        );
        assert_eq!(ray.intersect_plane(Plane::XZ), None);
        assert_eq!(ray.intersect_triangle(Vec3::X, Vec3::Y, Vec3::Z), None);
        let prepared = TriangleRay::new(ray);
        assert_eq!(prepared.intersect(Vec3::X, Vec3::Y, Vec3::Z), None);
    };
    for bad in [NAN, INF, -INF] {
        shapes_hit_nothing(Ray {
            origin: Vec3::new(bad, 3.0, 0.0),
            direction: Vec3::Y,
        });
        shapes_hit_nothing(Ray {
            origin: Vec3::new(0.0, 5.0, 0.0),
            direction: Vec3::new(bad, -1.0, 0.0),
        });
    }
    for s in HOSTILE {
        let m = Mat4::from_scale(Vec3::splat(s));
        let _ = Ray::from_ndc(&m, s, s);
        let _ = Ray::from_camera_ndc(&m, &m, s, s);
        let _ = Ray::from_viewport(&m, Vec2::splat(s), Rect::from_xywh(0.0, 0.0, s, s));
        let _ = Ray::from_camera_viewport(&m, &m, Vec2::ONE, Rect::from_xywh(0.0, 0.0, s, s));
        let _ = Ray::new(Vec3::ZERO, Vec3::X).transformed(&m);
        // Hostile triangles: a miss or a finite distance ahead.
        let ray = TriangleRay::new(Ray::new(Vec3::new(0.1, 0.1, -1.0), Vec3::Z));
        for v in hostile_vec3() {
            let hits = [
                ray.intersect_barycentric(v, Vec3::X, Vec3::Y),
                ray.intersect_barycentric(Vec3::ZERO, v * s, Vec3::Y),
            ];
            for (t, u, w) in hits.into_iter().flatten() {
                assert!(t >= 0.0 && t.is_finite() && u.is_finite() && w.is_finite());
            }
        }
    }
}

#[test]
fn frustums() {
    for s in HOSTILE {
        let m = Mat4::perspective(s, s, s, s);
        let frustum = Frustum::from_view_projection(&m);
        let _ = frustum.intersects_aabb(Aabb3 {
            min: Vec3::splat(-INF),
            max: Vec3::splat(INF),
        });
        let _ = frustum.intersects_sphere(Sphere::new(Vec3::splat(s), s));
        let _ = frustum.intersects_obb(Obb::new(Vec3::ZERO, Vec3::splat(s), Quat::IDENTITY));
        let _ = Frustum::corners(&m);
        let _ = Frustum::corners_between(&m, s, s);
        let _ = Frustum::split_corners(&m, s, s);
        let _ = Frustum::camera_split_corners(&m, &m, s, s);
        let _ = frustum.sub_frustum(s, s, s);
    }
}

#[test]
fn rectangles() {
    for s in HOSTILE {
        let r = Rect::from_xywh(s, s, s, s);
        let _ = r.pixel_bounds();
        let _ = r.normalize_point(Vec2::ONE);
        let _ = r.split_left(s);
        let _ = r.split_top(s);
        let _ = r.inset(s);
        let _ = r.clamp_point(Vec2::splat(s));
        let fitted = Rect::from_xywh(0.0, 0.0, 16.0, 9.0).fit_aspect(s);
        assert!(
            fitted.size().is_finite() && fitted.width() >= 0.0,
            "{s}: {fitted:?}"
        );
        let _ = Rect::from_points(&[Vec2::splat(s), Vec2::ONE]);
    }
}

#[test]
fn colours() {
    for s in HOSTILE {
        let c = Color::rgba(s, s, s, s);
        let _ = c.to_srgba8();
        let _ = c.to_linear_rgba8();
        let _ = c.to_hex_rgba();
        let _ = c.to_hsv();
        let _ = c.to_oklab();
        let _ = c.unpremultiplied();
        let _ = c.mix_oklab(Color::WHITE, s);
        let _ = Color::from_hsva(s, s, s, s);
        let _ = Color::from_oklab([s, s, s]);
    }
    for text in ["", "#", "#12", "#12345", "#ggg", "#\u{0}00", "#１２３"] {
        assert_eq!(Color::parse_hex(text), None, "{text:?}");
    }
}

#[test]
fn packing() {
    for s in HOSTILE {
        let _ = renew_math::f32_to_f16(s);
        let _ = renew_math::pack_unorm8(s);
        let _ = renew_math::pack_snorm8(s);
        let _ = renew_math::pack_unorm16(s);
        let _ = renew_math::pack_snorm16(s);
        let _ = renew_math::pack_rgb10a2([s; 4]);
        let _ = renew_math::pack_rgb10a2_snorm([s; 4]);
        let _ = renew_math::octahedral_encode(Vec3::splat(s));
        let _ = renew_math::octahedral_decode(Vec2::splat(s));
        let _ = renew_math::pack_octahedral_snorm16(Vec3::splat(s));
    }
    for half in [0x7C00_u16, 0xFC00, 0x7E00, 0x7C01, 0x0001] {
        let _ = renew_math::f16_to_f32(half);
    }
}

#[test]
fn closest_points_and_polygons() {
    for v in hostile_vec3() {
        let _ = renew_math::closest_point_on_segment(v, Vec3::ZERO, Vec3::ZERO);
        let _ = renew_math::closest_points_on_segments(v, v, Vec3::ZERO, Vec3::ZERO);
        let _ = renew_math::closest_point_on_triangle(v, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
        let _ = renew_math::barycentric(v, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
        let _ = renew_math::triangle_normal(v, Vec3::X, Vec3::Y);
        let p = v.truncate();
        let _ = renew_math::barycentric_2d(p, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
        let _ = renew_math::point_in_triangle_2d(p, Vec2::ZERO, Vec2::X, Vec2::Y);
        let _ = renew_math::segment_intersection_2d(p, Vec2::ONE, Vec2::ZERO, p);
        let _ = renew_math::line_intersection_2d(p, Vec2::ZERO, Vec2::ZERO, p);
        let _ = renew_math::polygon_centroid(&[p, Vec2::ONE, p]);
        let _ = renew_math::point_in_polygon(p, &[Vec2::ZERO, Vec2::X, Vec2::Y]);
    }
    assert_eq!(renew_math::polygon_centroid(&[]), Vec2::ZERO);
    assert_eq!(renew_math::polygon_signed_area(&[]), 0.0);
    assert!(!renew_math::point_in_polygon(Vec2::ZERO, &[]));
}

#[test]
fn lighting_and_jitter() {
    for v in hostile_vec3() {
        let mut sh = SphericalHarmonics9::from_ambient(v);
        sh.add_sample(v, v, v.x);
        sh.add_directional_light(v, v);
        let _ = sh.evaluate(v);
        let _ = sh.irradiance(v);
        let _ = sh.cosine_convolved();
        let _ = sh.lerp(&SphericalHarmonics9::ZERO, v.x);
    }
    let mut rng = JitterRng::new(1);
    for s in HOSTILE {
        let _ = rng.range(s, -s);
        let _ = rng.chance(s);
        let _ = rng.in_cone(Vec3::splat(s), s);
        let _ = rng.gaussian();
    }
    assert_eq!(rng.index(0), 0);
    for base in [0, 1, 2, u32::MAX] {
        let h = renew_math::halton(u32::MAX, base);
        assert!((0.0..1.0).contains(&h), "{base}: {h}");
    }
}

#[test]
fn pointer_and_alpha() {
    for x in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e300,
        -1e300,
        -0.5,
    ] {
        let _ = renew_math::quantize_pointer(x);
    }
    let step = core::num::NonZeroU64::MIN;
    for remainder in [0, 1, u64::MAX] {
        let _ = Alpha::new(remainder, step).get();
    }
}
