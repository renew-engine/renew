//! The general frame path, rendered offscreen and read back: formats and
//! many targets, texture data and samplers, bind groups, pipeline state,
//! draws and streams, multiple and multisampled targets, read-only
//! depth, and device-local meshes — each under `Validation::Required`
//! with zero validation errors asserted at the end.

use renew_rhi::{
    BindEntry, BlendState, BufferUsage, BufferWrite, Color, ColorTarget, ColorTargetState,
    ColorWrites, Compare, DepthStencilState, DepthTarget, Device, DeviceDesc, DeviceError, Draw,
    DrawList, Extent, Facing, Filter, Format, Frame, FramePass, GraphicsPipeline,
    GraphicsPipelineDesc, Image, ImageDesc, ImageRegion, ImageSlice, IndexFormat, LayoutEntry,
    MeshDesc, OffscreenTarget, SamplerInfo, ScissorRect, Stages, StencilFace, StencilOp,
    StencilState, StepMode, StoreOp, Target, Topology, Validation, VertexAttr, VertexFormat,
    VertexLayout, Viewport, Wrap, bytes,
};

static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/gen_fullscreen.vert.spv");
static SAMPLE_FS: &[u8] = include_bytes!("../shaders/gen_sample.frag.spv");
static SOLID_VS: &[u8] = include_bytes!("../shaders/gen_solid.vert.spv");
static SOLID_FS: &[u8] = include_bytes!("../shaders/gen_solid.frag.spv");
static MRT_FS: &[u8] = include_bytes!("../shaders/gen_mrt.frag.spv");
static MRT4_FS: &[u8] = include_bytes!("../shaders/gen_mrt4.frag.spv");
static SCENE_VS: &[u8] = include_bytes!("../shaders/gen_scene.vert.spv");
static SCENE_FS: &[u8] = include_bytes!("../shaders/gen_scene.frag.spv");
static STREAM_VS: &[u8] = include_bytes!("../shaders/gen_stream.vert.spv");
static COLOR_FS: &[u8] = include_bytes!("../shaders/gen_color.frag.spv");
static BLOCK_FS: &[u8] = include_bytes!("../shaders/gen_block.frag.spv");
static KINDS_FS: &[u8] = include_bytes!("../shaders/gen_kinds.frag.spv");
static SHADOW_FS: &[u8] = include_bytes!("../shaders/gen_shadow.frag.spv");

