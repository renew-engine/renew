//! Cross-module checks: operations chained the way a caller would chain
//! them, on meshes that carry material runs and every stream.

use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::{MeshData, Submesh};

use crate::curve::{Arc, CubicBezier};
use crate::path::{Path, PathBuilder};
use crate::sweep::lathe;
use crate::util::{TAU, corners, triangle_cross, v3};
use crate::{GeomError, ops, primitives, scatter};

/// Two shapes in one mesh, each its own material run, with colours.
fn two_materials() -> MeshData {
    let mut mesh = primitives::uv_sphere(1.0, 24, 12);
    mesh.submeshes = vec![Submesh {
        first_index: 0,
        index_count: mesh.indices.len() as u32,
        material: 3,
    }];
    let mut cube = primitives::cuboid_subdivided(Vec3::new(1.0, 1.0, 1.0), [2, 2, 2]);
    cube.colors = vec![[1.0, 0.0, 0.0, 1.0]; cube.positions.len()];
    cube.submeshes = vec![Submesh {
        first_index: 0,
        index_count: cube.indices.len() as u32,
        material: 7,
    }];
    ops::merge(
        &mut mesh,
        &cube,
        &Mat4::from_translation(Vec3::new(3.0, 0.0, 0.0)),
    );
    mesh
}

fn materials(mesh: &MeshData) -> Vec<u32> {
    mesh.submeshes.iter().map(|run| run.material).collect()
}

#[test]
fn material_runs_and_streams_survive_every_operation() {
    let mesh = two_materials();
    assert_eq!(mesh.validate(), Ok(()));
    assert_eq!(materials(&mesh), [3, 7]);
    // The sphere had no colours: it was given white, the cube kept red.
    assert_eq!(mesh.colors.len(), mesh.positions.len());
    assert_eq!(mesh.colors[0], [1.0; 4]);
    assert_eq!(mesh.colors[mesh.colors.len() - 1], [1.0, 0.0, 0.0, 1.0]);
    let sphere_triangles = mesh.submeshes[0].index_count / 3;

    let dense = ops::subdivide_midpoint(&mesh);
    assert_eq!(dense.validate(), Ok(()));
    assert_eq!(materials(&dense), [3, 7]);
    assert_eq!(dense.submeshes[0].index_count / 3, sphere_triangles * 4);

    let smooth = ops::subdivide_loop(&mesh);
    assert_eq!(smooth.validate(), Ok(()));
    assert_eq!(
        smooth.submeshes[1].first_index,
        smooth.submeshes[0].index_count
    );

    let low = ops::simplify(
        &mesh,
        mesh.triangle_count() / 4,
        &ops::SimplifyOptions::default(),
    );
    assert_eq!(low.validate(), Ok(()));
    assert_eq!(materials(&low), [3, 7]);
    assert!(low.triangle_count() <= mesh.triangle_count() / 3);
    // The cube's red vertices are still the ones in the second run.
    let run = low.submeshes[1];
    for &i in &low.indices[run.first_index as usize..(run.first_index + run.index_count) as usize] {
        assert_eq!(low.colors[i as usize], [1.0, 0.0, 0.0, 1.0]);
    }

    let mut ordered = mesh.clone();
    ops::optimize_vertex_cache(&mut ordered);
    ops::optimize_vertex_fetch(&mut ordered);
    assert_eq!(ordered.validate(), Ok(()));
    assert_eq!(ordered.submeshes, mesh.submeshes);
    assert!((ops::signed_volume(&ordered) - ops::signed_volume(&mesh)).abs() < 1e-4);

    let mut split = mesh.clone();
    ops::unweld(&mut split);
    assert_eq!(split.vertex_count(), mesh.indices.len());
    ops::weld(&mut split, 1e-5);
    assert_eq!(split.validate(), Ok(()));
    assert_eq!(split.vertex_count(), mesh.vertex_count());
    assert_eq!(materials(&split), [3, 7]);

    let parts = ops::split_by_material(&mesh);
    assert_eq!(parts.iter().map(|part| part.0).collect::<Vec<_>>(), [3, 7]);
    assert!(
        parts
            .iter()
            .all(|part| part.1.validate() == Ok(()) && ops::is_watertight(&part.1))
    );
    assert_eq!(parts[0].1.triangle_count() as u32, sphere_triangles);
    assert_eq!(parts[1].1.colors[0], [1.0, 0.0, 0.0, 1.0]);
    assert!((ops::signed_volume(&parts[1].1) - 1.0).abs() < 1e-4);

    let mut inside_out = mesh.clone();
    ops::flip_winding(&mut inside_out);
    assert!((ops::signed_volume(&inside_out) + ops::signed_volume(&mesh)).abs() < 1e-4);
}

