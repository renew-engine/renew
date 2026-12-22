//! Regressions for the world path's review findings: each test failed
//! on the code the review read and passes on the fix. Device tests skip
//! without a Vulkan runtime.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::expect_used,
    clippy::panic,
    clippy::many_single_char_names,
    reason = "test fixtures: small pixel coordinates, and a failed fixture is a failed test"
)]

use renew_math::{Color, Vec2};
use renew_render2d::{
    Camera2d, Light2d, Lighting2d, LightingDesc, OccluderCasting, Region, Renderer2d, Sprite,
    SpriteDraw, SpriteScene, SubRegion, TextureId, TextureSource, TileAtlas, TileCell, TileLayer,
    TileLayerDesc,
};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, Extent, Filter, Format, Frame, FramePass,
    OffscreenTarget, Target, Validation,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-render2d-review-fixes",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => {
            // With the layer's path set, a silent fallback would make
            // every validation check below vacuous.
            if std::env::var_os("VK_LAYER_PATH").is_some() {
                assert!(
                    device.validation_active(),
                    "the validation layer did not load"
                );
            }
            Some(device)
        }
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            None
        }
        Err(error) => panic!("device bring-up: {error}"),
    }
}

fn assert_clean(device: &Device) {
    let report = device.validation_report();
    assert_eq!(
        report.errors, 0,
        "validation errors: {:?}",
        report.first_messages
    );
}

fn extent(width: u32, height: u32) -> Extent {
    Extent { width, height }
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn paint(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            out.extend_from_slice(&f(x, y));
        }
    }
    out
}

/// A 48 x 32 sheet: a blue 16 x 16 tile at (0, 0), a red 32 x 32 tile at
/// (16, 0).
fn two_tiles(device: &Device, renderer: &mut Renderer2d) -> TextureId {
    let bytes = paint(48, 32, |x, y| {
        if x < 16 && y < 16 {
            [0, 0, 255, 255]
        } else if x >= 16 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    renderer
        .add_texture(device, &TextureSource::new(extent(48, 32), &bytes))
        .expect("sheet")
}

const BLUE: SubRegion = SubRegion {
    x: 0.0,
    y: 0.0,
    width: 16.0,
    height: 16.0,
};
const RED: SubRegion = SubRegion {
    x: 16.0,
    y: 0.0,
    width: 32.0,
    height: 32.0,
};

/// Render `layer` alone, a 64 x 64 view of world (0..64, 0..64).
fn render_layer(
    device: &Device,
    renderer: &Renderer2d,
    target: &mut OffscreenTarget,
    layer: &mut TileLayer,
) -> Vec<u8> {
    let viewport = Vec2::new(64.0, 64.0);
    let camera = Camera2d::new(Vec2::new(32.0, 32.0));
    layer
        .prepare(device, renderer, &camera, viewport, 0.0, None)
        .expect("prepare");
    let [a, b, c] = layer.writes();
    let color = [ColorTarget::clear(
        Target::Surface,
        renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
    )];
    target
        .render_frame(&Frame {
            writes: &[a, b, c],
            passes: &[FramePass::new(&color).draws(layer.draws())],
        })
        .expect("frame");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
}

/// M1, growing: a cell naming a tile the atlas gains later shows once
/// the atlas has it.
#[test]
fn growing_the_atlas_shows_cells_that_named_missing_tiles() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    layer.set_cell([0, 1], TileCell::new(1).unwrap());
    render_layer(&device, &renderer, &mut target, &mut layer);
    assert_eq!(layer.stats().invalid, 1);
    layer.atlas_mut().push(RED, 0);
    let pixels = render_layer(&device, &renderer, &mut target, &mut layer);
    assert_eq!(layer.stats().invalid, 0, "{:?}", layer.stats());
    assert_eq!(pixel(&pixels, 64, 8, 8)[0], 255, "the red tile now shows");
    assert_clean(&device);
}

/// M1, shrinking: cells naming tiles the new atlas lacks are skipped,
/// counted, and never read past the table.
#[test]
fn replacing_the_atlas_with_fewer_tiles_skips_the_missing_ones() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    atlas.push(BLUE, 0);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    for y in 0..2 {
        for x in 0..2 {
            layer.set_cell([x, y], TileCell::new(1).unwrap());
        }
    }
    render_layer(&device, &renderer, &mut target, &mut layer);
    assert_eq!(layer.stats().tiles, 4);
    let mut smaller = TileAtlas::new(sheet);
    smaller.push(RED, 0);
    *layer.atlas_mut() = smaller;
    let pixels = render_layer(&device, &renderer, &mut target, &mut layer);
    let stats = layer.stats();
    assert_eq!((stats.tiles, stats.invalid), (0, 4), "{stats:?}");
    assert_eq!(pixel(&pixels, 64, 8, 8), [0, 0, 0, 255]);
    assert_clean(&device);
}

