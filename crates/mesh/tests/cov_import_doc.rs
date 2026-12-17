#![allow(clippy::assert_is_empty)]
//! The glTF importer's refusals and conversions that a well-formed model
//! never meets, each pinned on a document small enough to read by eye:
//! what an accessor, a sampler, an image, a material, a camera or a light
//! says that cannot be honoured, and what the importer answers.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use renew_mesh::gltf::GltfError;
use renew_mesh::import::{self, ImportLimits, ImportOptions, UriPolicy};
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{Filter, LightKind, MipFilter, Projection, Scene, Wrap};
use renew_mesh::{AccessorError, MeshError};

/// A buffer grown one view at a time, and the document that describes it.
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

    fn view(&mut self, data: &[u8]) -> usize {
        self.view_with(data, "")
    }

    fn floats(&mut self, values: &[f32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view(&bytes)
    }

    fn shorts(&mut self, values: &[u16]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.view(&bytes)
    }

    /// A document whose one buffer is carried as a `data:` URI.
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

/// One triangle: positions in view 0, indices in view 1.
fn triangle() -> Builder {
    let mut b = Builder::default();
    b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    b.shorts(&[0, 1, 2]);
    b
}

const POSITIONS: &str = r#"{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}"#;
const INDICES: &str = r#"{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}"#;
const MESH: &str = r#""meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
    "nodes":[{"mesh":0}],"scenes":[{"nodes":[0]}]"#;

/// The triangle, with `accessors` standing in for the accessor table and
/// `more` for further members.
fn document(b: Builder, accessors: &str, more: &str) -> Vec<u8> {
    b.gltf(&format!(r#""accessors":[{accessors}],{MESH}{more}"#))
}

fn plain(more: &str) -> Vec<u8> {
    document(triangle(), &format!("{POSITIONS},{INDICES}"), more)
}

fn read(bytes: &[u8]) -> Scene {
    let scene = import::gltf(bytes, &ImportOptions::default()).expect("the document imports");
    scene.validate().expect("an imported scene is valid");
    scene
}

fn refused(bytes: &[u8]) -> GltfError {
    import::gltf(bytes, &ImportOptions::default()).expect_err("the document is refused")
}

fn refused_with(bytes: &[u8], options: &ImportOptions) -> GltfError {
    import::gltf(bytes, options).expect_err("the document is refused")
}

fn sparse_positions(
    count: u32,
    indices_view: usize,
    values_view: usize,
    index_type: u32,
) -> String {
    format!(
        r#"{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","sparse":{{"count":{count},
        "indices":{{"bufferView":{indices_view},"componentType":{index_type}}},
        "values":{{"bufferView":{values_view}}}}}}}"#
    )
}

#[test]
fn a_sparse_accessor_overlays_its_values_and_refuses_what_does_not_fit() {
    let build = |indices: &[u16], values: &[f32]| {
        let mut b = triangle();
        b.shorts(indices);
        b.floats(values);
        b
    };

    // One element replaced.
    let b = build(&[1], &[5.0, 6.0, 7.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(1, 2, 3, 5123)),
        "",
    );
    let scene = read(&bytes);
    assert_eq!(scene.meshes[0].positions[1], [5.0, 6.0, 7.0]);
    assert_eq!(scene.meshes[0].positions[0], [0.0, 0.0, 0.0]);

    // More replacements than the accessor has elements.
    let b = build(&[1], &[5.0, 6.0, 7.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(4, 2, 3, 5123)),
        "",
    );
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::OutOfRange {
            needs: 4,
            available: 3
        })
    );

    // Two indices claimed, one present.
    let b = build(&[1], &[5.0, 6.0, 7.0, 1.0, 1.0, 1.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(2, 2, 3, 5123)),
        "",
    );
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::OutOfRange {
            needs: 4,
            available: 2
        })
    );

    // Two values claimed, one present.
    let b = build(&[1, 2], &[5.0, 6.0, 7.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(2, 2, 3, 5123)),
        "",
    );
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::OutOfRange {
            needs: 24,
            available: 12
        })
    );

    // An index past the end of the accessor.
    let b = build(&[9], &[5.0, 6.0, 7.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(1, 2, 3, 5123)),
        "",
    );
    assert!(matches!(
        refused(&bytes),
        GltfError::Geometry(MeshError::IndexOutOfRange {
            index: 9,
            count: 3,
            face: 0
        })
    ));

    // Indices that are not of an unsigned integer type.
    let b = build(&[1], &[5.0, 6.0, 7.0]);
    let bytes = document(
        b,
        &format!("{},{INDICES}", sparse_positions(1, 2, 3, 5126)),
        "",
    );
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::NotAnIndexType { found: 5126 })
    );
}

