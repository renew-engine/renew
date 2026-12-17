#![allow(
    clippy::assert_is_empty,
    clippy::format_push_string,
    clippy::field_reassign_with_default
)]
//! The binary glTF writer, on scenes built by hand so that every table and
//! every extension it can write is written, then read back by the importer.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use renew_math::Mat4;
use renew_mesh::export::{self, ExportError};
use renew_mesh::import::{self, ImportOptions};
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{
    Camera, Clip, Filter, Image, Interpolation, Light, LightKind, LineSet, Material, MeshInfo,
    MipFilter, MorphTarget, Node, PointSet, Projection, Property, Sampler, Scene, SceneRoots, Skin,
    Texture, TextureSlot, TextureTransform, Track, Wrap,
};
use renew_mesh::{MeshData, Submesh};

fn slot(texture: u32) -> TextureSlot {
    TextureSlot {
        texture,
        uv_set: 0,
        transform: None,
    }
}

fn image(name: &str, media: &str, bytes: &[u8]) -> Image {
    Image {
        name: Some(name.to_owned()),
        media_type: Some(media.to_owned()),
        uri: None,
        bytes: bytes.to_vec(),
    }
}

/// A triangle carrying every vertex stream the format has.
fn triangle() -> MeshData {
    MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        uv0: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        uv1: vec![[0.5, 0.5], [1.0, 0.5], [0.5, 1.0]],
        colors: vec![[1.0, 0.5, 0.25, 1.0]; 3],
        joints: vec![[0, 0, 0, 0]; 3],
        weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
        indices: vec![0, 1, 2],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 3,
            material: 0,
        }],
    }
}