/// M2: a tile larger than its cell overlaps its neighbours in row-major
/// order whatever the chunk size.
#[test]
fn oversized_tiles_overlap_the_same_at_any_chunk_size() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut pictures = Vec::new();
    for chunk in [32, 2, 1, 3] {
        let mut atlas = TileAtlas::new(sheet);
        atlas.push(BLUE, 0);
        atlas.push(RED, 0);
        let mut layer = TileLayer::new(
            &device,
            &renderer,
            atlas,
            TileLayerDesc::new(Vec2::new(16.0, 16.0)).chunk_size(chunk),
        )
        .expect("layer");
        // The 2 x 2 red tile stands on cell (1, 1) and reaches up into
        // row 0 and right into column 2, over the blue tile at (2, 0).
        layer.set_cell([1, 1], TileCell::new(1).unwrap());
        layer.set_cell([2, 0], TileCell::new(0).unwrap());
        layer.set_cell([3, 1], TileCell::new(0).unwrap());
        pictures.push(render_layer(&device, &renderer, &mut target, &mut layer));
    }
    assert_eq!(
        pixel(&pictures[0], 64, 40, 8),
        [255, 0, 0, 255],
        "row-major: the tree covers"
    );
    for (i, picture) in pictures.iter().enumerate().skip(1) {
        assert!(picture == &pictures[0], "chunking {i} changed the picture");
    }
    assert_clean(&device);
}

/// M3: one prepare rebuilds at most its budget of chunks, the ones in
/// view first, and later prepares finish the rest.
#[test]
fn chunk_builds_are_budgeted_and_build_what_is_in_view_first() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)).chunk_size(4),
    )
    .expect("layer");
    // 100 x 100 chunks of 4 x 4, the view seeing the first one only.
    for cy in 0..100 {
        for cx in 0..100 {
            layer.set_cell([cx * 4 + 3, cy * 4 + 3], TileCell::new(0).unwrap());
        }
    }
    layer.set_cell([0, 0], TileCell::new(0).unwrap());
    let pixels = render_layer(&device, &renderer, &mut target, &mut layer);
    let stats = layer.stats();
    assert!(
        stats.rebuilt <= 64,
        "a prepare stays inside its budget: {stats:?}"
    );
    assert_eq!(
        pixel(&pixels, 64, 8, 8)[2],
        255,
        "the chunk in view was built first"
    );
    assert_eq!(stats.pending, 10_000 - stats.rebuilt, "{stats:?}");
    let mut frames = 1;
    while layer.stats().pending > 0 {
        render_layer(&device, &renderer, &mut target, &mut layer);
        frames += 1;
        assert!(frames < 1000);
    }
    assert_eq!(layer.stats().chunks, 10_000);
    assert_clean(&device);
}

/// Minor 1: a layer whose texture was removed draws nothing.
#[test]
fn a_removed_atlas_texture_draws_nothing() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    layer.set_cell([0, 0], TileCell::new(0).unwrap());
    render_layer(&device, &renderer, &mut target, &mut layer);
    assert!(!layer.draws().is_empty());
    renderer.remove_texture(sheet);
    let camera = Camera2d::new(Vec2::new(32.0, 32.0));
    assert!(
        layer
            .prepare(
                &device,
                &renderer,
                &camera,
                Vec2::new(64.0, 64.0),
                0.0,
                None
            )
            .is_err()
    );
    assert!(layer.draws().is_empty(), "the last frame's draws are gone");
    assert!(layer.normal_draws().is_empty());
}

