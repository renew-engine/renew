//! The world path on a real device: sorted and batched sprites over
//! several textures and a texture array, every blend mode, the camera,
//! normal-mapped lighting with shadows, and tile layers.
//!
//! Each test renders offscreen, checks the pixels that pin the
//! behaviour, and, when `RENDER2D_PICTURES` names a directory, writes
//! the picture there as a PNG for a person to look at. Without a Vulkan
//! runtime every test skips.

// Writing the optional pictures is the one filesystem access here.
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

use renew_math::{Color, Rect, Vec2};
use renew_render2d::{
    BlendMode, Camera2d, LayerSort, Light2d, Lighting2d, LightingDesc, OccluderCasting, Region,
    Renderer2d, Sprite, SpriteDraw, SpriteScene, TextureSource,
};
use renew_rhi::{
    BufferWrite, ColorTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame, FramePass,
    OffscreenTarget, Target, Validation, Wrap,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-render2d-world-tests",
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

/// Write `pixels` as a PNG named `name` under `RENDER2D_PICTURES`.
fn save(name: &str, width: u32, height: u32, pixels: &[u8]) {
    let Ok(dir) = std::env::var("RENDER2D_PICTURES") else {
        return;
    };
    let image = renew_image::Image::from_raw(
        width,
        height,
        renew_image::PixelFormat::Rgba8,
        true,
        pixels.to_vec(),
    )
    .expect("picture");
    let bytes = renew_image::encode_png(&image).expect("png");
    std::fs::create_dir_all(&dir).expect("picture directory");
    std::fs::write(std::path::Path::new(&dir).join(name), bytes).expect("write picture");
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

/// An RGBA8 image from a function of the texel.
fn paint(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            out.extend_from_slice(&f(x, y));
        }
    }
    out
}

/// A tangent-space normal map (+Y up) from a height function.
fn normals_from_height(
    width: u32,
    height: u32,
    strength: f32,
    h: impl Fn(f32, f32) -> f32,
) -> Vec<u8> {
    paint(width, height, |x, y| {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let dx = (h(fx + 0.5, fy) - h(fx - 0.5, fy)) * strength;
        let dy = (h(fx, fy + 0.5) - h(fx, fy - 0.5)) * strength;
        // y down in the texture, +Y up in the map.
        let n = [-dx, dy, 1.0];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        let enc = |v: f32| ((v / len * 0.5 + 0.5) * 255.0).round() as u8;
        [enc(n[0]), enc(n[1]), enc(n[2]), 255]
    })
}

/// A 64 x 64 atlas: a ball, a soft glow, a crate, and a tree, each in a
/// 32 x 32 cell with transparent gutters.
fn atlas() -> Vec<u8> {
    paint(64, 64, |x, y| {
        let (cx, cy) = (x % 32, y % 32);
        let (fx, fy) = (cx as f32 - 15.5, cy as f32 - 15.5);
        let r = (fx * fx + fy * fy).sqrt();
        match (x / 32, y / 32) {
            (0, 0) => {
                if r < 13.0 {
                    let shade = (200.0 - r * 6.0) as u8;
                    [shade, 60, 40, 255]
                } else if r < 15.0 {
                    [30, 10, 10, 255]
                } else {
                    [0, 0, 0, 0]
                }
            }
            (1, 0) => {
                let a = (1.0 - r / 15.5).clamp(0.0, 1.0);
                [255, 220, 150, (a * a * 255.0) as u8]
            }
            (0, 1) => {
                if (1..31).contains(&cx) && (1..31).contains(&cy) {
                    let edge = cx < 4 || cx > 27 || cy < 4 || cy > 27 || cx == cy || cx + cy == 31;
                    if edge {
                        [120, 80, 40, 255]
                    } else {
                        [170, 120, 60, 255]
                    }
                } else {
                    [0, 0, 0, 0]
                }
            }
            _ => {
                if cy > 22 && (13..19).contains(&cx) {
                    [90, 60, 30, 255]
                } else if cy <= 22 && (fx.abs() as f32) < (cy as f32) * 0.55 + 1.0 && cy > 2 {
                    [40, 130 + (cy * 3) as u8, 50, 255]
                } else {
                    [0, 0, 0, 0]
                }
            }
        }
    })
}

const BALL: Region = Region {
    x: 0,
    y: 0,
    width: 32,
    height: 32,
};
const GLOW: Region = Region {
    x: 32,
    y: 0,
    width: 32,
    height: 32,
};
const CRATE: Region = Region {
    x: 0,
    y: 32,
    width: 32,
    height: 32,
};
const TREE: Region = Region {
    x: 32,
    y: 32,
    width: 32,
    height: 32,
};

fn srgb_clear(r: u8, g: u8, b: u8) -> renew_rhi::Color {
    renew_rhi::Color::new(
        renew_rhi::srgb::decode(r),
        renew_rhi::srgb::decode(g),
        renew_rhi::srgb::decode(b),
        1.0,
    )
}

fn read(target: &OffscreenTarget) -> Vec<u8> {
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
}

