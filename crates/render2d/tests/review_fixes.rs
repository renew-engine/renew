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
