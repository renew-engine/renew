//! Spatial queries, hulls, scattering, terrain and triangulation on the
//! inputs that sit at their edges.

// Test fixtures count in `f32` and compare stored coordinates exactly, as
// the library itself does (see its crate-level notes).
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::float_cmp,
    clippy::many_single_char_names,
    clippy::assert_is_empty,
    clippy::manual_contains,
    clippy::expect_used,
    clippy::unwrap_used
)]

use renew_geom::bvh::{Bvh, closest_point_on_triangle};
use renew_geom::hull::{convex_hull, convex_hull_limited};
use renew_geom::primitives;
use renew_geom::scatter::{jittered_grid, on_mesh, poisson_disc_in, poisson_on_mesh};
use renew_geom::terrain::Heightfield;
use renew_geom::triangulate::{signed_area, triangulate};
use renew_math::{Ray, Vec2, Vec3};
use renew_mesh::MeshData;

fn near(a: Vec3, b: Vec3) -> bool {
    (a - b).length() < 1e-4
}

#[test]
fn the_closest_point_on_a_collapsed_triangle_is_on_the_line_it_became() {
    let a = Vec3::ZERO;
    let b = Vec3::new(2.0, 0.0, 0.0);
    let c = Vec3::new(1.0, 0.0, 0.0);
    // The three corners lie on one line, so the triangle has no inside.
    let p = closest_point_on_triangle(Vec3::new(0.5, 1.0, 0.0), a, b, c);
    assert!((p.y).abs() < 1e-5 && p.z.abs() < 1e-5 && (-1e-5..=2.0 + 1e-5).contains(&p.x));
    // Three corners at one place.
    let q = closest_point_on_triangle(Vec3::new(5.0, 5.0, 5.0), a, a, a);
    assert!(near(q, a));
}

