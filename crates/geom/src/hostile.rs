//! Regression tests for hostile numbers and unbounded work: every public
//! entry point must answer, in bounded time and memory, for any argument
//! values — and the particular inputs that once did not.

use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::{MeshData, Submesh};

use crate::bvh::Bvh;
use crate::path::{Path, PathBuilder};
use crate::sweep::{Profile, SweepOptions};
use crate::terrain::Heightfield;
use crate::util::{SplitMix, TAU, corners, triangle_cross, v3};
use crate::{ops, primitives, sweep};

/// Numbers no caller should pass and some caller will.
const HOSTILE: [f32; 9] = [
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    0.0,
    -0.0,
    -1.0,
    1.0e30,
    -1.0e30,
    1.0e-40,
];

fn circuit() -> Path {
    PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .step(0.8)
        .turn(24.548, TAU)
        .build_closed()
}

#[test]
fn closest_point_near_is_total_at_the_window_edge() {
    let path = circuit();
    let length = path.length();
    let p = Vec3::new(1.0, 0.5, 2.0);
    // Every `f32` either side of the window distance: `around - window`
    // goes through the smallest negatives, which wrap to the full length.
    let mut around = 5.0_f32;
    for _ in 0..42 {
        around = f32::from_bits(around.to_bits() - 1);
    }
    for _ in 0..84 {
        let hit = path.closest_point_near(p, around, 5.0);
        assert!(hit.distance_along >= 0.0 && hit.distance_along <= length);
        around = f32::from_bits(around.to_bits() + 1);
    }
    for (around, window) in [
        (-1.0e-9, 0.0),
        (length, 0.0),
        (length, 1.0e-7),
        (f32::NAN, 1.0),
        (1.0, f32::NAN),
        (f32::INFINITY, 1.0),
        (f32::NEG_INFINITY, f32::INFINITY),
        (3.0, -1.0),
    ] {
        let hit = path.closest_point_near(p, around, window);
        assert!(hit.distance.is_finite(), "{around} {window}");
    }
    let open = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .turn(10.0, 2.0)
        .build();
    for (around, window) in [(open.length(), 0.0), (open.length(), 1.0e-7), (0.0, 0.0)] {
        assert!(
            open.closest_point_near(p, around, window)
                .distance
                .is_finite()
        );
    }
    // A path made from a point too far away to measure to.
    for far in [1.0e30, f32::INFINITY] {
        let odd = Path::from_points(
            &[Vec3::ZERO, Vec3::new(far, 0.0, 0.0), Vec3::X],
            Vec3::Y,
            false,
        );
        assert!(odd.length().is_finite());
        assert!(
            odd.closest_point_near(p, f32::INFINITY, 1.0)
                .distance
                .is_finite()
        );
    }
}

#[test]
fn a_path_never_holds_a_point_that_is_not_finite() {
    let bad = [
        Vec3::ZERO,
        Vec3::new(f32::NAN, 0.0, 0.0),
        Vec3::X,
        Vec3::new(0.0, f32::INFINITY, 0.0),
        Vec3::new(2.0, 0.0, 0.0),
    ];
    let mut rope = Path::from_points(&[Vec3::ZERO, Vec3::Z], Vec3::Y, false);
    rope.set_points(&bad, Vec3::Y);
    let built = Path::from_points(&bad, Vec3::new(f32::NAN, 0.0, 0.0), false);
    let closed = Path::from_points(&bad, Vec3::Y, true);
    let authored = Path::from_frames(
        &[
            crate::path::Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y),
            crate::path::Frame::new(Vec3::splat(f32::NAN), Vec3::splat(f32::NAN), Vec3::ZERO),
            crate::path::Frame::new(Vec3::Z, Vec3::ZERO, Vec3::ZERO),
        ],
        false,
    );
    for path in [&rope, &built, &closed, &authored] {
        assert!(path.length().is_finite());
        assert!(path.point_count() >= 2);
        for frame in path.frames() {
            assert!(frame.position.length().is_finite());
            assert!((frame.tangent.length() - 1.0).abs() < 1e-3);
            assert!((frame.normal.length() - 1.0).abs() < 1e-3);
        }
        for d in HOSTILE {
            assert!(path.sample(d).position.length().is_finite());
            assert!(path.sample_normalized(d).position.length().is_finite());
            assert!(path.curvature(d).is_finite());
            let (a, b) = path.split(d);
            assert!(a.length().is_finite() && b.length().is_finite());
            assert!(path.slice(d, 1.0).length().is_finite());
            assert!(path.slice(1.0, d).length().is_finite());
            assert!(path.offset(d, d).length().is_finite());
            assert!(
                path.with_roll_about(&[(d, d), (1.0, d)], d)
                    .length()
                    .is_finite()
            );
            assert!(path.resample(d).point_count() <= crate::MAX_SAMPLES + 1);
            let hit = path.closest_point(Vec3::new(d, 1.0, d));
            assert!(hit.distance_along.is_finite());
            let ranged = SweepOptions {
                range: Some((d, 0.5)),
                spacing: d,
                scale: vec![(d, Vec2::new(d, 1.0))],
                twist: vec![(0.5, d)],
                uv_per_metre: d,
                ..SweepOptions::default()
            };
            assert_eq!(
                sweep::sweep(&Profile::circle(0.1, 6), path, &ranged).validate(),
                Ok(())
            );
            assert_eq!(
                sweep::sweep_dashed(&Profile::ribbon(0.1), path, &ranged, d, 0.5).validate(),
                Ok(())
            );
            assert_eq!(
                sweep::bend(&primitives::cuboid(Vec3::new(0.1, 0.1, 1.0)), path, d).validate(),
                Ok(())
            );
            assert_eq!(
                sweep::bend_repeated(&primitives::cuboid(Vec3::new(0.1, 0.1, 1.0)), path, d, 1.0)
                    .validate(),
                Ok(())
            );
        }
        assert!(path.bounds().is_some());
        assert!(path.reversed().length().is_finite());
        assert!(path.join(path).length().is_finite());
        assert!(path.append(path).length().is_finite());
    }
    // Nothing usable at all leaves an empty path that still answers.
    let empty = Path::from_points(&[Vec3::splat(f32::NAN)], Vec3::Y, true);
    assert_eq!(empty.point_count(), 0);
    assert!(empty.bounds().is_none());
    assert!(empty.sample(1.0).position.length().is_finite());
    assert_eq!(
        empty
            .closest_point_near(Vec3::ZERO, 1.0, 1.0)
            .distance_along,
        0.0
    );
    assert!(empty.sample_even(u32::MAX).len() <= crate::MAX_SAMPLES);
}

#[test]
fn path_builders_answer_for_any_numbers() {
    for x in HOSTILE {
        let path = PathBuilder::new(
            Vec3::splat(x),
            Vec3::new(x, 0.0, 1.0),
            Vec3::new(0.0, x, 0.0),
        )
        .step(x)
        .angle_step(x)
        .bank_pivot(x)
        .bank(x)
        .straight(x)
        .turn(x, 1.0)
        .turn(5.0, x)
        .pitch(x, x)
        .crest(x, 2.0)
        .crest(10.0, x)
        .dip(x, x)
        .rise(x, x)
        .bumps(x, x, u32::MAX)
        .s_bend(x, x)
        .vertical_loop(x, x)
        .helix(x, x, x)
        .twist(x, x)
        .corkscrew(x, x, x)
        .custom(u32::MAX, |s| {
            (Vec3::new(x * s, s, s), Vec3::new(0.0, x, 0.0))
        })
        .straight(1.0)
        .build_closed();
        assert!(path.length().is_finite(), "{x}");
        assert!(path.point_count() <= 24 * (crate::MAX_SAMPLES + 2), "{x}");
        for frame in path.frames() {
            assert!(frame.position.length().is_finite(), "{x}");
        }
    }
}

