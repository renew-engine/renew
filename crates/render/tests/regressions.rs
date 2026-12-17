//! Regression tests: each renders a small scene offscreen and checks
//! pixels or counters — mirrored transforms and cameras, hostile numbers
//! in every part of a frame, shadows per view, fog, billboards, render
//! targets. They skip when no Vulkan runtime is present.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test scaffolding: small integers, and helpers that fail the test by panicking"
)]

use renew_math::{Mat4, Quat, Vec3, Vec4};
use renew_mesh::MeshData;
use renew_render::{
    AlphaMode, Ambient, Billboard, BillboardBlend, DebugDepth, DirectionalLight, Environment, Fog,
    FogMode, Frame, HeightFog, JointRange, Light, LocalShadows, Material, Mips, Outline,
    OutlineColor, Phase, PhaseItems, PointLight, RenderError, RenderExtension, Renderer,
    RendererDesc, SamplerDesc, SceneDepth, Shading, Sky, SpotLight, SunDisc, SunShadows, Sway,
    SwayWeight, TextureDesc, TextureFormat, Tonemap, ToonParams, UvTransform, View, ViewClear,
    ViewContext, ViewTarget,
};
use renew_rhi::{
    BindEntry, ColorTargetState, Device, DeviceDesc, DeviceError, Draw, Extent,
    GraphicsPipelineDesc, LayoutEntry, OffscreenTarget, SamplerInfo, Stages, Validation, bytes,
};

const SIZE: u32 = 64;

/// A device, a square target and a renderer, or `None` without a GPU.
fn setup() -> Option<(Device, OffscreenTarget, Renderer)> {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-render-regressions",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return None;
        }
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
            shadow_map_size: 256,
            local_shadow_size: 128,
            ..RendererDesc::default()
        },
    )
    .unwrap();
    Some((device, target, renderer))
}

/// A square in the XY plane whose front faces +Z.
fn wall(half: f32) -> MeshData {
    MeshData {
        positions: vec![
            [-half, -half, 0.0],
            [half, -half, 0.0],
            [half, half, 0.0],
            [-half, half, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uv0: vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..MeshData::default()
    }
}

/// A square in the XZ plane whose front faces +Y.
fn floor(half: f32) -> MeshData {
    MeshData {
        positions: vec![
            [-half, 0.0, -half],
            [-half, 0.0, half],
            [half, 0.0, half],
            [half, 0.0, -half],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..MeshData::default()
    }
}

/// A closed cube with outward faces.
fn cube(half: f32) -> MeshData {
    let mut mesh = MeshData::default();
    let faces = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (-Vec3::X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (-Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, Vec3::Y, Vec3::X),
    ];
    for (normal, u, v) in faces {
        let base = mesh.positions.len() as u32;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p = (normal + u * su + v * sv) * half;
            mesh.positions.push([p.x, p.y, p.z]);
            mesh.normals.push([normal.x, normal.y, normal.z]);
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mesh
}

/// A view from +Z looking at the origin, starting from black, with no tone curve.
fn front_view() -> View {
    let mut view = View::new(
        Mat4::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y),
        Mat4::perspective(0.9, 1.0, 0.1, 100.0),
    );
    view.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
    view.tonemap = Tonemap::None;
    view
}

fn render(renderer: &mut Renderer, target: &mut OffscreenTarget, frame: &Frame) -> Vec<u8> {
    renderer.render_offscreen(target, frame, &mut []).unwrap();
    let mut pixels = vec![0_u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * SIZE + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn centre(pixels: &[u8]) -> [u8; 4] {
    pixel(pixels, SIZE / 2, SIZE / 2)
}

fn mirror_x() -> Mat4 {
    Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0))
}

#[test]
fn a_mirrored_instance_shows_its_outside() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.draw(wall, red, Mat4::IDENTITY);
    let plain = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        plain[0] > 250 && plain[1] < 5,
        "premise: the wall faces the camera, got {plain:?}"
    );

    frame.draws.clear();
    frame.draw(wall, red, mirror_x());
    let mirrored = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        mirrored[0] > 250 && mirrored[1] < 5,
        "a mirrored wall still faces the camera and must be drawn, got {mirrored:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn mirrored_and_plain_instances_in_one_frame_split_their_batch_and_both_show() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(0.5)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let lit = renderer
        .create_material(&Material {
            double_sided: true,
            ..Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 1.0)
        })
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    let place = |x: f32, mirrored: bool| {
        let scale = if mirrored { mirror_x() } else { Mat4::IDENTITY };
        Mat4::from_translation(Vec3::new(x, 0.0, 0.0)) * scale
    };
    // Same mesh, same material: one plain and one mirrored instance, then the reverse order.
    let sides = [(SIZE / 2 - 13, SIZE / 2), (SIZE / 2 + 13, SIZE / 2)];
    let empty = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap()
        .draw_calls;
    for first_mirrored in [false, true] {
        frame.draws.clear();
        frame.draw(wall, red, place(-1.0, first_mirrored));
        frame.draw(wall, red, place(1.0, !first_mirrored));
        let pixels = render(&mut renderer, &mut target, &frame);
        for (x, y) in sides {
            let seen = pixel(&pixels, x, y);
            assert!(
                seen[0] > 250 && seen[1] < 5,
                "both instances face the camera and are drawn, got {seen:?} at ({x}, {y})"
            );
        }
        assert_eq!(
            renderer.stats().draw_calls - empty,
            2,
            "single-sided: the two windings are two batches"
        );
    }
    // Double-sided and lit: one batch for both, and the same shading on each.
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.0, 0.0, -1.0),
        color: [1.0, 1.0, 1.0],
        illuminance: 0.5,
        shadows: None,
    });
    frame.draws.clear();
    frame.draw(wall, lit, place(-1.0, false));
    frame.draw(wall, lit, place(1.0, true));
    let pixels = render(&mut renderer, &mut target, &frame);
    assert_eq!(
        renderer.stats().draw_calls - empty,
        1,
        "double-sided: both windings share one batch"
    );
    let [left, right] = sides.map(|(x, y)| pixel(&pixels, x, y)[0]);
    assert!(left > 100, "premise: the sun lights the fronts, got {left}");
    assert!(
        left.abs_diff(right) <= 2,
        "a mirrored instance in the same batch is shaded like the plain one: {left} against {right}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_mirrored_outlined_instance_is_not_a_silhouette() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&cube(1.0)).unwrap();
    let green = renderer
        .create_material(&Material {
            outline: Some(Outline {
                width: 0.05,
                color: OutlineColor::Fixed([1.0, 0.0, 0.0]),
                ..Outline::default()
            }),
            fog: false,
            ..Material::unlit([0.0, 1.0, 0.0, 1.0])
        })
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    for transform in [Mat4::IDENTITY, mirror_x()] {
        frame.draws.clear();
        frame.draw(cube, green, transform);
        let seen = centre(&render(&mut renderer, &mut target, &frame));
        assert!(
            seen[1] > 250 && seen[0] < 5,
            "the surface, not its outline hull, covers the middle, got {seen:?}"
        );
    }
}

