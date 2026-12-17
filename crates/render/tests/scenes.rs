//! Scene features rendered offscreen and checked by pixel and by counter:
//! extension draws in every phase, frames abandoned by an extension, image
//! skies, the diagnostic views, views that keep what is under them, and
//! the resource calls a scene is built from. Pixels are compared with
//! tolerances so the checks hold on a software rasterizer. They skip when
//! no Vulkan runtime is present.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test scaffolding: small integers, and helpers that fail the test by panicking"
)]

use renew_math::{Aabb3, Mat4, Vec3};
use renew_mesh::MeshData;
use renew_render::{
    Billboard, BillboardBlend, CubeTextureDesc, DebugDepth, DebugView, DirectionalLight, Frame,
    Light, Material, Mips, OverlayPass, Phase, PhaseItems, PointLight, RenderError,
    RenderExtension, Renderer, RendererDesc, SamplerDesc, Sky, SunShadows, TextureDesc,
    TextureFormat, Tonemap, View, ViewClear, ViewContext, ViewTarget,
};
use renew_rhi::{
    BufferUsage, BufferWrite, ColorTargetState, DepthStencilState, Device, DeviceDesc, DeviceError,
    Draw, DrawList, Extent, Format, GraphicsPipeline, GraphicsPipelineDesc, OffscreenTarget,
    Validation,
};

const SIZE: u32 = 32;

/// A device, a square target and a renderer, or `None` without a GPU.
fn setup() -> Option<(Device, OffscreenTarget, Renderer)> {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-render-scenes",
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
    read(target)
}

fn read(target: &OffscreenTarget) -> Vec<u8> {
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

/// Whether the colour channels of `seen` are within `tolerance` of `want`.
fn near(seen: [u8; 4], want: [u8; 3], tolerance: u8) -> bool {
    seen.iter()
        .zip(want)
        .all(|(&have, want)| have.abs_diff(want) <= tolerance)
}

/// The sRGB byte a linear value encodes to.
fn encoded(linear: f32) -> u8 {
    let s = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[test]
fn a_target_in_another_format_is_refused_before_anything_is_drawn() {
    let Some((device, mut target, _)) = setup() else {
        return;
    };
    let other = if target.surface_format() == Format::Rgba8Unorm {
        Format::Bgra8Unorm
    } else {
        Format::Rgba8Unorm
    };
    let mut renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: other,
            shadow_map_size: 64,
            local_shadow_size: 32,
            ..RendererDesc::default()
        },
    )
    .unwrap();
    assert_eq!(renderer.desc().output_format, other);
    assert!(format!("{renderer:?}").contains(&format!("{other:?}")));
    let mut frame = Frame::new();
    frame.views.push(front_view());
    assert!(matches!(
        renderer.render_offscreen(&mut target, &frame, &mut []),
        Err(RenderError::OutputFormat)
    ));
    assert_eq!(renderer.stats().views, 0, "nothing was planned");
}

/// One full-viewport triangle of a fixed colour (linear 0.5, 0.5, 1.0).
fn solid_pipeline(
    device: &Device,
    format: Format,
    depth: Option<DepthStencilState>,
    push_bytes: u32,
) -> GraphicsPipeline {
    let targets = [ColorTargetState::opaque(format)];
    let desc = GraphicsPipelineDesc::new(
        include_bytes!("../shaders/fullscreen.vert.spv"),
        include_bytes!("../shaders/clear.frag.spv"),
    )
    .color_targets(&targets);
    let desc = if push_bytes > 0 {
        desc.push_constants(push_bytes)
    } else {
        desc
    };
    let desc = match depth {
        Some(depth) => desc.depth(depth),
        None => desc,
    };
    device.create_graphics_pipeline(&desc).unwrap()
}

/// Draws its solid triangle in the phases it is given, every way a phase accepts one.
struct Painter {
    plain: GraphicsPipeline,
    pushed: GraphicsPipeline,
    phases: Vec<Phase>,
    viewports: Vec<[f32; 4]>,
    dropped: u32,
}