fn rich_scene() -> Scene {
    let mut scene = Scene::default();
    // Odd lengths force padding before the view that follows.
    scene.images = vec![
        image("web", "image/webp", &[1, 2, 3]),
        image("basis", "image/ktx2", &[4, 5, 6, 7, 8]),
        Image {
            name: None,
            media_type: Some("image/png".to_owned()),
            uri: Some("dir/my 100%.png".to_owned()),
            bytes: Vec::new(),
        },
        image("avif", "image/avif", &[9, 9]),
        image("dds", "image/vnd-ms.dds", &[7]),
        image("plain", "image/png", &[1, 1, 1, 1]),
    ];
    scene.samplers = Vec::new();
    for (mag, min, mip, wrap_u, wrap_v) in [
        (
            Filter::Nearest,
            Filter::Nearest,
            MipFilter::None,
            Wrap::Repeat,
            Wrap::MirroredRepeat,
        ),
        (
            Filter::Linear,
            Filter::Linear,
            MipFilter::None,
            Wrap::ClampToEdge,
            Wrap::Repeat,
        ),
        (
            Filter::Nearest,
            Filter::Nearest,
            MipFilter::Nearest,
            Wrap::Repeat,
            Wrap::Repeat,
        ),
        (
            Filter::Linear,
            Filter::Linear,
            MipFilter::Nearest,
            Wrap::Repeat,
            Wrap::Repeat,
        ),
        (
            Filter::Nearest,
            Filter::Nearest,
            MipFilter::Linear,
            Wrap::Repeat,
            Wrap::Repeat,
        ),
        (
            Filter::Linear,
            Filter::Linear,
            MipFilter::Linear,
            Wrap::Repeat,
            Wrap::Repeat,
        ),
    ] {
        scene.samplers.push(Sampler {
            mag,
            min,
            mip,
            wrap_u,
            wrap_v,
        });
    }
    scene.textures = vec![
        Texture {
            name: Some("webp with a fallback".to_owned()),
            image: Some(0),
            fallback_image: Some(5),
            sampler: Some(0),
        },
        Texture {
            name: None,
            image: Some(1),
            fallback_image: None,
            sampler: Some(1),
        },
        Texture {
            name: None,
            image: Some(2),
            fallback_image: None,
            sampler: Some(2),
        },
        Texture {
            name: None,
            image: Some(3),
            fallback_image: None,
            sampler: Some(3),
        },
        Texture {
            name: None,
            image: Some(4),
            fallback_image: None,
            sampler: Some(4),
        },
        Texture {
            name: None,
            image: Some(5),
            fallback_image: None,
            sampler: Some(5),
        },
    ];
    let moved = TextureSlot {
        texture: 2,
        uv_set: 1,
        transform: Some(TextureTransform {
            offset: [0.25, 0.5],
            rotation: 0.5,
            scale: [2.0, 3.0],
        }),
    };
    scene.materials = vec![
        Material {
            name: Some("every slot".to_owned()),
            base_color: [0.5, 0.25, 0.75, 0.5],
            metallic: 0.5,
            roughness: 0.25,
            emissive: [0.1, 0.2, 0.3],
            emissive_strength: 2.0,
            transmission: 0.5,
            ior: 1.25,
            clearcoat: 0.5,
            clearcoat_roughness: 0.25,
            specular: 0.5,
            specular_color: [0.5, 0.25, 1.0],
            alpha: Alpha::Mask { cutoff: 0.25 },
            double_sided: true,
            unlit: true,
            base_color_texture: Some(moved),
            metallic_roughness_texture: Some(slot(1)),
            normal_texture: Some(slot(3)),
            normal_scale: 0.5,
            occlusion_texture: Some(slot(4)),
            occlusion_strength: 0.75,
            emissive_texture: Some(slot(5)),
            extras: Some("{\"tag\":1}".to_owned()),
        },
        Material {
            alpha: Alpha::Blend,
            ..Material::default()
        },
    ];
    scene.meshes = vec![triangle(), triangle()];
    scene.mesh_info = vec![
        MeshInfo {
            name: Some("back\\slash \"quote\"\n\r\t\u{1} line".to_owned()),
            extras: None,
            morph_targets: vec![MorphTarget {
                positions: vec![[0.0, 0.0, 0.5]; 3],
                normals: vec![[0.0, 1.0, 0.0]; 3],
                tangents: vec![[1.0, 0.0, 0.0]; 3],
            }],
            morph_weights: vec![0.25],
            morph_names: vec!["smile".to_owned()],
            lines: vec![LineSet {
                positions: vec![[0.0; 3], [1.0; 3]],
                colors: vec![[1.0, 0.0, 0.0, 1.0]; 2],
                indices: vec![0, 1],
                material: 1,
            }],
            points: vec![PointSet {
                positions: vec![[2.0; 3]],
                colors: vec![[0.0, 1.0, 0.0, 1.0]],
                material: 1,
            }],
        },
        MeshInfo::default(),
    ];
    scene.meshes[1].submeshes[0].material = 1;
    scene.skins = vec![Skin {
        name: Some("skin".to_owned()),
        joints: vec![1],
        inverse_bind: vec![Mat4::IDENTITY],
        skeleton: Some(0),
    }];

    scene.cameras = vec![
        Camera {
            name: Some("persp".to_owned()),
            projection: Projection::Perspective {
                yfov: 1.0,
                aspect: Some(1.5),
                znear: 0.5,
                zfar: Some(50.0),
            },
        },
        Camera {
            name: None,
            projection: Projection::Perspective {
                yfov: 0.5,
                aspect: None,
                znear: 0.1,
                zfar: None,
            },
        },
        Camera {
            name: None,
            projection: Projection::Orthographic {
                xmag: 2.0,
                ymag: 3.0,
                znear: 0.25,
                zfar: 20.0,
            },
        },
    ];
    scene.lights = vec![
        Light {
            name: Some("sun".to_owned()),
            color: [1.0, 0.5, 0.25],
            intensity: 3.0,
            range: None,
            kind: LightKind::Directional,
        },
        Light {
            name: None,
            color: [1.0; 3],
            intensity: 2.0,
            range: Some(10.0),
            kind: LightKind::Point,
        },
        Light {
            name: None,
            color: [0.5; 3],
            intensity: 1.0,
            range: Some(4.0),
            kind: LightKind::Spot {
                inner_cone: 0.25,
                outer_cone: 0.5,
            },
        },
    ];
    scene.nodes = vec![
        Node {
            name: Some("root".to_owned()),
            children: vec![2],
            mesh: Some(0),
            skin: Some(0),
            light: Some(0),
            weights: vec![0.5],
            extras: Some("{\"n\":true}".to_owned()),
            ..Node::default()
        },
        Node {
            name: Some("camera".to_owned()),
            camera: Some(0),
            light: Some(1),
            ..Node::default()
        },
        Node {
            name: Some("child".to_owned()),
            parent: Some(0),
            mesh: Some(1),
            light: Some(2),
            camera: Some(2),
            ..Node::default()
        },
    ];
    scene.roots = vec![0];
    scene.scenes = vec![SceneRoots {
        name: Some("other".to_owned()),
        nodes: vec![1],
    }];
    scene.clips = vec![Clip {
        name: Some("move".to_owned()),
        duration: 1.0,
        tracks: vec![
            Track {
                node: 0,
                property: Property::Translation,
                interpolation: Interpolation::Step,
                width: 3,
                times: vec![0.0, 1.0],
                values: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            },
            Track {
                node: 0,
                property: Property::Weights,
                interpolation: Interpolation::Linear,
                width: 1,
                times: vec![0.0, 1.0],
                values: vec![0.0, 1.0],
            },
        ],
    }];
    scene
}

