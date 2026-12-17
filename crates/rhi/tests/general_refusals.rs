//! What the general frame path refuses, and what it must not get wrong:
//! malformed frames are refused whole by name in every build profile and
//! leave the next frame untouched; hostile numbers are refused or
//! sanitised; and the state bugs a review found stay fixed. Each test
//! runs under `Validation::Required` and asserts zero validation errors.

use renew_rhi::{
    BindEntry, BufferUsage, BufferWrite, Color, ColorTarget, ColorTargetState, Compare,
    DepthStencilState, DepthTarget, Device, DeviceDesc, DeviceError, Draw, DrawList, Extent,
    Format, Frame, FramePass, GraphicsPipeline, GraphicsPipelineDesc, ImageDesc, ImageRegion,
    ImageSlice, IndexFormat, LayoutEntry, LoadOp, MeshDesc, OffscreenTarget, SamplerInfo,
    ScissorRect, Stages, StencilFace, StencilOp, StencilState, StepMode, StoreOp, Target,
    TargetError, Validation, VertexAttr, VertexFormat, VertexLayout, Viewport, bytes,
};

static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/gen_fullscreen.vert.spv");
static SAMPLE_FS: &[u8] = include_bytes!("../shaders/gen_sample.frag.spv");
static SOLID_VS: &[u8] = include_bytes!("../shaders/gen_solid.vert.spv");
static SOLID_FS: &[u8] = include_bytes!("../shaders/gen_solid.frag.spv");
static BLOCK_FS: &[u8] = include_bytes!("../shaders/gen_block.frag.spv");
static STREAM_VS: &[u8] = include_bytes!("../shaders/gen_stream.vert.spv");
static COLOR_FS: &[u8] = include_bytes!("../shaders/gen_color.frag.spv");

fn device() -> Result<Option<Device>, DeviceError> {
    let strict = std::env::var_os("RENEW_GOLDEN").is_some_and(|v| v == "1");
    match Device::new(&DeviceDesc {
        app_name: "renew-rhi-refusal-tests",
        validation: Validation::Required,
    }) {
        Ok(device) => Ok(Some(device)),
        Err(DeviceError::LoaderUnavailable { message }) if !strict => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            Ok(None)
        }
        Err(DeviceError::ValidationUnavailable) if !strict => {
            eprintln!("SKIP: validation layer not installed");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn assert_clean(device: &Device) {
    let report = device.validation_report();
    assert_eq!(
        report.errors, 0,
        "validation errors; first messages: {:?}",
        report.first_messages
    );
}

const BLACK: Color = Color::new(0.0, 0.0, 0.0, 1.0);
const RED: Color = Color::new(1.0, 0.0, 0.0, 1.0);
const UNORM: Format = Format::Rgba8Unorm;
const WHOLE: [f32; 4] = [-1.0, -1.0, 2.0, 2.0];
const LEFT_HALF: [f32; 4] = [-1.0, -1.0, 1.0, 2.0];

fn extent(width: u32, height: u32) -> Extent {
    Extent { width, height }
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn read(target: &OffscreenTarget) -> Vec<u8> {
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
}

fn solid_push(rect: [f32; 4], color: [f32; 4], depth: f32) -> Vec<u8> {
    let mut values = rect.to_vec();
    values.extend_from_slice(&color);
    values.extend_from_slice(&[depth, 0.0, 0.0, 0.0]);
    bytes::of_f32(&values).to_vec()
}

fn sample_push() -> Vec<u8> {
    bytes::of_f32(&[1.0f32, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]).to_vec()
}

/// The reason a frame was refused; panics (in a test body's stead) when
/// it was not refused.
#[track_caller]
fn refusal(result: Result<(), TargetError>) -> &'static str {
    match result {
        Err(TargetError::InvalidFrame { reason }) => reason,
        other => {
            assert!(other.is_err(), "the frame was accepted");
            ""
        }
    }
}

/// A surface-only frame over one draw list.
fn surface_frame(target: &mut OffscreenTarget, list: &DrawList) -> Result<(), TargetError> {
    target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(list)],
    })
}

struct Kit {
    device: Device,
    target: OffscreenTarget,
    solid: GraphicsPipeline,
    sampled: renew_rhi::BindGroupLayout,
    sample: GraphicsPipeline,
    nearest: renew_rhi::Sampler,
}

#[allow(
    clippy::expect_used,
    reason = "a test fixture: failing to build it is the test failing"
)]
fn kit() -> Option<Kit> {
    let device = device().expect("device bring-up")?;
    let target = device
        .create_offscreen_target_with(extent(16, 16), UNORM)
        .expect("target");
    let solid = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("solid pipeline");
    let sampled = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("layout");
    let sample = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&sampled])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("sample pipeline");
    let nearest = device
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("sampler");
    Some(Kit {
        device,
        target,
        solid,
        sampled,
        sample,
        nearest,
    })
}

/// A stencil mark, an unmasked draw through a pipeline without stencil
/// state, then the masked content: the mask still means what it meant.
#[test]
fn a_stencil_free_draw_between_two_stencil_draws_keeps_the_reference() {
    let Some(mut kit) = kit() else { return };
    let device = &kit.device;
    if !device.supports_format(Format::DepthStencil, true) {
        return;
    }
    let ds = Format::DepthStencil;
    let image = device
        .create_image(&ImageDesc::render_target(ds, extent(16, 16)))
        .expect("depth-stencil");
    let with = |state: DepthStencilState| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                    .push_constants(48)
                    .color_targets(&[ColorTargetState::opaque(UNORM)])
                    .depth(state),
            )
            .expect("pipeline")
    };
    let always = DepthStencilState::new(ds)
        .compare(Compare::Always)
        .write(false);
    let mark = with(always.stencil(StencilState::both(StencilFace {
        pass: StencilOp::Replace,
        ..StencilFace::IGNORE
    })));
    let plain = with(always);
    let masked = with(always.stencil(StencilState::both(StencilFace {
        compare: Compare::Equal,
        ..StencilFace::IGNORE
    })));
    let mut list = DrawList::new();
    list.push_with(
        Draw::new(&mark).vertices(0, 6).stencil_reference(7),
        &solid_push(LEFT_HALF, [0.0, 0.0, 0.0, 1.0], 0.0),
    );
    list.push_with(
        Draw::new(&plain).vertices(0, 6),
        &solid_push([-0.1, -0.1, 0.05, 0.05], [0.0, 0.0, 0.0, 1.0], 0.0),
    );
    list.push_with(
        Draw::new(&masked).vertices(0, 6).stencil_reference(7),
        &solid_push(WHOLE, [0.0, 1.0, 0.0, 1.0], 0.0),
    );
    kit.target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, RED)])
                .depth(DepthTarget::clear(&image, 0.0))
                .draws(&list)],
        })
        .expect("stencil frame");
    let pixels = read(&kit.target);
    assert_eq!(
        pixel(&pixels, 16, 4, 4),
        [0, 255, 0, 255],
        "inside the mask"
    );
    assert_eq!(
        pixel(&pixels, 16, 12, 4),
        [255, 0, 0, 255],
        "outside the mask"
    );

    // A read-only depth-stencil target takes no pipeline that writes
    // stencil.
    let mut writes_stencil = DrawList::new();
    writes_stencil.push_with(
        Draw::new(&mark).vertices(0, 6).stencil_reference(1),
        &solid_push(WHOLE, [0.0; 4], 0.0),
    );
    let reason = refusal(
        kit.target.render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, RED)])
                .depth(DepthTarget::read_only(&image))
                .draws(&writes_stencil)],
        }),
    );
    assert!(reason.contains("read-only"), "{reason}");
    assert_clean(device);
}