#[test]
fn bumps_and_steep_shapes_are_sampled_within_the_angle_step() {
    let turn = |a: &crate::path::Frame, b: &crate::path::Frame| {
        a.tangent.dot(b.tangent).clamp(-1.0, 1.0).acos()
    };
    let worst = |path: &Path| {
        path.frames()
            .windows(2)
            .map(|pair| turn(&pair[0], &pair[1]))
            .fold(0.0, f32::max)
    };
    let start = || PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y);
    // A rumble strip: forty bumps, each of them really there.
    let strip = start().bumps(20.0, 0.05, 40).build();
    let peaks = strip
        .frames()
        .windows(3)
        .filter(|w| {
            w[1].position.y > w[0].position.y
                && w[1].position.y >= w[2].position.y
                && w[1].position.y > 0.04
        })
        .count();
    assert_eq!(peaks, 40);
    for path in [
        strip,
        start().bumps(10.0, 0.4, 4).build(),
        start().bumps(10.0, 0.4, 16).build(),
        start().crest(4.0, 3.0).build(),
        start().helix(2.0, 0.25, 6.0).build(),
        start().corkscrew(6.0, 3.0, 2.0).build(),
        start()
            .dip(3.0, 5.0)
            .rise(2.0, 4.0)
            .s_bend(2.0, 6.0)
            .vertical_loop(1.0, 4.0)
            .build(),
    ] {
        // The documented default, with a little room for the frames'
        // own rounding.
        assert!(
            worst(&path) <= 0.1 * 1.05,
            "heading changes by {} between samples",
            worst(&path)
        );
    }
}

#[test]
fn ray_casts_on_terrain_return_for_rays_and_fields_that_are_not_finite() {
    let flat = Heightfield::new(8, 8, 1.0, vec![0.0; 64]).unwrap();
    for (origin, direction) in [
        (Vec3::new(f32::NAN, 0.0, 0.0), Vec3::X),
        (Vec3::splat(f32::NAN), -Vec3::Y),
        (Vec3::new(f32::NEG_INFINITY, 0.0, 1.0), Vec3::X),
        (Vec3::new(1.0, 5.0, 1.0), Vec3::new(f32::NAN, -1.0, 0.0)),
        (Vec3::new(1.0, 5.0, 1.0), Vec3::splat(f32::INFINITY)),
        (Vec3::new(1.0e30, 5.0, 1.0), -Vec3::Y),
    ] {
        for limit in [f32::INFINITY, f32::NAN, -1.0, 100.0] {
            assert!(flat.ray_cast(origin, direction, limit).is_none());
        }
    }
    assert!(
        flat.ray_cast(Vec3::new(1.5, 5.0, 1.5), -Vec3::Y, f32::INFINITY)
            .is_some()
    );
    // Heights and spacings that are not finite are not a field.
    let wild: Vec<f32> = (0..16)
        .map(|i| {
            if i % 2 == 0 {
                f32::INFINITY
            } else {
                f32::NEG_INFINITY
            }
        })
        .collect();
    assert!(Heightfield::new(4, 4, 1.0, wild).is_none());
    assert!(Heightfield::new(4, 4, f32::INFINITY, vec![0.0; 16]).is_none());
    assert!(Heightfield::new(4, 4, f32::NAN, vec![0.0; 16]).is_none());
    assert!(Heightfield::new(4, 4, 1.0, vec![f32::NAN; 16]).is_none());
    assert!(Heightfield::from_u8(u32::MAX, u32::MAX, 1.0, &[0; 4], 0.0, 1.0).is_none());
    for x in HOSTILE {
        // A generator that returns nonsense still makes a usable field.
        let field = Heightfield::from_fn(5, 5, x, |a, b| x * a + b);
        assert!(field.cell() > 0.0 && field.cell().is_finite());
        assert!(field.height_at(x, x).is_finite());
        assert!(field.normal_at(x, -x).length().is_finite());
        assert!(field.sample_normal(i64::MAX, i64::MIN).length().is_finite());
        assert_eq!(field.to_mesh().validate(), Ok(()));
        assert_eq!(
            field
                .chunk_mesh(u32::MAX, 3, u32::MAX, u32::MAX, x)
                .validate(),
            Ok(())
        );
        assert_eq!(field.chunk_mesh(0, 0, 0, 40, x).validate(), Ok(()));
        let _ = field.ray_cast(Vec3::new(x, 2.0, 1.0), Vec3::new(0.1, -1.0, x), x);
        let bytes = Heightfield::from_u16(2, 2, 1.0, &[0, 9, 7, 65535], x, -x);
        assert!(bytes.is_none_or(|f| f.height_at(0.5, 0.5).is_finite()));
    }
    // An enormous request is brought within the documented limit (the
    // sizing rule `from_fn` uses, checked without filling the field).
    for (width, depth) in [
        (u32::MAX, 3),
        (3, u32::MAX),
        (u32::MAX, u32::MAX),
        (100_000, 100_000),
    ] {
        let (w, d, cell) = crate::terrain::field_size(width, depth, 1.0);
        assert!(w >= 2 && d >= 2 && cell.is_finite() && cell >= 1.0);
        assert!(
            u64::from(w) * u64::from(d) <= crate::terrain::MAX_FIELD_SAMPLES as u64,
            "{width} x {depth} -> {w} x {d}"
        );
    }
}

#[test]
fn heightfields_are_built_at_the_size_asked() {
    // Common heightmap sizes come back exactly as asked: not cut down to
    // one mesh's vertex budget, which only `to_mesh` is bound by.
    for n in [2049, 4097] {
        let field = Heightfield::from_fn(n, n, 0.5, |x, z| (x * 0.01).sin() + z * 0.001);
        assert_eq!((field.width(), field.depth(), field.cell()), (n, n, 0.5));
        assert_eq!(field.size(), Vec2::splat((n - 1) as f32 * 0.5));
        let corner = field.height_at(field.size().x, field.size().y);
        let far = (n - 1) as f32 * 0.5;
        assert!((corner - ((far * 0.01).sin() + far * 0.001)).abs() < 1e-4);
    }
    assert_eq!(
        crate::terrain::field_size(8193, 8193, 1.0),
        (8193, 8193, 1.0)
    );
    // Beyond the limit the field keeps its extent, coarser.
    assert_eq!(
        crate::terrain::field_size(16385, 16385, 1.0),
        (8193, 8193, 2.0)
    );
    assert_eq!(
        crate::terrain::field_size(16385, 8193, 0.25),
        (8193, 4097, 0.5)
    );
}

#[test]
fn closest_point_near_answers_inside_its_window() {
    // A single long straight is one segment: the window must still hold.
    let road = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .straight(3.0)
        .turn(5.0, 1.0)
        .straight(3.0)
        .build();
    let hit = road.closest_point_near(Vec3::new(0.0, 0.0, 3.0), -0.1, 1.15);
    assert!(hit.distance_along <= 1.15 + 1e-5, "{}", hit.distance_along);
    let mut rng = SplitMix(5);
    let length = road.length();
    for _ in 0..20_000 {
        let point = Vec3::new(
            rng.unit() * 12.0 - 6.0,
            rng.unit() * 2.0,
            rng.unit() * 12.0 - 2.0,
        );
        let around = rng.unit() * length;
        let window = rng.unit() * 2.0;
        let hit = road.closest_point_near(point, around, window);
        let (from, to) = ((around - window).max(0.0), (around + window).min(length));
        assert!(
            hit.distance_along >= from - 1e-4 && hit.distance_along <= to + 1e-4,
            "{} outside [{from}, {to}]",
            hit.distance_along
        );
        assert!((hit.position - road.sample(hit.distance_along).position).length() < 1e-3);
    }
    // A closed path's window across the seam.
    let ring = circuit();
    let hit = ring.closest_point_near(Vec3::new(0.0, 0.0, 30.0), 0.5, 1.0);
    let d = hit.distance_along;
    assert!(d <= 1.5 + 1e-4 || d >= ring.length() - 0.5 - 1e-4, "{d}");
}

