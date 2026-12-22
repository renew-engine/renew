//! The platformer's picture, drawn by `renew-render2d` at 400 x 225
//! and scaled up by whole pixels: tile layers and sprites with normal
//! maps under 2D point lights with soft occluder shadows, a night sky
//! and four parallax layers behind, glows added on top.

use core::f32::consts::TAU;

use renew_app::rhi::{
    BufferWrite, Color as RhiColor, ColorTarget, DrawList, Extent, Filter, Frame, FramePass, Image,
    ImageDesc, Target,
};
use renew_app::{AppError, ErrorContext, Gpu};
use renew_math::{Color, Rect, Vec2};
use renew_render2d::{
    BlendMode, Camera2d, FitMode, LayerSort, Light2d, Lighting2d, LightingDesc, OccluderCasting,
    ParallaxLayer, Region, Renderer2d, ScreenPass, ScreenSource, Sprite, SpriteDraw, SpriteScene,
    SubRegion, TextureId, TextureSource, TileAtlas, TileCell, TileLayer, TileLayerDesc,
    UpscaleFilter, fit_screen, subpixel_camera,
};

use super::Snapshot;
use super::actors::Species;
use super::art::{self, Cell, GlowIds, Pixmap, SpriteIds, SpriteSheets, TILE, TileSheet};
use super::level::{H, Level, LightKind};
use crate::common::hash01;

/// The picture's size in texels before scaling up.
pub(crate) const VIRTUAL: [f32; 2] = [400.0, 225.0];
/// The low-resolution target: one spare texel each way for the camera's
/// sub-texel shift.
const LOW: Extent = Extent {
    width: 401,
    height: 226,
};

/// Layout pixels of a world point (metres, y up).
pub(crate) fn px(x: f32, y: f32) -> Vec2 {
    Vec2::new(x * TILE as f32, (H as f32 - y) * TILE as f32)
}

fn region(cell: Cell) -> Region {
    Region {
        x: cell.x,
        y: cell.y,
        width: cell.w,
        height: cell.h,
    }
}

/// A backdrop strip: its texture, size, scroll rate and where its top
/// sits when the camera is at the reference height.
struct Backdrop {
    texture: TextureId,
    size: [f32; 2],
    factor: [f32; 2],
    top: f32,
}

/// Everything on the device.
pub(crate) struct Draw2d {
    renderer: Renderer2d,
    sprites: TextureId,
    glows: TextureId,
    sky: TextureId,
    backdrops: Vec<Backdrop>,
    layers: Vec<TileLayer>,
    back: SpriteScene,
    front: SpriteScene,
    lighting: Lighting2d,
    low: Image,
    upscaler: ScreenPass,
    source: ScreenSource,
    screen: DrawList,
    lit: SpriteIds,
    glow: GlowIds,
    /// The ground's outlines in layout pixels, for shadows.
    outlines: Vec<Vec<Vec2>>,
    lights: Vec<super::level::Placed>,
}

/// The camera height the backdrops are laid out for.
const REFERENCE_Y: f32 = 170.0;