/// Every malformed frame is refused by name before the GPU sees it, in
/// this build profile whichever it is, and the next frame is unharmed.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of malformed frames, each with the rule it breaks"
)]
fn malformed_frames_are_refused_whole_and_leave_no_trace() {
    let Some(mut kit) = kit() else { return };
    let device = kit.device.clone();
    let float_solid = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba16Float)]),
        )
        .expect("float pipeline");
    let image = device
        .create_image(&ImageDesc::render_target(UNORM, extent(16, 16)))
        .expect("render target");
    let texture = device
        .create_image(&ImageDesc::texture(UNORM, extent(16, 16)))
        .expect("texture");
    let big_depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(32, 32),
        ))
        .expect("depth");
    let group = device
        .create_bind_group(&kit.sampled, &[BindEntry::image(0, &image, &kit.nearest)])
        .expect("group");
    let mut one = DrawList::new();
    let push = solid_push(WHOLE, [0.0, 1.0, 0.0, 1.0], 0.0);
    one.push_with(Draw::new(&kit.solid).vertices(0, 6), &push);
    let empty = DrawList::new();

    // A deferred upload queued before the refusals must survive them.
    let dynamic = device
        .create_image(&ImageDesc::texture(UNORM, extent(1, 1)))
        .expect("dynamic texture");
    dynamic
        .write_deferred(ImageRegion::level(&dynamic, 0, 0), &[0, 0, 255, 255])
        .expect("queued upload");

    // A pipeline whose target format is not the pass's.
    let mut mismatched = DrawList::new();
    mismatched.push_with(Draw::new(&float_solid).vertices(0, 6), &push);
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[
            FramePass::new(&[ColorTarget::clear(Target::image(&image), RED)]),
            FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&mismatched),
        ],
    }));
    assert!(reason.contains("colour target formats"), "{reason}");
    // The first pass of the refused frame never ran: the image is still
    // unwritten, and sampling it is refused in turn.
    let mut sampling = DrawList::new();
    sampling.push_with(
        Draw::new(&kit.sample).bind(0, &group).vertices(0, 3),
        &sample_push(),
    );
    let reason = refusal(surface_frame(&mut kit.target, &sampling));
    assert!(reason.contains("nothing was ever written"), "{reason}");

    // Targets that do not exist, are not render targets, or disagree.
    let cases: [(&str, Vec<ColorTarget>, Option<DepthTarget>); 6] = [
        (
            "render-target image",
            vec![ColorTarget::clear(Target::subresource(&image, 5, 0), BLACK)],
            None,
        ),
        (
            "render-target image",
            vec![ColorTarget::clear(Target::image(&texture), BLACK)],
            None,
        ),
        (
            "same size",
            vec![ColorTarget::clear(Target::Surface, BLACK)],
            Some(DepthTarget::clear(&big_depth, 0.0)),
        ),
        (
            "outside 0..=1",
            vec![],
            Some(DepthTarget::clear(&big_depth, f32::NAN)),
        ),
        (
            "nothing was ever written",
            vec![ColorTarget::new(
                Target::image(&image),
                LoadOp::Load,
                StoreOp::Store,
            )],
            None,
        ),
        (
            "cannot load",
            vec![ColorTarget::load(Target::Surface)],
            None,
        ),
    ];
    for (needle, color, depth) in cases {
        let mut pass = FramePass::new(&color).draws(&empty);
        if let Some(depth) = depth {
            pass = pass.depth(depth);
        }
        let reason = refusal(kit.target.render_frame(&Frame {
            writes: &[],
            passes: &[pass],
        }));
        assert!(reason.contains(needle), "wanted {needle:?}, got {reason:?}");
    }
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[])],
    }));
    assert!(reason.contains("at least one target"), "{reason}");

    // Builder calls that cannot be honoured poison what they built.
    let too_many: Vec<ColorTarget> = (0..9)
        .map(|_| ColorTarget::clear(Target::image(&image), BLACK))
        .collect();
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&too_many)],
    }));
    assert!(reason.contains("MAX_COLOR_TARGETS"), "{reason}");
    let mut lists = FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]);
    for _ in 0..9 {
        lists = lists.draws(&empty);
    }
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[lists],
    }));
    assert!(reason.contains("MAX_PASS_DRAW_LISTS"), "{reason}");

    // Draws: missing pieces, ranges past their buffers, hostile numbers.
    let stream = device.create_stream(48).expect("stream");
    let stream_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                .vertex_layouts(&[VertexLayout {
                    stride: 12,
                    step: StepMode::Vertex,
                    attributes: &[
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
                    ],
                }])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("stream pipeline");
    let mesh = device
        .create_mesh(&MeshDesc::with_u16_indices(&[0u8; 36], 12, &[0, 1, 2]))
        .expect("mesh");
    let good = Draw::new(&kit.solid).vertices(0, 6);
    let streamed = Draw::new(&stream_pipeline).vertex_stream(0, stream.buffer(), 0);
    let viewport = |x: f32, width: f32, max_depth: f32| Viewport {
        x,
        y: 0.0,
        width,
        height: 8.0,
        min_depth: 0.0,
        max_depth,
    };
    // Inside twice the image limit, past the viewport limits: wider than
    // `maxViewportDimensions` (at most 32768 on any adapter that offers
    // more than 16384 for images), and a flipped viewport as tall.
    let wide = Viewport {
        x: -20_000.0,
        y: 0.0,
        width: 40_000.0,
        height: 8.0,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    let tall = Viewport {
        x: 0.0,
        y: 30_000.0,
        width: 8.0,
        height: -40_000.0,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    let draws: [(&str, Draw, &[u8]); 18] = [
        ("push-constant bytes", good.clone(), &[]),
        (
            "sets 0..MAX_BIND_GROUPS",
            good.clone().bind(9, &group),
            &push,
        ),
        (
            "vertex slots 0..MAX_VERTEX_STREAMS",
            good.clone().vertex_stream(7, stream.buffer(), 0),
            &push,
        ),
        (
            "every set its pipeline declares",
            Draw::new(&kit.sample).vertices(0, 3),
            &sample_push()[..],
        ),
        (
            "fed by nothing",
            Draw::new(&stream_pipeline).vertices(0, 3),
            &[],
        ),
        (
            "vertex range reaches past",
            streamed.clone().vertices(2, 3),
            &[],
        ),
        (
            "vertex range reaches past",
            streamed.clone().vertices(u32::MAX, u32::MAX),
            &[],
        ),
        (
            "offset lies past the end",
            Draw::new(&stream_pipeline)
                .vertex_stream(0, stream.buffer(), 4096)
                .vertices(0, 1),
            &[],
        ),
        (
            "index range reaches past the end of its index stream",
            streamed
                .clone()
                .index_stream(stream.buffer(), 0, IndexFormat::U32)
                .indices(10, 3),
            &[],
        ),
        (
            "multiple of the index width",
            streamed
                .clone()
                .index_stream(stream.buffer(), 1, IndexFormat::U16)
                .indices(0, 3),
            &[],
        ),
        (
            "names its index range",
            streamed
                .clone()
                .index_stream(stream.buffer(), 0, IndexFormat::U16),
            &[],
        ),
        (
            "past the end of its mesh",
            Draw::new(&stream_pipeline).mesh(&mesh).indices(1, 3),
            &[],
        ),
        (
            "vertex range reaches past",
            Draw::new(&stream_pipeline).mesh(&mesh).vertices(0, 4),
            &[],
        ),
        (
            "viewport",
            good.clone().viewport(viewport(f32::NAN, 8.0, 1.0)),
            &push,
        ),
        (
            "viewport",
            good.clone().viewport(viewport(0.0, 0.0, 1.0)),
            &push,
        ),
        (
            "viewport",
            good.clone().viewport(viewport(0.0, 8.0, 7.0)),
            &push,
        ),
        ("maxViewportDimensions", good.clone().viewport(wide), &push),
        ("maxViewportDimensions", good.clone().viewport(tall), &push),
    ];
    for (needle, draw, push) in draws {
        let mut list = DrawList::new();
        list.push_with(draw, push);
        let reason = refusal(surface_frame(&mut kit.target, &list));
        assert!(reason.contains(needle), "wanted {needle:?}, got {reason:?}");
    }
    // A buffer write past its buffer is a refusal, not a panic.
    let small = device
        .create_buffer(16, BufferUsage::PerFrame)
        .expect("buffer");
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[BufferWrite::new(&small, 8, &[0; 16])],
        passes: &[FramePass::new(&[ColorTarget::clear(
            Target::Surface,
            BLACK,
        )])],
    }));
    assert!(reason.contains("per-frame capacity"), "{reason}");
    // The surface twice in one pass, as an image twice is.
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[
            ColorTarget::clear(Target::Surface, BLACK),
            ColorTarget::clear(Target::Surface, BLACK),
        ])],
    }));
    assert!(reason.contains("attaches the surface twice"), "{reason}");

    // After all of that, a good frame is exactly right, and the upload
    // queued before the first refusal arrives with it.
    let dynamic_group = device
        .create_bind_group(&kit.sampled, &[BindEntry::image(0, &dynamic, &kit.nearest)])
        .expect("dynamic group");
    let mut list = DrawList::new();
    list.push_with(
        Draw::new(&kit.sample)
            .bind(0, &group)
            .vertices(0, 3)
            .scissor(ScissorRect::new(0, 0, 8, 16)),
        &sample_push(),
    );
    list.push_with(
        Draw::new(&kit.sample)
            .bind(0, &dynamic_group)
            .vertices(0, 3)
            .scissor(ScissorRect::new(8, 0, 8, 16)),
        &sample_push(),
    );
    kit.target
        .render_frame(&Frame {
            writes: &[],
            passes: &[
                FramePass::new(&[ColorTarget::clear(Target::image(&image), RED)]),
                FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list),
            ],
        })
        .expect("the frame after the refusals");
    let pixels = read(&kit.target);
    assert_eq!(pixel(&pixels, 16, 4, 8), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 16, 12, 8), [0, 0, 255, 255]);
    surface_frame(&mut kit.target, &one).expect("a plain frame");
    assert_clean(&device);
}