#[test]
fn a_scene_with_every_table_is_written_and_read_back_whole() {
    let scene = rich_scene();
    scene.validate().expect("the fixture is a valid scene");
    let bytes = export::glb(&scene).expect("the scene fits the format");
    let back = import::gltf(&bytes, &ImportOptions::default()).expect("the file reads back");
    back.validate().expect("what is read back is valid");

    assert_eq!(back.materials[0], scene.materials[0]);
    assert_eq!(back.materials[1].alpha, Alpha::Blend);
    assert_eq!(back.samplers, scene.samplers);
    assert_eq!(back.lights, scene.lights);
    assert_eq!(back.cameras, scene.cameras);
    assert_eq!(back.skins[0].joints, [1]);
    assert_eq!(back.skins[0].skeleton, Some(0));
    assert_eq!(back.meshes[0], scene.meshes[0]);
    assert_eq!(back.mesh_info[0].name, scene.mesh_info[0].name);
    assert_eq!(back.mesh_info[0].morph_names, ["smile"]);
    assert_eq!(back.mesh_info[0].morph_weights, [0.25]);
    assert_eq!(
        back.mesh_info[0].morph_targets,
        scene.mesh_info[0].morph_targets
    );
    assert_eq!(back.mesh_info[0].lines, scene.mesh_info[0].lines);
    assert_eq!(back.mesh_info[0].points, scene.mesh_info[0].points);
    assert_eq!(back.nodes[0].weights, [0.5]);
    assert_eq!(back.nodes[0].extras.as_deref(), Some("{\"n\":true}"));
    assert_eq!(back.clips[0].tracks[0].interpolation, Interpolation::Step);
    assert_eq!(back.clips[0].tracks[1].property, Property::Weights);
    assert_eq!(back.roots, [0]);
    assert_eq!(back.scenes.len(), 2);
    assert_eq!(back.scenes[0].nodes, [1]);

    // The images keep their bytes; the one only named keeps its name, with
    // the characters a URI cannot hold spelled out and read back.
    assert_eq!(back.images[0].bytes, [1, 2, 3]);
    assert_eq!(back.images[1].bytes, [4, 5, 6, 7, 8]);
    assert_eq!(back.images[2].uri.as_deref(), Some("dir/my 100%.png"));
    assert!(back.images[2].bytes.is_empty());

    // Textures in encodings the core format cannot name go through their
    // extensions, required only when nothing plainer stands behind them.
    assert_eq!(back.textures[0].image, Some(0));
    assert_eq!(back.textures[0].fallback_image, Some(5));
    assert_eq!(back.textures[1].image, Some(1));
    assert_eq!(back.textures[3].image, Some(3));
    assert_eq!(back.textures[4].image, Some(4));

    let text = String::from_utf8_lossy(&bytes);
    for name in [
        "EXT_texture_webp",
        "KHR_texture_basisu",
        "EXT_texture_avif",
        "MSFT_texture_dds",
        "KHR_texture_transform",
        "KHR_materials_unlit",
        "KHR_materials_ior",
        "KHR_materials_clearcoat",
        "KHR_materials_specular",
        "KHR_lights_punctual",
    ] {
        assert!(text.contains(name), "{name} is declared");
    }
    assert!(
        text.contains("\"extensionsRequired\":[\"KHR_texture_basisu\""),
        "only the texture with no fallback is required"
    );
    assert!(text.contains("back\\\\slash \\\"quote\\\"\\n\\r\\t\\u0001 line"));
    assert!(text.contains("dir/my%20100%25.png"));
}

#[test]
fn a_scene_that_ends_on_an_odd_sized_image_is_padded_to_a_word() {
    let scene = Scene {
        images: vec![image("only", "image/png", &[1, 2, 3])],
        ..Scene::default()
    };
    let bytes = export::glb(&scene).expect("fits");
    assert_eq!(bytes.len() % 4, 0, "the whole container is word aligned");
    let back = import::gltf(&bytes, &ImportOptions::default()).expect("reads back");
    assert_eq!(back.images[0].bytes, [1, 2, 3]);
}

#[test]
fn a_scene_too_large_for_the_format_says_how_large() {
    let error = ExportError::TooLarge {
        bytes: 5_000_000_000,
    };
    let text = error.to_string();
    assert!(text.contains("5000000000"));
    assert!(text.contains("4294967295"));
}

#[test]
fn a_skin_with_no_bind_matrices_is_written_without_them_and_reads_as_identity() {
    let mut scene = Scene::default();
    scene.nodes = vec![Node::default(), Node::default()];
    scene.roots = vec![0, 1];
    scene.skins = vec![Skin {
        name: None,
        joints: vec![0, 1],
        inverse_bind: Vec::new(),
        skeleton: None,
    }];
    let bytes = export::glb(&scene).expect("fits");
    assert!(!String::from_utf8_lossy(&bytes).contains("inverseBindMatrices"));
    let back = import::gltf(&bytes, &ImportOptions::default()).expect("reads back");
    assert_eq!(back.skins[0].joints, [0, 1]);
    assert_eq!(back.skins[0].inverse_bind, [Mat4::IDENTITY; 2]);
}