impl Draw2d {
    pub(crate) fn new(
        gpu: &Gpu,
        level: &Level,
        tiles: &TileSheet,
        outlines: Vec<Vec<Vec2>>,
    ) -> Result<Self, AppError> {
        let device = &gpu.device;
        let format = gpu.surface_format();
        let mut renderer = Renderer2d::new(device, format).context("the 2D renderer")?;
        let extent = |p: &Pixmap| Extent {
            width: p.width,
            height: p.height,
        };
        let lit_texture = |renderer: &mut Renderer2d, p: &Pixmap, strength: f32| {
            let rgba = p.bytes();
            let normals = p.normals(strength);
            renderer.add_texture(
                device,
                &TextureSource::new(extent(p), &rgba).normal_map(&normals),
            )
        };
        let flat_texture = |renderer: &mut Renderer2d, p: &Pixmap| {
            let rgba = p.bytes();
            renderer.add_texture(device, &TextureSource::new(extent(p), &rgba))
        };
        let tile_texture =
            lit_texture(&mut renderer, &tiles.pixels, 1.0).context("the tile sheet")?;
        let sheets = SpriteSheets::new();
        let sprites = lit_texture(&mut renderer, &sheets.lit, 1.2).context("the sprite sheet")?;
        let glows = flat_texture(&mut renderer, &sheets.glow).context("the glow sheet")?;
        let sky = flat_texture(&mut renderer, &art::sky(401, 226)).context("the sky")?;
        let mut backdrops = Vec::new();
        for (picture, factor, top) in [
            (art::mountains(384, 120), [0.1, 0.08], REFERENCE_Y - 80.0),
            (art::hills(384, 90), [0.22, 0.16], REFERENCE_Y - 40.0),
            (
                art::forest(320, 100, art::hex(0x0018_224a), 5),
                [0.38, 0.3],
                REFERENCE_Y - 30.0,
            ),
            (
                art::forest(320, 110, art::hex(0x0010_172f), 9),
                [0.58, 0.45],
                REFERENCE_Y - 5.0,
            ),
        ] {
            backdrops.push(Backdrop {
                texture: flat_texture(&mut renderer, &picture).context("a backdrop")?,
                size: [picture.width as f32, picture.height as f32],
                factor,
                top,
            });
        }

        let rows = tiles.pixels.height / TILE;
        let mut atlas = TileAtlas::new(tile_texture);
        atlas.push_grid([0, 0], [TILE, TILE], 16, rows, [0, 0]);
        let mut layers = Vec::new();
        for id in [level.wall, level.earth, level.stone, level.planks] {
            let mut layer = TileLayer::new(
                device,
                &renderer,
                atlas.clone(),
                TileLayerDesc::new(Vec2::new(TILE as f32, TILE as f32)),
            )
            .context("a tile layer")?;
            layer.set_lit(true);
            layer.set_rebuild_budget(None);
            let tiles = level.map.tile_layer(id).context("level layer")?;
            for (cell, tile) in tiles.cells() {
                let t = tile.transform();
                let value =
                    TileCell::new(tile.id()).context("tile id exceeds the renderer's range")?;
                layer.set_cell(
                    [cell.x, cell.y],
                    value.flipped(t.flip_h(), t.flip_v(), t.flip_d()),
                );
            }
            if id == level.wall {
                layer.set_tint([0.62, 0.62, 0.7, 1.0]);
            }
            layers.push(layer);
        }
        let mut decor = TileLayer::new(
            device,
            &renderer,
            atlas,
            TileLayerDesc::new(Vec2::new(TILE as f32, TILE as f32)),
        )
        .context("the decoration layer")?;
        decor.set_lit(true);
        decor.set_rebuild_budget(None);
        for d in &level.decor {
            let value =
                TileCell::new(d.tile).context("decoration id exceeds the renderer's range")?;
            decor.set_cell(d.cell, value);
        }
        layers.push(decor);

        let mut back = SpriteScene::new(device).context("the backdrop scene")?;
        back.set_pixel_snap(true);
        let mut front = SpriteScene::new(device).context("the sprite scene")?;
        front.set_pixel_snap(true);
        front.set_layer_sort(2, LayerSort::Order);
        let lighting = Lighting2d::new(
            device,
            &renderer,
            &LightingDesc::new(LOW).shadow_resolution(1024),
        )
        .context("the 2D lighting")?;
        let low = device
            .create_image(&ImageDesc::render_target(format, LOW))
            .context("the low-resolution target")?;
        let upscaler = ScreenPass::upscaler(device, format).context("the upscaler")?;
        let source = upscaler
            .source(device, &low, Filter::Nearest)
            .context("the upscaler's source")?;
        Ok(Self {
            renderer,
            sprites,
            glows,
            sky,
            backdrops,
            layers,
            back,
            front,
            lighting,
            low,
            upscaler,
            source,
            screen: DrawList::new(),
            lit: sheets.lit_ids,
            glow: sheets.glow_ids,
            outlines,
            lights: level.lights.clone(),
        })
    }