#[test]
fn set_points_builds_the_frames_from_points_builds() {
    let x = Vec3::X;
    let cases: [Vec<Vec3>; 4] = [
        // A doubled first point, as a simulated rope often starts.
        vec![Vec3::ZERO, Vec3::ZERO, x, x * 2.0, x * 3.0],
        // A skipped point between two kept ones.
        vec![
            Vec3::ZERO,
            x,
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 1.0),
            Vec3::new(3.0, 0.5, 1.5),
        ],
        // Repeats everywhere, and a point too far to measure.
        vec![
            x,
            x,
            x,
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(1.0e30, 0.0, 0.0),
            Vec3::new(2.0, 1.5, 0.5),
            Vec3::new(2.0, 1.5, 0.5),
        ],
        (0..40)
            .map(|k| Vec3::new(k as f32 * 0.1, (k as f32 * 0.3).sin(), 0.0))
            .collect(),
    ];
    let mut rope = Path::from_points(&[Vec3::ZERO, Vec3::Z], Vec3::Y, false);
    for points in &cases {
        rope.set_points(points, Vec3::Y);
        let built = Path::from_points(points, Vec3::Y, false);
        assert_eq!(rope.point_count(), built.point_count());
        assert_eq!(rope.distances(), built.distances());
        for (a, b) in rope.frames().iter().zip(built.frames()) {
            assert_eq!(a.position, b.position);
            assert!((a.tangent - b.tangent).length() < 1e-5, "{a:?} vs {b:?}");
            assert!((a.normal - b.normal).length() < 1e-5, "{a:?} vs {b:?}");
        }
    }
}

#[test]
fn poisson_never_returns_more_than_the_limit() {
    // 1440 m square at one metre: about 1.28 million points would fit,
    // more than one call may return.
    let big = crate::scatter::poisson_disc(Vec2::ZERO, Vec2::splat(1440.0), 1.0, 7);
    assert!(matches!(big, Err(crate::GeomError::TooLarge { .. })));
}

#[test]
fn primitives_accept_any_sizes() {
    let closed = |name: &str, mesh: &MeshData| {
        assert_eq!(mesh.validate(), Ok(()), "{name}");
        if mesh.is_empty() {
            return;
        }
        assert!(
            mesh.positions
                .iter()
                .all(|p| p.iter().all(|c| c.is_finite())),
            "{name}"
        );
    };
    for x in HOSTILE {
        let v = Vec3::new(x, 1.0, 2.0);
        let w = Vec3::new(1.0, x, x);
        closed("cuboid", &primitives::cuboid(v));
        closed("cuboid", &primitives::cuboid(w));
        closed(
            "cuboid_subdivided",
            &primitives::cuboid_subdivided(v, [2, 0, 3]),
        );
        closed("rounded_box", &primitives::rounded_box(v, 0.2, 2));
        closed(
            "rounded_box",
            &primitives::rounded_box(Vec3::new(1.0, 1.0, 1.0), x, 2),
        );
        closed("quad", &primitives::quad(Vec2::new(x, 1.0)));
        closed("plane", &primitives::plane(Vec2::new(1.0, x)));
        closed("grid", &primitives::grid(Vec2::new(x, x), 2, 2));
        closed("uv_sphere", &primitives::uv_sphere(x, 6, 3));
        closed("icosphere", &primitives::icosphere(x, 1));
        closed("hemisphere", &primitives::hemisphere(x, 6, 2, true));
        closed("cylinder", &primitives::cylinder(x, 1.0, 6, true));
        closed("cylinder", &primitives::cylinder(1.0, x, 6, true));
        closed("cone", &primitives::cone(x, x, 6, true));
        closed("frustum", &primitives::frustum(x, 1.0, 1.0, 6, 2, true));
        closed("frustum", &primitives::frustum(1.0, x, x, 6, 2, true));
        closed("capsule", &primitives::capsule(x, 1.0, 6, 2));
        closed("capsule", &primitives::capsule(1.0, x, 6, 2));
        closed("torus", &primitives::torus(x, 0.2, 6, 4));
        closed("torus", &primitives::torus(1.0, x, 6, 4));
        closed("disc", &primitives::disc(x, 6));
        closed("annulus", &primitives::annulus(x, 1.0, 6));
        closed("annulus", &primitives::annulus(1.0, x, 6));
        closed("prism", &primitives::prism(5, x, 1.0));
        closed("prism", &primitives::prism(5, 1.0, x));
        closed("pyramid", &primitives::pyramid(Vec2::new(x, 1.0), x));
        closed("wedge", &primitives::wedge(v));
        closed("stairs", &primitives::stairs(w, 3));
        closed("tube", &primitives::tube(x, 0.5, 1.0, 8));
        closed("tube", &primitives::tube(1.0, x, 1.0, 8));
        closed("tube", &primitives::tube(1.0, 0.5, x, 8));
        for (a, b, c, d) in [
            (x, 0.1, 0.3, 0.2),
            (1.0, x, 0.3, 0.2),
            (1.0, 0.1, x, 0.2),
            (1.0, 0.1, 0.3, x),
        ] {
            closed("arrow", &primitives::arrow(a, b, c, d, 8));
        }
    }
}

#[test]
fn negative_sizes_mean_their_magnitude() {
    let outward = |name: &str, mesh: &MeshData| {
        assert!(ops::is_watertight(mesh), "{name} is open");
        assert!(ops::signed_volume(mesh) > 0.0, "{name} is inside out");
        for t in 0..mesh.triangle_count() {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            let n = v3(mesh.normals[mesh.indices[t * 3] as usize]);
            assert!(
                n.dot(triangle_cross(a, b, c)) > 0.0,
                "{name}: a normal opposes its face"
            );
        }
    };
    outward("cuboid", &primitives::cuboid(Vec3::new(-1.0, 1.0, 1.0)));
    outward("cylinder", &primitives::cylinder(1.0, -1.0, 12, true));
    outward("cone", &primitives::cone(-1.0, -2.0, 12, true));
    outward("prism", &primitives::prism(6, -1.0, -2.0));
    outward("pyramid", &primitives::pyramid(Vec2::new(-1.0, 2.0), -1.0));
    outward("wedge", &primitives::wedge(Vec3::new(1.0, -1.0, -2.0)));
    outward("torus", &primitives::torus(1.0, -0.25, 12, 8));
    outward("capsule", &primitives::capsule(-0.5, -1.0, 12, 4));
    outward("stairs", &primitives::stairs(Vec3::new(-1.0, -1.0, 2.0), 4));
    outward("tube", &primitives::tube(-1.0, -0.5, -1.0, 12));
    // An arrow with no head is a capped shaft.
    outward("arrow", &primitives::arrow(2.0, 0.1, 0.0, 0.3, 32));
    outward("arrow", &primitives::arrow(2.0, 0.1, 5.0, 0.3, 32));
    // A ring whose radii are given the wrong way round still faces up.
    let ring = primitives::annulus(2.0, 1.0, 12);
    assert!(!ring.is_empty());
    for t in 0..ring.triangle_count() {
        let [a, b, c] = corners(&ring.positions, &ring.indices, t);
        assert!(triangle_cross(a, b, c).y > 0.0);
    }
}