/// Minor 2: caller input at the edges of the integers neither panics
/// nor wraps.
#[test]
fn extreme_inputs_are_refused_or_clamped_not_panics() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    atlas.push_grid([u32::MAX - 10, 0], [16, 16], 4, 1, [0, 0]);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    layer.set_cell([i32::MAX, i32::MAX], TileCell::new(0).unwrap());
    layer.set_cell([i32::MIN, i32::MIN], TileCell::new(0).unwrap());
    let camera = Camera2d::new(Vec2::new(32.0, 32.0));
    layer
        .prepare(
            &device,
            &renderer,
            &camera,
            Vec2::new(64.0, 64.0),
            0.0,
            None,
        )
        .expect("prepare at the integer edges");
    let huge = TextureSource::new(extent(u32::MAX, u32::MAX), &[]);
    assert!(renderer.add_texture(&device, &huge).is_err());
    let lighting = Lighting2d::new(
        &device,
        &renderer,
        &LightingDesc::new(extent(64, 64))
            .shadow_resolution(u32::MAX)
            .max_shadow_lights(u32::MAX),
    );
    if let Ok(lighting) = lighting {
        let desc = lighting.desc();
        assert!(desc.shadow_resolution * 4 <= device.limits().max_image_dimension);
        assert!(desc.max_shadow_lights <= device.limits().max_image_dimension);
    }
}

/// Minor 4: replacing a mipmapped texture's texels updates what a
/// zoomed-out camera sees too.
#[test]
fn updating_a_mipmapped_texture_updates_its_mips() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let red = paint(64, 64, |_, _| [255, 0, 0, 255]);
    let blue = paint(64, 64, |_, _| [0, 0, 255, 255]);
    let texture = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(64, 64), &red)
                .filter(Filter::Linear)
                .mipmaps(true),
        )
        .expect("texture");
    renderer
        .update_texture(texture, 0, [0, 0, 64, 64], &blue)
        .expect("update");
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let mut scene = SpriteScene::new(&device).expect("scene");
    // 64 texels into 8 pixels: mip level 3.
    scene.begin(&Camera2d::new(Vec2::new(32.0, 32.0)), Vec2::new(64.0, 64.0));
    scene.push(
        &SpriteDraw::new(texture),
        &Sprite::new(
            Region {
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            },
            0.0,
            0.0,
        )
        .size(8.0, 8.0),
    );
    scene.prepare(&device, &renderer, None).expect("prepare");
    let color = [ColorTarget::clear(
        Target::Surface,
        renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
    )];
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[FramePass::new(&color).draws(scene.draws())],
        })
        .expect("frame");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let p = pixel(&pixels, 64, 4, 4);
    assert!(
        p[2] > 200 && p[0] < 40,
        "the far texture is the new blue: {p:?}"
    );
    assert_clean(&device);
}

/// Minor 5: linear filtering of straight-alpha art never darkens what
/// it fades over.
#[test]
fn linear_filtering_leaves_no_dark_fringe() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    // A white bar on transparent black texels.
    let bar = paint(16, 16, |x, _| {
        if (6..10).contains(&x) {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let texture = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(16, 16), &bar).filter(Filter::Linear),
        )
        .expect("texture");
    let mut target = device
        .create_offscreen_target_with(extent(128, 16), Format::Rgba8Srgb)
        .expect("target");
    let mut scene = SpriteScene::new(&device).expect("scene");
    scene.begin(&Camera2d::new(Vec2::new(64.0, 8.0)), Vec2::new(128.0, 16.0));
    scene.push(
        &SpriteDraw::new(texture),
        &Sprite::new(
            Region {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
            0.0,
            0.0,
        )
        .size(128.0, 16.0),
    );
    scene.prepare(&device, &renderer, None).expect("prepare");
    let grey = renew_rhi::srgb::decode(188);
    let color = [ColorTarget::clear(
        Target::Surface,
        renew_rhi::Color::new(grey, grey, grey, 1.0),
    )];
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[FramePass::new(&color).draws(scene.draws())],
        })
        .expect("frame");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let darkest = (0..128)
        .map(|x| pixel(&pixels, 128, x, 8)[0])
        .min()
        .unwrap();
    assert!(
        darkest >= 187,
        "the fade dips to {darkest} below the grey 188"
    );
    assert_clean(&device);
}