/// A validated device, or `None` (a logged skip) where no Vulkan runtime
/// or validation layer exists — a failure under `RENEW_GOLDEN=1`.
fn device() -> Result<Option<Device>, DeviceError> {
    let strict = std::env::var_os("RENEW_GOLDEN").is_some_and(|v| v == "1");
    match Device::new(&DeviceDesc {
        app_name: "renew-rhi-general-tests",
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

fn extent(width: u32, height: u32) -> Extent {
    Extent { width, height }
}

/// The RGBA8 pixel at (x, y) of a tightly packed readback.
fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

/// Whether two pixels agree within rounding.
fn near(got: [u8; 4], want: [u8; 4]) -> bool {
    got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 2)
}

#[track_caller]
fn assert_pixel(pixels: &[u8], width: u32, x: u32, y: u32, want: [u8; 4]) {
    let got = pixel(pixels, width, x, y);
    assert!(
        near(got, want),
        "pixel ({x}, {y}) is {got:?}, expected {want:?}"
    );
}

fn read(target: &OffscreenTarget) -> Vec<u8> {
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
}

/// The 48 push bytes of the solid-rectangle shaders.
fn solid_push(rect: [f32; 4], color: [f32; 4], depth: f32) -> Vec<u8> {
    let mut values = Vec::with_capacity(12);
    values.extend_from_slice(&rect);
    values.extend_from_slice(&color);
    values.extend_from_slice(&[depth, 0.0, 0.0, 0.0]);
    bytes::of_f32(&values).to_vec()
}

/// The 32 push bytes of the sampling shaders: a tint and four parameters.
fn sample_push(tint: [f32; 4], params: [f32; 4]) -> Vec<u8> {
    let mut values = tint.to_vec();
    values.extend_from_slice(&params);
    bytes::of_f32(&values).to_vec()
}

const WHOLE: [f32; 4] = [-1.0, -1.0, 2.0, 2.0];
const LEFT_HALF: [f32; 4] = [-1.0, -1.0, 1.0, 2.0];
const RIGHT_HALF: [f32; 4] = [0.0, -1.0, 1.0, 2.0];

/// A solid-rectangle pipeline over one colour target.
#[allow(
    clippy::expect_used,
    reason = "a test fixture: failing to build it is the test failing"
)]
fn solid_pipeline(device: &Device, target: ColorTargetState) -> GraphicsPipeline {
    device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&[target]),
        )
        .expect("solid pipeline")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn float_targets_many_images_and_retargeting() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(64, 16), Format::Rgba8Unorm)
        .expect("unorm offscreen target");
    assert_eq!(target.surface_format(), Format::Rgba8Unorm);
    // For the record: which optional branches of this suite the adapter
    // lets run.
    eprintln!("adapter {:?}: {:?}", device.adapter(), device.limits());

    // HDR: values above one survive a float target and come back down in
    // a second pass.
    let hdr = device
        .create_image(&ImageDesc::render_target(
            Format::Rgba16Float,
            extent(32, 8),
        ))
        .expect("half-size float target");
    let solid_hdr = solid_pipeline(&device, ColorTargetState::opaque(Format::Rgba16Float));
    let sampled = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("layout");
    let sample_to = |format: Format| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                    .bind_groups(&[&sampled])
                    .push_constants(32)
                    .color_targets(&[ColorTargetState::opaque(format)]),
            )
            .expect("sampling pipeline")
    };
    let sample_surface = sample_to(Format::Rgba8Unorm);
    let nearest = device
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("sampler");
    let hdr_group = device
        .create_bind_group(&sampled, &[BindEntry::image(0, &hdr, &nearest)])
        .expect("group");

    let mut fill = DrawList::new();
    fill.push_with(
        Draw::new(&solid_hdr).vertices(0, 6),
        &solid_push(WHOLE, [4.0, 2.0, 0.5, 1.0], 0.0),
    );
    let mut tonemap = DrawList::new();
    tonemap.push_with(
        Draw::new(&sample_surface)
            .bind(0, &hdr_group)
            .vertices(0, 3),
        &sample_push([0.25; 4], [0.0; 4]),
    );
    let passes = [
        FramePass::new(&[ColorTarget::clear(Target::image(&hdr), BLACK)]).draws(&fill),
        FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&tonemap),
    ];
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &passes,
        })
        .expect("hdr frame");
    assert_pixel(&read(&target), 64, 40, 8, [255, 128, 32, 64]);
    let mut texels = Vec::new();
    hdr.read_back(0, 0, &mut texels).expect("float readback");
    assert_eq!(texels.len(), 32 * 8 * 8);
    // Half floats: 4.0, 2.0, 0.5, 1.0.
    assert_eq!(
        &texels[..8],
        &[0x00, 0x44, 0x00, 0x40, 0x00, 0x38, 0x00, 0x3C]
    );

    // Forty distinct render images in one frame, across every colour
    // format, each shown in its own scissored column of the surface.
    let formats = [
        Format::Rgba8Unorm,
        Format::R8Unorm,
        Format::Rg8Unorm,
        Format::R16Float,
        Format::Rg16Float,
        Format::R32Float,
        Format::Rgba32Float,
        Format::Rgba16Float,
        Format::Rg11b10Float,
        Format::Rgb10a2Unorm,
    ];
    let images: Vec<Image> = (0..40u32)
        .map(|index| {
            device
                .create_image(&ImageDesc::render_target(
                    formats[index as usize % formats.len()],
                    extent(4 + index, 4),
                ))
                .expect("render image")
        })
        .collect();
    let groups: Vec<_> = images
        .iter()
        .map(|image| {
            device
                .create_bind_group(&sampled, &[BindEntry::image(0, image, &nearest)])
                .expect("group")
        })
        .collect();
    let mut columns = DrawList::new();
    let mut passes: Vec<FramePass<'_>> = images
        .iter()
        .zip(1u8..)
        .map(|(image, step)| {
            let red = f32::from(step) / 40.0;
            FramePass::new(&[ColorTarget::clear(
                Target::image(image),
                Color::new(red, 0.0, 0.0, 1.0),
            )])
        })
        .collect();
    for (column, group) in (0u32..).zip(&groups) {
        columns.push_with(
            Draw::new(&sample_surface)
                .bind(0, group)
                .vertices(0, 3)
                .scissor(ScissorRect::new(column, 0, 1, 16)),
            &sample_push([1.0; 4], [0.0; 4]),
        );
    }
    passes.push(FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&columns));
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &passes,
        })
        .expect("forty-image frame");
    let pixels = read(&target);
    for index in [0u8, 7, 19, 39] {
        let red = u8::try_from((u32::from(index) + 1) * 255 / 40).expect("a byte");
        let got = pixel(&pixels, 64, u32::from(index), 5);
        assert!(
            got[0].abs_diff(red) <= 3,
            "column {index} is {got:?}, expected red {red}"
        );
    }
    assert_pixel(&pixels, 64, 50, 5, [0, 0, 0, 255]);

    // Ping-second_image: an image is sampled, then rendered again, then sampled
    // again, within one frame.
    let first_image = &images[0];
    let second_image = &images[10];
    let sample_unorm = &sample_surface;
    let mut into_second = DrawList::new();
    into_second.push_with(
        Draw::new(sample_unorm).bind(0, &groups[0]).vertices(0, 3),
        &sample_push([0.5; 4], [0.0; 4]),
    );
    let mut back_into_first = DrawList::new();
    back_into_first.push_with(
        Draw::new(sample_unorm).bind(0, &groups[10]).vertices(0, 3),
        &sample_push([0.5; 4], [0.0; 4]),
    );
    let mut show = DrawList::new();
    show.push_with(
        Draw::new(sample_unorm).bind(0, &groups[0]).vertices(0, 3),
        &sample_push([1.0; 4], [0.0; 4]),
    );
    let passes = [
        FramePass::new(&[ColorTarget::clear(
            Target::image(first_image),
            Color::new(1.0, 1.0, 1.0, 1.0),
        )]),
        FramePass::new(&[ColorTarget::clear(Target::image(second_image), BLACK)])
            .draws(&into_second),
        FramePass::new(&[ColorTarget::clear(Target::image(first_image), BLACK)])
            .draws(&back_into_first),
        FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&show),
    ];
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &passes,
        })
        .expect("first_image-second_image frame");
    assert_pixel(&read(&target), 64, 3, 3, [64, 64, 64, 64]);

    // A float surface reads back as floats.
    let mut float_target = device
        .create_offscreen_target_with(extent(4, 4), Format::Rgba32Float)
        .expect("float offscreen target");
    let solid_float = solid_pipeline(&device, ColorTargetState::opaque(Format::Rgba32Float));
    let mut list = DrawList::new();
    list.push_with(
        Draw::new(&solid_float).vertices(0, 6),
        &solid_push(WHOLE, [1.5, -2.0, 1000.0, 1.0], 0.0),
    );
    float_target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list)],
        })
        .expect("float frame");
    let floats = read(&float_target);
    assert_eq!(floats.len(), 4 * 4 * 16);
    assert_eq!(&floats[..16], bytes::of_f32(&[1.5, -2.0, 1000.0, 1.0]));
    assert_clean(&device);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn texture_data_mips_kinds_and_samplers() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let solid = |rgba: [u8; 4], texels: usize| rgba.repeat(texels);

    // Upload, generated mips, a caller-supplied level, a partial update.
    let texture = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(8, 8)).full_mips())
        .expect("texture");
    assert_eq!(texture.mip_levels(), 4);
    texture
        .write(
            ImageRegion::level(&texture, 0, 0),
            &solid([255, 0, 0, 255], 64),
        )
        .expect("level 0");
    texture.generate_mips().expect("mips");
    let mut texels = Vec::new();
    texture.read_back(3, 0, &mut texels).expect("last mip");
    assert_eq!(texels, [255, 0, 0, 255]);
    texture
        .write(
            ImageRegion::level(&texture, 1, 0),
            &solid([0, 255, 0, 255], 16),
        )
        .expect("level 1");
    texture
        .write(
            ImageRegion::rect(0, 0, 2, 2, 4, 4),
            &solid([0, 0, 255, 255], 16),
        )
        .expect("partial update");
    texture
        .read_back(0, 0, &mut texels)
        .expect("level 0 readback");
    assert_eq!(pixel(&texels, 8, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&texels, 8, 3, 3), [0, 0, 255, 255]);
    assert_eq!(pixel(&texels, 8, 6, 5), [255, 0, 0, 255]);
    assert!(
        texture
            .write(ImageRegion::rect(0, 0, 6, 6, 4, 4), &solid([0; 4], 16))
            .is_err(),
        "a region past the edge is refused"
    );

    // Float and single-channel uploads round-trip.
    let float = device
        .create_image(&ImageDesc::texture(Format::Rgba16Float, extent(2, 1)))
        .expect("float texture");
    let halves: [u16; 8] = [0x3C00, 0x4000, 0x4400, 0x3800, 0, 0xBC00, 0x7BFF, 0x3C00];
    float
        .write_levels(0, &[bytes::of_u16(&halves)])
        .expect("float upload");
    float.read_back(0, 0, &mut texels).expect("float readback");
    assert_eq!(texels, bytes::of_u16(&halves));
    let lut = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(4, 4)).volume(4))
        .expect("volume");
    let cube = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(4, 4)).cube())
        .expect("cube");
    let array = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(4, 4)).array(2))
        .expect("array");
    // Volume slices darken with depth; cube faces and array layers each
    // carry their own colour.
    let slices: Vec<u8> = (0..4u8)
        .flat_map(|slice| solid([slice * 80, 0, 255, 255], 16))
        .collect();
    lut.write(ImageRegion::level(&lut, 0, 0), &slices)
        .expect("volume upload");
    // A volume reads back whole: every slice of the level, in order.
    lut.read_back(0, 0, &mut texels).expect("volume readback");
    assert_eq!(texels, slices);
    // All six faces in one submission.
    let faces: Vec<Vec<u8>> = (0..6u8)
        .map(|face| solid([face * 50, 255, 0, 255], 16))
        .collect();
    let face_regions: Vec<(ImageRegion, &[u8])> = (0u32..)
        .zip(&faces)
        .map(|(face, texels)| (ImageRegion::level(&cube, 0, face), texels.as_slice()))
        .collect();
    cube.write_many(&face_regions).expect("cube faces");
    for layer in 0..2u8 {
        array
            .write(
                ImageRegion::level(&array, 0, u32::from(layer)),
                &solid([255, layer * 200, 255, 255], 16),
            )
            .expect("array layer");
    }

    let sampled = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("layout");
    let sample = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&sampled])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("pipeline");
    // Every sampler option builds; anisotropy is clamped to the adapter.
    let trilinear = device
        .create_sampler_with(
            &SamplerInfo::linear()
                .anisotropy(16.0)
                .wrap_uvw(Wrap::MirrorRepeat, Wrap::ClampToBorder, Wrap::Repeat)
                .lod(0.0, 8.0, 0.0),
        )
        .expect("full sampler");
    let nearest = device
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("nearest sampler");
    drop(trilinear);
    let clamped = device
        .create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))
        .expect("clamped sampler");
    let group = device
        .create_bind_group(&sampled, &[BindEntry::image(0, &texture, &clamped)])
        .expect("group");
    let mut render = |list: &DrawList| {
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(list),
                ],
            })
            .expect("frame");
        read(&target)
    };
    // Mip selection: level 1 is the green one, level 3 the red one.
    let mut list = DrawList::new();
    for (lod, want) in [(1.0, [0, 255, 0, 255]), (3.0, [255, 0, 0, 255])] {
        list.clear();
        list.push_with(
            Draw::new(&sample).bind(0, &group).vertices(0, 3),
            &sample_push([1.0; 4], [lod, 0.0, 0.0, 0.0]),
        );
        assert_pixel(&render(&list), 16, 8, 8, want);
    }

    // A deferred upload is applied at the top of the next frame, ahead
    // of the pass that samples it; one still queued when a synchronous
    // operation arrives is applied before that operation.
    texture
        .write_deferred(
            ImageRegion::level(&texture, 1, 0),
            &solid([255, 255, 0, 255], 16),
        )
        .expect("queued upload");
    list.clear();
    list.push_with(
        Draw::new(&sample).bind(0, &group).vertices(0, 3),
        &sample_push([1.0; 4], [1.0, 0.0, 0.0, 0.0]),
    );
    assert_pixel(&render(&list), 16, 8, 8, [255, 255, 0, 255]);
    texture
        .write_deferred(ImageRegion::rect(0, 0, 0, 0, 1, 1), &[9, 8, 7, 255])
        .expect("queued upload");
    assert!(
        texture
            .write_deferred(ImageRegion::rect(0, 0, 7, 7, 2, 2), &[0; 16])
            .is_err(),
        "a queued region past the edge is refused when it is queued"
    );
    texture.read_back(0, 0, &mut texels).expect("readback");
    assert_eq!(pixel(&texels, 8, 0, 0), [9, 8, 7, 255]);
    assert_eq!(pixel(&texels, 8, 1, 0), [255, 0, 0, 255]);

    // Cube, array and volume through one group of three sampled entries.
    let kinds_layout = device
        .create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::sampled(1, Stages::FRAGMENT),
            LayoutEntry::sampled(2, Stages::FRAGMENT),
        ])
        .expect("kinds layout");
    let kinds = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, KINDS_FS)
                .bind_groups(&[&kinds_layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("kinds pipeline");
    let kinds_group = device
        .create_bind_group(
            &kinds_layout,
            &[
                BindEntry::image(0, &cube, &nearest),
                BindEntry::image(1, &array, &nearest),
                BindEntry::image(2, &lut, &nearest),
            ],
        )
        .expect("kinds group");
    for (tint, params, want) in [
        // -Y is face 3; +Z is face 4.
        (
            [0.0, -1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [150, 255, 0, 255],
        ),
        (
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [200, 255, 0, 255],
        ),
        ([0.0; 4], [1.0, 1.0, 0.0, 0.0], [255, 200, 255, 255]),
        ([0.0; 4], [2.0, 0.875, 0.0, 0.0], [240, 0, 255, 255]),
    ] {
        list.clear();
        list.push_with(
            Draw::new(&kinds).bind(0, &kinds_group).vertices(0, 3),
            &sample_push(tint, params),
        );
        assert_pixel(&render(&list), 16, 8, 8, want);
    }
    // The image reports the shape it was resolved to: six faces for a
    // cube, its own layer count for an array, its depth for a volume.
    assert_eq!(cube.layers(), 6);
    assert_eq!(cube.desc().kind, renew_rhi::ImageKind::Cube);
    assert_eq!(array.layers(), 2);
    assert_eq!(lut.desc().depth, 4);
    assert_eq!(lut.format(), Format::Rgba8Unorm);
    assert_eq!(texture.extent(), extent(8, 8));
    assert_eq!(texture.mip_extent(2), extent(2, 2));
    assert_eq!(texture.samples(), 1);

    // A slice that spans the whole of a cube, an array or a volume is a
    // view of the same kind: the pipeline that samples a cube, an array
    // and a volume reads exactly what it read through the images.
    let whole_layers = |layer_count: u32| ImageSlice {
        base_mip: 0,
        mip_count: u32::MAX,
        base_layer: 0,
        layer_count,
    };
    let sliced_kinds = device
        .create_bind_group(
            &kinds_layout,
            &[
                BindEntry::image_slice(0, &cube, whole_layers(6), &nearest),
                BindEntry::image_slice(1, &array, whole_layers(2), &nearest),
                BindEntry::image_slice(2, &lut, ImageSlice::layer(0).mips(0, 1), &nearest),
            ],
        )
        .expect("sliced kinds group");
    for (tint, params, want) in [
        (
            [0.0, -1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [150, 255, 0, 255],
        ),
        ([0.0; 4], [1.0, 1.0, 0.0, 0.0], [255, 200, 255, 255]),
        ([0.0; 4], [2.0, 0.875, 0.0, 0.0], [240, 0, 255, 255]),
    ] {
        list.clear();
        list.push_with(
            Draw::new(&kinds).bind(0, &sliced_kinds).vertices(0, 3),
            &sample_push(tint, params),
        );
        assert_pixel(&render(&list), 16, 8, 8, want);
    }

    // Slices: one array layer, one cube face and one mip level, each
    // sampled as a plain 2D image by the pipeline that knows nothing of
    // arrays, cubes or mips.
    for (image, slice, want) in [
        (&array, ImageSlice::layer(1), [255, 200, 255, 255]),
        (&cube, ImageSlice::layer(3), [150, 255, 0, 255]),
        (&texture, ImageSlice::mip(1), [255, 255, 0, 255]),
    ] {
        let slice_group = device
            .create_bind_group(
                &sampled,
                &[BindEntry::image_slice(0, image, slice, &nearest)],
            )
            .expect("slice group");
        list.clear();
        list.push_with(
            Draw::new(&sample).bind(0, &slice_group).vertices(0, 3),
            &sample_push([1.0; 4], [0.0; 4]),
        );
        assert_pixel(&render(&list), 16, 8, 8, want);
    }

    // Block compression, where the adapter has it: one solid green BC1
    // block.
    if device.limits().bc_textures {
        let bc1 = device
            .create_image(&ImageDesc::texture(Format::Bc1RgbaUnorm, extent(4, 4)))
            .expect("bc1 texture");
        bc1.write(
            ImageRegion::level(&bc1, 0, 0),
            &[0xE0, 0x07, 0xE0, 0x07, 0, 0, 0, 0],
        )
        .expect("bc1 upload");
        let bc_group = device
            .create_bind_group(&sampled, &[BindEntry::image(0, &bc1, &nearest)])
            .expect("bc group");
        list.clear();
        list.push_with(
            Draw::new(&sample).bind(0, &bc_group).vertices(0, 3),
            &sample_push([1.0; 4], [0.0; 4]),
        );
        assert_pixel(&render(&list), 16, 8, 8, [0, 255, 0, 255]);
        // Every other block format takes a whole mip chain, down to the
        // levels smaller than one block.
        for format in [
            Format::Bc1RgbaSrgb,
            Format::Bc3Unorm,
            Format::Bc3Srgb,
            Format::Bc4Unorm,
            Format::Bc5Unorm,
            Format::Bc7Unorm,
            Format::Bc7Srgb,
        ] {
            let image = device
                .create_image(&ImageDesc::texture(format, extent(8, 8)).full_mips())
                .expect("block-compressed texture");
            let block = vec![0u8; format.texel_bytes() as usize];
            let level0 = block.repeat(4);
            image
                .write_levels(0, &[&level0, &block, &block, &block])
                .expect("block-compressed mip chain");
        }
    }

    // A render target with mips: render level 0, generate the rest, and
    // sample the old RGBA8 `Texture` type through a bind group as well.
    let mipped = device
        .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, extent(8, 8)).full_mips())
        .expect("mipped render target");
    let legacy = device
        .create_texture(&renew_rhi::TextureDesc::new(
            extent(1, 1),
            &[0, 0, 255, 255],
        ))
        .expect("texture");
    let legacy_group = device
        .create_bind_group(&sampled, &[BindEntry::texture(0, &legacy, &nearest)])
        .expect("texture group");
    list.clear();
    list.push_with(
        Draw::new(&sample).bind(0, &legacy_group).vertices(0, 3),
        &sample_push([1.0; 4], [0.0; 4]),
    );
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[
                FramePass::new(&[ColorTarget::clear(Target::image(&mipped), BLACK)]).draws(&list),
            ],
        })
        .expect("frame into a mipped target");
    mipped.generate_mips().expect("mips of a rendered image");
    mipped.read_back(3, 0, &mut texels).expect("last mip");
    assert_eq!(texels, [0, 0, 255, 255]);
    assert_clean(&device);
}

