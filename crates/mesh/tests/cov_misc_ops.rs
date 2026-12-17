#![allow(clippy::assert_is_empty)]
//! Mesh operations: welding, vertex removal, tangents and the soup
//! conversion, on the cases the other suites leave out.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use renew_mesh::ops::{Normals, SoupOptions, UpAxis};
use renew_mesh::{Mesh, MeshData};

fn triangle() -> MeshData {
    MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    }
}

/// Two vertices that agree in every stream merge; one that differs in a
/// single stream does not, whichever stream it is.
#[test]
fn weld_compares_every_stream() {
    let mut mesh = MeshData {
        positions: vec![[0.0; 3]; 4],
        normals: vec![[0.0, 1.0, 0.0]; 4],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
        uv0: vec![[0.5, 0.5]; 4],
        uv1: vec![[0.25, 0.25]; 4],
        colors: vec![[1.0; 4]; 4],
        joints: vec![[1, 0, 0, 0]; 4],
        weights: vec![[1.0, 0.0, 0.0, 0.0]; 4],
        indices: vec![0, 1, 2, 3, 2, 1],
        ..MeshData::default()
    };
    mesh.uv1[2] = [0.75, 0.25];
    mesh.joints[3] = [2, 0, 0, 0];
    let remap = mesh.weld();
    assert_eq!(remap, vec![0, 0, 1, 2]);
    assert_eq!(mesh.positions.len(), 3);
    assert_eq!(mesh.uv1, vec![[0.25, 0.25], [0.75, 0.25], [0.25, 0.25]]);
    assert_eq!(mesh.joints[2], [2, 0, 0, 0]);
    assert_eq!(mesh.indices, vec![0, 0, 1, 2, 1, 0]);

    let mut colours = MeshData {
        positions: vec![[0.0; 3]; 2],
        colors: vec![[1.0; 4], [1.0, 1.0, 1.0, 0.5]],
        weights: vec![[1.0, 0.0, 0.0, 0.0], [0.5, 0.5, 0.0, 0.0]],
        joints: vec![[0; 4]; 2],
        ..MeshData::default()
    };
    assert_eq!(
        colours.weld(),
        vec![0, 1],
        "alpha and weights tell them apart"
    );
    colours.colors[1] = [1.0; 4];
    assert_eq!(colours.weld(), vec![0, 1], "weights alone tell them apart");
}

/// An index that names no vertex is left as it is by a weld.
#[test]
fn weld_leaves_an_out_of_range_index_alone() {
    let mut mesh = triangle();
    mesh.indices = vec![0, 1, 9];
    let remap = mesh.weld();
    assert_eq!(remap, vec![0, 1, 2]);
    assert_eq!(mesh.indices, vec![0, 1, 9]);
}

/// Two position triples whose 64-bit FNV-1a hashes over their float bits
/// are equal (found by an offline birthday search over small bit patterns)
/// while their contents differ, so the weld's chain walk has to compare
/// rather than merge.
fn colliding_pair() -> ([f32; 3], [f32; 3]) {
    (
        [0, 934, 0].map(f32::from_bits),
        [1, 0, 861_535].map(f32::from_bits),
    )
}

/// Two vertices with the same hash but different contents stay two
/// vertices, and a third equal to the second still merges with it.
#[test]
fn weld_does_not_merge_on_a_hash_collision() {
    let (a, b) = colliding_pair();
    assert_ne!(
        a.map(f32::to_bits),
        b.map(f32::to_bits),
        "the pair differs in content"
    );
    let mut mesh = MeshData {
        positions: vec![a, b, b],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    };
    let remap = mesh.weld();
    assert_eq!(remap, vec![0, 1, 1]);
    assert_eq!(mesh.positions.len(), 2);
    assert_eq!(mesh.indices, vec![0, 1, 1]);
}

/// Removing unused vertices keeps an index that names nothing as it is.
#[test]
fn removing_unused_vertices_leaves_an_out_of_range_index() {
    let mut mesh = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 0.0, 0.0]],
        indices: vec![1, 3, 77],
        ..MeshData::default()
    };
    let kept = mesh.remove_unused_vertices().expect("two are unused");
    assert_eq!(kept, vec![1, 3]);
    assert_eq!(mesh.positions, vec![[1.0, 0.0, 0.0], [3.0, 0.0, 0.0]]);
    assert_eq!(mesh.indices, vec![0, 1, 77]);
    assert_eq!(
        mesh.remove_unused_vertices(),
        None,
        "nothing left to remove"
    );
}