#[test]
fn an_empty_tree_answers_no_to_everything() {
    let tree = Bvh::build(&[], &[]);
    assert_eq!(tree.triangle_count(), 0);
    assert!(tree.bounds().is_none());
    assert!(!tree.contains(Vec3::ZERO));
    assert!(tree.ray_cast(Vec3::ZERO, Vec3::X, 10.0).is_none());
    assert!(!tree.ray_any(Vec3::ZERO, Vec3::X, 10.0));
    assert!(tree.closest_point(Vec3::ZERO, 10.0).is_none());
    let mut out = Vec::new();
    tree.overlap_sphere(Vec3::ZERO, 5.0, &mut out);
    tree.overlap_aabb(Vec3::splat(-1.0), Vec3::splat(1.0), &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_tree_reports_its_bounds_and_casts_rays() {
    let cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    let tree = Bvh::from_mesh(&cube);
    let bounds = tree.bounds().expect("not empty");
    assert!(near(bounds.min, Vec3::splat(-1.0)) && near(bounds.max, Vec3::splat(1.0)));
    let ray = Ray::new(Vec3::new(0.0, 0.0, -5.0), Vec3::Z);
    let hit = tree.cast(&ray, 100.0).expect("hits");
    assert!((hit.distance - 4.0).abs() < 1e-4);
    assert!(tree.cast(&ray, 3.0).is_none());
}

#[test]
fn rays_along_a_triangles_own_plane_miss_it() {
    let tree = Bvh::build(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[0, 1, 2],
    );
    assert!(
        tree.ray_cast(Vec3::new(-1.0, 0.25, 0.0), Vec3::X, 10.0)
            .is_none()
    );
    assert!(
        tree.ray_cast(Vec3::new(0.25, 0.25, 1.0), -Vec3::Z, 10.0)
            .is_some()
    );
}

#[test]
fn a_crowd_of_identical_triangles_still_builds_a_tree() {
    // Thirty-two triangles with one centroid cannot be separated by
    // position; the tree halves them anyway.
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for i in 0..32_u32 {
        positions.extend([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        indices.extend([i * 3, i * 3 + 1, i * 3 + 2]);
    }
    let tree = Bvh::build(&positions, &indices);
    assert_eq!(tree.triangle_count(), 32);
    let hit = tree
        .ray_cast(Vec3::new(0.25, 0.25, 1.0), -Vec3::Z, 5.0)
        .expect("hit");
    assert!((hit.distance - 1.0).abs() < 1e-5);
    let mut found = Vec::new();
    tree.overlap_sphere(Vec3::new(0.25, 0.25, 0.0), 0.1, &mut found);
    assert_eq!(found.len(), 32);
}

#[test]
fn a_ray_through_deep_overlapping_layers_finds_the_nearest() {
    // Many layers stacked along a ray make the traversal stack work.
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for i in 0..4000_u32 {
        let z = i as f32 * 0.01;
        let x = (i % 7) as f32 * 0.001;
        positions.extend([[x, 0.0, z], [x + 1.0, 0.0, z], [x, 1.0, z]]);
        indices.extend([i * 3, i * 3 + 1, i * 3 + 2]);
    }
    let tree = Bvh::build(&positions, &indices);
    let hit = tree
        .ray_cast(Vec3::new(0.3, 0.3, -1.0), Vec3::Z, 100.0)
        .expect("hit");
    assert!((hit.distance - 1.0).abs() < 1e-4);
}

#[test]
fn hulls_need_a_volume() {
    assert!(convex_hull(&[]).is_none());
    assert!(convex_hull(&[Vec3::ZERO, Vec3::X, Vec3::Y]).is_none());
    assert!(convex_hull(&[Vec3::ONE; 8]).is_none());
    let line: Vec<Vec3> = (0..8).map(|i| Vec3::new(i as f32, 0.0, 0.0)).collect();
    assert!(convex_hull(&line).is_none());
    assert!(convex_hull_limited(&line, 6).is_none());
    // Points that are not numbers do not count towards the four.
    let mut cube = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
    ];
    cube.push(Vec3::new(f32::NAN, 0.0, 1.0));
    assert!(convex_hull(&cube).is_none());
}

#[test]
fn a_hull_of_a_tetrahedron_has_four_corners_and_its_volume() {
    let points = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z];
    let hull = convex_hull(&points).expect("a solid");
    assert_eq!(hull.positions.len(), 4);
    assert!((hull.volume() - 1.0 / 6.0).abs() < 1e-5);
}

#[test]
fn scattering_in_degenerate_places_gives_nothing() {
    assert_eq!(poisson_disc_in(&[], &[], 1.0, 3), Ok(Vec::new()));
    assert!(
        jittered_grid(Vec2::ZERO, Vec2::splat(10.0), 0.0, 0.5, 1)
            .expect("fine")
            .is_empty()
    );
    let mesh = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 9],
        ..MeshData::default()
    };
    assert!(on_mesh(&mesh, 5, 1).is_empty());
    assert_eq!(poisson_on_mesh(&mesh, 0.5, 1), Ok(Vec::new()));
    // A mesh with no area has nowhere to put anything.
    let flat = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    };
    assert!(on_mesh(&flat, 5, 1).is_empty());
}

#[test]
fn a_point_on_a_mesh_without_normals_takes_its_faces_normal() {
    let mut floor = primitives::quad(Vec2::splat(4.0));
    floor.normals.clear();
    let points = on_mesh(&floor, 20, 5);
    assert_eq!(points.len(), 20);
    for p in &points {
        assert!((p.normal.length() - 1.0).abs() < 1e-4);
        assert!(p.normal.y.abs() > 0.99 || p.normal.z.abs() > 0.99);
    }
}

#[test]
fn a_ray_beside_or_past_a_field_misses_it() {
    let field = Heightfield::new(4, 4, 1.0, vec![0.0; 16]).expect("valid");
    // Parallel to the box's sides but outside it.
    assert!(
        field
            .ray_cast(Vec3::new(-5.0, 1.0, 1.0), Vec3::new(0.0, 0.0, 1.0), 50.0)
            .is_none()
    );
    // Above and level: it never comes down to the surface.
    assert!(
        field
            .ray_cast(Vec3::new(-1.0, 3.0, 1.0), Vec3::X, 50.0)
            .is_none()
    );
    // Heading across the field without reaching the ground inside it.
    let bumpy = Heightfield::from_fn(8, 8, 1.0, |x, z| 0.2 * (x + z).sin());
    assert!(
        bumpy
            .ray_cast(Vec3::new(-1.0, 5.0, 1.0), Vec3::new(1.0, -0.01, 0.0), 50.0)
            .is_none()
    );
}