#[test]
fn texture_projections_cover_the_unit_square_without_seam_smears() {
    let check = |name: &str, mesh: &MeshData| {
        assert_eq!(mesh.validate(), Ok(()), "{name}");
        assert_eq!(mesh.tangents.len(), mesh.positions.len(), "{name}");
        // No triangle spans more than half the texture: the seam was
        // split rather than smeared across.
        for tri in mesh.indices.as_chunks::<3>().0 {
            let u: Vec<f32> = tri.iter().map(|&i| mesh.uv0[i as usize][0]).collect();
            let spread = u.iter().copied().fold(f32::MIN, f32::max)
                - u.iter().copied().fold(f32::MAX, f32::min);
            assert!(spread <= 0.5, "{name}: a triangle spans {spread} of u");
        }
        let (low, high) = mesh.uv0.iter().fold((f32::MAX, f32::MIN), |(lo, hi), uv| {
            (lo.min(uv[1]), hi.max(uv[1]))
        });
        assert!(
            (0.0..0.05).contains(&low) && high > 0.95 && high <= 1.0,
            "{name}: v {low}..{high}"
        );
        assert!(ops::is_watertight(mesh), "{name} moved a vertex");
    };
    let mut mesh = primitives::icosphere(2.0, 3);
    ops::project_uv_spherical(&mut mesh);
    check("spherical", &mesh);
    let mut mesh = primitives::icosphere(2.0, 3);
    ops::project_uv_cylindrical(&mut mesh, Vec3::Y);
    check("cylindrical", &mesh);

    let mut cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    ops::weld(&mut cube, 0.0);
    ops::compute_normals_crease(&mut cube, core::f32::consts::PI);
    cube.uv0.clear();
    cube.tangents.clear();
    ops::weld(&mut cube, 1e-6);
    assert_eq!(cube.vertex_count(), 8, "one smooth vertex per corner");
    ops::project_uv_box(&mut cube, 0.5);
    assert_eq!(cube.validate(), Ok(()));
    assert_eq!(
        cube.vertex_count(),
        24,
        "each side gets its own corners again"
    );
    for uv in &cube.uv0 {
        assert!(uv[0].abs() == 0.5 && uv[1].abs() == 0.5);
    }

    let mut floor = primitives::grid(Vec2::new(4.0, 2.0), 4, 2);
    ops::project_uv_planar(
        &mut floor,
        Vec3::new(-2.0, 0.0, -1.0),
        Vec3::new(4.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 2.0),
    );
    let original = primitives::grid(Vec2::new(4.0, 2.0), 4, 2);
    for (a, b) in floor.uv0.iter().zip(&original.uv0) {
        assert!((a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6);
    }
}

#[test]
fn mirrored_texture_coordinates_split_the_tangent_frame() {
    // Two quads sharing an edge, the second with its texture mirrored.
    let mut mesh = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 6],
        uv0: vec![
            [0.0, 1.0],
            [1.0, 1.0],
            [1.0, 0.0],
            [0.0, 0.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 2, 3, 1, 4, 5, 1, 5, 2],
        ..MeshData::default()
    };
    assert_eq!(ops::compute_tangents(&mut mesh), Ok(()));
    assert_eq!(mesh.validate(), Ok(()));
    assert_eq!(
        mesh.vertex_count(),
        8,
        "the two shared vertices were doubled"
    );
    assert!(mesh.tangents[0][0] > 0.999 && mesh.tangents[0][3] == 1.0);
    let mirrored = mesh.tangents[mesh.indices[6] as usize];
    assert!(mirrored[0] < -0.99 && mirrored[3] == -1.0, "{mirrored:?}");
    mesh.uv0.clear();
    assert_eq!(
        ops::compute_tangents(&mut mesh),
        Err(GeomError::MissingStream("uv0"))
    );
}