#[test]
fn orientation_does_not_depend_on_distance_from_the_origin() {
    // An L-shaped footprint a metre across, wound both ways, at places
    // kilometres out where the coordinates have a quarter of a millimetre
    // of resolution left.
    let shape = [
        (0.0, 0.0),
        (1.0, 0.0),
        (1.0, 0.4),
        (0.4, 0.4),
        (0.4, 1.0),
        (0.0, 1.0),
    ];
    let mut rng = SplitMix(99);
    for reach in [2_000.0_f32, 4_000.0, 16_000.0, 64_000.0] {
        for trial in 0..60 {
            let offset = Vec2::new(reach + rng.unit() * 37.0, -reach * 0.7 + rng.unit() * 41.0);
            let mut outline: Vec<Vec2> = shape
                .iter()
                .map(|&(x, z)| Vec2::new(x, z) + offset)
                .collect();
            if trial % 2 == 1 {
                outline.reverse();
            }
            // What the footprint really encloses once rounded to `f32`.
            let area: f64 = (0..outline.len())
                .map(|i| {
                    let (a, b) = (
                        outline[i] - outline[0],
                        outline[(i + 1) % outline.len()] - outline[0],
                    );
                    0.5 * (f64::from(a.x) * f64::from(b.y) - f64::from(b.x) * f64::from(a.y))
                })
                .sum::<f64>()
                .abs();
            let solid = sweep::extrude(&outline, &[], 2.0);
            assert!(ops::is_watertight(&solid), "at {reach}: open");
            let volume = f64::from(ops::signed_volume(&solid));
            assert!(
                (volume - 2.0 * area).abs() < 0.02 * area,
                "at {reach}: {volume} for area {area}"
            );
            let floor = sweep::polygon(&outline, &[]);
            assert!((f64::from(ops::surface_area(&floor)) - area).abs() < 0.02 * area);
            for t in 0..floor.triangle_count() {
                let [a, b, c] = corners(&floor.positions, &floor.indices, t);
                assert!(
                    triangle_cross(a, b, c).y > 0.0,
                    "at {reach}: the floor faces down"
                );
            }
            let bar = sweep::sweep(
                &Profile::polygon(&outline),
                &Path::from_points(&[Vec3::ZERO, Vec3::Z], Vec3::Y, false),
                &SweepOptions {
                    cap_start: true,
                    cap_end: true,
                    ..SweepOptions::default()
                },
            );
            assert!(
                ops::is_watertight(&bar) && ops::signed_volume(&bar) > 0.0,
                "at {reach}: bar"
            );
        }
    }
    // A cut whose plane is anchored far from the mesh still caps it.
    let mut cube = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
    ops::transform(
        &mut cube,
        &Mat4::from_translation(Vec3::new(0.0, 2800.0, 4000.0)),
    );
    let front = ops::clip(&cube, Vec3::new(0.1, 0.0, 0.0), Vec3::X, Some(1));
    assert!(ops::is_watertight(&front));
    assert!(
        (ops::signed_volume(&front) - 0.4).abs() < 0.01,
        "{}",
        ops::signed_volume(&front)
    );
    // And volume itself is measured where the mesh is.
    let mut far = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
    ops::transform(
        &mut far,
        &Mat4::from_translation(Vec3::new(10_000.0, -10_000.0, 10_000.0)),
    );
    assert!(
        (ops::signed_volume(&far) - 1.0).abs() < 0.01,
        "{}",
        ops::signed_volume(&far)
    );
}

fn doubled_area(points: &[Vec2], indices: &[u32]) -> f32 {
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            crate::triangulate::signed_area(&[
                points[t[0] as usize],
                points[t[1] as usize],
                points[t[2] as usize],
            ])
        })
        .sum()
}

#[test]
fn repeated_points_do_not_confuse_ear_clipping() {
    use crate::triangulate::{signed_area, triangulate};
    let ring = |points: &[(f32, f32)]| -> Vec<Vec2> {
        points.iter().map(|&(x, y)| Vec2::new(x, y)).collect()
    };
    // A U with every corner given twice, as an edge list produces it.
    let u_shape = ring(&[
        (0.0, 0.0),
        (6.0, 0.0),
        (6.0, 4.0),
        (4.0, 4.0),
        (4.0, 2.0),
        (2.0, 2.0),
        (2.0, 4.0),
        (0.0, 4.0),
    ]);
    let doubled: Vec<Vec2> = u_shape.iter().flat_map(|&p| [p, p]).collect();
    let t = triangulate(&doubled, &[]);
    assert!((doubled_area(&t.points, &t.indices) - 20.0).abs() < 1e-4);
    assert_eq!(t.indices.len() / 3, 6);
    let solid = sweep::extrude(&doubled, &[], 3.0);
    assert!(ops::is_watertight(&solid));
    assert!((ops::signed_volume(&solid) - 60.0).abs() < 1e-3);
    // A dented hexagon with two corners doubled.
    let dented = ring(&[
        (3.0, 3.0),
        (0.0, 4.0),
        (-3.0, 1.0),
        (-2.0, -2.0),
        (-2.0, -2.0),
        (0.0, -1.0),
        (3.0, -2.0),
        (3.0, -2.0),
    ]);
    let t = triangulate(&dented, &[]);
    assert!((doubled_area(&t.points, &t.indices) - signed_area(&dented).abs()).abs() < 1e-4);
    // Star-shaped outlines with about a third of the points repeated, one
    // to three times over, wound either way.
    let mut rng = SplitMix(4);
    for case in 0..400 {
        let count = 5 + (rng.next_u64() % 20) as usize;
        let mut outline = Vec::new();
        for k in 0..count {
            let angle = TAU * (k as f32 + 0.6 * rng.unit()) / count as f32;
            let radius = 1.0 + 4.0 * rng.unit();
            let p = Vec2::new(radius * angle.cos(), radius * angle.sin());
            let copies = if rng.unit() < 0.3 {
                2 + (rng.next_u64() % 2) as usize
            } else {
                1
            };
            outline.extend(std::iter::repeat_n(p, copies));
        }
        if case % 2 == 1 {
            outline.reverse();
        }
        let exact = signed_area(&outline).abs();
        let t = triangulate(&outline, &[]);
        let area = doubled_area(&t.points, &t.indices);
        assert!(
            (area - exact).abs() < 1e-3 * exact,
            "case {case}: {area} vs {exact}"
        );
        for tri in t.indices.as_chunks::<3>().0 {
            let corner = [
                t.points[tri[0] as usize],
                t.points[tri[1] as usize],
                t.points[tri[2] as usize],
            ];
            assert!(
                signed_area(&corner) >= 0.0,
                "case {case}: a clockwise triangle"
            );
        }
    }
}

#[test]
fn a_fine_circle_triangulates_completely() {
    use crate::triangulate::triangulate;
    // Corners at the limit of what `f32` can tell from a straight line.
    let n = 20_000;
    let outline: Vec<Vec2> = (0..n)
        .map(|i| {
            let a = TAU * i as f32 / n as f32;
            Vec2::new(a.cos(), a.sin())
        })
        .collect();
    let t = triangulate(&outline, &[]);
    assert_eq!(t.indices.len() / 3, n - 2);
    assert!((doubled_area(&t.points, &t.indices) - core::f32::consts::PI).abs() < 1e-3);
    // Ears go round the ring rather than fanning from one corner, so a
    // ring five times finer is no great matter (it once took minutes).
    let n = 100_000;
    let outline: Vec<Vec2> = (0..n)
        .map(|i| {
            let a = TAU * i as f32 / n as f32;
            Vec2::new(40.0 * a.cos(), 25.0 * a.sin())
        })
        .collect();
    assert_eq!(triangulate(&outline, &[]).indices.len() / 3, n - 2);
    // Rings that cross themselves need every relaxation of the rules,
    // and still come to an end.
    let mut rng = SplitMix(17);
    for _ in 0..200 {
        let count = 4 + (rng.next_u64() % 40) as usize;
        let ring: Vec<Vec2> = (0..count)
            .map(|_| Vec2::new(rng.unit() * 10.0, rng.unit() * 10.0))
            .collect();
        assert!(triangulate(&ring, &[]).indices.len() / 3 <= count - 2);
    }
}