#[test]
fn a_chunk_too_big_for_one_mesh_is_empty() {
    let field = Heightfield::new(2200, 2200, 1.0, vec![0.0; 2200 * 2200]).expect("valid");
    assert!(field.chunk_mesh(0, 0, 2199, 0, 0.0).is_empty());
    assert!(!field.chunk_mesh(0, 0, 64, 0, 0.0).is_empty());
}

#[test]
fn triangulation_edge_cases() {
    assert_eq!(signed_area(&[]), 0.0);
    let outline = [
        Vec2::new(0.0, 0.0),
        Vec2::new(10.0, 0.0),
        Vec2::new(10.0, 10.0),
        Vec2::new(0.0, 10.0),
    ];
    // A hole outside the outline is left out.
    let hole = vec![
        Vec2::new(20.0, 20.0),
        Vec2::new(22.0, 20.0),
        Vec2::new(22.0, 22.0),
        Vec2::new(20.0, 22.0),
    ];
    let t = triangulate(&outline, &[hole]);
    assert!(!t.indices.is_empty());
    // An empty outline and one with a doubled point.
    assert!(triangulate(&[], &[]).indices.is_empty());
    let doubled = [Vec2::ZERO, Vec2::ZERO, Vec2::new(1.0, 0.0)];
    assert!(triangulate(&doubled, &[]).indices.is_empty());
    // A hole given as nothing.
    let t = triangulate(&outline, &[vec![]]);
    assert_eq!(t.indices.len(), 6);
}

#[test]
fn a_rounded_box_with_a_flat_side_has_texture_coordinates_for_it() {
    let slab = primitives::rounded_box(Vec3::new(2.0, 2.0, 0.0), 0.2, 3);
    slab.validate().expect("valid");
    assert!(
        slab.uv0
            .iter()
            .all(|uv| uv[0].is_finite() && uv[1].is_finite())
    );
}

#[test]
fn a_cone_without_a_base_radius_has_no_bottom_cap() {
    let point = primitives::frustum(0.0, 1.0, 2.0, 8, 1, true);
    let open = primitives::frustum(0.0, 1.0, 2.0, 8, 1, false);
    assert!(point.indices.len() > open.indices.len());
    let pencil = primitives::frustum(1.0, 0.0, 2.0, 8, 1, true);
    assert!(pencil.indices.len() > open.indices.len());
}

#[test]
fn a_ray_through_a_tree_that_peels_one_triangle_per_level_finds_the_first() {
    // Walls at geometrically growing distances make the cheapest split
    // peel one off at a time, so the tree is far deeper than a balanced
    // one and the ray's pending list outgrows its fixed stack.
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for i in 0..120_u32 {
        let x = 1.25_f32.powi(i as i32);
        positions.extend([[x, -1.0, -1.0], [x, 1.0, -1.0], [x, 0.0, 1.0]]);
        indices.extend([i * 3, i * 3 + 1, i * 3 + 2]);
    }
    let tree = Bvh::build(&positions, &indices);
    let hit = tree
        .ray_cast(Vec3::new(-1.0, 0.0, 0.0), Vec3::X, 1.0e30)
        .expect("hit");
    assert!((hit.distance - 2.0).abs() < 1e-4, "{}", hit.distance);
    assert!(tree.ray_any(Vec3::new(-1.0, 0.0, 0.0), Vec3::X, 1.0e30));
}

#[test]
fn a_noisy_flat_cloud_with_two_apexes_gives_a_clean_double_pyramid() {
    let mut points = Vec::new();
    for i in 0..6 {
        for j in 0..6 {
            let noise = ((i * 7 + j * 13) % 5) as f32 * 1e-7;
            points.push(Vec3::new(i as f32 - 2.5, noise, j as f32 - 2.5));
        }
    }
    points.push(Vec3::new(0.0, 3.0, 0.0));
    points.push(Vec3::new(0.0, -3.0, 0.0));
    let hull = convex_hull(&points).expect("a solid");
    assert!(hull.volume() > 20.0);
    assert!(hull.positions.len() >= 6);
}

/// A tiny deterministic generator for the sweeps below.
fn next(state: &mut u64) -> f32 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*state >> 40) as f32) / (1u64 << 24) as f32
}