#[test]
fn paths_built_different_ways_agree() {
    // A quarter circle as an analytic arc, adaptively sampled, and as a
    // builder segment.
    let arc = Arc {
        center: Vec3::new(10.0, 0.0, 0.0),
        axis: Vec3::Y,
        start: Vec3::new(-10.0, 0.0, 0.0),
        angle: core::f32::consts::FRAC_PI_2,
    };
    let sampled = Path::from_curve_adaptive(&arc, 1e-3, Vec3::Y, false);
    let built = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .turn(10.0, core::f32::consts::FRAC_PI_2)
        .build();
    let exact = 5.0 * core::f32::consts::PI;
    assert!(
        (sampled.length() - exact).abs() < 0.01,
        "{}",
        sampled.length()
    );
    assert!((built.length() - exact).abs() < 0.01);
    assert!(
        sampled.point_count() < 200,
        "{} samples for a millimetre",
        sampled.point_count()
    );
    for k in 0..=10 {
        let d = exact * k as f32 / 10.0;
        let (a, b) = (sampled.sample(d), built.sample(d));
        assert!((a.position - b.position).length() < 0.02);
        assert!(a.tangent.dot(b.tangent) > 0.999 && a.normal.dot(b.normal) > 0.999);
    }
    // A straight run carries on from it without a break in any vector.
    let bezier = CubicBezier {
        p0: Vec3::new(10.0, 0.0, 10.0),
        p1: Vec3::new(15.0, 0.0, 10.0),
        p2: Vec3::new(20.0, 3.0, 10.0),
        p3: Vec3::new(25.0, 3.0, 12.0),
    };
    let next = Path::from_curve(&bezier, 64, Vec3::new(0.0, 0.6, 0.8), false);
    let whole = built.append(&next);
    assert!((whole.length() - built.length() - next.length()).abs() < 1e-3);
    let (before, after) = (
        whole.sample(built.length() - 1e-3),
        whole.sample(built.length() + 1e-3),
    );
    assert!(
        before.normal.dot(after.normal) > 0.999,
        "up jumped at the join"
    );
    let middle = whole.slice(5.0, 20.0);
    assert!((middle.length() - 15.0).abs() < 1e-3);
    assert!((middle.sample(0.0).position - whole.sample(5.0).position).length() < 1e-4);
    assert!((middle.sample(15.0).position - whole.sample(20.0).position).length() < 1e-4);
    // A closed builder path sweeps into a closed ring.
    let ring = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .turn(5.0, TAU)
        .build_closed();
    assert!(ring.is_closed());
    let tube = crate::sweep::sweep(
        &crate::sweep::Profile::circle(0.5, 8),
        &ring,
        &crate::sweep::SweepOptions::default(),
    );
    assert!(ops::is_watertight(&tube));
}

#[test]
fn a_partial_lathe_is_an_open_surface_facing_outward() {
    let profile = [
        Vec2::new(1.0, 1.0),
        Vec2::new(1.5, 0.0),
        Vec2::new(1.0, -1.0),
    ];
    for angle in [core::f32::consts::PI, -core::f32::consts::PI] {
        let half = lathe(&profile, 16, angle);
        assert_eq!(half.validate(), Ok(()));
        assert!(!ops::is_watertight(&half));
        for t in 0..half.triangle_count() {
            let [a, b, c] = corners(&half.positions, &half.indices, t);
            let outward = (a + b + c) / 3.0;
            assert!(triangle_cross(a, b, c).dot(Vec3::new(outward.x, 0.0, outward.z)) > 0.0);
            assert!(
                v3(half.normals[half.indices[t * 3] as usize]).dot(Vec3::new(a.x, 0.0, a.z)) > 0.0
            );
        }
        let (low, high) = half.bounds().unwrap();
        // Half a turn from +Z through +X (or -X for a negative sweep).
        if angle > 0.0 {
            assert!(low[0] > -1e-4 && high[0] > 1.4);
        } else {
            assert!(high[0] < 1e-4 && low[0] < -1.4);
        }
    }
}