/// Minor 6: when more lights want shadows than there are rows, the ones
/// that matter most get them, whatever the push order.
#[test]
fn shadow_rows_go_to_the_lights_that_matter_most() {
    let Some(device) = device() else { return };
    let renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let mut lighting = Lighting2d::new(
        &device,
        &renderer,
        &LightingDesc::new(extent(128, 128))
            .max_shadow_lights(1)
            .shadow_resolution(128),
    )
    .expect("lighting");
    let mut target = device
        .create_offscreen_target_with(extent(128, 128), Format::Rgba8Srgb)
        .expect("target");
    let camera = Camera2d::new(Vec2::new(64.0, 64.0));
    lighting.begin(Color::rgb(0.0, 0.0, 0.0));
    // A small light in a corner, pushed first, then the big one.
    lighting.push_light(&Light2d::point(Vec2::new(4.0, 4.0), 6.0, Color::WHITE).shadows(0.0));
    lighting.push_light(
        &Light2d::point(Vec2::new(64.0, 64.0), 120.0, Color::WHITE)
            .falloff(0.0)
            .shadows(0.0),
    );
    lighting.push_occluder(
        &[Vec2::new(90.0, 40.0), Vec2::new(90.0, 88.0)],
        false,
        OccluderCasting::AllEdges,
    );
    lighting
        .prepare(&device, &camera, Vec2::new(128.0, 128.0))
        .expect("prepare");
    let [a, b] = lighting.writes();
    target
        .render_frame(&Frame {
            writes: &[a, b],
            passes: &[
                lighting.normal_pass(),
                lighting.shadow_pass(),
                lighting.light_pass(),
            ],
        })
        .expect("frame");
    let mut light = Vec::new();
    lighting
        .light_image()
        .read_back(0, 0, &mut light)
        .expect("readback");
    let red = |x: usize, y: usize| {
        let i = (y * 128 + x) * 8;
        renew_math::f16_to_f32(u16::from_ne_bytes([light[i], light[i + 1]]))
    };
    let behind = red(110, 64);
    let open = red(18, 64);
    assert!(
        behind < 0.1 && open > 0.9,
        "behind the wall {behind}, in the open {open}"
    );
    assert_clean(&device);
}

/// Minor 9: erasing a cell in a chunk that does not exist creates
/// nothing.
#[test]
fn erasing_where_nothing_is_creates_no_chunk() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut atlas = TileAtlas::new(sheet);
    atlas.push(BLUE, 0);
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    for i in 0..50 {
        layer.set_cell([i * 1000, 0], TileCell::EMPTY);
    }
    let camera = Camera2d::new(Vec2::new(32.0, 32.0));
    let stats = layer
        .prepare(
            &device,
            &renderer,
            &camera,
            Vec2::new(64.0, 64.0),
            0.0,
            None,
        )
        .expect("prepare");
    assert_eq!(stats.rebuilt, 0, "{stats:?}");
}

/// Minor 11: the soft-shadow filter runs around the shadow-map row's
/// seam as it runs across any other quadrant boundary.
#[test]
fn soft_shadows_are_the_same_across_the_row_seam() {
    let Some(device) = device() else { return };
    let renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let mut target = device
        .create_offscreen_target_with(extent(256, 256), Format::Rgba8Srgb)
        .expect("target");
    let camera = Camera2d::new(Vec2::ZERO);
    let viewport = Vec2::new(256.0, 256.0);
    let at = |degrees: f32, r: f32| {
        let t = degrees.to_radians();
        Vec2::new(t.cos() * r, t.sin() * r)
    };
    let turn = |p: Vec2| Vec2::new(-p.y, p.x);
    let mut values = Vec::new();
    // An occluder ending exactly on the -45 degree seam (the row's ends),
    // then the same scene turned a quarter, ending on the +45 degree
    // boundary in the middle of the row.
    for turned in [false, true] {
        let mut lighting = Lighting2d::new(
            &device,
            &renderer,
            &LightingDesc::new(extent(256, 256)).shadow_resolution(64),
        )
        .expect("lighting");
        lighting.begin(Color::rgb(0.0, 0.0, 0.0));
        lighting.push_light(
            &Light2d::point(Vec2::ZERO, 120.0, Color::WHITE)
                .falloff(0.0)
                .shadows(8.0),
        );
        let (a, b) = (at(290.0, 40.0), at(315.0, 40.0));
        let (a, b) = if turned { (turn(a), turn(b)) } else { (a, b) };
        lighting.push_occluder(&[a, b], false, OccluderCasting::AllEdges);
        lighting
            .prepare(&device, &camera, viewport)
            .expect("prepare");
        let [w1, w2] = lighting.writes();
        target
            .render_frame(&Frame {
                writes: &[w1, w2],
                passes: &[
                    lighting.normal_pass(),
                    lighting.shadow_pass(),
                    lighting.light_pass(),
                ],
            })
            .expect("frame");
        let mut light = Vec::new();
        lighting
            .light_image()
            .read_back(0, 0, &mut light)
            .expect("readback");
        let probe = at(318.0, 80.0);
        let probe = if turned { turn(probe) } else { probe };
        let (x, y) = ((probe.x + 128.0) as usize, (probe.y + 128.0) as usize);
        let i = (y * 256 + x) * 8;
        values.push(renew_math::f16_to_f32(u16::from_ne_bytes([
            light[i],
            light[i + 1],
        ])));
    }
    assert!(
        values[1] < 0.95,
        "the probe sits in the penumbra: {values:?}"
    );
    assert!(
        (values[0] - values[1]).abs() < 0.1,
        "seam {} vs middle {}",
        values[0],
        values[1]
    );
    assert_clean(&device);
}

