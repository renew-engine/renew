//! Frame cost of a large 2D scene: 50,000 y-sorted sprites over two
//! textures and a 512 x 512 tile layer, at 1920 x 1080. Ignored by
//! default (it measures, it does not check); run it in release:
//!
//! ```text
//! cargo test -p renew-render2d --release --test frame_cost -- --ignored --nocapture
//! ```

// Timing is the point of this file; the crate's clock ban protects
// engine code.
#![allow(clippy::disallowed_methods)]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::expect_used,
    clippy::panic,
    clippy::manual_range_contains,
    clippy::unnecessary_cast,
    reason = "test fixtures: small pixel coordinates and procedural art, and a failed fixture is a failed test"
)]

use std::time::Instant;

use renew_math::Vec2;
use renew_render2d::{
    Camera2d, LayerSort, Region, Renderer2d, Sprite, SpriteDraw, SpriteScene, TextureSource,
    TileAtlas, TileCell, TileLayer, TileLayerDesc,
};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame, FramePass, Target,
    Validation,
};

const SPRITES: u32 = 50_000;
const MAP: i32 = 512;
const FRAMES: u32 = 60;

fn extent(width: u32, height: u32) -> Extent {
    Extent { width, height }
}

fn solid_sheet(size: u32, seed: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let v = ((x / 16 + y / 16 + seed) % 4) as u8;
            out.extend_from_slice(&[60 + v * 40, 120 + v * 20, 200 - v * 30, 255]);
        }
    }
    out
}

