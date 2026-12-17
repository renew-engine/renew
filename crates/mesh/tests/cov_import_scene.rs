//! The glTF importer on geometry, nodes, skins and animation that a
//! well-formed model rarely exercises: repaired streams, influences,
//! strips, morph targets, matrices, instancing, loops, and the
//! refusals each of them has.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::assert_is_empty,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]

use renew_mesh::MeshError;
use renew_mesh::Normals;
use renew_mesh::gltf::GltfError;
use renew_mesh::import::{self, ImportOptions};
use renew_mesh::scene::{Interpolation, Property, Scene};

#[derive(Default)]
struct Builder {
    bytes: Vec<u8>,
    views: Vec<String>,
}

impl Builder {
    fn view_with(&mut self, data: &[u8], extra: &str) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}{extra}}}"#,
            self.bytes.len(),
            data.len()
        ));
        self.bytes.extend_from_slice(data);
        self.views.len() - 1
    }

    fn floats(&mut self, values: &[f32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view_with(&bytes, "")
    }

    fn shorts(&mut self, values: &[u16]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view_with(&bytes, "")
    }

    fn longs(&mut self, values: &[u32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view_with(&bytes, "")
    }

    fn gltf(self, rest: &str) -> Vec<u8> {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for group in self.bytes.chunks(3) {
            let word = group.iter().enumerate().fold(0_u32, |word, (at, &byte)| {
                word | u32::from(byte) << (16 - 8 * at)
            });
            for digit in 0..4 {
                if digit <= group.len() {
                    text.push(char::from(
                        ALPHABET[(word >> (18 - 6 * digit)) as usize & 63],
                    ));
                } else {
                    text.push('=');
                }
            }
        }
        format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{},
                "uri":"data:application/octet-stream;base64,{text}"}}],"bufferViews":[{}],{rest}}}"#,
            self.bytes.len(),
            self.views.join(",")
        )
        .into_bytes()
    }
}

/// An accessor over view `view`.
fn acc(view: usize, component: u32, count: usize, kind: &str) -> String {
    format!(
        r#"{{"bufferView":{view},"componentType":{component},"count":{count},"type":"{kind}"}}"#
    )
}

/// One triangle: positions are view and accessor 0, indices are 1.
fn triangle() -> Builder {
    let mut b = Builder::default();
    b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    b.shorts(&[0, 1, 2]);
    b
}

fn base_accessors() -> Vec<String> {
    vec![acc(0, 5126, 3, "VEC3"), acc(1, 5123, 3, "SCALAR")]
}