#[test]
fn scattering_in_a_region_with_a_hole_avoids_the_hole() {
    let outline = [
        Vec2::new(0.0, 0.0),
        Vec2::new(20.0, 0.0),
        Vec2::new(20.0, 20.0),
        Vec2::new(0.0, 20.0),
    ];
    let hole = vec![
        Vec2::new(5.0, 5.0),
        Vec2::new(15.0, 5.0),
        Vec2::new(15.0, 15.0),
        Vec2::new(5.0, 15.0),
    ];
    let points = scatter::poisson_disc_in(&outline, &[hole], 1.0, 3).unwrap();
    assert!(points.len() > 150);
    assert!(
        points
            .iter()
            .all(|p| !(p.x > 5.0 && p.x < 15.0 && p.y > 5.0 && p.y < 15.0))
    );
}

#[test]
fn authored_tangents_match_the_frames_their_texture_coordinates_imply() {
    // Every generator writes tangents directly. Deriving them again from
    // positions, normals and texture coordinates must give the same
    // direction and the same handedness, and must find no mirrored faces
    // (which would split vertices).
    let road = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .straight(4.0)
        .turn(6.0, 1.0)
        .build();
    let sweep_options = crate::sweep::SweepOptions {
        cap_start: true,
        cap_end: true,
        uv_per_metre: 0.5,
        ..crate::sweep::SweepOptions::default()
    };
    let outline = [
        Vec2::new(0.0, 0.0),
        Vec2::new(3.0, 0.0),
        Vec2::new(3.0, 2.0),
        Vec2::new(0.0, 2.0),
    ];
    let size = Vec3::new(2.0, 1.0, 3.0);
    let shapes: Vec<(&str, MeshData)> = vec![
        ("cuboid", primitives::cuboid_subdivided(size, [2, 2, 2])),
        ("rounded_box", primitives::rounded_box(size, 0.3, 3)),
        ("grid", primitives::grid(Vec2::new(2.0, 3.0), 3, 2)),
        ("quad", primitives::quad(Vec2::new(2.0, 3.0))),
        ("polygon", crate::sweep::polygon(&outline, &[])),
        ("uv_sphere", primitives::uv_sphere(1.0, 16, 8)),
        ("icosphere", primitives::icosphere(1.0, 2)),
        ("cylinder", primitives::cylinder(0.5, 2.0, 12, true)),
        ("frustum", primitives::frustum(1.0, 0.4, 2.0, 12, 2, true)),
        ("capsule", primitives::capsule(0.5, 1.0, 12, 4)),
        ("hemisphere", primitives::hemisphere(1.0, 12, 4, true)),
        ("torus", primitives::torus(2.0, 0.5, 16, 8)),
        ("annulus", primitives::annulus(0.5, 1.0, 12)),
        ("wedge", primitives::wedge(size)),
        ("stairs", primitives::stairs(size, 3)),
        ("tube", primitives::tube(1.0, 0.6, 2.0, 12)),
        ("arrow", primitives::arrow(2.0, 0.1, 0.5, 0.3, 12)),
        ("prism", primitives::prism(5, 1.0, 2.0)),
        ("pyramid", primitives::pyramid(Vec2::new(2.0, 3.0), 2.0)),
        (
            "ribbon",
            crate::sweep::sweep(&crate::sweep::Profile::ribbon(2.0), &road, &sweep_options),
        ),
        (
            "pipe",
            crate::sweep::sweep(
                &crate::sweep::Profile::circle(0.5, 10),
                &road,
                &sweep_options,
            ),
        ),
        (
            "beam",
            crate::sweep::sweep(
                &crate::sweep::Profile::rectangle(1.0, 0.5),
                &road,
                &sweep_options,
            ),
        ),
        ("extrusion", crate::sweep::extrude(&outline, &[], 2.0)),
        (
            "lathe",
            lathe(
                &[
                    Vec2::new(1.0, 1.0),
                    Vec2::new(1.5, 0.0),
                    Vec2::new(1.0, -1.0),
                ],
                12,
                TAU,
            ),
        ),
        (
            "terrain",
            crate::terrain::Heightfield::from_fn(9, 9, 1.0, |x, z| (x * 0.5).sin() + 0.2 * z)
                .to_mesh(),
        ),
    ];
    for (name, mesh) in &shapes {
        let mut derived = mesh.clone();
        assert_eq!(ops::compute_tangents(&mut derived), Ok(()), "{name}");
        assert_eq!(
            derived.vertex_count(),
            mesh.vertex_count(),
            "{name} has mirrored faces sharing vertices"
        );
        for (v, (authored, found)) in mesh.tangents.iter().zip(&derived.tangents).enumerate() {
            let dot = authored[0] * found[0] + authored[1] * found[1] + authored[2] * found[2];
            assert!(
                dot > 0.7,
                "{name} vertex {v}: authored {authored:?}, derived {found:?}"
            );
            assert_eq!(authored[3], found[3], "{name} vertex {v}: handedness");
        }
    }
}