#[test]
fn sorted_batched_sprites_over_several_textures_and_an_array() {
    let Some(device) = device() else {
        return;
    };
    let (w, h) = (384u32, 256u32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(64, 64), &atlas()))
        .expect("atlas");
    // A four-layer array of 16 x 16 gems, one hue per layer.
    let hues: [[u8; 3]; 4] = [[220, 40, 40], [40, 200, 60], [50, 90, 230], [230, 200, 40]];
    let mut gems = Vec::new();
    for hue in hues {
        gems.extend(paint(16, 16, |x, y| {
            let (fx, fy) = (x as f32 - 7.5, y as f32 - 7.5);
            if fx.abs() + fy.abs() < 7.5 {
                [hue[0], hue[1], hue[2], 255]
            } else {
                [0, 0, 0, 0]
            }
        }));
    }
    let gem_array = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(16, 16), &gems).layers(4),
        )
        .expect("array");
    let mut scene = SpriteScene::new(&device).expect("scene");
    scene.set_layer_sort(1, LayerSort::Y);

    // The camera centres the world origin, zoomed 2x.
    let camera = Camera2d::new(Vec2::new(0.0, 0.0)).with_zoom(2.0);
    scene.begin(&camera, Vec2::new(w as f32, h as f32));
    let ground = SpriteDraw::new(sheet).layer(0);
    let actors = SpriteDraw::new(sheet).layer(1);
    // Layer 1 is y-sorted: pushed bottom-first, drawn top-first, so the
    // lower ball covers the upper one where they overlap.
    scene.push(&actors, &Sprite::new(BALL, -40.0, -6.0));
    scene.push(&actors, &Sprite::new(BALL, -50.0, -20.0));
    // Pushed after layer 1 but drawn under it: layers come first.
    scene.push(&ground, &Sprite::new(CRATE, -60.0, -30.0).size(64.0, 64.0));
    // Trees in layer 1 with a sort point at their trunk base.
    for i in 0..4 {
        let x = 10.0 + i as f32 * 18.0;
        let y = -40.0 + i as f32 * 10.0;
        scene.push(
            &actors.sort_point(Vec2::new(x + 16.0, y + 32.0)),
            &Sprite::new(TREE, x, y).flip_x(i % 2 == 1),
        );
    }
    // Every blend mode over a grey band.
    let band = SpriteDraw::new(sheet).layer(2);
    for (i, mode) in BlendMode::ALL.iter().enumerate() {
        let x = -90.0 + i as f32 * 36.0;
        scene.push(
            &band,
            &Sprite::new(CRATE, x, 20.0).tint([0.5, 0.5, 0.5, 1.0]),
        );
        scene.push(
            &SpriteDraw::new(sheet).layer(2).order(1).blend(*mode),
            &Sprite::new(GLOW, x, 20.0),
        );
    }
    // Gems from four array layers in one draw, turned and scaled.
    for layer in 0..4u32 {
        scene.push(
            &SpriteDraw::new(gem_array).layer(3).array_layer(layer),
            &Sprite::new(
                Region {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 16,
                },
                40.0 + layer as f32 * 14.0,
                40.0,
            )
            .rotation(layer as f32 * 0.0625)
            .scale(1.0 + layer as f32 * 0.15, 1.0 + layer as f32 * 0.15),
        );
    }
    // Far off screen: culled at push.
    scene.push(&ground, &Sprite::new(BALL, 5000.0, 5000.0));
    scene.prepare(&device, &renderer, None).expect("prepare");
    let stats = scene.stats();
    assert_eq!(stats.culled, 1);
    // ground crate | balls + trees (one texture, one batch) | band: the
    // grey crates then each blend mode | the gem array in one draw.
    assert!(stats.batches <= 9, "{stats:?}");

    let clear = srgb_clear(40, 44, 52);
    let color = [ColorTarget::clear(Target::Surface, clear)];
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[FramePass::new(&color).draws(scene.draws())],
        })
        .expect("frame");
    let pixels = read(&target);
    save("world_sprites.png", w, h, &pixels);
    assert_clean(&device);
    // The lower ball (pushed first) covers the upper one at their
    // overlap: its dark outline ring is not drawn over by the other.
    let centre_lower =
        camera.world_point_to_screen(Vec2::new(-24.0, 10.0), Vec2::new(w as f32, h as f32));
    let p = pixel(&pixels, w, centre_lower.x as u32, centre_lower.y as u32);
    assert!(p[0] > 150, "the lower ball's centre is visible: {p:?}");
    // One gem per layer, each its own hue.
    for (layer, hue) in hues.iter().enumerate() {
        let c = camera.world_point_to_screen(
            Vec2::new(48.0 + layer as f32 * 14.0, 48.0),
            Vec2::new(w as f32, h as f32),
        );
        let p = pixel(&pixels, w, c.x as u32, c.y as u32);
        let strongest = (0..3).max_by_key(|&i| hue[i]).unwrap();
        let got = (0..3).max_by_key(|&i| p[i]).unwrap();
        assert_eq!(strongest, got, "gem {layer} at {c:?} reads {p:?}");
    }
}

