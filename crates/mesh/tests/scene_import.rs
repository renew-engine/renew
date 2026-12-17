//! The scene importer, on documents small enough to read by eye, and on
//! whatever real models a directory named by the environment holds.

// An integration test is its own crate, so the `allow-*-in-tests`
// switches do not reach it. Reading the model directory is this file's
// job, which the library's own filesystem ban does not cover.
#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::assert_is_empty,
    clippy::too_many_lines
)]

use renew_math::{Mat4, Vec3};
use renew_mesh::gltf::GltfError;
use renew_mesh::import::{self, ImportOptions};
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{Filter, Interpolation, LightKind, Projection, Property, Scene, Wrap};
use renew_mesh::{AccessorError, MeshError, Normals, cooked};

/// Builds a binary glTF: a buffer grown one view at a time, and the
/// document that describes it.
#[derive(Default)]
struct Builder {
    bytes: Vec<u8>,
    views: Vec<String>,
    /// Buffers after the container's own, each written `,{...}`.
    more_buffers: String,
}

impl Builder {
    /// Adds a view over `data` and returns its index.
    fn view(&mut self, data: &[u8]) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            self.bytes.len(),
            data.len()
        ));
        self.bytes.extend_from_slice(data);
        self.views.len() - 1
    }

    /// Appends bytes no view describes yet; returns where they start.
    fn raw(&mut self, data: &[u8]) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        self.bytes.extend_from_slice(data);
        self.bytes.len() - data.len()
    }

    fn floats(&mut self, values: &[f32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view(&bytes)
    }

    fn shorts(&mut self, values: &[u16]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view(&bytes)
    }

    /// The same asset as a document on its own, its buffer carried as a
    /// `data:` URI.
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

    /// Wraps the buffer and `rest` (the document's other members) in a
    /// container.
    fn glb(mut self, rest: &str) -> Vec<u8> {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}{}],"bufferViews":[{}],{rest}}}"#,
            self.bytes.len(),
            self.more_buffers,
            self.views.join(",")
        )
        .into_bytes();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + self.bytes.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json);
        out.extend_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&self.bytes);
        out
    }
}

fn read(bytes: &[u8]) -> Scene {
    let scene = import::gltf(bytes, &ImportOptions::default()).expect("the fixture imports");
    scene.validate().expect("an imported scene is valid");
    scene
}

/// Every triangle of the mesh faces `+Z`.
fn faces_plus_z(mesh: &renew_mesh::MeshData) -> bool {
    mesh.indices.as_chunks::<3>().0.iter().all(|t| {
        let p = |at: u32| mesh.positions[at as usize];
        let (a, b, c) = (p(t[0]), p(t[1]), p(t[2]));
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0.0
    })
}

/// A strip of four triangles bound to two joints, with a clip that
/// turns the upper joint a quarter turn.
fn skinned_strip() -> Vec<u8> {
    let mut b = Builder::default();
    let positions = b.floats(&[
        0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 2.0, 0.0,
    ]);
    let joints = b.view(&[
        0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0,
    ]);
    // Bytes, normalised: the middle rows split unevenly and do not sum
    // to 255, so they only come out right if they are renormalised.
    let weights = b.view(&[
        255, 0, 0, 0, 255, 0, 0, 0, 100, 100, 0, 0, 100, 100, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0,
    ]);
    let mut bind = Vec::new();
    bind.extend_from_slice(&Mat4::IDENTITY.cols.map(Vec4Ext::arr).concat());
    bind.extend_from_slice(
        &Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0))
            .cols
            .map(Vec4Ext::arr)
            .concat(),
    );
    let bind = b.floats(&bind);
    let times = b.floats(&[0.0, 1.0]);
    let half = std::f32::consts::FRAC_1_SQRT_2;
    let turns = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, half, half]);
    b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":6,"type":"VEC3"}},
            {{"bufferView":{joints},"componentType":5121,"count":6,"type":"VEC4"}},
            {{"bufferView":{weights},"componentType":5121,"normalized":true,"count":6,"type":"VEC4"}},
            {{"bufferView":{bind},"componentType":5126,"count":2,"type":"MAT4"}},
            {{"bufferView":{times},"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":{turns},"componentType":5126,"count":2,"type":"VEC4"}}],
        "meshes":[{{"name":"strip","primitives":[{{"mode":5,
            "attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}}}}]}}],
        "skins":[{{"joints":[1,2],"inverseBindMatrices":3,"skeleton":1}}],
        "nodes":[{{"name":"body","mesh":0,"skin":0}},
                 {{"name":"hip","children":[2]}},
                 {{"name":"knee","translation":[0,1,0],"extras":{{"collider":"capsule"}}}}],
        "scenes":[{{"nodes":[0,1]}}],"scene":0,
        "animations":[{{"name":"bend","samplers":[{{"input":4,"output":5}}],
            "channels":[{{"sampler":0,"target":{{"node":2,"path":"rotation"}}}}]}}]"#
    ))
}

/// The four floats of a column, which is all these fixtures need of it.
trait Vec4Ext {
    fn arr(self) -> [f32; 4];
}

impl Vec4Ext for renew_math::Vec4 {
    fn arr(self) -> [f32; 4] {
        self.to_array()
    }
}

#[test]
fn a_skinned_strip_with_a_rotation_clip_imports_whole() {
    let scene = read(&skinned_strip());
    let mesh = &scene.meshes[0];
    assert_eq!(
        mesh.indices.len(),
        12,
        "a strip of six vertices is four triangles"
    );
    assert!(
        faces_plus_z(mesh),
        "every other strip triangle is turned round"
    );
    assert!(mesh.is_skinned());
    // Flat normals were computed (the file had none), so vertices were
    // split; find one from the middle row by its height.
    let middle = mesh.positions.iter().position(|p| p[1] == 1.0).unwrap();
    assert_eq!(mesh.joints[middle], [0, 1, 0, 0]);
    assert!((mesh.weights[middle][0] - 0.5).abs() < 1e-6);
    assert!((mesh.weights[middle].iter().sum::<f32>() - 1.0).abs() < 1e-6);
    assert!(mesh.normals.iter().all(|n| n[2] > 0.999));
    assert_eq!(scene.mesh_info[0].name.as_deref(), Some("strip"));

    let skin = &scene.skins[0];
    assert_eq!(skin.joints, vec![1, 2]);
    assert_eq!(skin.skeleton, Some(1));
    assert_eq!(scene.nodes[2].parent, Some(1));
    assert_eq!(
        scene.nodes[2].extras.as_deref(),
        Some(r#"{"collider":"capsule"}"#)
    );
    assert_eq!(scene.roots, vec![0, 1]);

    // In the bind pose every skin matrix is the identity: the joint's
    // world matrix undoes its inverse bind matrix.
    let world = scene.world_matrices();
    for matrix in scene.skin_matrices(0, &world) {
        let moved = matrix.transform_point(Vec3::new(1.0, 2.0, 3.0));
        assert!(moved.distance(Vec3::new(1.0, 2.0, 3.0)) < 1e-5);
    }

    let clip = &scene.clips[0];
    assert_eq!(clip.name.as_deref(), Some("bend"));
    assert_eq!(clip.duration, 1.0);
    let track = &clip.tracks[0];
    assert_eq!((track.node, track.property), (2, Property::Rotation));
    assert_eq!(track.interpolation, Interpolation::Linear);
    let mut q = [0.0; 4];
    track.sample(0.5, &mut q);
    let eighth = (std::f32::consts::FRAC_PI_8).sin();
    assert!(
        (q[2] - eighth).abs() < 1e-5,
        "halfway is an eighth turn about Z: {q:?}"
    );
    track.sample(9.0, &mut q);
    assert!(
        (q[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6,
        "clamped past the end"
    );
}

#[test]
fn a_sparse_accessor_overlays_its_base_and_stands_alone() {
    let mut b = Builder::default();
    let base = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let which = b.shorts(&[2]);
    let moved = b.floats(&[0.0, 5.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{base},"componentType":5126,"count":3,"type":"VEC3",
              "sparse":{{"count":1,"indices":{{"bufferView":{which},"componentType":5123}},
                         "values":{{"bufferView":{moved}}}}}}},
            {{"componentType":5126,"count":3,"type":"VEC3",
              "sparse":{{"count":1,"indices":{{"bufferView":{which},"componentType":5123}},
                         "values":{{"bufferView":{moved}}}}}}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},
            "targets":[{{"POSITION":1}}]}}]}}]"#
    ));
    let scene = import::gltf(
        &bytes,
        &ImportOptions {
            normals: Normals::Keep,
            ..ImportOptions::default()
        },
    )
    .expect("sparse accessors are read");
    assert_eq!(scene.meshes[0].positions[2], [0.0, 5.0, 0.0]);
    assert_eq!(scene.meshes[0].positions[1], [1.0, 0.0, 0.0]);
    let target = &scene.mesh_info[0].morph_targets[0];
    assert_eq!(target.positions, vec![[0.0; 3], [0.0; 3], [0.0, 5.0, 0.0]]);
    assert_eq!(scene.mesh_info[0].morph_weights, vec![0.0]);
    // No scene in the file: the importer has no nodes to offer as roots.
    assert_eq!(scene.roots, Vec::<u32>::new());
}

#[test]
fn strips_fans_lines_and_points_become_lists() {
    let mut b = Builder::default();
    let positions = b.floats(&[
        0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 2.0, 0.0,
    ]);
    let strip = b.shorts(&[0, 1, 2, 3, 4]);
    let fan = b.view(&[0, 1, 3, 2]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":5,"type":"VEC3"}},
            {{"bufferView":{strip},"componentType":5123,"count":5,"type":"SCALAR"}},
            {{"bufferView":{fan},"componentType":5121,"count":4,"type":"SCALAR"}}],
        "materials":[{{"name":"paint"}}],
        "meshes":[{{"primitives":[
            {{"mode":5,"indices":1,"attributes":{{"POSITION":0}},"material":0}},
            {{"mode":6,"indices":2,"attributes":{{"POSITION":0}}}},
            {{"mode":2,"indices":2,"attributes":{{"POSITION":0}}}},
            {{"mode":0,"attributes":{{"POSITION":0}}}}]}}]"#
    ));
    let scene = read(&bytes);
    let mesh = &scene.meshes[0];
    assert_eq!(
        mesh.submeshes.len(),
        2,
        "one submesh per triangle primitive"
    );
    assert_eq!(mesh.submeshes[0].index_count, 9);
    assert_eq!(mesh.submeshes[1].index_count, 6);
    assert_eq!(mesh.submeshes[1].first_index, 9);
    assert!(faces_plus_z(mesh));
    assert_eq!(mesh.submeshes[0].material, 0);
    assert_eq!(
        scene.default_material,
        Some(1),
        "an unnamed material gets the appended default"
    );
    assert_eq!(mesh.submeshes[1].material, 1);
    let info = &scene.mesh_info[0];
    assert_eq!(
        info.lines[0].indices,
        vec![0, 1, 1, 3, 3, 2, 2, 0],
        "a loop closes"
    );
    assert_eq!(info.points[0].positions.len(), 5);
}

fn triangle_with(accessors: &str, rest: &str) -> Vec<u8> {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let indices = b.shorts(&[0, 1, 7]);
    assert_eq!((positions, indices), (0, 1));
    b.glb(&format!(
        r#""accessors":[{accessors}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}]{rest}"#
    ))
}

