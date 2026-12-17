//! Smaller behaviours of the readers, the blob writer and the shared
//! error and data types that the per-format suites do not reach.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use renew_mesh::format::Format;
use renew_mesh::gltf::{self, GltfError, ImageBytes};
use renew_mesh::{Mesh, MeshData, MeshDataError, MeshError, Shape, Submesh, blob, obj, ply, stl};

// ---- MeshData ----------------------------------------------------------

fn one_triangle() -> MeshData {
    MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    }
}

#[test]
fn mesh_data_counts_and_runs() {
    let mut mesh = one_triangle();
    assert_eq!(mesh.vertex_count(), 3);
    assert_eq!(mesh.triangle_count(), 1);
    assert_eq!(
        mesh.runs(),
        vec![Submesh {
            first_index: 0,
            index_count: 3,
            material: 0
        }]
    );
    assert_eq!(mesh.runs_iter().count(), 1);
    mesh.submeshes = vec![Submesh {
        first_index: 0,
        index_count: 3,
        material: 4,
    }];
    assert_eq!(mesh.runs_iter().next().map(|run| run.material), Some(4));
}

#[test]
fn validation_names_the_rule_broken_and_says_it_in_words() {
    let mut skin = one_triangle();
    skin.joints = vec![[0; 4]; 3];
    let error = skin.validate().unwrap_err();
    assert_eq!(error, MeshDataError::SkinStreamsDisagree);
    assert_eq!(
        error.to_string(),
        "joints and weights must both be present or both be absent"
    );

    let mut odd = one_triangle();
    odd.indices.push(0);
    let error = odd.validate().unwrap_err();
    assert_eq!(error, MeshDataError::IndexCount(4));
    assert_eq!(error.to_string(), "4 indices do not make whole triangles");

    let mut short = one_triangle();
    short.uv0 = vec![[0.0; 2]; 2];
    let error = short.validate().unwrap_err();
    assert_eq!(
        error.to_string(),
        "vertex stream `uv0` holds 2 entries where the mesh has 3 vertices"
    );

    let mut wild = one_triangle();
    wild.indices[2] = 9;
    let error = wild.validate().unwrap_err();
    assert_eq!(error.to_string(), "index 9 at position 2 names no vertex");

    let mut run = one_triangle();
    run.submeshes = vec![Submesh {
        first_index: 0,
        index_count: 6,
        material: 0,
    }];
    let error = run.validate().unwrap_err();
    assert_eq!(
        error.to_string(),
        "submesh 0 does not cover whole triangles inside the index list"
    );
}

// ---- accessor shapes ---------------------------------------------------

#[test]
fn shape_names_map_to_shapes_and_matrices_are_refused() {
    assert_eq!(Shape::from_name("VEC4").unwrap(), Shape::Vec4);
    assert_eq!(Shape::from_name("VEC3").unwrap(), Shape::Vec3);
    assert!(Shape::from_name("MAT4").is_err());
    assert!(Shape::from_name("vec4").is_err());
}

// ---- format dispatch ---------------------------------------------------

const A_PLY: &str = "ply\nformat ascii 1.0\nelement vertex 3\n\
                     property float x\nproperty float y\nproperty float z\n\
                     element face 1\nproperty list uchar int vertex_indices\n\
                     end_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
const A_GLTF: &str = r#"{"asset":{"version":"2.0"},"materials":[{"name":"brass"}]}"#;

#[test]
fn format_reads_ply_and_answers_tables_only_for_documents() {
    let mesh = Format::Ply
        .read(A_PLY.as_bytes())
        .expect("ply has a reader")
        .expect("the file reads");
    assert_eq!(mesh.positions.len(), 3);
    assert!(
        Format::Ply
            .tables(A_PLY.as_bytes(), ImageBytes::Kept)
            .is_none()
    );
    for format in [Format::Obj, Format::Mtl, Format::Stl, Format::Blob] {
        assert!(format.tables(b"", ImageBytes::Counted).is_none());
    }
    for format in [Format::Gltf, Format::Glb] {
        let refusal = format
            .tables(b"not a document", ImageBytes::Counted)
            .expect("documents answer")
            .unwrap_err();
        assert!(matches!(refusal, MeshError::Gltf(_)));
    }
    let tables = Format::Gltf
        .tables(A_GLTF.as_bytes(), ImageBytes::Kept)
        .expect("documents answer")
        .expect("the document reads");
    assert_eq!(tables.materials[0].name.as_deref(), Some("brass"));
}