#[test]
fn a_mirrored_camera_shows_fronts_and_lights_double_sided_surfaces_alike() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let lit = renderer
        .create_material(&Material {
            double_sided: true,
            ..Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 1.0)
        })
        .unwrap();
    let mut frame = Frame::new();
    // A reflection camera: the world mirrored about the plane x = 0 before the view.
    let mut view = front_view();
    view.view *= mirror_x();
    frame.views.push(view);
    frame.draw(wall, red, Mat4::IDENTITY);
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        seen[0] > 250,
        "a single-sided wall facing a mirrored camera is drawn, got {seen:?}"
    );

    // A double-sided lit wall is as bright mirrored as it is plain: the sun shines on its front either way.
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.0, 0.0, -1.0),
        color: [1.0, 1.0, 1.0],
        illuminance: 0.5,
        shadows: None,
    });
    let mut brightness = Vec::new();
    for (view_mirrored, model) in [
        (false, Mat4::IDENTITY),
        (false, mirror_x()),
        (true, Mat4::IDENTITY),
    ] {
        let mut view = front_view();
        if view_mirrored {
            view.view *= mirror_x();
        }
        frame.views.clear();
        frame.views.push(view);
        frame.draws.clear();
        frame.draw(wall, lit, model);
        brightness.push(centre(&render(&mut renderer, &mut target, &frame))[0]);
    }
    assert!(
        brightness[0] > 100,
        "premise: the sun lights the front, got {brightness:?}"
    );
    assert!(
        brightness
            .iter()
            .all(|&value| value.abs_diff(brightness[0]) <= 2),
        "mirroring the instance or the camera must not flip the shading normal, got {brightness:?}"
    );
}

#[test]
fn a_nan_spot_angle_does_not_stop_the_frame() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.lights.push(Light::Spot(SpotLight {
        outer_angle: f32::NAN,
        ..SpotLight::default()
    }));
    frame.lights.push(Light::Spot(SpotLight {
        inner_angle: 2.0,
        outer_angle: -1.0,
        ..SpotLight::default()
    }));
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
}

#[test]
fn a_non_finite_transform_is_skipped_and_counted() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    let mut broken = Mat4::IDENTITY;
    broken.cols[3] = Vec4::new(f32::NAN, 0.0, 0.0, 1.0);
    frame.draw(wall, red, broken);
    frame.draw(
        wall,
        red,
        Mat4::from_scale(Vec3::new(f32::INFINITY, 1.0, 1.0)),
    );
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.draws_invalid, 2);
    assert_eq!(stats.instances, 0);
    // Positions that are not numbers are refused when the mesh is made.
    let mut poisoned = wall_data_with_nan();
    assert!(renderer.create_mesh(&poisoned).is_err());
    poisoned.positions[0] = [0.0, f32::INFINITY, 0.0];
    assert!(renderer.create_mesh(&poisoned).is_err());
}

fn wall_data_with_nan() -> MeshData {
    let mut mesh = wall(1.0);
    mesh.positions.fill([f32::NAN; 3]);
    mesh
}

#[test]
fn one_bad_view_does_not_refuse_the_frame() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    let mut bad = front_view();
    bad.projection = Mat4::perspective(0.9, 0.0, 0.1, 0.1);
    frame.views.push(bad);
    let mut zero = front_view();
    zero.view = Mat4::from_scale(Vec3::ZERO);
    frame.views.push(zero);
    frame.views.push(front_view());
    frame.draw(wall, red, Mat4::IDENTITY);
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.views, 1);
    let mut pixels = vec![0_u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    assert!(centre(&pixels)[0] > 250, "the good view still draws");
}

#[test]
fn an_absurd_shadow_budget_is_clamped() {
    let Some((device, target, _renderer)) = setup() else {
        return;
    };
    // Must return (a renderer or a device refusal), not overflow or spin.
    let _ = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            max_local_shadows: u32::MAX,
            shadow_map_size: u32::MAX,
            local_shadow_size: u32::MAX,
            max_joints: 0,
            anisotropy: f32::NAN,
        },
    );
}

#[test]
fn local_light_shadows_follow_the_view_that_sees_them() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let floor_mesh = renderer.create_mesh(&floor(20.0)).unwrap();
    let cube_mesh = renderer.create_mesh(&cube(0.5)).unwrap();
    let grey = renderer
        .create_material(&Material::pbr([0.8, 0.8, 0.8, 1.0], 0.0, 1.0))
        .unwrap();
    let monitor = renderer.create_render_target(32, 32).unwrap();
    let mut frame = Frame::new();
    frame.environment.ambient = renew_render::Ambient::Constant([0.02; 3]);
    let mut main = View::new(
        Mat4::look_at(Vec3::new(0.0, 6.0, 0.01), Vec3::ZERO, Vec3::Y),
        Mat4::perspective(0.9, 1.0, 0.1, 100.0),
    );
    main.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
    frame.views.push(main);
    frame.draw(floor_mesh, grey, Mat4::IDENTITY);
    frame.draw(
        cube_mesh,
        grey,
        Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
    );
    frame.lights.push(Light::Spot(SpotLight {
        position: Vec3::new(0.0, 4.0, 0.0),
        direction: Vec3::new(0.0, -1.0, 0.0),
        intensity: 30.0,
        range: 12.0,
        inner_angle: 0.6,
        outer_angle: 0.9,
        shadows: Some(LocalShadows::default()),
        ..SpotLight::default()
    }));
    // The floor just outside the cube's footprint is in the cube's shadow; further out it is lit.
    let shadowed = |pixels: &[u8]| pixel(pixels, SIZE / 2 + 9, SIZE / 2)[0];
    let open = |pixels: &[u8]| pixel(pixels, SIZE / 2 + 22, SIZE / 2)[0];
    let alone = render(&mut renderer, &mut target, &frame);
    assert_eq!(renderer.stats().local_shadows, 1);
    assert!(
        open(&alone) > shadowed(&alone) + 30,
        "premise: the cube shadows the floor, {} against {}",
        shadowed(&alone),
        open(&alone)
    );

    // A second camera far away, into a render target, must not take the lamp's shadow away.
    let mut far = View::new(
        Mat4::look_at(
            Vec3::new(500.0, 3.0, 500.0),
            Vec3::new(600.0, 0.0, 600.0),
            Vec3::Y,
        ),
        Mat4::perspective(0.9, 1.0, 0.1, 50.0),
    );
    far.target = ViewTarget::Texture(monitor);
    frame.views.push(far);
    let with_monitor = render(&mut renderer, &mut target, &frame);
    assert!(
        renderer.stats().local_shadows >= 1,
        "the main view keeps its shadowed lamp"
    );
    assert!(
        shadowed(&with_monitor).abs_diff(shadowed(&alone)) <= 2
            && open(&with_monitor).abs_diff(open(&alone)) <= 2,
        "the main picture is the same with a monitor view in the frame: {} / {} against {} / {}",
        shadowed(&with_monitor),
        open(&with_monitor),
        shadowed(&alone),
        open(&alone)
    );
}