#[test]
fn depth_written_by_one_pass_is_compared_and_sampled_by_the_next() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let shadow_map = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(16, 16),
        ))
        .expect("depth image");
    let caster = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::depth_only(SOLID_VS)
                .push_constants(48)
                .depth(DepthStencilState::new(Format::Depth32Float).bias(-2.0, -1.0, 0.0)),
        )
        .expect("depth-only pipeline");
    let layout = device
        .create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::sampled(1, Stages::FRAGMENT),
        ])
        .expect("layout");
    let reader = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SHADOW_FS)
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("reading pipeline");
    let compare = device
        .create_sampler_with(&SamplerInfo::shadow())
        .expect("comparison sampler");
    let nearest = device
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("nearest sampler");
    let group = device
        .create_bind_group(
            &layout,
            &[
                BindEntry::image(0, &shadow_map, &compare),
                BindEntry::image(1, &shadow_map, &nearest),
            ],
        )
        .expect("group");
    // The same depth image through a slice view of its one layer: a
    // depth view of its own, sampled exactly as the whole image is.
    let sliced = device
        .create_bind_group(
            &layout,
            &[
                BindEntry::image_slice(0, &shadow_map, ImageSlice::layer(0), &compare),
                BindEntry::image_slice(1, &shadow_map, ImageSlice::mip(0), &nearest),
            ],
        )
        .expect("sliced group");
    let mut casters = DrawList::new();
    casters.push_with(
        Draw::new(&caster).vertices(0, 6),
        &solid_push(LEFT_HALF, [0.0; 4], 0.5),
    );
    for (group, raw, want_left, want_right) in [
        // Compared against 0.25: the left half holds 0.5 (nearer than the
        // reference, so the comparison fails), the right half the far
        // plane (passes).
        (&group, 0.0, [0, 0, 0, 255], [255, 255, 255, 255]),
        // The stored depth itself.
        (&group, 1.0, [128, 128, 128, 255], [0, 0, 0, 255]),
        (&sliced, 0.0, [0, 0, 0, 255], [255, 255, 255, 255]),
        (&sliced, 1.0, [128, 128, 128, 255], [0, 0, 0, 255]),
    ] {
        let mut readers = DrawList::new();
        readers.push_with(
            Draw::new(&reader).bind(0, group).vertices(0, 3),
            &sample_push([0.0; 4], [raw, 0.25, 0.0, 0.0]),
        );
        let passes = [
            FramePass::new(&[])
                .depth(DepthTarget::clear(&shadow_map, 0.0))
                .draws(&casters),
            FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&readers),
        ];
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &passes,
            })
            .expect("shadow frame");
        let pixels = read(&target);
        assert_pixel(&pixels, 16, 3, 8, want_left);
        assert_pixel(&pixels, 16, 12, 8, want_right);
    }
    assert_clean(&device);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn bind_groups_instances_and_a_device_local_mesh() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    // A unit quad: position and coordinate per vertex, 16-bit indices,
    // device-local.
    let vertices: [f32; 16] = [
        0.0, 0.0, 0.0, 0.0, //
        1.0, 0.0, 1.0, 0.0, //
        0.0, 1.0, 0.0, 1.0, //
        1.0, 1.0, 1.0, 1.0,
    ];
    let mesh = device
        .create_mesh(&MeshDesc::with_u16_indices(
            bytes::of_f32(&vertices),
            16,
            &[0, 2, 1, 1, 2, 3],
        ))
        .expect("device-local mesh");
    assert_eq!(mesh.index_count(), 6);
    let wide = device
        .create_mesh(
            &MeshDesc::new(bytes::of_f32(&vertices), 16, &[0, 2, 1, 1, 2, 3]).device_local(),
        )
        .expect("device-local mesh with 32-bit indices");

    let white = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(1, 1)))
        .expect("texture");
    white
        .write(ImageRegion::level(&white, 0, 0), &[255, 255, 255, 255])
        .expect("upload");
    let sampler = device
        .create_sampler_with(&SamplerInfo::linear())
        .expect("sampler");

    // One set: a uniform block both stages read, a storage buffer the
    // vertex stage indexes by instance, a sampled image.
    let layout = device
        .create_bind_group_layout(&[
            LayoutEntry::uniform(0, Stages::BOTH),
            LayoutEntry::storage(1, Stages::VERTEX),
            LayoutEntry::sampled(2, Stages::FRAGMENT),
        ])
        .expect("layout");
    let globals = device
        .create_buffer(32, BufferUsage::PerFrame)
        .expect("globals buffer");
    let mut instances = device.create_stream(64).expect("instance stream");
    let mut tints = device.create_stream(64).expect("tint stream");
    let pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SCENE_VS, SCENE_FS)
                .vertex_layouts(&[
                    VertexLayout {
                        stride: 16,
                        step: StepMode::Vertex,
                        attributes: &[
                            VertexAttr {
                                location: 0,
                                format: VertexFormat::Float32x2,
                                offset: 0,
                            },
                            VertexAttr {
                                location: 1,
                                format: VertexFormat::Float32x2,
                                offset: 8,
                            },
                        ],
                    },
                    VertexLayout {
                        stride: 4,
                        step: StepMode::Instance,
                        attributes: &[VertexAttr {
                            location: 2,
                            format: VertexFormat::Unorm8x4,
                            offset: 0,
                        }],
                    },
                ])
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("scene pipeline");

    // Three instances: top-left, top-right, bottom-left quadrants.
    instances.clear();
    instances.push_f32(&[
        -1.0, -1.0, 1.0, 1.0, //
        0.0, -1.0, 1.0, 1.0, //
        -1.0, 0.0, 1.0, 1.0,
    ]);
    tints.clear();
    tints.push(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]);
    instances.prepare(&device).expect("prepare");
    tints.prepare(&device).expect("prepare");
    let group = device
        .create_bind_group(
            &layout,
            &[
                BindEntry::uniform(0, &globals, 0, 32),
                BindEntry::storage(1, instances.buffer(), 0, 48),
                BindEntry::image(2, &white, &sampler),
            ],
        )
        .expect("group");
    let globals_bytes = bytes::of_f32(&[1.0, 1.0, 0.0, 0.0, 1.0, 0.5, 1.0, 1.0]).to_vec();
    let mut list = DrawList::new();
    // Instances 1 and 2 only: `gl_InstanceIndex` and the per-instance
    // slot both start at the first instance.
    list.push_with(
        Draw::new(&pipeline)
            .bind(0, &group)
            .mesh(&mesh)
            .vertex_stream(1, tints.buffer(), 0)
            .instances(1, 2),
        &sample_push([1.0; 4], [0.0; 4]),
    );
    // The 32-bit mesh, one instance, moved to the bottom-right quadrant
    // by the push constants the vertex stage reads and dimmed by the
    // ones the fragment stage reads.
    list.push_with(
        Draw::new(&pipeline)
            .bind(0, &group)
            .mesh(&wide)
            .vertex_stream(1, tints.buffer(), 0)
            .indices(0, 6),
        &sample_push([0.5, 0.5, 0.5, 1.0], [1.0, 1.0, 0.0, 0.0]),
    );
    for _ in 0..3 {
        target
            .render_frame(&Frame {
                writes: &[
                    BufferWrite::new(&globals, 0, &globals_bytes),
                    instances.write(),
                    tints.write(),
                ],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list),
                ],
            })
            .expect("scene frame");
    }
    let pixels = read(&target);
    assert_pixel(&pixels, 16, 4, 4, [0, 0, 0, 255]);
    assert_pixel(&pixels, 16, 12, 4, [0, 128, 0, 255]);
    assert_pixel(&pixels, 16, 4, 12, [0, 0, 255, 255]);
    assert_pixel(&pixels, 16, 12, 12, [128, 0, 0, 255]);

    // The widest set the contract promises: sixteen sampled images, four
    // uniform blocks and a storage buffer in one group.
    let mut wide_layout: Vec<LayoutEntry> = (0..16)
        .map(|binding| LayoutEntry::sampled(binding, Stages::FRAGMENT))
        .collect();
    wide_layout.extend((16..20).map(|binding| LayoutEntry::uniform(binding, Stages::BOTH)));
    wide_layout.push(LayoutEntry::storage(20, Stages::BOTH));
    let wide_layout = device
        .create_bind_group_layout(&wide_layout)
        .expect("wide layout");
    let block_bytes = device.limits().max_uniform_block_bytes.min(65_536) as usize;
    let big = device
        .create_buffer(block_bytes, BufferUsage::PerFrame)
        .expect("large block buffer");
    let mut entries: Vec<BindEntry<'_>> = (0..16)
        .map(|binding| BindEntry::image(binding, &white, &sampler))
        .collect();
    entries.extend((16..20).map(|binding| BindEntry::uniform(binding, &big, 0, block_bytes)));
    entries.push(BindEntry::storage(20, &big, 0, block_bytes));
    let wide_group = device
        .create_bind_group(&wide_layout, &entries)
        .expect("wide group");
    let wide_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&wide_layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("wide pipeline");
    let mut wide_list = DrawList::new();
    wide_list.push_with(
        Draw::new(&wide_pipeline)
            .bind(0, &wide_group)
            .vertices(0, 3),
        &sample_push([1.0, 0.0, 1.0, 1.0], [0.0; 4]),
    );
    let zeros = vec![0u8; block_bytes];
    target
        .render_frame(&Frame {
            writes: &[BufferWrite::new(&big, 0, &zeros)],
            passes: &[
                FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&wide_list),
            ],
        })
        .expect("wide frame");
    assert_pixel(&read(&target), 16, 8, 8, [255, 0, 255, 255]);
    assert_clean(&device);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn pipeline_state_blend_depth_cull_and_stencil() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let format = Format::Rgba8Unorm;
    let mut draw_over = |clear: Color, pipeline: &GraphicsPipeline, color: [f32; 4]| {
        let mut list = DrawList::new();
        list.push_with(
            Draw::new(pipeline).vertices(0, 6),
            &solid_push(WHOLE, color, 0.0),
        );
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, clear)]).draws(&list),
                ],
            })
            .expect("frame");
        pixel(&read(&target), 16, 8, 8)
    };
    let blended =
        |blend: BlendState| solid_pipeline(&device, ColorTargetState::blended(format, blend));
    let cases = [
        (
            blended(BlendState::ALPHA),
            Color::new(0.0, 0.0, 1.0, 1.0),
            [1.0, 0.0, 0.0, 0.5],
            [128, 0, 128, 255],
        ),
        (
            blended(BlendState::PREMULTIPLIED),
            Color::new(0.0, 0.0, 1.0, 1.0),
            [0.5, 0.0, 0.0, 0.5],
            [128, 0, 128, 255],
        ),
        (
            blended(BlendState::ADDITIVE),
            Color::new(0.25, 0.25, 0.25, 1.0),
            [0.5, 0.0, 0.0, 0.0],
            [191, 64, 64, 255],
        ),
        (
            blended(BlendState::MULTIPLY),
            Color::new(1.0, 0.5, 1.0, 1.0),
            [0.5, 1.0, 0.0, 0.0],
            [128, 128, 0, 255],
        ),
        (
            solid_pipeline(
                &device,
                ColorTargetState::opaque(format).writes(ColorWrites::R),
            ),
            Color::new(0.0, 1.0, 0.0, 1.0),
            [1.0, 0.0, 1.0, 0.0],
            [255, 255, 0, 255],
        ),
    ];
    for (index, (pipeline, clear, color, want)) in cases.iter().enumerate() {
        let got = draw_over(*clear, pipeline, *color);
        assert!(
            near(got, *want),
            "blend case {index} is {got:?}, expected {want:?}"
        );
    }

    // Culling: the rectangle is wound one way, so exactly one of the two
    // single-sided pipelines draws it.
    let faced = |facing: Facing| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                    .push_constants(48)
                    .color_targets(&[ColorTargetState::opaque(format)])
                    .facing(facing),
            )
            .expect("faced pipeline")
    };
    let front = draw_over(BLACK, &faced(Facing::Front), [1.0; 4]);
    let back = draw_over(BLACK, &faced(Facing::Back), [1.0; 4]);
    assert!(
        (front == [255; 4]) != (back == [255; 4]),
        "exactly one facing draws a single-sided rectangle (front {front:?}, back {back:?})"
    );

    // Depth: selectable compare, write masking, bias and clamp.
    let depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(16, 16),
        ))
        .expect("depth");
    let with_depth = |state: DepthStencilState| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                    .push_constants(48)
                    .color_targets(&[ColorTargetState::opaque(format)])
                    .depth(state),
            )
            .expect("depth pipeline")
    };
    let d32 = Format::Depth32Float;
    let nearer_wins = with_depth(DepthStencilState::new(d32));
    let farther_wins = with_depth(DepthStencilState::new(d32).compare(Compare::Less));
    let test_only = with_depth(DepthStencilState::read_only(d32));
    let strictly = with_depth(DepthStencilState::new(d32).compare(Compare::Greater));
    let biased = with_depth(
        DepthStencilState::new(d32)
            .compare(Compare::Greater)
            .bias(4096.0, 0.0, 0.0),
    );
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let mut depth_frame = |draws: &[(&GraphicsPipeline, [f32; 4], [f32; 4], f32)]| {
        let mut list = DrawList::new();
        for (pipeline, rect, color, z) in draws {
            list.push_with(
                Draw::new(pipeline).vertices(0, 6),
                &solid_push(*rect, *color, *z),
            );
        }
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)])
                        .depth(DepthTarget::clear(&depth, 0.5))
                        .draws(&list),
                ],
            })
            .expect("depth frame");
        read(&target)
    };
    let pixels = depth_frame(&[
        // Nearer than the cleared 0.5: drawn. Farther: rejected.
        (&nearer_wins, LEFT_HALF, red, 0.75),
        (&nearer_wins, LEFT_HALF, green, 0.6),
        // The inverted comparison draws what is farther.
        (&farther_wins, RIGHT_HALF, blue, 0.25),
        (&nearer_wins, RIGHT_HALF, red, 0.3),
    ]);
    assert_pixel(&pixels, 16, 4, 8, [255, 0, 0, 255]);
    assert_pixel(&pixels, 16, 12, 8, [255, 0, 0, 255]);
    let pixels = depth_frame(&[
        // A test-only draw leaves depth alone, so the next one still
        // passes against the clear; a strict comparison at the cleared
        // depth fails without bias and passes with it.
        (&test_only, LEFT_HALF, red, 0.9),
        (&nearer_wins, LEFT_HALF, green, 0.6),
        (&strictly, RIGHT_HALF, red, 0.5),
        (&biased, RIGHT_HALF, blue, 0.5),
    ]);
    assert_pixel(&pixels, 16, 4, 8, [0, 255, 0, 255]);
    assert_pixel(&pixels, 16, 12, 8, [0, 0, 255, 255]);
    if device.limits().depth_clamp {
        let clamped = with_depth(DepthStencilState::new(d32).clamp(true));
        let pixels = depth_frame(&[
            // Past the near plane: clipped away unless depth is clamped.
            (&nearer_wins, LEFT_HALF, red, 1.5),
            (&clamped, RIGHT_HALF, green, 1.5),
        ]);
        assert_pixel(&pixels, 16, 4, 8, [0, 0, 0, 255]);
        assert_pixel(&pixels, 16, 12, 8, [0, 255, 0, 255]);
    }

    // Stencil: mark the left half, then draw only where the mark is.
    if device.supports_format(Format::DepthStencil, true) {
        let stencil_image = device
            .create_image(&ImageDesc::render_target(
                Format::DepthStencil,
                extent(16, 16),
            ))
            .expect("depth-stencil");
        let ds = Format::DepthStencil;
        let always = DepthStencilState::new(ds)
            .compare(Compare::Always)
            .write(false);
        let mark = with_depth(always.stencil(StencilState::both(StencilFace {
            compare: Compare::Always,
            fail: StencilOp::Keep,
            depth_fail: StencilOp::Keep,
            pass: StencilOp::Replace,
        })));
        let masked = with_depth(always.stencil(StencilState::both(StencilFace {
            compare: Compare::Equal,
            ..StencilFace::IGNORE
        })));
        let mut list = DrawList::new();
        list.push_with(
            Draw::new(&mark).vertices(0, 6).stencil_reference(7),
            &solid_push(LEFT_HALF, [0.0, 0.0, 0.0, 1.0], 0.0),
        );
        list.push_with(
            Draw::new(&masked).vertices(0, 6).stencil_reference(7),
            &solid_push(WHOLE, green, 0.0),
        );
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[FramePass::new(&[ColorTarget::clear(
                    Target::Surface,
                    Color::new(1.0, 0.0, 0.0, 1.0),
                )])
                .depth(DepthTarget::clear(&stencil_image, 0.0))
                .draws(&list)],
            })
            .expect("stencil frame");
        let pixels = read(&target);
        assert_pixel(&pixels, 16, 4, 8, [0, 255, 0, 255]);
        assert_pixel(&pixels, 16, 12, 8, [255, 0, 0, 255]);
    }
    assert_clean(&device);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn streams_ranges_topologies_scissor_viewport_and_per_draw_blocks() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let layout = [VertexLayout {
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
    }];
    let stream_pipeline = |topology: Topology| {
        device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(STREAM_VS, COLOR_FS)
                    .vertex_layouts(&layout)
                    .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)])
                    .topology(topology),
            )
            .expect("stream pipeline")
    };
    let triangles = stream_pipeline(Topology::TriangleList);
    let strip = stream_pipeline(Topology::TriangleStrip);
    let lines = stream_pipeline(Topology::LineList);
    let points = stream_pipeline(Topology::PointList);
    let line_strip = stream_pipeline(Topology::LineStrip);

    // Per-draw uniform blocks: three colours in one buffer, selected by
    // a per-draw offset.
    let align = device.limits().uniform_offset_alignment.max(16);
    let block_layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform_dynamic(0, Stages::FRAGMENT)])
        .expect("block layout");
    let block_pipeline = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&block_layout])
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("block pipeline");

    let mut vertices = device.create_stream(16).expect("vertex stream");
    let mut indices = device.create_stream(16).expect("index stream");
    let mut blocks = device.create_stream(16).expect("block stream");
    let mut list = DrawList::new();
    let vertex = |stream: &mut renew_rhi::Stream, x: f32, y: f32, rgba: [u8; 4]| {
        let at = stream.push_f32(&[x, y]);
        stream.push(&rgba);
        at
    };
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let white = [255; 4];
    // Three frames: the streams are refilled each time and grow once.
    for _ in 0..3 {
        vertices.clear();
        indices.clear();
        blocks.clear();
        list.clear();
        // Two quads sharing one index list through a base vertex: red in
        // the top-left quadrant, green in the top-right.
        let quads = vertex(&mut vertices, -1.0, -1.0, red);
        vertex(&mut vertices, -1.0, 0.0, red);
        vertex(&mut vertices, 0.0, -1.0, red);
        vertex(&mut vertices, 0.0, 0.0, red);
        vertex(&mut vertices, 0.0, -1.0, green);
        vertex(&mut vertices, 0.0, 0.0, green);
        vertex(&mut vertices, 1.0, -1.0, green);
        vertex(&mut vertices, 1.0, 0.0, green);
        // A strip over the bottom-left quadrant's upper half, a line
        // along row 13, and one point.
        let strip_at = vertex(&mut vertices, -1.0, 0.0, white);
        vertex(&mut vertices, -1.0, 0.5, white);
        vertex(&mut vertices, 0.0, 0.0, white);
        vertex(&mut vertices, 0.0, 0.5, white);
        let line_at = vertex(&mut vertices, -1.0, 0.6875, green);
        vertex(&mut vertices, 0.0, 0.6875, green);
        let point_at = vertex(&mut vertices, -0.9375, 0.9375, red);
        // A two-segment strip along row 14: a line list over the same
        // three vertices would draw only the first segment.
        let line_strip_at = vertex(&mut vertices, -1.0, 0.8125, red);
        vertex(&mut vertices, -0.5, 0.8125, red);
        vertex(&mut vertices, 0.0, 0.8125, red);
        let index_at = indices.push_u16(&[0, 1, 2, 2, 1, 3]);
        // The same list at 32 bits, for the second quad: an index stream
        // reads at the width its draw names.
        let wide_index_at = indices.push_aligned(bytes::of_u32(&[0, 1, 2, 2, 1, 3]), 4);
        assert!(!indices.is_empty());
        let mut block_offsets = [0u32; 3];
        for (offset, color) in block_offsets.iter_mut().zip([
            [1.0f32, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
        ]) {
            *offset = blocks.push_aligned(bytes::of_f32(&color), align);
        }
        vertices.prepare(&device).expect("prepare");
        indices.prepare(&device).expect("prepare");
        blocks.prepare(&device).expect("prepare");
        let block_group = device
            .create_bind_group(
                &block_layout,
                &[BindEntry::uniform(0, blocks.buffer(), 0, 16)],
            )
            .expect("block group");

        for (base, at, format) in [
            (0, index_at, IndexFormat::U16),
            (4, wide_index_at, IndexFormat::U32),
        ] {
            list.push(
                Draw::new(&triangles)
                    .vertex_stream(0, vertices.buffer(), quads)
                    .index_stream(indices.buffer(), at, format)
                    .indices(0, 6)
                    .base_vertex(base),
            );
        }
        list.push(
            Draw::new(&strip)
                .vertex_stream(0, vertices.buffer(), strip_at)
                .vertices(0, 4),
        );
        list.push(
            Draw::new(&lines)
                .vertex_stream(0, vertices.buffer(), line_at)
                .vertices(0, 2),
        );
        list.push(
            Draw::new(&points)
                .vertex_stream(0, vertices.buffer(), point_at)
                .vertices(0, 1),
        );
        list.push(
            Draw::new(&line_strip)
                .vertex_stream(0, vertices.buffer(), line_strip_at)
                .vertices(0, 3),
        );
        // The bottom-right quadrant: three scissored columns, each from
        // its own block, the last one through a viewport as well.
        for (column, offset) in (0u32..).zip(&block_offsets) {
            let mut draw = Draw::new(&block_pipeline)
                .bind_dynamic(0, &block_group, &[*offset])
                .vertices(0, 3)
                .scissor(ScissorRect::new(8 + column * 2, 8, 2, 8));
            if column == 2 {
                draw = draw
                    .scissor(ScissorRect::new(8, 8, 100, 100))
                    .viewport(Viewport::new(12.0, 8.0, 4.0, 8.0));
            }
            list.push(draw);
        }
        target
            .render_frame(&Frame {
                writes: &[vertices.write(), indices.write(), blocks.write()],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list),
                ],
            })
            .expect("stream frame");
    }
    let pixels = read(&target);
    assert_pixel(&pixels, 16, 4, 4, red);
    assert_pixel(&pixels, 16, 12, 4, green);
    assert_pixel(&pixels, 16, 4, 10, white);
    assert_pixel(&pixels, 16, 4, 13, green);
    assert_pixel(&pixels, 16, 2, 14, red);
    assert_pixel(&pixels, 16, 6, 14, red);
    assert_pixel(&pixels, 16, 0, 15, red);
    assert_pixel(&pixels, 16, 4, 15, [0, 0, 0, 255]);
    assert_pixel(&pixels, 16, 9, 12, [255, 0, 0, 255]);
    assert_pixel(&pixels, 16, 11, 12, [0, 255, 0, 255]);
    assert_pixel(&pixels, 16, 13, 12, [0, 0, 255, 255]);
    assert_clean(&device);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn several_targets_multisampling_and_read_only_depth() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let format = Format::Rgba8Unorm;

    // Two colour targets written by one pass.
    let first = device
        .create_image(&ImageDesc::render_target(format, extent(8, 8)))
        .expect("first target");
    let second = device
        .create_image(&ImageDesc::render_target(Format::Rgba16Float, extent(8, 8)))
        .expect("second target");
    let mrt = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, MRT_FS).color_targets(&[
                ColorTargetState::opaque(format),
                ColorTargetState::opaque(Format::Rgba16Float),
            ]),
        )
        .expect("two-target pipeline");
    let mut list = DrawList::new();
    list.push(Draw::new(&mrt).vertices(0, 3));
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[
                ColorTarget::clear(Target::image(&first), BLACK),
                ColorTarget::clear(Target::image(&second), BLACK),
            ])
            .draws(&list)],
        })
        .expect("two-target frame");
    let mut texels = Vec::new();
    first.read_back(0, 0, &mut texels).expect("first readback");
    assert_eq!(&texels[..4], &[255, 0, 0, 255]);
    second
        .read_back(0, 0, &mut texels)
        .expect("second readback");
    assert_eq!(&texels[..8], bytes::of_u16(&[0, 0x3800, 0x3C00, 0x3C00]));

    // Four targets in one pass, each with its own blend state: two
    // replaced, one added to, one alpha-blended over its clear colour.
    let four: Vec<Image> = (0..4)
        .map(|_| {
            device
                .create_image(&ImageDesc::render_target(format, extent(4, 4)))
                .expect("target")
        })
        .collect();
    let mrt4 = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, MRT4_FS).color_targets(&[
                ColorTargetState::opaque(format),
                ColorTargetState::opaque(format).writes(ColorWrites::G),
                ColorTargetState::blended(format, BlendState::ADDITIVE),
                ColorTargetState::blended(format, BlendState::ALPHA),
            ]),
        )
        .expect("four-target pipeline");
    let mut list = DrawList::new();
    list.push(Draw::new(&mrt4).vertices(0, 3));
    let grey = Color::new(0.5, 0.5, 0.5, 0.5);
    let targets: Vec<ColorTarget> = four
        .iter()
        .map(|image| ColorTarget::clear(Target::image(image), grey))
        .collect();
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&targets).draws(&list)],
        })
        .expect("four-target frame");
    for (image, want) in four.iter().zip([
        [255, 0, 0, 255],
        [128, 255, 128, 128],
        [191, 191, 191, 191],
        [64, 64, 191, 191],
    ]) {
        image.read_back(0, 0, &mut texels).expect("readback");
        let got = [texels[0], texels[1], texels[2], texels[3]];
        assert!(near(got, want), "target holds {got:?}, expected {want:?}");
    }

    if device.limits().msaa4 {
        // 4x colour and depth, resolved into the surface and into a
        // single-sampled depth image. The rectangle's right edge falls a
        // quarter of the way into pixel column 8.
        let color_msaa = device
            .create_image(&ImageDesc::render_target(format, extent(16, 16)).samples(4))
            .expect("multisampled colour");
        let depth_msaa = device
            .create_image(
                &ImageDesc::render_target(Format::Depth32Float, extent(16, 16)).samples(4),
            )
            .expect("multisampled depth");
        let depth_resolved = device
            .create_image(&ImageDesc::render_target(
                Format::Depth32Float,
                extent(16, 16),
            ))
            .expect("resolved depth");
        let pipeline = device
            .create_graphics_pipeline(
                &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                    .push_constants(48)
                    .color_targets(&[ColorTargetState::opaque(format)])
                    .depth(DepthStencilState::new(Format::Depth32Float))
                    .samples(4),
            )
            .expect("multisampled pipeline");
        let mut list = DrawList::new();
        list.push_with(
            Draw::new(&pipeline).vertices(0, 6),
            &solid_push([-1.0, -1.0, 1.031_25, 2.0], [1.0; 4], 0.75),
        );
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::image(&color_msaa), BLACK)
                        .resolve_to(Target::Surface)])
                    .depth(DepthTarget::clear(&depth_msaa, 0.0).resolve_to(&depth_resolved))
                    .draws(&list),
                ],
            })
            .expect("multisampled frame");
        let pixels = read(&target);
        assert_pixel(&pixels, 16, 4, 8, [255; 4]);
        assert_pixel(&pixels, 16, 12, 8, [0, 0, 0, 255]);
        let edge = pixel(&pixels, 16, 8, 8);
        assert!(
            edge[0] > 0 && edge[0] < 255,
            "the resolved edge is a partial coverage value, got {edge:?}"
        );
        depth_resolved
            .read_back(0, 0, &mut texels)
            .expect("depth readback");
        assert_eq!(&texels[(8 * 16 + 4) * 4..][..4], bytes::of_f32(&[0.75]));
        assert_eq!(&texels[(8 * 16 + 12) * 4..][..4], bytes::of_f32(&[0.0]));

        // Alpha to coverage: a half-transparent fragment covers only part
        // of each pixel's samples, so the resolve lands between the clear
        // and the colour; the same draw without it covers every sample.
        let coverage = |on: bool| {
            device
                .create_graphics_pipeline(
                    &GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                        .push_constants(48)
                        .color_targets(&[ColorTargetState::opaque(format)])
                        .samples(4)
                        .alpha_to_coverage(on),
                )
                .expect("alpha-to-coverage pipeline")
        };
        for (on, partial) in [(true, true), (false, false)] {
            let pipeline = coverage(on);
            let mut list = DrawList::new();
            list.push_with(
                Draw::new(&pipeline).vertices(0, 6),
                &solid_push(WHOLE, [1.0, 1.0, 1.0, 0.5], 0.0),
            );
            target
                .render_frame(&Frame {
                    writes: &[],
                    passes: &[FramePass::new(&[ColorTarget::clear(
                        Target::image(&color_msaa),
                        BLACK,
                    )
                    .resolve_to(Target::Surface)])
                    .draws(&list)],
                })
                .expect("alpha-to-coverage frame");
            let red = pixel(&read(&target), 16, 8, 8)[0];
            assert_eq!(
                red > 0 && red < 255,
                partial,
                "alpha to coverage {on}: resolved red is {red}"
            );
        }
    }

    // Read-only depth: a pass tests against a depth image and samples it
    // at once.
    let depth = device
        .create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            extent(16, 16),
        ))
        .expect("depth");
    let writer = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::depth_only(SOLID_VS)
                .push_constants(48)
                .depth(DepthStencilState::new(Format::Depth32Float)),
        )
        .expect("depth writer");
    let layout = device
        .create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::sampled(1, Stages::FRAGMENT),
        ])
        .expect("layout");
    let reader = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SHADOW_FS)
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(format)])
                .depth(DepthStencilState::read_only(Format::Depth32Float)),
        )
        .expect("depth reader");
    let compare = device
        .create_sampler_with(&SamplerInfo::shadow().filters(
            Filter::Nearest,
            Filter::Nearest,
            Filter::Nearest,
        ))
        .expect("comparison sampler");
    let nearest = device
        .create_sampler_with(&SamplerInfo::nearest())
        .expect("sampler");
    let group = device
        .create_bind_group(
            &layout,
            &[
                BindEntry::image(0, &depth, &compare),
                BindEntry::image(1, &depth, &nearest),
            ],
        )
        .expect("group");
    let mut depth_draws = DrawList::new();
    depth_draws.push_with(
        Draw::new(&writer).vertices(0, 6),
        &solid_push(LEFT_HALF, [0.0; 4], 0.5),
    );
    let mut read_draws = DrawList::new();
    read_draws.push_with(
        Draw::new(&reader).bind(0, &group).vertices(0, 3),
        &sample_push([0.0; 4], [1.0, 0.0, 0.0, 0.0]),
    );
    let passes = [
        FramePass::new(&[])
            .depth(DepthTarget::clear(&depth, 0.0))
            .draws(&depth_draws),
        FramePass::new(&[ColorTarget::clear(
            Target::Surface,
            Color::new(1.0, 0.0, 0.0, 1.0),
        )])
        .depth(DepthTarget::read_only(&depth))
        .draws(&read_draws),
        // A second read-only use of the depth, already in its read
        // layout: nothing to wait for, and nothing in the result moves.
        FramePass::new(&[]).depth(DepthTarget::read_only(&depth)),
    ];
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &passes,
        })
        .expect("read-only depth frame");
    let pixels = read(&target);
    // The full-target triangle sits at the far plane: hidden behind the
    // left half's 0.5, drawn on the right, where it shows the depth it
    // sampled (zero).
    assert_pixel(&pixels, 16, 4, 8, [255, 0, 0, 255]);
    assert_pixel(&pixels, 16, 12, 8, [0, 0, 0, 255]);
    assert_clean(&device);
}