impl RenderExtension for Painter {
    fn contribute(&mut self, phase: Phase, _view: &ViewContext, out: &mut PhaseItems<'_>) {
        if !self.phases.contains(&phase) {
            return;
        }
        let viewport = out.viewport();
        self.viewports
            .push([viewport.x, viewport.y, viewport.width, viewport.height]);
        let plain = || Draw::new(&self.plain).vertices(0, 3);
        let pushed = || Draw::new(&self.pushed).vertices(0, 3);
        out.push(plain());
        // Ordered by depth in the transparent phase, straight in otherwise.
        out.push_sorted(10.0, plain(), &[]);
        out.push_sorted(5.0, pushed(), &[0; 16]);
    }

    fn frame_dropped(&mut self) {
        self.dropped += 1;
    }
}

#[test]
fn extension_draws_reach_the_opaque_and_transparent_phases_of_their_view() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let depth = Some(DepthStencilState::read_only(Renderer::DEPTH_FORMAT));
    let format = renderer.phase_format(Phase::Transparent);
    let mut painter = Painter {
        plain: solid_pipeline(&device, format, depth, 0),
        pushed: solid_pipeline(&device, format, depth, 16),
        phases: vec![Phase::Transparent],
        viewports: Vec::new(),
        dropped: 0,
    };
    let mut frame = Frame::new();
    let mut view = front_view();
    view.viewport = [0.5, 0.0, 0.5, 1.0];
    frame.views.push(view);
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [&mut painter])
        .unwrap();
    assert_eq!(stats.extension_draws, 3);
    // The draws were given the view's own rectangle: the right half.
    let half = (SIZE / 2) as f32;
    assert_eq!(painter.viewports, [[half, 0.0, half, SIZE as f32]]);
    let pixels = read(&target);
    let shown = [encoded(0.5), encoded(0.5), 255];
    assert!(
        near(pixel(&pixels, SIZE * 3 / 4, SIZE / 2), shown, 4),
        "{:?}",
        pixel(&pixels, SIZE * 3 / 4, SIZE / 2)
    );
    assert!(
        near(pixel(&pixels, SIZE / 4, SIZE / 2), [0, 0, 0], 2),
        "the left half is outside the view"
    );
    // In the opaque phase the same calls go straight into the pass; the sky
    // is drawn behind them afterwards, where depth was left at the far plane.
    painter.phases = vec![Phase::Opaque];
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [&mut painter])
        .unwrap();
    assert_eq!(stats.extension_draws, 3);
    assert_eq!(painter.dropped, 0);
    assert_eq!(device.validation_report().errors, 0);
}

/// Refuses to prepare, as an extension whose own resources failed would.
struct Refuses;

impl RenderExtension for Refuses {
    fn prepare(&mut self, _device: &Device, _view: &ViewContext) -> Result<(), RenderError> {
        Err(RenderError::InvalidHandle("particle system"))
    }