#[test]
fn premultiplied_surfaces_take_fog_by_their_coverage() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let clear_glass = renderer
        .create_material(&Material {
            alpha: AlphaMode::Premultiplied,
            ..Material::unlit([0.0, 0.0, 0.0, 0.0])
        })
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.environment.fog = Fog {
        mode: FogMode::Linear,
        color: [0.5, 0.5, 0.5],
        start: 0.0,
        end: 1.0,
        ..Fog::default()
    };
    frame.draw(wall, clear_glass, Mat4::IDENTITY);
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        seen[0] < 3 && seen[1] < 3 && seen[2] < 3,
        "a fully clear premultiplied surface stays invisible in fog, got {seen:?}"
    );
}

#[test]
fn height_fog_is_the_same_from_any_altitude() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let floor_mesh = renderer.create_mesh(&floor(4000.0)).unwrap();
    let green = renderer
        .create_material(&Material::unlit([0.0, 1.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.environment.fog = Fog {
        mode: FogMode::Off,
        color: [1.0, 0.0, 0.0],
        height: Some(HeightFog {
            base: 0.0,
            falloff: 0.5,
            density: 0.5,
        }),
        ..Fog::default()
    };
    frame.draw(floor_mesh, green, Mat4::IDENTITY);
    let mut seen = Vec::new();
    for altitude in [20.0, 300.0, 1500.0] {
        let mut view = View::new(
            Mat4::look_at(Vec3::new(0.0, altitude, 0.001), Vec3::ZERO, Vec3::Y),
            Mat4::perspective(0.5, 1.0, 1.0, 5000.0),
        );
        view.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
        view.tonemap = Tonemap::None;
        frame.views.clear();
        frame.views.push(view);
        seen.push(centre(&render(&mut renderer, &mut target, &frame)));
    }
    // Straight down through the whole layer the fog is 1 - exp(-density / falloff) = 63% whatever the height.
    assert!(
        seen[0][0] > 150,
        "premise: the layer fogs the ground from 20 m, got {seen:?}"
    );
    for later in &seen[1..] {
        assert!(
            later[0].abs_diff(seen[0][0]) <= 3 && later[1].abs_diff(seen[0][1]) <= 3,
            "the same layer looks the same from higher up, got {seen:?}"
        );
    }
}

#[test]
fn billboards_take_fog_batch_and_are_counted() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.environment.fog = Fog {
        mode: FogMode::Linear,
        color: [0.0, 0.0, 1.0],
        start: 0.0,
        end: 1.0,
        ..Fog::default()
    };
    frame.billboards.push(Billboard {
        position: Vec3::ZERO,
        size: [3.0, 3.0],
        ..Billboard::default()
    });
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        seen[2] > 250 && seen[0] < 5,
        "a depth-tested billboard deep in fog takes the fog's colour, got {seen:?}"
    );
    // Fifty billboards sharing a texture and a blend mode are one instanced draw, and it is counted.
    frame.billboards.clear();
    frame.environment.fog.mode = FogMode::Off;
    for index in 0..50 {
        frame.billboards.push(Billboard {
            position: Vec3::new(index as f32 * 0.05 - 1.25, 0.0, -(index as f32) * 0.01),
            size: [0.04, 0.04],
            ..Billboard::default()
        });
    }
    let before = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    frame.billboards.clear();
    let without = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(before.billboards, 50);
    assert_eq!(
        before.draw_calls - without.draw_calls,
        1,
        "fifty like billboards are one draw call"
    );
}

#[test]
fn a_render_target_keeps_the_alpha_it_was_cleared_with() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let monitor = renderer.create_render_target(16, 16).unwrap();
    let texture = renderer.render_target_texture(monitor).unwrap();
    let mut frame = Frame::new();
    let mut inner = front_view();
    inner.target = ViewTarget::Texture(monitor);
    inner.clear = ViewClear::Color([0.0, 0.0, 0.0, 0.0]);
    frame.views.push(inner);
    let mut outer = front_view();
    outer.clear = ViewClear::Color([0.0, 0.0, 1.0, 1.0]);
    frame.views.push(outer);
    // The (empty, transparent) render target shown on an overlay billboard over a blue picture.
    frame.billboards.push(Billboard {
        position: Vec3::ZERO,
        size: [3.0, 3.0],
        texture: Some(texture),
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    });
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(
        seen[2] > 250 && seen[0] < 5,
        "a target cleared to transparent composites as transparent, got {seen:?}"
    );
}

#[test]
fn sun_shadow_settings_and_environment_survive_hostile_numbers() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let grey = renderer.create_material(&Material::default()).unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.draw(
        wall,
        grey,
        Mat4::from_trs(Vec3::ZERO, Quat::IDENTITY, Vec3::new(1.0, 1.0, 1.0)),
    );
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(f32::NAN, -1.0, 0.0),
        color: [f32::INFINITY, 1.0, 1.0],
        illuminance: f32::NAN,
        shadows: Some(SunShadows {
            distance: f32::NAN,
            split_lambda: f32::NAN,
            softness: f32::INFINITY,
            ..SunShadows::default()
        }),
    });
    frame.environment.sky = Sky::Color([f32::NAN; 3]);
    frame.environment.fog = Fog {
        mode: FogMode::Exponential,
        color: [f32::NAN; 3],
        start: f32::INFINITY,
        end: f32::NEG_INFINITY,
        density: f32::NAN,
        max_opacity: f32::NAN,
        height: Some(HeightFog {
            base: f32::NAN,
            falloff: 0.0,
            density: f32::INFINITY,
        }),
        affect_sky: true,
        sun_scatter: f32::NAN,
    };
    frame.time = f32::NAN;
    frame.dt = f32::INFINITY;
    frame.lights.push(Light::Point(PointLight {
        position: Vec3::new(f32::NAN, 0.0, 0.0),
        ..PointLight::default()
    }));
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert_eq!(seen[3], 255);
}

/// A strip along +Y skinned to two joints.
fn strip() -> MeshData {
    let mut mesh = MeshData::default();
    for (row, height) in [0.0_f32, 1.0, 2.0].into_iter().enumerate() {
        for x in [-0.3_f32, 0.3] {
            mesh.positions.push([x, height, 0.0]);
            mesh.normals.push([0.0, 0.0, 1.0]);
            mesh.joints.push([0, 1, 0, 0]);
            let upper = row as f32 * 0.5;
            mesh.weights.push([1.0 - upper, upper, 0.0, 0.0]);
        }
    }
    mesh.indices = vec![0, 1, 3, 0, 3, 2, 2, 3, 5, 2, 5, 4];
    mesh
}