/// The document: `accessors` joined, and `rest` for everything else.
fn document(b: Builder, accessors: &[String], rest: &str) -> Vec<u8> {
    b.gltf(&format!(r#""accessors":[{}],{rest}"#, accessors.join(",")))
}

/// A document of one mesh whose primitives are given, drawn by one node.
fn mesh_document(b: Builder, accessors: &[String], primitives: &str, more: &str) -> Vec<u8> {
    document(
        b,
        accessors,
        &format!(
            r#""meshes":[{{"primitives":[{primitives}]}}],"nodes":[{{"mesh":0}}],
            "scenes":[{{"nodes":[0]}}]{more}"#
        ),
    )
}

fn read(bytes: &[u8]) -> Scene {
    let scene = import::gltf(bytes, &ImportOptions::default()).expect("the document imports");
    scene.validate().expect("an imported scene is valid");
    scene
}

fn refused(bytes: &[u8]) -> GltfError {
    import::gltf(bytes, &ImportOptions::default()).expect_err("the document is refused")
}

fn has_note(scene: &Scene, text: &str) -> bool {
    scene.report.notes.iter().any(|note| note == text)
}

const PRIM: &str = r#"{"attributes":{"POSITION":0},"indices":1}"#;

#[test]
fn shading_values_that_are_not_finite_are_repaired_and_said_to_be() {
    let mut b = triangle();
    b.floats(&[f32::NAN, f32::NAN, f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC3"));
    // Two primitives read the same damaged accessor.
    let primitive = r#"{"attributes":{"POSITION":0,"NORMAL":2},"indices":1}"#;
    let bytes = mesh_document(b, &accessors, &format!("{primitive},{primitive}"), "");
    let scene = read(&bytes);
    assert!(has_note(
        &scene,
        "values of NORMAL that were not finite were repaired"
    ));
    let mesh = &scene.meshes[0];
    assert_eq!(mesh.normals.len(), mesh.positions.len());
    for normal in &mesh.normals {
        let length = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((length - 1.0).abs() < 1e-4, "unit length: {normal:?}");
    }
    // The vertex whose normal was whole keeps it.
    assert!(mesh.normals.contains(&[0.0, 0.0, 1.0]));
}

#[test]
fn influences_are_refused_when_they_cannot_be_matched_to_their_weights() {
    let weights = [1.0_f32, 0.0, 0.0, 0.0].repeat(3);

    let build = |joints_accessor: String, include_weights: bool| {
        let mut b = triangle();
        b.floats(&weights);
        b.longs(&[0, 0, 0, 0, 0, 0, 0, 0, 70000, 0, 0, 0]);
        let mut accessors = base_accessors();
        accessors.push(acc(2, 5126, 3, "VEC4"));
        accessors.push(joints_accessor);
        let attributes = if include_weights {
            r#""JOINTS_0":3,"WEIGHTS_0":2"#
        } else {
            r#""JOINTS_0":3"#
        };
        let primitive = format!(r#"{{"attributes":{{"POSITION":0,{attributes}}},"indices":1}}"#);
        mesh_document(b, &accessors, &primitive, "")
    };

    assert_eq!(
        refused(&build(acc(3, 5125, 3, "VEC4"), false)),
        GltfError::MissingField { path: "WEIGHTS_0" }
    );
    assert!(matches!(
        refused(&build(acc(3, 5125, 3, "SCALAR"), true)),
        GltfError::Geometry(MeshError::Unsupported { wanted: "JOINTS_0" })
    ));
    assert!(matches!(
        refused(&build(acc(3, 5125, 2, "VEC4"), true)),
        GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: "JOINTS_0",
            expected: 3,
            found: 2
        })
    ));
    // A joint number that does not fit sixteen bits, on a vertex with weight.
    assert!(matches!(
        refused(&build(acc(3, 5125, 3, "VEC4"), true)),
        GltfError::Geometry(MeshError::IndexOutOfRange {
            index: 70000,
            count: 65536,
            face: 2
        })
    ));
}

#[test]
fn indices_must_be_scalar_and_a_compressed_position_stream_is_not_decodable() {
    let mut accessors = base_accessors();
    accessors[1] = acc(1, 5123, 3, "VEC2");
    // Six u16 values behind view 1, so the accessor is in bounds.
    let mut b = Builder::default();
    b.floats(&[0.0; 9]);
    b.shorts(&[0, 1, 2, 0, 1, 2]);
    let bytes = mesh_document(b, &accessors, PRIM, "");
    assert!(matches!(
        refused(&bytes),
        GltfError::Geometry(MeshError::Unsupported {
            wanted: "scalar indices"
        })
    ));

    // The extension names the data, and the position accessor has none.
    let accessors = vec![r#"{"componentType":5126,"count":3,"type":"VEC3"}"#.to_owned()];
    let primitive = r#"{"attributes":{"POSITION":0},
        "extensions":{"KHR_draco_mesh_compression":{"bufferView":0,"attributes":{"POSITION":0}}}}"#;
    let bytes = mesh_document(triangle(), &accessors, primitive, "");
    assert_eq!(
        refused(&bytes),
        GltfError::Unsupported {
            found: "KHR_draco_mesh_compression"
        }
    );
}

#[test]
fn a_strip_that_stitches_with_a_degenerate_triangle_loses_the_vertex_only_it_named() {
    // Four vertices; vertex 3 is named only by triangles with no area.
    let mut b = Builder::default();
    b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 5.0, 5.0, 5.0]);
    b.shorts(&[0, 1, 2, 2, 3, 3]);
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0, 0.0, 3.0, 0.0, 0.0, 4.0]);
    let accessors = vec![
        acc(0, 5126, 4, "VEC3"),
        acc(1, 5123, 6, "SCALAR"),
        acc(2, 5126, 4, "VEC3"),
    ];
    let primitive =
        r#"{"attributes":{"POSITION":0},"indices":1,"mode":5,"targets":[{"POSITION":2}]}"#;
    let bytes = mesh_document(b, &accessors, primitive, "");
    let scene = read(&bytes);
    let mesh = &scene.meshes[0];
    assert_eq!(mesh.indices.len() % 3, 0);
    assert!(
        mesh.positions.iter().all(|p| *p != [5.0, 5.0, 5.0]),
        "the vertex only a degenerate triangle named is gone"
    );
    // The morph deltas followed the vertices that stayed.
    let deltas = &scene.mesh_info[0].morph_targets[0].positions;
    assert_eq!(deltas.len(), mesh.positions.len());
    assert!(deltas.iter().all(|d| d[2] < 4.0), "{deltas:?}");
}

