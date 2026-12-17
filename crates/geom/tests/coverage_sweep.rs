//! Sweeps, lofts, bends and outlines at their edges.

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

use renew_geom::path::{Path, PathBuilder};
use renew_geom::sweep::{
    Profile, SweepOptions, bend, bend_repeated, extrude, loft, polygon, sweep, sweep_dashed,
};
use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::MeshData;

fn road(length: f32) -> Path {
    PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .step(1.0)
        .straight(length)
        .build()
}

fn square() -> Vec<Vec2> {
    vec![
        Vec2::new(-1.0, -1.0),
        Vec2::new(1.0, -1.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(-1.0, 1.0),
    ]
}

fn bounds(mesh: &MeshData) -> (Vec3, Vec3) {
    let (lo, hi) = mesh.bounds().expect("not empty");
    (
        Vec3::new(lo[0], lo[1], lo[2]),
        Vec3::new(hi[0], hi[1], hi[2]),
    )
}

#[test]
fn profiles_with_too_few_points_have_no_surface() {
    let one = Profile::polyline(&[Vec2::new(1.0, 2.0)]);
    let mesh = sweep(&one, &road(5.0), &SweepOptions::default());
    assert!(mesh.is_empty());
    let none = Profile::polygon(&[]);
    assert!(sweep(&none, &road(5.0), &SweepOptions::default()).is_empty());
}

#[test]
fn an_open_smooth_strip_shades_across_its_ends() {
    let points = [
        Vec2::new(-1.0, 0.0),
        Vec2::new(0.0, 0.5),
        Vec2::new(1.0, 0.0),
    ];
    let strip = Profile::smooth_polyline(&points);
    let hard = Profile::polyline(&points);
    let smooth = sweep(&strip, &road(4.0), &SweepOptions::default());
    let creased = sweep(&hard, &road(4.0), &SweepOptions::default());
    assert!(!smooth.is_empty());
    // Shared shading needs fewer vertices than a hard corner does.
    assert!(smooth.positions.len() < creased.positions.len());
    for n in &smooth.normals {
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!((length - 1.0).abs() < 1e-3);
    }
    // The ends of an open strip lean outward-up, not sideways.
    assert!(smooth.normals.iter().all(|n| n[1] > 0.5));
}

#[test]
fn keys_that_stop_short_of_the_end_hold_their_last_value() {
    let options = SweepOptions {
        scale: vec![(0.0, Vec2::ONE), (0.25, Vec2::splat(2.0))],
        tint: vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (0.25, [0.0, 1.0, 0.0, 1.0])],
        ..SweepOptions::default()
    };
    let profile = Profile::circle(1.0, 12);
    let mesh = sweep(&profile, &road(8.0), &options);
    // Past the last key the section is twice the size.
    let (lo, hi) = bounds(&mesh);
    assert!((hi.x - lo.x - 4.0).abs() < 1e-3, "{lo:?} {hi:?}");
    let last = mesh.colors.last().expect("tinted");
    assert!((last[1] - 1.0).abs() < 1e-5 && last[0].abs() < 1e-5);

    // Keys at one place jump from one value to the next.
    let stepped = SweepOptions {
        scale: vec![(0.5, Vec2::ONE), (0.5, Vec2::splat(3.0))],
        tint: vec![(0.5, [1.0; 4]), (0.5, [0.0, 0.0, 0.0, 1.0])],
        ..SweepOptions::default()
    };
    let mesh = sweep(&profile, &road(8.0), &stepped);
    let (lo, hi) = bounds(&mesh);
    assert!((hi.x - lo.x - 6.0).abs() < 1e-3);
}