/// Shaders written for the first pipeline path run on the general one
/// unchanged: a sampled slot becomes a one-entry bind group at the same
/// set, and a packed attribute list becomes a vertex layout.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per feature group, read top to bottom"
)]
fn first_path_shaders_draw_through_the_general_path() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let sampled = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("layout");
    let textured = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(
                renew_rhi::builtin::TEXTURED.vertex,
                renew_rhi::builtin::TEXTURED.fragment,
            )
            .bind_groups(&[&sampled])
            .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("textured pipeline");
    let texture = device
        .create_texture(&renew_rhi::TextureDesc::new(
            extent(1, 1),
            &[0, 255, 0, 255],
        ))
        .expect("texture");
    let atlas_sampler = device
        .create_sampler(&renew_rhi::SamplerDesc::atlas())
        .expect("sampler");
    let group = device
        .create_bind_group(&sampled, &[BindEntry::texture(0, &texture, &atlas_sampler)])
        .expect("group");

    let (attributes, stride) =
        renew_rhi::packed_vertex_attributes(renew_rhi::builtin::INSTANCED_LAYOUT, 0);
    let instanced = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(
                renew_rhi::builtin::INSTANCED.vertex,
                renew_rhi::builtin::INSTANCED.fragment,
            )
            .vertex_layouts(&[VertexLayout {
                stride,
                step: StepMode::Instance,
                attributes: &attributes,
            }])
            .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("instanced pipeline");
    let mut records = device.create_stream(64).expect("stream");
    // One instance: a red quad centred in the top-left quadrant.
    let at = records.push_f32(&[-0.5, -0.5, 1.0, 0.0, 0.0, 1.0]);
    records.prepare(&device).expect("prepare");

    // The particle billboard: a 96-byte push block, three per-instance
    // vectors and the atlas at set 0, blended premultiplied.
    let (particle_attributes, particle_stride) =
        renew_rhi::packed_vertex_attributes(renew_rhi::builtin::PARTICLE_INSTANCE_LAYOUT, 0);
    let particle = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(
                renew_rhi::builtin::PARTICLE.vertex,
                renew_rhi::builtin::PARTICLE.fragment,
            )
            .vertex_layouts(&[VertexLayout {
                stride: particle_stride,
                step: StepMode::Instance,
                attributes: &particle_attributes,
            }])
            .bind_groups(&[&sampled])
            .push_constants(96)
            .color_targets(&[ColorTargetState::blended(
                Format::Rgba8Unorm,
                BlendState::PREMULTIPLIED,
            )]),
        )
        .expect("particle pipeline");
    // One blue particle a quarter of the target wide, bottom-left.
    let particle_at = records.push_f32(&[
        -0.5, 0.5, 0.0, 0.5, //
        0.0, 0.0, 1.0, 1.0, //
        0.0, 0.0, 1.0, 1.0,
    ]);
    records.prepare(&device).expect("prepare");
    let mut camera = vec![0.0f32; 24];
    for diagonal in [0, 5, 10, 15, 16, 21] {
        camera[diagonal] = 1.0;
    }
    let white = device
        .create_texture(&renew_rhi::TextureDesc::new(extent(1, 1), &[255; 4]))
        .expect("white texture");
    let white_group = device
        .create_bind_group(&sampled, &[BindEntry::texture(0, &white, &atlas_sampler)])
        .expect("white group");

    let mut list = DrawList::new();
    list.push(
        Draw::new(&textured)
            .bind(0, &group)
            .vertices(0, renew_rhi::builtin::TEXTURED.vertex_count),
    );
    list.push(
        Draw::new(&instanced)
            .vertex_stream(0, records.buffer(), at)
            .vertices(0, renew_rhi::builtin::INSTANCED.vertex_count),
    );
    list.push_with(
        Draw::new(&particle)
            .bind(0, &white_group)
            .vertex_stream(0, records.buffer(), particle_at)
            .vertices(0, renew_rhi::builtin::PARTICLE.vertex_count),
        bytes::of_f32(&camera),
    );
    target
        .render_frame(&Frame {
            writes: &[records.write()],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list)],
        })
        .expect("frame");
    let pixels = read(&target);
    assert_pixel(&pixels, 16, 4, 4, [255, 0, 0, 255]);
    assert_pixel(&pixels, 16, 13, 13, [0, 255, 0, 255]);
    assert_pixel(&pixels, 16, 4, 12, [0, 0, 255, 255]);
    assert_clean(&device);
}