#[test]
fn bad_indices_offsets_and_hierarchies_are_refused_by_name() {
    let good_positions = r#"{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}"#;
    let refusal = |accessors: &str, rest: &str| {
        import::gltf(&triangle_with(accessors, rest), &ImportOptions::default())
            .expect_err("a broken document is refused")
    };

    // An index naming a vertex that is not there.
    let stray = refusal(
        &format!(
            r#"{good_positions},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}"#
        ),
        "",
    );
    assert_eq!(
        stray,
        GltfError::Geometry(MeshError::IndexOutOfRange {
            index: 7,
            count: 3,
            face: 0
        })
    );

    // An accessor that runs off the end of its view.
    let long = refusal(
        &format!(
            r#"{good_positions},{{"bufferView":1,"byteOffset":2,"componentType":5123,"count":3,"type":"SCALAR"}}"#
        ),
        "",
    );
    assert_eq!(
        long,
        GltfError::Accessor(AccessorError::OutOfRange {
            needs: 8,
            available: 6
        })
    );

    // An accessor with no bytes behind it cannot ask for the moon.
    let huge = refusal(
        r#"{"componentType":5126,"count":4000000000,"type":"VEC3"},
           {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}"#,
        "",
    );
    assert!(matches!(huge, GltfError::OverLimit { .. }), "{huge:?}");

    // An accessor naming a view the document does not have.
    let absent = refusal(
        r#"{"bufferView":9,"componentType":5126,"count":3,"type":"VEC3"},
           {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}"#,
        "",
    );
    assert_eq!(
        absent,
        GltfError::NoSuchEntry {
            table: "bufferViews",
            index: 9,
            count: 2
        }
    );

    // A node that is its own grandparent.
    let mut b = Builder::default();
    let _ = b.floats(&[0.0]);
    let looped = import::gltf(
        &b.glb(r#""nodes":[{"children":[1]},{"children":[0]}]"#),
        &ImportOptions::default(),
    );
    assert!(
        matches!(looped, Err(GltfError::NodeCycle { .. })),
        "{looped:?}"
    );

    // Truncated containers and garbage answer rather than panic.
    let whole = skinned_strip();
    for cut in [0, 5, 12, 20, 40, whole.len() / 2, whole.len() - 1] {
        assert!(import::gltf(&whole[..cut], &ImportOptions::default()).is_err());
    }
}

#[test]
fn materials_lights_cameras_and_images_are_read_in_full() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    // Colours as three normalised bytes each, padded to the stride.
    let colors = b.view(&[255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0]);
    let png = b.view(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3]);
    let bytes = b.glb(&format!(
        r#""extensionsUsed":["KHR_materials_unlit","KHR_materials_sheen","KHR_lights_punctual"],
        "extensions":{{"KHR_lights_punctual":{{"lights":[
            {{"type":"spot","color":[1,0.5,0.25],"intensity":40,"range":12,
              "spot":{{"innerConeAngle":0.2,"outerConeAngle":0.6}}}}]}}}},
        "accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{colors},"componentType":5121,"normalized":true,"count":3,"type":"VEC3"}}],
        "images":[{{"bufferView":{png},"mimeType":"image/png","name":"albedo"}},
                  {{"uri":"textures/detail%20map.jpg"}}],
        "samplers":[{{"magFilter":9728,"wrapS":33071}}],
        "textures":[{{"source":0,"sampler":0}},{{"source":1}}],
        "materials":[{{"name":"glow","alphaMode":"MASK","alphaCutoff":0.25,"doubleSided":true,
            "emissiveFactor":[1,1,0],
            "pbrMetallicRoughness":{{"baseColorFactor":[0.5,0.5,0.5,1],"metallicFactor":0,
                "baseColorTexture":{{"index":0,"extensions":{{"KHR_texture_transform":
                    {{"offset":[0.5,0],"scale":[2,2],"texCoord":1}}}}}}}},
            "normalTexture":{{"index":1,"scale":0.5}},
            "extensions":{{"KHR_materials_emissive_strength":{{"emissiveStrength":8}},
                          "KHR_materials_unlit":{{}},"KHR_materials_sheen":{{}},
                          "KHR_materials_transmission":{{"transmissionFactor":0.75}},
                          "KHR_materials_ior":{{"ior":1.25}}}}}}],
        "cameras":[{{"type":"perspective","perspective":{{"yfov":0.8,"znear":0.1}}}}],
        "meshes":[{{"extras":{{"spawn":true}},"primitives":[
            {{"attributes":{{"POSITION":0,"COLOR_0":1}},"material":0}}]}}],
        "nodes":[{{"mesh":0,"children":[1,2],
                   "matrix":[2,0,0,0, 0,2,0,0, 0,0,2,0, 1,2,3,1]}},
                 {{"camera":0}},
                 {{"extensions":{{"KHR_lights_punctual":{{"light":0}}}}}}],
        "scenes":[{{"nodes":[0]}}]"#
    ));
    // Three-byte colours padded to a four-byte stride, which only a
    // stride on the view can say.
    let mut b = Builder::default();
    let _ = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let strided = b.view(&[255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0]);
    b.views[strided] = b.views[strided].replace('}', ",\"byteStride\":4}");
    let strided = b.glb(
        r#""accessors":[
            {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
            {"bufferView":1,"componentType":5121,"normalized":true,"count":3,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0,"COLOR_0":1}}]}]"#,
    );
    let colored = import::gltf(
        &strided,
        &ImportOptions {
            normals: Normals::Smooth,
            ..ImportOptions::default()
        },
    )
    .expect("a strided view reads");
    assert_eq!(
        colored.meshes[0].colors,
        vec![
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0]
        ]
    );

    let mut asked = Vec::new();
    let scene = import::gltf_with(&bytes, &ImportOptions::default(), &mut |uri| {
        asked.push(uri.to_owned());
        None
    })
    .expect("the fixture imports");
    scene.validate().expect("valid");
    assert_eq!(
        asked,
        vec!["textures/detail map.jpg"],
        "the URI arrives decoded"
    );
    assert_eq!(scene.report.missing_images, asked);
    assert_eq!(
        scene.report.unsupported_extensions,
        vec!["KHR_materials_sheen"]
    );

    let material = &scene.materials[0];
    assert_eq!(material.alpha, Alpha::Mask { cutoff: 0.25 });
    assert!(material.double_sided && material.unlit);
    assert_eq!(material.emissive_strength, 8.0);
    assert_eq!((material.transmission, material.ior), (0.75, 1.25));
    assert_eq!(
        scene.report.notes,
        Vec::<String>::new(),
        "nothing here needed repair"
    );
    assert_eq!(scene.find_node("nobody"), None);
    assert_eq!(material.metallic, 0.0);
    let slot = material.base_color_texture.unwrap();
    assert_eq!((slot.texture, slot.uv_set), (0, 1));
    assert_eq!(slot.transform.unwrap().apply([0.25, 0.5]), [1.0, 1.0]);
    assert_eq!(material.normal_scale, 0.5);

    assert_eq!(scene.images[0].media_type.as_deref(), Some("image/png"));
    assert_eq!(scene.images[0].bytes.len(), 11);
    assert_eq!(scene.images[1].media_type.as_deref(), Some("image/jpeg"));
    assert_eq!(
        scene.images[1].uri.as_deref(),
        Some("textures/detail map.jpg")
    );
    assert_eq!(scene.samplers[0].mag, Filter::Nearest);
    assert_eq!(scene.samplers[0].wrap_u, Wrap::ClampToEdge);
    assert_eq!(scene.samplers[0].wrap_v, Wrap::Repeat);

    assert_eq!(
        scene.mesh_info[0].extras.as_deref(),
        Some(r#"{"spawn":true}"#)
    );
    let root = &scene.nodes[0];
    assert_eq!(root.translation, [1.0, 2.0, 3.0]);
    assert_eq!(root.scale, [2.0, 2.0, 2.0]);
    assert_eq!(scene.nodes[1].camera, Some(0));
    assert_eq!(scene.nodes[2].light, Some(0));
    assert!(matches!(
        scene.cameras[0].projection,
        Projection::Perspective { zfar: None, .. }
    ));
    assert_eq!(scene.lights[0].range, Some(12.0));
    assert!(
        matches!(scene.lights[0].kind, LightKind::Spot { outer_cone, .. } if outer_cone == 0.6)
    );

    // Flattening bakes the node's matrix into the vertices.
    let flat = scene.flatten();
    assert_eq!(flat.validate(), Ok(()));
    assert!(flat.positions.contains(&[3.0, 2.0, 3.0]));
    assert_eq!(scene.bounds(), Some(([1.0, 2.0, 3.0], [3.0, 4.0, 3.0])));
    assert_eq!(scene.flatten_by_material().len(), 1);

    // A unit scale reaches vertices and translations alike.
    let scaled = import::gltf(
        &bytes,
        &ImportOptions {
            scale: 0.01,
            keep_images: false,
            ..ImportOptions::default()
        },
    )
    .expect("imports");
    assert!((scaled.nodes[0].translation[0] - 0.01).abs() < 1e-7);
    assert!(
        scaled.meshes[0]
            .positions
            .iter()
            .any(|p| (p[0] - 0.01).abs() < 1e-7)
    );
    assert!(scaled.images.iter().all(|image| image.bytes.is_empty()));
}

#[test]
fn a_document_reads_its_external_buffer_through_the_resolver() {
    let mut bin = Vec::new();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    let document = br#"{"asset":{"version":"2.0"},
        "buffers":[{"uri":"models/tri%20one.bin","byteLength":36}],
        "bufferViews":[{"buffer":0,"byteLength":36}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
        "nodes":[{"mesh":0,"rotation":[0,0,0,2]}],"scenes":[{"nodes":[0]}]}"#;

    // Without a resolver the buffer is somewhere this crate will not go.
    assert_eq!(
        import::gltf(document, &ImportOptions::default()),
        Err(GltfError::ExternalResource)
    );
    let scene = import::gltf_with(document, &ImportOptions::default(), &mut |uri| {
        (uri == "models/tri one.bin").then(|| bin.clone())
    })
    .expect("the resolver supplies the buffer");
    assert_eq!(scene.meshes[0].triangle_count(), 1);
    assert_eq!(
        scene.nodes[0].rotation,
        [0.0, 0.0, 0.0, 1.0],
        "rotations come back unit length"
    );

    // A Z-up asset is stood up by turning its roots, not its vertices.
    let stood = import::gltf_with(
        document,
        &ImportOptions {
            up: renew_mesh::UpAxis::Z,
            ..ImportOptions::default()
        },
        &mut |_| Some(bin.clone()),
    )
    .expect("imports");
    let world = stood.world_matrices();
    let up = world[0].transform_vector(Vec3::new(0.0, 0.0, 1.0));
    assert!(
        up.distance(Vec3::new(0.0, 1.0, 0.0)) < 1e-6,
        "+Z became +Y: {up:?}"
    );
}

#[test]
fn eight_influences_reduce_to_the_strongest_four() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let joints_0 = b.shorts(&[0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
    let joints_1 = b.shorts(&[4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0]);
    // The first vertex is pulled by seven joints; the second by one at
    // half strength; the third by none at all.
    let weights_0 = b.floats(&[0.1, 0.2, 0.05, 0.05, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let weights_1 = b.floats(&[0.3, 0.0, 0.25, 0.05, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let document = b.gltf(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{joints_0},"componentType":5123,"count":3,"type":"VEC4"}},
            {{"bufferView":{joints_1},"componentType":5123,"count":3,"type":"VEC4"}},
            {{"bufferView":{weights_0},"componentType":5126,"count":3,"type":"VEC4"}},
            {{"bufferView":{weights_1},"componentType":5126,"count":3,"type":"VEC4"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,
            "JOINTS_0":1,"JOINTS_1":2,"WEIGHTS_0":3,"WEIGHTS_1":4}}}}]}}]"#
    ));
    let scene = import::gltf(
        &document,
        &ImportOptions {
            normals: Normals::Keep,
            ..ImportOptions::default()
        },
    )
    .expect("a document with an embedded buffer imports");
    let mesh = &scene.meshes[0];
    assert_eq!(mesh.joints[0], [4, 6, 1, 0], "strongest first");
    let expected = [0.3 / 0.85, 0.25 / 0.85, 0.2 / 0.85, 0.1 / 0.85];
    for (found, wanted) in mesh.weights[0].iter().zip(expected) {
        assert!((found - wanted).abs() < 1e-6, "{:?}", mesh.weights[0]);
    }
    assert_eq!(
        mesh.weights[1],
        [1.0, 0.0, 0.0, 0.0],
        "a lone influence is the whole of it"
    );
    assert_eq!(
        (mesh.joints[2], mesh.weights[2]),
        ([0; 4], [1.0, 0.0, 0.0, 0.0]),
        "a vertex nothing pulls follows the first joint"
    );
}