#[test]
fn primitives_of_one_mesh_must_agree_about_their_morph_targets() {
    let mut b = triangle();
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC3"));
    let moved = r#"{"attributes":{"POSITION":0},"indices":1,"targets":[{"POSITION":2}]}"#;
    let bytes = mesh_document(b, &accessors, &format!("{moved},{PRIM}"), "");
    assert_eq!(
        refused(&bytes),
        GltfError::Unsupported {
            found: "primitives of one mesh with different morph target counts"
        }
    );

    // The same count, where one target moves positions and the other
    // moves nothing: the mesh-wide target holds zeros for the second.
    let mut b = triangle();
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC3"));
    let still = r#"{"attributes":{"POSITION":0},"indices":1,"targets":[{}]}"#;
    let bytes = mesh_document(b, &accessors, &format!("{moved},{still}"), "");
    let scene = read(&bytes);
    let deltas = &scene.mesh_info[0].morph_targets[0].positions;
    assert_eq!(deltas.len(), 6);
    assert_eq!(deltas[0], [0.0, 0.0, 1.0]);
    assert_eq!(deltas[3], [0.0; 3]);
}

#[test]
fn tangents_are_made_for_a_surface_with_texture_coordinates() {
    let mut b = triangle();
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC2"));
    let primitive = r#"{"attributes":{"POSITION":0,"TEXCOORD_0":2},"indices":1}"#;
    let bytes = mesh_document(b, &accessors, primitive, "");
    let options = ImportOptions {
        normals: Normals::Smooth,
        ..ImportOptions::default()
    };
    let scene = import::gltf(&bytes, &options).expect("imports");
    let mesh = &scene.meshes[0];
    assert_eq!(mesh.tangents.len(), mesh.positions.len());
    assert!(mesh.tangents.iter().all(|t| t[3].abs() == 1.0));
}