#[test]
fn lit_scene_with_normal_maps_and_soft_shadows() {
    let Some(device) = device() else {
        return;
    };
    let (w, h) = (512u32, 384u32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    // A brick wall, 64 x 64, tileable, with a normal map from its height.
    let brick_height = |x: f32, y: f32| -> f32 {
        let row = (y / 16.0).floor();
        let bx = (x + if row as i32 % 2 == 0 { 0.0 } else { 16.0 }).rem_euclid(32.0);
        let by = y.rem_euclid(16.0);
        let edge = bx.min(32.0 - bx).min(by.min(16.0 - by));
        (edge / 2.5).clamp(0.0, 1.0) * 3.0
    };
    let bricks = paint(64, 64, |x, y| {
        let hgt = brick_height(x as f32 + 0.5, y as f32 + 0.5);
        if hgt < 1.0 {
            [110, 105, 100, 255]
        } else {
            let v = ((x * 7 + y * 13) % 17) as u8;
            [150 + v, 80 + v / 2, 60, 255]
        }
    });
    let brick_normals = normals_from_height(64, 64, 1.0, brick_height);
    let wall = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(64, 64), &bricks)
                .normal_map(&brick_normals)
                .wrap(Wrap::Repeat),
        )
        .expect("bricks");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(64, 64), &atlas()))
        .expect("atlas");
    let mut lighting =
        Lighting2d::new(&device, &renderer, &LightingDesc::new(extent(w, h))).expect("lighting");
    let mut scene = SpriteScene::new(&device).expect("scene");

    let viewport = Vec2::new(w as f32, h as f32);
    let camera = Camera2d::new(Vec2::new(256.0, 192.0));
    scene.begin(&camera, viewport);
    // The floor: a lit tile layer cut from the wall's sixteen 16 x 16
    // quarters, laid so the bricks line up across cells.
    let mut bricks_atlas = renew_render2d::TileAtlas::new(wall);
    bricks_atlas.push_grid([0, 0], [16, 16], 4, 4, [0, 0]);
    let mut floor = renew_render2d::TileLayer::new(
        &device,
        &renderer,
        bricks_atlas,
        renew_render2d::TileLayerDesc::new(Vec2::new(16.0, 16.0)),
    )
    .expect("floor");
    floor.set_lit(true);
    for y in 0..24 {
        for x in 0..32 {
            floor.set_cell(
                [x, y],
                renew_render2d::TileCell::new((y % 4 * 4 + x % 4) as u32).unwrap(),
            );
        }
    }
    // Crates that occlude, lit on their own faces.
    let crates = [
        Vec2::new(150.0, 120.0),
        Vec2::new(330.0, 220.0),
        Vec2::new(380.0, 90.0),
    ];
    lighting.begin(Color::rgb(0.05, 0.05, 0.08));
    for at in crates {
        scene.push(
            &SpriteDraw::new(sheet).layer(1).lit(true),
            &Sprite::new(CRATE, at.x, at.y).size(48.0, 48.0),
        );
        let r = Rect::from_xywh(at.x + 1.5, at.y + 1.5, 45.0, 45.0);
        let c = r.corners();
        lighting.push_occluder(&c, true, OccluderCasting::BackEdges);
    }
    // A wall segment that shadows everything behind it, itself included.
    lighting.push_occluder(
        &[Vec2::new(60.0, 300.0), Vec2::new(200.0, 330.0)],
        false,
        OccluderCasting::AllEdges,
    );
    // An unlit glow marks the warm light.
    let warm = Vec2::new(250.0, 200.0);
    scene.push(
        &SpriteDraw::new(sheet).layer(2).blend(BlendMode::Additive),
        &Sprite::new(GLOW, warm.x - 16.0, warm.y - 16.0),
    );
    lighting.push_light(
        &Light2d::point(warm, 260.0, Color::rgb(1.0, 0.75, 0.45))
            .intensity(1.6)
            .height(40.0)
            .shadows(3.0),
    );
    lighting.push_light(
        &Light2d::spot(
            Vec2::new(470.0, 20.0),
            420.0,
            Color::rgb(0.4, 0.6, 1.0),
            Vec2::new(-1.0, 1.0),
            0.7,
        )
        .intensity(1.4)
        .height(60.0)
        .shadows(1.0),
    );
    lighting.push_light(
        &Light2d::point(Vec2::new(60.0, 60.0), 90.0, Color::rgb(1.0, 0.2, 0.2)).height(20.0),
    );
    scene
        .prepare(&device, &renderer, Some(&lighting))
        .expect("prepare");
    floor
        .prepare(&device, &renderer, &camera, viewport, 0.0, Some(&lighting))
        .expect("floor");
    let stats = lighting
        .prepare(&device, &camera, viewport)
        .expect("lighting");
    assert_eq!(stats.lights, 3);
    assert_eq!(stats.shadowed, 2);

    let [lights, edges] = lighting.writes();
    let color = [ColorTarget::clear(Target::Surface, srgb_clear(0, 0, 0))];
    let passes = [
        lighting
            .normal_pass()
            .draws(floor.normal_draws())
            .draws(scene.normal_draws()),
        lighting.shadow_pass(),
        lighting.light_pass(),
        FramePass::new(&color)
            .draws(floor.draws())
            .draws(scene.draws()),
    ];
    let [f1, f2, f3] = floor.writes();
    let writes: [BufferWrite<'_>; 6] = [scene.write(), lights, edges, f1, f2, f3];
    for _ in 0..2 {
        target
            .render_frame(&Frame {
                writes: &writes,
                passes: &passes,
            })
            .expect("frame");
    }
    let pixels = read(&target);
    save("world_lit.png", w, h, &pixels);
    assert_clean(&device);
    let lum = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    // Near the warm light is bright; a far corner outside every light is
    // ambient-dark.
    let near = lum(pixel(&pixels, w, 270, 200));
    let far = lum(pixel(&pixels, w, 505, 378));
    assert!(near > far + 150, "near {near} far {far}");
    // Behind the crate at (150, 120), on the far side from the warm
    // light, is shadowed relative to the same distance in the open.
    let shadowed = lum(pixel(&pixels, w, 140, 110));
    let open = lum(pixel(&pixels, w, 250, 60));
    assert!(open > shadowed, "open {open} shadowed {shadowed}");
}

