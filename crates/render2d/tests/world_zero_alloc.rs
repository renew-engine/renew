//! The world path's steady state allocates nothing: a frame of sorted
//! sprites, an animated tile layer and shadowed lights, recorded,
//! prepared, rendered and read back, after warm-up, performs no heap
//! allocation through the Rust global allocator.
//!
//! One test in this file: the counting allocator is process-wide.

#![allow(
    clippy::cast_precision_loss,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "a test fixture; a failed fixture is a failed test"
)]

use renew_math::{Color, Rect, Vec2};
use renew_memory::{CountingAllocator, counters};
use renew_render2d::{
    Camera2d, LayerSort, Light2d, Lighting2d, LightingDesc, OccluderCasting, Region, Renderer2d,
    Sprite, SpriteDraw, SpriteScene, TextureSource, TileAtlas, TileCell, TileLayer, TileLayerDesc,
};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame, FramePass, Target,
    Validation,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn a_steady_world_frame_allocates_nothing() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-render2d-world-zero-alloc",
        validation: Validation::Off,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device: {error}"),
    };
    let size = Extent {
        width: 128,
        height: 96,
    };
    let viewport = Vec2::new(128.0, 96.0);
    let mut target = device
        .create_offscreen_target_with(size, Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let white = vec![255u8; 32 * 32 * 4];
    let texture = renderer
        .add_texture(
            &device,
            &TextureSource::new(
                Extent {
                    width: 32,
                    height: 32,
                },
                &white,
            ),
        )
        .expect("texture");
    let mut atlas = TileAtlas::new(texture);
    atlas.push_grid([0, 0], [8, 8], 4, 4, [0, 0]);
    atlas
        .animate(0, &[(1, 0.05), (2, 0.05)])
        .expect("animation");
    let mut tiles = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(8.0, 8.0)),
    )
    .expect("tiles");
    tiles.set_lit(true);
    for y in 0..12 {
        for x in 0..16 {
            tiles.set_cell(
                [x, y],
                TileCell::new(((x + y) % 4).unsigned_abs()).expect("cell"),
            );
        }
    }
    let mut lighting =
        Lighting2d::new(&device, &renderer, &LightingDesc::new(size)).expect("lighting");
    let mut scene = SpriteScene::new(&device).expect("scene");
    scene.set_layer_sort(1, LayerSort::Y);
    let camera = Camera2d::new(viewport * 0.5);
    let draw = SpriteDraw::new(texture).layer(1).lit(true);
    let color = [ColorTarget::clear(
        Target::Surface,
        renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
    )];
    let mut pixels = vec![0u8; target.byte_len()];
    let occluder = Rect::from_xywh(70.0, 40.0, 12.0, 12.0).corners();

    let mut frame = |index: usize, pixels: &mut Vec<u8>| {
        let t = index as f32 / 60.0;
        scene.begin(&camera, viewport);
        for i in 0..200 {
            let x = (i % 20) as f32 * 6.0 + t.sin() * 3.0;
            let y = (i / 20) as f32 * 9.0;
            scene.push(
                &draw,
                &Sprite::new(
                    Region {
                        x: 0,
                        y: 0,
                        width: 4,
                        height: 4,
                    },
                    x,
                    y,
                )
                .tint([0.6, 0.4, 0.3, 1.0]),
            );
        }
        lighting.begin(Color::rgb(0.1, 0.1, 0.1));
        lighting.push_light(
            &Light2d::point(Vec2::new(40.0 + t.cos() * 10.0, 48.0), 90.0, Color::WHITE)
                .shadows(2.0),
        );
        lighting.push_occluder(&occluder, true, OccluderCasting::BackEdges);
        scene
            .prepare(&device, &renderer, Some(&lighting))
            .expect("scene");
        tiles
            .prepare(&device, &renderer, &camera, viewport, t, Some(&lighting))
            .expect("tiles");
        lighting
            .prepare(&device, &camera, viewport)
            .expect("lighting");
        let [lights, edges] = lighting.writes();
        let [block, frames, instances] = tiles.writes();
        target
            .render_frame(&Frame {
                writes: &[scene.write(), lights, edges, block, frames, instances],
                passes: &[
                    lighting
                        .normal_pass()
                        .draws(tiles.normal_draws())
                        .draws(scene.normal_draws()),
                    lighting.shadow_pass(),
                    lighting.light_pass(),
                    FramePass::new(&color)
                        .draws(tiles.draws())
                        .draws(scene.draws()),
                ],
            })
            .expect("frame");
        target.read_back_into(pixels);
    };
    let live = |pixels: &[u8]| pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 40);

    for index in 0..3 {
        frame(index, &mut pixels);
    }
    assert!(live(&pixels), "the warm-up frames drew something");
    let mut run = 3;
    let verdict = counters::quiet_window(5, || {
        for _ in 0..16 {
            frame(run, &mut pixels);
            run += 1;
        }
    });
    assert!(live(&pixels), "the measured frames drew something");
    if let Err(activity) = verdict {
        panic!("a steady world frame allocated in every window (last: {activity})");
    }
}