#[test]
fn a_palette_that_cannot_pose_its_mesh_is_counted() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let strip = renderer.create_mesh(&strip()).unwrap();
    let grey = renderer.create_material(&Material::default()).unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    // A full palette, a deliberate bind pose, a palette one joint short, and a range past the end.
    frame.draw_skinned(
        strip,
        grey,
        Mat4::IDENTITY,
        &[Mat4::IDENTITY, Mat4::IDENTITY],
    );
    frame.draw(strip, grey, Mat4::IDENTITY);
    frame.draw_skinned(strip, grey, Mat4::IDENTITY, &[Mat4::IDENTITY]);
    frame.draw(strip, grey, Mat4::IDENTITY).joints = Some(JointRange {
        first: 1000,
        count: 2,
    });
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.draws_unposed, 2);
    assert_eq!(stats.draws_invalid, 0);
    assert_eq!(
        stats.instances, 4,
        "an unposed draw is still drawn, in its bind pose"
    );
}

/// Records the scene depth generation of every view it is shown.
#[derive(Default)]
struct Generations(Vec<(ViewTarget, u32)>);

impl RenderExtension for Generations {
    fn scene_depth(&mut self, _device: &Device, depth: &SceneDepth<'_>) -> Result<(), RenderError> {
        self.0.push((depth.target, depth.generation));
        Ok(())
    }

    fn contribute(&mut self, _phase: Phase, _view: &ViewContext, _out: &mut PhaseItems<'_>) {}
}

#[test]
fn scene_depth_generations_tell_targets_apart() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let monitor_a = renderer.create_render_target(16, 16).unwrap();
    let monitor_b = renderer.create_render_target(16, 16).unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    for monitor in [monitor_a, monitor_b] {
        let mut view = front_view();
        view.target = ViewTarget::Texture(monitor);
        frame.views.push(view);
    }
    let mut seen = Generations::default();
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut seen])
        .unwrap();
    assert_eq!(seen.0.len(), 3);
    let mut generations: Vec<u32> = seen.0.iter().map(|(_, generation)| *generation).collect();
    generations.sort_unstable();
    generations.dedup();
    assert_eq!(
        generations.len(),
        3,
        "three targets, three different generations: {:?}",
        seen.0
    );
    // Steady frames report the same numbers again.
    let mut again = Generations::default();
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut again])
        .unwrap();
    assert_eq!(seen.0, again.0);
}

/// Shows the scene depth over each view's own rectangle in the overlay
/// phase, scaled so near surfaces are visible.
struct DepthOverlay {
    pipeline: renew_rhi::GraphicsPipeline,
    layout: renew_rhi::BindGroupLayout,
    sampler: renew_rhi::Sampler,
    group: Option<renew_rhi::BindGroup>,
}

impl RenderExtension for DepthOverlay {
    fn scene_depth(&mut self, device: &Device, depth: &SceneDepth<'_>) -> Result<(), RenderError> {
        self.group = Some(device.create_bind_group(
            &self.layout,
            &[BindEntry::image(0, depth.image, &self.sampler)],
        )?);
        Ok(())
    }

    fn contribute(&mut self, phase: Phase, view: &ViewContext, out: &mut PhaseItems<'_>) {
        if phase == Phase::Overlay
            && let Some(group) = self.group.as_ref()
        {
            // The part of the depth image under this view's rectangle.
            let (width, height) = (view.target_size[0] as f32, view.target_size[1] as f32);
            let rect = [
                view.viewport[0] as f32 / width,
                view.viewport[1] as f32 / height,
                view.viewport[2] as f32 / width,
                view.viewport[3] as f32 / height,
            ];
            let draw = Draw::new(&self.pipeline).bind(0, group).vertices(0, 3);
            out.push_with(
                draw,
                bytes::of_f32(&[40.0, 0.0, 0.0, 0.0, rect[0], rect[1], rect[2], rect[3]]),
            );
        }
    }
}

#[test]
fn a_later_view_with_a_prepass_keeps_the_depth_of_earlier_views() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(4.0)).unwrap();
    let grey = renderer
        .create_material(&Material::unlit([0.5, 0.5, 0.5, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    // Left half first, without a prepass; right half second, with one.
    let mut left = front_view();
    left.viewport = [0.0, 0.0, 0.5, 1.0];
    let mut right = front_view();
    right.viewport = [0.5, 0.0, 0.5, 1.0];
    right.order = 1;
    right.prepass = true;
    frame.views.push(left);
    frame.views.push(right);
    frame.draw(wall, grey, Mat4::IDENTITY);
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .unwrap();
    let mut overlay = DepthOverlay {
        pipeline: device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(
                    include_bytes!("../shaders/fullscreen.vert.spv"),
                    include_bytes!("../shaders/resolve.frag.spv"),
                )
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(
                    renderer.phase_format(Phase::Overlay),
                )]),
            )
            .unwrap(),
        layout,
        sampler: device.create_sampler_with(&SamplerInfo::nearest()).unwrap(),
        group: None,
    };
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut overlay])
        .unwrap();
    let mut pixels = vec![0_u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let right_depth = pixel(&pixels, SIZE * 3 / 4, SIZE / 2)[0];
    let left_depth = pixel(&pixels, SIZE / 4, SIZE / 2)[0];
    assert!(
        right_depth > 20,
        "the prepass view has the wall's depth, got {right_depth}"
    );
    assert!(
        left_depth > 20,
        "the earlier view's depth is still there after the later view's prepass, got {left_depth}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn shadow_passes_do_not_multiply_the_upload() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&cube(0.2)).unwrap();
    let grey = renderer.create_material(&Material::default()).unwrap();
    let mut frame = Frame::new();
    let mut view = front_view();
    view.prepass = true;
    frame.views.push(view);
    frame.sun = Some(DirectionalLight {
        shadows: Some(SunShadows::default()),
        ..DirectionalLight::default()
    });
    let count = 1000_u64;
    for index in 0..count {
        let (column, row) = ((index % 40) as f32, (index / 40) as f32);
        frame.draw(
            cube,
            grey,
            Mat4::from_translation(Vec3::new(column * 0.1 - 2.0, row * 0.1 - 1.2, 0.0)),
        );
    }
    let empty = renderer
        .render_offscreen(
            &mut target,
            &Frame {
                draws: Vec::new(),
                ..frame.clone()
            },
            &mut [],
        )
        .unwrap();
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.instances, u32::try_from(count).unwrap());
    assert!(stats.shadow_cascades == 4 && stats.shadow_draw_calls >= 1);
    // One 96-byte record per draw, plus four bytes for each pass it appears in
    // (prepass, scene, up to four cascades): well under two records' worth.
    let per_draw = (stats.bytes_uploaded - empty.bytes_uploaded) / count;
    assert!(per_draw < 96 + 4 * 8, "{per_draw} bytes uploaded per draw");
}

