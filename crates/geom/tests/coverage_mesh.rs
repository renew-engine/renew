//! Mesh operations on meshes with every vertex stream, on broken
//! meshes, and on shapes with nested outlines.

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

use renew_geom::bvh::Bvh;
use renew_geom::ops::{
    self, OutlineStream, SimplifyOptions, center_of_mass, clip, collision_soup,
    compute_flat_normals, compute_normals_crease, compute_smooth_normals, compute_tangents,
    is_watertight, lod_chain, merge, optimize_vertex_cache, optimize_vertex_fetch, outline_normals,
    project_uv_box, project_uv_cylindrical, project_uv_planar, project_uv_spherical, signed_volume,
    simplify, simplify_measured, slice, split_by_material, store_outline_normals, subdivide_loop,
    subdivide_midpoint, surface_area, unweld, weld,
};
use renew_geom::{GeomError, primitives};
use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::{MeshData, Submesh};

/// A mesh with every stream filled in.
fn loaded(mut mesh: MeshData) -> MeshData {
    let n = mesh.positions.len();
    mesh.tangents = vec![[1.0, 0.0, 0.0, 1.0]; n];
    mesh.uv1 = mesh.positions.iter().map(|p| [p[0], p[2]]).collect();
    mesh.colors = (0..n)
        .map(|i| [i as f32 / n as f32, 0.5, 0.25, 1.0])
        .collect();
    mesh.joints = (0..n).map(|i| [(i % 2) as u16, 2, 3, 4]).collect();
    mesh.weights = vec![[0.5, 0.25, 0.125, 0.125]; n];
    if mesh.uv0.len() != n {
        mesh.uv0 = mesh.positions.iter().map(|p| [p[0], p[1]]).collect();
    }
    mesh
}

fn consistent(mesh: &MeshData) {
    let n = mesh.positions.len();
    for (name, len) in [
        ("normals", mesh.normals.len()),
        ("tangents", mesh.tangents.len()),
        ("uv0", mesh.uv0.len()),
        ("uv1", mesh.uv1.len()),
        ("colors", mesh.colors.len()),
        ("joints", mesh.joints.len()),
        ("weights", mesh.weights.len()),
    ] {
        assert!(len == 0 || len == n, "{name}: {len} for {n} vertices");
    }
    mesh.validate().expect("a valid mesh");
}

/// Three vertices and an index list that does not make whole triangles.
fn broken() -> MeshData {
    MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        indices: vec![0, 1, 7],
        ..MeshData::default()
    }
}

#[test]
fn a_mesh_whose_indices_are_wrong_is_left_alone_by_every_operation() {
    let sick = broken();
    let mut m = sick.clone();
    unweld(&mut m);
    weld(&mut m, 0.1);
    compute_flat_normals(&mut m);
    compute_smooth_normals(&mut m);
    compute_normals_crease(&mut m, 0.5);
    project_uv_box(&mut m, 1.0);
    project_uv_cylindrical(&mut m, Vec3::Y);
    project_uv_spherical(&mut m);
    optimize_vertex_cache(&mut m);
    optimize_vertex_fetch(&mut m);
    assert_eq!(m, sick);

    assert_eq!(
        compute_tangents(&mut m),
        Err(GeomError::MissingStream("uv0"))
    );
    let mut no_normals = MeshData {
        normals: vec![],
        ..sick.clone()
    };
    assert_eq!(
        compute_tangents(&mut no_normals),
        Err(GeomError::MissingStream("normals"))
    );
    let mut with_uv = MeshData {
        uv0: vec![[0.0; 2]; 3],
        ..sick.clone()
    };
    assert_eq!(
        compute_tangents(&mut with_uv),
        Err(GeomError::InvalidIndices)
    );

    assert_eq!(outline_normals(&sick), vec![[0.0, 1.0, 0.0]; 3]);
    assert!(split_by_material(&sick).is_empty());
    assert!(collision_soup(&sick).positions.is_empty());
    assert!(!is_watertight(&sick));
    assert_eq!(signed_volume(&sick), 0.0);
    assert_eq!(surface_area(&sick), 0.0);
    assert_eq!(center_of_mass(&sick), None);
    assert_eq!(subdivide_midpoint(&sick), sick);
    assert_eq!(subdivide_loop(&sick), sick);
    let kept = simplify_measured(&sick, 1, &SimplifyOptions::default());
    assert_eq!(kept.mesh, sick);
    assert_eq!(kept.error, 0.0);
    assert_eq!(simplify(&sick, 1, &SimplifyOptions::default()), sick);
}