fn matrix_node(matrix: &[f32; 16]) -> String {
    let parts: Vec<String> = matrix.iter().map(f32::to_string).collect();
    format!(r#"{{"matrix":[{}]}}"#, parts.join(","))
}

#[test]
fn a_node_matrix_is_split_into_rotation_and_scale_whatever_its_turn() {
    #[rustfmt::skip]
    let cases: [([f32; 16], [f32; 4], [f32; 3]); 4] = [
        // Half turns about each axis, which put the trace below zero and
        // each axis in turn as the largest diagonal.
        ([1., 0., 0., 0., 0., -1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1.], [1., 0., 0., 0.], [1.; 3]),
        ([-1., 0., 0., 0., 0., 1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1.], [0., 1., 0., 0.], [1.; 3]),
        ([-1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.], [0., 0., 1., 0.], [1.; 3]),
        // Mirrored in x: the turn is put in the first scale.
        ([-1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.], [0., 0., 0., 1.], [-1., 1., 1.]),
    ];
    let nodes: Vec<String> = cases.iter().map(|(m, ..)| matrix_node(m)).collect();
    let bytes = document(
        triangle(),
        &base_accessors(),
        &format!(
            r#""nodes":[{}],"scenes":[{{"nodes":[0,1,2,3]}}]"#,
            nodes.join(",")
        ),
    );
    let scene = read(&bytes);
    for (index, (_, rotation, scale)) in cases.iter().enumerate() {
        let node = &scene.nodes[index];
        for (found, wanted) in node.rotation.iter().zip(rotation) {
            assert!(
                (found - wanted).abs() < 1e-5,
                "{index}: {:?}",
                node.rotation
            );
        }
        assert_eq!(&node.scale, scale, "{index}");
    }
}

#[test]
fn a_skewed_matrix_is_read_as_the_nearest_rotation_and_scale_and_said_to_be() {
    #[rustfmt::skip]
    let skewed = [1., 0., 0., 0., 1., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
    let bytes = document(
        triangle(),
        &base_accessors(),
        &format!(r#""nodes":[{}]"#, matrix_node(&skewed)),
    );
    let scene = read(&bytes);
    assert!(has_note(
        &scene,
        "a node's matrix was skewed and was read as the nearest rotation and scale"
    ));
}

fn instanced(extra_accessors: Vec<String>, builder: Builder, attributes: &str) -> Vec<u8> {
    let mut accessors = base_accessors();
    accessors.extend(extra_accessors);
    document(
        builder,
        &accessors,
        &format!(
            r#""meshes":[{{"primitives":[{PRIM}]}}],"extensionsUsed":["EXT_mesh_gpu_instancing"],
            "nodes":[{{"mesh":0,"extensions":{{"EXT_mesh_gpu_instancing":{{"attributes":{attributes}}}}}}}],
            "scenes":[{{"nodes":[0]}}]"#
        ),
    )
}

#[test]
fn an_instanced_node_becomes_a_node_with_a_child_for_each_instance() {
    let mut b = triangle();
    b.floats(&[1.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
    b.floats(&[0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0]);
    let bytes = instanced(
        vec![acc(2, 5126, 2, "VEC3"), acc(3, 5126, 2, "VEC4")],
        b,
        r#"{"TRANSLATION":2,"ROTATION":3}"#,
    );
    let scene = read(&bytes);
    assert_eq!(scene.nodes.len(), 3);
    assert_eq!(scene.nodes[0].mesh, None);
    assert_eq!(scene.nodes[0].children, [1, 2]);
    assert_eq!(scene.nodes[1].translation, [1.0, 0.0, 0.0]);
    assert_eq!(scene.nodes[2].translation, [2.0, 0.0, 0.0]);
    // A rotation that was not unit length is made so.
    assert!((scene.nodes[1].rotation[3] - 1.0).abs() < 1e-6);
    assert_eq!(scene.nodes[2].rotation, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(scene.nodes[1].mesh, Some(0));

    // Streams that disagree about how many instances there are.
    let mut b = triangle();
    b.floats(&[1.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
    b.floats(&[0.0; 12]);
    let bytes = instanced(
        vec![acc(2, 5126, 2, "VEC3"), acc(3, 5126, 3, "VEC4")],
        b,
        r#"{"TRANSLATION":2,"ROTATION":3}"#,
    );
    assert!(matches!(
        refused(&bytes),
        GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: "instance attributes",
            expected: 2,
            found: 3
        })
    ));

    // A stream of the wrong shape.
    let mut b = triangle();
    b.floats(&[0.0; 8]);
    let bytes = instanced(vec![acc(2, 5126, 2, "VEC4")], b, r#"{"TRANSLATION":2}"#);
    assert!(matches!(
        refused(&bytes),
        GltfError::Geometry(MeshError::Unsupported {
            wanted: "TRANSLATION"
        })
    ));
}

#[test]
fn morph_weights_of_the_wrong_length_are_dropped_and_loops_are_refused() {
    let bytes = document(
        triangle(),
        &base_accessors(),
        r#""meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
        "nodes":[{"mesh":0,"weights":[0.5]}],"scenes":[{"nodes":[0]}]"#,
    );
    let scene = read(&bytes);
    assert_eq!(scene.nodes[0].weights, []);
    assert!(has_note(
        &scene,
        "a node's morph weights did not match its mesh's morph targets and were dropped"
    ));

    // A node with two parents.
    let bytes = document(
        triangle(),
        &base_accessors(),
        r#""nodes":[{"children":[2]},{"children":[2]},{}]"#,
    );
    assert_eq!(refused(&bytes), GltfError::NodeCycle { node: 2 });
    // A node that is its own child.
    let bytes = document(
        triangle(),
        &base_accessors(),
        r#""nodes":[{"children":[0]}]"#,
    );
    assert_eq!(refused(&bytes), GltfError::NodeCycle { node: 0 });
    // A loop of nodes, each the parent of the next.
    let bytes = document(
        triangle(),
        &base_accessors(),
        r#""nodes":[{"children":[1]},{"children":[0]}]"#,
    );
    assert!(matches!(refused(&bytes), GltfError::NodeCycle { .. }));
}

#[test]
fn a_skin_needs_joints_and_as_many_bind_matrices_as_it_has() {
    let nodes = r#""nodes":[{},{}],"#;
    let bytes = document(
        triangle(),
        &base_accessors(),
        &format!(r#"{nodes}"skins":[{{"joints":[]}}]"#),
    );
    assert_eq!(refused(&bytes), GltfError::MissingField { path: "joints" });
    let bytes = document(
        triangle(),
        &base_accessors(),
        &format!(r#"{nodes}"skins":[{{}}]"#),
    );
    assert_eq!(refused(&bytes), GltfError::MissingField { path: "joints" });

    let mut b = triangle();
    b.floats(&[
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 1, "MAT4"));
    let bytes = document(
        b,
        &accessors,
        &format!(r#"{nodes}"skins":[{{"joints":[0,1],"inverseBindMatrices":2}}]"#),
    );
    assert!(matches!(
        refused(&bytes),
        GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: "inverseBindMatrices",
            expected: 2,
            found: 1
        })
    ));
}

/// Two keys at 0 and 1 seconds, positions for them, and the accessors.
fn animated(rest: &str) -> Vec<u8> {
    let mut b = triangle();
    b.floats(&[0.0, 1.0]);
    b.floats(&[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    b.floats(&[0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0]);
    b.floats(&[0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 2, "SCALAR"));
    accessors.push(acc(3, 5126, 2, "VEC3"));
    accessors.push(acc(4, 5126, 2, "VEC4"));
    accessors.push(acc(5, 5126, 3, "VEC3"));
    accessors.push(r#"{"componentType":5126,"count":0,"type":"SCALAR"}"#.to_owned());
    accessors.push(r#"{"componentType":5126,"count":0,"type":"VEC3"}"#.to_owned());
    document(
        b,
        &accessors,
        &format!(r#""nodes":[{{}}],"scenes":[{{"nodes":[0]}}],"animations":[{{{rest}}}]"#),
    )
}

#[test]
fn animation_channels_are_read_and_the_ones_that_cannot_be_are_said_so() {
    let sampler = |extra: &str| {
        format!(
            r#""samplers":[{{"input":2,"output":3{extra}}}],"channels":[{{"sampler":0,"target":{{"node":0,"path":"translation"}}}}]"#
        )
    };

    // Rotation keys that are not unit length are normalised.
    let scene = read(&animated(
        r#""samplers":[{"input":2,"output":4,"interpolation":"STEP"}],
           "channels":[{"sampler":0,"target":{"node":0,"path":"rotation"}}]"#,
    ));
    let track = &scene.clips[0].tracks[0];
    assert_eq!(track.property, Property::Rotation);
    assert_eq!(track.interpolation, Interpolation::Step);
    assert_eq!(track.values[3], 1.0);
    assert_eq!(track.values[7], 1.0);
    assert_eq!(scene.clips[0].duration, 1.0);

    // A channel with no node belongs to an extension, and is left alone.
    let scene = read(&animated(
        r#""samplers":[{"input":2,"output":3}],
           "channels":[{"sampler":0,"target":{"path":"translation"}}]"#,
    ));
    assert_eq!(scene.clips[0].tracks, []);

    // Morph weights of a node that has no morph targets.
    let scene = read(&animated(
        r#""samplers":[{"input":2,"output":2}],
           "channels":[{"sampler":0,"target":{"node":0,"path":"weights"}}]"#,
    ));
    assert_eq!(scene.clips[0].tracks, []);
    assert!(has_note(
        &scene,
        "a morph weight animation targets a node without morph targets"
    ));

    // A sampler with no keys drives nothing.
    let scene = read(&animated(
        r#""samplers":[{"input":6,"output":7}],
           "channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}]"#,
    ));
    assert_eq!(scene.clips[0].tracks, []);

    assert_eq!(
        refused(&animated(&sampler(r#","interpolation":"SPLINE""#))),
        GltfError::FactorOutOfRange {
            field: "interpolation"
        }
    );
    // Three outputs for two keys.
    assert!(matches!(
        refused(&animated(
            r#""samplers":[{"input":2,"output":5}],
               "channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}]"#
        )),
        GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: "animation output",
            expected: 2,
            found: 3
        })
    ));
    // A path that is not text, and a sampler that is not a number.
    assert!(matches!(
        refused(&animated(
            r#""samplers":[{"input":2,"output":3}],
               "channels":[{"sampler":0,"target":{"node":0,"path":5}}]"#
        )),
        GltfError::Document(_)
    ));
    assert!(matches!(
        refused(&animated(
            r#""samplers":[{"input":2,"output":3}],
               "channels":[{"sampler":"x","target":{"node":0,"path":"translation"}}]"#
        )),
        GltfError::Document(_)
    ));
}

#[test]
fn a_buffer_whose_length_is_not_a_number_is_a_document_error() {
    let bytes = br#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":"long"}]}"#;
    assert!(matches!(refused(bytes), GltfError::Document(_)));
}

/// The triangle's buffer with a compressed-stream view added, and the
/// accessors that read it.
fn compressed(extension: &str) -> Vec<u8> {
    let mut b = triangle();
    b.view_with(
        &[0; 20],
        &format!(r#","extensions":{{"EXT_meshopt_compression":{extension}}}"#),
    );
    document(b, &base_accessors(), r#""nodes":[{}]"#)
}

#[test]
fn a_compressed_view_says_how_to_decode_itself_or_is_refused() {
    let stream = |mode: &str, filter: &str, stride: usize, count: usize| {
        format!(
            r#"{{"buffer":0,"byteOffset":0,"byteLength":4,"byteStride":{stride},"count":{count},
            "mode":"{mode}"{filter}}}"#
        )
    };
    // Each filter and each mode is understood: what is refused is the
    // stream, which is not one.
    for (mode, filter) in [
        ("ATTRIBUTES", r#","filter":"NONE""#),
        ("ATTRIBUTES", r#","filter":"OCTAHEDRAL""#),
        ("ATTRIBUTES", r#","filter":"QUATERNION""#),
        ("ATTRIBUTES", r#","filter":"EXPONENTIAL""#),
        ("INDICES", ""),
    ] {
        let error = refused(&compressed(&stream(mode, filter, 4, 5)));
        assert!(
            !matches!(error, GltfError::FactorOutOfRange { .. }),
            "{mode} {filter}: {error:?}"
        );
    }
    assert_eq!(
        refused(&compressed(&stream(
            "ATTRIBUTES",
            r#","filter":"SWIRL""#,
            4,
            5
        ))),
        GltfError::FactorOutOfRange { field: "filter" }
    );
    assert_eq!(
        refused(&compressed(&stream("SHUFFLE", "", 4, 5))),
        GltfError::FactorOutOfRange { field: "mode" }
    );
    // Attributes of a width that is not a multiple of four.
    assert_eq!(
        refused(&compressed(&stream("ATTRIBUTES", "", 5, 4))),
        GltfError::FactorOutOfRange {
            field: "byteStride"
        }
    );
    // Triangles that are not a whole number of them.
    assert_eq!(
        refused(&compressed(&stream("TRIANGLES", "", 4, 5))),
        GltfError::FactorOutOfRange { field: "count" }
    );
}

#[test]
fn a_scale_that_overflows_a_coordinate_refuses_the_whole_scene() {
    let mut b = Builder::default();
    b.floats(&[0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0]);
    b.shorts(&[0, 1, 2]);
    let bytes = mesh_document(b, &base_accessors(), PRIM, "");
    let options = ImportOptions {
        scale: f32::MAX,
        ..ImportOptions::default()
    };
    let error = import::gltf(&bytes, &options).expect_err("a coordinate overflows");
    assert_eq!(
        error,
        GltfError::Unsupported {
            found: "a combination of tables this reader cannot assemble into one consistent scene"
        }
    );
    let obj = b"v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\n";
    let error = import::model(obj, &options, &mut |_| None).expect_err("a coordinate overflows");
    assert!(matches!(error, MeshError::Unsupported { .. }));
}

#[test]
fn matrix_shaped_accessors_are_read_and_refused_where_a_vector_is_wanted() {
    for (kind, bytes) in [("MAT2", 16), ("MAT3", 48)] {
        let mut b = triangle();
        b.floats(&vec![0.0; bytes / 4]);
        let mut accessors = base_accessors();
        accessors.push(acc(2, 5126, 1, kind));
        let bytes = document(
            b,
            &accessors,
            r#""nodes":[{},{}],"skins":[{"joints":[0,1],"inverseBindMatrices":2}]"#,
        );
        assert!(
            matches!(
                refused(&bytes),
                GltfError::Geometry(MeshError::Unsupported {
                    wanted: "inverseBindMatrices"
                })
            ),
            "{kind}"
        );
    }
}

#[test]
fn positions_stored_as_integers_are_read_as_their_values() {
    for (component, width) in [(5122_u32, 2_usize), (5123, 2), (5125, 4)] {
        let mut b = Builder::default();
        let values: [u32; 9] = [0, 0, 0, 3, 0, 0, 0, 3, 0];
        let data: Vec<u8> = values
            .iter()
            .flat_map(|v| v.to_le_bytes()[..width].to_vec())
            .collect();
        b.view_with(&data, "");
        b.shorts(&[0, 1, 2]);
        let mut accessors = base_accessors();
        accessors[0] = acc(0, component, 3, "VEC3");
        let scene = read(&mesh_document(b, &accessors, PRIM, ""));
        assert!(
            scene.meshes[0].positions.contains(&[3.0, 0.0, 0.0]),
            "{component}"
        );
    }
}

#[test]
fn accessor_members_that_are_not_numbers_are_refused_where_they_are_used() {
    let primitive = r#"{"attributes":{"POSITION":"x"},"indices":1,"targets":[{"POSITION":"y"}]}"#;
    let bytes = mesh_document(triangle(), &base_accessors(), primitive, "");
    assert!(matches!(refused(&bytes), GltfError::Document(_)));

    let bytes = instanced(vec![], triangle(), r#"{"TRANSLATION":"x"}"#);
    assert!(matches!(refused(&bytes), GltfError::Document(_)));
}

#[test]
fn a_mesh_states_the_weights_its_morph_targets_start_at() {
    let mut b = triangle();
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC3"));
    let bytes = document(
        b,
        &accessors,
        r#""meshes":[{"weights":[0.5],"primitives":[{"attributes":{"POSITION":0},"indices":1,
            "targets":[{"POSITION":2}]}]}],"nodes":[{"mesh":0}],"scenes":[{"nodes":[0]}]"#,
    );
    let scene = read(&bytes);
    assert_eq!(scene.mesh_info[0].morph_weights, [0.5]);
}

#[test]
fn a_light_whose_type_is_not_text_is_a_document_error() {
    let bytes = document(
        triangle(),
        &base_accessors(),
        r#""extensions":{"KHR_lights_punctual":{"lights":[{"type":5}]}}"#,
    );
    assert!(matches!(refused(&bytes), GltfError::Document(_)));
}

#[test]
fn an_opaque_material_and_a_spelled_out_image_name_are_read() {
    let bytes = mesh_document(
        triangle(),
        &base_accessors(),
        PRIM,
        r#","materials":[{"alphaMode":"OPAQUE"}],"images":[{"uri":"a.png"}]"#,
    );
    let scene = import::gltf_with(&bytes, &ImportOptions::default(), &mut |name| {
        assert_eq!(name, "a.png");
        Some(vec![1])
    })
    .expect("imports");
    assert_eq!(scene.images[0].uri.as_deref(), Some("a.png"));
}

#[test]
fn documents_that_misstate_members_the_importer_counts_are_still_refused_cleanly() {
    // Morph targets that are not objects, and instancing that is not an object.
    let primitive = r#"{"attributes":{"POSITION":0},"indices":1,"targets":[5]}"#;
    let bytes = mesh_document(triangle(), &base_accessors(), primitive, "");
    assert!(matches!(refused(&bytes), GltfError::Document(_)));
    // Instancing with no attributes to read is no instancing.
    let bytes = instanced(vec![], triangle(), "5");
    assert_eq!(read(&bytes).nodes[0].mesh, Some(0));
}

#[test]
fn a_specular_layer_without_a_colour_keeps_the_default_colour() {
    let bytes = mesh_document(
        triangle(),
        &base_accessors(),
        PRIM,
        r#","materials":[{"extensions":{"KHR_materials_specular":{"specularFactor":0.5}}}]"#,
    );
    let scene = read(&bytes);
    assert_eq!(scene.materials[0].specular, 0.5);
    assert_eq!(scene.materials[0].specular_color, [1.0; 3]);
}

#[test]
fn an_image_name_with_a_json_escape_is_decoded_before_it_is_used() {
    let bytes = mesh_document(
        triangle(),
        &base_accessors(),
        PRIM,
        r#","images":[{"uri":"dir\/a.png"}]"#,
    );
    let scene = import::gltf_with(&bytes, &ImportOptions::default(), &mut |name| {
        assert_eq!(name, "dir/a.png");
        Some(vec![1])
    })
    .expect("imports");
    assert_eq!(scene.images[0].uri.as_deref(), Some("dir/a.png"));
}

#[test]
fn a_line_primitive_with_no_position_is_skipped_and_a_mesh_names_surplus_weights() {
    let mut b = triangle();
    b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 3, "VEC3"));
    let bytes = document(
        b,
        &accessors,
        r#""meshes":[{"weights":[0.5,0.75],"primitives":[{"attributes":{},"mode":1},
            {"attributes":{"POSITION":0},"indices":1,"targets":[{"POSITION":2}]}]}],
        "nodes":[{"mesh":0,"weights":[]}],"scenes":[{"nodes":[0]}]"#,
    );
    let scene = read(&bytes);
    assert!(has_note(&scene, "a primitive without POSITION was skipped"));
    assert_eq!(scene.mesh_info[0].morph_weights, [0.5]);
    assert!(scene.nodes[0].weights.is_empty());
}

#[test]
fn an_accessor_of_no_elements_over_a_view_reads_as_empty() {
    let mut b = triangle();
    b.floats(&[0.0, 1.0]);
    b.floats(&[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let mut accessors = base_accessors();
    accessors.push(acc(2, 5126, 0, "SCALAR"));
    accessors.push(acc(3, 5126, 0, "VEC3"));
    let bytes = document(
        b,
        &accessors,
        r#""nodes":[{}],"scenes":[{"nodes":[0]}],"animations":[{"samplers":[{"input":2,"output":3}],
           "channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}]}]"#,
    );
    assert!(read(&bytes).clips[0].tracks.is_empty());
}