/// Static buffers persist: geometry and a uniform block uploaded once
/// are read by several frames, and an update lands between two of them.
#[test]
fn static_buffers_feed_vertex_slots_and_bind_groups() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    // The left half as a quad: position and packed colour per vertex.
    let mut vertex_bytes = Vec::new();
    for (x, y) in [(-1.0f32, -1.0f32), (-1.0, 1.0), (0.0, -1.0), (0.0, 1.0)] {
        vertex_bytes.extend_from_slice(bytes::of_f32(&[x, y]));
        vertex_bytes.extend_from_slice(&[255, 255, 255, 255]);
    }
    let vertices = device
        .create_static_buffer_deferred(&vertex_bytes)
        .expect("static vertices");
    let indices = device
        .create_static_buffer_deferred(bytes::of_u16(&[0, 1, 2, 2, 1, 3]))
        .expect("static indices");
    assert_eq!((vertices.len(), indices.len()), (48, 12));
    let quad = device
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
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("quad pipeline");
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::FRAGMENT)])
        .expect("layout");
    let block = device
        .create_static_buffer(bytes::of_f32(&[0.0, 1.0, 0.0, 1.0]))
        .expect("static block");
    let group = device
        .create_bind_group(&layout, &[BindEntry::uniform_static(0, &block, 0, 16)])
        .expect("group");
    let fill = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&layout])
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("fill pipeline");
    // Two lists in one pass, as two systems sharing it would have: the
    // background's, then the geometry's.
    let mut list = DrawList::new();
    list.push(Draw::new(&fill).bind(0, &group).vertices(0, 3));
    let mut geometry = DrawList::new();
    geometry.push(
        Draw::new(&quad)
            .vertex_buffer(0, &vertices, 0)
            .index_buffer(&indices, 0, IndexFormat::U16)
            .indices(0, 6),
    );
    let mut render = || {
        target
            .render_frame(&Frame {
                // An array of writes may be padded with empty ones.
                writes: &[BufferWrite::EMPTY; 2],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)])
                        .draws(&list)
                        .draws(&geometry),
                ],
            })
            .expect("frame");
        read(&target)
    };
    // A list reads back what was pushed, and one list can absorb another.
    let mut merged = DrawList::new();
    merged.extend_from(&list);
    merged.extend_from(&geometry);
    assert_eq!((merged.len(), merged.iter().count()), (2, 2));
    assert!(merged.iter().all(|(_, push)| push.is_empty()));
    // Two frames with nothing written in between: the contents persist.
    for _ in 0..2 {
        let pixels = render();
        assert_pixel(&pixels, 16, 4, 8, [255; 4]);
        assert_pixel(&pixels, 16, 12, 8, [0, 255, 0, 255]);
    }
    block
        .update(0, bytes::of_f32(&[0.0, 0.0, 1.0, 1.0]))
        .expect("update");
    assert!(
        block.update(8, &[0; 16]).is_err(),
        "an update past the end is refused"
    );
    assert_pixel(&render(), 16, 12, 8, [0, 0, 255, 255]);
    deferred_writes(&device, &vertices, &block, render);
    assert_clean(&device);
}