#[test]
fn an_accessor_whose_stride_is_smaller_than_its_element_is_refused() {
    let mut b = Builder::default();
    b.view_with(&[0; 48], r#","byteStride":4"#);
    b.shorts(&[0, 1, 2]);
    let bytes = document(b, &format!("{POSITIONS},{INDICES}"), "");
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::StrideSmallerThanElement {
            stride: 4,
            element: 12
        })
    );
}

#[test]
fn a_normalised_accessor_must_be_of_an_integer_type_that_can_be() {
    let positions =
        r#"{"bufferView":0,"componentType":5126,"normalized":true,"count":3,"type":"VEC3"}"#;
    let bytes = document(triangle(), &format!("{positions},{INDICES}"), "");
    assert_eq!(
        refused(&bytes),
        GltfError::Accessor(AccessorError::NormalizedIsMeaningless { found: 5126 })
    );
}

#[test]
fn a_sampler_outside_the_format_s_enumerations_is_refused() {
    for (sampler, field) in [
        (r#"{"magFilter":1}"#, "magFilter"),
        (r#"{"minFilter":1}"#, "minFilter"),
        (r#"{"wrapS":1}"#, "wrapS"),
        (r#"{"wrapT":1}"#, "wrapT"),
    ] {
        let bytes = plain(&format!(r#","samplers":[{sampler}]"#));
        assert_eq!(refused(&bytes), GltfError::FactorOutOfRange { field });
    }
    let bytes =
        plain(r#","samplers":[{"magFilter":9728,"minFilter":9986,"wrapS":33648,"wrapT":33071}]"#);
    let scene = read(&bytes);
    let sampler = scene.samplers[0];
    assert_eq!(sampler.mag, Filter::Nearest);
    assert_eq!(sampler.min, Filter::Nearest);
    assert_eq!(sampler.mip, MipFilter::Linear);
    assert_eq!(sampler.wrap_u, Wrap::MirroredRepeat);
    assert_eq!(sampler.wrap_v, Wrap::ClampToEdge);
}

#[test]
fn a_document_that_requires_compressed_geometry_is_refused_by_name() {
    for name in ["KHR_draco_mesh_compression", "KHR_meshopt_compression"] {
        let bytes = plain(&format!(r#","extensionsRequired":["{name}"]"#));
        assert_eq!(refused(&bytes), GltfError::Unsupported { found: name });
    }
    let scene = read(&plain(r#","extensionsRequired":["VENDOR_thing"]"#));
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note == "the document requires `VENDOR_thing`, which is not implemented")
    );
}

#[test]
fn an_image_names_its_bytes_one_way_and_a_name_is_read_with_its_escapes() {
    let both = plain(r#","images":[{"uri":"a.png","bufferView":0}]"#);
    assert_eq!(refused(&both), GltfError::ImageSource { both: true });
    let neither = plain(r#","images":[{"name":"x"}]"#);
    assert_eq!(refused(&neither), GltfError::ImageSource { both: false });

    // A name with an escape is decoded before the resolver is asked.
    let escaped = plain(r#","images":[{"uri":"my%20skin.webp"}]"#);
    let mut asked = Vec::new();
    let scene = import::gltf_with(&escaped, &ImportOptions::default(), &mut |name| {
        asked.push(name.to_owned());
        Some(vec![1, 2, 3])
    })
    .expect("imports");
    assert_eq!(asked, ["my skin.webp"]);
    assert_eq!(scene.images[0].uri.as_deref(), Some("my skin.webp"));
    assert_eq!(scene.images[0].media_type.as_deref(), Some("image/webp"));

    // An image that names nothing is an image with nothing to fetch.
    let empty = plain(r#","images":[{"uri":""}]"#);
    let scene = import::gltf_with(&empty, &ImportOptions::default(), &mut |_| {
        panic!("nothing is asked for")
    })
    .expect("imports");
    assert_eq!(scene.images[0].bytes, []);
    assert!(scene.report.missing_images.is_empty());

    // An escape spelled for a name the policy forbids is not fetched.
    let outside = plain(r#","images":[{"uri":"%2e%2e/secret.png"}]"#);
    let scene = import::gltf_with(&outside, &ImportOptions::default(), &mut |_| {
        panic!("nothing is asked for")
    })
    .expect("imports");
    assert_eq!(scene.report.missing_images, ["../secret.png"]);
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("outside the resolver's folder"))
    );
    let verbatim = ImportOptions {
        uris: UriPolicy::Verbatim,
        ..ImportOptions::default()
    };
    let scene = import::gltf_with(&outside, &verbatim, &mut |name| {
        assert_eq!(name, "../secret.png");
        Some(vec![0xFF, 0xD8, 0xFF, 0])
    })
    .expect("imports");
    assert_eq!(scene.images[0].media_type.as_deref(), Some("image/jpeg"));
}

#[test]
fn a_material_is_read_with_its_extensions_and_its_range_repaired() {
    let bytes = plain(
        r#","images":[{"uri":"a.png"}],"textures":[{"source":0}],"materials":[
        {"name":"layers","extensions":{
          "KHR_materials_clearcoat":{"clearcoatFactor":0.5,"clearcoatRoughnessFactor":0.25,
                                      "clearcoatTexture":{"index":0}},
          "KHR_materials_specular":{"specularFactor":0.5,"specularColorFactor":[0.5,-1.0,2.0]},
          "KHR_materials_transmission":{"transmissionFactor":0.75},
          "KHR_materials_ior":{"ior":1.25}}},
        {"name":"old","alphaMode":"MASK","alphaCutoff":0.25,"extensions":{
          "KHR_materials_pbrSpecularGlossiness":{"diffuseFactor":[1,0.5,0.25,1],
            "specularFactor":[0.2,0.2,0.2],"glossinessFactor":0.75,
            "diffuseTexture":{"index":0},"specularGlossinessTexture":{"index":0}}}},
        {"pbrMetallicRoughness":{"roughnessFactor":2.5}}
        ]"#,
    );
    let scene = read(&bytes);
    let layers = &scene.materials[0];
    assert_eq!(layers.clearcoat, 0.5);
    assert_eq!(layers.clearcoat_roughness, 0.25);
    assert_eq!(layers.specular, 0.5);
    assert_eq!(layers.specular_color, [0.5, 0.0, 2.0]);
    assert_eq!(layers.transmission, 0.75);
    assert_eq!(layers.ior, 1.25);
    let old = &scene.materials[1];
    assert_eq!(old.alpha, Alpha::Mask { cutoff: 0.25 });
    assert!(old.base_color_texture.is_some());
    assert!((old.roughness - 0.25).abs() < 1e-6);
    assert_eq!(scene.materials[2].roughness, 1.0);
    let notes = &scene.report.notes;
    for expected in [
        "textures of `KHR_materials_clearcoat` are not imported",
        "specular-glossiness materials were converted to metallic-roughness",
        "a specular-glossiness texture has no metallic-roughness equivalent and was not imported",
        "a material factor outside its range was brought back into it",
    ] {
        assert!(notes.iter().any(|note| note == expected), "{expected}");
    }

    let bad = plain(r#","materials":[{"alphaMode":"SOMETIMES"}]"#);
    assert_eq!(
        refused(&bad),
        GltfError::UnknownAlphaMode {
            found: "SOMETIMES".into()
        }
    );
}

#[test]
fn a_material_texture_that_samples_a_third_set_is_read_from_the_first() {
    let bytes = plain(
        r#","images":[{"uri":"a.png"}],"textures":[{"source":0}],
        "materials":[{"emissiveTexture":{"index":0,"texCoord":3},
                      "occlusionTexture":{"index":0,"strength":0.5}}]"#,
    );
    let scene = read(&bytes);
    assert_eq!(scene.materials[0].emissive_texture.expect("slot").uv_set, 0);
    assert_eq!(scene.materials[0].occlusion_strength, 0.5);
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("TEXCOORD_3"))
    );
}

#[test]
fn cameras_are_read_and_the_impossible_ones_refused() {
    let bytes = plain(
        r#","cameras":[
        {"type":"perspective","perspective":{"yfov":0.5,"znear":1.0,"aspectRatio":-1.0,"zfar":0.5}},
        {"type":"orthographic","orthographic":{"xmag":1,"ymag":2,"znear":0.1,"zfar":9}}]"#,
    );
    let scene = read(&bytes);
    assert_eq!(
        scene.cameras[0].projection,
        Projection::Perspective {
            yfov: 0.5,
            aspect: None,
            znear: 1.0,
            zfar: None
        }
    );
    assert!(matches!(
        scene.cameras[1].projection,
        Projection::Orthographic { .. }
    ));

    for (camera, expected) in [
        (
            r#"{"type":"perspective","perspective":{"yfov":0,"znear":1}}"#,
            GltfError::FactorOutOfRange {
                field: "perspective",
            },
        ),
        (
            r#"{"type":"fisheye"}"#,
            GltfError::FactorOutOfRange {
                field: "camera type",
            },
        ),
        (r"{}", GltfError::MissingField { path: "type" }),
        (
            r#"{"type":"orthographic"}"#,
            GltfError::MissingField {
                path: "orthographic",
            },
        ),
        (
            r#"{"type":"perspective"}"#,
            GltfError::MissingField {
                path: "perspective",
            },
        ),
    ] {
        let bytes = plain(&format!(r#","cameras":[{camera}]"#));
        assert_eq!(refused(&bytes), expected, "{camera}");
    }
    let bad_type = plain(r#","cameras":[{"type":5}]"#);
    assert!(matches!(refused(&bad_type), GltfError::Document(_)));
}

#[test]
fn lights_are_read_with_their_defaults_and_the_unknown_ones_refused() {
    let extension = |lights: &str| {
        format!(
            r#","extensionsUsed":["KHR_lights_punctual"],
            "extensions":{{"KHR_lights_punctual":{{"lights":[{lights}]}}}}"#
        )
    };
    let scene = read(&plain(&extension(
        r#"{"type":"spot","range":-1,"color":[2,-1,0.5],"intensity":-3},
           {"type":"spot","spot":{"innerConeAngle":3.0,"outerConeAngle":0.5}},
           {"type":"directional"}"#,
    )));
    assert_eq!(
        scene.lights[0].kind,
        LightKind::Spot {
            inner_cone: 0.0,
            outer_cone: core::f32::consts::FRAC_PI_4
        }
    );
    assert_eq!(scene.lights[0].range, None);
    assert_eq!(scene.lights[0].color, [2.0, 0.0, 0.5]);
    assert_eq!(scene.lights[0].intensity, 0.0);
    assert_eq!(
        scene.lights[1].kind,
        LightKind::Spot {
            inner_cone: 0.5,
            outer_cone: 0.5
        }
    );

    assert_eq!(
        refused(&plain(&extension(r#"{"type":"area"}"#))),
        GltfError::FactorOutOfRange {
            field: "light type"
        }
    );
    assert_eq!(
        refused(&plain(&extension(r"{}"))),
        GltfError::MissingField { path: "type" }
    );
}

#[test]
fn an_allocation_the_limit_forbids_is_refused_before_it_is_made() {
    let bytes = plain("");
    let tight = ImportOptions {
        limits: ImportLimits {
            max_scene_bytes: 64,
            ..ImportLimits::default()
        },
        ..ImportOptions::default()
    };
    assert!(matches!(
        refused_with(&bytes, &tight),
        GltfError::OverLimit { .. }
    ));
}