#[test]
fn instances_become_child_nodes_and_embedded_images_are_decoded() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let places = b.floats(&[0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 0.0, 10.0]);
    let sizes = b.floats(&[1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 3.0, 1.0]);
    let bytes = b.glb(&format!(
        r#""extensionsUsed":["EXT_mesh_gpu_instancing"],
        "accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{places},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{sizes},"componentType":5126,"count":3,"type":"VEC3"}}],
        "images":[{{"uri":"data:image/png;base64,iVBORw0KGgo="}},
                  {{"uri":"data:application/octet-stream;base64,/9j/"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
        "nodes":[{{"name":"trees","mesh":0,"translation":[0,5,0],"extensions":{{
            "EXT_mesh_gpu_instancing":{{"attributes":{{"TRANSLATION":1,"SCALE":2}}}}}}}}],
        "scenes":[{{"nodes":[0]}}]"#
    ));
    let scene = read(&bytes);
    assert_eq!(scene.report.unsupported_extensions, Vec::<String>::new());
    assert_eq!(
        scene.nodes.len(),
        4,
        "the node and one child for each instance"
    );
    assert_eq!(scene.nodes[0].mesh, None);
    assert_eq!(scene.nodes[0].children, vec![1, 2, 3]);
    assert_eq!(scene.nodes[2].translation, [10.0, 0.0, 0.0]);
    assert_eq!(scene.nodes[2].scale, [2.0, 2.0, 2.0]);
    assert_eq!(scene.nodes[3].mesh, Some(0));
    assert_eq!(scene.flatten().triangle_count(), 3);
    assert_eq!(scene.bounds(), Some(([0.0, 5.0, 0.0], [12.0, 8.0, 10.0])));

    assert_eq!(
        scene.images[0].bytes,
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    );
    assert_eq!(scene.images[0].media_type.as_deref(), Some("image/png"));
    assert_eq!(scene.images[1].bytes, [0xFF, 0xD8, 0xFF]);
    assert_eq!(
        scene.images[1].media_type.as_deref(),
        Some("image/jpeg"),
        "a payload that does not say what it is, is recognised by its first bytes"
    );
}

#[test]
fn what_the_importer_repairs_it_reports() {
    let mut b = Builder::default();
    // The third key does not advance in time, so it is dropped.
    let times = b.floats(&[0.0, 1.0, 1.0, 2.0]);
    let moves = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 9.0, 9.0, 9.0, 2.0, 0.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{times},"componentType":5126,"count":4,"type":"SCALAR"}},
            {{"bufferView":{moves},"componentType":5126,"count":4,"type":"VEC3"}}],
        "materials":[{{"pbrMetallicRoughness":{{"roughnessFactor":1.5}}}}],
        "nodes":[{{}}],
        "animations":[{{"samplers":[{{"input":0,"output":1}}],
            "channels":[{{"sampler":0,"target":{{"node":0,"path":"translation"}}}}]}}]"#
    ));
    let scene = read(&bytes);
    assert_eq!(scene.materials[0].roughness, 1.0);
    let track = &scene.clips[0].tracks[0];
    assert_eq!(track.times, vec![0.0, 1.0, 2.0]);
    assert_eq!(track.values[6..9], [2.0, 0.0, 0.0]);
    assert_eq!(
        scene.report.notes,
        vec![
            "a material factor outside its range was brought back into it",
            "animation keys that did not advance in time were dropped",
        ]
    );
}

#[test]
fn morph_weights_animate_through_a_cubic_spline() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let up = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let times = b.floats(&[0.0, 2.0]);
    // Per key: in-tangent, value, out-tangent, one float each.
    let weights = b.floats(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{up},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{times},"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":{weights},"componentType":5126,"count":6,"type":"SCALAR"}}],
        "meshes":[{{"weights":[0.25],"extras":{{"targetNames":["lift"]}},
            "primitives":[{{"attributes":{{"POSITION":0}},"targets":[{{"POSITION":1}}]}}]}}],
        "nodes":[{{"mesh":0}}],
        "animations":[{{"samplers":[{{"input":2,"output":3,"interpolation":"CUBICSPLINE"}}],
            "channels":[{{"sampler":0,"target":{{"node":0,"path":"weights"}}}}]}}]"#
    ));
    let scene = read(&bytes);
    let info = &scene.mesh_info[0];
    assert_eq!(info.morph_names, vec!["lift"]);
    assert_eq!(info.morph_weights, vec![0.25]);
    assert_eq!(
        info.morph_targets[0].positions.len(),
        scene.meshes[0].positions.len()
    );
    assert_eq!(
        scene.roots,
        vec![0],
        "with no scene, parentless nodes are the roots"
    );
    let track = &scene.clips[0].tracks[0];
    assert_eq!((track.property, track.width), (Property::Weights, 1));
    assert_eq!(track.interpolation, Interpolation::CubicSpline);
    let mut weight = [0.0];
    track.sample(1.0, &mut weight);
    assert!(
        (weight[0] - 0.5).abs() < 1e-6,
        "flat tangents ease through the middle"
    );
    track.sample(2.0, &mut weight);
    assert_eq!(weight[0], 1.0);
}

#[test]
fn a_cooked_model_reads_back_equal_and_refuses_damage() {
    for bytes in [skinned_strip()] {
        let mut scene = read(&bytes);
        scene.report = renew_mesh::scene::Report::default();
        let cooked = cooked::write(&scene);
        let back = cooked::read(&cooked).expect("a cooked model reads back");
        assert_eq!(back, scene);

        // Every single flipped byte is caught: by the checksum if by
        // nothing earlier.
        for at in (0..cooked.len()).step_by(7) {
            let mut damaged = cooked.clone();
            damaged[at] ^= 0x40;
            assert!(
                cooked::read(&damaged).is_err(),
                "byte {at} flipped and still read"
            );
        }
        for cut in [0, 7, 16, 31, cooked.len() / 2, cooked.len() - 1] {
            assert!(cooked::read(&cooked[..cut]).is_err());
        }
    }
}

#[test]
fn a_clip_poses_the_joints_a_renderer_skins_with() {
    let scene = read(&skinned_strip());
    let mut posed = scene.nodes.clone();
    scene.clips[0].apply(1.0, &mut posed);
    let world = renew_mesh::scene::world_matrices(&posed);
    let palette = scene.skin_matrices(0, &world);
    // The knee sits at (0, 1, 0) and has turned a quarter turn about Z,
    // so the strip's top right corner (1, 2, 0) swings to (-1, 2, 0).
    let moved = palette[1].transform_point(Vec3::new(1.0, 2.0, 0.0));
    assert!(
        moved.distance(Vec3::new(-1.0, 2.0, 0.0)) < 1e-5,
        "{moved:?}"
    );
    // The hip did not move.
    let still = palette[0].transform_point(Vec3::new(1.0, 0.0, 0.0));
    assert!(still.distance(Vec3::new(1.0, 0.0, 0.0)) < 1e-6);

    // The skeleton's own hierarchy: the knee hangs from the hip.
    assert_eq!(scene.skin_parents(0), vec![None, Some(0)]);
    let order = scene.parents_first();
    assert_eq!(order, vec![0, 1, 2]);

    // The forms that reuse the caller's buffers agree with the ones that
    // allocate.
    let (mut world_again, mut palette_again) = (Vec::new(), Vec::new());
    renew_mesh::scene::world_matrices_into(&posed, &order, &mut world_again);
    scene.skin_matrices_into(0, &world_again, &mut palette_again);
    assert_eq!(world_again, world);
    assert_eq!(palette_again, palette);

    // A unit scale moves joints and their bind matrices together, so the
    // bind pose still leaves every vertex where it is.
    let halved = import::gltf(
        &skinned_strip(),
        &ImportOptions {
            scale: 0.5,
            ..ImportOptions::default()
        },
    )
    .expect("imports");
    let world = halved.world_matrices();
    for matrix in halved.skin_matrices(0, &world) {
        let moved = matrix.transform_point(Vec3::new(0.5, 1.0, 0.0));
        assert!(moved.distance(Vec3::new(0.5, 1.0, 0.0)) < 1e-6);
    }
    assert_eq!(halved.bounds(), Some(([0.0, 0.0, 0.0], [0.5, 1.0, 0.0])));
}

#[test]
fn an_obj_file_and_its_material_library_become_a_scene() {
    let obj = [
        "mtllib room.mtl",
        "v 0 0 0",
        "v 1 0 0",
        "v 0 0 -1",
        "vt 0 0",
        "vt 1 0",
        "vt 0 1",
        "usemtl floor",
        "f 1/1 2/2 3/3",
        "usemtl glass",
        "f 3/3 2/2 1/1",
    ]
    .join("\n");
    let mtl = [
        "newmtl floor",
        "Kd 1 1 1",
        "Ns 30",
        "map_Kd planks.png",
        "map_Bump height.png",
        "newmtl glass",
        "Kd 0.5 0.5 0.5",
        "d 0.25",
    ]
    .join("\n");
    let mut asked = Vec::new();
    let scene = import::model(obj.as_bytes(), &ImportOptions::default(), &mut |uri| {
        asked.push(uri.to_owned());
        (uri == "room.mtl").then(|| mtl.clone().into_bytes())
    })
    .expect("an OBJ imports as a scene");
    scene.validate().expect("valid");
    assert_eq!(asked, vec!["room.mtl", "planks.png"]);
    assert_eq!(scene.report.missing_images, vec!["planks.png"]);
    assert_eq!(scene.meshes[0].submeshes.len(), 2);
    let floor = &scene.materials[0];
    // A bump map here is a height map: it is not asked for, not used as
    // a normal map, and said to have been left out.
    assert_eq!(floor.normal_texture, None);
    assert!(scene.report.notes.iter().any(|note| note.contains("bump")));
    assert_eq!(floor.name.as_deref(), Some("floor"));
    assert_eq!(floor.base_color, [1.0; 4]);
    assert_eq!(floor.metallic, 0.0);
    assert!(
        (floor.roughness - 0.25).abs() < 1e-6,
        "an exponent of 30 is a roughness of 1/4"
    );
    let slot = floor
        .base_color_texture
        .expect("the diffuse map is the base colour");
    let image = scene.textures[slot.texture as usize].image.unwrap();
    assert_eq!(
        scene.images[image as usize].uri.as_deref(),
        Some("planks.png")
    );
    assert_eq!(
        scene.images[image as usize].media_type.as_deref(),
        Some("image/png")
    );
    let glass = &scene.materials[1];
    assert_eq!(glass.alpha, Alpha::Blend);
    assert!(
        (glass.base_color[0] - 0.214).abs() < 1e-3,
        "display grey decoded to linear"
    );
    assert_eq!(glass.base_color[3], 0.25);
    assert_eq!(scene.roots, vec![0]);

    // The same entry point reads a glTF asset in full.
    let whole = import::model(&skinned_strip(), &ImportOptions::default(), &mut |_| None)
        .expect("a binary glTF imports through the same door");
    assert_eq!(whole.skins.len(), 1);
}

/// Imports under a stated limit and holds the result to it: either the
/// import is refused for the limit by name, or what comes back, and the
/// most the import ever held, fit inside it.
fn within_limit(bytes: &[u8], limit: usize) -> Result<Scene, GltfError> {
    let options = ImportOptions {
        limits: renew_mesh::import::ImportLimits {
            max_scene_bytes: limit,
            ..renew_mesh::import::ImportLimits::default()
        },
        ..ImportOptions::default()
    };
    let result = import::gltf(bytes, &options);
    match &result {
        Ok(scene) => {
            assert!(
                scene.held_bytes() <= limit,
                "holds {} of {limit}",
                scene.held_bytes()
            );
            assert!(
                scene.report.peak_bytes <= limit,
                "peaked at {}",
                scene.report.peak_bytes
            );
            assert!(scene.held_bytes() <= scene.report.peak_bytes);
        }
        Err(GltfError::OverLimit {
            needed,
            limit: stated,
            ..
        }) => {
            assert!(*needed > limit as u64 && *stated == limit as u64);
        }
        Err(other) => panic!("refused for something other than the limit: {other}"),
    }
    result
}