#[test]
fn a_coloured_profile_is_capped_in_its_colours() {
    let red = [1.0, 0.0, 0.0, 1.0];
    let profile = Profile::polygon(&square()).with_color(red);
    let options = SweepOptions {
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    let mesh = sweep(&profile, &road(3.0), &options);
    assert_eq!(mesh.colors.len(), mesh.positions.len());
    assert!(mesh.colors.iter().all(|c| *c == red));
    // Each cap of a square is two triangles.
    let open = sweep(&profile, &road(3.0), &SweepOptions::default());
    assert_eq!(mesh.indices.len() - open.indices.len(), 4 * 3);
}

#[test]
fn a_taper_to_a_point_leaves_out_the_cap_it_cannot_show() {
    let options = SweepOptions {
        cap_start: true,
        cap_end: true,
        scale: vec![(0.0, Vec2::ONE), (1.0, Vec2::ZERO)],
        ..SweepOptions::default()
    };
    let mesh = sweep(&Profile::polygon(&square()), &road(3.0), &options);
    mesh.validate().expect("valid");
    for tri in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = tri.map(|i| mesh.positions[i as usize]);
        assert!(a != b && b != c && a != c);
    }
}

#[test]
fn caps_that_differ_at_each_end_are_triangulated_as_they_stand() {
    let a = Profile::polygon(&square());
    let sections = [
        (a.clone(), Mat4::IDENTITY),
        (a, Mat4::from_translation(Vec3::new(0.0, 0.0, 2.0))),
    ];
    let with = loft(&sections, true, true);
    let without = loft(&sections, false, false);
    assert_eq!(with.indices.len() - without.indices.len(), 4 * 3);
    let start_only = loft(&sections, true, false);
    assert_eq!(start_only.indices.len() - without.indices.len(), 2 * 3);
    let end_only = loft(&sections, false, true);
    assert_eq!(end_only.indices.len() - without.indices.len(), 2 * 3);
}

#[test]
fn lofts_with_nothing_or_mismatched_sections_are_empty() {
    assert!(loft(&[], true, true).is_empty());
    let a = Profile::polygon(&square());
    let b = Profile::circle(1.0, 8);
    assert!(
        loft(
            &[(a.clone(), Mat4::IDENTITY), (b, Mat4::IDENTITY)],
            false,
            false
        )
        .is_empty()
    );
    let c = Profile::polyline(&square());
    assert!(loft(&[(a, Mat4::IDENTITY), (c, Mat4::IDENTITY)], false, false).is_empty());
}

#[test]
fn sweeps_that_cover_no_length_are_empty() {
    let profile = Profile::circle(1.0, 8);
    let path = road(5.0);
    let options = SweepOptions {
        range: Some((2.0, 2.0)),
        ..SweepOptions::default()
    };
    assert!(sweep(&profile, &path, &options).is_empty());
    let single = Path::from_points(&[Vec3::ZERO], Vec3::Y, false);
    assert!(sweep(&profile, &single, &SweepOptions::default()).is_empty());
}

#[test]
fn a_fine_spacing_is_held_to_the_vertex_budget() {
    let profile = Profile::circle(1.0, 64);
    let path = road(4.0);
    let options = SweepOptions {
        spacing: 1.0e-7,
        ..SweepOptions::default()
    };
    let mesh = sweep(&profile, &path, &options);
    assert!(!mesh.is_empty());
    assert!(mesh.positions.len() <= renew_geom::MAX_VERTICES);
}

#[test]
fn a_path_with_more_samples_than_the_budget_is_thinned() {
    // A path of 100 000 samples swept with a profile of 100 vertices is
    // ten million vertices, more than a mesh may hold.
    let long = Path::from_points(
        &(0..100_000)
            .map(|i| Vec3::new(0.0, 0.0, i as f32 * 0.01))
            .collect::<Vec<_>>(),
        Vec3::Y,
        false,
    );
    let mesh = sweep(&Profile::circle(1.0, 100), &long, &SweepOptions::default());
    assert!(!mesh.is_empty());
    assert!(mesh.positions.len() <= renew_geom::MAX_VERTICES);
}