/// A 128 x 64 tile sheet: eight 16 x 16 tiles in the first row (grass,
/// dirt, three water frames, an arrow, a wall, stone), four 32 x 16
/// diamonds in the second, two 32 x 32 hexagons and a 16 x 32 tree in
/// the last two.
fn tile_sheet() -> Vec<u8> {
    paint(128, 64, |x, y| {
        let noise = ((x * 7 + y * 13) ^ (x * y)) % 9;
        let n = noise as u8 * 4;
        if y < 16 {
            let (lx, ly) = (x % 16, y);
            match x / 16 {
                0 => [50 + n, 140 + n, 50, 255],
                1 => [130 + n, 95 + n, 60, 255],
                t @ 2..=4 => {
                    let phase = (t - 2) * 5;
                    if (lx + ly + phase) % 15 < 3 {
                        [150, 200, 255, 255]
                    } else {
                        [30, 80, 170, 255]
                    }
                }
                5 => {
                    // An arrow pointing right with a notch at its top:
                    // every flip and turn reads differently.
                    let shaft = (6..10).contains(&ly) && lx < 11;
                    let head = lx >= 10 && (ly as i32 - 7).unsigned_abs() + (lx - 10) < 7;
                    let notch = ly < 3 && lx < 4;
                    if shaft || head || notch {
                        [240, 240, 240, 255]
                    } else {
                        [60, 60, 70, 255]
                    }
                }
                6 => {
                    if ly % 8 == 0 || (lx + if ly < 8 { 0 } else { 8 }) % 16 == 0 {
                        [90, 90, 90, 255]
                    } else {
                        [160, 150, 140, 255]
                    }
                }
                _ => [120 + n, 120 + n, 125 + n, 255],
            }
        } else if y < 32 {
            let (lx, ly) = (x % 32, y - 16);
            let inside = (lx as f32 - 15.5).abs() / 16.0 + (ly as f32 - 7.5).abs() / 8.0 <= 1.0;
            if !inside {
                return [0, 0, 0, 0];
            }
            match x / 32 {
                0 => [60 + n, 150 + n, 60, 255],
                1 => [140 + n, 100 + n, 60, 255],
                2 => [40, 90 + n * 2, 190, 255],
                _ => [130 + n, 130 + n, 135, 255],
            }
        } else if x < 64 {
            let (lx, ly) = (x % 32, y - 32);
            // Pointy-top hexagon in a 32 x 32 box with 16-texel sides.
            let fx = (lx as f32 - 15.5).abs();
            let fy = (ly as f32 - 15.5).abs();
            if fy <= 8.0 + (16.0 - fx) * 0.5 && fx < 16.0 {
                if x < 32 {
                    [70 + n, 160, 80, 255]
                } else {
                    [180, 160 + n, 90, 255]
                }
            } else {
                [0, 0, 0, 0]
            }
        } else if (64..80).contains(&x) {
            let (lx, ly) = (x - 64, y - 32);
            if ly > 24 && (6..10).contains(&lx) {
                [100, 70, 40, 255]
            } else if ly <= 24 && (lx as i32 - 8).unsigned_abs() as f32 <= ly as f32 * 0.35 + 1.0 {
                [30, 110 + ly as u8 * 3, 50, 255]
            } else {
                [0, 0, 0, 0]
            }
        } else {
            [0, 0, 0, 0]
        }
    })
}