    fn contribute(&mut self, _phase: Phase, _view: &ViewContext, _out: &mut PhaseItems<'_>) {}
}

#[test]
fn an_extension_that_fails_abandons_the_frame_and_the_next_one_draws() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let depth = Some(DepthStencilState::read_only(Renderer::DEPTH_FORMAT));
    let format = renderer.phase_format(Phase::Transparent);
    let mut listener = Painter {
        plain: solid_pipeline(&device, format, depth, 0),
        pushed: solid_pipeline(&device, format, depth, 16),
        phases: vec![Phase::Transparent],
        viewports: Vec::new(),
        dropped: 0,
    };
    let wall_mesh = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.draw(wall_mesh, red, Mat4::IDENTITY);
    let before = *renderer.stats();
    let mut refuses = Refuses;
    let outcome =
        renderer.render_offscreen(&mut target, &frame, &mut [&mut listener, &mut refuses]);
    assert!(
        matches!(outcome, Err(RenderError::InvalidHandle("particle system"))),
        "{outcome:?}"
    );
    assert_eq!(
        listener.dropped, 1,
        "every extension hears the frame never ran"
    );
    assert_eq!(
        renderer.stats().views,
        before.views,
        "an abandoned frame leaves the last frame's counters"
    );
    // Without the failing extension the same frame draws.
    listener.phases.clear();
    let pixels = renderer
        .render_offscreen(&mut target, &frame, &mut [&mut listener])
        .map(|_| read(&target))
        .unwrap();
    assert!(
        near(centre(&pixels), [255, 0, 0], 2),
        "{:?}",
        centre(&pixels)
    );
    assert_eq!(listener.dropped, 1);
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn an_overlay_pass_draws_over_the_frame_with_its_own_writes() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let pipeline = solid_pipeline(&device, renderer.phase_format(Phase::Overlay), None, 0);
    let mut list = DrawList::new();
    list.push(Draw::new(&pipeline).vertices(0, 3));
    let buffer = device.create_buffer(64, BufferUsage::PerFrame).unwrap();
    let bytes = [7_u8; 16];
    let writes = [BufferWrite::new(&buffer, 0, &bytes)];
    let mut hud = OverlayPass::new(&list, &writes);
    assert_eq!(format!("{hud:?}"), "OverlayPass { draws: 1, writes: 1 }");
    let mut frame = Frame::new();
    frame.views.push(front_view());
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut hud])
        .unwrap();
    let seen = centre(&read(&target));
    assert!(near(seen, [encoded(0.5), encoded(0.5), 255], 4), "{seen:?}");
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn image_skies_and_a_plain_gradient_fill_the_background() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let face = [200_u8, 50, 50, 255].repeat(4);
    let cube = renderer
        .create_cube_texture(&CubeTextureDesc {
            size: 2,
            format: TextureFormat::Rgba8Srgb,
            mips: Mips::None,
            faces: [&face; 6],
        })
        .unwrap();
    let green = [50_u8, 200, 50, 255].repeat(8);
    let panorama = renderer
        .create_texture(&TextureDesc::srgb(4, 2, &green).with_mips(Mips::None))
        .unwrap();
    let mut frame = Frame::new();
    let mut view = front_view();
    view.clear = ViewClear::Sky;
    frame.views.push(view);
    for (sky, want) in [
        (
            Sky::Cube {
                texture: cube,
                intensity: 1.0,
                rotation_y: 0.3,
            },
            [200, 50, 50],
        ),
        (
            Sky::Equirect {
                texture: panorama,
                intensity: 1.0,
                rotation_y: 0.0,
            },
            [50, 200, 50],
        ),
        // No sun disc: the gradient alone, here one colour all round.
        (
            Sky::Gradient {
                zenith: [0.2, 0.4, 0.8],
                horizon: [0.2, 0.4, 0.8],
                ground: [0.2, 0.4, 0.8],
                horizon_sharpness: 2.5,
                sun_disc: None,
            },
            [encoded(0.2), encoded(0.4), encoded(0.8)],
        ),
    ] {
        frame.environment.sky = sky;
        let seen = centre(&render(&mut renderer, &mut target, &frame));
        assert!(near(seen, want, 6), "{sky:?}: {seen:?}");
    }
    // Half the strength is half the light.
    frame.environment.sky = Sky::Equirect {
        texture: panorama,
        intensity: 0.5,
        rotation_y: 0.0,
    };
    let half = centre(&render(&mut renderer, &mut target, &frame));
    let linear_green = 0.5 * ((200.0_f32 / 255.0 + 0.055) / 1.055).powf(2.4);
    assert!(
        near(
            half,
            [
                encoded(0.5 * 0.0319),
                encoded(linear_green),
                encoded(0.5 * 0.0319)
            ],
            6
        ),
        "{half:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn each_diagnostic_view_shows_the_quantity_it_names() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(3.0)).unwrap();
    let material = renderer
        .create_material(&Material::pbr([0.2, 0.6, 0.9, 1.0], 0.25, 0.75))
        .unwrap();
    let mut frame = Frame::new();
    frame.draw(mesh, material, Mat4::IDENTITY);
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.0, 0.0, -1.0),
        color: [1.0; 3],
        illuminance: 2.0,
        shadows: Some(SunShadows::default()),
    });
    let mut look = |debug_view: DebugView| {
        let mut view = front_view();
        view.debug_view = debug_view;
        frame.views.clear();
        frame.views.push(view);
        centre(&render(&mut renderer, &mut target, &frame))
    };
    for (debug_view, want) in [
        (
            DebugView::BaseColor,
            [encoded(0.2), encoded(0.6), encoded(0.9)],
        ),
        (DebugView::Normals, [encoded(0.5), encoded(0.5), 255]),
        (DebugView::Roughness, [encoded(0.75); 3]),
        (DebugView::Metallic, [encoded(0.25); 3]),
        // No point or spot light reaches any cell.
        (
            DebugView::LightCount,
            [encoded(0.02), encoded(0.02), encoded(0.1)],
        ),
    ] {
        let seen = look(debug_view);
        assert!(
            near(seen, want, 4),
            "{debug_view:?}: {seen:?} against {want:?}"
        );
    }
    // The lighting alone, on a mid-grey surface: no colour of its own.
    let lighting = look(DebugView::Lighting);
    assert!(
        lighting[0].abs_diff(lighting[2]) <= 3 && lighting[0] > 20,
        "{lighting:?}"
    );
    // The first cascade covers the wall: red-tinted.
    let cascades = look(DebugView::Cascades);
    assert!(
        cascades[0] > cascades[1] + 30 && cascades[0] > cascades[2] + 30,
        "{cascades:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_view_can_leave_out_debug_shapes_shadows_and_lights_of_other_layers() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(3.0)).unwrap();
    let grey = renderer
        .create_material(&Material::pbr([0.5, 0.5, 0.5, 1.0], 0.0, 0.8))
        .unwrap();
    let mut frame = Frame::new();
    frame.environment.ambient_intensity = 0.0;
    frame.draw(mesh, grey, Mat4::IDENTITY);
    frame.lights.push(Light::Point(PointLight {
        position: Vec3::new(0.0, 0.0, 1.0),
        color: [1.0; 3],
        intensity: 20.0,
        range: 5.0,
        layers: 2,
        ..PointLight::default()
    }));
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.0, -0.5, -1.0).normalize(),
        color: [1.0; 3],
        illuminance: 0.5,
        shadows: Some(SunShadows::default()),
    });
    frame.billboards.push(Billboard {
        position: Vec3::new(0.0, 0.0, 1.0),
        size: [0.5, 0.5],
        color: [0.0, 1.0, 0.0, 1.0],
        ..Billboard::default()
    });
    frame.billboards.push(Billboard {
        position: Vec3::new(1.5, 0.0, 1.0),
        size: [0.5, 0.5],
        color: [0.0, 1.0, 0.0, 1.0],
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    });
    frame.debug.line(
        Vec3::new(-2.0, -1.0, 1.0),
        Vec3::new(2.0, -1.0, 1.0),
        [0.0, 1.0, 0.0, 1.0],
        DebugDepth::Tested,
    );
    frame.debug.line(
        Vec3::new(-2.0, 1.0, 1.0),
        Vec3::new(2.0, 1.0, 1.0),
        [0.0, 1.0, 0.0, 1.0],
        DebugDepth::Overlay,
    );
    let mut everything = front_view();
    everything.layers = 1 | 2;
    frame.views.push(everything);
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    let shown = read(&target);
    assert!(stats.shadow_cascades > 0 && stats.lights_visible == 1);
    assert!(
        centre(&shown)[1] > 200,
        "the billboard is drawn: {:?}",
        centre(&shown)
    );

    // The same frame through a view of layer one only, without debug
    // shapes and without shadows.
    let mut plain = everything;
    plain.layers = 1;
    plain.debug = false;
    plain.shadows = false;
    frame.views[0] = plain;
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    let pixels = read(&target);
    assert_eq!(stats.shadow_cascades, 0);
    assert_eq!(stats.local_shadows, 0);
    assert_eq!(
        stats.lights_visible, 0,
        "the layer-two light is not in this view"
    );
    let seen = centre(&pixels);
    assert!(
        seen[0].abs_diff(seen[1]) <= 3,
        "no green billboard over the wall: {seen:?}"
    );
    let (lit, unlit) = (pixel(&shown, 6, SIZE / 2), pixel(&pixels, 6, SIZE / 2));
    assert!(
        unlit[0] + 20 < lit[0],
        "without the point light the wall is darker: {unlit:?} against {lit:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_later_view_that_keeps_the_picture_draws_over_it_with_its_own_depth() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(1.0)).unwrap();
    let small = renderer.create_mesh(&wall(0.5)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let green = renderer
        .create_material(&Material::unlit([0.0, 1.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.draw(mesh, red, Mat4::IDENTITY).layers = 1;
    // Behind the red wall, seen only by the second view.
    frame
        .draw(
            small,
            green,
            Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)),
        )
        .layers = 2;
    let mut first = front_view();
    first.layers = 1;
    let mut second = front_view();
    second.layers = 2;
    second.order = 1;
    second.clear = ViewClear::Keep;
    frame.views.push(first);
    frame.views.push(second);
    let pixels = render(&mut renderer, &mut target, &frame);
    assert!(
        near(centre(&pixels), [0, 255, 0], 2),
        "{:?}",
        centre(&pixels)
    );
    let edge = pixel(&pixels, 21, SIZE / 2);
    assert!(
        near(edge, [255, 0, 0], 2),
        "the first view's picture is kept: {edge:?}"
    );
    assert!(near(pixel(&pixels, 1, 1), [0, 0, 0], 2));

    // Two views with a prepass on one target: the second keeps the first's normals.
    frame.views[0].prepass = true;
    frame.views[1].prepass = true;
    frame.views[1].clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
    let pixels = render(&mut renderer, &mut target, &frame);
    assert!(
        near(centre(&pixels), [0, 255, 0], 2),
        "{:?}",
        centre(&pixels)
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_lens_with_no_far_plane_sees_into_the_distance() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(300.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let blue = renderer
        .create_material(&Material::unlit([0.0, 0.0, 1.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    let mut view = front_view();
    view.projection = Mat4::perspective_infinite(0.9, 1.0, 0.1);
    frame.views.push(view);
    frame.draw(
        mesh,
        red,
        Mat4::from_translation(Vec3::new(0.0, 0.0, -2000.0)),
    );
    // A nearer, smaller wall in front of it.
    frame.draw(
        mesh,
        blue,
        Mat4::from_translation(Vec3::new(0.0, 0.0, -900.0))
            * Mat4::from_scale(Vec3::new(0.1, 0.1, 1.0)),
    );
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    let pixels = read(&target);
    assert_eq!(stats.draws_culled, 0);
    assert!(
        near(centre(&pixels), [0, 0, 255], 2),
        "{:?}",
        centre(&pixels)
    );
    // The far wall around it, two kilometres out.
    let far = pixel(&pixels, 13, SIZE / 2);
    assert!(near(far, [255, 0, 0], 2), "{far:?}");
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn tone_curves_and_a_post_chain_given_no_usable_time_step() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(3.0)).unwrap();
    let white = renderer
        .create_material(&Material::unlit([1.0, 1.0, 1.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.draw(mesh, white, Mat4::IDENTITY);
    let mut view = front_view();
    frame.views.push(view);
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [255; 3],
        1
    ));
    // Reinhard maps one to a half.
    view.tonemap = Tonemap::Reinhard;
    frame.views[0] = view;
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(seen, [encoded(0.5); 3], 3), "{seen:?}");
    // A time step that is not a number is taken as none: the picture is
    // the one a zero step gives.
    frame.post = Some(renew_post::PostSettings::default());
    frame.dt = f32::NAN;
    let without_step = centre(&render(&mut renderer, &mut target, &frame));
    frame.dt = 0.0;
    let zero_step = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(
        without_step,
        [zero_step[0], zero_step[1], zero_step[2]],
        1
    ));
    assert!(without_step[0] > 100, "{without_step:?}");
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn resources_answer_for_what_they_name_and_draws_of_missing_ones_are_counted() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(1.0)).unwrap();
    let bounds = renderer.mesh_bounds(mesh).unwrap();
    assert_eq!(
        (bounds.min(), bounds.max()),
        (Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, 1.0, 0.0))
    );
    let red = Material::unlit([1.0, 0.0, 0.0, 1.0]);
    let material = renderer.create_material(&red).unwrap();
    assert_eq!(renderer.material(material), Some(&red));
    // The renderer's own flat normal map and sampler are valid for any material.
    let flat = renderer
        .create_material(&Material {
            normal_texture: Some(renderer.flat_normal_texture()),
            sampler: Some(renderer.default_sampler()),
            ..Material::pbr([0.5, 0.5, 0.5, 1.0], 0.0, 0.5)
        })
        .unwrap();
    let plain = renderer
        .create_material(&Material::pbr([0.5, 0.5, 0.5, 1.0], 0.0, 0.5))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.3, -0.3, -1.0).normalize(),
        color: [1.0; 3],
        illuminance: 1.0,
        shadows: None,
    });
    frame.draw(mesh, flat, Mat4::IDENTITY);
    let with_flat_map = centre(&render(&mut renderer, &mut target, &frame));
    frame.draws[0].material = plain;
    let without_map = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(
        with_flat_map,
        [without_map[0], without_map[1], without_map[2]],
        2
    ));

    // Draws naming what does not exist, or a run the mesh lacks, or bounds
    // that are not a box, are left out and counted; bounds placed elsewhere
    // cull the draw.
    frame.draws.clear();
    frame.draw(mesh, material, Mat4::IDENTITY);
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [255, 0, 0],
        2
    ));
    assert!(renderer.destroy_material(material));
    assert!(!renderer.destroy_material(material));
    assert_eq!(renderer.material(material), None);
    frame.draw(mesh, plain, Mat4::IDENTITY).submesh = 5;
    frame.draw(mesh, plain, Mat4::IDENTITY).bounds = Some(Aabb3 {
        min: Vec3::new(f32::NAN, 0.0, 0.0),
        max: Vec3::ONE,
    });
    frame.draw(mesh, plain, Mat4::IDENTITY).bounds = Some(Aabb3::new(
        Vec3::new(-1.0, -1.0, 50.0),
        Vec3::new(1.0, 1.0, 52.0),
    ));
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.draws_invalid, 3);
    assert_eq!(stats.draws_culled, 1);
    assert!(near(centre(&read(&target)), [0, 0, 0], 2));

    // Changing what a material samples rebuilds its bindings at once.
    let yellow = renderer
        .create_texture(&TextureDesc::srgb(1, 1, &[255, 255, 0, 255]))
        .unwrap();
    let swapped = renderer
        .create_material(&Material::unlit([1.0; 4]))
        .unwrap();
    frame.draws.clear();
    frame.draw(mesh, swapped, Mat4::IDENTITY);
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [255; 3],
        2
    ));
    renderer
        .set_material(
            swapped,
            &Material {
                base_color_texture: Some(yellow),
                ..Material::unlit([1.0; 4])
            },
        )
        .unwrap();
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [255, 255, 0],
        2
    ));

    // Freeing. A billboard with its own sampler holds a binding of its
    // texture; freeing the texture lets that go and the billboard is no
    // longer drawn.
    assert!(renderer.destroy_mesh(mesh));
    assert_eq!(renderer.mesh_bounds(mesh), None);
    frame.draws.clear();
    let nearest = renderer
        .create_sampler(&SamplerDesc::nearest_clamp())
        .unwrap();
    let texture = renderer
        .create_texture(&TextureDesc::srgb(1, 1, &[0, 255, 0, 255]))
        .unwrap();
    frame.billboards.push(Billboard {
        size: [3.0, 3.0],
        texture: Some(texture),
        sampler: Some(nearest),
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    });
    // And one tested against the scene, drawn from the transparent queue.
    frame.billboards.push(Billboard {
        position: Vec3::new(0.0, 0.0, -1.0),
        size: [3.0, 3.0],
        texture: Some(texture),
        sampler: Some(nearest),
        ..Billboard::default()
    });
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [0, 255, 0],
        2
    ));
    assert!(renderer.destroy_texture(texture));
    assert!(!renderer.destroy_texture(texture));
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [0, 0, 0],
        2
    ));
    // A render target that has been drawn and shown the same way.
    let monitor = renderer.create_render_target(8, 8).unwrap();
    let picture = renderer.render_target_texture(monitor).unwrap();
    let mut inner = front_view();
    inner.target = ViewTarget::Texture(monitor);
    inner.clear = ViewClear::Color([1.0, 0.0, 1.0, 1.0]);
    // The target's own view does not see the billboards that show it.
    inner.layers = 1;
    frame.views.push(inner);
    for billboard in &mut frame.billboards {
        billboard.texture = Some(picture);
        billboard.layers = 2;
    }
    let shown = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(shown, [255, 0, 255], 2), "{shown:?}");
    assert!(renderer.destroy_render_target(monitor));
    assert!(!renderer.destroy_render_target(monitor));
    assert_eq!(renderer.render_target_texture(monitor), None);
    assert!(
        !renderer.destroy_texture(picture),
        "its texture went with it"
    );
    frame.views.pop();
    assert!(near(
        centre(&render(&mut renderer, &mut target, &frame)),
        [0, 0, 0],
        2
    ));
    // A frame after all of that still draws.
    frame.draws.clear();
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn meshes_and_textures_that_cannot_be_made_are_refused_and_a_large_mesh_is_not() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mut skinned = wall(1.0);
    skinned.joints = vec![[300, 0, 0, 0]; 4];
    skinned.weights = vec![[1.0, 0.0, 0.0, 0.0]; 4];
    assert!(matches!(
        renderer.create_mesh(&skinned),
        Err(RenderError::TooManyJoints {
            found: 301,
            max: 256
        })
    ));
    assert!(matches!(
        renderer.create_texture(&TextureDesc::srgb(0, 4, &[])),
        Err(RenderError::InvalidTexture(_))
    ));
    // More vertices than 16-bit indices can name: a grid of 260 x 260.
    let side = 260_u32;
    let mut grid = MeshData::default();
    for y in 0..side {
        for x in 0..side {
            let at = |i: u32| i as f32 / (side - 1) as f32 * 2.0 - 1.0;
            grid.positions.push([at(x), at(y), 0.0]);
        }
    }
    for y in 0..side - 1 {
        for x in 0..side - 1 {
            let i = y * side + x;
            grid.indices
                .extend_from_slice(&[i, i + 1, i + side + 1, i, i + side + 1, i + side]);
        }
    }
    let large = renderer.create_mesh(&grid).unwrap();
    let blue = renderer
        .create_material(&Material::unlit([0.0, 0.0, 1.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.draw(large, blue, Mat4::IDENTITY);
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(seen, [0, 0, 255], 2), "{seen:?}");
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn texel_formats_decode_and_samplers_address_as_described() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(2.0)).unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    let mut show = |renderer: &mut Renderer, material: &Material| {
        let handle = renderer.create_material(material).unwrap();
        frame.draws.clear();
        frame.draw(mesh, handle, Mat4::IDENTITY);
        render(renderer, &mut target, &frame)
    };
    // The same byte read as colour and as data, and a float texel.
    let grey = [128_u8, 128, 128, 255];
    // Four by four with its mips made on the device; a uniform image has
    // the same colour at every level.
    let block = grey.repeat(16);
    let srgb = renderer
        .create_texture(&TextureDesc::srgb(4, 4, &block))
        .unwrap();
    let linear = renderer
        .create_texture(&TextureDesc::linear(1, 1, &grey))
        .unwrap();
    let half: Vec<u8> = [0.5_f32, 0.5, 0.5, 1.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let float = renderer
        .create_texture(&TextureDesc {
            width: 1,
            height: 1,
            format: TextureFormat::Rgba32Float,
            mips: Mips::None,
            pixels: &half,
        })
        .unwrap();
    for (texture, want) in [
        (srgb, 128),
        (linear, encoded(128.0 / 255.0)),
        (float, encoded(0.5)),
    ] {
        let seen = show(
            &mut renderer,
            &Material {
                base_color_texture: Some(texture),
                ..Material::unlit([1.0; 4])
            },
        );
        let seen = centre(&seen);
        assert!(near(seen, [want; 3], 3), "{seen:?} against {want}");
    }
    // Red then blue, stretched over two tiles: what lies past the edge
    // depends on the addressing.
    let pair = [255_u8, 0, 0, 255, 0, 0, 255, 255];
    let texture = renderer
        .create_texture(&TextureDesc::linear(2, 1, &pair).with_mips(Mips::None))
        .unwrap();
    let red = [255, 0, 0];
    let blue = [0, 0, 255];
    for (sampler, first_quarter, last_quarter) in [
        (SamplerDesc::nearest_repeat(), red, blue),
        (SamplerDesc::nearest_clamp(), blue, blue),
        (
            SamplerDesc {
                address_u: renew_render::Address::MirroredRepeat,
                ..SamplerDesc::nearest_clamp()
            },
            blue,
            red,
        ),
    ] {
        let sampler_handle = renderer.create_sampler(&sampler).unwrap();
        let mut material = Material {
            base_color_texture: Some(texture),
            sampler: Some(sampler_handle),
            ..Material::unlit([1.0; 4])
        };
        material.uv_transform.scale = [2.0, 1.0];
        let row = show(&mut renderer, &material);
        // View +X is screen left: these columns are u = 1.25 and u = 1.8.
        let (at_first, at_last) = (pixel(&row, 12, SIZE / 2), pixel(&row, 5, SIZE / 2));
        assert!(
            near(at_first, first_quarter, 2),
            "{sampler:?}: {at_first:?}"
        );
        assert!(near(at_last, last_quarter, 2), "{sampler:?}: {at_last:?}");
        assert!(renderer.destroy_sampler(sampler_handle));
    }
    // The defaults: tiling, filtered.
    assert_eq!(SamplerDesc::default(), SamplerDesc::linear_repeat());
    let clamp = SamplerDesc::linear_clamp();
    assert_eq!(
        (clamp.address_u, clamp.address_v, clamp.mag),
        (
            renew_render::Address::ClampToEdge,
            renew_render::Address::ClampToEdge,
            renew_render::Filter::Linear
        )
    );
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn overlay_billboards_batch_when_alike_and_overlays_reach_render_targets() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mut frame = Frame::new();
    frame.views.push(front_view());
    let overlay = |x: f32, blend| Billboard {
        position: Vec3::new(x, 0.0, 0.0),
        size: [0.5, 0.5],
        color: [0.0, 1.0, 0.0, 1.0],
        blend,
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    };
    frame.billboards = vec![
        overlay(-1.0, BillboardBlend::Alpha),
        overlay(1.0, BillboardBlend::Alpha),
    ];
    let alike = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    frame.billboards[1].blend = BillboardBlend::Additive;
    let unlike = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(unlike.draw_calls, alike.draw_calls + 1);
    let pixels = read(&target);
    let right = (SIZE / 2) + (1.0 / 2.41 * (SIZE / 2) as f32) as u32;
    assert!(
        pixel(&pixels, right, SIZE / 2)[1] > 200,
        "{:?}",
        pixel(&pixels, right, SIZE / 2)
    );

    // A render target's own view draws its overlay shapes into it, and the
    // output shows that picture on a wall.
    let monitor = renderer.create_render_target(16, 16).unwrap();
    let picture = renderer.render_target_texture(monitor).unwrap();
    let mesh = renderer.create_mesh(&wall(3.0)).unwrap();
    let screen = renderer
        .create_material(&Material {
            base_color_texture: Some(picture),
            ..Material::unlit([1.0; 4])
        })
        .unwrap();
    frame.views.clear();
    let mut inner = front_view();
    inner.target = ViewTarget::Texture(monitor);
    frame.views.push(inner);
    let mut outer = front_view();
    outer.debug = false;
    frame.views.push(outer);
    frame.billboards = vec![Billboard {
        size: [3.0, 3.0],
        color: [1.0, 0.0, 0.0, 1.0],
        depth: DebugDepth::Overlay,
        ..Billboard::default()
    }];
    frame.debug.line(
        Vec3::new(-2.0, 1.5, 0.0),
        Vec3::new(2.0, 1.5, 0.0),
        [0.0, 0.0, 1.0, 1.0],
        DebugDepth::Overlay,
    );
    frame.draw(mesh, screen, Mat4::IDENTITY);
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .unwrap();
    assert_eq!(stats.views, 2);
    let seen = centre(&read(&target));
    assert!(near(seen, [255, 0, 0], 4), "{seen:?}");
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn the_default_material_outlives_a_request_to_free_it() {
    let Some((device, mut target, mut renderer)) = setup() else {
        return;
    };
    let mesh = renderer.create_mesh(&wall(1.0)).unwrap();
    let red = renderer
        .create_material(&Material::unlit([1.0, 0.0, 0.0, 1.0]))
        .unwrap();
    let mut frame = Frame::new();
    frame.views.push(front_view());
    frame.draw(mesh, red, Mat4::IDENTITY);
    // The renderer draws every view's background through the default
    // material's bindings: freeing it once left every later frame empty.
    let default = renderer.default_material();
    assert!(!renderer.destroy_material(default));
    assert_eq!(renderer.material(default), Some(&Material::default()));
    let seen = centre(&render(&mut renderer, &mut target, &frame));
    assert!(near(seen, [255, 0, 0], 2), "{seen:?}");
    assert_eq!(device.validation_report().errors, 0);
}