    /// Records and submits one frame of `snap`, seen by `camera`.
    pub(crate) fn draw(
        &mut self,
        gpu: &mut Gpu,
        snap: &Snapshot<'_>,
        camera: &Camera2d,
        seconds: f32,
    ) -> Result<(), AppError> {
        let low_size = Vec2::new(LOW.width as f32, LOW.height as f32);
        let (snapped, fraction) = subpixel_camera(camera, low_size);
        self.lighting.begin(Color::rgb(0.11, 0.12, 0.22));
        self.lighting.push_light(
            &Light2d::directional(Vec2::new(-0.45, 1.0), 2.0, Color::rgb(0.45, 0.54, 0.9))
                .intensity(0.4),
        );
        self.record_backdrop(&snapped, low_size)?;
        self.front.begin(&snapped, low_size);
        self.record_lights(snap, seconds);
        self.record_props(snap)?;
        self.record_actors(snap, seconds);
        for outline in &self.outlines {
            self.lighting
                .push_occluder(outline, true, OccluderCasting::BackEdges);
        }

        let device = gpu.device.clone();
        for layer in &mut self.layers {
            layer
                .prepare(
                    &device,
                    &self.renderer,
                    &snapped,
                    low_size,
                    seconds,
                    Some(&self.lighting),
                )
                .context("preparing a tile layer")?;
        }
        self.back
            .prepare(&device, &self.renderer, None)
            .context("preparing the backdrop")?;
        self.front
            .prepare(&device, &self.renderer, Some(&self.lighting))
            .context("preparing the sprites")?;
        self.lighting
            .prepare(&device, &snapped, low_size)
            .context("preparing the lights")?;
        let extent = gpu.extent();
        let window = Vec2::new(extent.width as f32, extent.height as f32);
        let fit = fit_screen(Vec2::new(VIRTUAL[0], VIRTUAL[1]), window, FitMode::Integer);
        self.screen.clear();
        self.upscaler.upscale(
            &self.source,
            &fit,
            window,
            fraction,
            UpscaleFilter::Nearest,
            &mut self.screen,
        );

        let [l0, l1] = self.lighting.writes();
        let [a0, a1, a2] = self.layers[0].writes();
        let [b0, b1, b2] = self.layers[1].writes();
        let [c0, c1, c2] = self.layers[2].writes();
        let [d0, d1, d2] = self.layers[3].writes();
        let [e0, e1, e2] = self.layers[4].writes();
        let writes: [BufferWrite<'_>; 19] = [
            self.back.write(),
            self.front.write(),
            l0,
            l1,
            a0,
            a1,
            a2,
            b0,
            b1,
            b2,
            c0,
            c1,
            c2,
            d0,
            d1,
            d2,
            e0,
            e1,
            e2,
        ];
        let low_clear = [ColorTarget::clear(
            Target::image(&self.low),
            RhiColor::new(0.0, 0.0, 0.0, 1.0),
        )];
        let bars = [ColorTarget::clear(
            Target::Surface,
            RhiColor::new(0.0, 0.0, 0.0, 1.0),
        )];
        let mut normals = self.lighting.normal_pass();
        for layer in &self.layers {
            normals = normals.draws(layer.normal_draws());
        }
        normals = normals.draws(self.front.normal_draws());
        let mut colour = FramePass::new(&low_clear).draws(self.back.draws());
        for layer in &self.layers {
            colour = colour.draws(layer.draws());
        }
        colour = colour.draws(self.front.draws());
        let passes = [
            normals,
            self.lighting.shadow_pass(),
            self.lighting.light_pass(),
            colour,
            FramePass::new(&bars).draws(&self.screen),
        ];
        gpu.render_frame(&Frame {
            writes: &writes,
            passes: &passes,
        })?;
        Ok(())
    }