/// Tangents need normals and texture coordinates; without them nothing
/// changes and the answer says so.
#[test]
fn tangents_refuse_a_mesh_without_normals_or_uvs() {
    let mut mesh = triangle();
    assert!(!mesh.compute_tangents());
    assert!(mesh.tangents.is_empty());
    mesh.normals = vec![[0.0, 0.0, 1.0]; 3];
    assert!(!mesh.compute_tangents(), "still no uv0");
}

/// A normal along X with texture coordinates that give no direction
/// still gets a unit tangent at right angles to it.
#[test]
fn a_degenerate_uv_triangle_gets_a_perpendicular_tangent() {
    let mut mesh = triangle();
    mesh.normals = vec![[1.0, 0.0, 0.0]; 3];
    mesh.uv0 = vec![[0.0; 2]; 3];
    assert!(mesh.compute_tangents());
    for tangent in &mesh.tangents {
        assert_eq!(*tangent, [0.0, 0.0, -1.0, 1.0]);
    }
}

/// Texture coordinates so close together that the derivation overflows
/// are skipped rather than poisoning the tangent with infinity.
#[test]
fn an_overflowing_uv_derivation_is_skipped() {
    let mut mesh = triangle();
    mesh.normals = vec![[0.0, 0.0, 1.0]; 3];
    mesh.uv0 = vec![[0.0, 0.0], [1e-20, 0.0], [0.0, 1e-20]];
    assert!(mesh.compute_tangents());
    for tangent in &mesh.tangents {
        assert!(tangent.iter().all(|v| v.is_finite()));
        let length = (tangent[0].powi(2) + tangent[1].powi(2) + tangent[2].powi(2)).sqrt();
        assert!((length - 1.0).abs() < 1e-5);
        assert!(tangent[2].abs() < 1e-6, "perpendicular to +Z");
    }
}

fn soup(face_normals: Vec<[f32; 3]>) -> Mesh {
    Mesh {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        face_normals,
        ..Mesh::default()
    }
}

/// A face normal is used for each corner; one with no direction is
/// replaced by the normal the winding implies.
#[test]
fn face_normals_become_vertex_normals() {
    let stated = soup(vec![[0.0, 0.0, 2.0]]).to_mesh_data();
    assert_eq!(stated.normals, vec![[0.0, 0.0, 1.0]; 3]);
    let wound = soup(vec![[0.0, 0.0, 0.0]]).to_mesh_data();
    assert_eq!(wound.normals, vec![[0.0, 0.0, 1.0]; 3]);
    let turned = soup(vec![[0.0, 1.0, 0.0]]).to_mesh_data_with(&SoupOptions {
        up: UpAxis::Z,
        ..SoupOptions::default()
    });
    assert_eq!(turned.normals, vec![[0.0, 0.0, -1.0]; 3]);
    assert_eq!(turned.positions[2], [0.0, 0.0, -1.0]);
}

/// Texture coordinates are passed through, flipped only on request, and
/// normals the file lacked are made as asked.
#[test]
fn soup_conversion_options() {
    let mut mesh = soup(Vec::new());
    mesh.corner_texcoords = vec![[0.0, 0.25], [1.0, 0.25], [0.0, 1.0]];
    let kept = mesh.to_mesh_data_with(&SoupOptions {
        normals: Normals::Keep,
        ..SoupOptions::default()
    });
    assert!(kept.normals.is_empty());
    assert_eq!(kept.uv0[0], [0.0, 0.25]);
    let flipped = mesh.to_mesh_data_with(&SoupOptions {
        flip_v: true,
        normals: Normals::Flat,
        tangents: true,
        scale: 2.0,
        ..SoupOptions::default()
    });
    assert_eq!(flipped.uv0[0], [0.0, 0.75]);
    assert_eq!(flipped.positions[1], [2.0, 0.0, 0.0]);
    assert_eq!(flipped.normals, vec![[0.0, 0.0, 1.0]; 3]);
    assert_eq!(flipped.tangents.len(), 3);

    let mut stated = soup(Vec::new());
    stated.corner_normals = vec![[0.0, 0.0, 3.0], [0.0; 3], [0.0, 0.0, 1.0]];
    let converted = stated.to_mesh_data();
    assert_eq!(
        converted.normals,
        vec![[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        "a normal with no direction becomes +Y"
    );
}