/// One level of an image is rendered while another is sampled: a mip
/// chain built level by level. Sampling the whole image while rendering
/// part of it is still refused by name.
#[test]
fn one_mip_is_rendered_while_another_is_sampled() {
    let Some(mut kit) = kit() else { return };
    let device = &kit.device;
    let chain = device
        .create_image(&ImageDesc::render_target(UNORM, extent(8, 8)).mips(3))
        .expect("mipped render target");
    let level = |mip: u32| {
        device
            .create_bind_group(
                &kit.sampled,
                &[BindEntry::image_slice(
                    0,
                    &chain,
                    ImageSlice::mip(mip),
                    &kit.nearest,
                )],
            )
            .expect("slice group")
    };
    let (level0, level1, level2) = (level(0), level(1), level(2));
    let whole = device
        .create_bind_group(&kit.sampled, &[BindEntry::image(0, &chain, &kit.nearest)])
        .expect("whole group");
    let from = |group: &renew_rhi::BindGroup| {
        let mut list = DrawList::new();
        list.push_with(
            Draw::new(&kit.sample).bind(0, group).vertices(0, 3),
            &sample_push(),
        );
        list
    };
    let (down1, down2, show) = (from(&level0), from(&level1), from(&level2));
    let target_of = |mip: u32| ColorTarget::clear(Target::subresource(&chain, mip, 0), BLACK);
    // Two frames, so the second starts from the layouts the first left.
    for _ in 0..2 {
        kit.target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(
                        Target::subresource(&chain, 0, 0),
                        Color::new(0.0, 1.0, 1.0, 1.0),
                    )]),
                    FramePass::new(&[target_of(1)]).draws(&down1),
                    FramePass::new(&[target_of(2)]).draws(&down2),
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&show),
                ],
            })
            .expect("level-by-level chain");
        assert_eq!(pixel(&read(&kit.target), 16, 8, 8), [0, 255, 255, 255]);
    }
    let mut texels = Vec::new();
    chain.read_back(2, 0, &mut texels).expect("last level");
    assert_eq!(&texels[..4], &[0, 255, 255, 255]);

    let sampling_whole = from(&whole);
    let reason = refusal(kit.target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[target_of(1)]).draws(&sampling_whole)],
    }));
    assert!(reason.contains("also renders into"), "{reason}");
    assert_clean(device);
}

/// The deferred queue: overlapping writes land in order without a
/// hazard, a covered write is dropped, the queue cannot grow without
/// bound while no frame is recorded, and it can be flushed on request.
#[test]
fn the_deferred_upload_queue_is_ordered_and_bounded() {
    let Some(mut kit) = kit() else { return };
    let device = &kit.device;
    let atlas = device
        .create_image(&ImageDesc::texture(UNORM, extent(8, 8)))
        .expect("atlas");
    let solid = |rgba: [u8; 4], texels: usize| rgba.repeat(texels);
    atlas
        .write(ImageRegion::level(&atlas, 0, 0), &solid([0, 0, 0, 255], 64))
        .expect("first contents");
    // No frame for a long while: the same texels rewritten many times,
    // then two rectangles that overlap without either covering the other.
    for shade in 0..200u8 {
        atlas
            .write_deferred(
                ImageRegion::rect(0, 0, 0, 0, 4, 4),
                &solid([shade, 0, 0, 255], 16),
            )
            .expect("queued");
    }
    atlas
        .write_deferred(
            ImageRegion::rect(0, 0, 2, 2, 4, 4),
            &solid([0, 255, 0, 255], 16),
        )
        .expect("queued");
    atlas
        .write_deferred(
            ImageRegion::rect(0, 0, 4, 4, 4, 4),
            &solid([0, 0, 255, 255], 16),
        )
        .expect("queued");
    let group = device
        .create_bind_group(&kit.sampled, &[BindEntry::image(0, &atlas, &kit.nearest)])
        .expect("group");
    let mut list = DrawList::new();
    list.push_with(
        Draw::new(&kit.sample).bind(0, &group).vertices(0, 3),
        &sample_push(),
    );
    surface_frame(&mut kit.target, &list).expect("frame carrying the queue");
    let mut texels = Vec::new();
    atlas.read_back(0, 0, &mut texels).expect("readback");
    assert_eq!(
        pixel(&texels, 8, 0, 0),
        [199, 0, 0, 255],
        "the last of the rewrites"
    );
    assert_eq!(
        pixel(&texels, 8, 3, 3),
        [0, 255, 0, 255],
        "the second rectangle over the first"
    );
    assert_eq!(
        pixel(&texels, 8, 5, 5),
        [0, 0, 255, 255],
        "the third over the second"
    );

    // Past the byte budget the queue applies itself; nothing is lost.
    let layers = device
        .create_image(&ImageDesc::texture(UNORM, extent(2048, 2048)).array(3))
        .expect("large array");
    let layer_bytes = vec![7u8; 2048 * 2048 * 4];
    for layer in 0..3 {
        layers
            .write_deferred(ImageRegion::level(&layers, 0, layer), &layer_bytes)
            .expect("queued past the budget");
    }
    device.flush_image_uploads().expect("explicit flush");
    for layer in [0, 2] {
        layers
            .read_back(0, layer, &mut texels)
            .expect("layer readback");
        assert_eq!(&texels[..4], &[7, 7, 7, 7]);
    }
    assert_clean(device);
}