#[test]
fn tile_layers_in_three_grid_shapes_with_flips_and_animation() {
    use renew_render2d::{
        GridShape, StaggerAxis, StaggerIndex, SubRegion, TileAtlas, TileCell, TileLayer,
        TileLayerDesc,
    };
    let Some(device) = device() else {
        return;
    };
    let (w, h) = (640u32, 320u32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(128, 64), &tile_sheet()))
        .expect("tiles");
    let mut atlas = TileAtlas::new(sheet);
    atlas.push_grid([0, 0], [16, 16], 8, 1, [0, 0]); // 0..8
    atlas.push_grid([0, 16], [32, 16], 4, 1, [0, 0]); // 8..12
    atlas.push_grid([0, 32], [32, 32], 2, 1, [0, 0]); // 12, 13
    let tree = atlas.push(
        SubRegion {
            x: 64.0,
            y: 32.0,
            width: 16.0,
            height: 32.0,
        },
        0,
    ); // 14
    atlas
        .animate(2, &[(2, 0.25), (3, 0.25), (4, 0.25)])
        .expect("water");
    let cell = |t: u32| TileCell::new(t).unwrap();

    // Orthogonal: grass, a dirt path, an animated pool, every flip of the
    // arrow, and trees taller than their cells.
    let mut ortho = TileLayer::new(
        &device,
        &renderer,
        atlas.clone(),
        TileLayerDesc::new(Vec2::new(16.0, 16.0))
            .origin(Vec2::new(8.0, 8.0))
            .chunk_size(8),
    )
    .expect("ortho");
    for y in 0..18 {
        for x in 0..17 {
            let t = if x == 6 {
                1
            } else if (9..14).contains(&x) && (2..6).contains(&y) {
                2
            } else {
                0
            };
            ortho.set_cell([x, y], cell(t));
        }
    }
    for i in 0..8u32 {
        ortho.set_cell(
            [i as i32 + 1, 8],
            cell(5).flipped(i & 1 != 0, i & 2 != 0, i & 4 != 0),
        );
    }
    for x in [2, 4, 12, 14] {
        ortho.set_cell([x, 12], cell(tree));
    }
    // Iso: a 7 x 7 diamond of mixed ground.
    let mut iso = TileLayer::new(
        &device,
        &renderer,
        atlas.clone(),
        TileLayerDesc::new(Vec2::new(32.0, 16.0))
            .shape(GridShape::Isometric)
            .origin(Vec2::new(400.0, 20.0)),
    )
    .expect("iso");
    for y in 0..7 {
        for x in 0..7 {
            iso.set_cell([x, y], cell(8 + ((x * 3 + y * 5) % 4) as u32));
        }
    }
    // Hex: pointy-top, odd rows shifted.
    let mut hex = TileLayer::new(
        &device,
        &renderer,
        atlas,
        TileLayerDesc::new(Vec2::new(32.0, 32.0))
            .shape(GridShape::Staggered {
                axis: StaggerAxis::Y,
                index: StaggerIndex::Odd,
                side: 16.0,
            })
            .origin(Vec2::new(380.0, 160.0)),
    )
    .expect("hex");
    for y in 0..5 {
        for x in 0..7 {
            hex.set_cell([x, y], cell(12 + ((x + y) % 2) as u32));
        }
    }

    let viewport = Vec2::new(w as f32, h as f32);
    let camera = Camera2d::new(viewport * 0.5);
    let clear = srgb_clear(20, 22, 28);
    let mut pictures = Vec::new();
    for time in [0.0f32, 0.3] {
        for layer in [&mut ortho, &mut iso, &mut hex] {
            layer
                .prepare(&device, &renderer, &camera, viewport, time, None)
                .expect("prepare");
        }
        let [o1, o2, o3] = ortho.writes();
        let [i1, i2, i3] = iso.writes();
        let [h1, h2, h3] = hex.writes();
        let color = [ColorTarget::clear(Target::Surface, clear)];
        target
            .render_frame(&Frame {
                writes: &[o1, o2, o3, i1, i2, i3, h1, h2, h3],
                passes: &[FramePass::new(&color)
                    .draws(ortho.draws())
                    .draws(iso.draws())
                    .draws(hex.draws())],
            })
            .expect("frame");
        pictures.push(read(&target));
    }
    assert_clean(&device);
    save("world_tiles.png", w, h, &pictures[0]);
    let stats = ortho.stats();
    assert_eq!(stats.chunks, 9);
    assert_eq!(stats.rebuilt, 0, "nothing was dirty on the second frame");
    // The pool animates without a rebuild; the grass does not change.
    let pool = (8 + 11 * 16 + 4, 8 + 3 * 16 + 4);
    let grass = (8 + 2 * 16 + 4, 8 + 2 * 16 + 4);
    let changed = |p: (u32, u32)| {
        (0..16).any(|d| {
            pixel(&pictures[0], w, p.0 + d % 4, p.1 + d / 4)
                != pixel(&pictures[1], w, p.0 + d % 4, p.1 + d / 4)
        })
    };
    assert!(changed(pool), "the water animates");
    assert!(!changed(grass), "the grass holds still");
}

