//! A scene that fills every table and every optional field, built in
//! code, which passes `Scene::validate`.

use renew_math::Mat4;
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{
    Camera, Clip, Filter, Image, Interpolation, Light, LightKind, LineSet, Material, MeshInfo,
    MipFilter, MorphTarget, Node, PointSet, Projection, Property, Sampler, Scene, SceneRoots, Skin,
    Texture, TextureSlot, TextureTransform, Track, Wrap,
};
use renew_mesh::{MeshData, Submesh};

#[allow(clippy::too_many_lines)]
pub fn rich_scene() -> Scene {
    let triangle = MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        uv0: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        uv1: vec![[0.5, 0.5]; 3],
        colors: vec![[1.0, 0.5, 0.25, 1.0]; 3],
        joints: vec![[0, 1, 0, 0]; 3],
        weights: vec![[0.5, 0.5, 0.0, 0.0]; 3],
        indices: vec![0, 1, 2],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 3,
            material: 0,
        }],
    };
    let info = MeshInfo {
        name: Some("triangle".to_owned()),
        extras: Some("{\"a\":1}".to_owned()),
        morph_targets: vec![
            MorphTarget {
                positions: vec![[0.0, 0.0, 0.1]; 3],
                normals: Vec::new(),
                tangents: vec![[0.0, 0.1, 0.0]; 3],
            },
            MorphTarget {
                positions: Vec::new(),
                normals: vec![[0.1, 0.0, 0.0]; 3],
                tangents: Vec::new(),
            },
        ],
        morph_weights: vec![0.25, 0.75],
        morph_names: vec!["smile".to_owned(), "frown".to_owned()],
        lines: vec![LineSet {
            positions: vec![[0.0; 3], [1.0; 3]],
            colors: vec![[1.0; 4]; 2],
            indices: vec![0, 1],
            material: 1,
        }],
        points: vec![PointSet {
            positions: vec![[0.0; 3], [2.0; 3]],
            colors: vec![[0.0, 1.0, 0.0, 1.0]; 2],
            material: 2,
        }],
    };
    let slot = |texture: u32, uv_set: u32, transform: Option<TextureTransform>| TextureSlot {
        texture,
        uv_set,
        transform,
    };
    let opaque = Material {
        name: Some("skin".to_owned()),
        base_color_texture: Some(slot(
            0,
            0,
            Some(TextureTransform {
                offset: [0.5, 0.25],
                rotation: 0.5,
                scale: [2.0, 3.0],
            }),
        )),
        normal_texture: Some(slot(0, 1, None)),
        metallic_roughness_texture: Some(slot(0, 0, None)),
        occlusion_texture: Some(slot(0, 0, None)),
        emissive_texture: Some(slot(0, 0, None)),
        double_sided: true,
        unlit: true,
        extras: Some("[1]".to_owned()),
        ..Material::default()
    };
    let masked = Material {
        alpha: Alpha::Mask { cutoff: 0.4 },
        ..Material::default()
    };
    let blended = Material {
        alpha: Alpha::Blend,
        transmission: 0.5,
        ..Material::default()
    };
    let mut translated = Mat4::IDENTITY;
    translated.cols[3].x = 2.0;
    let mut node0 = Node {
        name: Some("body".to_owned()),
        children: vec![1],
        translation: [1.0, 2.0, 3.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0, 2.0, 1.0],
        mesh: Some(0),
        skin: Some(0),
        weights: vec![0.5, 0.5],
        extras: Some("null".to_owned()),
        ..Node::default()
    };
    node0.parent = None;
    let track = |node, property, interpolation, width, times: &[f32], values: Vec<f32>| Track {
        node,
        property,
        interpolation,
        width,
        times: times.to_vec(),
        values,
    };
    Scene {
        meshes: vec![triangle],
        mesh_info: vec![info],
        materials: vec![opaque, masked, blended],
        default_material: Some(2),
        textures: vec![Texture {
            name: Some("albedo".to_owned()),
            image: Some(0),
            fallback_image: Some(1),
            sampler: Some(0),
        }],
        samplers: vec![
            Sampler {
                mag: Filter::Nearest,
                min: Filter::Linear,
                mip: MipFilter::None,
                wrap_u: Wrap::Repeat,
                wrap_v: Wrap::MirroredRepeat,
            },
            Sampler {
                mag: Filter::Linear,
                min: Filter::Nearest,
                mip: MipFilter::Nearest,
                wrap_u: Wrap::ClampToEdge,
                wrap_v: Wrap::Repeat,
            },
            Sampler {
                mag: Filter::Linear,
                min: Filter::Linear,
                mip: MipFilter::Linear,
                wrap_u: Wrap::MirroredRepeat,
                wrap_v: Wrap::ClampToEdge,
            },
        ],
        images: vec![
            Image {
                name: Some("a".to_owned()),
                media_type: Some("image/png".to_owned()),
                uri: Some("a.png".to_owned()),
                bytes: vec![1, 2, 3, 4, 5],
            },
            Image::default(),
        ],
        nodes: vec![
            node0,
            Node {
                parent: Some(0),
                camera: Some(0),
                ..Node::default()
            },
            Node {
                light: Some(0),
                camera: Some(1),
                ..Node::default()
            },
            Node {
                light: Some(1),
                camera: Some(2),
                ..Node::default()
            },
            Node {
                light: Some(2),
                ..Node::default()
            },
        ],
        roots: vec![0, 2, 3, 4],
        scenes: vec![
            SceneRoots {
                name: Some("main".to_owned()),
                nodes: vec![0, 2, 3, 4],
            },
            SceneRoots {
                name: None,
                nodes: vec![4],
            },
        ],
        skins: vec![Skin {
            name: Some("rig".to_owned()),
            joints: vec![0, 1],
            inverse_bind: vec![Mat4::IDENTITY, translated],
            skeleton: Some(0),
        }],
        clips: vec![Clip {
            name: Some("walk".to_owned()),
            duration: 1.0,
            tracks: vec![
                track(
                    1,
                    Property::Translation,
                    Interpolation::Linear,
                    3,
                    &[0.0, 1.0],
                    vec![0.0, 0.0, 0.0, 1.0, 2.0, 3.0],
                ),
                track(
                    1,
                    Property::Rotation,
                    Interpolation::CubicSpline,
                    4,
                    &[0.0, 1.0],
                    vec![
                        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                        0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                    ],
                ),
                track(
                    1,
                    Property::Scale,
                    Interpolation::Step,
                    3,
                    &[0.0, 1.0],
                    vec![1.0, 1.0, 1.0, 2.0, 2.0, 2.0],
                ),
                track(
                    0,
                    Property::Weights,
                    Interpolation::Linear,
                    2,
                    &[0.0, 1.0],
                    vec![0.0, 1.0, 1.0, 0.0],
                ),
            ],
        }],
        cameras: vec![
            Camera {
                name: Some("main".to_owned()),
                projection: Projection::Perspective {
                    yfov: 1.0,
                    aspect: Some(1.5),
                    znear: 0.1,
                    zfar: None,
                },
            },
            Camera {
                name: None,
                projection: Projection::Perspective {
                    yfov: 0.5,
                    aspect: None,
                    znear: 0.2,
                    zfar: Some(50.0),
                },
            },
            Camera {
                name: None,
                projection: Projection::Orthographic {
                    xmag: 2.0,
                    ymag: 3.0,
                    znear: 0.1,
                    zfar: 9.0,
                },
            },
        ],
        lights: vec![
            Light {
                name: Some("sun".to_owned()),
                kind: LightKind::Directional,
                ..Light::default()
            },
            Light {
                range: Some(10.0),
                ..Light::default()
            },
            Light {
                color: [1.0, 0.5, 0.25],
                intensity: 3.0,
                kind: LightKind::Spot {
                    inner_cone: 0.2,
                    outer_cone: 0.6,
                },
                ..Light::default()
            },
        ],
        ..Scene::default()
    }
}