#[allow(
    clippy::expect_used,
    reason = "device test assertions with the failed operation named"
)]
fn deferred_writes(
    device: &Device,
    vertices: &renew_rhi::StaticBuffer,
    block: &renew_rhi::StaticBuffer,
    mut render: impl FnMut() -> Vec<u8>,
) {
    // Two queued writes overlap. A synchronous write then replaces
    // parts of both, and another deferred write gets the final word.
    let mut red = [1.0, 0.0, 0.0, 1.0];
    block.write_deferred(0, bytes::of_f32(&red)).expect("red");
    red.fill(0.0);
    block
        .write_deferred(4, bytes::of_f32(&[1.0, 1.0]))
        .expect("white");
    let other = device
        .create_static_buffer_deferred(&[4; 4])
        .expect("unrelated");
    drop(other);
    vertices.write_deferred(8, &[0; 4]).expect("corner");
    block.update(8, bytes::of_f32(&[0.0])).expect("yellow");
    block.update(12, bytes::of_f32(&[1.0])).expect("opaque");
    vertices.write_deferred(8, &[255; 4]).expect("restore");
    block.write_deferred(16, &[]).expect("empty tail");
    assert!(block.write_deferred(usize::MAX, &[0]).is_err());
    assert!(block.write_deferred(16, &[0]).is_err());
    for _ in 0..2 {
        let pixels = render();
        assert_pixel(&pixels, 16, 4, 8, [255; 4]);
        assert_pixel(&pixels, 16, 12, 8, [255, 255, 0, 255]);
    }
    // Backpressure refuses new work without losing the last accepted
    // write or blocking on a fence. Dropped destinations stay weak.
    let bytes = vec![0; 32 * 1024 * 1024];
    assert!(device.can_defer_buffer_write(bytes.len()));
    let full = device
        .create_static_buffer_deferred(&bytes)
        .expect("full queue");
    assert!(!device.can_defer_buffer_write(1));
    assert!(block.write_deferred(4, &[0; 4]).is_err());
    drop(full);
    assert_pixel(&render(), 16, 12, 8, [255, 255, 0, 255]);
    assert!(device.can_defer_buffer_write(bytes.len()));
    block.write_deferred(4, &[0; 4]).expect("green off");
    assert_pixel(&render(), 16, 12, 8, [255, 0, 0, 255]);
}

