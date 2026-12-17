//! One small scene rendered offscreen: the frame really draws, the
//! counters say what was drawn, and a steady frame leaves the heap alone.

#![allow(
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "one protocol: fixture, warm-up, premise checks, measured window"
)]

use renew_math::{Mat4, Vec3};
use renew_memory::{CountingAllocator, counters};
use renew_mesh::MeshData;
use renew_render::{
    Billboard, DebugDepth, DirectionalLight, Frame, Light, Material, Mips, Outline, OverlayPass,
    Phase, PhaseItems, PointLight, RenderError, RenderExtension, Renderer, RendererDesc,
    SceneDepth, SunShadows, TextureDesc, TextureFormat, ToonParams, View, ViewContext,
};
use renew_rhi::{
    BindEntry, ColorTargetState, Compare, DepthStencilState, Device, DeviceDesc, DeviceError, Draw,
    DrawList, Extent, Format, GraphicsPipelineDesc, ImageDesc, ImageRegion, LayoutEntry,
    SamplerInfo, ScissorRect, Stages, Validation, Viewport, bytes,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const SIZE: u32 = 96;

fn quad(half: f32) -> MeshData {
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

/// A two-joint strip along +Y.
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

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * SIZE + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

#[test]
fn a_frame_draws_counts_and_then_stops_allocating() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-render-frame",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device bring-up failed: {error}"),
    };
    let mut target = device
        .create_offscreen_target(Extent {
            width: SIZE,
            height: SIZE,
        })
        .unwrap();
    let mut renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            shadow_map_size: 256,
            local_shadow_size: 64,
            ..RendererDesc::default()
        },
    )
    .unwrap();
    let ground = renderer.create_mesh(&quad(20.0)).unwrap();
    let skinned = renderer.create_mesh(&strip()).unwrap();
    let grey = renderer
        .create_material(&Material::pbr([0.5, 0.5, 0.5, 1.0], 0.0, 0.8))
        .unwrap();
    let toon = renderer
        .create_material(&Material {
            outline: Some(Outline::default()),
            double_sided: true,
            ..Material::toon([0.9, 0.3, 0.2, 1.0], ToonParams::default())
        })
        .unwrap();

    // Two material runs over one index list.
    let mut two_runs = quad(1.0);
    two_runs.submeshes = vec![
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
    let split = renderer.create_mesh(&two_runs).unwrap();
    assert_eq!(renderer.mesh_submeshes(split).len(), 2);
    assert!(renderer.destroy_mesh(split) && !renderer.destroy_mesh(split));
    let split = renderer.create_mesh(&two_runs).unwrap();

    // Textures: provided mip chains, half floats, and sizes that do not add up.
    let three_levels = vec![128_u8; (16 + 4 + 1) * 4];
    let mipped = renderer
        .create_texture(&TextureDesc {
            width: 4,
            height: 4,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::Provided(3),
            pixels: &three_levels,
        })
        .unwrap();
    let halves = vec![0_u8; 2 * 2 * 8];
    renderer
        .create_texture(&TextureDesc {
            width: 2,
            height: 2,
            format: TextureFormat::Rgba16Float,
            mips: Mips::None,
            pixels: &halves,
        })
        .unwrap();
    assert!(matches!(
        renderer.create_texture(&TextureDesc::srgb(4, 4, &three_levels)),
        Err(RenderError::InvalidTexture(_))
    ));
    assert!(matches!(
        renderer
            .create_texture(&TextureDesc::srgb(4, 4, &three_levels).with_mips(Mips::Provided(9))),
        Err(RenderError::InvalidTexture(_))
    ));
    // A material may not name a texture that is gone.
    assert!(renderer.destroy_texture(mipped));
    assert!(matches!(
        renderer.create_material(&Material {
            base_color_texture: Some(mipped),
            ..Material::default()
        }),
        Err(RenderError::InvalidHandle("texture"))
    ));

    // A frame with nothing in it is still a frame: the output is cleared.
    let empty = renderer
        .render_offscreen(&mut target, &Frame::new(), &mut [])
        .unwrap();
    assert_eq!((empty.views, empty.draw_calls), (0, 0));

    let mut frame = Frame::new();
    frame.sun = Some(DirectionalLight {
        shadows: Some(SunShadows::default()),
        ..DirectionalLight::default()
    });
    let mut pixels = vec![0_u8; target.byte_len()];
    let fill = |frame: &mut Frame, phase: f32| {
        frame.clear();
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(0.0, 3.0, 8.0), Vec3::new(0.0, 0.5, 0.0), Vec3::Y),
            Mat4::perspective(0.9, 1.0, 0.1, 100.0),
        ));
        frame.draw(ground, grey, Mat4::IDENTITY);
        // One run of the split mesh, lifted clear of the ground, plus a draw of a mesh that no longer exists.
        frame
            .draw(
                split,
                grey,
                Mat4::from_translation(Vec3::new(0.0, 0.5, 2.0)),
            )
            .submesh = 1;
        frame.draw(renew_render::MeshHandle::INVALID, grey, Mat4::IDENTITY);
        for column in 0..4 {
            let bend = Mat4::from_rotation_z(phase * 0.3);
            frame.draw_skinned(
                skinned,
                toon,
                Mat4::from_translation(Vec3::new(column as f32 * 1.5 - 2.25, 0.0, 0.0)),
                &[Mat4::IDENTITY, bend],
            );
        }
        for index in 0..24 {
            frame.lights.push(Light::Point(PointLight {
                position: Vec3::new(index as f32 * 0.7 - 8.0, 0.5, phase.sin()),
                color: [1.0, 0.6, 0.3],
                ..PointLight::default()
            }));
        }
        frame.debug.wire_sphere(
            Vec3::new(0.0, 1.0, 0.0),
            1.0 + phase * 0.01,
            [0.0, 1.0, 0.0, 1.0],
            DebugDepth::Tested,
        );
        frame
            .debug
            .cross(Vec3::ZERO, 1.0, [1.0; 4], DebugDepth::Overlay);
        frame.billboards.push(Billboard {
            position: Vec3::new(2.0, 2.0, 0.0),
            ..Billboard::default()
        });
        frame.time = phase;
    };

    // Warm-up: buffers, pipelines and draw lists reach their working size.
    let mut stats = renderer.stats().to_owned();
    for step in 0..4 {
        fill(&mut frame, step as f32);
        stats = renderer
            .render_offscreen(&mut target, &frame, &mut [])
            .unwrap();
    }
    target.read_back_into(&mut pixels);
    let ground_pixel = pixel(&pixels, SIZE / 2, SIZE - 8);
    assert!(
        ground_pixel[0] > 20 && ground_pixel[3] == 255,
        "the lit ground must be visible near the bottom of the picture, got {ground_pixel:?}"
    );
    let sky_pixel = pixel(&pixels, 4, 2);
    assert!(
        sky_pixel[2] > sky_pixel[0],
        "the top of the picture is sky, got {sky_pixel:?}"
    );
    assert_eq!(stats.views, 1);
    assert_eq!(stats.draws_submitted, 6);
    assert_eq!(stats.draws_invalid, 1);
    assert_eq!(stats.instances, 6, "nothing here is out of view");
    // Meshes: ground, one run of the split mesh, the four strips as one instanced draw, and their
    // outline hulls as another. Then the sky, the depth-tested lines, the billboard, the resolve
    // and the overlay lines: one draw each.
    assert_eq!(stats.draw_calls, 4 + 5);
    assert_eq!(
        (
            stats.views_invalid,
            stats.lights_invalid,
            stats.draws_unposed
        ),
        (0, 0, 0)
    );
    assert_eq!((stats.overlays_invalid, stats.values_sanitized), (0, 0));
    assert_eq!(stats.shadow_cascades, 4);
    assert_eq!(stats.lights_submitted, 24);
    assert!(stats.lights_visible > 0 && stats.passes >= 4);

    // The measured window: whole frames, refilled and rendered, with the scene moving.
    let mut phase = 4.0;
    let verdict = counters::quiet_window(5, || {
        for _ in 0..6 {
            phase += 0.37;
            fill(&mut frame, phase);
            renderer
                .render_offscreen(&mut target, &frame, &mut [])
                .unwrap();
        }
    });
    verdict.expect("a steady frame allocates and frees nothing");

    // A draw list built elsewhere runs as one more pass over the output:
    // a red square in the top-left corner, over the finished scene.
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .unwrap();
    let red = device
        .create_image(&ImageDesc::texture(
            Format::Rgba8Unorm,
            Extent {
                width: 1,
                height: 1,
            },
        ))
        .unwrap();
    red.write(ImageRegion::level(&red, 0, 0), &[255, 0, 0, 255])
        .unwrap();
    let sampler = device.create_sampler_with(&SamplerInfo::nearest()).unwrap();
    let group = device
        .create_bind_group(&layout, &[BindEntry::image(0, &red, &sampler)])
        .unwrap();
    let pipeline = device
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
        .unwrap();
    let mut hud = DrawList::new();
    hud.push_with(
        Draw::new(&pipeline)
            .bind(0, &group)
            .vertices(0, 3)
            .viewport(Viewport::new(0.0, 0.0, 16.0, 16.0))
            .scissor(ScissorRect::new(0, 0, 16, 16)),
        bytes::of_f32(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0]),
    );
    let mut overlay = OverlayPass::new(&hud, &[]);
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut overlay])
        .unwrap();
    target.read_back_into(&mut pixels);
    let corner = pixel(&pixels, 4, 4);
    assert!(
        corner[0] > 250 && corner[1] < 5 && corner[2] < 5,
        "the overlay square is red, got {corner:?}"
    );
    let beside = pixel(&pixels, 40, 4);
    assert!(
        beside[2] > beside[0],
        "and the sky beside it is untouched, got {beside:?}"
    );
    // An extension may sample the scene depth in the transparent phase:
    // this one replaces the picture with depth as red.
    let mut probe = DepthProbe {
        pipeline: device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(
                    include_bytes!("../shaders/fullscreen.vert.spv"),
                    include_bytes!("../shaders/resolve.frag.spv"),
                )
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(
                    renderer.phase_format(Phase::Transparent),
                )])
                .depth(
                    DepthStencilState::read_only(Renderer::DEPTH_FORMAT).compare(Compare::Always),
                ),
            )
            .unwrap(),
        layout,
        sampler,
        group: None,
        generation: None,
    };
    renderer
        .render_offscreen(&mut target, &frame, &mut [&mut probe])
        .unwrap();
    target.read_back_into(&mut pixels);
    let ground_depth = pixel(&pixels, SIZE / 2, SIZE - 4);
    let sky_depth = pixel(&pixels, 4, 2);
    assert!(
        ground_depth[0] > 30 && ground_depth[1] < 5,
        "near ground shows its depth as red, got {ground_depth:?}"
    );
    assert!(
        sky_depth[0] < 3,
        "the sky is at the far plane, depth zero, got {sky_depth:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

/// Draws the scene depth over the picture, scaled up so near surfaces are visible.
struct DepthProbe {
    pipeline: renew_rhi::GraphicsPipeline,
    layout: renew_rhi::BindGroupLayout,
    sampler: renew_rhi::Sampler,
    group: Option<renew_rhi::BindGroup>,
    generation: Option<u32>,
}

impl RenderExtension for DepthProbe {
    fn scene_depth(&mut self, device: &Device, depth: &SceneDepth<'_>) -> Result<(), RenderError> {
        if self.generation != Some(depth.generation) {
            self.group = Some(device.create_bind_group(
                &self.layout,
                &[BindEntry::image(0, depth.image, &self.sampler)],
            )?);
            self.generation = Some(depth.generation);
        }
        Ok(())
    }

    fn contribute(&mut self, phase: Phase, _view: &ViewContext, out: &mut PhaseItems<'_>) {
        if phase == Phase::Transparent
            && let Some(group) = self.group.as_ref()
        {
            let draw = Draw::new(&self.pipeline).bind(0, group).vertices(0, 3);
            out.push_with(
                draw,
                bytes::of_f32(&[40.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0]),
            );
        }
    }
}
