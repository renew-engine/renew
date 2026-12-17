//! Loading scenes into a real renderer: what is uploaded, what is noted
//! and left out, what a frame draws, and that freeing gives everything back.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unnecessary_wraps,
    reason = "test fixtures: a failed set-up should stop the test, and one scene exercises every branch"
)]

use renew_anim::LoopMode;
use renew_fixed::Fixed;
use renew_image::{Image, PixelFormat, encode_qoi};
use renew_math::{Mat4, Vec3};
use renew_mesh::MeshData;
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{
    Clip, Filter, Image as SceneImage, Interpolation, Material, MeshInfo, MipFilter, Node,
    Property, Sampler, Scene, Skin, Texture, TextureSlot, TextureTransform, Track, Wrap,
};
use renew_model::{Instance, LoadOptions, Model, ModelError};
use renew_render::{Frame, MaterialHandle, MeshHandle, Renderer, RendererDesc, View};
use renew_rhi::{Device, DeviceDesc, DeviceError, Extent, OffscreenTarget, Validation};

const SIZE: u32 = 64;

struct Gpu {
    // The renderer borrows nothing from the device, but the device must
    // outlive it.
    renderer: Renderer,
    target: OffscreenTarget,
    _device: Device,
}

fn gpu(max_joints: u32) -> Option<Gpu> {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-model-gpu",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { .. }) => return None,
        Err(error) => panic!("device bring-up failed: {error}"),
    };
    let target = device
        .create_offscreen_target(Extent {
            width: SIZE,
            height: SIZE,
        })
        .unwrap();
    let renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            shadow_map_size: 64,
            local_shadow_size: 64,
            max_joints,
            ..RendererDesc::default()
        },
    )
    .unwrap();
    Some(Gpu {
        renderer,
        target,
        _device: device,
    })
}

fn qoi(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let data = rgba.repeat((width * height) as usize);
    let image = Image::from_raw(width, height, PixelFormat::Rgba8, true, data).unwrap();
    encode_qoi(&image).unwrap()
}