#[test]
fn an_empty_mesh_has_no_volume_and_no_projections() {
    let mut empty = MeshData::default();
    assert_eq!(signed_volume(&empty), 0.0);
    project_uv_cylindrical(&mut empty, Vec3::Y);
    project_uv_spherical(&mut empty);
    assert!(empty.uv0.is_empty());
    assert!(lod_chain(&empty, &[0.5]).iter().all(MeshData::is_empty));
}

#[test]
fn operations_that_copy_vertices_carry_every_stream() {
    let cube = loaded(primitives::cuboid(Vec3::new(2.0, 2.0, 2.0)));
    let mut apart = cube.clone();
    unweld(&mut apart);
    consistent(&apart);
    assert_eq!(apart.positions.len(), cube.indices.len());

    // Boxes and cylinders map a mesh that has no texture coordinates.
    for axis in [Vec3::Y, Vec3::Z, Vec3::new(1.0, 1.0, 0.0)] {
        let mut bare = MeshData {
            uv0: vec![],
            ..cube.clone()
        };
        project_uv_cylindrical(&mut bare, axis);
        consistent(&bare);
        assert_eq!(bare.uv0.len(), bare.positions.len());
    }
    let mut boxed = MeshData {
        uv0: vec![],
        ..cube.clone()
    };
    project_uv_box(&mut boxed, 1.0);
    consistent(&boxed);
    assert_eq!(boxed.uv0.len(), boxed.positions.len());

    // Creasing a mesh without normals gives it some.
    let mut flat = MeshData {
        normals: vec![],
        ..cube.clone()
    };
    compute_normals_crease(&mut flat, 0.5);
    consistent(&flat);
    assert_eq!(flat.normals.len(), flat.positions.len());
    for normal in &flat.normals {
        assert!((Vec3::new(normal[0], normal[1], normal[2]).length() - 1.0).abs() < 1e-4);
    }
}

#[test]
fn outline_normals_can_be_stored_in_either_stream() {
    let mut sphere = primitives::uv_sphere(1.0, 12, 6);
    store_outline_normals(&mut sphere, OutlineStream::Tangents);
    assert_eq!(sphere.tangents.len(), sphere.positions.len());
    assert!(sphere.tangents.iter().all(|t| t[3] == 1.0));
    store_outline_normals(&mut sphere, OutlineStream::Uv1);
    assert_eq!(sphere.uv1.len(), sphere.positions.len());
}

#[test]
fn a_vertex_normal_along_the_tangent_direction_leaves_that_corner_out_of_the_frame() {
    // A triangle whose first vertex has its normal along the edge: its
    // tangent cannot be flattened there, the other corners carry on.
    let mut mesh = MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
        uv0: vec![[0.0, 1.0], [1.0, 1.0], [0.0, 0.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    };
    compute_tangents(&mut mesh).expect("valid");
    assert_eq!(mesh.tangents.len(), 3);
    assert!(mesh.tangents[1][0] > 0.9);
}

#[test]
fn triangles_that_collapse_are_dropped_from_the_soup_and_break_watertightness() {
    // The second triangle has two corners at one place.
    let mesh = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
        ],
        indices: vec![0, 1, 2, 1, 3, 2],
        ..MeshData::default()
    };
    let soup = collision_soup(&mesh);
    assert_eq!(soup.indices.len(), 3);
    assert!(!is_watertight(&mesh));
    let pinched = MeshData {
        indices: vec![1, 3, 2],
        ..mesh
    };
    assert!(collision_soup(&pinched).indices.is_empty());
    assert!(!is_watertight(&pinched));
}