#[test]
fn distant_rays_do_not_slip_between_triangles() {
    // Fine terrain, looked at from half a kilometre and from five.
    let field = Heightfield::from_fn(129, 129, 0.25, |x, z| (x * 0.9).sin() * (z * 0.7).cos());
    let mesh = field.to_mesh();
    let bvh = Bvh::from_mesh(&mesh);
    let mut rng = SplitMix(31);
    for range in [50.0_f32, 500.0, 5000.0] {
        for k in 0..20_000 {
            // Half aimed at random ground, half exactly at points on a
            // cell edge.
            let x = if k % 2 == 0 {
                1.0 + 30.0 * rng.unit()
            } else {
                0.25 * (4.0 + (120.0 * rng.unit()).floor())
            };
            let z = 1.0 + 30.0 * rng.unit();
            let target = Vec3::new(x, field.height_at(x, z), z);
            let away = Vec3::new(rng.unit() - 0.5, 0.4 + rng.unit(), rng.unit() - 0.5).normalize();
            let origin = target + away * range;
            let direction = target - origin;
            let limit = range * 1.5;
            assert!(
                bvh.ray_cast(origin, direction, limit).is_some(),
                "tree: a ray from {range} m fell through at {target:?}"
            );
            assert!(bvh.ray_any(origin, direction, limit));
            assert!(
                field.ray_cast(origin, direction, limit).is_some(),
                "field: a ray from {range} m fell through at {target:?}"
            );
        }
    }
    // Rays running all but parallel to a grid line, a rounding error to
    // one side of it: the walk must look in the column across the line.
    let wide = Heightfield::from_fn(513, 513, 0.25, |x, z| (x * 0.9).sin() * (z * 0.7).cos());
    for (origin, direction) in [
        (
            Vec3::new(35.49937, 4902.371, 1020.8431),
            Vec3::new(0.000_629_425, -4902.64, -981.8975),
        ),
        (
            Vec3::new(84.99998, 38.152_946, 133.377_53),
            Vec3::new(2.288_818_4e-5, -38.342_148, -32.091_743),
        ),
        (
            Vec3::new(36.261_276, 4327.401, 2631.927),
            Vec3::new(0.238_723_75, -4326.4165, -2506.4155),
        ),
    ] {
        assert!(
            wide.ray_cast(origin, direction, 2.0 * direction.length())
                .is_some(),
            "a ray along a grid line fell through from {origin:?}"
        );
    }
    for _ in 0..4000 {
        let x = 0.25 * (8.0 + (480.0 * rng.unit()).floor());
        let z = 2.0 + 124.0 * rng.unit();
        let target = Vec3::new(x, wide.height_at(x, z), z);
        let origin = target
            + Vec3::new(
                (rng.unit() - 0.5) * 1e-3,
                300.0 + 4000.0 * rng.unit(),
                (rng.unit() - 0.5) * 3000.0,
            );
        let direction = target - origin;
        assert!(
            wide.ray_cast(origin, direction, 2.0 * direction.length())
                .is_some(),
            "a ray along a grid line fell through at {target:?}"
        );
    }
    // A fine sphere seen from three kilometres.
    let sphere = primitives::uv_sphere(1.0, 256, 128);
    let bvh = Bvh::from_mesh(&sphere);
    for _ in 0..20_000 {
        let on = Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5).normalize();
        let origin = on * 3000.0 + Vec3::new(rng.unit(), rng.unit(), rng.unit()) * 200.0;
        let aim = on * 0.999;
        let hit = bvh.ray_cast(origin, aim - origin, 4000.0);
        assert!(
            hit.is_some_and(|h| (h.position.length() - 1.0).abs() < 0.01),
            "through the sphere toward {on:?}"
        );
    }
}