/// A small deterministic generator for hostile numbers.
struct Hostile(u32);

impl Hostile {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 >> 8
    }

    /// A value that is never an ordinary, harmless number.
    fn bad(&mut self) -> f32 {
        const BAD: [f32; 4] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        BAD[self.next() as usize % BAD.len()]
    }

    /// Anything: not a number, infinite, zero, negative, enormous, tiny, or ordinary.
    fn any(&mut self) -> f32 {
        const EDGE: [f32; 12] = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            -1.0,
            1.0e30,
            -1.0e30,
            f32::MAX,
            f32::MIN,
            f32::MIN_POSITIVE,
            1.0e-30,
        ];
        let roll = self.next();
        if roll.is_multiple_of(3) {
            (roll % 2001) as f32 / 100.0 - 10.0
        } else {
            EDGE[(roll / 3) as usize % EDGE.len()]
        }
    }

    fn vec(&mut self) -> Vec3 {
        Vec3::new(self.any(), self.any(), self.any())
    }

    fn rgb(&mut self) -> [f32; 3] {
        [self.any(), self.any(), self.any()]
    }

    fn rgba(&mut self) -> [f32; 4] {
        [self.any(), self.any(), self.any(), self.any()]
    }

    fn matrix(&mut self) -> Mat4 {
        let mut matrix = Mat4::IDENTITY;
        for column in &mut matrix.cols {
            *column = Vec4::new(self.any(), self.any(), self.any(), self.any());
        }
        matrix
    }
}