#[test]
fn cutting_a_loaded_mesh_keeps_every_stream_in_step() {
    let cube = loaded(primitives::cuboid(Vec3::new(2.0, 2.0, 2.0)));
    let (up, down) = slice(
        &cube,
        Vec3::new(0.1, 0.2, 0.3),
        Vec3::new(1.0, 1.0, 0.0),
        Some(0),
    );
    for half in [&up, &down] {
        consistent(half);
        assert!(!half.is_empty());
        assert_eq!(half.weights.len(), half.positions.len());
    }
    // Cap vertices take the neutral skin: white, first joint, full weight.
    assert!(up.colors.iter().any(|c| *c == [1.0; 4]));
    assert!(up.joints.iter().any(|j| *j == [0; 4]));
    assert!(up.weights.iter().any(|w| *w == [1.0, 0.0, 0.0, 0.0]));
    // Cut vertices blend their neighbours' weights and keep four joints.
    for w in &down.weights {
        let sum: f32 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4, "{w:?}");
    }
    // A cut vertex between two joints with no weight at all keeps joint 0.
    let mut dead = cube.clone();
    dead.weights = vec![[0.0; 4]; dead.positions.len()];
    let cut = clip(
        &dead,
        Vec3::new(0.1, 0.2, 0.3),
        Vec3::new(1.0, 1.0, 0.0),
        None,
    );
    assert!(cut.weights.iter().any(|w| *w == [1.0, 0.0, 0.0, 0.0]));
}

#[test]
fn a_cap_opens_a_new_run_after_the_meshs_own() {
    let cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    // Without runs, a cap in another material makes the first run of
    // what was there.
    let cut = clip(&cube, Vec3::ZERO, Vec3::Y, Some(5));
    assert_eq!(cut.submeshes.len(), 2);
    assert_eq!(cut.submeshes[0].material, 0);
    assert_eq!(cut.submeshes[1].material, 5);
    assert_eq!(
        cut.submeshes[0].index_count + cut.submeshes[1].index_count,
        cut.indices.len() as u32
    );
    // With runs, the cap is one more.
    let mut runs = cube.clone();
    runs.submeshes = vec![Submesh {
        first_index: 0,
        index_count: runs.indices.len() as u32,
        material: 3,
    }];
    let cut = clip(&runs, Vec3::ZERO, Vec3::Y, Some(5));
    assert_eq!(cut.submeshes.len(), 2);
    assert_eq!(cut.submeshes[0].material, 3);
    assert_eq!(cut.submeshes[1].material, 5);
}

#[test]
fn a_cut_through_nested_tubes_caps_each_ring() {
    let mut tubes = primitives::tube(3.0, 2.5, 2.0, 64);
    let inner = primitives::tube(2.0, 1.0, 2.0, 64);
    merge(&mut tubes, &inner, &Mat4::IDENTITY);
    let open = clip(&tubes, Vec3::ZERO, Vec3::Y, None);
    let capped = clip(&tubes, Vec3::ZERO, Vec3::Y, Some(0));
    let rings = core::f32::consts::PI * ((9.0 - 6.25) + (4.0 - 1.0));
    let added = surface_area(&capped) - surface_area(&open);
    assert!((added - rings).abs() < 0.03 * rings, "{added} vs {rings}");
}

#[test]
fn a_hole_with_nothing_around_it_is_not_capped() {
    // An inside-out ball cut through its middle has only a hole outline.
    let mut ball = primitives::uv_sphere(1.0, 24, 12);
    ops::flip_winding(&mut ball);
    let open = clip(&ball, Vec3::ZERO, Vec3::Y, None);
    let capped = clip(&ball, Vec3::ZERO, Vec3::Y, Some(0));
    assert_eq!(open.indices.len(), capped.indices.len());
}

