//! The general frame path allocates nothing in steady state: draw lists
//! and streams are refilled, thousands of draws over hundreds of
//! distinct resources are recorded, and the engine-side allocation
//! counters do not move.
//!
//! Driver-side host allocations are invisible here by design — they are
//! instrumented separately through the device's own ledger.

use renew_memory::{CountingAllocator, counters};
use renew_rhi::{
    BindEntry, BufferUsage, BufferWrite, Color, ColorTarget, ColorTargetState, DepthStencilState,
    DepthTarget, Device, DeviceDesc, DeviceError, Draw, DrawList, Extent, Format, Frame, FramePass,
    GraphicsPipelineDesc, ImageDesc, ImageRegion, IndexFormat, LayoutEntry, SamplerInfo,
    ScissorRect, Stages, StepMode, Target, Validation, VertexAttr, VertexFormat, VertexLayout,
    bytes,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/gen_fullscreen.vert.spv");
static SAMPLE_FS: &[u8] = include_bytes!("../shaders/gen_sample.frag.spv");
static STREAM_VS: &[u8] = include_bytes!("../shaders/gen_stream.vert.spv");
static COLOR_FS: &[u8] = include_bytes!("../shaders/gen_color.frag.spv");

const GROUPS: usize = 300;
const DRAWS_PER_GROUP: u32 = 8;

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one gate: fixtures, warmup, and the measured frame read top to bottom"
)]
fn steady_state_general_frames_allocate_nothing() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-rhi-general-zero-alloc",
        validation: Validation::Off,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message })
            if std::env::var_os("RENEW_GOLDEN").is_none_or(|v| v != "1") =>
        {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device bring-up failed: {error}"),
    };
    let extent = Extent {
        width: 64,
        height: 64,
    };
    let mut target = device
        .create_offscreen_target_with(extent, Format::Rgba8Unorm)
        .expect("target");
    let scene = device
        .create_image(&ImageDesc::render_target(Format::Rgba16Float, extent))
        .expect("scene colour");
    let depth = device
        .create_image(&ImageDesc::render_target(Format::Depth32Float, extent))
        .expect("scene depth");
    let sampler = device
        .create_sampler_with(&SamplerInfo::linear())
        .expect("sampler");

    // Hundreds of distinct bind groups, each with its own block range,
    // over a handful of textures.
    let layout = device
        .create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::uniform(1, Stages::BOTH),
        ])
        .expect("layout");
    let block_stride = device.limits().uniform_offset_alignment.max(32) as usize;
    let blocks = device
        .create_buffer(block_stride * GROUPS, BufferUsage::PerFrame)
        .expect("block buffer");
    let block_bytes = vec![0u8; block_stride * GROUPS];
    let textures: Vec<_> = (0..16u8)
        .map(|shade| {
            let texture = device
                .create_image(&ImageDesc::texture(
                    Format::Rgba8Unorm,
                    Extent {
                        width: 1,
                        height: 1,
                    },
                ))
                .expect("texture");
            texture
                .write(
                    ImageRegion::level(&texture, 0, 0),
                    &[shade * 16, 255, 255, 255],
                )
                .expect("upload");
            texture
        })
        .collect();
    let groups: Vec<_> = (0..GROUPS)
        .map(|index| {
            device
                .create_bind_group(
                    &layout,
                    &[
                        BindEntry::image(0, &textures[index % textures.len()], &sampler),
                        BindEntry::uniform(1, &blocks, index * block_stride, 32),
                    ],
                )
                .expect("group")
        })
        .collect();
    let scene_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba16Float)])
                .depth(DepthStencilState::new(Format::Depth32Float)),
        )
        .expect("scene pipeline");

    // Immediate geometry through streams, and a final pass sampling the
    // scene.
    let attributes = [
        VertexAttr {
            location: 0,
            format: VertexFormat::Float32x2,
            offset: 0,
        },
        VertexAttr {
            location: 1,
            format: VertexFormat::Unorm8x4,
            offset: 8,
        },
    ];
    let overlay_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                .vertex_layouts(&[VertexLayout {
                    stride: 12,
                    step: StepMode::Vertex,
                    attributes: &attributes,
                }])
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("overlay pipeline");
    let present_layout = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("present layout");
    let present_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&present_layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("present pipeline");
    let present_group = device
        .create_bind_group(&present_layout, &[BindEntry::image(0, &scene, &sampler)])
        .expect("present group");
    let mut vertices = device.create_stream(1 << 16).expect("vertex stream");
    let mut indices = device.create_stream(1 << 12).expect("index stream");
    let mut scene_draws = DrawList::new();
    let mut surface_draws = DrawList::new();
    let push = bytes::of_f32(&[1.0f32; 8]).to_vec();

    let mut frame = |target: &mut renew_rhi::OffscreenTarget| {
        // A texture changed every frame: queued, applied in the frame.
        textures[0]
            .write_deferred(ImageRegion::rect(0, 0, 0, 0, 1, 1), &[0, 255, 255, 255])
            .expect("queued upload");
        scene_draws.clear();
        surface_draws.clear();
        vertices.clear();
        indices.clear();
        for group in &groups {
            for column in 0..DRAWS_PER_GROUP {
                scene_draws.push_with(
                    Draw::new(&scene_pipeline)
                        .bind(0, group)
                        .vertices(0, 3)
                        .scissor(ScissorRect::new(column * 8, 0, 8, 64)),
                    &push,
                );
            }
        }
        surface_draws.push_with(
            Draw::new(&present_pipeline)
                .bind(0, &present_group)
                .vertices(0, 3),
            &push,
        );
        let index_at = indices.push_u16(&[0, 1, 2, 2, 1, 3]);
        for quad in 0..64u8 {
            let at = u32::try_from(vertices.len()).expect("a small stream");
            let x = f32::from(quad) / 32.0 - 1.0;
            for (dx, dy) in [(0.0, 0.0), (0.0, 0.1), (0.02, 0.0), (0.02, 0.1)] {
                vertices.push_f32(&[x + dx, dy - 1.0]);
                vertices.push(&[quad * 4, 255, 0, 255]);
            }
            surface_draws.push(
                Draw::new(&overlay_pipeline)
                    .vertex_stream(0, vertices.buffer(), at)
                    .index_stream(indices.buffer(), index_at, IndexFormat::U16)
                    .indices(0, 6),
            );
        }
        // The streams were created at their working size; a growing
        // frame would be a warmup frame, not a steady one.
        assert!(!vertices.prepare(&device).expect("prepare"));
        assert!(!indices.prepare(&device).expect("prepare"));
        let black = Color::new(0.0, 0.0, 0.0, 1.0);
        let passes = [
            FramePass::new(&[ColorTarget::clear(Target::image(&scene), black)])
                .depth(DepthTarget::clear(&depth, 0.0))
                .draws(&scene_draws),
            FramePass::new(&[ColorTarget::clear(Target::Surface, black)]).draws(&surface_draws),
        ];
        target
            .render_frame(&Frame {
                writes: &[
                    BufferWrite::new(&blocks, 0, &block_bytes),
                    vertices.write(),
                    indices.write(),
                ],
                passes: &passes,
            })
            .expect("general frame");
    };

    // Warmup: the lists, the streams and the target's bookkeeping reach
    // their working sizes.
    for _ in 0..4 {
        frame(&mut target);
    }
    let verdict = counters::quiet_window(5, || {
        for _ in 0..8 {
            frame(&mut target);
        }
    });
    eprintln!(
        "general path: {} draws and {} bind groups per frame; engine counters {:?}",
        GROUPS * DRAWS_PER_GROUP as usize + 65,
        GROUPS + 1,
        counters::snapshot()
    );
    if let Err(activity) = verdict {
        panic!("the general frame path was loud in every window (last: {activity})");
    }
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    // The scene behind, sampled into the surface: the last group's
    // texture tint, green and blue full.
    assert_eq!(&pixels[(32 * 64 + 60) * 4 + 1..][..2], &[255, 255]);
}