#[test]
fn a_hole_beside_a_jagged_outline_is_bridged_to_a_visible_vertex() {
    // Star-shaped outlines with sharply alternating radii have many
    // reflex corners, so the stretch of boundary the hole's rightmost
    // vertex looks at often hides reflex vertices inside the triangle
    // from that vertex to the edge it hits. Whichever vertex the bridge
    // picks, the result must tile the outline minus the hole exactly.
    let mut state = 12345_u64;
    for case in 0..1500 {
        let corners = 8 + case % 40;
        let outline: Vec<Vec2> = (0..corners)
            .map(|i| {
                let angle = core::f32::consts::TAU * i as f32 / corners as f32;
                let radius = if i % 2 == 0 {
                    6.0 + next(&mut state) * 4.0
                } else {
                    2.0 + next(&mut state) * 4.0
                };
                Vec2::new(radius * angle.cos(), radius * angle.sin())
            })
            .collect();
        let size = 0.2 + next(&mut state) * 0.8;
        let shift = Vec2::new(next(&mut state) - 0.5, next(&mut state) - 0.5) * 0.4;
        // Clockwise, as a hole is given.
        let hole = vec![
            Vec2::new(-size, -size) + shift,
            Vec2::new(-size, size) + shift,
            Vec2::new(size, size) + shift,
            Vec2::new(size, -size) + shift,
        ];
        let t = triangulate(&outline, std::slice::from_ref(&hole));
        let expected = signed_area(&outline) - 4.0 * size * size;
        let mut total = 0.0;
        for tri in t.indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|i| t.points[i as usize]);
            let area = 0.5 * ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x));
            assert!(area > -1e-4, "case {case}: a triangle faces the wrong way");
            total += area;
        }
        assert!(
            (total - expected).abs() < 2e-3 * expected.abs(),
            "case {case}: tiled {total} of {expected}"
        );
    }
}

fn crosses(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    let side = |p: Vec2, q: Vec2, r: Vec2| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

fn is_simple(ring: &[Vec2]) -> bool {
    let n = ring.len();
    for i in 0..n {
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            if crosses(ring[i], ring[(i + 1) % n], ring[j], ring[(j + 1) % n]) {
                return false;
            }
        }
    }
    true
}

#[test]
fn a_zigzag_wall_beside_a_hole_hides_reflex_vertices_from_it() {
    // The right wall folds back on itself in y, so the triangle from the
    // hole's rightmost vertex to the wall edge it sees holds several
    // reflex wall vertices. The bridge goes to the one nearest the ray's
    // direction, and the outline minus the hole is tiled exactly.
    let mut state = 99_u64;
    let mut accepted = 0;
    for case in 0..30_000 {
        let count = 4 + case % 9;
        let mut outline = vec![Vec2::new(0.0, 0.0), Vec2::new(12.0, 0.0)];
        for i in 0..count {
            let y = 1.0 + (i as f32 + (next(&mut state) - 0.5) * 3.0) * 8.0 / count as f32;
            outline.push(Vec2::new(5.0 + next(&mut state) * 7.0, y.clamp(0.2, 9.8)));
        }
        outline.extend([Vec2::new(12.0, 10.0), Vec2::new(0.0, 10.0)]);
        if !is_simple(&outline) || signed_area(&outline) <= 0.0 {
            continue;
        }
        let hole = vec![
            Vec2::new(1.5, 4.0),
            Vec2::new(1.5, 6.0),
            Vec2::new(3.0, 6.0),
            Vec2::new(3.0, 4.0),
        ];
        if !outline
            .iter()
            .all(|p| !(p.x < 3.5 && p.y > 3.5 && p.y < 6.5))
        {
            continue;
        }
        accepted += 1;
        let t = triangulate(&outline, std::slice::from_ref(&hole));
        let expected = signed_area(&outline) - 3.0;
        let total: f32 = t
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| {
                let [a, b, c] = tri.map(|i| t.points[i as usize]);
                0.5 * ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x))
            })
            .sum();
        assert!(
            (total - expected).abs() < 2e-3 * expected,
            "case {case}: tiled {total} of {expected}"
        );
    }
    assert!(accepted > 500, "{accepted}");
}