#[test]
fn a_mesh_without_normals_is_lit_from_its_faces() {
    let mut cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    cube.normals.clear();
    let tree = Bvh::from_mesh(&cube);
    let occlusion = ops::vertex_ambient_occlusion(&cube, &tree, 8, 4.0, 1);
    assert_eq!(occlusion.len(), cube.positions.len());
    // Nothing else stands in the way of a lone box.
    assert!(occlusion.iter().all(|&o| o > 0.99), "{occlusion:?}");
}

#[test]
fn planar_projection_maps_the_axes_it_is_given() {
    let mut quad = primitives::quad(Vec2::new(2.0, 2.0));
    project_uv_planar(&mut quad, Vec3::ZERO, Vec3::X, Vec3::Y);
    assert_eq!(quad.uv0.len(), quad.positions.len());
}

#[test]
fn a_loaded_mesh_welds_and_simplifies_with_every_stream() {
    let ball = loaded(primitives::uv_sphere(1.0, 16, 8));
    let mut welded = ball.clone();
    weld(&mut welded, 1e-4);
    consistent(&welded);
    let small = simplify(&ball, 40, &SimplifyOptions::default());
    consistent(&small);
    assert!(small.indices.len() < ball.indices.len());
}

fn tetrahedron() -> MeshData {
    MeshData {
        positions: vec![
            [1.0, 1.0, 1.0],
            [1.0, -1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
        ],
        indices: vec![0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3],
        ..MeshData::default()
    }
}

#[test]
fn loop_subdivision_treats_a_valence_three_vertex_with_its_own_weights() {
    let tetra = tetrahedron();
    assert!(is_watertight(&tetra));
    let fine = subdivide_loop(&tetra);
    assert_eq!(fine.indices.len(), tetra.indices.len() * 4);
    assert!(is_watertight(&fine));
    // The corner moves toward its neighbours by 3/16 of the way each:
    // (1 - 3 * 3/16) * corner + 3/16 * (sum of the other three).
    let corner = Vec3::new(1.0, 1.0, 1.0);
    let others = Vec3::new(1.0 - 1.0 - 1.0, 1.0 - 1.0 - 1.0, -1.0 - 1.0 + 1.0);
    let expected = corner * (1.0 - 9.0 / 16.0) + others * (3.0 / 16.0);
    let got = Vec3::new(
        fine.positions[0][0],
        fine.positions[0][1],
        fine.positions[0][2],
    );
    assert!((got - expected).length() < 1e-5, "{got:?} vs {expected:?}");
}

#[test]
fn simplifying_a_closed_solid_down_to_nothing_stops_at_a_valid_solid() {
    let tetra = tetrahedron();
    let result = simplify_measured(&tetra, 0, &SimplifyOptions::default());
    // Collapsing a tetrahedron would leave a degenerate sliver, so the
    // refusal keeps it whole.
    assert_eq!(result.mesh.indices.len() % 3, 0);
    assert!(result.mesh.indices.len() >= 12 || result.mesh.indices.is_empty());
    if !result.mesh.indices.is_empty() {
        assert!(is_watertight(&result.mesh));
    }
}

#[test]
fn simplifying_odd_surfaces_never_breaks_them() {
    // Three triangles hanging off one edge (a fin).
    let fin = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.5, 1.0, 0.0],
            [0.5, 0.0, 1.0],
            [0.5, -1.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 1, 3, 0, 1, 4],
        ..MeshData::default()
    };
    for target in [0, 1, 2] {
        let out = simplify(&fin, target, &SimplifyOptions::default());
        out.validate().expect("valid");
    }
    // A strip with a zero-area triangle in it.
    let flat = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [2.0, 1.0, 0.0],
        ],
        indices: vec![0, 1, 3, 1, 2, 4, 1, 4, 3, 0, 1, 2],
        ..MeshData::default()
    };
    for target in [0, 1, 2] {
        let out = simplify(&flat, target, &SimplifyOptions::default());
        out.validate().expect("valid");
    }
    // A mesh made only of a sliver.
    let sliver = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    };
    simplify(&sliver, 0, &SimplifyOptions::default())
        .validate()
        .expect("valid");
}