/// Changing a cell changes only its bytes on the device. Preparing
/// several times, hiding, erasing and a busy queue all keep draw order.
#[test]
fn visible_tiles_stay_resident_until_their_bytes_change() {
    use renew_render2d::BlendMode;
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = two_tiles(&device, &mut renderer);
    let mut target = device
        .create_offscreen_target_with(extent(64, 64), Format::Rgba8Srgb)
        .expect("target");
    let atlas = TileAtlas::new(sheet);
    assert!(atlas.is_empty());
    let desc = TileLayerDesc::new(Vec2::splat(16.0))
        .chunk_size(2)
        .texel_scale(1.0)
        .tile_offset(Vec2::ZERO);
    let mut layer = TileLayer::new(&device, &renderer, atlas, desc).expect("layer");
    assert_eq!(layer.atlas().texture(), sheet);
    assert_eq!(layer.desc(), desc);
    assert!(layer.atlas_mut().animate(0, &[(0, 1.0)]).is_err());
    for _ in 0..5 {
        layer.atlas_mut().push(BLUE, 0);
    }
    layer.atlas_mut().push(RED, 0);
    for i in 0..5 {
        layer.atlas_mut().animate(i, &[(i, 1.0)]).unwrap();
    }
    assert_eq!(layer.atlas().frame_at(100, 1.0), 100);
    layer.set_rebuild_budget(None);
    let blue = TileCell::new(0).unwrap();
    let red = TileCell::new(5).unwrap();
    assert!(layer.set_chunk([0, 0], &[blue; 3]).is_err());
    layer.set_chunk([0, 0], &[red; 4]).unwrap();
    layer.set_chunk([0, 0], &[blue; 4]).unwrap();
    assert_eq!(layer.cell([1, 1]), blue);
    assert_eq!(layer.cell([-1, 1]), TileCell::EMPTY);
    layer.set_chunk([i32::MAX, 0], &[blue; 4]).unwrap();
    layer.set_tint([1.0; 4]);
    layer.set_blend(BlendMode::Alpha);
    layer.set_pixel_snap(true);
    layer.set_view_rect(Some(renew_math::Rect::from_min_max(
        Vec2::ZERO,
        Vec2::splat(64.0),
    )));
    let mut render = |layer: &mut TileLayer| render_layer(&device, &renderer, &mut target, layer);
    let first = render(&mut layer);
    assert_eq!(pixel(&first, 64, 8, 8), [0, 0, 255, 255]);
    assert_eq!(layer.instance_upload_bytes(), 48);
    assert_eq!(render(&mut layer), first);
    assert_eq!(layer.instance_upload_bytes(), 0);
    layer.set_cell([0, 0], blue);
    layer.mark_dirty([17, 18]);
    assert_eq!(render(&mut layer), first);
    assert_eq!(layer.stats().rebuilt, 0);
    layer.mark_dirty([0, 0]);
    assert_eq!(render(&mut layer), first);
    assert_eq!(layer.instance_upload_bytes(), 0);
    layer.set_cell([1, 1], red);
    assert_eq!(pixel(&render(&mut layer), 64, 24, 24), [255, 0, 0, 255]);
    assert_eq!(layer.instance_upload_bytes(), 1);
    layer.set_visible(false);
    layer.set_cell([1, 1], blue);
    assert_eq!(pixel(&render(&mut layer), 64, 24, 24), [0, 0, 0, 255]);
    layer.set_visible(true);
    assert_eq!(render(&mut layer), first);
    assert_eq!(layer.instance_upload_bytes(), 1);
    let busy = device
        .create_static_buffer_deferred(&vec![0; 32 * 1024 * 1024])
        .unwrap();
    drop(busy);
    // A brand new layer also streams when no initial upload will fit.
    let mut second = TileLayer::new(&device, &renderer, layer.atlas().clone(), desc).unwrap();
    second.set_cell([0, 0], blue);
    second
        .prepare(
            &device,
            &renderer,
            &Camera2d::new(Vec2::ZERO),
            Vec2::splat(64.0),
            0.0,
            None,
        )
        .unwrap();
    assert_eq!(second.instance_upload_bytes(), 12);
    layer.set_cell([1, 1], red);
    assert_eq!(pixel(&render(&mut layer), 64, 24, 24), [255, 0, 0, 255]);
    assert_eq!(layer.instance_upload_bytes(), 48);
    assert_eq!(pixel(&render(&mut layer), 64, 24, 24), [255, 0, 0, 255]);
    assert_eq!(layer.instance_upload_bytes(), 1);
    layer.remove_chunk([0, 0]);
    assert_eq!(pixel(&render(&mut layer), 64, 24, 24), [0, 0, 0, 255]);
    assert!(format!("{layer:?}").contains("chunks: 1"));
    assert_clean(&device);
}