#[test]
fn an_import_over_its_limit_is_named_and_described() {
    let error = GltfError::OverLimit {
        what: "imported data",
        needed: 900,
        limit: 512,
    };
    assert_eq!(error.name(), "OverLimit");
    assert_eq!(
        error.to_string(),
        "the import would hold 900 bytes of imported data, past the limit of 512 it was given"
    );
    let _ = gltf::looks_like(b"{}");
}

// ---- blob --------------------------------------------------------------

fn blob_triangle() -> Mesh {
    Mesh {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        ..Mesh::default()
    }
}

#[test]
fn a_blob_refuses_a_non_finite_texture_coordinate() {
    let mut mesh = blob_triangle();
    mesh.corner_texcoords = vec![[0.0, 0.0], [f32::NAN, 0.0], [0.0, 1.0]];
    match blob::try_write(&mesh) {
        Err(MeshError::NotFinite { field, index }) => {
            assert_eq!(field, "corner texture coordinate");
            assert_eq!(index, 1);
        }
        other => panic!("expected NotFinite, got {other:?}"),
    }
}

/// In a build with assertions, a mesh that breaks the contract stops the
/// writer at the rule it broke.
#[cfg(debug_assertions)]
#[test]
fn writing_a_mesh_that_breaks_the_contract_asserts_the_rule() {
    fn message(mesh: &Mesh) -> String {
        let outcome = std::panic::catch_unwind(|| blob::write(mesh));
        match outcome {
            Ok(_) => panic!("the contract was broken and nothing stopped it"),
            Err(payload) => payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_default(),
        }
    }
    assert!(message(&Mesh::default()).contains("whole triangles and at least one"));

    let mut normals = blob_triangle();
    normals.face_normals = vec![[0.0, 0.0, 1.0]; 2];
    assert!(message(&normals).contains("a face normal per triangle or none"));

    let mut corners = blob_triangle();
    corners.corner_normals = vec![[0.0, 0.0, 1.0]; 2];
    assert!(message(&corners).contains("a normal per corner or none"));

    let mut uvs = blob_triangle();
    uvs.corner_texcoords = vec![[0.0, 0.0]; 2];
    assert!(message(&uvs).contains("a coordinate per corner or none"));

    let mut wild = blob_triangle();
    wild.positions[1][0] = f32::INFINITY;
    assert!(message(&wild).contains("every float in a mesh is finite"));
}

/// Without assertions the same meshes write no bytes at all.
#[cfg(not(debug_assertions))]
#[test]
fn writing_a_mesh_that_breaks_the_contract_writes_nothing() {
    assert!(blob::write(&Mesh::default()).is_empty());
}

// ---- OBJ ---------------------------------------------------------------

#[test]
fn consecutive_faces_of_one_material_share_a_run() {
    let text = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\n\
                usemtl red\nf 1 2 3\nf 2 4 3\nusemtl blue\nf 1 2 4\n";
    let (mesh, names) = obj::read_mesh_data(text.as_bytes()).expect("reads");
    assert_eq!(names, vec!["red".to_owned(), "blue".to_owned()]);
    assert_eq!(
        mesh.submeshes,
        vec![
            Submesh {
                first_index: 0,
                index_count: 6,
                material: 0
            },
            Submesh {
                first_index: 6,
                index_count: 3,
                material: 1
            },
        ]
    );
}

// ---- STL ---------------------------------------------------------------

#[test]
fn a_text_stl_cut_off_after_its_first_word_is_refused_by_name() {
    match stl::read(b"solid cut") {
        Err(MeshError::ExpectedKeyword { .. } | MeshError::NoGeometry) => {}
        other => panic!("expected a refusal naming what was wanted, got {other:?}"),
    }
}

// ---- PLY ---------------------------------------------------------------

fn ply_ascii(vertex_extra: &str, vertex_rows: &[&str], faces: &[&str]) -> String {
    let mut out = format!(
        "ply\nformat ascii 1.0\nelement vertex {}\n\
         property float x\nproperty float y\nproperty float z\n{vertex_extra}\
         element face {}\nproperty list uchar int extra\n\
         property list uchar int vertex_indices\n\
         element edge 1\nproperty int a\nproperty int b\nend_header\n",
        vertex_rows.len(),
        faces.len()
    );
    for row in vertex_rows {
        out.push_str(row);
        out.push('\n');
    }
    for face in faces {
        out.push_str(face);
        out.push('\n');
    }
    out.push_str("0 1\n");
    out
}