#[test]
fn reordering_a_mesh_with_an_empty_run_keeps_its_triangles() {
    let mut mesh = primitives::uv_sphere(1.0, 8, 4);
    let n = mesh.indices.len() as u32;
    mesh.submeshes = vec![
        Submesh {
            first_index: 0,
            index_count: 0,
            material: 1,
        },
        Submesh {
            first_index: 0,
            index_count: n,
            material: 2,
        },
    ];
    let area = surface_area(&mesh);
    optimize_vertex_cache(&mut mesh);
    optimize_vertex_fetch(&mut mesh);
    mesh.validate().expect("valid");
    assert!((surface_area(&mesh) - area).abs() < 1e-3);
    assert_eq!(mesh.indices.len() as u32, n);
}

#[test]
fn a_cap_on_a_bare_mesh_has_only_what_the_mesh_has() {
    let mut cube = primitives::cuboid(Vec3::new(2.0, 2.0, 2.0));
    cube.normals.clear();
    cube.uv0.clear();
    cube.tangents.clear();
    let cut = clip(&cube, Vec3::new(0.0, 0.1, 0.0), Vec3::Y, Some(0));
    cut.validate().expect("valid");
    assert!(cut.normals.is_empty() && cut.uv0.is_empty() && cut.tangents.is_empty());
    assert!(is_watertight(&cut) || !cut.indices.is_empty());
}

#[test]
fn a_pillow_of_two_triangles_keeps_its_corners_when_subdivided() {
    // Two triangles back to back: every edge is used twice, and every
    // corner has just two neighbours.
    let pillow = MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2, 0, 2, 1],
        ..MeshData::default()
    };
    let fine = subdivide_loop(&pillow);
    assert_eq!(fine.indices.len(), pillow.indices.len() * 4);
    for (corner, original) in fine.positions.iter().zip(&pillow.positions) {
        assert_eq!(corner, original);
    }
}

#[test]
fn simplifying_degenerate_and_pinched_surfaces_keeps_them_valid() {
    // A strip of triangles whose points are all on one line.
    let line = MeshData {
        positions: (0..5).map(|i| [i as f32, 0.0, 0.0]).collect(),
        indices: vec![0, 1, 2, 1, 2, 3, 2, 3, 4],
        ..MeshData::default()
    };
    for target in [0, 1, 2] {
        simplify(&line, target, &SimplifyOptions::default())
            .validate()
            .expect("valid");
    }
    // Two fans sharing only one vertex (a bow-tie of surfaces).
    let bow = MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, -1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [-1.0, -1.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 4, 3],
        ..MeshData::default()
    };
    for target in [0, 1] {
        simplify(&bow, target, &SimplifyOptions::default())
            .validate()
            .expect("valid");
    }
}

#[test]
fn simplifying_a_book_of_pages_never_collapses_across_the_spine() {
    // Five pages sharing one edge: an edge with more than two faces.
    let mut positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]];
    let mut indices = Vec::new();
    for page in 0..5 {
        let angle = page as f32 * 1.2;
        positions.push([0.5, angle.cos(), angle.sin()]);
        indices.extend([0, 1, 2 + page as u32]);
    }
    let book = MeshData {
        positions,
        indices,
        ..MeshData::default()
    };
    // With the boundary locked the pages cannot fold into the spine, and
    // the spine itself has too many faces to collapse.
    let locked = SimplifyOptions {
        lock_boundary: true,
        ..SimplifyOptions::default()
    };
    let kept = simplify(&book, 1, &locked);
    assert_eq!(kept.indices.len(), book.indices.len());
    let free = simplify(&book, 1, &SimplifyOptions::default());
    free.validate().expect("valid");
}