    /// The sky fixed to the screen, the moon, and the four parallax
    /// strips, each repeated sideways as far as the view reaches.
    fn record_backdrop(&mut self, camera: &Camera2d, viewport: Vec2) -> Result<(), AppError> {
        self.back.begin(camera, viewport);
        let screen = Camera2d::new(viewport * 0.5);
        let fixed = self.back.add_view(&screen).context("sky view")?;
        let sky = SpriteDraw::new(self.sky).layer(-20).view(fixed);
        self.back.push(
            &sky,
            &Sprite::new(
                Region {
                    x: 0,
                    y: 0,
                    width: LOW.width,
                    height: LOW.height,
                },
                0.0,
                0.0,
            ),
        );
        let glow = SpriteDraw::new(self.glows)
            .layer(-19)
            .view(fixed)
            .blend(BlendMode::Additive);
        let moon_at = Vec2::new(300.0, 32.0);
        self.back.push(
            &glow,
            &Sprite::new(region(self.glow.glow), moon_at.x - 28.0, moon_at.y - 28.0)
                .size(56.0, 56.0)
                .tint([0.35, 0.4, 0.55, 0.0]),
        );
        self.back.push(
            &SpriteDraw::new(self.glows).layer(-18).view(fixed),
            &Sprite::new(region(self.glow.moon), moon_at.x - 11.0, moon_at.y - 11.0),
        );
        for (index, strip) in self.backdrops.iter().enumerate() {
            let layer = ParallaxLayer::new(Vec2::new(strip.factor[0], strip.factor[1]))
                .with_origin(Vec2::new(0.0, REFERENCE_Y))
                .with_repeat(Vec2::new(strip.size[0], 0.0));
            let view_camera = layer.camera(camera);
            let view = self.back.add_view(&view_camera).context("parallax view")?;
            let content = Rect::from_xywh(0.0, strip.top, strip.size[0], strip.size[1] + 400.0);
            let (xs, _) = layer.repeat_range(&view_camera, viewport, content);
            let draw = SpriteDraw::new(strip.texture)
                .layer(-10 + index as i16)
                .view(view);
            for k in xs[0]..=xs[1] {
                let at = Vec2::new(k as f32 * strip.size[0], strip.top);
                let whole = Region {
                    x: 0,
                    y: 0,
                    width: strip.size[0] as u32,
                    height: strip.size[1] as u32,
                };
                self.back.push(&draw, &Sprite::new(whole, at.x, at.y));
                // The strip's last row, stretched down past the view.
                let bottom = SubRegion {
                    x: 0.0,
                    y: strip.size[1] - 1.0,
                    width: strip.size[0],
                    height: 1.0,
                };
                self.back.push(
                    &draw,
                    &Sprite::new(bottom, at.x, at.y + strip.size[1]).size(strip.size[0], 400.0),
                );
            }
        }
        Ok(())
    }