#[test]
fn ply_streams_survive_extra_lists_and_unused_elements() {
    let text = ply_ascii(
        "property list uchar int tags\nproperty float nx\nproperty float ny\nproperty float nz\n\
         property float s\nproperty float t\n\
         property uchar red\nproperty uchar green\nproperty uchar blue\nproperty uchar alpha\n",
        &[
            "0 0 0 1 9 0 0 2 0.25 0.75 255 0 0 128",
            "1 0 0 0 0 0 2 0.5 0.5 0 255 0 255",
            "0 1 0 2 5 6 0 0 3 0 0 0 0 255 0",
        ],
        &["1 7 3 0 1 2"],
    );
    let mesh = ply::read_mesh_data(text.as_bytes()).expect("reads");
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert_eq!(mesh.normals[0], [0.0, 0.0, 1.0]);
    assert_eq!(mesh.normals[1], [0.0, 0.0, 1.0], "a normal is made unit");
    assert_eq!(
        mesh.uv0[0],
        [0.25, 0.25],
        "v is flipped to a top-left origin"
    );
    let colour = mesh.colors[0];
    assert!((colour[0] - 1.0).abs() < 1e-6, "a full channel stays full");
    assert_eq!(colour[1], 0.0);
    assert!((colour[3] - 128.0 / 255.0).abs() < 1e-6, "alpha is linear");
    assert_eq!(mesh.colors[1][3], 1.0);
}

#[test]
fn ply_colours_are_fractions_of_their_type() {
    let wide = ply_ascii(
        "property ushort red\nproperty ushort green\nproperty ushort blue\n",
        &["0 0 0 65535 0 0", "1 0 0 0 65535 0", "0 1 0 0 0 65535"],
        &["0 3 0 1 2"],
    );
    let mesh = ply::read_mesh_data(wide.as_bytes()).expect("reads");
    assert!((mesh.colors[0][0] - 1.0).abs() < 1e-6);
    assert_eq!(mesh.colors[0][3], 1.0, "no alpha means opaque");

    let float = ply_ascii(
        "property float red\nproperty float green\nproperty float blue\nproperty float alpha\n",
        &["0 0 0 0.5 0 0 0.25", "1 0 0 0 0.5 0 1", "0 1 0 0 0 2 1"],
        &["0 3 0 1 2"],
    );
    let mesh = ply::read_mesh_data(float.as_bytes()).expect("reads");
    assert_eq!(mesh.colors[0], [0.5, 0.0, 0.0, 0.25]);
    assert_eq!(mesh.colors[2][2], 1.0, "a float channel is clamped to one");
}

#[test]
fn a_z_up_ply_is_turned_to_y_up() {
    let text = ply_ascii("", &["0 0 0", "1 0 0", "0 0 1"], &["0 3 0 1 2"]);
    let turned = ply::read_mesh_data_with(
        text.as_bytes(),
        &renew_mesh::ops::SoupOptions {
            up: renew_mesh::ops::UpAxis::Z,
            ..renew_mesh::ops::SoupOptions::default()
        },
    )
    .expect("reads");
    assert_eq!(turned.positions[2], [0.0, 1.0, 0.0]);
    assert_eq!(turned.normals.len(), 3);
}

#[test]
fn a_two_corner_face_is_not_a_face_and_no_faces_is_no_geometry() {
    let line = ply_ascii("", &["0 0 0", "1 0 0", "0 1 0"], &["0 2 0 1"]);
    assert_eq!(
        ply::read_mesh_data(line.as_bytes()).unwrap_err(),
        MeshError::NotAFace {
            face: 0,
            corners: 2
        }
    );
    let none = ply_ascii("", &["0 0 0", "1 0 0", "0 1 0"], &[]);
    assert_eq!(
        ply::read_mesh_data(none.as_bytes()).unwrap_err(),
        MeshError::NoGeometry
    );
}

#[test]
fn a_binary_ply_skips_what_it_does_not_use() {
    let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\n\
                      property float x\nproperty float y\nproperty float z\n\
                      element face 1\nproperty list uchar int extra\n\
                      property list uchar int vertex_indices\n\
                      element edge 1\nproperty int a\nproperty int b\nend_header\n"
        .to_vec();
    for vertex in [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for value in vertex {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    bytes.push(1);
    bytes.extend_from_slice(&7_i32.to_le_bytes());
    bytes.push(3);
    for index in [0_i32, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    for value in [0_i32, 1] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let soup = ply::read(&bytes).expect("reads");
    assert_eq!(soup.positions.len(), 3);
    let indexed = ply::read_mesh_data(&bytes).expect("reads");
    assert_eq!(indexed.indices, vec![0, 1, 2]);
}