#[test]
fn replacing_a_texture_never_retargets_queued_sprites() {
    use renew_render2d::{LayerSort, MAX_VIEWS, Render2dError};
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).unwrap();
    assert_eq!(renderer.format(), Format::Rgba8Srgb);
    let texels = [255; 16];
    let normals = [128, 128, 255, 255].repeat(4);
    let raw = TextureSource::new(extent(2, 2), &texels);
    assert!(matches!(
        renderer.add_texture(&device, &TextureSource::new(extent(2, 2), &[])),
        Err(Render2dError::TextureBytes {
            expected: 16,
            actual: 0
        })
    ));
    assert!(matches!(
        renderer.add_texture(&device, &raw.normal_map(&[0])),
        Err(Render2dError::TextureBytes {
            expected: 16,
            actual: 1
        })
    ));
    let old = renderer
        .add_texture(
            &device,
            &raw.normal_map(&normals).mipmaps(true).dilate(false),
        )
        .unwrap();
    assert_eq!(renderer.has_normal_map(old), Some(true));
    assert_eq!(renderer.texture_extent(old), Some(extent(2, 2)));
    assert_eq!(renderer.texture_layers(old), Some(1));
    let mut scene = SpriteScene::new(&device).unwrap();
    let camera = Camera2d::new(Vec2::ZERO);
    let view = Vec2::splat(32.0);
    scene.begin(&camera, view);
    let secondary = scene.add_view(&camera).unwrap();
    for _ in 2..MAX_VIEWS {
        assert!(scene.add_view(&camera).is_some());
    }
    assert!(scene.add_view(&camera).is_none());
    scene.begin(&camera, view);
    scene.set_layer_sort(0, LayerSort::default());
    scene.set_layer_sort(0, LayerSort::Depth);
    scene.set_pixel_snap(true);
    let sprite = Sprite::new(
        Region {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        },
        0.0,
        0.0,
    );
    let draw = SpriteDraw::new(old).depth(0.5);
    assert_eq!(draw.texture(), old);
    scene.push(&draw.view(secondary), &sprite);
    assert!(scene.is_empty());
    scene.push(&draw, &sprite);
    assert_eq!(scene.viewport(), view);
    assert_eq!(scene.len(), 1);
    renderer.remove_texture(old);
    renderer.remove_texture(old);
    let new = renderer.add_texture(&device, &raw).unwrap();
    assert_ne!(new, old);
    assert_eq!(renderer.texture_extent(old), None);
    assert_eq!(renderer.has_normal_map(new), Some(false));
    assert!(renderer.update_texture(new, 0, [0, 0, 1, 1], &[]).is_err());
    assert!(
        renderer
            .update_texture(new, 0, [0, 0, u32::MAX, u32::MAX], &[])
            .is_err()
    );
    renderer
        .update_texture(new, 0, [0, 0, 1, 1], &[255; 4])
        .unwrap();
    scene.push(&SpriteDraw::new(new), &sprite);
    for _ in 0..2 {
        scene.prepare(&device, &renderer, None).unwrap();
        assert_eq!((scene.stats().skipped, scene.stats().drawn), (2, 1));
    }
    assert!(format!("{renderer:?}").contains("textures: 1"));
    assert!(format!("{scene:?}").contains("sprites: 2"));
    assert_clean(&device);
}