    /// The level's light sources: their sprites, glows and lights.
    fn record_lights(&mut self, snap: &Snapshot<'_>, seconds: f32) {
        let lit = SpriteDraw::new(self.sprites).layer(0).lit(true);
        let unlit = SpriteDraw::new(self.glows).layer(5);
        let additive = SpriteDraw::new(self.glows)
            .layer(6)
            .blend(BlendMode::Additive);
        let glow = self.glow.glow;
        for (index, light) in self.lights.iter().enumerate() {
            let foot = px(light.at[0], light.at[1]);
            let flicker = 1.0
                + 0.12 * (seconds * 13.0 + index as f32 * 1.7).sin()
                + 0.07 * (seconds * 29.0 + index as f32 * 0.6).sin();
            match light.kind {
                LightKind::Torch => {
                    let stand = self.lit.torch;
                    self.front.push(
                        &lit,
                        &Sprite::new(region(stand), foot.x - 4.0, foot.y - stand.h as f32),
                    );
                    let flame = self.glow.flame[((seconds * 10.0) as usize + index) % 4];
                    let tip = Vec2::new(foot.x, foot.y - stand.h as f32 + 4.0);
                    self.front.push(
                        &unlit,
                        &Sprite::new(region(flame), tip.x - 4.0, tip.y - flame.h as f32),
                    );
                    let at = tip - Vec2::new(0.0, 5.0);
                    self.front.push(
                        &additive,
                        &Sprite::new(region(glow), at.x - 22.0, at.y - 22.0)
                            .size(44.0, 44.0)
                            .tint([0.55 * flicker, 0.3 * flicker, 0.1, 0.0]),
                    );
                    self.lighting.push_light(
                        &Light2d::point(at, 150.0, Color::rgb(1.0, 0.6, 0.28))
                            .intensity(2.0 * flicker)
                            .height(26.0)
                            .shadows(2.0),
                    );
                }
                LightKind::Lantern => {
                    let post = self.lit.post;
                    self.front.push(
                        &lit,
                        &Sprite::new(region(post), foot.x - 3.0, foot.y - post.h as f32),
                    );
                    let lantern = self.lit.lantern;
                    let top = Vec2::new(foot.x, foot.y - post.h as f32 - 1.0);
                    self.front.push(
                        &lit.layer(1),
                        &Sprite::new(region(lantern), top.x - 4.0, top.y - 3.0),
                    );
                    let at = top + Vec2::new(0.0, 3.0);
                    self.front.push(
                        &additive,
                        &Sprite::new(region(glow), at.x - 18.0, at.y - 18.0)
                            .size(36.0, 36.0)
                            .tint([0.5 * flicker, 0.38 * flicker, 0.16, 0.0]),
                    );
                    self.lighting.push_light(
                        &Light2d::point(at, 96.0, Color::rgb(1.0, 0.78, 0.45))
                            .intensity(1.3 * flicker)
                            .height(22.0)
                            .shadows(1.5),
                    );
                }
                LightKind::CrystalCyan | LightKind::CrystalViolet => {
                    let cyan = matches!(light.kind, LightKind::CrystalCyan);
                    let (cell, color) = if cyan {
                        (self.glow.crystal_cyan, Color::rgb(0.3, 0.85, 1.0))
                    } else {
                        (self.glow.crystal_violet, Color::rgb(0.7, 0.42, 1.0))
                    };
                    self.front.push(
                        &unlit,
                        &Sprite::new(region(cell), foot.x - 7.0, foot.y - cell.h as f32),
                    );
                    let pulse = 1.0 + 0.15 * (seconds * 2.2 + index as f32).sin();
                    let at = foot - Vec2::new(0.0, 9.0);
                    self.front.push(
                        &additive,
                        &Sprite::new(region(glow), at.x - 26.0, at.y - 26.0)
                            .size(52.0, 52.0)
                            .tint([
                                color.r * 0.45 * pulse,
                                color.g * 0.45 * pulse,
                                color.b * 0.45 * pulse,
                                0.0,
                            ]),
                    );
                    self.lighting.push_light(
                        &Light2d::point(at, 124.0, color)
                            .intensity(1.8 * pulse)
                            .height(14.0)
                            .shadows(2.5),
                    );
                }
                LightKind::Mushroom => {
                    let at = foot - Vec2::new(0.0, 6.0);
                    self.front.push(
                        &additive,
                        &Sprite::new(region(glow), at.x - 10.0, at.y - 10.0)
                            .size(20.0, 20.0)
                            .tint([0.12, 0.3, 0.42, 0.0]),
                    );
                    self.lighting.push_light(
                        &Light2d::point(at, 40.0, Color::rgb(0.4, 0.75, 1.0))
                            .intensity(0.9)
                            .height(8.0),
                    );
                }
            }
        }
        // The cave and the hall keep the moonlight out: broad negative
        // lights take it away again, fading toward their openings.
        for (centre, radius, strength) in
            [(px(77.0, 12.0), 230.0, 0.55), (px(57.0, 14.0), 120.0, 0.25)]
        {
            self.lighting.push_light(
                &Light2d::point(centre, radius, Color::rgb(0.45, 0.54, 0.9))
                    .intensity(-strength)
                    .falloff(0.6)
                    .height(radius),
            );
        }
        // Fireflies over the two meadows.
        for i in 0..14u32 {
            let home = if i < 8 {
                Vec2::new(2.0 + hash01(i) * 14.0, 9.5 + hash01(i + 30) * 2.5)
            } else {
                Vec2::new(88.0 + hash01(i) * 12.0, 9.5 + hash01(i + 30) * 2.5)
            };
            let t = seconds * (0.5 + hash01(i + 60) * 0.6) + hash01(i + 90) * TAU;
            let p = px(home.x + 0.8 * t.sin(), home.y + 0.5 * (t * 1.7).cos());
            let blink = 0.55 + 0.45 * (seconds * 3.0 + i as f32 * 2.1).sin().max(0.0);
            self.front.push(
                &additive,
                &Sprite::new(region(self.glow.spark), p.x - 1.0, p.y - 1.0).tint([
                    0.85 * blink,
                    1.0 * blink,
                    0.45 * blink,
                    0.0,
                ]),
            );
            self.front.push(
                &additive,
                &Sprite::new(region(glow), p.x - 6.0, p.y - 6.0)
                    .size(12.0, 12.0)
                    .tint([0.22 * blink, 0.3 * blink, 0.08, 0.0]),
            );
            self.lighting.push_light(
                &Light2d::point(p, 26.0, Color::rgb(0.75, 1.0, 0.4))
                    .intensity(0.7 * blink)
                    .height(6.0),
            );
        }
        // The lantern the runner carries.
        let r = snap.runner.position();
        let hand = px(r.x.to_f32(), r.y.to_f32() + 0.8);
        self.lighting.push_light(
            &Light2d::point(hand, 64.0, Color::rgb(1.0, 0.82, 0.55))
                .intensity(0.75)
                .height(16.0)
                .shadows(1.5),
        );
    }