#[test]
fn tree_queries_answer_for_any_numbers() {
    let mesh = primitives::uv_sphere(1.0, 12, 6);
    let bvh = Bvh::from_mesh(&mesh);
    let mut found = Vec::new();
    for x in HOSTILE {
        for y in HOSTILE {
            let (p, d) = (Vec3::new(x, 0.5, y), Vec3::new(y, x, 1.0));
            let _ = bvh.ray_cast(p, d, x);
            let _ = bvh.ray_any(p, d, y);
            let _ = bvh.closest_point(p, y);
            let _ = bvh.contains(p);
            bvh.overlap_sphere(p, y, &mut found);
            bvh.overlap_aabb(p, d, &mut found);
            let _ = crate::bvh::closest_point_on_triangle(p, d, Vec3::X, Vec3::splat(y));
        }
    }
    // Positions that are not finite and indices that name nothing.
    let broken = Bvh::build(
        &[
            [0.0, 0.0, 0.0],
            [f32::NAN, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [f32::INFINITY, 1.0, 0.0],
        ],
        &[0, 1, 2, 0, 2, 3, 2, 4, 3, 7, 8, 9, 0, 2],
    );
    assert_eq!(broken.triangle_count(), 1);
    assert!(
        broken
            .ray_cast(Vec3::new(0.2, 0.2, 1.0), -Vec3::Z, f32::INFINITY)
            .is_some()
    );
    let ao = ops::vertex_ambient_occlusion(&mesh, &bvh, u32::MAX, f32::NAN, 1);
    assert_eq!(ao.len(), mesh.vertex_count());
    assert!(ao.iter().all(|a| (0.0..=1.0).contains(a)));
}

#[test]
fn mesh_operations_answer_for_broken_meshes_and_any_numbers() {
    let sphere = primitives::uv_sphere(1.0, 12, 6);
    // A run that is not whole triangles and reaches past the end.
    let mut ragged = sphere.clone();
    ragged.submeshes = vec![Submesh {
        first_index: 7,
        index_count: 1_000_000,
        material: 0,
    }];
    ops::optimize_vertex_cache(&mut ragged);
    assert_eq!(ragged.indices.len() % 3, 0);
    // A run at the very end of the index space.
    let mut edge = sphere.clone();
    edge.submeshes = vec![Submesh {
        first_index: u32::MAX - 2,
        index_count: 3,
        material: 2,
    }];
    let mut joined = sphere.clone();
    ops::merge(&mut joined, &edge, &Mat4::IDENTITY);
    let _ = sweep::bend_repeated(&edge, &circuit(), 0.0, 5.0);
    // Positions that are infinite or enormous, and tolerances at both ends.
    let mut wild = sphere.clone();
    wild.positions[3] = [f32::INFINITY, 0.0, 0.0];
    wild.positions[5] = [1.0e30, -1.0e30, 0.0];
    wild.positions[7] = [f32::NAN, 0.0, 0.0];
    for tolerance in [0.01, 1.0e-30, f32::NAN, f32::INFINITY, -1.0, 0.0] {
        let mut m = wild.clone();
        ops::weld(&mut m, tolerance);
        let mut m = sphere.clone();
        ops::weld(&mut m, tolerance);
        assert_eq!(m.validate(), Ok(()));
    }
    let mut far = primitives::cuboid(Vec3::new(1.0, 1.0, 1.0));
    ops::transform(
        &mut far,
        &Mat4::from_translation(Vec3::new(5000.0, 0.0, 0.0)),
    );
    assert!(crate::scatter::poisson_on_mesh(&far, 1.0e-6, 3).is_err());
    assert!(crate::scatter::poisson_on_mesh(&far, 0.05, 3).is_ok_and(|points| points.len() > 100));
    for x in HOSTILE {
        for base in [&sphere, &wild] {
            let mut m = base.clone();
            ops::compute_normals_crease(&mut m, x);
            ops::compute_smooth_normals(&mut m);
            ops::compute_flat_normals(&mut m);
            let _ = ops::compute_tangents(&mut m);
            ops::project_uv_planar(&mut m, Vec3::splat(x), Vec3::new(x, 0.0, 0.0), Vec3::ZERO);
            ops::project_uv_box(&mut m, x);
            ops::project_uv_cylindrical(&mut m, Vec3::new(x, x, x));
            ops::project_uv_spherical(&mut m);
            ops::transform(&mut m, &Mat4::from_scale(Vec3::new(x, 1.0, 1.0)));
            ops::store_outline_normals(&mut m, ops::OutlineStream::Uv1);
            let _ = ops::octahedral_decode(ops::octahedral_encode(Vec3::splat(x)));
            let _ = ops::clip(base, Vec3::splat(x), Vec3::new(1.0, x, 0.0), Some(1));
            let _ = ops::slice(base, Vec3::ZERO, Vec3::splat(x), None);
            let _ = ops::simplify(
                base,
                10,
                &ops::SimplifyOptions {
                    max_error: x,
                    lock_boundary: false,
                },
            );
            let _ = ops::lod_chain(base, &[x, 0.5]);
            let _ = ops::subdivide_loop(base);
            let _ = ops::collision_soup(base);
            let _ = (
                ops::signed_volume(base),
                ops::surface_area(base),
                ops::center_of_mass(base),
                ops::bounds(base),
            );
            let _ = crate::scatter::on_mesh(base, 5, 1);
            let _ = crate::scatter::poisson_on_mesh(base, x, 1);
            let _ = crate::hull::convex_hull_limited(
                &base.positions.iter().map(|&p| v3(p)).collect::<Vec<_>>(),
                6,
            );
        }
    }
    assert!(crate::scatter::on_mesh(&sphere, u32::MAX, 1).len() <= crate::MAX_SAMPLES);
}

#[test]
fn a_cut_along_a_face_keeps_the_face_on_the_side_of_its_solid() {
    let cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    let (front, back) = ops::slice(&cube, Vec3::new(1.0, 0.0, 0.0), Vec3::X, Some(1));
    assert!(
        front.is_empty(),
        "{} triangles of nothing",
        front.triangle_count()
    );
    assert!(ops::is_watertight(&back));
    assert!((ops::signed_volume(&back) - 8.0).abs() < 1e-4);
}

#[test]
fn simplification_keeps_faces_the_right_way_up_and_solids_solid() {
    // A height sheet: no face may end up standing on edge or folded.
    let field = Heightfield::from_fn(41, 41, 0.5, |x, z| {
        0.35 * (x * 0.9).sin() * (z * 0.8).cos() + 0.1 * (x * 2.3).cos()
    });
    let sheet = field.to_mesh();
    for lock_boundary in [false, true] {
        let low = ops::simplify(
            &sheet,
            300,
            &ops::SimplifyOptions {
                lock_boundary,
                ..ops::SimplifyOptions::default()
            },
        );
        assert!(low.triangle_count() < sheet.triangle_count() / 2);
        for t in 0..low.triangle_count() {
            let [a, b, c] = corners(&low.positions, &low.indices, t);
            let n = triangle_cross(a, b, c).normalize();
            // Slopes on this sheet stay under twenty degrees, and no
            // face may turn more than sixty from where it began.
            assert!(
                n.y > 0.15,
                "a face leans to {n:?} (lock_boundary {lock_boundary})"
            );
        }
    }
    // Asked for nothing, a closed mesh stops while it still has an inside.
    for solid in [
        primitives::icosphere(1.0, 2),
        primitives::cuboid(Vec3::new(1.0, 2.0, 3.0)),
        primitives::torus(2.0, 0.5, 12, 6),
    ] {
        let least = ops::simplify(&solid, 0, &ops::SimplifyOptions::default());
        assert!(least.triangle_count() >= 4);
        assert!(ops::is_watertight(&least));
        assert!(ops::signed_volume(&least) > 0.0);
    }
}

#[test]
fn hull_corners_are_only_the_points_that_stick_out() {
    use crate::hull::{convex_hull, convex_hull_limited};
    // A cylinder's two rings with a third ring half way up: the middle
    // points lie on the hull's edges and add nothing to it.
    let mut points = Vec::new();
    for ring in [-1.0, 0.0, 1.0] {
        for i in 0..64 {
            let a = TAU * i as f32 / 64.0;
            points.push(Vec3::new(a.cos(), ring, a.sin()));
        }
    }
    let hull = convex_hull(&points).unwrap();
    assert_eq!(hull.positions.len(), 128);
    assert!(hull.positions.iter().all(|p| p[1].abs() == 1.0));
    assert!(ops::is_watertight(&hull.to_mesh()));
    for x in HOSTILE {
        let cloud = [
            Vec3::splat(x),
            Vec3::ZERO,
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::new(x, 1.0, 0.0),
        ];
        let _ = convex_hull(&cloud);
        let _ = convex_hull_limited(&cloud, 0);
    }
}

#[test]
fn counts_are_budgeted_by_the_mesh_not_by_each_axis() {
    let most = crate::MAX_VERTICES;
    // Asked for the moon, each generator stays within the vertex budget
    // (and still makes its shape).
    let grid = primitives::grid(Vec2::new(1.0, 1.0), u32::MAX, u32::MAX);
    assert!(grid.vertex_count() <= most && grid.vertex_count() > most / 2);
    assert_eq!(grid.validate(), Ok(()));
    drop(grid);
    let round = primitives::rounded_box(Vec3::new(1.0, 1.0, 1.0), 0.2, u32::MAX);
    assert!(round.vertex_count() <= most && round.vertex_count() > most / 2);
    drop(round);
    for mesh in [
        primitives::cuboid_subdivided(Vec3::new(1.0, 1.0, 1.0), [u32::MAX; 3]),
        primitives::uv_sphere(1.0, u32::MAX, u32::MAX),
        primitives::torus(1.0, 0.2, u32::MAX, u32::MAX),
        primitives::capsule(0.5, 1.0, u32::MAX, u32::MAX),
        primitives::frustum(1.0, 0.5, 1.0, u32::MAX, u32::MAX, true),
        primitives::hemisphere(1.0, u32::MAX, u32::MAX, true),
        primitives::stairs(Vec3::new(1.0, 1.0, 1.0), u32::MAX),
        primitives::icosphere(1.0, u32::MAX),
        primitives::prism(u32::MAX, 1.0, 1.0),
        sweep::lathe(&[Vec2::new(1.0, 1.0), Vec2::new(1.0, 0.0)], u32::MAX, TAU),
    ] {
        assert!(
            mesh.vertex_count() <= most,
            "{} vertices",
            mesh.vertex_count()
        );
    }
    // Sweeps thin their cross-sections to fit, however fine the spacing.
    let path = circuit();
    let fine = SweepOptions {
        spacing: 1.0e-9,
        ..SweepOptions::default()
    };
    let tube = sweep::sweep(&Profile::circle(0.1, 64), &path, &fine);
    assert!(tube.vertex_count() <= most && tube.vertex_count() > most / 2);
    assert!(
        sweep::bend_repeated(
            &primitives::cuboid(Vec3::new(0.1, 0.1, 1.0e-4)),
            &path,
            0.0,
            100.0
        )
        .vertex_count()
            <= most
    );
    // Samples along curves are bounded too.
    let line = crate::curve::Line {
        a: Vec3::ZERO,
        b: Vec3::X,
    };
    assert!((crate::curve::ArcLengthTable::build(&line, u32::MAX).length() - 1.0).abs() < 1e-3);
    assert!(
        Path::from_curve(&line, u32::MAX, Vec3::Y, false).point_count() <= crate::MAX_SAMPLES + 1
    );
}

#[test]
fn curves_answer_for_any_numbers() {
    use crate::curve::{
        Arc, ArcLengthTable, BSpline, BezierSpline, Catenary, CatmullRom, Curve, Helix, Polyline,
    };
    for x in HOSTILE {
        let points = vec![
            Vec3::ZERO,
            Vec3::new(x, 1.0, 0.0),
            Vec3::new(1.0, x, 2.0),
            Vec3::new(3.0, 0.0, x),
        ];
        let curves: Vec<Box<dyn Curve>> = vec![
            Box::new(Polyline {
                points: points.clone(),
                closed: true,
            }),
            Box::new(CatmullRom {
                points: points.clone(),
                closed: false,
                alpha: x,
            }),
            Box::new(BSpline {
                points: points.clone(),
                closed: true,
            }),
            Box::new(BezierSpline::smooth(&points, false)),
            Box::new(Helix {
                center: Vec3::ZERO,
                axis: Vec3::Y,
                start: Vec3::new(x, 0.0, 0.0),
                turns: x,
                rise: x,
            }),
            Box::new(Arc {
                center: Vec3::ZERO,
                axis: Vec3::new(0.0, x, 1.0),
                start: Vec3::X,
                angle: x,
            }),
            Box::new(Catenary::new(
                Vec3::ZERO,
                Vec3::new(x, 1.0, 0.0),
                x,
                Vec3::new(0.0, x, 0.0),
            )),
            Box::new(Catenary::new(
                Vec3::ZERO,
                Vec3::new(4.0, 1.0, 0.0),
                6.0,
                -Vec3::Y,
            )),
        ];
        for curve in &curves {
            for t in HOSTILE {
                let _ = (
                    curve.position(t),
                    curve.derivative(t),
                    curve.tangent(t),
                    curve.closest_t(Vec3::splat(t)),
                );
            }
            let table = ArcLengthTable::build(curve.as_ref(), 64);
            assert!(table.length().is_finite());
            for d in HOSTILE {
                let t = table.t_at_distance(d);
                assert!((0.0..=1.0).contains(&t), "{t}");
                assert!(table.distance_at_t(d).is_finite());
            }
            assert!(curve.length().is_finite());
            let path = Path::from_curve(curve.as_ref(), 16, Vec3::Y, true);
            assert!(path.length().is_finite());
            assert!(
                Path::from_curve_adaptive(curve.as_ref(), x, Vec3::new(x, x, x), false)
                    .length()
                    .is_finite()
            );
        }
        let _ = Arc::through(Vec3::splat(x), Vec3::X, Vec3::new(0.0, x, 0.0));
    }
}

#[test]
fn sweeps_hold_their_width_round_corners_and_do_not_fold() {
    let capped = SweepOptions {
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    // A square bar round a right-angle corner: mitred, it is a full
    // metre wide on both legs, and its volume is its section times the
    // length of its centre line.
    let corner = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(5.0, 0.0, 5.0),
        ],
        Vec3::Y,
        false,
    );
    let bar = sweep::sweep(&Profile::rectangle(1.0, 1.0), &corner, &capped);
    assert!(ops::is_watertight(&bar));
    assert!(
        (ops::signed_volume(&bar) - 10.0).abs() < 1e-3,
        "{}",
        ops::signed_volume(&bar)
    );
    let (low, high) = bar.bounds().unwrap();
    assert!(
        (low[0] + 0.5).abs() < 1e-4 && (high[2] - 5.5).abs() < 1e-4,
        "{low:?} {high:?}"
    );
    // Turned off, the corner is pinched as a plain sweep pinches it.
    let plain = sweep::sweep(
        &Profile::rectangle(1.0, 1.0),
        &corner,
        &SweepOptions {
            mitre_limit: 1.0,
            ..capped.clone()
        },
    );
    assert!(ops::signed_volume(&plain) < 9.0);
    // A ribbon far wider than the bend it goes round: the inside pinches
    // to a point; nothing folds over or faces down.
    let hairpin = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .straight(5.0)
        .turn(2.0, 3.0)
        .straight(5.0)
        .build();
    let ribbon = sweep::sweep(&Profile::ribbon(8.0), &hairpin, &SweepOptions::default());
    assert_eq!(ribbon.validate(), Ok(()));
    for t in 0..ribbon.triangle_count() {
        let [a, b, c] = corners(&ribbon.positions, &ribbon.indices, t);
        let face = triangle_cross(a, b, c);
        assert!(face.y > 0.0, "a triangle of the ribbon faces {face:?}");
    }
    let inside = hairpin.offset(-3.0, 0.0);
    for pair in inside.frames().windows(2) {
        assert!(
            pair[0].tangent.dot(pair[1].tangent) > -0.5,
            "the offset path doubles back"
        );
        assert!((pair[1].position - pair[0].position).dot(pair[0].tangent) > -1e-4);
    }
    // A taper to nothing ends in a point with no triangles without area.
    let spike = sweep::sweep(
        &Profile::circle(0.5, 9),
        &Path::from_points(&[Vec3::ZERO, Vec3::Y, Vec3::Y * 2.0], Vec3::Z, false),
        &SweepOptions {
            scale: vec![(0.0, Vec2::new(1.0, 1.0)), (1.0, Vec2::ZERO)],
            cap_start: true,
            ..SweepOptions::default()
        },
    );
    assert!(ops::is_watertight(&spike));
    for t in 0..spike.triangle_count() {
        let [a, b, c] = corners(&spike.positions, &spike.indices, t);
        assert!(triangle_cross(a, b, c).length() > 0.0);
    }
}