/// A buffer of `vertices` positions that many primitives will share.
fn shared_vertices(b: &mut Builder, vertices: usize) -> usize {
    let mut positions = Vec::with_capacity(vertices * 3);
    for at in 0..vertices {
        positions.extend([at as f32, (at % 7) as f32, 0.0]);
    }
    b.floats(&positions)
}

/// **A small file cannot make the importer hold more than its limit.**
///
/// Many primitives naming one large accessor used to each keep a whole
/// copy of it -- as line sets and as morph targets -- none of it
/// counted, so a few megabytes of file returned a scene of a gigabyte
/// and more. Each primitive now takes only the vertices it names, and
/// everything built is counted before it is built.
#[test]
fn primitives_sharing_an_accessor_cannot_pass_the_limit() {
    const VERTICES: usize = 210_000;
    const MIB: usize = 1 << 20;

    // Two hundred line primitives of one segment each.
    let mut b = Builder::default();
    let positions = shared_vertices(&mut b, VERTICES);
    let segment = b.shorts(&[5, 9]);
    let primitives: Vec<String> = (0..200)
        .map(|_| r#"{"mode":1,"indices":1,"attributes":{"POSITION":0,"COLOR_0":0}}"#.to_owned())
        .collect();
    let lines = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":{VERTICES},"type":"VEC3"}},
            {{"bufferView":{segment},"componentType":5123,"count":2,"type":"SCALAR"}}],
        "meshes":[{{"primitives":[{}]}}]"#,
        primitives.join(",")
    ));
    let scene = within_limit(&lines, 16 * MIB).expect("two vertices a primitive is very little");
    let sets = &scene.mesh_info[0].lines;
    assert_eq!(sets.len(), 200);
    assert_eq!(sets[0].positions, vec![[5.0, 5.0, 0.0], [9.0, 2.0, 0.0]]);
    assert_eq!(sets[0].indices, vec![0, 1]);
    assert_eq!(sets[0].colors[1], [9.0, 2.0, 0.0, 1.0]);
    assert!(scene.held_bytes() < MIB, "holds {}", scene.held_bytes());

    // Sixteen morph targets naming one accessor, on one small triangle
    // and then on every vertex of the buffer.
    let targets: Vec<&str> = (0..16).map(|_| r#"{"POSITION":0}"#).collect();
    let document = |indices: &[u32]| {
        let mut b = Builder::default();
        let positions = shared_vertices(&mut b, VERTICES);
        let order: Vec<u8> = indices
            .iter()
            .flat_map(|index| index.to_le_bytes())
            .collect();
        let order = b.view(&order);
        b.glb(&format!(
            r#""accessors":[
                {{"bufferView":{positions},"componentType":5126,"count":{VERTICES},"type":"VEC3"}},
                {{"bufferView":{order},"componentType":5125,"count":{},"type":"SCALAR"}}],
            "meshes":[{{"primitives":[{{"indices":1,"attributes":{{"POSITION":0}},
                "targets":[{}]}}]}}]"#,
            indices.len(),
            targets.join(",")
        ))
    };
    let small = within_limit(&document(&[3, 4, 5]), 16 * MIB).expect("three vertices");
    assert_eq!(small.mesh_info[0].morph_targets.len(), 16);
    assert!(small.held_bytes() < MIB, "holds {}", small.held_bytes());

    // Naming every vertex really does ask for sixteen copies of the
    // buffer, and that is refused at a limit it does not fit...
    let every: Vec<u32> = (0..VERTICES as u32).collect();
    let whole = document(&every);
    assert!(matches!(
        within_limit(&whole, 16 * MIB),
        Err(GltfError::OverLimit { .. })
    ));
    // ...and read at one it does, so the limit is the caller's to set.
    let read = within_limit(&whole, 256 * MIB).expect("it fits in a quarter of a gibibyte");
    // Flat normals give every triangle its own three vertices, and the
    // targets follow.
    assert_eq!(
        read.mesh_info[0].morph_targets[15].positions.len(),
        VERTICES
    );

    // An accessor with no bytes behind it is zeros, however many it
    // claims; the claim is refused before anything is allocated for it.
    let mut b = Builder::default();
    let _ = b.floats(&[0.0]);
    let claimed = b.glb(
        r#""accessors":[{"componentType":5126,"count":40000000,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]"#,
    );
    assert!(matches!(
        within_limit(&claimed, 64 * MIB),
        Err(GltfError::OverLimit { .. })
    ));
}

/// **Reading a mesh costs what the file holds, not primitives times the
/// buffer they share.** Two thousand one-triangle primitives over one
/// large accessor used to copy and scan the whole accessor for each.
#[test]
fn many_primitives_over_one_accessor_import_in_proportion_to_the_file() {
    const VERTICES: usize = 300_000;
    let mut b = Builder::default();
    let positions = shared_vertices(&mut b, VERTICES);
    let mut order = Vec::new();
    for primitive in 0..2000_u32 {
        order.extend([primitive * 100, primitive * 100 + 1, primitive * 100 + 8]);
    }
    let order: Vec<u8> = order.iter().flat_map(|index| index.to_le_bytes()).collect();
    let order = b.view(&order);
    let mut accessors = vec![format!(
        r#"{{"bufferView":{positions},"componentType":5126,"count":{VERTICES},"type":"VEC3"}}"#
    )];
    let mut primitives = Vec::new();
    for primitive in 0..2000 {
        accessors.push(format!(
            r#"{{"bufferView":{order},"byteOffset":{},"componentType":5125,"count":3,"type":"SCALAR"}}"#,
            primitive * 12
        ));
        primitives.push(format!(
            r#"{{"indices":{},"attributes":{{"POSITION":0,"NORMAL":0}}}}"#,
            primitive + 1
        ));
    }
    let bytes = b.glb(&format!(
        r#""accessors":[{}],"meshes":[{{"primitives":[{}]}}]"#,
        accessors.join(","),
        primitives.join(",")
    ));
    let started = std::time::Instant::now();
    let scene = within_limit(&bytes, 64 << 20).expect("six thousand vertices of output");
    let took = started.elapsed();
    assert_eq!(scene.meshes[0].submeshes.len(), 2000);
    assert_eq!(scene.meshes[0].positions.len(), 6000);
    assert_eq!(scene.meshes[0].positions[3], [100.0, 2.0, 0.0]);
    // The quadratic form took about five seconds in an optimised build
    // and minutes in a debug one; the linear one takes milliseconds in
    // either. What it allocates is held to its size in `real_memory.rs`.
    println!("two thousand primitives over three hundred thousand shared vertices: {took:?}");
    assert!(took.as_secs_f32() < 2.0, "took {took:?}");
}

/// **Checking a scene costs its size, however wide a node is.** A node
/// with a great many children -- which is what an instanced mesh
/// becomes -- used to have its whole child list searched once for every
/// child, on every import and every cooked load.
#[test]
fn a_node_with_very_many_children_is_checked_in_proportion_to_them() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""extensionsUsed":["EXT_mesh_gpu_instancing"],
        "accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"componentType":5126,"count":150000,"type":"VEC3"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
        "nodes":[{{"mesh":0,"extensions":{{
            "EXT_mesh_gpu_instancing":{{"attributes":{{"TRANSLATION":1}}}}}}}}],
        "scenes":[{{"nodes":[0]}}]"#
    ));
    let started = std::time::Instant::now();
    let mut scene = read(&bytes);
    assert_eq!(scene.nodes.len(), 150_001);
    scene.report = renew_mesh::scene::Report::default();
    let cooked = cooked::write(&scene);
    assert_eq!(cooked::read(&cooked).as_ref(), Ok(&scene));
    // A child that two parents claim, and a root listed twice, are still
    // caught by the check that no longer searches for them.
    let mut twice = scene.clone();
    twice.nodes[1].children.push(2);
    assert!(twice.validate().is_err());
    let mut repeated = scene.clone();
    repeated.nodes[0].children.push(1);
    assert!(repeated.validate().is_err());
    let took = started.elapsed();
    println!("a node with a hundred and fifty thousand children, import and cooked load: {took:?}");
    // The quadratic check alone took the better part of a minute in a
    // build like this one.
    assert!(took.as_secs() < 20, "took {took:?}");
}

/// **A skinned mesh is where its skin puts it, not where its node is.**
/// The format has a skinned mesh ignore its own node's transform; a
/// centimetre rig under a metre scene is the case where treating it as a
/// rigid mesh under that node is off by the rig's whole scale.
#[test]
fn a_skinned_mesh_is_bounded_and_flattened_by_its_skin() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, 180.0, 0.0]);
    let joints = b.view(&[0; 12]);
    let weights = b.floats(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{joints},"componentType":5121,"count":3,"type":"VEC4"}},
            {{"bufferView":{weights},"componentType":5126,"count":3,"type":"VEC4"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}}}}]}}],
        "skins":[{{"joints":[1]}}],
        "nodes":[{{"mesh":0,"skin":0,"translation":[50,0,0]}},
                 {{"scale":[0.01,0.01,0.01]}}],
        "scenes":[{{"nodes":[0,1]}}]"#
    ));
    let scene = read(&bytes);
    let (low, high) = scene.bounds().expect("one mesh is placed");
    for (found, wanted) in low.iter().chain(&high).zip([0.0, 0.0, 0.0, 1.0, 1.8, 0.0]) {
        assert!((found - wanted).abs() < 1e-5, "{low:?} {high:?}");
    }
    let flat = scene.flatten();
    assert_eq!(flat.validate(), Ok(()));
    assert!(!flat.is_skinned(), "what is flattened is static");
    let widest = flat.positions.iter().map(|p| p[0]).fold(0.0_f32, f32::max);
    assert!((widest - 1.0).abs() < 1e-5, "{:?}", flat.positions);
    assert!(flat.normals.iter().all(|n| n[2] > 0.999));
    assert_eq!(
        scene.try_flatten(1 << 20).map(|mesh| mesh.triangle_count()),
        Ok(1)
    );
    assert!(
        scene.try_flatten(8).is_err(),
        "eight bytes do not hold a triangle"
    );
}