#[test]
fn frames_built_from_hostile_numbers_never_stop_or_poison_the_picture() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let floor_mesh = renderer.create_mesh(&floor(20.0)).unwrap();
    let cube_mesh = renderer.create_mesh(&cube(0.5)).unwrap();
    let strip_mesh = renderer.create_mesh(&strip()).unwrap();
    let grey = renderer
        .create_material(&Material::pbr([0.6, 0.6, 0.6, 1.0], 0.0, 0.8))
        .unwrap();
    let toon = renderer
        .create_material(&Material {
            outline: Some(Outline::default()),
            ..Material::toon([0.9, 0.4, 0.2, 1.0], ToonParams::default())
        })
        .unwrap();
    let shifting = renderer.create_material(&Material::default()).unwrap();
    let monitor = renderer.create_render_target(16, 16).unwrap();
    // A faint additive veil just in front of the camera: every finite scene value shows through
    // it as at least its own brightness, while a value that is not a number stays not a number
    // and comes out black. So a black channel under the veil is a poisoned pixel.
    let veil_mesh = renderer.create_mesh(&wall(1.0)).unwrap();
    let veil = renderer
        .create_material(&Material {
            alpha: AlphaMode::Additive,
            fog: false,
            ..Material::unlit([0.05, 0.05, 0.05, 1.0])
        })
        .unwrap();

    // The good scene every frame keeps: its picture is the yardstick.
    let good = |frame: &mut Frame| {
        frame.clear();
        let mut view = View::new(
            Mat4::look_at(Vec3::new(0.0, 3.0, 8.0), Vec3::new(0.0, 0.5, 0.0), Vec3::Y),
            Mat4::perspective(0.9, 1.0, 0.1, 100.0),
        );
        view.clear = ViewClear::Color([0.1, 0.2, 0.4, 1.0]);
        frame.views.push(view);
        frame.sun = Some(DirectionalLight {
            shadows: Some(SunShadows::default()),
            ..DirectionalLight::default()
        });
        frame.environment = Environment::default();
        frame.environment.fog.mode = FogMode::Off;
        frame.draw(floor_mesh, grey, Mat4::IDENTITY);
        frame.draw(
            cube_mesh,
            toon,
            Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
        );
        frame.lights.push(Light::Point(PointLight {
            position: Vec3::new(2.0, 1.0, 1.0),
            ..PointLight::default()
        }));
        frame.time = 1.0;
    };
    let probes = [
        (SIZE / 2, SIZE - 6),
        (6, SIZE - 6),
        (SIZE / 2, SIZE / 2),
        (4, 3),
    ];
    let mut frame = Frame::new();
    good(&mut frame);
    let baseline_pixels = render(&mut renderer, &mut target, &frame);
    let baseline: Vec<[u8; 4]> = probes
        .iter()
        .map(|&(x, y)| pixel(&baseline_pixels, x, y))
        .collect();
    let baseline_stats = *renderer.stats();
    assert_eq!(baseline_stats.values_sanitized, 0);

    // Round one: things placed with numbers that are not numbers. Each must be left out and
    // counted, and the good scene's picture must not change by a single step.
    let mut hostile = Hostile(0x00C0_FFEE);
    for round in 0..120 {
        good(&mut frame);
        let (mut bad_draws, mut bad_lights, mut bad_views, mut bad_overlays) = (0, 0, 0, 0);
        for _ in 0..(hostile.next() % 4) {
            let mut transform = Mat4::from_translation(Vec3::new(0.0, 0.5, 2.0));
            transform.cols[(hostile.next() % 4) as usize].x = hostile.bad();
            frame.draw(cube_mesh, grey, transform);
            bad_draws += 1;
        }
        for _ in 0..(hostile.next() % 4) {
            frame.lights.push(if hostile.next().is_multiple_of(2) {
                Light::Point(PointLight {
                    position: Vec3::new(hostile.bad(), 1.0, 0.0),
                    intensity: 1.0e6,
                    ..PointLight::default()
                })
            } else {
                Light::Spot(SpotLight {
                    position: Vec3::new(0.0, 2.0, 0.0),
                    direction: Vec3::new(hostile.bad(), hostile.bad(), hostile.bad()),
                    intensity: 1.0e6,
                    shadows: Some(LocalShadows::default()),
                    ..SpotLight::default()
                })
            });
            bad_lights += 1;
        }
        for _ in 0..(hostile.next() % 3) {
            let mut view = View::new(
                Mat4::look_at(Vec3::new(0.0, 3.0, 8.0), Vec3::ZERO, Vec3::Y),
                Mat4::perspective(0.9, 1.0, 0.1, 100.0),
            );
            match hostile.next() % 3 {
                0 => view.view.cols[3].y = hostile.bad(),
                1 => view.projection.cols[0].x = hostile.bad(),
                _ => view.viewport[2] = hostile.bad(),
            }
            view.order = -1;
            frame.views.push(view);
            bad_views += 1;
        }
        for _ in 0..(hostile.next() % 3) {
            frame.billboards.push(Billboard {
                position: Vec3::new(0.0, hostile.bad(), 0.0),
                size: [50.0, 50.0],
                depth: DebugDepth::Overlay,
                ..Billboard::default()
            });
            frame.debug.line(
                Vec3::new(hostile.bad(), 0.0, 0.0),
                Vec3::ZERO,
                [1.0; 4],
                DebugDepth::Overlay,
            );
            bad_overlays += 2;
        }
        let pixels = render(&mut renderer, &mut target, &frame);
        let stats = *renderer.stats();
        assert_eq!(stats.draws_invalid, bad_draws, "round {round}");
        assert_eq!(stats.lights_invalid, bad_lights, "round {round}");
        assert_eq!(stats.views_invalid, bad_views, "round {round}");
        assert_eq!(stats.overlays_invalid, bad_overlays, "round {round}");
        assert_eq!(stats.views, 1, "round {round}");
        for (&(x, y), expected) in probes.iter().zip(&baseline) {
            let seen = pixel(&pixels, x, y);
            assert!(
                seen.iter().zip(expected).all(|(a, b)| a.abs_diff(*b) <= 1),
                "round {round}: pixel ({x}, {y}) is {seen:?}, was {expected:?}"
            );
        }
    }

    // Round two: every number anything at all. The frame must still be drawn, in bounded time,
    // with an opaque picture and no complaint from the device.
    for round in 0..150 {
        good(&mut frame);
        frame.time = hostile.any();
        frame.dt = hostile.any();
        frame.sun = Some(DirectionalLight {
            direction: hostile.vec(),
            color: hostile.rgb(),
            illuminance: hostile.any(),
            shadows: Some(SunShadows {
                cascades: hostile.next(),
                distance: hostile.any(),
                split_lambda: hostile.any(),
                constant_bias: hostile.any(),
                slope_bias: hostile.any(),
                normal_bias: hostile.any(),
                softness: hostile.any(),
                strength: hostile.any(),
                tint: hostile.rgb(),
                fade: hostile.any(),
                caster_extrusion: hostile.any(),
            }),
        });
        frame.environment = Environment {
            ambient: match hostile.next() % 4 {
                0 => Ambient::Constant(hostile.rgb()),
                1 => Ambient::Hemisphere {
                    sky: hostile.rgb(),
                    ground: hostile.rgb(),
                },
                2 => Ambient::Trilight {
                    sky: hostile.rgb(),
                    equator: hostile.rgb(),
                    ground: hostile.rgb(),
                },
                _ => Ambient::SphericalHarmonics([hostile.rgb(); 9]),
            },
            ambient_intensity: hostile.any(),
            sky: if hostile.next().is_multiple_of(2) {
                Sky::Color(hostile.rgb())
            } else {
                Sky::Gradient {
                    zenith: hostile.rgb(),
                    horizon: hostile.rgb(),
                    ground: hostile.rgb(),
                    horizon_sharpness: hostile.any(),
                    sun_disc: Some(SunDisc {
                        angular_radius: hostile.any(),
                        intensity: hostile.any(),
                        glow: hostile.any(),
                    }),
                }
            },
            fog: Fog {
                mode: match hostile.next() % 4 {
                    0 => FogMode::Off,
                    1 => FogMode::Linear,
                    2 => FogMode::Exponential,
                    _ => FogMode::ExponentialSquared,
                },
                color: hostile.rgb(),
                start: hostile.any(),
                end: hostile.any(),
                density: hostile.any(),
                max_opacity: hostile.any(),
                height: Some(HeightFog {
                    base: hostile.any(),
                    falloff: hostile.any(),
                    density: hostile.any(),
                }),
                affect_sky: hostile.next().is_multiple_of(2),
                sun_scatter: hostile.any(),
            },
        };
        // Every other round looks for poisoned pixels: the good view is then the only one on the
        // output, with a plain tone curve, and the veil covers it.
        let probe_nan = round % 2 == 1;
        frame.views[0].clear = ViewClear::Color(hostile.rgba());
        if probe_nan {
            frame.views[0].exposure = 1.0;
            frame.views[0].tonemap = Tonemap::None;
            let camera = frame.views[0].view.inverse().unwrap();
            frame.draw(
                veil_mesh,
                veil,
                camera
                    * Mat4::from_translation(Vec3::new(0.0, 0.0, -0.12))
                    * Mat4::from_scale(Vec3::new(0.2, 0.2, 0.2)),
            );
        } else {
            frame.views[0].exposure = hostile.any();
        }
        for _ in 0..3 {
            let mut view = View::new(hostile.matrix(), hostile.matrix());
            view.viewport = hostile.rgba();
            view.exposure = hostile.any();
            view.prepass = hostile.next().is_multiple_of(2);
            view.target = if !probe_nan && hostile.next().is_multiple_of(2) {
                ViewTarget::Output
            } else {
                ViewTarget::Texture(monitor)
            };
            view.clear = ViewClear::Color(hostile.rgba());
            frame.views.push(view);
        }
        for _ in 0..6 {
            let draw = frame.draw(
                cube_mesh,
                if hostile.next().is_multiple_of(2) {
                    grey
                } else {
                    toon
                },
                hostile.matrix(),
            );
            draw.color = hostile.rgba();
            let draw = frame.draw(
                cube_mesh,
                shifting,
                Mat4::from_trs(hostile.vec(), Quat::IDENTITY, hostile.vec()),
            );
            draw.color = hostile.rgba();
            frame.draw_skinned(
                strip_mesh,
                toon,
                Mat4::IDENTITY,
                &[hostile.matrix(), hostile.matrix()],
            );
            frame.lights.push(Light::Point(PointLight {
                position: hostile.vec(),
                color: hostile.rgb(),
                intensity: hostile.any(),
                range: hostile.any(),
                shadows: Some(LocalShadows {
                    constant_bias: hostile.any(),
                    normal_bias: hostile.any(),
                    softness: hostile.any(),
                    strength: hostile.any(),
                }),
                layers: hostile.next(),
            }));
            frame.lights.push(Light::Spot(SpotLight {
                position: hostile.vec(),
                direction: hostile.vec(),
                color: hostile.rgb(),
                intensity: hostile.any(),
                range: hostile.any(),
                inner_angle: hostile.any(),
                outer_angle: hostile.any(),
                shadows: Some(LocalShadows::default()),
                layers: u32::MAX,
            }));
            frame.billboards.push(Billboard {
                position: hostile.vec(),
                size: [hostile.any(), hostile.any()],
                color: hostile.rgba(),
                uv_rect: hostile.rgba(),
                rotation: hostile.any(),
                axis: Some(hostile.vec()),
                blend: if hostile.next().is_multiple_of(2) {
                    BillboardBlend::Alpha
                } else {
                    BillboardBlend::Additive
                },
                depth: if hostile.next().is_multiple_of(2) {
                    DebugDepth::Tested
                } else {
                    DebugDepth::Overlay
                },
                ..Billboard::default()
            });
            frame.debug.set_line_width(hostile.any());
            frame.debug.line(
                hostile.vec(),
                hostile.vec(),
                hostile.rgba(),
                DebugDepth::Tested,
            );
            frame.debug.wire_sphere(
                hostile.vec(),
                hostile.any(),
                hostile.rgba(),
                DebugDepth::Overlay,
            );
            frame.debug.cone(
                hostile.vec(),
                hostile.vec(),
                hostile.any(),
                hostile.any(),
                hostile.rgba(),
                DebugDepth::Tested,
            );
            frame.debug.grid(
                hostile.matrix(),
                hostile.next(),
                hostile.any(),
                hostile.rgba(),
                DebugDepth::Tested,
            );
        }
        if probe_nan {
            // Lines and overlay billboards are drawn after the veil in their own colours, which
            // may be black: leave them out of the rounds that look for poisoned pixels.
            frame.debug.clear();
            for billboard in &mut frame.billboards {
                billboard.depth = DebugDepth::Tested;
            }
        }
        // A material whose every number is anything.
        renderer
            .set_material(
                shifting,
                &Material {
                    shading: if hostile.next().is_multiple_of(2) {
                        Shading::Pbr
                    } else {
                        Shading::Toon(ToonParams {
                            bands: hostile.next(),
                            thresholds: hostile.rgba(),
                            band_levels: hostile.rgba(),
                            softness: hostile.any(),
                            wrap: hostile.any(),
                            shadow_tint: hostile.rgb(),
                            shadow_level: hostile.any(),
                            rim_color: hostile.rgb(),
                            rim_strength: hostile.any(),
                            rim_threshold: hostile.any(),
                            rim_softness: hostile.any(),
                            rim_lit_only: false,
                            specular_color: hostile.rgb(),
                            specular_size: hostile.any(),
                            specular_softness: hostile.any(),
                            specular_strength: hostile.any(),
                            vertex_color_shadow: true,
                            ambient_strength: hostile.any(),
                        })
                    },
                    base_color: hostile.rgba(),
                    metallic: hostile.any(),
                    roughness: hostile.any(),
                    normal_scale: hostile.any(),
                    occlusion_strength: hostile.any(),
                    emissive: hostile.rgb(),
                    emissive_strength: hostile.any(),
                    alpha: match hostile.next() % 4 {
                        0 => AlphaMode::Opaque,
                        1 => AlphaMode::Mask {
                            cutoff: hostile.any(),
                        },
                        2 => AlphaMode::Blend,
                        _ => AlphaMode::Premultiplied,
                    },
                    uv_transform: UvTransform {
                        offset: [hostile.any(), hostile.any()],
                        scale: [hostile.any(), hostile.any()],
                        rotation: hostile.any(),
                    },
                    outline: Some(Outline {
                        width: hostile.any(),
                        min_pixels: hostile.any(),
                        max_pixels: hostile.any(),
                        color: OutlineColor::Darken {
                            factor: hostile.any(),
                            saturation: hostile.any(),
                        },
                        ..Outline::default()
                    }),
                    depth_bias: hostile.any(),
                    sway: Some(Sway {
                        amplitude: hostile.any(),
                        frequency: hostile.any(),
                        direction: [hostile.any(), hostile.any()],
                        spatial_frequency: hostile.any(),
                        weight: SwayWeight::Height {
                            base: hostile.any(),
                            top: hostile.any(),
                        },
                    }),
                    ..Material::default()
                },
            )
            .unwrap();
        let stats = renderer
            .render_offscreen(&mut target, &frame, &mut [])
            .unwrap_or_else(|error| panic!("round {round}: the frame was refused: {error}"));
        assert!(
            stats.views >= 1,
            "round {round}: the good view is always drawn"
        );
        let mut pixels = vec![0_u8; target.byte_len()];
        target.read_back_into(&mut pixels);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|texel| texel[3] == 255),
            "round {round}: the output is opaque"
        );
        if probe_nan {
            let poisoned = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .position(|texel| texel[..3].contains(&0));
            assert!(
                poisoned.is_none(),
                "round {round}: a pixel that is not a number at {poisoned:?}: {stats:?}"
            );
        }
    }
    renderer
        .set_material(shifting, &Material::default())
        .unwrap();

    // And after all of it, the good frame still draws the good picture.
    good(&mut frame);
    let after = render(&mut renderer, &mut target, &frame);
    for (&(x, y), expected) in probes.iter().zip(&baseline) {
        let seen = pixel(&after, x, y);
        assert!(
            seen.iter().zip(expected).all(|(a, b)| a.abs_diff(*b) <= 1),
            "afterwards: pixel ({x}, {y}) is {seen:?}, was {expected:?}"
        );
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_normal_mapped_back_face_is_the_reverse_of_its_front() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(2.0)).unwrap();
    // A normal map tilted thirty degrees towards the tangent (+X on this wall).
    let tilted = renderer
        .create_texture(&TextureDesc {
            width: 1,
            height: 1,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::None,
            pixels: &[191, 128, 238, 255],
        })
        .unwrap();
    let leaf = renderer
        .create_material(&Material {
            double_sided: true,
            normal_texture: Some(tilted),
            ..Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 1.0)
        })
        .unwrap();
    let mut frame = Frame::new();
    frame.environment.ambient = Ambient::Constant([0.0; 3]);
    frame.draw(wall, leaf, Mat4::IDENTITY);
    let mut seen = Vec::new();
    // From the front with the sun along the tilted normal; then from behind
    // with the sun along that normal reversed, which is the back face's normal.
    for side in [1.0_f32, -1.0] {
        let mut view = View::new(
            Mat4::look_at(Vec3::new(0.0, 0.0, 5.0 * side), Vec3::ZERO, Vec3::Y),
            Mat4::perspective(0.9, 1.0, 0.1, 100.0),
        );
        view.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
        view.tonemap = Tonemap::None;
        frame.views.clear();
        frame.views.push(view);
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(-0.5 * side, 0.0, -0.866 * side),
            color: [1.0, 1.0, 1.0],
            illuminance: 0.5,
            shadows: None,
        });
        seen.push(centre(&render(&mut renderer, &mut target, &frame))[0]);
    }
    assert!(
        seen[0] > 150,
        "premise: the sun meets the tilted normal head on, got {seen:?}"
    );
    assert!(
        seen[0].abs_diff(seen[1]) <= 3,
        "the back face is lit like the front under the reversed sun, got {seen:?}"
    );
}