/// Pipeline cache bytes are refused when damaged anywhere, not only in
/// the driver's header.
#[test]
fn a_damaged_pipeline_cache_is_refused_before_the_driver() {
    let Some(kit) = kit() else { return };
    let saved = kit.device.pipeline_cache_data();
    // Some drivers hand back less than a whole cache header (the distro
    // software rasterizer returns 20 bytes of its 32), which this device
    // refuses like any damaged cache; there is then no driver data here
    // to damage piece by piece.
    if saved.len() <= 60 {
        assert!(!kit.device.load_pipeline_cache(&saved), "a partial header");
        eprintln!(
            "SKIP: the driver hands back {} bytes, less than a cache header",
            saved.len()
        );
        return;
    }
    let fresh = device().expect("second device").expect("same adapter");
    let mut last_flipped = saved.clone();
    *last_flipped.last_mut().expect("bytes") ^= 1;
    let mut middle_flipped = saved.clone();
    middle_flipped[saved.len() / 2] ^= 0x04;
    assert!(
        !fresh.load_pipeline_cache(&last_flipped),
        "last byte flipped"
    );
    assert!(
        !fresh.load_pipeline_cache(&middle_flipped),
        "one bit flipped mid-payload"
    );
    assert!(
        !fresh.load_pipeline_cache(&saved[..60]),
        "cut after the headers"
    );
    assert!(
        !fresh.load_pipeline_cache(&saved[..saved.len() / 2]),
        "cut in half"
    );
    assert!(!fresh.load_pipeline_cache(&[0xAB; 4096]), "noise");
    // An undamaged envelope around another adapter's data: the envelope
    // checks pass, and the driver's own header inside is what refuses
    // it. The envelope is magic, version, length and an FNV-1a hash of
    // the payload, rebuilt here around a payload naming another vendor.
    let rewrap = |payload: &[u8]| {
        let fnv = payload
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |state, &byte| {
                (state ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        let mut envelope = saved[..20].to_vec();
        envelope.extend_from_slice(&fnv.to_le_bytes());
        envelope.extend_from_slice(payload);
        envelope
    };
    assert_eq!(
        rewrap(&saved[28..]),
        saved,
        "the envelope is rebuilt exactly"
    );
    let mut payload = saved[28..].to_vec();
    payload[8] ^= 0xFF;
    assert!(
        !fresh.load_pipeline_cache(&rewrap(&payload)),
        "another vendor's cache in a whole envelope"
    );
    assert!(fresh.load_pipeline_cache(&saved), "the whole file is taken");
    assert_clean(&fresh);
    assert_clean(&kit.device);
}

/// Numbers no sane caller sends: each is refused by name or replaced by
/// a stated value, never handed to the driver and never a panic.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of hostile inputs per public module"
)]
fn hostile_numbers_are_refused_or_sanitised() {
    const OPAQUE: [ColorTargetState; 1] = [ColorTargetState::opaque(UNORM)];
    let Some(kit) = kit() else { return };
    let device = &kit.device;
    // Images past the adapter's limits, of every kind.
    let huge = u32::MAX;
    for desc in [
        ImageDesc::texture(UNORM, extent(0, 4)),
        ImageDesc::texture(UNORM, extent(huge, huge)),
        ImageDesc::texture(UNORM, extent(32_768, 1)).volume(2),
        ImageDesc::texture(UNORM, extent(4, 4)).volume(huge),
        ImageDesc::texture(UNORM, extent(4, 4)).array(huge),
        ImageDesc::texture(UNORM, extent(4, 8)).cube(),
        ImageDesc::render_target(UNORM, extent(4, 4)).samples(3),
        ImageDesc::texture(Format::Bc1RgbaUnorm, extent(6, 6)),
    ] {
        assert!(device.create_image(&desc).is_err(), "{desc:?} was created");
    }
    assert!(
        device
            .create_offscreen_target_with(extent(huge, 1), UNORM)
            .is_err()
    );
    // Capacities no heap can hold, and ones whose rounding or per-slot
    // multiple overflows: refused before the driver or the host allocator
    // sees them, in every build profile.
    for capacity in [usize::MAX, usize::MAX - 64, usize::MAX / 2, 1 << 62] {
        assert!(
            matches!(
                device.create_buffer(capacity, BufferUsage::PerFrame),
                Err(TargetError::Unsupported { .. })
            ),
            "a {capacity}-byte buffer was not refused"
        );
        assert!(
            device.create_stream(capacity).is_err(),
            "a {capacity}-byte stream was created"
        );
    }
    // Samplers: not-a-number and out-of-range values become neutral ones.
    for info in [
        SamplerInfo::linear().lod(f32::NAN, f32::NAN, f32::NAN),
        SamplerInfo::linear().lod(9.0, -3.0, 100.0),
        SamplerInfo::linear().lod(f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY),
        SamplerInfo::linear().anisotropy(f32::NAN),
        SamplerInfo::linear().anisotropy(1.0e30),
        SamplerInfo::linear().anisotropy(-4.0),
    ] {
        device
            .create_sampler_with(&info)
            .expect("a sanitised sampler");
    }
    // Pipelines: adapter-dependent and malformed descriptions are an
    // `Err` in every build, never an assertion.
    let base = || {
        GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
            .push_constants(48)
            .color_targets(&OPAQUE)
    };
    let d32 = Format::Depth32Float;
    assert!(
        device
            .create_graphics_pipeline(&base().depth(DepthStencilState::new(d32).bias(
                f32::NAN,
                0.0,
                0.0
            )))
            .is_err()
    );
    assert!(
        device
            .create_graphics_pipeline(&base().push_constants(50))
            .is_err()
    );
    assert!(
        device
            .create_graphics_pipeline(&base().push_constants(1 << 20))
            .is_err()
    );
    assert!(device.create_graphics_pipeline(&base().samples(3)).is_err());
    let overlapping = [VertexLayout {
        stride: 8,
        step: StepMode::Vertex,
        attributes: &[VertexAttr {
            location: 0,
            format: VertexFormat::Float32x4,
            offset: 0,
        }],
    }];
    assert!(
        device
            .create_graphics_pipeline(&base().vertex_layouts(&overlapping))
            .is_err()
    );
    // Bind groups: an entry past its buffer or past the adapter's range.
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::BOTH)])
        .expect("layout");
    let buffer = device
        .create_buffer(64, BufferUsage::PerFrame)
        .expect("buffer");
    for (offset, size) in [(0, 0), (0, 65), (usize::MAX, 16), (0, usize::MAX), (3, 16)] {
        assert!(
            device
                .create_bind_group(&layout, &[BindEntry::uniform(0, &buffer, offset, size)])
                .is_err(),
            "uniform entry ({offset}, {size}) was accepted"
        );
    }
    assert!(device.create_bind_group_layout(&[]).is_err());
    assert!(
        device
            .create_bind_group_layout(&[LayoutEntry::sampled(u32::MAX, Stages::FRAGMENT)])
            .is_err(),
        "an arbitrary binding number is refused"
    );
    // Uploads and readbacks with ranges that wrap or miss.
    let texture = device
        .create_image(&ImageDesc::texture(UNORM, extent(4, 4)))
        .expect("texture");
    for region in [
        ImageRegion::rect(0, 0, huge, huge, huge, huge),
        ImageRegion::rect(0, 0, 3, 3, 2, 2),
        ImageRegion::rect(9, 0, 0, 0, 1, 1),
        ImageRegion::rect(0, 9, 0, 0, 1, 1),
        ImageRegion::rect(0, 0, 0, 0, 0, 0),
    ] {
        assert!(texture.write(region, &[0; 16]).is_err());
        assert!(texture.write_deferred(region, &[0; 16]).is_err());
    }
    let mut out = Vec::new();
    assert!(
        texture.read_back(0, 0, &mut out).is_err(),
        "nothing written yet"
    );
    assert!(texture.read_back(7, 0, &mut out).is_err());
    assert!(device.create_static_buffer(&[]).is_err());
    assert!(
        device
            .create_mesh(&MeshDesc::with_u16_indices(&[0; 12], 12, &[3]))
            .is_err()
    );
    assert!(
        device
            .create_mesh(&MeshDesc::with_u16_indices(&[0; 13], 0, &[0]))
            .is_err()
    );
    assert_clean(device);
}