#[test]
fn preparing_twice_preserves_sorted_indices_and_push_order() {
    let Some(device) = device() else { return };
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).unwrap();
    let mut scene = SpriteScene::new(&device).unwrap();
    let source = TextureSource::new(extent(2, 2), &[255; 16]);
    let a = renderer.add_texture(&device, &source).unwrap();
    let b = renderer.add_texture(&device, &source).unwrap();
    let sprite = Sprite::new(
        Region {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        },
        0.0,
        0.0,
    );
    scene.begin(&Camera2d::new(Vec2::ZERO), Vec2::splat(32.0));
    for (texture, order) in [(a, 1), (b, 0), (a, 2)] {
        scene.push(&SpriteDraw::new(texture).order(order), &sprite);
    }
    for _ in 0..2 {
        scene.prepare(&device, &renderer, None).unwrap();
        assert_eq!(scene.stats().batches, 2, "B A A");
    }
    scene.push(&SpriteDraw::new(b).order(1), &sprite);
    scene.prepare(&device, &renderer, None).unwrap();
    assert_eq!(scene.stats().batches, 4, "B A B A");
    assert_clean(&device);
}

#[test]
fn resized_lighting_bins_nearby_edges_and_culls_distant_lights() {
    let Some(device) = device() else { return };
    let renderer = Renderer2d::new(&device, Format::Rgba8Srgb).unwrap();
    let mut lighting = Lighting2d::new(
        &device,
        &renderer,
        &LightingDesc::new(extent(16, 16)).max_shadow_lights(3),
    )
    .unwrap();
    let shadow_extent = lighting.shadow_map().extent();
    lighting.resize(&device, extent(0, 0)).unwrap();
    assert_eq!(lighting.normal_image().extent(), extent(1, 1));
    lighting.resize(&device, extent(128, 128)).unwrap();
    assert_eq!(lighting.light_image().extent(), extent(128, 128));
    assert_eq!(lighting.shadow_map().extent(), shadow_extent);
    lighting.begin(Color::WHITE);
    lighting.push_light(
        &Light2d::spot(Vec2::ZERO, 10.0, Color::WHITE, Vec2::X, 1.0)
            .inner_radius(1.0)
            .cone(1.0, 0.5)
            .shadows(0.0)
            .shadow_strength(0.5),
    );
    lighting.push_light(&Light2d::point(Vec2::splat(200.0), 5.0, Color::WHITE));
    lighting.push_occluder(&[Vec2::X], false, OccluderCasting::AllEdges);
    for x in 1..=100 {
        lighting.push_occluder(
            &[Vec2::new(x as f32, -1.0), Vec2::new(x as f32, 1.0)],
            false,
            OccluderCasting::AllEdges,
        );
    }
    assert_eq!(lighting.counts(), (2, 100));
    lighting
        .prepare(&device, &Camera2d::new(Vec2::ZERO), Vec2::splat(128.0))
        .unwrap();
    let stats = lighting.stats();
    assert_eq!(
        (
            stats.lights,
            stats.culled,
            stats.shadowed,
            stats.shadow_edges
        ),
        (1, 1, 1, 9)
    );
    assert!(format!("{lighting:?}").contains("edges: 100"));
    lighting.begin(Color::WHITE);
    lighting
        .prepare(&device, &Camera2d::new(Vec2::ZERO), Vec2::splat(128.0))
        .unwrap();
    assert_eq!(lighting.stats().lights, 0);
    lighting.push_light(&Light2d::point(Vec2::ZERO, 10.0, Color::WHITE).shadows(0.0));
    lighting
        .prepare(&device, &Camera2d::new(Vec2::ZERO), Vec2::splat(128.0))
        .unwrap();
    assert_eq!(lighting.stats().shadowed, 1);
    assert_eq!(lighting.stats().shadow_edges, 0);
    assert_clean(&device);
}