/// **A file cannot name its way out of the folder it is read from.** The
/// usual resolver joins the name onto a directory and reads what that
/// gives, and joining an absolute path replaces the directory.
#[test]
fn the_resolver_is_only_asked_for_names_inside_its_folder() {
    let names = [
        "..%2F..%2Foutside.png",
        "C:/Windows/win.ini",
        "/etc/passwd",
        "file:///etc/passwd",
        "https://example.invalid/a.png",
        "%5C%5Chost%5Cshare%5Ca.png",
        "textures/../../up.png",
        "inside/./fine.png",
        "also%5Cfine.png",
    ];
    let images: Vec<String> = names
        .iter()
        .map(|name| format!(r#"{{"uri":"{name}"}}"#))
        .collect();
    let document = format!(
        r#"{{"asset":{{"version":"2.0"}},"images":[{}]}}"#,
        images.join(",")
    );
    let mut asked = Vec::new();
    let scene = import::gltf_with(
        document.as_bytes(),
        &ImportOptions::default(),
        &mut |name| {
            asked.push(name.to_owned());
            None
        },
    )
    .expect("an image that cannot be fetched does not stop an import");
    assert_eq!(asked, vec!["inside/fine.png", "also/fine.png"]);
    assert_eq!(scene.report.missing_images.len(), names.len());
    assert_eq!(
        scene.images[1].uri.as_deref(),
        Some("C:/Windows/win.ini"),
        "the name is kept as data"
    );
    assert!(scene.images.iter().all(|image| image.bytes.is_empty()));
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("outside"))
    );

    // A buffer named that way cannot be had, which refuses the import
    // without the resolver hearing of it.
    for name in [
        "../secret.bin",
        "C:/secret.bin",
        "/secret.bin",
        "%2E%2E/secret.bin",
    ] {
        let document = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"uri":"{name}","byteLength":4}}]}}"#
        );
        let mut heard = false;
        let refused =
            import::gltf_with(document.as_bytes(), &ImportOptions::default(), &mut |_| {
                heard = true;
                Some(vec![0; 4])
            });
        assert_eq!(refused, Err(GltfError::ExternalResource), "{name}");
        assert!(!heard, "{name}");
    }

    // A resolver that is itself rooted may ask to see names as written.
    let mut verbatim = Vec::new();
    let options = ImportOptions {
        uris: renew_mesh::import::UriPolicy::Verbatim,
        ..ImportOptions::default()
    };
    import::gltf_with(document.as_bytes(), &options, &mut |name| {
        verbatim.push(name.to_owned());
        None
    })
    .expect("imports");
    assert_eq!(verbatim[0], "../../outside.png");
    assert_eq!(verbatim[5], r"\\host\share\a.png");

    for (name, wanted) in [
        ("a/b.png", Some("a/b.png")),
        (r"a\b.png", Some("a/b.png")),
        ("./a//b.png", Some("a/b.png")),
        ("", None),
        (".", None),
        ("..", None),
        ("a/../b", Some("b")),
        ("a/b/../../c.png", Some("c.png")),
        ("a/../../b", None),
        ("../b.png", None),
        ("..%2Fb.png", Some("..%2Fb.png")),
        ("/a", None),
        (r"\\a", None),
        ("c:a", None),
        ("a\u{0}b", None),
        ("what?.png", None),
        ("a|b", None),
        ("con", None),
        ("textures/NUL.png", None),
        ("Com7", None),
        ("lpt0.bin", None),
        ("console.png", Some("console.png")),
        ("com12.png", Some("com12.png")),
        ("ends./x.png", None),
        ("ends /x.png", None),
        ("fine.name/x y.png", Some("fine.name/x y.png")),
    ] {
        assert_eq!(import::inside(name).as_deref(), wanted, "{name:?}");
    }
    assert_eq!(
        import::inside(&"a/".repeat(600)),
        None,
        "too long to be a path"
    );
    assert_eq!(
        import::inside(&"a".repeat(256)),
        None,
        "too long to be a name"
    );
    assert!(import::inside(&"a".repeat(255)).is_some());

    // A root above the document's folder lets a name climb to it, and no
    // further, however the climb is spelled.
    for (name, levels, wanted) in [
        (
            "../../parts/textures/a.webp",
            2,
            Some("../../parts/textures/a.webp"),
        ),
        ("../../parts/textures/a.webp", 1, None),
        (r"..\shared\a.png", 1, Some("../shared/a.png")),
        ("x/../../shared/a.png", 1, Some("../shared/a.png")),
        ("x/../../../a.png", 1, None),
        ("../a/../../b.png", 2, Some("../../b.png")),
        ("../a/../../b.png", 1, None),
        ("../c:/a.png", 3, None),
        ("../con.png", 3, None),
        ("..", 3, None),
    ] {
        assert_eq!(
            import::within(name, levels).as_deref(),
            wanted,
            "{name:?} at {levels}"
        );
    }
    // The policy asks the resolver for exactly those names.
    let document = br#"{"asset":{"version":"2.0"},"images":[
        {"uri":"../../Parts/tex%20one.png"},{"uri":"../../../escape.png"}]}"#;
    let mut asked = Vec::new();
    let options = ImportOptions {
        uris: renew_mesh::import::UriPolicy::Within { levels: 2 },
        ..ImportOptions::default()
    };
    let scene = import::gltf_with(document, &options, &mut |name| {
        asked.push(name.to_owned());
        Some(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
    })
    .expect("imports");
    assert_eq!(asked, ["../../Parts/tex one.png"]);
    assert_eq!(scene.images[0].bytes.len(), 8);
    assert!(scene.images[1].bytes.is_empty());
    assert_eq!(scene.report.missing_images, ["../../../escape.png"]);
}

/// The JSON chunk of a binary glTF, as text.
fn json_of(glb: &[u8]) -> String {
    let length = u32::from_le_bytes([glb[12], glb[13], glb[14], glb[15]]) as usize;
    String::from_utf8_lossy(&glb[20..20 + length]).into_owned()
}

/// **A node matrix with an axis scaled to nothing, or with skew, still
/// gives a rotation that is one.** The flat axis used to be replaced by
/// a fixed direction, which made the frame the rotation was taken from
/// crooked; skew was absorbed without a word.
#[test]
fn a_matrix_with_a_flat_or_skewed_axis_still_gives_a_rotation() {
    // A quarter turn about Z after flattening X: the Y axis ends up
    // along -X and the X axis, which has no length, must be rebuilt
    // along +Y for that to be a rotation.
    let document = br#"{"asset":{"version":"2.0"},"nodes":[
        {"matrix":[0,0,0,0, -1,0,0,0, 0,0,1,0, 4,5,6,1]},
        {"matrix":[1,0,0,0, 0.5,1,0,0, 0,0,1,0, 0,0,0,1]},
        {"matrix":[0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,1]}]}"#;
    let scene = import::gltf(document, &ImportOptions::default()).expect("imports");
    scene.validate().expect("valid");
    let flat = &scene.nodes[0];
    assert_eq!(flat.translation, [4.0, 5.0, 6.0]);
    assert_eq!(flat.scale, [0.0, 1.0, 1.0]);
    let half = std::f32::consts::FRAC_1_SQRT_2;
    for (found, wanted) in flat.rotation.iter().zip([0.0, 0.0, half, half]) {
        assert!((found - wanted).abs() < 1e-6, "{:?}", flat.rotation);
    }
    let turned = flat
        .local_matrix()
        .transform_vector(Vec3::new(0.0, 1.0, 0.0));
    assert!(
        turned.distance(Vec3::new(-1.0, 0.0, 0.0)) < 1e-6,
        "{turned:?}"
    );

    let skewed = &scene.nodes[1];
    assert_eq!(
        skewed.rotation,
        [0.0, 0.0, 0.0, 1.0],
        "the first axis is kept"
    );
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("skewed"))
    );

    let nothing = &scene.nodes[2];
    assert_eq!(nothing.rotation, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(nothing.scale, [0.0; 3]);
}

/// **A metal written in the older specular-glossiness model stays a
/// metal.** It used to come back as a black non-metal: the specular
/// colour, which is where a metal's whole appearance is, was ignored.
#[test]
fn a_specular_glossiness_metal_stays_a_metal() {
    let document = br#"{"asset":{"version":"2.0"},
        "extensionsUsed":["KHR_materials_pbrSpecularGlossiness"],
        "images":[{"uri":"sg.png"}],"textures":[{"source":0}],
        "materials":[
        {"extensions":{"KHR_materials_pbrSpecularGlossiness":{
            "diffuseFactor":[0,0,0,1],"specularFactor":[1,0.77,0.34],"glossinessFactor":0.9,
            "specularGlossinessTexture":{"index":0}}}},
        {"extensions":{"KHR_materials_pbrSpecularGlossiness":{
            "diffuseFactor":[0.5,0.1,0.1,1],"specularFactor":[0.04,0.04,0.04],
            "glossinessFactor":0.25}}}]}"#;
    let scene = import::gltf(document, &ImportOptions::default()).expect("imports");
    let gold = &scene.materials[0];
    assert!(gold.metallic > 0.95, "{}", gold.metallic);
    for (found, wanted) in gold.base_color.iter().zip([1.0, 0.77, 0.34, 1.0]) {
        assert!((found - wanted).abs() < 0.05, "{:?}", gold.base_color);
    }
    assert!((gold.roughness - 0.1).abs() < 1e-6);
    let plastic = &scene.materials[1];
    assert_eq!(plastic.metallic, 0.0);
    for (found, wanted) in plastic.base_color.iter().zip([0.5, 0.1, 0.1, 1.0]) {
        assert!((found - wanted).abs() < 0.01, "{:?}", plastic.base_color);
    }
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("specular-glossiness texture")),
        "{:?}",
        scene.report.notes
    );
}

/// **A texture keeps the plain image beside the one behind an
/// extension**, so something can still be shown when the extension's
/// encoding cannot be decoded.
#[test]
fn a_texture_keeps_the_plain_image_it_can_fall_back_on() {
    let document = br#"{"asset":{"version":"2.0"},"extensionsUsed":["EXT_texture_webp"],
        "images":[{"uri":"data:image/png;base64,iVBORw0KGgo="},
                  {"uri":"data:image/webp;base64,UklGRgAAAABXRUJQ"}],
        "textures":[{"source":0,"extensions":{"EXT_texture_webp":{"source":1}}},
                    {"source":0},
                    {"extensions":{"EXT_texture_webp":{"source":1}}}]}"#;
    let mut scene = import::gltf(document, &ImportOptions::default()).expect("imports");
    scene.report = renew_mesh::scene::Report::default();
    assert_eq!(scene.images[1].media_type.as_deref(), Some("image/webp"));
    let both = &scene.textures[0];
    assert_eq!((both.image, both.fallback_image), (Some(1), Some(0)));
    assert_eq!(
        (scene.textures[1].image, scene.textures[1].fallback_image),
        (Some(0), None)
    );
    assert_eq!(
        (scene.textures[2].image, scene.textures[2].fallback_image),
        (Some(1), None)
    );
    assert_eq!(through_export(&scene), scene);
    assert_eq!(cooked::read(&cooked::write(&scene)), Ok(scene));
}