#[test]
fn many_holes_in_a_concave_outline_triangulate_cleanly() {
    use crate::triangulate::{signed_area, triangulate};
    // A plus-shaped outline (concave) with a hole in each arm and one in
    // the middle, wound alternately either way.
    let outline = [
        Vec2::new(-1.0, -3.0),
        Vec2::new(1.0, -3.0),
        Vec2::new(1.0, -1.0),
        Vec2::new(3.0, -1.0),
        Vec2::new(3.0, 1.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(1.0, 3.0),
        Vec2::new(-1.0, 3.0),
        Vec2::new(-1.0, 1.0),
        Vec2::new(-3.0, 1.0),
        Vec2::new(-3.0, -1.0),
        Vec2::new(-1.0, -1.0),
    ];
    let diamond = |cx: f32, cy: f32, r: f32, reverse: bool| -> Vec<Vec2> {
        let mut ring = vec![
            Vec2::new(cx + r, cy),
            Vec2::new(cx, cy + r),
            Vec2::new(cx - r, cy),
            Vec2::new(cx, cy - r),
        ];
        if reverse {
            ring.reverse();
        }
        ring
    };
    let holes = vec![
        diamond(0.0, 0.0, 0.5, false),
        diamond(2.0, 0.0, 0.5, true),
        diamond(-2.0, 0.0, 0.5, false),
        diamond(0.0, 2.0, 0.5, true),
        diamond(0.0, -2.0, 0.5, false),
        diamond(0.0, 0.0, 0.2, true)
            .iter()
            .map(|p| *p + Vec2::new(0.0, 1.05))
            .collect(),
    ];
    let result = triangulate(&outline, &holes);
    let points = outline.len() + holes.iter().map(Vec::len).sum::<usize>();
    assert_eq!(result.points.len(), points);
    assert_eq!(result.indices.len() / 3, points + 2 * holes.len() - 2);
    let mut area = 0.0;
    for tri in result.indices.as_chunks::<3>().0 {
        let ring = [
            result.points[tri[0] as usize],
            result.points[tri[1] as usize],
            result.points[tri[2] as usize],
        ];
        let a = signed_area(&ring);
        assert!(a > 0.0, "a triangle is degenerate or clockwise");
        area += a;
        let centre = (ring[0] + ring[1] + ring[2]) / 3.0;
        assert!(scatter::point_in_polygon(centre, &outline));
        assert!(
            holes
                .iter()
                .all(|hole| !scatter::point_in_polygon(centre, hole)),
            "a triangle covers a hole"
        );
    }
    let expected = 20.0 - 5.0 * 0.5 - 0.08;
    assert!((area - expected).abs() < 1e-4, "{area} vs {expected}");
}

#[test]
fn degenerate_point_sets_still_give_the_right_hull() {
    use crate::hull::convex_hull;
    // A 4 x 4 x 4 lattice: most points lie in a face, on an edge or
    // inside, many of them collinear, and every one is doubled.
    let mut points = Vec::new();
    for i in 0..64 {
        let p = Vec3::new((i % 4) as f32, ((i / 4) % 4) as f32, (i / 16) as f32);
        points.push(p);
        points.push(p);
    }
    let hull = convex_hull(&points).unwrap();
    assert!((hull.volume() - 27.0).abs() < 1e-3, "{}", hull.volume());
    let mesh = hull.to_mesh();
    assert!(ops::is_watertight(&mesh));
    for p in &hull.positions {
        assert!(
            p.iter().all(|&c| c == 0.0 || c == 3.0),
            "{p:?} is not a corner"
        );
    }
    // A flat grid with one point above it: a pyramid over the grid's
    // outline.
    let mut points: Vec<Vec3> = (0..25)
        .map(|i| Vec3::new((i % 5) as f32, 0.0, (i / 5) as f32))
        .collect();
    points.push(Vec3::new(2.0, 3.0, 2.0));
    let hull = convex_hull(&points).unwrap();
    assert!((hull.volume() - 16.0).abs() < 1e-3, "{}", hull.volume());
    assert!(ops::is_watertight(&hull.to_mesh()));
    assert!(
        convex_hull(&points[..25]).is_none(),
        "a flat set has no hull"
    );
}

#[test]
fn simplification_respects_open_rims_seams_and_bad_input() {
    // An open dome: the rim is a boundary and the texture seam runs up
    // one side to a pole.
    let dome = primitives::hemisphere(1.0, 32, 12, false);
    let low = ops::simplify(
        &dome,
        dome.triangle_count() / 6,
        &ops::SimplifyOptions::default(),
    );
    assert_eq!(low.validate(), Ok(()));
    assert!(
        low.triangle_count() <= dome.triangle_count() / 4,
        "{}",
        low.triangle_count()
    );
    let (min, max) = low.bounds().unwrap();
    assert!(
        min[1].abs() < 1e-6 && (max[1] - 1.0).abs() < 1e-6,
        "rim and pole stay put"
    );
    assert!(
        max[0] > 0.9 && min[0] < -0.9 && max[2] > 0.9 && min[2] < -0.9,
        "the rim keeps its circle"
    );
    // No rim vertex was pulled off the rim's plane or its radius.
    for p in &low.positions {
        if p[1].abs() < 1e-6 {
            assert!(((p[0] * p[0] + p[2] * p[2]).sqrt() - 1.0).abs() < 1e-5);
        }
    }
    // A capped cylinder keeps its hard rims: the volume barely changes.
    let can = primitives::frustum(1.0, 1.0, 2.0, 32, 8, true);
    let low = ops::simplify(&can, 80, &ops::SimplifyOptions::default());
    assert!(ops::is_watertight(&low));
    assert!(low.triangle_count() <= 140, "{}", low.triangle_count());
    let exact = ops::signed_volume(&can);
    assert!((ops::signed_volume(&low) - exact).abs() < 0.08 * exact);
    // Three triangles on one edge, a repeated index and an empty target:
    // nothing panics and what comes back is a valid mesh.
    let fin = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
        ],
        indices: vec![0, 1, 2, 1, 0, 3, 0, 1, 4, 2, 2, 4],
        ..MeshData::default()
    };
    for target in [0, 1, 3] {
        let result = ops::simplify(&fin, target, &ops::SimplifyOptions::default());
        assert_eq!(result.validate(), Ok(()));
    }
    assert_eq!(ops::subdivide_loop(&fin).validate(), Ok(()));
    let mut welded = fin.clone();
    ops::weld(&mut welded, 0.01);
    assert_eq!(
        welded.triangle_count(),
        3,
        "the triangle with a repeated corner is dropped"
    );
    let bvh = crate::bvh::Bvh::from_mesh(&fin);
    assert!(
        bvh.ray_cast(Vec3::new(0.2, 0.2, 5.0), -Vec3::Z, 10.0)
            .is_some()
    );
    assert!(
        crate::bvh::Bvh::build(&[], &[])
            .ray_cast(Vec3::ZERO, Vec3::X, 1.0)
            .is_none()
    );
    // Near-duplicates merge within the tolerance and not beyond it.
    let mut pair = primitives::grid(Vec2::new(1.0, 1.0), 1, 1);
    ops::merge(
        &mut pair,
        &primitives::grid(Vec2::new(1.0, 1.0), 1, 1),
        &Mat4::from_translation(Vec3::new(1.0005, 0.0, 0.0)),
    );
    let mut tight = pair.clone();
    ops::weld(&mut tight, 1e-5);
    assert_eq!(tight.vertex_count(), 8);
    pair.uv0.fill([0.0, 0.0]);
    ops::weld(&mut pair, 1e-3);
    assert_eq!(pair.vertex_count(), 6, "the two sheets now share an edge");
}