#[test]
fn texture_sizes_that_overflow_are_refused_and_billboards_take_a_sampler() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let empty: [u8; 0] = [];
    for format in [TextureFormat::Rgba8Unorm, TextureFormat::Rgba32Float] {
        assert!(matches!(
            renderer.create_texture(&TextureDesc {
                width: u32::MAX,
                height: u32::MAX,
                format,
                mips: Mips::None,
                pixels: &empty,
            }),
            Err(RenderError::InvalidTexture(_))
        ));
    }
    assert!(renderer.create_render_target(0, 4).is_err());
    assert!(renderer.create_render_target(u32::MAX, u32::MAX).is_err());

    // A two-texel texture read through a nearest, clamped sampler of the billboard's own.
    let halves = renderer
        .create_texture(&TextureDesc {
            width: 2,
            height: 1,
            format: TextureFormat::Rgba8Srgb,
            mips: Mips::None,
            pixels: &[255, 0, 0, 255, 0, 0, 255, 255],
        })
        .unwrap();
    let nearest = renderer
        .create_sampler(&SamplerDesc::nearest_clamp())
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.billboards.push(Billboard {
        position: Vec3::ZERO,
        size: [3.0, 3.0],
        texture: Some(halves),
        sampler: Some(nearest),
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    });
    let pixels = render(&mut renderer, &mut target, &frame);
    let left = pixel(&pixels, SIZE / 2 - 4, SIZE / 2);
    let right = pixel(&pixels, SIZE / 2 + 4, SIZE / 2);
    // Unfiltered: pure red and pure blue right up to the seam (which side is which depends on
    // the projection's handedness, not on the sampler).
    for texel in [left, right] {
        assert!(
            (texel[0] > 250 && texel[2] < 5) || (texel[2] > 250 && texel[0] < 5),
            "nearest sampling keeps the texels unblended, got {left:?} and {right:?}"
        );
    }
    assert_ne!(left[0] > 250, right[0] > 250, "the two halves differ");
    renderer.destroy_sampler(nearest);
    renderer.destroy_texture(halves);
    // The billboard now names things that are gone: it is simply not drawn.
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
}