/// What the driver compiled can be saved and offered to a later device;
/// anything that is not this adapter's cache is refused before the
/// driver sees it.
#[test]
fn the_pipeline_cache_round_trips_and_refuses_foreign_data() {
    let Some(first) = device().expect("device bring-up") else {
        return;
    };
    let pipeline = solid_pipeline(&first, ColorTargetState::opaque(Format::Rgba8Unorm));
    let saved = first.pipeline_cache_data();
    assert!(saved.len() >= 32, "the driver hands back at least a header");
    assert_clean(&first);
    drop(pipeline);
    drop(first);

    let Some(second) = device().expect("second device") else {
        return;
    };
    // The envelope is 28 bytes and the driver's own header, 32 more,
    // follows it. Some drivers hand back less than that header (the
    // distro software rasterizer returns 20 bytes of it); this device
    // refuses such data like any damaged cache, so only a whole header
    // is expected back. The bytes are shown on failure beside the
    // adapter's identity, so a refusal says which field disagreed.
    let whole = saved.len() >= 28 + 32;
    assert_eq!(
        second.load_pipeline_cache(&saved),
        whole,
        "a whole header from this adapter is taken and a partial one refused: adapter {:?} \
         vendor {:#x} device {:#x}, {} bytes, header {:02x?}",
        second.adapter().name,
        second.adapter().vendor_id,
        second.adapter().device_id,
        saved.len(),
        &saved[28..saved.len().min(60)]
    );
    assert!(!second.load_pipeline_cache(&[]), "nothing is refused");
    assert!(
        !second.load_pipeline_cache(&saved[..20]),
        "a truncated header is refused"
    );
    let mut foreign = saved.clone();
    foreign[8] ^= 0xFF;
    assert!(
        !second.load_pipeline_cache(&foreign),
        "another vendor's data is refused"
    );
    let _again = solid_pipeline(&second, ColorTargetState::opaque(Format::Rgba8Unorm));
    assert_clean(&second);
}