fn triangle() -> MeshData {
    MeshData {
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        uv0: vec![[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    }
}

/// A skinned triangle whose highest joint index is `top`.
fn skinned(top: u16) -> MeshData {
    MeshData {
        joints: vec![[0, 0, 0, 0], [top, 0, 0, 0], [0, 0, 0, 0]],
        weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
        ..triangle()
    }
}

fn node(mesh: Option<u32>, skin: Option<u32>, children: &[u32], parent: Option<u32>) -> Node {
    Node {
        mesh,
        skin,
        children: children.to_vec(),
        parent,
        ..Node::default()
    }
}

fn skin(joints: &[u32]) -> Skin {
    Skin {
        joints: joints.to_vec(),
        inverse_bind: vec![Mat4::IDENTITY; joints.len()],
        ..Skin::default()
    }
}

fn slot(texture: u32) -> Option<TextureSlot> {
    Some(TextureSlot {
        texture,
        ..TextureSlot::default()
    })
}

/// Every branch of the loader: a rigid mesh, two nodes sharing one skin,
/// a node with another skin, an empty mesh, a mesh with more joints than
/// the renderer allows, materials reading every kind of texture.
fn rich_scene() -> Scene {
    let mut scene = Scene {
        meshes: vec![triangle(), skinned(1), MeshData::default(), skinned(2)],
        mesh_info: vec![MeshInfo::default(); 4],
        ..Scene::default()
    };
    scene.mesh_info[0].lines.push(renew_mesh::scene::LineSet {
        positions: vec![[0.0; 3], [1.0; 3]],
        indices: vec![0, 1],
        ..renew_mesh::scene::LineSet::default()
    });
    scene.mesh_info[1].morph_targets = vec![renew_mesh::scene::MorphTarget::default()];
    scene.mesh_info[1].morph_weights = vec![0.0];
    scene.mesh_info[3].name = Some("crowd".to_owned());

    scene.images = vec![
        SceneImage {
            bytes: qoi(4, 4, [200, 100, 50, 255]),
            ..SceneImage::default()
        },
        SceneImage {
            name: Some("broken.png".to_owned()),
            media_type: Some("image/png".to_owned()),
            bytes: b"this is not an image".to_vec(),
            ..SceneImage::default()
        },
        SceneImage {
            uri: Some("missing.png".to_owned()),
            ..SceneImage::default()
        },
        SceneImage {
            bytes: qoi(8, 2, [10, 200, 30, 128]),
            ..SceneImage::default()
        },
    ];
    scene.samplers = vec![
        Sampler {
            mag: Filter::Nearest,
            min: Filter::Nearest,
            mip: MipFilter::Nearest,
            wrap_u: Wrap::Repeat,
            wrap_v: Wrap::MirroredRepeat,
        },
        Sampler {
            mag: Filter::Linear,
            min: Filter::Linear,
            mip: MipFilter::Linear,
            wrap_u: Wrap::ClampToEdge,
            wrap_v: Wrap::ClampToEdge,
        },
        Sampler {
            mag: Filter::Linear,
            min: Filter::Linear,
            mip: MipFilter::None,
            wrap_u: Wrap::ClampToEdge,
            wrap_v: Wrap::Repeat,
        },
    ];
    let texture = |image: Option<u32>, fallback: Option<u32>, sampler: Option<u32>| Texture {
        image,
        fallback_image: fallback,
        sampler,
        ..Texture::default()
    };
    scene.textures = vec![
        texture(Some(0), None, Some(0)),
        texture(Some(1), Some(0), None),
        texture(Some(1), None, None),
        texture(Some(2), None, None),
        texture(Some(3), None, Some(1)),
        texture(None, None, Some(2)),
        texture(Some(0), None, None),
    ];
    scene.materials = vec![
        Material {
            name: Some("busy".to_owned()),
            transmission: 0.5,
            clearcoat: 0.25,
            alpha: Alpha::Mask { cutoff: 0.4 },
            double_sided: true,
            base_color: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: Some(TextureSlot {
                texture: 0,
                uv_set: 0,
                transform: Some(TextureTransform {
                    offset: [0.25, 0.5],
                    rotation: 0.5,
                    scale: [2.0, 2.0],
                }),
            }),
            metallic_roughness_texture: Some(TextureSlot {
                texture: 4,
                uv_set: 1,
                transform: None,
            }),
            normal_texture: slot(1),
            occlusion_texture: slot(2),
            emissive_texture: slot(3),
            ..Material::default()
        },
        Material {
            unlit: true,
            alpha: Alpha::Blend,
            ..Material::default()
        },
        Material {
            emissive_texture: slot(5),
            normal_texture: slot(4),
            ..Material::default()
        },
        Material {
            name: Some("shared".to_owned()),
            base_color_texture: slot(0),
            emissive_texture: slot(0),
            ..Material::default()
        },
        Material {
            base_color_texture: slot(6),
            ..Material::default()
        },
    ];

    scene.nodes = vec![
        node(None, None, &[1, 2, 3, 4, 5, 6, 7], None),
        node(Some(0), None, &[], Some(0)),
        node(Some(1), Some(0), &[], Some(0)),
        node(Some(1), Some(0), &[], Some(0)),
        node(Some(2), None, &[], Some(0)),
        node(Some(3), Some(1), &[], Some(0)),
        node(Some(1), Some(1), &[], Some(0)),
        node(Some(2), None, &[], Some(0)),
    ];
    scene.nodes[1].translation = [0.0, 0.0, 1.0];
    scene.nodes[2].translation = [5.0, 0.0, 0.0];
    scene.roots = vec![0];
    scene.skins = vec![skin(&[0, 1]), skin(&[0, 1, 2])];
    scene.clips.push(Clip {
        name: Some("slide".to_owned()),
        duration: 1.0,
        tracks: vec![Track {
            node: 1,
            property: Property::Translation,
            interpolation: Interpolation::Linear,
            width: 3,
            times: vec![0.0, 1.0],
            values: vec![0.0, 0.0, 1.0, 2.0, 0.0, 1.0],
        }],
    });
    scene
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.0e-3
}

#[test]
fn what_cannot_be_drawn_is_left_out_with_a_note_and_the_rest_is_drawn() {
    let Some(mut gpu) = gpu(2) else { return };
    let scene = rich_scene();
    let model = Model::load(&mut gpu.renderer, &scene, &LoadOptions::default()).unwrap();
    let notes: Vec<&str> = model.notes().iter().map(String::as_str).collect();
    let expected = [
        "mesh 3 \"crowd\" is not drawn: 3 joints exceed the renderer's limit of 2",
        "material 0 \"busy\": transmission 0.5 drawn as alpha blending",
        "material 0 \"busy\": clearcoat 0.25 is not drawn",
        "image 1 \"broken.png\" (image/png): does not decode: ",
        "material 0 \"busy\": texture 2 has no image that decodes; the slot is left empty",
        "image 2 \"missing.png\" (unknown type): no bytes were imported",
        "material 0 \"busy\": texture 3 has no image that decodes; the slot is left empty",
        "material 0 \"busy\": a texture reads the second UV set; the first is used",
        "material 0 \"busy\": textures carry different UV transforms; one applies to all",
        "material 0 \"busy\": textures name different samplers; one sampler reads them all",
        "material 2: texture 5 has no image that decodes; the slot is left empty",
        "material 2: textures name different samplers; one sampler reads them all",
        "1 mesh(es) carry line or point primitives, which are not drawn",
        "1 mesh(es) carry morph targets, which are not applied",
    ];
    for want in expected {
        assert!(
            notes.iter().any(|note| note.starts_with(want)),
            "missing `{want}` in {notes:#?}"
        );
    }
    assert_eq!(notes.len(), expected.len(), "{notes:#?}");
    assert!(
        notes
            .iter()
            .all(|note| !note.contains("downscaled") && !note.contains("cannot be uploaded"))
    );

    assert_eq!(model.materials().len(), 5);
    assert_eq!(model.rig().skin_count(), 2);
    let bounds = model.bounds().expect("the scene places geometry");
    assert!(bounds.min.x <= -1.0 && bounds.max.x >= 6.0, "{bounds:?}");

    let instance = Instance::new(&model);
    let mut frame = Frame::new();
    let placed = Mat4::from_translation(Vec3::new(0.0, 10.0, 0.0));
    instance.draw(&model, &mut frame, placed);
    // Nodes 1 (rigid), 2 and 3 (one skin), 6 (another skin).
    assert_eq!(frame.draws.len(), 4);
    assert_eq!(
        frame.joints.len(),
        5,
        "the two nodes of skin 0 push one palette"
    );
    let at = |draw: &renew_render::Draw| draw.transform.transform_point(Vec3::new(0.0, 0.0, 0.0));
    let rigid = at(&frame.draws[0]);
    assert!(
        close(rigid.y, 10.0) && close(rigid.z, 1.0),
        "a rigid mesh follows its node: {rigid:?}"
    );
    assert!(frame.draws[0].joints.is_none());
    for draw in &frame.draws[1..] {
        let origin = at(draw);
        assert!(
            close(origin.x, 0.0) && close(origin.y, 10.0),
            "a skinned mesh ignores its node: {origin:?}"
        );
    }
    let ranges: Vec<_> = frame.draws[1..]
        .iter()
        .map(|draw| draw.joints.expect("skinned"))
        .collect();
    assert_eq!(ranges[0], ranges[1]);
    assert_eq!((ranges[0].first, ranges[0].count), (0, 2));
    assert_eq!((ranges[2].first, ranges[2].count), (2, 3));

    let mut frame = Frame::new();
    frame.views.push(View::new(
        Mat4::look_at(Vec3::new(0.0, 0.0, 8.0), Vec3::ZERO, Vec3::Y),
        Mat4::perspective(0.9, 1.0, 0.1, 100.0),
    ));
    instance.draw(&model, &mut frame, Mat4::IDENTITY);
    let stats = gpu
        .renderer
        .render_offscreen(&mut gpu.target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.draws_submitted, 4);
    assert_eq!(stats.draws_invalid, 0);

    model.destroy(&mut gpu.renderer);
}

#[test]
fn an_oversized_image_is_downscaled_with_a_note_unless_the_limit_is_off() {
    let Some(mut gpu) = gpu(64) else { return };
    let scene = rich_scene();
    let limited = Model::load(
        &mut gpu.renderer,
        &scene,
        &LoadOptions {
            max_texture_size: 4,
            ..LoadOptions::default()
        },
    )
    .unwrap();
    assert!(
        limited
            .notes()
            .iter()
            .any(|note| note == "image 3 (unknown type): 8x2 downscaled to 4x1"),
        "{:?}",
        limited.notes()
    );
    // The skinned mesh with three joints now fits the renderer.
    assert!(
        !limited.notes().iter().any(|note| note.starts_with("mesh ")),
        "{:?}",
        limited.notes()
    );
    limited.destroy(&mut gpu.renderer);
    let unlimited = Model::load(
        &mut gpu.renderer,
        &scene,
        &LoadOptions {
            max_texture_size: 0,
            ..LoadOptions::default()
        },
    )
    .unwrap();
    assert!(
        !unlimited
            .notes()
            .iter()
            .any(|note| note.contains("downscaled"))
    );
    unlimited.destroy(&mut gpu.renderer);
}

#[test]
fn the_default_options_ask_for_tangents_and_a_4096_texel_limit() {
    let options = LoadOptions::default();
    assert!(options.generate_tangents);
    assert_eq!(options.max_texture_size, 4096);
}

#[test]
fn a_scene_with_no_materials_or_meshes_gets_the_default_material_and_no_bounds() {
    let Some(mut gpu) = gpu(8) else { return };
    let scene = Scene {
        nodes: vec![Node::default()],
        roots: vec![0],
        ..Scene::default()
    };
    let model = Model::load(&mut gpu.renderer, &scene, &LoadOptions::default()).unwrap();
    assert_eq!(model.materials(), [gpu.renderer.default_material()]);
    assert_eq!(model.bounds(), None);
    assert_eq!(model.notes().len(), 0);
    let mut frame = Frame::new();
    Instance::new(&model).draw(&model, &mut frame, Mat4::IDENTITY);
    assert_eq!(frame.draws.len(), 0);
    model.destroy(&mut gpu.renderer);
    // The renderer's own material was never the model's to free, and the
    // renderer refuses to free it at all: it is still there after the model.
    assert!(
        !gpu.renderer
            .destroy_material(gpu.renderer.default_material())
    );
}

#[test]
fn a_scene_that_fails_validation_uploads_nothing() {
    let Some(mut gpu) = gpu(8) else { return };
    let mut scene = rich_scene();
    scene.roots.push(99);
    let error = Model::load(&mut gpu.renderer, &scene, &LoadOptions::default()).unwrap_err();
    assert!(matches!(error, ModelError::Scene(_)));
}

#[test]
fn a_material_can_be_replaced_and_everything_else_is_freed_with_the_model() {
    let Some(mut gpu) = gpu(64) else { return };
    let scene = rich_scene();
    let mut model = Model::load(&mut gpu.renderer, &scene, &LoadOptions::default()).unwrap();
    let own: Vec<MaterialHandle> = model.materials().to_vec();
    let theirs = gpu
        .renderer
        .create_material(&renew_render::Material::default())
        .unwrap();
    assert!(model.set_material(1, theirs));
    assert!(!model.set_material(5, theirs));
    assert_eq!(model.materials()[1], theirs);
    assert_eq!(model.materials()[0], own[0]);

    let mut frame = Frame::new();
    Instance::new(&model).draw(&model, &mut frame, Mat4::IDENTITY);
    let meshes: Vec<MeshHandle> = frame.draws.iter().map(|draw| draw.mesh).collect();
    assert_eq!(
        meshes.len(),
        5,
        "the crowd fits a renderer that allows 64 joints"
    );

    model.destroy(&mut gpu.renderer);
    for mesh in meshes {
        assert!(!gpu.renderer.destroy_mesh(mesh), "the model freed it");
    }
    for material in own {
        assert!(!gpu.renderer.destroy_material(material));
    }
    assert!(
        gpu.renderer.destroy_material(theirs),
        "a replacement is the caller's"
    );
}

#[test]
fn an_instance_follows_clips_resets_and_hands_out_its_poses() {
    let Some(mut gpu) = gpu(64) else { return };
    let scene = rich_scene();
    let model = Model::load(&mut gpu.renderer, &scene, &LoadOptions::default()).unwrap();
    let mut instance = Instance::new(&model);
    let x_of = |instance: &Instance| instance.node_matrix(1).unwrap().to_cols_array()[12];
    assert!(close(x_of(&instance), 0.0));

    instance.sample_f32(&model, 0, 0.5, LoopMode::Loop);
    instance.update(&model);
    assert!(close(x_of(&instance), 1.0));
    instance.sample(&model, 0, Fixed::from_f32(1.25), LoopMode::Loop);
    instance.update(&model);
    assert!(close(x_of(&instance), 0.5), "looped back a quarter");
    instance.sample_f32(&model, 0, 3.0, LoopMode::Clamp);
    instance.update(&model);
    assert!(close(x_of(&instance), 2.0), "held at the last key");

    // A clip that does not exist leaves the rest pose.
    instance.sample_f32(&model, 9, 0.5, LoopMode::Loop);
    instance.update(&model);
    assert!(close(x_of(&instance), 0.0));

    // Driving the pose by hand.
    let joint = model.rig().joint_of_node(1).unwrap();
    assert_eq!(instance.pose().len(), 8);
    instance.pose_mut().joints_mut()[joint].translation =
        renew_fixed::Vec3::from_f32([4.0, 0.0, 0.0]);
    instance.update(&model);
    assert!(close(x_of(&instance), 4.0));
    {
        let (pose, model_pose) = instance.pose_and_model_mut();
        assert_eq!(pose.len(), model_pose.len());
    }
    assert!(close(instance.model_pose().position(joint).x.to_f32(), 4.0));
    assert_eq!(instance.palette(0).len(), 2);
    assert_eq!(instance.palette(1).len(), 3);

    instance.sample_f32(&model, 0, 0.5, LoopMode::Loop);
    instance.reset(&model);
    assert!(close(x_of(&instance), 0.0));
    assert_eq!(instance.node_matrices().len(), 8);
    model.destroy(&mut gpu.renderer);
}