#[test]
fn capped_sweeps_close_wherever_they_end() {
    let capped = SweepOptions {
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    // Ending inside a bend tighter than the profile, a range ending
    // there, and a last leg shorter than half the section: the end cap
    // has to sit on wherever the walls stopped.
    let tight = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .straight(5.0)
        .turn(0.3, 2.5)
        .build();
    let through = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .straight(5.0)
        .turn(0.3, 2.5)
        .straight(5.0)
        .build();
    let short = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(0.5, 0.0, 5.0),
        ],
        Vec3::Y,
        false,
    );
    for profile in [Profile::rectangle(1.0, 1.0), Profile::circle(0.5, 16)] {
        for mitre_limit in [4.0, 1.0] {
            for (name, path, range) in [
                ("ends in a tight bend", &tight, None),
                ("range ends in the bend", &through, Some((0.0, 5.6))),
                ("short last leg", &short, None),
                ("tight bend mid-way", &through, None),
            ] {
                let options = SweepOptions {
                    mitre_limit,
                    range,
                    ..capped.clone()
                };
                let mesh = sweep::sweep(&profile, path, &options);
                assert!(ops::is_watertight(&mesh), "{name}, mitre {mitre_limit}");
                assert!(ops::signed_volume(&mesh) > 0.0, "{name}");
                // Frame after frame into kept memory: the same.
                let mut kept = MeshData::default();
                let mut scratch = sweep::SweepScratch::default();
                for _ in 0..2 {
                    sweep::sweep_into(&mut kept, &mut scratch, &profile, path, &options);
                }
                assert_eq!(kept, mesh, "{name}");
            }
        }
    }
}