/// The smaller promises: a colour texture is decoded when sampled and a
/// values texture is not; overlapping writes in one batch land in order;
/// a depth target can name one layer of an array and keep it; and the
/// debug output of each handle names its shape.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario per promise, read top to bottom"
)]
fn textures_batches_depth_layers_and_debug_output() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(16, 16), Format::Rgba8Unorm)
        .expect("target");
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
        .expect("layout");
    let sample = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(Format::Rgba8Unorm)]),
        )
        .expect("pipeline");
    // The default sampler is the linear one; a border colour of each
    // kind builds.
    let linear = device
        .create_sampler_with(&SamplerInfo::default())
        .expect("default sampler");
    assert_eq!(
        format!("{:?}", SamplerInfo::default()),
        format!("{:?}", SamplerInfo::linear())
    );
    device
        .create_sampler_with(
            &SamplerInfo::nearest()
                .wrap(Wrap::ClampToBorder)
                .border(renew_rhi::BorderColor::OpaqueWhite),
        )
        .expect("white-border sampler");
    let mut render = |list: &DrawList| {
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(list),
                ],
            })
            .expect("frame");
        pixel(&read(&target), 16, 8, 8)
    };

    // sRGB 188 is linear 0.5 to within a code; a values texture hands
    // the shader the byte as it is.
    let sampled = |texture: &renew_rhi::Texture| {
        let group = device
            .create_bind_group(&layout, &[BindEntry::texture(0, texture, &linear)])
            .expect("texture group");
        let mut list = DrawList::new();
        list.push_with(
            Draw::new(&sample).bind(0, &group).vertices(0, 3),
            &sample_push([1.0; 4], [0.0; 4]),
        );
        list
    };
    let texel = [188, 188, 188, 255];
    let colour = device
        .create_texture(&renew_rhi::TextureDesc::colour(extent(1, 1), &texel))
        .expect("colour texture");
    let values = device
        .create_texture(&renew_rhi::TextureDesc::new(extent(1, 1), &texel))
        .expect("values texture");
    let decoded = render(&sampled(&colour));
    assert!(
        near(decoded, [128, 128, 128, 255]),
        "a colour texture is decoded: {decoded:?}"
    );
    assert_eq!(render(&sampled(&values)), texel, "values pass through");

    // Queued writes: one an image dropped before its frame, and two into
    // the same texels of a live one. The frame applies the later of the
    // two and skips the rest; a queue holding only the dropped image's
    // write applies nothing and the frame is unaffected.
    let gone = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(1, 1)))
        .expect("doomed image");
    let queued = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(1, 1)))
        .expect("queued image");
    gone.write_deferred(ImageRegion::level(&gone, 0, 0), &[1, 2, 3, 255])
        .expect("queue for the doomed image");
    queued
        .write_deferred(ImageRegion::level(&queued, 0, 0), &[10, 10, 10, 255])
        .expect("first queued write");
    queued
        .write_deferred(ImageRegion::level(&queued, 0, 0), &[0, 200, 0, 255])
        .expect("second queued write");
    drop(gone);
    let queued_group = device
        .create_bind_group(&layout, &[BindEntry::image(0, &queued, &linear)])
        .expect("queued group");
    let mut list = DrawList::new();
    list.push_with(
        Draw::new(&sample).bind(0, &queued_group).vertices(0, 3),
        &sample_push([1.0; 4], [0.0; 4]),
    );
    assert_eq!(render(&list), [0, 200, 0, 255], "the later write wins");
    let gone = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(1, 1)))
        .expect("second doomed image");
    gone.write_deferred(ImageRegion::level(&gone, 0, 0), &[1, 2, 3, 255])
        .expect("queue for the second doomed image");
    drop(gone);
    assert_eq!(
        render(&list),
        [0, 200, 0, 255],
        "a dropped image's write is skipped"
    );

    // One batch, two writes into the same texels: the later one wins
    // where they overlap and the earlier one stands elsewhere.
    let image = device
        .create_image(&ImageDesc::texture(Format::Rgba8Unorm, extent(4, 4)))
        .expect("image");
    let red = [255u8, 0, 0, 255].repeat(16);
    let blue = [0u8, 0, 255, 255].repeat(4);
    image
        .write_many(&[
            (ImageRegion::level(&image, 0, 0), red.as_slice()),
            (ImageRegion::rect(0, 0, 1, 1, 2, 2), blue.as_slice()),
        ])
        .expect("overlapping batch");
    let mut texels = Vec::new();
    image.read_back(0, 0, &mut texels).expect("readback");
    assert_eq!(pixel(&texels, 4, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&texels, 4, 1, 1), [0, 0, 255, 255]);
    assert_eq!(pixel(&texels, 4, 2, 2), [0, 0, 255, 255]);
    assert_eq!(pixel(&texels, 4, 3, 3), [255, 0, 0, 255]);

    // A depth target names one layer of an array; each layer keeps what
    // its own pass cleared it to.
    let layers = device
        .create_image(&ImageDesc::render_target(Format::Depth32Float, extent(4, 4)).array(2))
        .expect("depth array");
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[
                FramePass::new(&[]).depth(DepthTarget::clear(&layers, 0.75)),
                FramePass::new(&[]).depth(
                    DepthTarget::clear(&layers, 0.25)
                        .subresource(0, 1)
                        .store(StoreOp::Store),
                ),
            ],
        })
        .expect("layered depth frame");
    layers.read_back(0, 0, &mut texels).expect("layer 0");
    assert_eq!(&texels[..4], bytes::of_f32(&[0.75]));
    layers.read_back(0, 1, &mut texels).expect("layer 1");
    assert_eq!(&texels[..4], bytes::of_f32(&[0.25]));

    // Every uncompressed colour format the adapter offers is created as
    // a texture, and one it does not offer is refused by name.
    for format in [
        Format::R8Unorm,
        Format::Rg8Unorm,
        Format::Rgba8Unorm,
        Format::Rgba8Srgb,
        Format::Bgra8Unorm,
        Format::Bgra8Srgb,
        Format::R16Float,
        Format::Rg16Float,
        Format::Rgba16Float,
        Format::R32Float,
        Format::Rgba32Float,
        Format::Rg11b10Float,
        Format::Rgb10a2Unorm,
    ] {
        let made = device.create_image(&ImageDesc::texture(format, extent(4, 4)));
        assert_eq!(
            made.is_ok(),
            device.supports_format(format, false),
            "{format:?}: {made:?}"
        );
        if let Ok(image) = made {
            assert_eq!(image.format(), format);
        }
    }

    // A colour target that loads keeps what the last frame left in it
    // wherever this one does not draw.
    let canvas = device
        .create_image(&ImageDesc::render_target(
            Format::Rgba8Unorm,
            extent(16, 16),
        ))
        .expect("canvas");
    let solid = solid_pipeline(&device, ColorTargetState::opaque(Format::Rgba8Unorm));
    let mut half = DrawList::new();
    half.push_with(
        Draw::new(&solid).vertices(0, 6),
        &solid_push(LEFT_HALF, [0.0, 1.0, 0.0, 1.0], 0.0),
    );
    for color in [
        ColorTarget::clear(Target::image(&canvas), Color::new(1.0, 0.0, 0.0, 1.0)),
        ColorTarget::load(Target::image(&canvas)),
    ] {
        target
            .render_frame(&Frame {
                writes: &[],
                passes: &[FramePass::new(&[color]).draws(&half)],
            })
            .expect("canvas frame");
    }
    canvas
        .read_back(0, 0, &mut texels)
        .expect("canvas readback");
    assert_eq!(pixel(&texels, 16, 3, 8), [0, 255, 0, 255]);
    assert_eq!(pixel(&texels, 16, 12, 8), [255, 0, 0, 255]);

    // Debug output names the shape, never a driver handle.
    let mut stream = device.create_stream(64).expect("stream");
    assert!(stream.is_empty());
    let at = stream.push_u32(&[1, 2, 3]);
    assert_eq!((at, stream.len(), stream.is_empty()), (0, 12, false));
    assert!(format!("{stream:?}").contains("len: 12"));
    let buffer = device
        .create_buffer(16, BufferUsage::PerFrame)
        .expect("buffer");
    let write = BufferWrite::new(&buffer, 4, &[0; 8]);
    assert!(format!("{write:?}").contains("len: 8"));
    assert!(format!("{image:?}").contains("Rgba8Unorm"));
    assert!(format!("{sample:?}").contains("Rgba8Unorm"));
    let draw = Draw::new(&sample).vertices(0, 3).instances(2, 5);
    let shown = format!("{draw:?}");
    assert!(shown.contains("instances: (2, 5)"), "{shown}");
    let entry = BindEntry::uniform(3, &buffer, 0, 16);
    let shown = format!("{entry:?}");
    assert!(
        shown.contains("binding: 3") && shown.contains("uniform"),
        "{shown}"
    );
    for (entry, kind) in [
        (BindEntry::image(0, &image, &linear), "image"),
        (BindEntry::texture(0, &values, &linear), "texture"),
        (BindEntry::storage(0, &buffer, 0, 16), "storage"),
    ] {
        assert!(format!("{entry:?}").contains(kind));
    }
    assert_clean(&device);
}

/// Mips generated from a rendered level, before anything was ever
/// uploaded on the device: the first submission of the upload lane
/// carries no staging bytes at all, and the chain still comes out whole.
#[test]
fn mips_are_generated_from_a_rendered_level_before_any_upload() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut target = device
        .create_offscreen_target_with(extent(8, 8), Format::Rgba8Unorm)
        .expect("target");
    let chain = device
        .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, extent(8, 8)).full_mips())
        .expect("mipped render target");
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::subresource(&chain, 0, 0),
                Color::new(0.0, 0.0, 1.0, 1.0),
            )])],
        })
        .expect("level 0");
    chain.generate_mips().expect("the rest of the chain");
    let mut texels = Vec::new();
    chain.read_back(3, 0, &mut texels).expect("last level");
    assert_eq!(texels, [0, 0, 255, 255]);
    assert_clean(&device);
}