/// **The exporter writes only what the format allows**, whatever the
/// scene holds: no accessor of nothing, no mesh without a primitive, no
/// `extras` text that is not a JSON value, and views that say what they
/// are for.
#[test]
fn the_exporter_writes_only_what_the_format_allows() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let times = b.floats(&[0.0, 1.0]);
    let moves = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{times},"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":{moves},"componentType":5126,"count":2,"type":"VEC3"}}],
        "images":[{{"uri":"data:image/png;base64,iVBORw0KGgo="}}],
        "meshes":[{{"primitives":[{{"attributes":{{}}}},{{"attributes":{{"POSITION":0}}}}]}},
                  {{"primitives":[{{"attributes":{{}}}}]}}],
        "nodes":[{{"mesh":0}},{{"mesh":1}}],
        "animations":[{{"samplers":[{{"input":1,"output":2}}],"channels":[
            {{"sampler":0,"target":{{"node":0,"path":"translation"}}}},
            {{"sampler":0,"target":{{"node":1,"path":"scale"}}}}]}}]"#
    ));
    let mut scene = import::gltf(
        &bytes,
        &ImportOptions {
            keep_images: false,
            ..ImportOptions::default()
        },
    )
    .expect("imports");
    assert_eq!(
        scene.meshes[0].submeshes.len(),
        2,
        "the empty primitive keeps its place"
    );
    assert!(scene.meshes[1].is_empty());

    let written = renew_mesh::export::glb(&scene).expect("a small file");
    let json = json_of(&written);
    assert!(!json.contains(r#""count":0"#), "{json}");
    assert!(!json.contains(r#""byteLength":0"#), "{json}");
    assert!(!json.contains(r#""primitives":[]"#), "{json}");
    assert!(json.contains(r#""target":34962"#) && json.contains(r#""target":34963"#));
    // Two tracks keyed at the same times share one list of them: the
    // positions, the normals computed for them, the indices, one list of
    // times and two of values.
    let parsed = renew_json::Json::parse(json.as_bytes()).expect("the exporter writes JSON");
    assert_eq!(
        parsed.root().get("accessors").map(renew_json::Value::len),
        Some(6)
    );
    assert_eq!(
        parsed.root().get("meshes").map(renew_json::Value::len),
        Some(1)
    );

    let back = import::gltf(&written, &ImportOptions::default()).expect("and reads it back");
    assert_eq!(back.meshes.len(), 1);
    assert_eq!(back.nodes[0].mesh, Some(0));
    assert_eq!(
        back.nodes[1].mesh, None,
        "the mesh with nothing to draw is gone"
    );
    assert_eq!(back.clips[0].tracks.len(), 2);
    // An image left with neither bytes nor a name has no source the
    // format can state, so it is not written -- not as `"uri":""`, which
    // names the document itself.
    assert!(!json.contains(r#""uri":"""#), "{json}");
    assert!(back.images.is_empty());
    assert!(back.report.missing_images.is_empty());

    // Text that is not one JSON value is refused where a scene is
    // checked and left out where one is written.
    scene.nodes[0].extras = Some(r#"1,"mesh":7,"x":{"#.to_owned());
    assert!(matches!(
        scene.validate(),
        Err(renew_mesh::scene::SceneError::NotJson {
            what: "node",
            index: 0
        })
    ));
    assert!(cooked::read(&cooked::write(&scene)).is_err());
    let written = renew_mesh::export::glb(&scene).expect("a small file");
    assert!(!json_of(&written).contains("extras"));
    import::gltf(&written, &ImportOptions::default()).expect("the document still parses");
}

/// **The buffer a compressed asset would occupy uncompressed is never
/// fetched**, whether or not it names a file: not shipping that file is
/// the point of compressing.
#[test]
fn a_fallback_buffer_is_never_fetched() {
    let document = br#"{"asset":{"version":"2.0"},
        "extensionsUsed":["EXT_meshopt_compression"],
        "buffers":[{"uri":"model.fallback.bin","byteLength":36,
            "extensions":{"EXT_meshopt_compression":{"fallback":true}}}]}"#;
    let mut asked = false;
    import::gltf_with(document, &ImportOptions::default(), &mut |_| {
        asked = true;
        None
    })
    .expect("a file that is not needed is not required");
    assert!(!asked);
}

/// **A unit scale that is not a size is refused by name**, and one that
/// is carries the lights with it.
#[test]
fn a_unit_scale_that_is_not_a_size_is_refused() {
    let document = br#"{"asset":{"version":"2.0"},
        "extensions":{"KHR_lights_punctual":{"lights":[
            {"type":"point","intensity":40,"range":12},
            {"type":"directional","intensity":3}]}},
        "nodes":[{"translation":[10,0,0],
            "extensions":{"KHR_lights_punctual":{"light":0}}}]}"#;
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let options = ImportOptions {
            scale,
            ..ImportOptions::default()
        };
        assert_eq!(
            import::gltf(document, &options),
            Err(GltfError::FactorOutOfRange { field: "scale" }),
            "{scale}"
        );
        assert!(import::model(document, &options, &mut |_| None).is_err());
    }
    let scene = import::gltf(
        document,
        &ImportOptions {
            scale: 0.5,
            ..ImportOptions::default()
        },
    )
    .expect("imports");
    assert_eq!(scene.nodes[0].translation, [5.0, 0.0, 0.0]);
    // Half the distance at a quarter of the intensity is the same light
    // on the same surface.
    assert_eq!(scene.lights[0].intensity, 10.0);
    assert_eq!(scene.lights[0].range, Some(6.0));
    assert_eq!(
        scene.lights[1].intensity, 3.0,
        "a directional light has no distance"
    );
}

/// **Every entry point answers for numbers that are not numbers.** None
/// of these may panic, hang or allocate on the strength of a count.
#[test]
fn hostile_numbers_get_an_answer_from_every_entry_point() {
    use renew_mesh::scene::{Node, Property, TextureTransform, Track};
    use renew_mesh::{MeshData, Submesh, meshopt};
    let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, -1.0, 0.0];

    // scene
    let mut scene = read(&skinned_strip());
    let before = scene.clone();
    for value in bad {
        scene.apply_scale(value);
        let mut out = [0.0; 4];
        scene.clips[0].tracks[0].sample(value, &mut out);
        assert!(out.iter().all(|v| v.is_finite()), "{value}: {out:?}");
        let mut posed = scene.nodes.clone();
        scene.clips[0].apply(value, &mut posed);
        let _ = TextureTransform {
            offset: [value; 2],
            rotation: value,
            scale: [value; 2],
        }
        .apply([value, 1.0]);
    }
    assert_eq!(scene, before, "a scale that is not a size changes nothing");
    assert!(scene.skin_matrices(u32::MAX, &[]).is_empty());
    assert_eq!(scene.skin_parents(u32::MAX), Vec::new());
    assert!(scene.try_flatten(0).is_err());
    let empty_track = Track {
        property: Property::Rotation,
        width: u32::MAX,
        ..Track::default()
    };
    empty_track.sample(1.0, &mut [0.0; 4]);
    let mut poisoned = scene.clone();
    poisoned.nodes[0].translation[1] = f32::NAN;
    assert!(poisoned.validate().is_err());
    let _ = poisoned.bounds();
    let _ = poisoned.flatten();
    let _ = renew_mesh::scene::world_matrices(&[Node {
        parent: Some(7),
        children: vec![9, 0],
        ..Node::default()
    }]);
    let wild = Scene::from_mesh(MeshData {
        positions: vec![[0.0; 3]; 3],
        indices: vec![0, 1, 2],
        submeshes: vec![Submesh {
            first_index: u32::MAX,
            index_count: u32::MAX,
            material: 3,
        }],
        ..MeshData::default()
    });
    assert!(wild.validate().is_err());
    let _ = wild.flatten();
    let _ = wild.bounds();
    let _ = wild.flatten_bytes();

    // ops
    let mut mesh = MeshData {
        positions: vec![
            [f32::NAN, 0.0, 0.0],
            [f32::INFINITY, 1.0, 0.0],
            [0.0, 0.0, f32::MAX],
        ],
        uv0: vec![[f32::NAN, 0.0], [1.0, f32::INFINITY], [0.0, 0.0]],
        indices: vec![0, 1, 2, 2, 1, 9],
        submeshes: vec![Submesh {
            first_index: u32::MAX,
            index_count: 3,
            material: 0,
        }],
        ..MeshData::default()
    };
    mesh.compute_normals(Normals::Smooth);
    mesh.compute_tangents();
    mesh.compute_normals(Normals::Flat);
    for value in bad.into_iter().chain([f32::MAX]) {
        mesh.scale_uniform(value);
        mesh.transform(&Mat4::from_scale(Vec3::new(value, 1.0, value)));
    }
    let _ = mesh.weld();
    let _ = mesh.remove_unused_vertices();
    let mut joined = mesh.clone();
    joined.append(&mesh);
    joined.append(&mesh);

    // cooked and export: a scene with poisoned numbers is written and
    // the reader gives an answer about what was written.
    assert!(cooked::read(&cooked::write(&poisoned)).is_err());
    let written = renew_mesh::export::glb(&poisoned).expect("a small file");
    let _ = import::gltf(&written, &ImportOptions::default());
    let written = renew_mesh::export::glb(&wild).expect("a small file");
    let _ = import::gltf(&written, &ImportOptions::default());

    // meshopt: a count no stream could fill is refused before anything
    // is allocated for it.
    for (count, stride) in [
        (usize::MAX, 4),
        (usize::MAX / 2, 8),
        (1 << 40, 12),
        (3, 0),
        (3, 257),
        (3, 5),
    ] {
        for mode in [
            meshopt::Mode::Attributes,
            meshopt::Mode::Triangles,
            meshopt::Mode::Indices,
        ] {
            let stream = [0xa0, 0xe1, 0xd1, 0, 0, 0, 0, 0];
            assert!(meshopt::decode(mode, meshopt::Filter::None, count, stride, &stream).is_err());
            assert!(meshopt::decode(mode, meshopt::Filter::None, count, stride, &[]).is_err());
        }
    }
    let mut roomy = vec![0xa0];
    roomy.resize(1 + 64 + 32, 0);
    assert_eq!(
        meshopt::decode(
            meshopt::Mode::Attributes,
            meshopt::Filter::None,
            1 << 30,
            4,
            &roomy
        ),
        Err(meshopt::MeshoptError::Truncated),
        "sixty-four bytes of stream cannot hold four gibibytes of vertices"
    );

    // import: limits of nothing refuse everything that needs something.
    let nothing = ImportOptions {
        limits: renew_mesh::import::ImportLimits {
            max_scene_bytes: 0,
            max_image_bytes: 0,
        },
        ..ImportOptions::default()
    };
    assert!(matches!(
        import::gltf(&skinned_strip(), &nothing),
        Err(GltfError::OverLimit { .. })
    ));
    let no_images = ImportOptions {
        limits: renew_mesh::import::ImportLimits {
            max_image_bytes: 4,
            ..renew_mesh::import::ImportLimits::default()
        },
        ..ImportOptions::default()
    };
    let image =
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"data:image/png;base64,iVBORw0KGgo="}]}"#;
    assert_eq!(
        import::gltf(image, &no_images),
        Err(GltfError::OverLimit {
            what: "embedded images",
            needed: 8,
            limit: 4
        })
    );
    import::gltf(image, &ImportOptions::default()).expect("eight bytes of image fit by default");

    // obj and ply: a scale that is not a size leaves the model alone.
    let ply = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\n\
               property float z\nelement face 1\nproperty list uchar int vertex_indices\n\
               end_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
    let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    for scale in bad {
        let options = renew_mesh::SoupOptions {
            scale,
            ..renew_mesh::SoupOptions::default()
        };
        let from_ply = renew_mesh::ply::read_mesh_data_with(ply.as_bytes(), &options).unwrap();
        let (from_obj, _) = renew_mesh::obj::read_mesh_data_with(obj.as_bytes(), &options).unwrap();
        if !(scale.is_finite() && scale > 0.0) {
            assert_eq!(from_ply.positions[1], [1.0, 0.0, 0.0], "{scale}");
            assert_eq!(from_obj.positions[1], [1.0, 0.0, 0.0], "{scale}");
        }
        assert!(from_ply.positions.iter().flatten().all(|v| v.is_finite()));
    }
}

/// **The default limit holds a mesh of several million vertices.** The
/// limit used to count every decode and never give anything back, so a
/// positions-only soup of 9.6 million vertices was refused at a gibibyte
/// it never came near holding.
///
/// Ignored by default because it holds three quarters of a gibibyte for
/// a moment; run it by name when the accounting changes.
#[test]
#[ignore = "holds about 750 MB while it runs"]
fn a_mesh_of_millions_of_vertices_fits_the_default_limit() {
    let mut b = Builder::default();
    let _ = b.floats(&[0.0]);
    let bytes = b.glb(
        r#""accessors":[{"componentType":5126,"count":9600000,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]"#,
    );
    let scene = import::gltf(&bytes, &ImportOptions::default()).expect("it fits in a gibibyte");
    assert_eq!(scene.meshes[0].positions.len(), 9_600_000);
    println!(
        "peak {} MiB, held {} MiB",
        scene.report.peak_bytes >> 20,
        scene.held_bytes() >> 20
    );
    assert!(scene.report.peak_bytes <= renew_mesh::import::MAX_SCENE_BYTES);
}

/// Writes a scene as a binary glTF and reads it back, with the report
/// (which is about one import run) set aside.
fn through_export(scene: &Scene) -> Scene {
    let written = renew_mesh::export::glb(scene).expect("well under four gibibytes");
    let mut back = import::gltf(&written, &ImportOptions::default())
        .expect("what the exporter writes, the importer reads");
    back.report = renew_mesh::scene::Report::default();
    back
}

#[test]
fn an_exported_scene_imports_back_equal() {
    let mut fixtures = vec![skinned_strip(), compressed_triangle()];
    // A document with morph targets and a spline, and one with lines,
    // points and an unnamed material, written the same way the tests
    // above write them.
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let up = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let times = b.floats(&[0.0, 2.0]);
    let weights = b.floats(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let order = b.shorts(&[0, 1, 2]);
    fixtures.push(b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{up},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{times},"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":{weights},"componentType":5126,"count":6,"type":"SCALAR"}},
            {{"bufferView":{order},"componentType":5123,"count":3,"type":"SCALAR"}}],
        "materials":[{{"name":"glass \"one\"","alphaMode":"BLEND","doubleSided":true,
            "emissiveFactor":[0.5,0.25,0],"extras":{{"tag":[1,2,{{"deep":null}}]}},
            "pbrMetallicRoughness":{{"baseColorFactor":[0.1,0.2,0.3,0.4],"roughnessFactor":0.35}},
            "extensions":{{"KHR_materials_transmission":{{"transmissionFactor":0.9}},
                "KHR_materials_emissive_strength":{{"emissiveStrength":3}}}}}}],
        "cameras":[{{"type":"orthographic","orthographic":{{"xmag":2,"ymag":1.5,"znear":0.1,"zfar":50}}}}],
        "meshes":[{{"name":"flag","weights":[0.25],"extras":{{"targetNames":["lift"]}},
            "primitives":[
                {{"attributes":{{"POSITION":0}},"targets":[{{"POSITION":1}}],"material":0}},
                {{"attributes":{{"POSITION":0}},"targets":[{{"POSITION":1}}]}},
                {{"mode":3,"indices":4,"attributes":{{"POSITION":0}}}},
                {{"mode":0,"attributes":{{"POSITION":0}}}}]}}],
        "nodes":[{{"name":"pole","mesh":0,"children":[1],"rotation":[0,0.6,0,0.8],"scale":[1,2,1]}},
                 {{"camera":0,"translation":[0,1.5,-4],"extras":"eye"}}],
        "scenes":[{{"name":"main","nodes":[0]}}],"scene":0,
        "animations":[{{"name":"wave","samplers":[{{"input":2,"output":3,"interpolation":"CUBICSPLINE"}}],
            "channels":[{{"sampler":0,"target":{{"node":0,"path":"weights"}}}}]}}]"#
    )));
    // A mesh built in code, wrapped in a scene and written out, reads
    // back as the same triangles with its two material slots.
    let mut built = renew_mesh::MeshData {
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..renew_mesh::MeshData::default()
    };
    built.compute_normals(Normals::Flat);
    built.submeshes = vec![
        renew_mesh::Submesh {
            first_index: 0,
            index_count: 3,
            material: 0,
        },
        renew_mesh::Submesh {
            first_index: 3,
            index_count: 3,
            material: 1,
        },
    ];
    let wrapped = Scene::from_mesh(built);
    wrapped.validate().expect("a wrapped mesh is a valid scene");
    let back = through_export(&wrapped);
    assert_eq!(back.meshes, wrapped.meshes);
    assert_eq!(back.materials.len(), 2);
    // The crate's older geometry reader was written separately and is
    // stricter about layout; it reads what the exporter writes too.
    let written = renew_mesh::export::glb(&wrapped).expect("a small file");
    let soup = renew_mesh::gltf::read(&written).expect("the strict reader accepts the export");
    assert_eq!(soup.triangles(), 2);
    assert_eq!(soup.corner_normals.len(), 6);
    let tables = renew_mesh::gltf::tables(&written, renew_mesh::gltf::ImageBytes::Counted)
        .expect("and its material tables");
    assert_eq!(tables.materials.len(), 2);
    assert_eq!(cooked::read(&cooked::write(&wrapped)), Ok(wrapped));

    for fixture in fixtures {
        let mut scene = read(&fixture);
        scene.report = renew_mesh::scene::Report::default();
        let back = through_export(&scene);
        assert_eq!(back, scene);
        // And again: what was written is stable under being read.
        assert_eq!(
            renew_mesh::export::glb(&back),
            renew_mesh::export::glb(&scene)
        );
    }
}