/// A target may be moved between frames, a template draw re-bound per
/// object, and a stream that grew refuses what still names its old
/// buffer.
#[test]
fn moved_targets_rebound_draws_and_grown_streams() {
    let Some(kit) = kit() else { return };
    let device = kit.device.clone();
    let align_u32 = device.limits().uniform_offset_alignment.max(16);
    let align = align_u32 as usize;
    let blocks = device
        .create_buffer(align * 3, BufferUsage::PerFrame)
        .expect("block buffer");
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform_dynamic(0, Stages::FRAGMENT)])
        .expect("layout");
    let group = device
        .create_bind_group(&layout, &[BindEntry::uniform(0, &blocks, 0, 16)])
        .expect("group");
    let pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&layout])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("block pipeline");
    let mut block_bytes = vec![0u8; align * 3];
    for (index, color) in [
        [1.0f32, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
    ]
    .iter()
    .enumerate()
    {
        block_bytes[index * align..index * align + 16].copy_from_slice(bytes::of_f32(color));
    }
    // One template, re-bound per object: binding a set again replaces it.
    let template = Draw::new(&pipeline)
        .bind_dynamic(0, &group, &[0])
        .vertices(0, 3);
    let mut list = DrawList::new();
    for column in 0..3u32 {
        list.push(
            template
                .clone()
                .bind_dynamic(0, &group, &[column * align_u32])
                .scissor(ScissorRect::new(column * 4, 0, 4, 16)),
        );
    }
    let frame = |target: &mut OffscreenTarget| {
        target
            .render_frame(&Frame {
                writes: &[BufferWrite::new(&blocks, 0, &block_bytes)],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list),
                ],
            })
            .expect("block frame");
    };
    let mut target = kit.target;
    frame(&mut target);
    // The target moves; the buffer still knows it.
    let mut boxed = Box::new(target);
    frame(&mut boxed);
    let pixels = read(&boxed);
    assert_eq!(pixel(&pixels, 16, 1, 8), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 16, 5, 8), [0, 255, 0, 255]);
    assert_eq!(pixel(&pixels, 16, 9, 8), [0, 0, 255, 255]);

    // A draw built before its stream grew names a buffer nothing writes.
    let mut stream = device.create_stream(8).expect("stream");
    let stream_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                .vertex_layouts(&[VertexLayout {
                    stride: 12,
                    step: StepMode::Vertex,
                    attributes: &[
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
                    ],
                }])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("stream pipeline");
    let stale = Draw::new(&stream_pipeline)
        .vertex_stream(0, stream.buffer(), 0)
        .vertices(0, 0);
    stream.push(&[0u8; 36]);
    assert!(stream.prepare(&device).expect("prepare"), "the stream grew");
    let mut stale_list = DrawList::new();
    stale_list.push(stale);
    let reason = refusal(boxed.render_frame(&Frame {
        writes: &[stream.write()],
        passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&stale_list)],
    }));
    assert!(reason.contains("replaced when its stream"), "{reason}");
    assert_clean(&device);
}

/// A per-frame buffer passes to the target that replaces its owner (a
/// resized view, a restored window), through every way a frame names it —
/// a write, a bind group and a vertex stream; two live targets still may
/// not share it.
///
/// Probed by putting back the never-released owner token: the frame on
/// the replacement is refused "belongs to one live target".
#[test]
fn a_per_frame_buffer_passes_to_the_target_that_replaces_its_owner() {
    let Some(kit) = kit() else { return };
    let device = kit.device.clone();
    let blocks = device
        .create_buffer(64, BufferUsage::PerFrame)
        .expect("block buffer");
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::FRAGMENT)])
        .expect("layout");
    let group = device
        .create_bind_group(&layout, &[BindEntry::uniform(0, &blocks, 0, 16)])
        .expect("group");
    let block_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&layout])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("block pipeline");
    let stream_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                .vertex_layouts(&[VertexLayout {
                    stride: 12,
                    step: StepMode::Vertex,
                    attributes: &[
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
                    ],
                }])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("stream pipeline");
    let vertices = device
        .create_buffer(36, BufferUsage::PerFrame)
        .expect("vertex buffer");
    // A triangle over the right half's top-right corner, in blue.
    let mut vertex_bytes = Vec::new();
    for (x, y) in [(0.5f32, -1.0f32), (1.0, -1.0), (1.0, -0.5)] {
        vertex_bytes.extend_from_slice(bytes::of_f32(&[x, y]));
        vertex_bytes.extend_from_slice(&[0, 0, 255, 255]);
    }
    let mut list = DrawList::new();
    list.push(Draw::new(&block_pipeline).bind(0, &group).vertices(0, 3));
    list.push(
        Draw::new(&stream_pipeline)
            .vertex_stream(0, &vertices, 0)
            .vertices(0, 3),
    );
    let green = bytes::of_f32(&[0.0f32, 1.0, 0.0, 1.0]).to_vec();
    let frame = |target: &mut OffscreenTarget| {
        target.render_frame(&Frame {
            writes: &[
                BufferWrite::new(&blocks, 0, &green),
                BufferWrite::new(&vertices, 0, &vertex_bytes),
            ],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list)],
        })
    };

    let mut target = kit.target;
    frame(&mut target).expect("frame on the first target");
    // Replaced in place: the first target is dropped by the assignment.
    target = device
        .create_offscreen_target_with(extent(16, 16), UNORM)
        .expect("replacement target");
    frame(&mut target).expect("frame on the replacement");
    let pixels = read(&target);
    assert_eq!(pixel(&pixels, 16, 2, 12), [0, 255, 0, 255], "block draw");
    assert_eq!(pixel(&pixels, 16, 15, 0), [0, 0, 255, 255], "stream draw");

    // Two live targets over one buffer would race its slot regions.
    let mut second = device
        .create_offscreen_target_with(extent(16, 16), UNORM)
        .expect("second target");
    let reason = refusal(frame(&mut second));
    assert!(reason.contains("belongs to one live target"), "{reason}");
    drop(target);
    // Its owner gone, the buffer passes to the target that was refused.
    frame(&mut second).expect("frame once the owner is gone");
    let pixels = read(&second);
    assert_eq!(pixel(&pixels, 16, 2, 12), [0, 255, 0, 255]);
    assert_clean(&device);
}

/// The unsupported answer a description is refused with; panics (in a
/// test body's stead) when it was accepted or refused differently.
#[track_caller]
fn unsupported<T: std::fmt::Debug>(result: Result<T, renew_rhi::PipelineError>) -> &'static str {
    match result {
        Err(renew_rhi::PipelineError::Unsupported { what }) => what,
        other => {
            assert!(other.is_err(), "the description was accepted: {other:?}");
            ""
        }
    }
}

/// The unsupported answer an image operation is refused with.
#[track_caller]
fn image_refusal<T: std::fmt::Debug>(result: Result<T, TargetError>) -> &'static str {
    match result {
        Err(TargetError::Unsupported { what }) => what,
        other => {
            assert!(other.is_err(), "the operation was accepted: {other:?}");
            ""
        }
    }
}

/// The `create_mesh` rule a device-local mesh was refused under.
#[track_caller]
fn mesh_refusal(result: Result<renew_rhi::Mesh, TargetError>) -> &'static str {
    match result {
        Err(TargetError::Creation { call, code: 0 }) => call,
        other => {
            assert!(other.is_err(), "the mesh was accepted");
            ""
        }
    }
}