#[test]
fn a_dashed_sweep_stops_at_the_vertex_budget() {
    // Three dashes of 400 sections of 4001 vertices overrun the 4M
    // vertex budget; the third is left out.
    let profile = Profile::circle(1.0, 4000);
    let points: Vec<Vec3> = (0..=1200).map(|i| Vec3::new(0.0, 0.0, i as f32)).collect();
    let path = Path::from_points(&points, Vec3::Y, false);
    let mesh = sweep_dashed(&profile, &path, &SweepOptions::default(), 400.0, 0.0);
    assert!(!mesh.is_empty());
    assert!(mesh.positions.len() <= renew_geom::MAX_VERTICES);
    let (lo, hi) = bounds(&mesh);
    assert!(hi.z - lo.z < 1000.0, "{lo:?} {hi:?}");
}

#[test]
fn a_profile_that_names_missing_vertices_sweeps_to_nothing() {
    let mut broken = Profile::polyline(&[Vec2::new(-1.0, 0.0), Vec2::new(1.0, 0.0)]);
    broken.segments.push([0, 9]);
    assert!(sweep(&broken, &road(4.0), &SweepOptions::default()).is_empty());
}

#[test]
fn lofting_between_different_shapes_caps_each_end_as_it_stands() {
    let a = Profile::polygon(&square());
    let wide: Vec<Vec2> = square().iter().map(|p| Vec2::new(p.x * 3.0, p.y)).collect();
    let b = Profile::polygon(&wide);
    let sections = [
        (a, Mat4::IDENTITY),
        (b, Mat4::from_translation(Vec3::new(0.0, 0.0, 2.0))),
    ];
    let bare = loft(&sections, false, false);
    for (start, end) in [(true, false), (false, true), (true, true)] {
        let capped = loft(&sections, start, end);
        let wanted = (usize::from(start) + usize::from(end)) * 2 * 3;
        assert_eq!(capped.indices.len() - bare.indices.len(), wanted);
    }
}

#[test]
fn a_bend_tighter_than_the_profile_pinches_instead_of_folding() {
    let tight = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .step(0.1)
        .turn(1.0, 3.0)
        .build();
    let strip = Profile::ribbon(10.0);
    let mesh = sweep(&strip, &tight, &SweepOptions::default());
    mesh.validate().expect("valid");
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite()))
    );
}

#[test]
fn stations_too_close_to_have_a_direction_are_swept_square() {
    let path = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 1.0e-30),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        Vec3::Y,
        false,
    );
    let mesh = sweep(&Profile::circle(1.0, 8), &path, &SweepOptions::default());
    mesh.validate().expect("valid");
}

#[test]
fn bending_a_bare_mesh_adds_no_streams() {
    let mut beam = renew_geom::primitives::cuboid(Vec3::new(1.0, 1.0, 4.0));
    beam.normals.clear();
    beam.tangents.clear();
    let bent = bend(&beam, &road(10.0), 1.0);
    assert!(bent.normals.is_empty() && bent.tangents.is_empty());
    assert_eq!(bent.positions.len(), beam.positions.len());
}

#[test]
fn mitring_a_path_that_doubles_back_keeps_the_straight_section() {
    let there_and_back = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(0.0, 0.0, 0.0),
        ],
        Vec3::Y,
        false,
    );
    let mesh = sweep(
        &Profile::circle(1.0, 8),
        &there_and_back,
        &SweepOptions::default(),
    );
    mesh.validate().expect("valid");
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite()))
    );
}

#[test]
fn bending_carries_normals_and_tangents_and_handles_empty_paths() {
    let mut beam = renew_geom::primitives::cuboid(Vec3::new(1.0, 1.0, 4.0));
    beam.tangents = vec![[1.0, 0.0, 0.0, -1.0]; beam.positions.len()];
    let turned = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .step(0.25)
        .turn(6.0, 1.0)
        .build();
    let bent = bend(&beam, &turned, 2.0);
    bent.validate().expect("valid");
    for (n, t) in bent.normals.iter().zip(&bent.tangents) {
        let ln = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        let lt = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
        assert!((ln - 1.0).abs() < 1e-3 && (lt - 1.0).abs() < 1e-3);
        assert_eq!(t[3], -1.0);
    }
    let nothing = Path::from_frames(&[], false);
    assert_eq!(bend(&beam, &nothing, 0.0), beam);
}