#[test]
fn pixel_perfect_upscale_with_letterbox_and_a_custom_pass() {
    use renew_render2d::{FitMode, ScreenPass, UpscaleFilter, fit_screen, subpixel_camera};
    use renew_rhi::{DrawList, ImageDesc};
    let Some(device) = device() else {
        return;
    };
    let (ww, wh) = (500u32, 300u32);
    let virtual_size = Vec2::new(160.0, 90.0);
    let mut target = device
        .create_offscreen_target_with(extent(ww, wh), Format::Rgba8Srgb)
        .expect("target");
    // One spare texel per axis for the sub-pixel shift.
    let low = device
        .create_image(&ImageDesc::render_target(
            Format::Rgba8Srgb,
            extent(161, 91),
        ))
        .expect("low-res target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(64, 64), &atlas()))
        .expect("atlas");
    let mut scene = SpriteScene::new(&device).expect("scene");
    let upscaler = ScreenPass::upscaler(&device, Format::Rgba8Srgb).expect("upscaler");
    let source = upscaler
        .source(&device, &low, renew_rhi::Filter::Nearest)
        .expect("source");
    // The hook: the built-in fragment stage again, as a custom pass
    // composited additively over the upscaled picture.
    assert_eq!(upscaler.format(), Format::Rgba8Srgb);
    assert_eq!(source.extent(), low.extent());
    assert!(format!("{source:?}").contains("Nearest"));
    assert!(format!("{upscaler:?}").contains("Rgba8Srgb"));
    let glow = ScreenPass::custom(
        &device,
        Format::Rgba8Srgb,
        include_bytes!("../shaders/screen.frag.spv"),
        Some(renew_rhi::BlendState::ADDITIVE),
    )
    .expect("custom pass");
    let glow_source = glow
        .source(&device, &low, renew_rhi::Filter::Linear)
        .expect("glow source");

    let window = Vec2::new(ww as f32, wh as f32);
    let fit = fit_screen(virtual_size, window, FitMode::Integer);
    assert_eq!(fit.scale, Vec2::new(3.0, 3.0));
    let camera = Camera2d::new(Vec2::new(80.3, 45.6));
    let (snapped, fraction) = subpixel_camera(&camera, Vec2::new(161.0, 91.0));
    scene.begin(&snapped, Vec2::new(161.0, 91.0));
    let draw = SpriteDraw::new(sheet);
    scene.push(&draw, &Sprite::new(BALL, 20.0, 20.0));
    scene.push(&draw, &Sprite::new(CRATE, 70.0, 30.0));
    scene.push(&draw, &Sprite::new(TREE, 115.0, 40.0));
    scene.prepare(&device, &renderer, None).expect("prepare");
    let mut screen = DrawList::new();
    upscaler.upscale(
        &source,
        &fit,
        window,
        fraction,
        UpscaleFilter::Nearest,
        &mut screen,
    );
    let mut effects = DrawList::new();
    glow.draw(
        &glow_source,
        Rect::from_xywh(10.0, 10.0, 80.0, 45.0),
        window,
        Rect::from_xywh(0.0, 0.0, 160.0, 90.0),
        [0.0; 8],
        &mut effects,
    );
    let mut sharp = DrawList::new();
    let linear = upscaler
        .source(&device, &low, renew_rhi::Filter::Linear)
        .expect("linear source");
    upscaler.upscale(
        &linear,
        &fit,
        window,
        fraction,
        UpscaleFilter::SharpBilinear,
        &mut sharp,
    );
    let low_clear = [ColorTarget::clear(
        Target::image(&low),
        srgb_clear(60, 70, 90),
    )];
    let bars = [ColorTarget::clear(Target::Surface, srgb_clear(0, 0, 0))];
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[
                FramePass::new(&low_clear).draws(scene.draws()),
                FramePass::new(&bars).draws(&screen).draws(&effects),
            ],
        })
        .expect("frame");
    let pixels = read(&target);
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[
                FramePass::new(&low_clear).draws(scene.draws()),
                FramePass::new(&bars).draws(&sharp),
            ],
        })
        .expect("sharp frame");
    let sharp_pixels = read(&target);
    assert_eq!(pixel(&sharp_pixels, ww, 5, 150), [0, 0, 0, 255]);
    assert_ne!(pixel(&sharp_pixels, ww, 250, 150), [0, 0, 0, 255]);
    save("world_upscaled.png", ww, wh, &pixels);
    assert_clean(&device);
    // Letterbox bars left and right of the 480 x 270 picture.
    assert_eq!(pixel(&pixels, ww, 5, 150), [0, 0, 0, 255]);
    assert_eq!(pixel(&pixels, ww, 495, 150), [0, 0, 0, 255]);
    assert_eq!(pixel(&pixels, ww, 250, 10), [0, 0, 0, 255]);
    assert_ne!(pixel(&pixels, ww, 250, 150), [0, 0, 0, 255]);
    // Pixel-perfect: inside the picture, away from the shifted edge, each
    // virtual texel is a 3 x 3 block of one colour.
    let origin = fit.viewport.min;
    let mut blocks = 0;
    for by in 5..85 {
        for bx in 5..155 {
            let x0 = (origin.x + bx as f32 * 3.0 + (fraction.x * 3.0).round()) as u32;
            let y0 = (origin.y + by as f32 * 3.0 + (fraction.y * 3.0).round()) as u32;
            let first = pixel(&pixels, ww, x0 + 1, y0 + 1);
            if pixel(&pixels, ww, x0 + 2, y0 + 2) == first {
                blocks += 1;
            }
        }
    }
    assert!(blocks > 150 * 80 * 9 / 10, "{blocks} uniform blocks");
}