#[test]
#[ignore = "measures frame cost; run explicitly in release"]
fn large_scene_frame_cost() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-render2d-frame-cost",
        validation: Validation::Off,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device: {error}"),
    };
    let (w, h) = (1920u32, 1080u32);
    let viewport = Vec2::new(w as f32, h as f32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let a = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(256, 256), &solid_sheet(256, 0)),
        )
        .expect("texture a");
    let b = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(256, 256), &solid_sheet(256, 1)),
        )
        .expect("texture b");
    let mut both = solid_sheet(256, 0);
    both.extend(solid_sheet(256, 1));
    let array = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(256, 256), &both).layers(2),
        )
        .expect("array");
    let tiles = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(256, 256), &solid_sheet(256, 2)),
        )
        .expect("tiles");

    // The tile layer: 512 x 512 cells of 16 units, 32-cell chunks.
    let mut atlas = TileAtlas::new(tiles);
    atlas.push_grid([0, 0], [16, 16], 16, 16, [0, 0]);
    atlas
        .animate(3, &[(3, 0.2), (4, 0.2), (5, 0.2)])
        .expect("animation");
    let mut layer = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("layer");
    let chunk = 32usize;
    let mut cells = vec![TileCell::EMPTY; chunk * chunk];
    for cy in 0..MAP / 32 {
        for cx in 0..MAP / 32 {
            for (i, cell) in cells.iter_mut().enumerate() {
                let t = (i as u32 * 7 + (cx * 13 + cy * 5) as u32) % 256;
                *cell = TileCell::new(t).unwrap();
            }
            layer.set_chunk([cx, cy], &cells).expect("chunk");
        }
    }
    let camera = Camera2d::new(Vec2::new(4096.0, 4096.0));
    // A loading screen: every chunk at once.
    layer.set_rebuild_budget(None);
    let build = Instant::now();
    let stats = layer
        .prepare(&device, &renderer, &camera, viewport, 0.0, None)
        .expect("first prepare");
    let build_ms = build.elapsed().as_secs_f64() * 1e3;
    eprintln!(
        "tile layer: {} chunks built in {build_ms:.1} ms ({} visible, {} tiles drawn)",
        stats.rebuilt, stats.visible, stats.tiles
    );

    // The sprites, scattered over the view around the camera.
    let mut scene = SpriteScene::new(&device).expect("scene");
    scene.set_layer_sort(1, LayerSort::Y);
    let mut state = 0x9E37_79B9_u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let placements: Vec<(f32, f32, f32, u32)> = (0..SPRITES)
        .map(|_| {
            let x = 4096.0 - 960.0 + (next() % 1900) as f32;
            let y = 4096.0 - 540.0 + (next() % 1060) as f32;
            let turn = if next() % 4 == 0 {
                (next() % 100) as f32 / 100.0
            } else {
                0.0
            };
            (x, y, turn, next())
        })
        .collect();
    let separate = [SpriteDraw::new(a).layer(1), SpriteDraw::new(b).layer(1)];
    let layered = [
        SpriteDraw::new(array).layer(1),
        SpriteDraw::new(array).layer(1).array_layer(1),
    ];
    let clear = renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0);
    let color = [ColorTarget::clear(Target::Surface, clear)];
    let mut pixels = vec![0u8; target.byte_len()];
    for (name, draws) in [("two textures", separate), ("one two-layer array", layered)] {
        let mut push_total = 0.0;
        let mut prepare_total = 0.0;
        let mut tiles_total = 0.0;
        let mut frame_total = 0.0;
        let mut wall = Instant::now();
        for frame in 0..FRAMES + 5 {
            if frame == 5 {
                target.read_back_into(&mut pixels);
                wall = Instant::now();
            }
            let time = frame as f32 / 60.0;
            let t0 = Instant::now();
            scene.begin(&camera, viewport);
            for (i, &(x, y, turn, r)) in placements.iter().enumerate() {
                let size = 16 + (r % 17);
                let sprite = Sprite::new(
                    Region {
                        x: (r % 8) * 28,
                        y: ((r >> 3) % 8) * 28,
                        width: size,
                        height: size,
                    },
                    x + (time * 30.0 + i as f32).sin() * 4.0,
                    y,
                )
                .rotation(turn);
                scene.push(&draws[(r >> 7) as usize % 2], &sprite);
            }
            let t1 = Instant::now();
            scene.prepare(&device, &renderer, None).expect("prepare");
            let t2 = Instant::now();
            layer
                .prepare(&device, &renderer, &camera, viewport, time, None)
                .expect("tiles");
            let t3 = Instant::now();
            let [l1, l2, l3] = layer.writes();
            target
                .render_frame(&Frame {
                    writes: &[scene.write(), l1, l2, l3],
                    passes: &[FramePass::new(&color)
                        .draws(layer.draws())
                        .draws(scene.draws())],
                })
                .expect("frame");
            let t4 = Instant::now();
            if frame >= 5 {
                push_total += (t1 - t0).as_secs_f64();
                prepare_total += (t2 - t1).as_secs_f64();
                tiles_total += (t3 - t2).as_secs_f64();
                frame_total += (t4 - t3).as_secs_f64();
            }
        }
        target.read_back_into(&mut pixels);
        let wall_ms = wall.elapsed().as_secs_f64() * 1e3;
        let n = f64::from(FRAMES);
        let stats = scene.stats();
        eprintln!(
            "{name}: {} sprites in {} batches; per frame: push {:.2} ms, prepare (sort + pack + batch) {:.2} ms,              tile prepare {:.3} ms ({} chunks, {} tiles), render_frame {:.2} ms; wall per frame incl. GPU {:.2} ms",
            stats.drawn,
            stats.batches,
            push_total / n * 1e3,
            prepare_total / n * 1e3,
            tiles_total / n * 1e3,
            layer.stats().visible,
            layer.stats().tiles,
            frame_total / n * 1e3,
            wall_ms / n,
        );
    }
    let n = f64::from(FRAMES);

    // Worst case for the tiles: the whole map on screen at once.
    let far = Camera2d::new(Vec2::new(4096.0, 4096.0)).with_zoom(1080.0 / 8192.0);
    let mut far_total = 0.0;
    let mut gather_total = 0.0;
    for frame in 0..FRAMES {
        let g = Instant::now();
        layer
            .prepare(
                &device,
                &renderer,
                &far,
                viewport,
                frame as f32 / 60.0,
                None,
            )
            .expect("tiles");
        gather_total += g.elapsed().as_secs_f64();
        if frame > 0 {
            assert_eq!(
                layer.instance_upload_bytes(),
                0,
                "an unchanged map was copied"
            );
        }
        let [l1, l2, l3] = layer.writes();
        let t = Instant::now();
        target
            .render_frame(&Frame {
                writes: &[l1, l2, l3],
                passes: &[FramePass::new(&color).draws(layer.draws())],
            })
            .expect("frame");
        far_total += t.elapsed().as_secs_f64();
    }
    eprintln!(
        "whole 512 x 512 map in view: {} chunks, {} tiles, prepare (gather) {:.2} ms, render_frame {:.2} ms",
        layer.stats().visible,
        layer.stats().tiles,
        gather_total / n * 1e3,
        far_total / n * 1e3
    );
    // One dirty chunk per frame: an edit's cost.
    let mut edit_total = 0.0;
    for frame in 0..FRAMES as i32 {
        layer.set_cell([frame * 3, frame * 2], TileCell::new(1).unwrap());
        let t = Instant::now();
        layer
            .prepare(&device, &renderer, &camera, viewport, 0.0, None)
            .expect("tiles");
        edit_total += t.elapsed().as_secs_f64();
    }
    eprintln!(
        "prepare with one dirty chunk: {:.3} ms",
        edit_total / n * 1e3
    );
    // The whole map dirty under the default budget: what one frame pays.
    layer.set_rebuild_budget(Some(renew_render2d::DEFAULT_REBUILD_BUDGET));
    for cy in 0..MAP / 32 {
        for cx in 0..MAP / 32 {
            layer.mark_dirty([cx, cy]);
        }
    }
    let t = Instant::now();
    let stats = layer
        .prepare(&device, &renderer, &camera, viewport, 0.0, None)
        .expect("tiles");
    eprintln!(
        "all 256 chunks dirty, default budget: {} rebuilt, {} pending, prepare {:.2} ms",
        stats.rebuilt,
        stats.pending,
        t.elapsed().as_secs_f64() * 1e3
    );

    // Shadow binning: 256 shadowed lights over 1000 occluder edges.
    let mut lighting = renew_render2d::Lighting2d::new(
        &device,
        &renderer,
        &renew_render2d::LightingDesc::new(extent(w, h)).max_shadow_lights(256),
    )
    .expect("lighting");
    let view = Camera2d::new(Vec2::new(960.0, 540.0));
    let mut bin_total = 0.0;
    for _ in 0..FRAMES {
        lighting.begin(renew_math::Color::rgb(0.1, 0.1, 0.1));
        for i in 0..256u32 {
            let p = Vec2::new(
                (i % 16) as f32 * 120.0 + 30.0,
                (i / 16) as f32 * 68.0 + 20.0,
            );
            lighting.push_light(
                &renew_render2d::Light2d::point(p, 150.0, renew_math::Color::WHITE).shadows(2.0),
            );
        }
        for i in 0..250u32 {
            let p = Vec2::new(
                (i % 25) as f32 * 76.0 + 10.0,
                (i / 25) as f32 * 108.0 + 30.0,
            );
            let square = renew_math::Rect::from_xywh(p.x, p.y, 12.0, 12.0).corners();
            lighting.push_occluder(&square, true, renew_render2d::OccluderCasting::AllEdges);
        }
        let t = Instant::now();
        let stats = lighting
            .prepare(&device, &view, viewport)
            .expect("lighting");
        bin_total += t.elapsed().as_secs_f64();
        assert_eq!(stats.shadowed, 256);
    }
    eprintln!(
        "256 shadowed lights, 1000 edges: lighting prepare {:.3} ms ({} edge instances)",
        bin_total / n * 1e3,
        lighting.stats().shadow_edges
    );
}