    /// Crates and the bridge: planks on their joints, posts, and rope.
    fn record_props(&mut self, snap: &Snapshot<'_>) -> Result<(), AppError> {
        let lit = SpriteDraw::new(self.sprites).layer(1).lit(true);
        let crate_cell = self.lit.crate_box;
        for body in &snap.physics.crates {
            let b = snap.physics.world.body(*body).context("platformer prop")?;
            let p = b.position();
            let c = px(p.x.to_f32(), p.y.to_f32());
            let angle = b.angle().to_radians_f32();
            self.front.push(
                &lit,
                &Sprite::new(region(crate_cell), c.x - 8.0, c.y - 8.0).rotation(-angle / TAU),
            );
            let (s, co) = angle.sin_cos();
            let corner = |x: f32, y: f32| c + Vec2::new(x * co - y * s, -(x * s + y * co));
            let quad = [
                corner(-7.5, -7.5),
                corner(7.5, -7.5),
                corner(7.5, 7.5),
                corner(-7.5, 7.5),
            ];
            self.lighting
                .push_occluder(&quad, true, OccluderCasting::BackEdges);
        }
        let plank_cell = self.lit.plank;
        // Both the physics construction and the draw buffer use the same plank count.
        let mut ends = [Vec2::ZERO; super::level::BRIDGE_PLANKS + 1];
        for (k, body) in snap.physics.planks.iter().enumerate() {
            let b = snap.physics.world.body(*body).context("platformer prop")?;
            let p = b.position();
            let c = px(p.x.to_f32(), p.y.to_f32());
            let angle = b.angle().to_radians_f32();
            self.front.push(
                &lit,
                &Sprite::new(region(plank_cell), c.x - 7.0, c.y - 2.0).rotation(-angle / TAU),
            );
            let (s, co) = angle.sin_cos();
            let along = Vec2::new(co, -s) * 7.5;
            if k == 0 {
                ends[0] = c - along;
            }
            ends[k + 1] = c + along;
            let across = Vec2::new(-s, -co) * 2.0;
            let quad = [
                c - along - across,
                c + along - across,
                c + along + across,
                c - along + across,
            ];
            self.lighting
                .push_occluder(&quad, true, OccluderCasting::BackEdges);
        }
        // Hand ropes from post top to post top, through points a little
        // above every joint, and the hangers down to the deck.
        let [first, .., last] = &ends;
        let rope = SpriteDraw::new(self.sprites).layer(0).lit(true);
        let near = SpriteDraw::new(self.sprites).layer(4).lit(true);
        let posts = [
            *first + Vec2::new(-6.0, -27.0),
            *last + Vec2::new(6.0, -27.0),
        ];
        let count = ends.len();
        let hand = |k: usize| -> Vec2 {
            if k == 0 {
                posts[0]
            } else if k == count - 1 {
                posts[1]
            } else {
                ends[k] + Vec2::new(0.0, -15.0)
            }
        };
        for k in 0..count - 1 {
            for (draw, lift) in [(&rope, 0.0), (&near, 3.0)] {
                let a = hand(k) + Vec2::new(0.0, lift);
                let b = hand(k + 1) + Vec2::new(0.0, lift);
                self.segment(draw, a, b);
            }
            if let Some(&end) = ends.get(k)
                && k > 0
                && k % 2 == 0
            {
                self.segment(&near, end, hand(k) + Vec2::new(0.0, 3.0));
            }
        }
        Ok(())
    }