/// Packs elements as a compressed attribute stream, using only the
/// group width that stores whole bytes: all a fixture needs, and nothing
/// the decoder treats specially.
fn compress_attributes(elements: &[u8], stride: usize) -> Vec<u8> {
    let count = elements.len() / stride;
    assert!(count <= 16, "this helper writes one block of one group");
    let mut stream = vec![0xa0];
    for position in 0..stride {
        stream.push(0b11);
        let mut previous = 0_u8;
        for element in 0..16 {
            let value = if element < count {
                elements[element * stride + position]
            } else {
                previous
            };
            // A step from the value before, folded so that small steps
            // either way are small numbers.
            let step = value.wrapping_sub(previous);
            stream.push((step << 1) ^ 0_u8.wrapping_sub(step >> 7));
            previous = value;
        }
    }
    // The element every chain starts from: zeros, padded to the tail.
    stream.resize(stream.len() + stride.max(32), 0);
    stream
}

/// One triangle whose positions and indices are both compressed, in a
/// document that says it cannot be read without decompressing them.
fn compressed_triangle() -> Vec<u8> {
    let corners = [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let plain: Vec<u8> = corners.iter().flat_map(|v| v.to_le_bytes()).collect();
    let positions = compress_attributes(&plain, 12);
    // Header, one code ("a new triangle, described by the next byte"),
    // that byte ("its corners are the next three new vertices"), and the
    // table of common codes.
    let mut indices = vec![0xe1, 0xfe, 0x00];
    indices.extend_from_slice(&[0; 16]);

    let mut b = Builder::default();
    let positions_at = b.raw(&positions);
    let indices_at = b.raw(&indices);
    b.more_buffers.push_str(
        r#",{"byteLength":42,"extensions":{"EXT_meshopt_compression":{"fallback":true}}}"#,
    );
    b.views.push(format!(
        r#"{{"buffer":1,"byteOffset":0,"byteLength":36,"byteStride":12,"extensions":{{
            "EXT_meshopt_compression":{{"buffer":0,"byteOffset":{positions_at},"byteLength":{},
            "byteStride":12,"count":3,"mode":"ATTRIBUTES","filter":"NONE"}}}}}}"#,
        positions.len()
    ));
    b.views.push(format!(
        r#"{{"buffer":1,"byteOffset":36,"byteLength":6,"extensions":{{
            "EXT_meshopt_compression":{{"buffer":0,"byteOffset":{indices_at},"byteLength":{},
            "byteStride":2,"count":3,"mode":"TRIANGLES"}}}}}}"#,
        indices.len()
    ));
    b.glb(
        r#""extensionsUsed":["EXT_meshopt_compression"],
        "extensionsRequired":["EXT_meshopt_compression"],
        "accessors":[
            {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
            {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}]"#,
    )
}

#[test]
fn compressed_buffer_views_are_decoded_in_place() {
    let scene = import::gltf(
        &compressed_triangle(),
        &ImportOptions {
            normals: Normals::Keep,
            ..ImportOptions::default()
        },
    )
    .expect("a compressed asset imports");
    scene.validate().expect("valid");
    assert_eq!(
        scene.meshes[0].positions,
        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
    );
    assert_eq!(scene.meshes[0].indices, vec![0, 1, 2]);
    assert_eq!(scene.report.unsupported_extensions, Vec::<String>::new());
    assert_eq!(scene.report.notes, Vec::<String>::new());
}

#[test]
fn a_ply_file_keeps_its_vertices_normals_coordinates_and_colours() {
    let ply = [
        "ply",
        "format ascii 1.0",
        "element vertex 4",
        "property float x",
        "property float y",
        "property float z",
        "property float nx",
        "property float ny",
        "property float nz",
        "property float s",
        "property float t",
        "property uchar red",
        "property uchar green",
        "property uchar blue",
        "element face 1",
        "property list uchar int vertex_indices",
        "end_header",
        "0 0 0  0 0 2  0 0  255 0 0",
        "1 0 0  0 0 2  1 0  0 255 0",
        "1 1 0  0 0 2  1 1  0 0 255",
        "0 1 0  0 0 2  0 1  128 128 128",
        "4 0 1 2 3",
        "",
    ]
    .join("\n");
    let mesh = renew_mesh::ply::read_mesh_data(ply.as_bytes()).expect("an indexed PLY reads");
    assert_eq!(mesh.validate(), Ok(()));
    assert_eq!(
        mesh.positions.len(),
        4,
        "the file's own vertices, not a welded soup"
    );
    assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3], "a quad is fanned");
    assert_eq!(
        mesh.normals,
        vec![[0.0, 0.0, 1.0]; 4],
        "stated normals, made unit length"
    );
    assert_eq!(mesh.uv0[0], [0.0, 1.0], "V is flipped to a top-left origin");
    assert_eq!(mesh.colors[0], [1.0, 0.0, 0.0, 1.0]);
    assert!(
        (mesh.colors[3][0] - 0.2158).abs() < 1e-3,
        "display grey decoded to linear"
    );

    // The same bytes through the one door for every format.
    let scene = import::model(ply.as_bytes(), &ImportOptions::default(), &mut |_| None)
        .expect("a PLY imports as a scene");
    assert_eq!(scene.meshes[0].colors.len(), 4);
    assert_eq!(
        scene.meshes[0].tangents.len(),
        4,
        "tangents follow from normals and coordinates"
    );

    // An index naming a vertex that is not there is refused, not read.
    let stray = ply.replace("4 0 1 2 3", "4 0 1 2 9");
    assert_eq!(
        renew_mesh::ply::read_mesh_data(stray.as_bytes()),
        Err(MeshError::IndexOutOfRange {
            index: 9,
            count: 4,
            face: 0
        })
    );
}

/// **No single changed byte makes either reader panic.** Each fixture is
/// small enough to try every position, and a debug build turns an
/// arithmetic overflow into a panic, so this is also the check that
/// every offset computed from the file is bounded before it is used.
#[test]
fn no_single_changed_byte_makes_a_reader_panic() {
    let fixture = skinned_strip();
    for whole in [&fixture, &compressed_triangle()] {
        for at in 0..whole.len() {
            for value in [0x00, 0xFF, whole[at] ^ 0x01, whole[at].wrapping_add(7)] {
                let mut changed = whole.clone();
                changed[at] = value;
                if let Ok(scene) = import::gltf(&changed, &ImportOptions::default()) {
                    scene.validate().expect("whatever imports is a valid scene");
                    let _ = scene.flatten();
                }
            }
        }
    }

    // A cooked file with a damaged payload and a checksum made to agree
    // reaches the decoder and the validation behind it.
    let mut scene = read(&fixture);
    scene.report = renew_mesh::scene::Report::default();
    let whole = cooked::write(&scene);
    for at in cooked::HEADER_LEN..whole.len() {
        for value in [0x00, 0xFF, whole[at] ^ 0x80] {
            let mut changed = whole.clone();
            changed[at] = value;
            let sum = cooked::crc32(&changed[cooked::HEADER_LEN..]);
            changed[20..24].copy_from_slice(&sum.to_le_bytes());
            if let Ok(back) = cooked::read(&changed) {
                back.validate()
                    .expect("whatever reads back is a valid scene");
                let _ = back.flatten();
                let _ = back.bounds();
            }
        }
    }
}

/// Every `.glb` and `.gltf` under `directory`, found without following
/// anything but plain directories.
fn models_under(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            models_under(&path, found);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("glb") || e.eq_ignore_ascii_case("gltf"))
        {
            found.push(path);
        }
    }
}