#[test]
fn parallax_flipbook_nine_slice_follow_and_shake_together() {
    use renew_render2d::{
        CameraFollow, CameraShake, FlipFrame, Flipbook, FlipbookPlayer, NineSlice, ParallaxLayer,
        Playback, SliceFill,
    };
    let Some(device) = device() else {
        return;
    };
    let (w, h) = (480u32, 270u32);
    let viewport = Vec2::new(w as f32, h as f32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(64, 64), &atlas()))
        .expect("atlas");
    // Hills (a 64 x 32 tileable strip) and a 24 x 24 panel with 8-texel
    // borders, side by side in one 96 x 32 texture.
    let scenery = paint(96, 32, |x, y| {
        if x < 64 {
            let top = 16.0 + 8.0 * ((x as f32) / 64.0 * core::f32::consts::TAU).sin();
            if (y as f32) >= top {
                [70, 90 + (y * 2) as u8, 120, 255]
            } else {
                [0, 0, 0, 0]
            }
        } else {
            let (lx, ly) = (x - 64, y);
            if ly >= 24 || lx >= 24 {
                [0, 0, 0, 0]
            } else if lx < 2 || ly < 2 || lx > 21 || ly > 21 {
                [230, 200, 120, 255]
            } else if lx < 8 || ly < 8 || lx > 15 || ly > 15 {
                [90, 60, 40, 240]
            } else {
                [40, 30, 30, 220]
            }
        }
    });
    let scenery = renderer
        .add_texture(&device, &TextureSource::new(extent(96, 32), &scenery))
        .expect("scenery");
    let mut scene = SpriteScene::new(&device).expect("scene");

    // Follow a moving target for a second, with a shake on top.
    let mut camera = Camera2d::new(Vec2::ZERO);
    let mut follow = CameraFollow::new()
        .with_drag_margins([0.2, 0.2, 0.2, 0.2])
        .with_smoothing(0.15)
        .with_limits(Rect::from_xywh(-400.0, -300.0, 2000.0, 600.0));
    let mut shake = CameraShake::new(7);
    shake.add_trauma(0.5);
    let mut player_at = Vec2::new(0.0, 0.0);
    let velocity = Vec2::new(240.0, 0.0);
    for _ in 0..60 {
        player_at += velocity * (1.0 / 60.0);
        follow.update(&mut camera, player_at, velocity, viewport, 1.0 / 60.0);
        shake.update(1.0 / 60.0);
    }
    assert!(camera.position.x > 100.0, "the camera followed: {camera:?}");
    let shaken = shake.apply(camera);

    // A four-frame flipbook from the atlas's top row (ball, glow, ...).
    let book = Flipbook::new(
        &[
            FlipFrame::new(BALL, 0.1),
            FlipFrame::new(GLOW, 0.1),
            FlipFrame::new(CRATE, 0.1),
            FlipFrame::new(TREE, 0.1),
        ],
        Playback::Loop,
    )
    .expect("flipbook");
    let mut player = FlipbookPlayer::new();
    let advance = player.advance(&book, 0.25);
    assert!(advance.entered(2), "{advance:?}");

    scene.begin(&shaken, viewport);
    // Two parallax layers behind the world, repeating sideways.
    for (i, factor) in [0.25f32, 0.6].iter().enumerate() {
        let layer =
            ParallaxLayer::new(Vec2::new(*factor, 1.0)).with_repeat(Vec2::new(64.0 * 3.0, 0.0));
        let layer_camera = layer.camera(&shaken);
        let view = scene.add_view(&layer_camera).expect("view");
        let content = Rect::from_xywh(0.0, 20.0 + i as f32 * 30.0, 192.0, 96.0);
        let (xs, _) = layer.repeat_range(&layer_camera, viewport, content);
        for k in xs[0]..=xs[1] {
            let at = content.min + layer.copy_offset([k, 0]);
            scene.push(
                &SpriteDraw::new(scenery).layer(-10 + i as i16).view(view),
                &Sprite::new(
                    Region {
                        x: 0,
                        y: 0,
                        width: 64,
                        height: 32,
                    },
                    at.x,
                    at.y,
                )
                .size(192.0, 96.0)
                .tint([
                    0.5 + 0.25 * i as f32,
                    0.5 + 0.25 * i as f32,
                    0.5 + 0.25 * i as f32,
                    1.0,
                ]),
            );
        }
    }
    // The world: the player as the flipbook's current frame.
    scene.push(
        &SpriteDraw::new(sheet),
        &Sprite::new(player.region(&book), player_at.x - 16.0, player_at.y - 16.0),
    );
    // A nine-slice panel in screen space through an identity view.
    let ui = scene
        .add_view(&Camera2d::new(viewport * 0.5))
        .expect("ui view");
    let panel = NineSlice::new(
        Region {
            x: 64,
            y: 0,
            width: 24,
            height: 24,
        },
        [8.0; 4],
    )
    .with_edges(SliceFill::Tile)
    .with_margin_scale(2.0);
    let ui_draw = SpriteDraw::new(scenery).layer(100).view(ui);
    let mut pieces = 0;
    panel.sprites(Rect::from_xywh(16.0, 190.0, 200.0, 64.0), |sprite| {
        scene.push(&ui_draw, &sprite);
        pieces += 1;
    });
    assert_eq!(
        pieces,
        panel.count(Rect::from_xywh(16.0, 190.0, 200.0, 64.0))
    );
    scene.prepare(&device, &renderer, None).expect("prepare");

    let color = [ColorTarget::clear(
        Target::Surface,
        srgb_clear(150, 190, 230),
    )];
    target
        .render_frame(&Frame {
            writes: &[scene.write()],
            passes: &[FramePass::new(&color).draws(scene.draws())],
        })
        .expect("frame");
    let pixels = read(&target);
    save("world_showcase.png", w, h, &pixels);
    assert_clean(&device);
    // The panel's gold border sits at its top-left, in screen space.
    let border = pixel(&pixels, w, 17, 191);
    assert!(border[0] > 200 && border[1] > 170, "{border:?}");
}