#[test]
fn height_fog_keeps_thickening_along_a_path_that_crosses_its_base() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    // An unlit black ceiling seen straight up from below the fog's base:
    // the fog colour is all that shows, so the red channel is the amount.
    let ceiling = renderer.create_mesh(&floor(4000.0)).unwrap();
    let black = renderer
        .create_material(&Material {
            double_sided: true,
            ..Material::unlit([0.0, 0.0, 0.0, 1.0])
        })
        .unwrap();
    let mut frame = Frame::new();
    frame.environment.fog = Fog {
        mode: FogMode::Off,
        color: [1.0, 0.0, 0.0],
        height: Some(HeightFog {
            base: 0.0,
            falloff: 0.5,
            density: 0.1,
        }),
        ..Fog::default()
    };
    let mut seen = Vec::new();
    for height in [0.0_f32, 10.0, 30.0] {
        let mut view = View::new(
            Mat4::look_at(
                Vec3::new(0.0, -10.0, 0.0),
                Vec3::new(0.0, 0.0, 0.001),
                Vec3::Z,
            ),
            Mat4::perspective(0.5, 1.0, 0.5, 5000.0),
        );
        view.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
        view.tonemap = Tonemap::None;
        frame.views.clear();
        frame.views.push(view);
        frame.draws.clear();
        frame.draw(
            ceiling,
            black,
            Mat4::from_translation(Vec3::new(0.0, height, 0.0)),
        );
        seen.push(f32::from(centre(&render(&mut renderer, &mut target, &frame))[0]) / 255.0);
    }
    // Exact: 10 m below the base at density 0.1, then 0.1 / 0.5 * (1 - exp(-0.5 h)) above it.
    // Red is display-encoded (sRGB), so the comparison is made in encoded values.
    let encode = |linear: f32| {
        if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        }
    };
    for (height, got) in [0.0_f32, 10.0, 30.0].iter().zip(&seen) {
        let optical = 0.1 * 10.0 + 0.2 * (1.0 - (-0.5 * height).exp());
        let want = encode(1.0 - (-optical).exp());
        assert!(
            (got - want).abs() < 0.02,
            "ceiling at {height} m: fog {got} where {want} is right ({seen:?})"
        );
    }
    assert!(
        seen[0] <= seen[1] + 0.005 && seen[1] <= seen[2] + 0.005,
        "a farther surface along the same ray is never less fogged: {seen:?}"
    );
}

#[test]
fn an_untextured_billboard_with_its_own_sampler_is_drawn() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let nearest = renderer
        .create_sampler(&SamplerDesc::nearest_clamp())
        .unwrap();
    for depth in [DebugDepth::Tested, DebugDepth::Overlay] {
        let mut frame = Frame::new();
        frame.views.push(front_view());
        frame.billboards.push(Billboard {
            position: Vec3::ZERO,
            size: [3.0, 3.0],
            color: [1.0, 0.0, 0.0, 1.0],
            texture: None,
            sampler: Some(nearest),
            depth,
            ..Billboard::default()
        });
        let seen = centre(&render(&mut renderer, &mut target, &frame));
        assert!(
            seen[0] > 250 && seen[1] < 5 && seen[2] < 5,
            "{depth:?}: a plain red billboard naming a sampler shows red, got {seen:?}"
        );
    }
}

#[test]
fn a_light_faded_out_through_its_range_is_not_an_error() {
    let Some((_device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mut frame = Frame::new();
    frame.views.push(front_view());
    for range in [0.0, -0.0, -1.0e-6] {
        frame.lights.push(Light::Point(PointLight {
            range,
            ..PointLight::default()
        }));
    }
    frame.lights.push(Light::Point(PointLight {
        range: f32::NAN,
        ..PointLight::default()
    }));
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.lights_submitted, 4);
    assert_eq!(
        stats.lights_invalid, 1,
        "only the light whose range is not a number is invalid"
    );
}

#[test]
fn materials_changed_every_frame_show_at_once() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&wall(1.0)).unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    // More materials than the table first holds, each changed every
    // frame, and each drawn: every record read must be this frame's.
    let mut materials = Vec::new();
    for _ in 0..300 {
        materials.push(
            renderer
                .create_material(&Material::unlit([0.0, 0.0, 0.0, 1.0]))
                .unwrap(),
        );
    }
    for step in 0..12_u32 {
        let red = (step % 4) as f32 / 3.0;
        for (index, material) in materials.iter().enumerate() {
            let shade = if index == 299 { red } else { 1.0 - red };
            renderer
                .set_material(*material, &Material::unlit([shade, 0.0, 0.0, 1.0]))
                .unwrap();
        }
        frame.draws.clear();
        // Only the last material faces the camera; the others are drawn behind it.
        for (index, material) in materials.iter().enumerate() {
            let z = if index == 299 { 0.0 } else { -2.0 };
            frame.draw(
                wall,
                *material,
                Mat4::from_translation(Vec3::new(0.0, 0.0, z)),
            );
        }
        let seen = centre(&render(&mut renderer, &mut target, &frame));
        let want = renew_math::linear_to_srgb(red) * 255.0;
        assert!(
            (f32::from(seen[0]) - want).abs() < 3.0,
            "frame {step}: the material's new colour shows at once, got {seen:?}, want {want}"
        );
        assert!(renderer.stats().bytes_uploaded > 0);
    }
    assert_eq!(device.validation_report().errors, 0);
}