/// Targets, pipelines, groups and draws a frame refuses by name, each
/// from a rule the table above does not reach: objects of another
/// device, attachments that disagree, and draws that do not fit their
/// pipeline. The good frame at the end proves none of them left a mark.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of malformed frames, each with the rule it breaks"
)]
fn every_other_frame_rule_is_refused_by_name() {
    let Some(mut kit) = kit() else { return };
    let device = kit.device.clone();
    let Some(other) = super_device() else { return };
    let image = device
        .create_image(&ImageDesc::render_target(UNORM, extent(16, 16)))
        .expect("render target");
    let second_depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(16, 16),
        ))
        .expect("depth");
    let depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(16, 16),
        ))
        .expect("depth");
    let foreign_image = other
        .create_image(&ImageDesc::render_target(UNORM, extent(16, 16)))
        .expect("foreign render target");
    let push = solid_push(WHOLE, [0.0, 1.0, 0.0, 1.0], 0.0);
    let empty = DrawList::new();

    // Attachments.
    let mut read_only_clear = DepthTarget::clear(&depth, 0.0);
    read_only_clear.read_only = true;
    let cases: [(&str, Vec<ColorTarget>, Option<DepthTarget>); 6] = [
        (
            "come from different devices",
            vec![ColorTarget::clear(Target::image(&foreign_image), BLACK)],
            None,
        ),
        (
            "attaches one image subresource twice",
            vec![
                ColorTarget::clear(Target::image(&image), BLACK),
                ColorTarget::clear(Target::image(&image), BLACK),
            ],
            None,
        ),
        (
            "a colour target needs a colour format",
            vec![ColorTarget::clear(Target::image(&depth), BLACK)],
            None,
        ),
        (
            "only a multisampled target is resolved",
            vec![ColorTarget::clear(Target::Surface, BLACK).resolve_to(Target::image(&image))],
            None,
        ),
        (
            "a depth target needs a depth format",
            vec![ColorTarget::clear(Target::Surface, BLACK)],
            Some(DepthTarget::clear(&image, 0.0)),
        ),
        (
            "a read-only depth target loads",
            vec![ColorTarget::clear(Target::Surface, BLACK)],
            Some(read_only_clear),
        ),
    ];
    for (needle, color, depth) in cases {
        let mut pass = FramePass::new(&color).draws(&empty);
        if let Some(depth) = depth {
            pass = pass.depth(depth);
        }
        let reason = refusal(kit.target.render_frame(&Frame {
            writes: &[],
            passes: &[pass],
        }));
        assert!(reason.contains(needle), "wanted {needle:?}, got {reason:?}");
    }
    let reason = refusal(
        kit.target.render_frame(&Frame {
            writes: &[],
            passes: &[
                FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)])
                    .depth(DepthTarget::clear(&depth, 0.0).resolve_to(&second_depth)),
            ],
        }),
    );
    assert!(
        reason.contains("only a multisampled target is resolved"),
        "{reason}"
    );

    // Draws that do not fit their pipeline, or come from elsewhere.
    let stream_layout = |step: StepMode| VertexLayout {
        stride: 12,
        step,
        attributes: &[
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
        ],
    };
    let stream_pipeline = |device: &Device, step: StepMode| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                    .vertex_layouts(&[stream_layout(step)])
                    .color_targets(&[ColorTargetState::opaque(UNORM)]),
            )
            .expect("stream pipeline")
    };
    let streamed = stream_pipeline(&device, StepMode::Vertex);
    let instanced = stream_pipeline(&device, StepMode::Instance);
    let foreign_solid = other
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("foreign pipeline");
    let depth_solid = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&[ColorTargetState::opaque(UNORM)])
                .depth(DepthStencilState::new(Format::Depth32Float)),
        )
        .expect("depth pipeline");
    let stream = device.create_stream(48).expect("stream");
    let foreign_stream = other.create_stream(48).expect("foreign stream");
    let wide_mesh = device
        .create_mesh(&MeshDesc::new(&[0u8; 48], 16, &[0, 1, 2]))
        .expect("mesh of another stride");
    let foreign_mesh = other
        .create_mesh(&MeshDesc::new(&[0u8; 36], 12, &[0, 1, 2]))
        .expect("foreign mesh");
    let static_vertices = device
        .create_static_buffer(&[0u8; 36])
        .expect("static buffer");
    // A group whose layout is not the one the sampling pipeline declares.
    let vertex_sampled = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::VERTEX)])
        .expect("vertex-stage layout");
    let texture = device
        .create_image(&ImageDesc::texture(UNORM, extent(1, 1)))
        .expect("texture");
    texture
        .write(ImageRegion::level(&texture, 0, 0), &[255, 255, 255, 255])
        .expect("texel");
    let mismatched_group = device
        .create_bind_group(
            &vertex_sampled,
            &[BindEntry::image(0, &texture, &kit.nearest)],
        )
        .expect("mismatched group");
    let group = device
        .create_bind_group(&kit.sampled, &[BindEntry::image(0, &texture, &kit.nearest)])
        .expect("group");
    // The same layout shape on the other device: it matches by entries,
    // so the group itself is what is refused.
    let foreign_layout = other
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("foreign layout");
    let foreign_texture = other
        .create_image(&ImageDesc::texture(UNORM, extent(1, 1)))
        .expect("foreign texture");
    let foreign_nearest = other
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("foreign sampler");
    let foreign_group = other
        .create_bind_group(
            &foreign_layout,
            &[BindEntry::image(0, &foreign_texture, &foreign_nearest)],
        )
        .expect("foreign group");
    // Per-draw uniform blocks, for the offset rules.
    let align = device.limits().uniform_offset_alignment.max(16);
    let blocks = device
        .create_buffer(align as usize * 2, BufferUsage::PerFrame)
        .expect("block buffer");
    let block_layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform_dynamic(0, Stages::FRAGMENT)])
        .expect("block layout");
    let block_group = device
        .create_bind_group(&block_layout, &[BindEntry::uniform(0, &blocks, 0, 16)])
        .expect("block group");
    let block_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&block_layout])
                .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .expect("block pipeline");
    let sample_push = sample_push();
    let draws: [(&str, Draw, &[u8]); 13] = [
        (
            "a pipeline and its target come from different devices",
            Draw::new(&foreign_solid).vertices(0, 6),
            &push,
        ),
        (
            "depth format must equal its pass's",
            Draw::new(&depth_solid).vertices(0, 6),
            &push,
        ),
        (
            "does not match the layout its pipeline declares",
            Draw::new(&kit.sample)
                .bind(0, &mismatched_group)
                .vertices(0, 3),
            &sample_push,
        ),
        (
            "one per-draw offset per dynamic entry",
            Draw::new(&kit.sample)
                .bind_dynamic(0, &group, &[0])
                .vertices(0, 3),
            &sample_push,
        ),
        (
            "a per-draw offset must be a multiple",
            Draw::new(&block_pipeline)
                .bind_dynamic(0, &block_group, &[4])
                .vertices(0, 3),
            &[],
        ),
        (
            "MAX_DYNAMIC_OFFSETS per-draw offsets",
            Draw::new(&block_pipeline)
                .bind_dynamic(0, &block_group, &[0; 5])
                .vertices(0, 3),
            &[],
        ),
        (
            "vertex slots 0..MAX_VERTEX_STREAMS",
            Draw::new(&streamed)
                .vertex_buffer(7, &static_vertices, 0)
                .vertices(0, 3),
            &[],
        ),
        (
            "vertex stride is not the stride vertex slot 0 declares",
            Draw::new(&streamed).mesh(&wide_mesh).indices(0, 3),
            &[],
        ),
        (
            "an instance range reaches past the end of its vertex slot",
            Draw::new(&instanced)
                .vertex_stream(0, stream.buffer(), 0)
                .vertices(0, 3)
                .instances(0, 100),
            &[],
        ),
        (
            "a mesh and its target come from different devices",
            Draw::new(&streamed).mesh(&foreign_mesh).indices(0, 3),
            &[],
        ),
        ("names its vertex range", Draw::new(&kit.solid), &push),
        (
            "a buffer and its target come from different devices",
            Draw::new(&streamed)
                .vertex_stream(0, foreign_stream.buffer(), 0)
                .vertices(0, 3),
            &[],
        ),
        (
            "a bind group and its target come from different devices",
            Draw::new(&kit.sample)
                .bind(0, &foreign_group)
                .vertices(0, 3),
            &sample_push,
        ),
    ];
    for (needle, draw, push) in draws {
        let mut list = DrawList::new();
        list.push_with(draw, push);
        assert!(!list.is_empty());
        let reason = refusal(surface_frame(&mut kit.target, &list));
        assert!(reason.contains(needle), "wanted {needle:?}, got {reason:?}");
    }

    // Multisampled shapes, where the adapter has them.
    if device.limits().msaa4 {
        let msaa = device
            .create_image(&ImageDesc::render_target(UNORM, extent(16, 16)).samples(4))
            .expect("multisampled target");
        let float_image = device
            .create_image(&ImageDesc::render_target(
                Format::Rgba16Float,
                extent(16, 16),
            ))
            .expect("float target");
        let cases: [(&str, Vec<ColorTarget>); 2] = [
            (
                "a resolve target is single-sampled",
                vec![
                    ColorTarget::clear(Target::image(&msaa), BLACK)
                        .resolve_to(Target::image(&float_image)),
                ],
            ),
            (
                "every target of a pass has the same sample count",
                vec![
                    ColorTarget::clear(Target::image(&msaa), BLACK),
                    ColorTarget::clear(Target::image(&image), BLACK),
                ],
            ),
        ];
        for (needle, color) in cases {
            let reason = refusal(kit.target.render_frame(&Frame {
                writes: &[],
                passes: &[FramePass::new(&color)],
            }));
            assert!(reason.contains(needle), "wanted {needle:?}, got {reason:?}");
        }
        let multisampled = device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                    .push_constants(48)
                    .color_targets(&[ColorTargetState::opaque(UNORM)])
                    .samples(4),
            )
            .expect("multisampled pipeline");
        let mut list = DrawList::new();
        list.push_with(Draw::new(&multisampled).vertices(0, 6), &push);
        let reason = refusal(surface_frame(&mut kit.target, &list));
        assert!(reason.contains("sample count must equal"), "{reason}");
        // Sampling it directly is refused at the group.
        let what = unsupported(
            device.create_bind_group(&kit.sampled, &[BindEntry::image(0, &msaa, &kit.nearest)]),
        );
        assert!(
            what.contains("multisampled image cannot be sampled"),
            "{what}"
        );
    }

    // Nothing above left a mark: a good frame draws exactly.
    let mut list = DrawList::new();
    list.push_with(Draw::new(&kit.solid).vertices(0, 6), &push);
    surface_frame(&mut kit.target, &list).expect("the frame after the refusals");
    assert_eq!(pixel(&read(&kit.target), 16, 8, 8), [0, 255, 0, 255]);
    assert_clean(&device);
    assert_clean(&other);
}