#[test]
fn mitred_corners_are_exact_whatever_the_legs() {
    // A square bar along polylines whose corners have legs of different
    // lengths: mitred, its volume is its section times the length of its
    // centre line, as for even legs.
    let capped = SweepOptions {
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    let z = |d: f32| Vec3::new(0.0, 0.0, d);
    let cases: [Vec<Vec3>; 6] = [
        vec![Vec3::ZERO, z(5.0), Vec3::new(5.0, 0.0, 5.0)],
        vec![Vec3::ZERO, z(5.0), Vec3::new(2.0, 0.0, 5.0)],
        vec![Vec3::ZERO, z(4.9), z(5.0), Vec3::new(5.0, 0.0, 5.0)],
        vec![
            Vec3::ZERO,
            z(5.0),
            Vec3::new(0.3, 0.0, 5.0),
            Vec3::new(0.3, 0.0, 10.0),
        ],
        vec![Vec3::ZERO, z(5.0), Vec3::new(0.5, 0.0, 5.0 + 0.866_025_4)],
        // A corner out of the horizontal plane, legs 4 and 1.5.
        vec![Vec3::ZERO, z(4.0), Vec3::new(0.0, 1.5, 4.0)],
    ];
    for points in &cases {
        let ideal: f32 = points.windows(2).map(|w| (w[1] - w[0]).length()).sum();
        let path = Path::from_points(points, Vec3::Y, false);
        let bar = sweep::sweep(&Profile::rectangle(1.0, 1.0), &path, &capped);
        assert!(ops::is_watertight(&bar), "{points:?}");
        let volume = ops::signed_volume(&bar);
        assert!(
            (volume - ideal).abs() < 1e-3 * ideal,
            "{points:?}: {volume} for {ideal}"
        );
    }
}

#[test]
fn a_loft_joins_sections_that_step_back() {
    let square = Profile::rectangle(1.0, 1.0);
    let back = sweep::loft(
        &[
            (square.clone(), Mat4::IDENTITY),
            (square, Mat4::from_translation(Vec3::new(0.0, 0.0, -3.0))),
        ],
        true,
        true,
    );
    // Four walls and two caps, closed.
    assert_eq!(back.triangle_count(), 4 * 2 + 2 * 2);
    assert!(ops::is_watertight(&back));
    // A rim that rolls back on itself, as a mushroom's cap does: every
    // wall is there.
    let lip: Vec<(Profile, Mat4)> = [(0.0, 1.0), (1.0, 1.5), (1.2, 2.0), (1.0, 2.4), (0.8, 2.6)]
        .iter()
        .map(|&(z, r)| {
            (
                Profile::circle(r, 16),
                Mat4::from_translation(Vec3::new(0.0, 0.0, z)),
            )
        })
        .collect();
    assert_eq!(sweep::loft(&lip, false, false).triangle_count(), 4 * 16 * 2);
}

#[test]
fn part_turn_lathes_close_whichever_way_the_profile_runs() {
    // A ring wound counter-clockwise (the natural order of a sampled
    // circle) faces in; its part turn is the same solid as the clockwise
    // ring's, inside out, and closed either way.
    let ccw: Vec<Vec2> = (0..=12)
        .map(|i| {
            let a = TAU * i as f32 / 12.0;
            Vec2::new(2.0 + 0.5 * a.cos(), 0.5 * a.sin())
        })
        .collect();
    let cw: Vec<Vec2> = ccw.iter().rev().copied().collect();
    for angle in [4.0, -4.0, 1.0] {
        let inward = sweep::lathe(&ccw, 24, angle);
        let outward = sweep::lathe(&cw, 24, angle);
        assert!(ops::is_watertight(&inward), "{angle}");
        assert!(ops::is_watertight(&outward), "{angle}");
        let (a, b) = (ops::signed_volume(&inward), ops::signed_volume(&outward));
        assert!(b > 0.0 && (a + b).abs() < 1e-3 * b, "{a} {b}");
    }
    // From the axis back to the axis, bottom to top: faces in, closed.
    let up: Vec<Vec2> = (0..=8)
        .map(|i| {
            let a = core::f32::consts::PI * (1.0 - i as f32 / 8.0);
            Vec2::new(if i == 0 || i == 8 { 0.0 } else { a.sin() }, a.cos())
        })
        .collect();
    let wedge = sweep::lathe(&up, 16, 1.0);
    assert!(ops::is_watertight(&wedge) && ops::signed_volume(&wedge) < 0.0);
}

#[test]
fn degenerate_primitives_are_empty() {
    for (name, mesh) in [
        ("horn torus", primitives::torus(1.0, -1.0, 12, 8)),
        ("spindle torus", primitives::torus(0.5, 1.0, 12, 8)),
        ("flat torus", primitives::torus(1.0, 0.0, 12, 8)),
        (
            "arrow of no length",
            primitives::arrow(0.0, 0.1, 0.3, 0.2, 8),
        ),
        (
            "arrow of NaN length",
            primitives::arrow(f32::NAN, 0.1, 0.3, 0.2, 8),
        ),
        ("flat cone", primitives::cone(1.0, 0.0, 12, true)),
        (
            "flat frustum",
            primitives::frustum(1.0, 0.5, 0.0, 12, 1, true),
        ),
        ("flat cylinder", primitives::cylinder(1.0, 0.0, 12, true)),
        (
            "flat pyramid",
            primitives::pyramid(Vec2::new(1.0, 1.0), 0.0),
        ),
        ("flat box", primitives::cuboid(Vec3::new(0.0, 1.0, 1.0))),
        ("point sphere", primitives::uv_sphere(0.0, 8, 4)),
        ("empty ring", primitives::annulus(1.0, 1.0, 12)),
        ("solid tube", primitives::tube(1.0, 1.0, 1.0, 12)),
        ("line plane", primitives::plane(Vec2::new(0.0, 1.0))),
    ] {
        assert!(
            mesh.is_empty(),
            "{name}: {} triangles",
            mesh.triangle_count()
        );
    }
    // Every primitive that is not empty has area in each triangle.
    for x in HOSTILE {
        for mesh in [
            primitives::torus(1.0, x, 8, 6),
            primitives::torus(x, 0.3, 8, 6),
            primitives::arrow(x, 0.1, 0.3, 0.2, 8),
            primitives::arrow(1.0, x, x, 0.2, 8),
            primitives::cone(x, 1.0, 8, true),
            primitives::frustum(1.0, x, x, 8, 2, true),
            primitives::capsule(x, x, 8, 3),
            primitives::stairs(Vec3::new(1.0, x, 1.0), 3),
            primitives::wedge(Vec3::new(x, 1.0, 1.0)),
            primitives::rounded_box(Vec3::new(1.0, x, 1.0), 0.2, 2),
        ] {
            for t in 0..mesh.triangle_count() {
                let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
                assert!(triangle_cross(a, b, c) != Vec3::ZERO);
            }
        }
    }
}

#[test]
fn a_lathe_knows_a_closed_profile_and_caps_part_turns() {
    // A ring profile (a torus section), given with its first point again
    // at the end, and once more with that last point a rounding error off.
    let section = |last: Vec2| -> Vec<Vec2> {
        let mut points: Vec<Vec2> = (0..12)
            .map(|i| {
                let a = -TAU * i as f32 / 12.0;
                Vec2::new(2.0 + 0.5 * a.cos(), 0.5 * a.sin())
            })
            .collect();
        points.push(last);
        points
    };
    for last in [Vec2::new(2.5, 0.0), Vec2::new(2.5, 1.0e-7)] {
        let ring = sweep::lathe(&section(last), 24, TAU);
        assert!(ops::is_watertight(&ring));
        assert!(ops::signed_volume(&ring) > 0.0);
        // The two rows at the seam of the profile shade alike.
        let rows = 13;
        let columns = ring.vertex_count() / rows;
        for k in 0..columns {
            let (a, b) = (
                v3(ring.normals[k]),
                v3(ring.normals[(rows - 1) * columns + k]),
            );
            assert!(
                a.dot(b) > 0.9999,
                "a crease of {} rad",
                a.dot(b).clamp(-1.0, 1.0).acos()
            );
        }
        // Three quarters of a turn is capped into a closed solid.
        let part = sweep::lathe(&section(last), 24, 0.75 * TAU);
        assert!(ops::is_watertight(&part));
        let whole = ops::signed_volume(&ring);
        assert!((ops::signed_volume(&part) - 0.75 * whole).abs() < 0.02 * whole);
        let back = sweep::lathe(&section(last), 24, -0.75 * TAU);
        assert!(ops::is_watertight(&back) && ops::signed_volume(&back) > 0.0);
    }
    // A profile from the axis back to the axis: a wedge of a sphere.
    let arc: Vec<Vec2> = (0..=8)
        .map(|i| {
            let a = core::f32::consts::PI * i as f32 / 8.0;
            Vec2::new(if i == 0 || i == 8 { 0.0 } else { a.sin() }, a.cos())
        })
        .collect();
    let wedge = sweep::lathe(&arc, 16, 1.0);
    assert!(ops::is_watertight(&wedge) && ops::signed_volume(&wedge) > 0.0);
    // Repeated points make no triangles without area.
    let doubled: Vec<Vec2> = arc.iter().flat_map(|&p| [p, p]).collect();
    let ball = sweep::lathe(&doubled, 16, TAU);
    assert_eq!(
        ball.triangle_count(),
        sweep::lathe(&arc, 16, TAU).triangle_count()
    );
    for x in HOSTILE {
        let odd = sweep::lathe(
            &[
                Vec2::new(x, 1.0),
                Vec2::new(1.0, x),
                Vec2::new(x, x),
                Vec2::new(0.5, -1.0),
            ],
            8,
            x,
        );
        assert_eq!(odd.validate(), Ok(()));
        let odd = sweep::loft(
            &[
                (Profile::rectangle(x, 1.0), Mat4::IDENTITY),
                (
                    Profile::rectangle(1.0, x),
                    Mat4::from_translation(Vec3::splat(x)),
                ),
            ],
            true,
            true,
        );
        assert_eq!(odd.validate(), Ok(()));
        let odd = sweep::extrude(
            &[
                Vec2::ZERO,
                Vec2::new(x, 0.0),
                Vec2::new(1.0, x),
                Vec2::new(0.0, 1.0),
            ],
            &[vec![Vec2::new(x, x); 4]],
            x,
        );
        assert_eq!(odd.validate(), Ok(()));
        assert_eq!(
            sweep::polygon(&[Vec2::new(x, x), Vec2::X, Vec2::Y], &[]).validate(),
            Ok(())
        );
        let _ = Profile::circle(x, 5)
            .translated(Vec2::new(x, 0.0))
            .with_color([x; 4]);
        let _ = crate::triangulate::signed_area(&[Vec2::new(x, 0.0), Vec2::X, Vec2::Y]);
    }
}