#[test]
fn render_to_texture_mipmaps_split_screen_and_a_sun() {
    use renew_rhi::{Filter, ImageDesc, SamplerInfo};
    let Some(device) = device() else {
        return;
    };
    let (w, h) = (400u32, 200u32);
    let mut target = device
        .create_offscreen_target_with(extent(w, h), Format::Rgba8Srgb)
        .expect("target");
    let mut renderer = Renderer2d::new(&device, Format::Rgba8Srgb).expect("renderer");
    let sheet = renderer
        .add_texture(&device, &TextureSource::new(extent(64, 64), &atlas()))
        .expect("atlas");
    // A one-texel checker, mipmapped and linear: far away it averages.
    let checker = paint(64, 64, |x, y| {
        if (x + y) % 2 == 0 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 255]
        }
    });
    let mipped = renderer
        .add_texture(
            &device,
            &TextureSource::new(extent(64, 64), &checker)
                .filter(Filter::Linear)
                .mipmaps(true),
        )
        .expect("mipmapped");
    // A render target used as a sprite: drawn into first, sampled after.
    let canvas = device
        .create_image(&ImageDesc::render_target(Format::Rgba8Srgb, extent(64, 64)).array(1))
        .expect("render target");
    let portal = renderer
        .register_image(&device, &canvas, None, &SamplerInfo::nearest())
        .expect("register");
    assert!(
        renderer
            .register_image(
                &device,
                &device
                    .create_image(&ImageDesc::render_target(Format::Rgba8Srgb, extent(4, 4)))
                    .expect("plain"),
                None,
                &SamplerInfo::nearest()
            )
            .is_err(),
        "a plain 2D image is refused by name"
    );

    let mut inner = SpriteScene::new(&device).expect("inner");
    inner.begin(&Camera2d::new(Vec2::new(32.0, 32.0)), Vec2::new(64.0, 64.0));
    inner.push(&SpriteDraw::new(sheet), &Sprite::new(BALL, 16.0, 16.0));
    inner.prepare(&device, &renderer, None).expect("inner");

    // Left half: the portal sprite, turned. Right half: the checker far
    // away, and a lit crate under a sun.
    let mut left = SpriteScene::new(&device).expect("left");
    left.begin_at(
        &Camera2d::new(Vec2::ZERO),
        Rect::from_xywh(0.0, 0.0, 200.0, 200.0),
    );
    left.push(
        &SpriteDraw::new(portal),
        &Sprite::new(
            Region {
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            },
            -64.0,
            -64.0,
        )
        .size(128.0, 128.0)
        .rotation(0.125),
    );
    left.prepare(&device, &renderer, None).expect("left");

    let half = Vec2::new(200.0, 200.0);
    let far = Camera2d::new(Vec2::ZERO).with_zoom(0.125);
    let mut lighting = Lighting2d::new(&device, &renderer, &LightingDesc::new(extent(200, 200)))
        .expect("lighting");
    lighting.begin(Color::rgb(0.0, 0.0, 0.0));
    lighting.push_light(&Light2d::directional(
        Vec2::new(1.0, 0.5),
        3.0,
        Color::rgb(1.0, 0.9, 0.7),
    ));
    let mut right = SpriteScene::new(&device).expect("right");
    right.begin_at(&far, Rect::from_xywh(200.0, 0.0, 200.0, 200.0));
    right.push(
        &SpriteDraw::new(mipped),
        // 64 texels into 16 pixels: four texels a pixel, mip level 2.
        &Sprite::new(
            Region {
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            },
            -640.0,
            -640.0,
        )
        .size(128.0, 128.0),
    );
    right.push(
        &SpriteDraw::new(sheet).layer(1).lit(true),
        &Sprite::new(CRATE, 0.0, 0.0).size(320.0, 320.0),
    );
    right
        .prepare(&device, &renderer, Some(&lighting))
        .expect("right");
    lighting.prepare(&device, &far, half).expect("lighting");

    let canvas_clear = [ColorTarget::clear(
        Target::subresource(&canvas, 0, 0),
        srgb_clear(240, 230, 120),
    )];
    let clear = [ColorTarget::clear(Target::Surface, srgb_clear(30, 30, 40))];
    let [lights, edges] = lighting.writes();
    target
        .render_frame(&Frame {
            writes: &[inner.write(), left.write(), right.write(), lights, edges],
            passes: &[
                FramePass::new(&canvas_clear).draws(inner.draws()),
                lighting.normal_pass().draws(right.normal_draws()),
                lighting.shadow_pass(),
                lighting.light_pass(),
                FramePass::new(&clear)
                    .draws(left.draws())
                    .draws(right.draws()),
            ],
        })
        .expect("frame");
    let pixels = read(&target);
    save("world_views.png", w, h, &pixels);
    assert_clean(&device);
    // The portal shows the yellow it was cleared to, in the left view.
    let p = pixel(&pixels, w, 100, 60);
    assert!(p[0] > 200 && p[2] < 160, "portal {p:?}");
    // The far checker averages to a grey, not black or white texels.
    let g = pixel(&pixels, w, 228, 28);
    assert!(
        (100..230).contains(&g[0]) && (i32::from(g[0]) - i32::from(g[2])).abs() < 8,
        "checker {g:?}"
    );
    // The sun lights the crate with no ambient at all.
    let c = pixel(&pixels, w, 310, 110);
    assert!(c[0] > 80, "sunlit crate {c:?}");
    // Nothing of the right view leaks into the left.
    assert_eq!(pixel(&pixels, w, 199, 5), [30, 30, 40, 255]);
}