#[test]
fn repeating_along_an_empty_or_flat_thing_gives_nothing() {
    let path = road(10.0);
    assert!(bend_repeated(&MeshData::default(), &path, 0.0, 10.0).is_empty());
    let flat = renew_geom::primitives::quad(Vec2::ONE);
    assert!(bend_repeated(&flat, &path, 0.0, 10.0).is_empty());
    let panel = renew_geom::primitives::cuboid(Vec3::new(1.0, 1.0, 2.0));
    let fence = bend_repeated(&panel, &path, 0.0, 10.0);
    let (lo, hi) = bounds(&fence);
    assert!((hi.z - lo.z - 10.0).abs() < 0.01, "{lo:?} {hi:?}");
}

#[test]
fn outlines_of_fewer_than_three_points_make_nothing() {
    let two = [Vec2::ZERO, Vec2::X];
    assert!(polygon(&two, &[]).is_empty());
    assert!(extrude(&two, &[], 1.0).is_empty());
    assert!(!extrude(&square(), &[], 1.0).is_empty());
}

#[test]
fn one_cap_only_is_built_at_the_end_asked_for() {
    let profile = Profile::polygon(&square());
    let path = road(3.0);
    let bare = sweep(&profile, &path, &SweepOptions::default());
    for (start, end) in [(true, false), (false, true)] {
        let options = SweepOptions {
            cap_start: start,
            cap_end: end,
            ..SweepOptions::default()
        };
        let mesh = sweep(&profile, &path, &options);
        assert_eq!(mesh.indices.len() - bare.indices.len(), 2 * 3);
        let (lo, hi) = bounds(&mesh);
        // The cap faces away from the body: its normal points along the
        // path's own direction at the end it closes.
        let z = if start { lo.z } else { hi.z };
        let sign = if start { -1.0 } else { 1.0 };
        assert!(
            mesh.positions
                .iter()
                .zip(&mesh.normals)
                .any(|(p, n)| (p[2] - z).abs() < 1e-5 && n[2] * sign > 0.99)
        );
    }
}

#[test]
fn stations_a_hair_apart_are_swept_without_a_mitre() {
    let path = Path::from_points(
        &[
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 1.0e-20),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        Vec3::Y,
        false,
    );
    let mesh = sweep(&Profile::circle(1.0, 8), &path, &SweepOptions::default());
    mesh.validate().expect("valid");
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite()))
    );
}

#[test]
fn a_closed_loop_tighter_than_its_profile_closes_up_without_folding() {
    let ring = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
        .step(0.1)
        .turn(0.5, core::f32::consts::TAU)
        .build_closed();
    let mesh = sweep(&Profile::ribbon(6.0), &ring, &SweepOptions::default());
    mesh.validate().expect("valid");
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite()))
    );
}

#[test]
fn stations_that_round_to_one_place_far_from_the_origin_are_swept_square() {
    // Sixteen million metres out, a tenth of a metre is below what a
    // float can tell apart, so neighbouring sections share a position.
    let far = 1.6e7_f32;
    let path = Path::from_points(
        &[
            Vec3::new(far, 0.0, 0.0),
            Vec3::new(far + 2.0, 0.0, 0.0),
            Vec3::new(far + 4.0, 0.0, 0.0),
        ],
        Vec3::Y,
        false,
    );
    let options = SweepOptions {
        spacing: 0.1,
        ..SweepOptions::default()
    };
    let mesh = sweep(&Profile::circle(1.0, 8), &path, &options);
    mesh.validate().expect("valid");
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.iter().all(|c| c.is_finite()))
    );
}