    /// A rope from `a` to `b`, one texel thick.
    fn segment(&mut self, draw: &SpriteDraw, a: Vec2, b: Vec2) {
        let d = b - a;
        let length = d.length().max(1.0);
        let mid = (a + b) * 0.5;
        let turns = d.y.atan2(d.x) / TAU;
        self.front.push(
            draw,
            &Sprite::new(region(self.lit.rope), mid.x - length * 0.5, mid.y - 0.5)
                .size(length, 1.0)
                .rotation(turns),
        );
    }

    /// The runner, the creatures, their marks and the dust.
    fn record_actors(&mut self, snap: &Snapshot<'_>, seconds: f32) {
        let runner = snap.runner;
        let p = runner.position();
        let feet = px(p.x.to_f32(), p.y.to_f32());
        let cell = runner_cell(&self.lit, runner, seconds);
        let lit = SpriteDraw::new(self.sprites).lit(true);
        self.front.push(
            &lit.layer(3),
            &Sprite::new(region(cell), feet.x - 8.0, feet.y - 24.0 + 1.0).flip_x(runner.facing < 0),
        );
        if let Some((tick, at)) = runner.landed {
            let age = snap.tick.saturating_sub(tick) as f32 / snap.rate;
            if age < 0.3 {
                let dust = self.glow.dust[((age / 0.1) as usize).min(2)];
                let at = px(at.x.to_f32(), at.y.to_f32());
                let fade = 1.0 - age / 0.3;
                for side in [-1.0f32, 1.0] {
                    self.front.push(
                        &SpriteDraw::new(self.glows).layer(7),
                        &Sprite::new(
                            region(dust),
                            at.x - 5.0 + side * (3.0 + age * 30.0),
                            at.y - 6.0,
                        )
                        .flip_x(side < 0.0)
                        .tint([
                            0.6 * fade,
                            0.58 * fade,
                            0.62 * fade,
                            0.6 * fade,
                        ]),
                    );
                }
            }
        }
        for creature in snap.creatures {
            let p = creature.position();
            let feet = px(p.x.to_f32(), p.y.to_f32());
            let moving = creature.velocity.x.to_f32().abs() > 0.2;
            let (cell, eyes) = match creature.species {
                Species::Slime => {
                    let cell = if creature.chasing || creature.alert > 0 {
                        self.lit.slime_alert
                    } else if moving || !creature.grounded {
                        self.lit.slime[((seconds * 8.0) as usize) % 4]
                    } else {
                        self.lit.slime[((seconds * 3.0) as usize) % 4]
                    };
                    (cell, Vec2::new(11.0, -7.0))
                }
                Species::Beetle => {
                    let frame = ((creature.stride.to_f32() / 0.18) as usize) % 4;
                    (self.lit.beetle[frame], Vec2::new(19.0 - 11.0, -6.0))
                }
            };
            let flip = creature.facing < 0;
            self.front.push(
                &lit.layer(2),
                &Sprite::new(
                    region(cell),
                    feet.x - cell.w as f32 * 0.5,
                    feet.y - cell.h as f32 + 1.0,
                )
                .flip_x(flip),
            );
            if creature.chasing {
                let eye = Vec2::new(
                    feet.x + if flip { -eyes.x } else { eyes.x } * 0.5,
                    feet.y + eyes.y,
                );
                self.front.push(
                    &SpriteDraw::new(self.glows)
                        .layer(6)
                        .blend(BlendMode::Additive),
                    &Sprite::new(region(self.glow.glow), eye.x - 9.0, eye.y - 9.0)
                        .size(18.0, 18.0)
                        .tint([0.7, 0.12, 0.08, 0.0]),
                );
                self.lighting.push_light(
                    &Light2d::point(eye, 34.0, Color::rgb(1.0, 0.25, 0.2))
                        .intensity(0.9)
                        .height(8.0),
                );
            }
            if creature.alert > 0 {
                let bubble = self.lit.bubble;
                let grown = (creature.alert as f32 / 6.0).min(1.0);
                let above = cell.h as f32 + 6.0 + 2.0 * (1.0 - grown);
                self.front.push(
                    &SpriteDraw::new(self.sprites).layer(8),
                    &Sprite::new(
                        region(bubble),
                        feet.x - 3.0,
                        feet.y - above - bubble.h as f32,
                    ),
                );
            }
        }
    }
}