/// Bind groups, images and device-local meshes refuse what they cannot
/// honour by name, before anything reaches the driver.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of malformed descriptions, each with the rule it breaks"
)]
fn malformed_groups_images_and_meshes_are_refused_by_name() {
    let Some(kit) = kit() else { return };
    let device = &kit.device;
    let Some(other) = super_device() else { return };
    let texture = device
        .create_image(&ImageDesc::texture(UNORM, extent(4, 4)))
        .expect("texture");
    let buffer = device
        .create_buffer(256, BufferUsage::PerFrame)
        .expect("buffer");
    let foreign_buffer = other
        .create_buffer(256, BufferUsage::PerFrame)
        .expect("foreign buffer");
    let foreign_image = other
        .create_image(&ImageDesc::texture(UNORM, extent(4, 4)))
        .expect("foreign image");
    let foreign_texture = other
        .create_texture(&renew_rhi::TextureDesc::new(extent(1, 1), &[0, 0, 0, 255]))
        .expect("foreign texture");
    let uniform_layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::FRAGMENT)])
        .expect("uniform layout");
    let storage_layout = device
        .create_bind_group_layout(&[LayoutEntry::storage(0, Stages::FRAGMENT)])
        .expect("storage layout");
    let pair_layout = device
        .create_bind_group_layout(&[
            LayoutEntry::sampled(1, Stages::FRAGMENT),
            LayoutEntry::sampled(0, Stages::FRAGMENT),
        ])
        .expect("pair layout");
    // The layout keeps its entries in binding order, whatever order they
    // were declared in.
    let bindings: Vec<u32> = pair_layout.entries().iter().map(|e| e.binding).collect();
    assert_eq!(bindings, [0, 1]);
    assert!(format!("{pair_layout:?}").contains("entries"));

    let limits = device.limits();
    let oversized = device
        .create_buffer(
            limits.max_uniform_block_bytes as usize + 16,
            BufferUsage::PerFrame,
        )
        .expect("oversized buffer");
    let storage_align = limits.storage_offset_alignment as usize;
    assert!(
        storage_align > 4,
        "every adapter aligns storage past a word"
    );
    let groups: [(&str, &renew_rhi::BindGroupLayout, Vec<BindEntry>); 11] = [
        ("exactly one entry per layout entry", &kit.sampled, vec![]),
        (
            "exactly one entry per declared binding number",
            &pair_layout,
            vec![
                BindEntry::image(0, &texture, &kit.nearest),
                BindEntry::image(0, &texture, &kit.nearest),
            ],
        ),
        (
            "comes from a different device",
            &kit.sampled,
            vec![BindEntry::image(0, &foreign_image, &kit.nearest)],
        ),
        (
            "comes from a different device",
            &kit.sampled,
            vec![BindEntry::texture(0, &foreign_texture, &kit.nearest)],
        ),
        (
            "comes from a different device",
            &uniform_layout,
            vec![BindEntry::uniform(0, &foreign_buffer, 0, 16)],
        ),
        (
            "comes from a different device",
            &storage_layout,
            vec![BindEntry::storage(0, &foreign_buffer, 0, 16)],
        ),
        (
            "names mip levels or layers the image does not have",
            &kit.sampled,
            vec![BindEntry::image_slice(
                0,
                &texture,
                ImageSlice::layer(3),
                &kit.nearest,
            )],
        ),
        (
            "larger than Limits::max_uniform_block_bytes",
            &uniform_layout,
            vec![BindEntry::uniform(
                0,
                &oversized,
                0,
                limits.max_uniform_block_bytes as usize + 16,
            )],
        ),
        (
            "a storage entry reaches past its buffer's per-frame capacity",
            &storage_layout,
            vec![BindEntry::storage(0, &buffer, 0, 512)],
        ),
        (
            "storage entry's offset is not a multiple",
            &storage_layout,
            vec![BindEntry::storage(0, &buffer, 4, 16)],
        ),
        (
            "of a different kind than its layout declares",
            &uniform_layout,
            vec![BindEntry::image(0, &texture, &kit.nearest)],
        ),
    ];
    for (needle, layout, entries) in groups {
        let what = unsupported(device.create_bind_group(layout, &entries));
        assert!(what.contains(needle), "wanted {needle:?}, got {what:?}");
    }
    // A slice that names no mip levels at all.
    let what = unsupported(device.create_bind_group(
        &kit.sampled,
        &[BindEntry::image_slice(
            0,
            &texture,
            ImageSlice::layer(0).mips(0, 0),
            &kit.nearest,
        )],
    ));
    assert!(what.contains("names mip levels or layers"), "{what}");

    // Pipelines whose description cannot be honoured.
    let color = [ColorTargetState::opaque(UNORM)];
    let nine = [ColorTargetState::opaque(UNORM); 9];
    let attr = |location: u32| VertexAttr {
        location,
        format: VertexFormat::Float32x2,
        offset: 0,
    };
    let far_attr = [attr(9999)];
    let twin_attrs = [
        attr(0),
        VertexAttr {
            location: 0,
            format: VertexFormat::Float32,
            offset: 8,
        },
    ];
    let five_slots = [slot(8, &[]); 5];
    let zero_stride = [slot(0, &[])];
    let far_slot = [slot(8, &far_attr)];
    let twin_slot = [slot(12, &twin_attrs)];
    let depth_color = [ColorTargetState::opaque(Format::Depth32Float)];
    let groups5 = [&kit.sampled; 5];
    let dynamic_entries: Vec<LayoutEntry> = (0..5)
        .map(|binding| LayoutEntry::uniform_dynamic(binding, Stages::FRAGMENT))
        .collect();
    let five_dynamic = device
        .create_bind_group_layout(&dynamic_entries)
        .expect("five dynamic entries");
    let five_dynamic_groups = [&five_dynamic];
    let stenciled = DepthStencilState::new(Format::Depth32Float).stencil(StencilState {
        front: StencilFace {
            compare: Compare::Always,
            fail: StencilOp::Keep,
            depth_fail: StencilOp::Keep,
            pass: StencilOp::Replace,
        },
        back: StencilFace {
            compare: Compare::Always,
            fail: StencilOp::Keep,
            depth_fail: StencilOp::Keep,
            pass: StencilOp::Replace,
        },
        read_mask: 0xFF,
        write_mask: 0xFF,
    });
    let base = || GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS).push_constants(48);
    let pipelines: [(&str, GraphicsPipelineDesc); 12] = [
        (
            "at most MAX_VERTEX_STREAMS vertex slots",
            base().color_targets(&color).vertex_layouts(&five_slots),
        ),
        (
            "at most MAX_BIND_GROUPS bind groups",
            base().color_targets(&color).bind_groups(&groups5),
        ),
        (
            "more colour targets than Limits::max_color_targets",
            base().color_targets(&nine),
        ),
        (
            "without a fragment stage has no colour targets",
            GraphicsPipelineDesc::depth_only(SOLID_VS)
                .push_constants(48)
                .color_targets(&color),
        ),
        ("needs a colour target or depth state", base()),
        (
            "needs an uncompressed colour format",
            base().color_targets(&depth_color),
        ),
        (
            "depth state needs a depth format",
            base()
                .color_targets(&color)
                .depth(DepthStencilState::new(UNORM)),
        ),
        (
            "stencil state needs a format with a stencil channel",
            base().color_targets(&color).depth(stenciled),
        ),
        (
            "stride is zero",
            base().color_targets(&color).vertex_layouts(&zero_stride),
        ),
        (
            "location is past the adapter's limit",
            base().color_targets(&color).vertex_layouts(&far_slot),
        ),
        (
            "two vertex attributes share a location",
            base().color_targets(&color).vertex_layouts(&twin_slot),
        ),
        (
            "at most MAX_DYNAMIC_OFFSETS dynamic uniform entries",
            GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .color_targets(&color)
                .bind_groups(&five_dynamic_groups),
        ),
    ];
    for (needle, desc) in pipelines {
        let what = unsupported(device.create_graphics_pipeline(&desc));
        assert!(what.contains(needle), "wanted {needle:?}, got {what:?}");
    }

    // Block-compressed images are sampled, never rendered to.
    let compressed_target = device.create_image(&ImageDesc::render_target(
        Format::Bc1RgbaUnorm,
        extent(4, 4),
    ));
    assert!(
        matches!(
            compressed_target,
            Err(TargetError::FormatUnsupported {
                format: "Bc1RgbaUnorm"
            })
        ),
        "a compressed render target: {compressed_target:?}"
    );

    // A static buffer is storage a group can name.
    let constant = device
        .create_static_buffer(&[7u8; 32])
        .expect("static buffer");
    assert_eq!((constant.len(), constant.is_empty()), (32, false));
    assert!(format!("{constant:?}").contains("32"));
    let storage_group = device
        .create_bind_group(
            &storage_layout,
            &[BindEntry::storage_static(0, &constant, 0, 32)],
        )
        .expect("static storage group");
    assert!(format!("{storage_group:?}").contains("entries"));
    // An empty update is accepted and changes nothing; one past the end
    // is refused.
    constant.update(32, &[]).expect("an empty update");
    assert!(constant.update(16, &[0; 32]).is_err());

    // Images that cannot be made, written, mipped or read back that way.
    let depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(4, 4),
        ))
        .expect("depth");
    let unwritten = device
        .create_image(&ImageDesc::texture(UNORM, extent(4, 4)).full_mips())
        .expect("mipped texture");
    let cases: [(&str, Result<(), TargetError>); 8] = [
        (
            "3D images are not render targets",
            device
                .create_image(&ImageDesc::render_target(UNORM, extent(4, 4)).volume(4))
                .map(drop),
        ),
        (
            "a multisampled image is a 2D render target with one mip level",
            device
                .create_image(
                    &ImageDesc::render_target(UNORM, extent(4, 4))
                        .mips(2)
                        .samples(4),
                )
                .map(drop),
        ),
        (
            "filled by rendering, not by upload",
            depth.write(ImageRegion::level(&depth, 0, 0), &[0; 64]),
        ),
        (
            "tightly packed",
            texture.write(ImageRegion::level(&texture, 0, 0), &[0; 63]),
        ),
        (
            "more mip levels than the image has",
            texture.write_levels(0, &[&[0; 64], &[0; 16]]),
        ),
        (
            "mips are generated for uncompressed, single-sampled colour images",
            depth.generate_mips(),
        ),
        (
            "mips are generated from a level 0 that has been written",
            unwritten.generate_mips(),
        ),
        (
            "is a 2D render target",
            device
                .create_image(&ImageDesc::texture(UNORM, extent(4, 4)).samples(4))
                .map(drop),
        ),
    ];
    for (needle, result) in cases {
        let what = image_refusal(result);
        assert!(what.contains(needle), "wanted {needle:?}, got {what:?}");
    }
    // One level has nothing to generate, and an empty batch writes
    // nothing: both succeed without touching the image.
    texture
        .write(ImageRegion::level(&texture, 0, 0), &[9; 64])
        .expect("level 0");
    texture
        .generate_mips()
        .expect("a single level is already whole");
    texture.write_many(&[]).expect("an empty batch");
    let mut texels = Vec::new();
    texture.read_back(0, 0, &mut texels).expect("readback");
    assert_eq!(texels, [9; 64]);
    if limits.bc_textures {
        let block = device
            .create_image(&ImageDesc::texture(Format::Bc1RgbaUnorm, extent(8, 8)))
            .expect("bc1");
        let what = image_refusal(block.write(ImageRegion::rect(0, 0, 0, 0, 2, 2), &[0; 8]));
        assert!(what.contains("whole 4x4 blocks"), "{what}");
        block
            .write(ImageRegion::level(&block, 0, 0), &[0; 32])
            .expect("bc1 upload");
        let what = image_refusal(block.read_back(0, 0, &mut texels));
        assert!(what.contains("cannot be read back"), "{what}");
    }

    // Device-local meshes check their description like the host-visible
    // path does.
    let mut both = MeshDesc::new(&[0u8; 12], 12, &[0]);
    both.indices16 = &[0];
    let meshes = [
        (
            "not a whole, non-zero number of records",
            MeshDesc::new(&[0u8; 13], 12, &[0]).device_local(),
        ),
        ("both 16-bit and 32-bit indices", both),
        (
            "no indices",
            MeshDesc::new(&[0u8; 12], 12, &[]).device_local(),
        ),
    ];
    for (needle, desc) in meshes {
        let call = mesh_refusal(device.create_mesh(&desc));
        assert!(call.contains(needle), "wanted {needle:?}, got {call:?}");
    }
    assert_clean(device);
    assert_clean(&other);
}

/// One vertex slot over `attributes`, stepped per vertex.
fn slot(stride: u32, attributes: &[VertexAttr]) -> VertexLayout<'_> {
    VertexLayout {
        stride,
        step: StepMode::Vertex,
        attributes,
    }
}

/// A second device, for the rules about objects that belong to another.
#[allow(
    clippy::expect_used,
    reason = "a test fixture: failing to build it is the test failing"
)]
fn super_device() -> Option<Device> {
    device().expect("second device")
}