/// Imports every model under the directory `RENEW_MESH_MODELS` names,
/// and holds each to the importer's promises. Skipped when it is unset.
#[test]
fn real_models_import_validate_flatten_and_cook() {
    let Some(directory) = std::env::var_os("RENEW_MESH_MODELS") else {
        return;
    };
    let mut paths = Vec::new();
    models_under(std::path::Path::new(&directory), &mut paths);
    paths.sort();
    let mut imported = 0;
    let mut totals = [0_usize; 6];
    let mut seconds = [0.0_f64; 2];
    let mut sizes = [0_usize; 2];
    let mut tangents = [0_usize; 2];
    let mut climbing = 0_usize;
    let mut renumbered = 0_usize;
    let root = std::path::Path::new(&directory);
    for path in &paths {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let parent = path.parent().map(std::path::Path::to_path_buf);
        // Names may climb to the root the models were found under, and
        // no further: a model kept beside a shared texture folder finds
        // its textures there.
        let levels = parent
            .as_deref()
            .and_then(|folder| folder.strip_prefix(root).ok())
            .map_or(0, |below| below.components().count() as u32);
        let options = ImportOptions {
            uris: import::UriPolicy::Within { levels },
            ..ImportOptions::default()
        };
        let started = std::time::Instant::now();
        let result = import::gltf_with(&bytes, &options, &mut |uri| {
            if uri.starts_with("../") {
                climbing += 1;
            }
            std::fs::read(parent.as_ref()?.join(uri)).ok()
        });
        seconds[0] += started.elapsed().as_secs_f64();
        sizes[0] += bytes.len();
        let mut scene = match result {
            Ok(scene) => scene,
            Err(refusal) => panic!("{}: {refusal}", path.display()),
        };
        if let Err(broken) = scene.validate() {
            panic!("{}: {broken}", path.display());
        }
        // No image that is there, inside the root, is left behind.
        for name in &scene.report.missing_images {
            let inside_root = import::within(name, levels).is_some();
            let there = parent
                .as_ref()
                .is_some_and(|folder| folder.join(name).is_file());
            assert!(
                !(inside_root && there),
                "{}: `{name}` was not read",
                path.display()
            );
        }
        // The exporter wrote each position accessor's extent beside it,
        // which is ground truth for whatever decoding stood in between.
        assert!(
            !scene
                .report
                .notes
                .iter()
                .any(|note| note.contains("min and max")),
            "{}: {:?}",
            path.display(),
            scene.report.notes
        );
        let flat = scene.flatten();
        assert_eq!(flat.validate(), Ok(()), "{}", path.display());

        // Where a file states tangents over texture coordinates that
        // define one, they are ground truth for the ones this crate
        // computes. Many models map every face to a single texel of a
        // palette, which defines none: those vertices are left out.
        let authored = import::gltf_with(
            &bytes,
            &ImportOptions {
                tangents: false,
                keep_images: false,
                ..ImportOptions::default()
            },
            &mut |_| None,
        );
        for mesh in authored.iter().flat_map(|scene| &scene.meshes) {
            if mesh.tangents.is_empty() || mesh.uv0.is_empty() {
                continue;
            }
            let mut defined = vec![true; mesh.positions.len()];
            for triangle in mesh.indices.as_chunks::<3>().0 {
                let [a, b, c] = triangle.map(|at| mesh.uv0[at as usize]);
                let area = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
                if area.abs() < 1e-9 {
                    for &at in triangle {
                        defined[at as usize] = false;
                    }
                }
            }
            let mut computed = mesh.clone();
            computed.compute_tangents();
            for (at, (file, ours)) in mesh.tangents.iter().zip(&computed.tangents).enumerate() {
                if defined[at] {
                    tangents[0] += 1;
                    tangents[1] += usize::from(file[3] == ours[3]);
                }
            }
        }
        for (index, mesh) in scene.meshes.iter().enumerate() {
            if mesh.is_empty() {
                continue;
            }
            assert_eq!(
                mesh.normals.len(),
                mesh.positions.len(),
                "{} mesh {index}",
                path.display()
            );
            for normal in &mesh.normals {
                let length = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
                assert!(
                    (length - 1.0).abs() < 1e-3,
                    "{} mesh {index}",
                    path.display()
                );
            }
            for weights in &mesh.weights {
                assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-4);
            }
        }
        scene.report = renew_mesh::scene::Report::default();
        // An image fetched from beside the model is embedded when the
        // scene is written, so it comes back without the name it was
        // fetched by. Everything else comes back as it was.
        let mut embedded = scene.clone();
        for image in &mut embedded.images {
            if !image.bytes.is_empty() {
                image.uri = None;
            }
        }
        // A mesh with nothing to draw (the format forbids one, and some
        // files have them) is left out by the exporter, as documented,
        // so such a scene comes back renumbered rather than equal.
        let drawless = scene
            .meshes
            .iter()
            .zip(&scene.mesh_info)
            .any(|(mesh, info)| {
                mesh.indices.is_empty() && info.lines.is_empty() && info.points.is_empty()
            });
        if drawless {
            renumbered += 1;
        } else {
            assert!(
                through_export(&scene) == embedded,
                "{}: export round trip",
                path.display()
            );
        }
        let cooked = cooked::write(&scene);
        let started = std::time::Instant::now();
        let back = cooked::read(&cooked);
        seconds[1] += started.elapsed().as_secs_f64();
        sizes[1] += cooked.len();
        assert!(
            back.as_ref() == Ok(&scene),
            "{}: cooked round trip",
            path.display()
        );
        imported += 1;
        totals[0] += scene.meshes.len();
        totals[1] += scene
            .meshes
            .iter()
            .map(renew_mesh::MeshData::triangle_count)
            .sum::<usize>();
        totals[2] += scene.nodes.len();
        totals[3] += scene.skins.len();
        totals[4] += scene.clips.len();
        totals[5] += scene.images.len();
    }
    println!(
        "imported {imported} of {} models: {} meshes, {} triangles, {} nodes, {} skins, {} clips, {} images",
        paths.len(),
        totals[0],
        totals[1],
        totals[2],
        totals[3],
        totals[4],
        totals[5]
    );
    println!(
        "source {} bytes imported in {:.3} s; cooked {} bytes read back in {:.3} s",
        sizes[0], seconds[0], sizes[1], seconds[1]
    );
    println!(
        "{} stated tangents lie over texture coordinates that define one; computing them gives {} the same handedness",
        tangents[0], tangents[1]
    );
    println!(
        "{climbing} resources named above their model's folder were read from inside the root"
    );
    println!("{renumbered} models with a mesh that draws nothing came back renumbered from export");
    // A convention the wrong way round would agree on almost none.
    assert!(tangents[1] * 10 >= tangents[0] * 9, "{tangents:?}");
    assert_eq!(imported, paths.len());
}

/// **An instanced node keeps its morph weights.** Instancing makes the
/// node a parent whose children draw its mesh; the weights it gave that
/// mesh, and a clip animating them, now belong to those children rather
/// than refusing the whole model.
#[test]
fn an_instanced_node_keeps_its_morph_weights() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let up = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let times = b.floats(&[0.0, 1.0]);
    let weights = b.floats(&[0.0, 1.0, 1.0, 0.0]);
    let moves = b.floats(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""extensionsUsed":["EXT_mesh_gpu_instancing"],
        "accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{up},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{times},"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":{weights},"componentType":5126,"count":4,"type":"SCALAR"}},
            {{"bufferView":{moves},"componentType":5126,"count":2,"type":"VEC3"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},
            "targets":[{{"POSITION":1}},{{"POSITION":1}}]}}]}}],
        "nodes":[{{"mesh":0,"weights":[0.5,0.25],"translation":[0,2,0],"extensions":{{
            "EXT_mesh_gpu_instancing":{{"attributes":{{"TRANSLATION":2}}}}}}}}],
        "animations":[{{"samplers":[{{"input":3,"output":4}},{{"input":3,"output":5}}],"channels":[
            {{"sampler":0,"target":{{"node":0,"path":"weights"}}}},
            {{"sampler":1,"target":{{"node":0,"path":"translation"}}}}]}}]"#
    ));
    let scene = read(&bytes);
    assert_eq!(scene.nodes.len(), 4);
    assert_eq!(scene.nodes[0].mesh, None);
    assert!(scene.nodes[0].weights.is_empty());
    for child in &scene.nodes[1..] {
        assert_eq!(child.mesh, Some(0));
        assert_eq!(child.weights, vec![0.5, 0.25]);
    }
    // The weights track goes to each instance; the parent's own
    // transform is still animated on the parent.
    let tracks = &scene.clips[0].tracks;
    let weighted: Vec<u32> = tracks
        .iter()
        .filter(|t| t.property == Property::Weights)
        .map(|t| t.node)
        .collect();
    assert_eq!(weighted, vec![1, 2, 3]);
    assert!(
        tracks
            .iter()
            .any(|t| t.property == Property::Translation && t.node == 0)
    );
    assert_eq!(tracks[0].values, vec![0.0, 1.0, 1.0, 0.0]);
}

/// **A joint that mirrors keeps its triangles facing out.** A mirrored
/// node's triangles are re-wound when flattened; a mirrored joint's are
/// now too, so the flattened surface and its normals agree.
#[test]
fn a_mirroring_joint_keeps_skinned_triangles_facing_out() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let normals = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
    let joints = b.view(&[0; 12]);
    let weights = b.floats(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{normals},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{joints},"componentType":5121,"count":3,"type":"VEC4"}},
            {{"bufferView":{weights},"componentType":5126,"count":3,"type":"VEC4"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"JOINTS_0":2,"WEIGHTS_0":3}}}}]}}],
        "skins":[{{"joints":[1]}}],
        "nodes":[{{"mesh":0,"skin":0}},{{"scale":[-1,1,1]}}],
        "scenes":[{{"nodes":[0,1]}}]"#
    ));
    let flat = read(&bytes).flatten();
    assert_eq!(flat.triangle_count(), 1);
    assert!(
        (flat.positions[1][0] + 1.0).abs() < 1e-6,
        "{:?}",
        flat.positions
    );
    assert!(
        faces_plus_z(&flat),
        "{:?} {:?}",
        flat.positions,
        flat.indices
    );
    assert!(flat.normals.iter().all(|n| n[2] > 0.999));
}

/// **What `validate` passes, the importer reads back.** A perspective
/// camera the importer refuses -- no field of view, a near plane at or
/// behind the eye, a far plane before the near one, an aspect that is not
/// a size -- is refused by the scene's own check, and so is never cooked
/// or exported.
#[test]
fn a_camera_the_importer_refuses_is_refused_by_validate() {
    let document = br#"{"asset":{"version":"2.0"},"cameras":[
        {"type":"perspective","perspective":{"yfov":0.8,"znear":0.1,"zfar":50,"aspectRatio":1.5}}],
        "nodes":[{"camera":0}]}"#;
    let scene = read(document);
    let back = import::gltf(
        &renew_mesh::export::glb(&scene).expect("writes"),
        &ImportOptions::default(),
    )
    .expect("reads back");
    assert_eq!(back.cameras, scene.cameras);
    for (yfov, aspect, znear, zfar) in [
        (-1.0, None, 0.1, None),
        (0.0, None, 0.1, None),
        (0.8, Some(-2.0), 0.1, None),
        (0.8, None, -0.1, None),
        (0.8, None, 0.1, Some(-5.0)),
        (0.8, None, 0.1, Some(0.1)),
    ] {
        let mut bad = scene.clone();
        bad.cameras[0].projection = Projection::Perspective {
            yfov,
            aspect,
            znear,
            zfar,
        };
        assert!(
            bad.validate().is_err(),
            "{yfov} {aspect:?} {znear} {zfar:?}"
        );
        bad.report = renew_mesh::scene::Report::default();
        assert!(cooked::read(&cooked::write(&bad)).is_err());
    }
}

/// **A line set keeps only the vertices its segments name.** The odd last
/// index of a list of lines is no segment, and its vertex used to stay
/// behind, so writing the set out and reading it back changed it.
#[test]
fn a_line_list_keeps_only_the_vertices_its_segments_name() {
    let mut b = Builder::default();
    let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
    let one = b.floats(&[5.0, 0.0, 0.0]);
    let bytes = b.glb(&format!(
        r#""accessors":[
            {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
            {{"bufferView":{one},"componentType":5126,"count":1,"type":"VEC3"}}],
        "meshes":[{{"primitives":[{{"mode":1,"attributes":{{"POSITION":0}}}},
                                  {{"mode":1,"attributes":{{"POSITION":1}}}},
                                  {{"mode":0,"attributes":{{"POSITION":1}}}}]}}],
        "nodes":[{{"mesh":0}}]"#
    ));
    let scene = read(&bytes);
    let lines = &scene.mesh_info[0].lines;
    assert_eq!(lines.len(), 1, "a single vertex makes no segment");
    assert_eq!(lines[0].positions, vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]]);
    assert_eq!(lines[0].indices, vec![0, 1]);
    let written = renew_mesh::export::glb(&scene).expect("writes");
    let json = json_of(&written);
    assert!(!json.contains(r#""count":0"#), "{json}");
    let back = import::gltf(&written, &ImportOptions::default()).expect("reads back");
    assert_eq!(back.mesh_info[0].lines, scene.mesh_info[0].lines);
    assert_eq!(back.mesh_info[0].points, scene.mesh_info[0].points);

    // A set with no segment that a scene was given by hand is not
    // written as empty accessors either.
    let mut by_hand = scene.clone();
    by_hand.mesh_info[0].lines[0].indices.clear();
    by_hand.mesh_info[0].points[0].positions.clear();
    by_hand.mesh_info[0].points[0].colors.clear();
    let json = json_of(&renew_mesh::export::glb(&by_hand).expect("writes"));
    assert!(!json.contains(r#""count":0"#), "{json}");
    assert!(!json.contains(r#""byteLength":0"#), "{json}");
}