/// The ground's outlines in layout pixels.
pub(crate) fn outline_pixels(loops: &[Vec<[f32; 2]>]) -> Vec<Vec<Vec2>> {
    loops
        .iter()
        .map(|l| l.iter().map(|p| px(p[0], p[1])).collect())
        .collect()
}

/// Choose a pose after motion has resolved contacts for this tick.
fn runner_cell(ids: &SpriteIds, runner: &super::actors::Runner, seconds: f32) -> Cell {
    let speed = runner.velocity.x.to_f32().abs();
    let stride = runner.stride.to_f32();
    if runner.pushing {
        ids.runner_push[((stride / 0.35) as usize) % 2]
    } else if !runner.grounded {
        if runner.velocity.y.to_f32() > 1.5 {
            ids.runner_jump
        } else {
            ids.runner_fall
        }
    } else if speed > 0.6 {
        ids.runner_run[((stride / 0.4) as usize) % 6]
    } else {
        ids.runner_idle[((seconds * 2.0) as usize) % 2]
    }
}

#[test]
fn the_runner_pushes_a_crate_and_shows_the_push_pose() -> Result<(), AppError> {
    use renew_fixed::{Fixed, Vec2 as SimVec2};
    let mut physics = Level::new(&TileSheet::new().ids)?.physics()?;
    let dt = Fixed::from_ratio(1, 60);
    for _ in 0..super::SETTLE_TICKS {
        physics.world.step(dt);
    }
    let mut runner = super::actors::Runner::new(SimVec2::new(
        Fixed::from_int(3),
        Fixed::from_int(super::top_of_row(22)),
    ));
    let mut tick = 0;
    while tick < 740 && !runner.pushing {
        runner.tick(&mut physics.world, tick, dt);
        physics.world.step(dt);
        tick += 1;
    }
    assert!(runner.pushing, "the scripted run never reached a crate");
    let ids = SpriteSheets::new().lit_ids;
    let pose = runner_cell(&ids, &runner, tick as f32 / 60.0);
    assert!(
        ids.runner_push
            .iter()
            .any(|c| (c.x, c.y) == (pose.x, pose.y))
    );
    Ok(())
}
