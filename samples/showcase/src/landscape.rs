//! A generated landscape: chunked terrain, a road swept along a path
//! with kerbs and lane dashes, trees and rocks scattered by Poisson
//! disc, lamp posts along the road, and a small garden of PBR and
//! cel-shaded props at its centre.
//!
//! Three looks over the same world:
//! - `day` — a low afternoon sun with cascaded shadows, a gradient sky,
//!   height fog, bloom, ambient occlusion and FXAA;
//! - `night` — moonlight, forty-eight shadowless lamp lights plus two
//!   shadowed spots, glowing bulbs, fog and heavy bloom;
//! - `hud` — the day look with a heads-up display drawn by the 2D canvas
//!   over the finished frame.

use renew_app::plugins::CanvasLayer;
use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_canvas::LinearGradient;
use renew_geom::path::{Path, PathBuilder};
use renew_geom::sweep::{Profile, SweepOptions, lathe, sweep, sweep_dashed};
use renew_geom::terrain::Heightfield;
use renew_geom::{primitives, scatter};
use renew_math::{Color, Mat4, Quat, Rect, Vec2, Vec3};
use renew_mesh::MeshData;
use renew_render::{
    Ambient, Billboard, BillboardBlend, DirectionalLight, Fog, FogMode, Frame, HeightFog, Light,
    LocalShadows, Material, MaterialHandle, MeshHandle, MeshOptions, Outline, OutlineColor,
    PointLight, Renderer, Sky, SpotLight, SunDisc, SunShadows, TextureDesc, TextureHandle,
    ToonParams, View,
};

use crate::common::{day_look, glow_pixels, hash01, mix, night_look, orbit, place, tinted};

/// Which look the landscape is drawn in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Day,
    Night,
    Hud,
    /// Cel-shaded ground, trees and rocks with ink outlines.
    Toon,
    /// A whole day in one period: the sun sets, the lamps come on, the
    /// moon crosses, the sun rises again.
    Cycle,
}

/// Half the side of the terrain, in metres.
pub(crate) const HALF: f32 = 64.0;

/// The radius of level lawn around the garden, so every camera in the
/// scene has a clear view of it.
const GARDEN_CLEAR: f32 = 26.0;

/// A skid pad: a disc of concrete on level ground cleared of trees,
/// with a cone at its middle for a car to circle (`drive --pad`).
#[derive(Clone, Copy)]
pub(crate) struct Pad {
    /// The middle of the pad, on its surface.
    pub(crate) centre: Vec3,
    /// The pad's radius, metres.
    pub(crate) radius: f32,
    /// The radius of the dashed circle painted round the cone, metres.
    pub(crate) line: f32,
}

/// The skid pad, south-west of the garden beyond the road's first bend:
/// its camera stands with the sun behind it and looks back across the
/// road toward the garden and the hills.
pub(crate) const SKID_PAD: Pad = Pad {
    centre: Vec3::new(-46.0, 0.03, -36.0),
    radius: 12.0,
    line: 4.7,
};

/// How far past the pad's edge the ground is level and free of trees,
/// metres: room for its camera.
const PAD_CLEAR: f32 = 8.0;

/// The line the road follows across the land, flat at road height.
pub(crate) fn road_path() -> Path {
    PathBuilder::new(Vec3::new(-26.0, 0.06, -64.0), Vec3::Z, Vec3::Y)
        .straight(18.0)
        .turn(26.0, 0.7)
        .s_bend(30.0, -14.0)
        .turn(30.0, -0.9)
        .straight(20.0)
        .turn(24.0, 0.5)
        .straight(30.0)
        .build()
}

/// Rolling hills, flattened to road level near the road, around the
/// garden at the centre and under the skid pad when there is one.
pub(crate) fn terrain(road: &Path, pad: Option<Pad>) -> Heightfield {
    Heightfield::from_fn(129, 129, 1.0, |x, z| {
        let (wx, wz) = (x - HALF, z - HALF);
        let hills = (wx * 0.07).sin() * (wz * 0.05).cos() * 3.2
            + (wx * 0.023 + wz * 0.031).sin() * 4.5
            + (wx * 0.17).sin() * (wz * 0.13).sin() * 0.6
            + 2.4;
        let road_distance = road.closest_point(Vec3::new(wx, 0.0, wz)).distance;
        let centre_distance = (wx * wx + wz * wz).sqrt();
        let pad_distance = pad.map_or(f32::MAX, |pad| {
            Vec2::new(wx - pad.centre.x, wz - pad.centre.z).length() - pad.radius - PAD_CLEAR
        });
        let near = (road_distance - 4.5)
            .min(centre_distance - GARDEN_CLEAR)
            .min(pad_distance);
        let blend = (near / 14.0).clamp(0.0, 1.0);
        let smooth = blend * blend * (3.0 - 2.0 * blend);
        hills.max(0.0) * smooth - 0.02
    })
}

/// The ground mesh: every chunk at full detail, coloured by height and
/// slope, from lush valley green to dry grass on the crests.
fn ground(field: &Heightfield) -> MeshData {
    let lush = [0.16, 0.36, 0.12, 1.0];
    let dry = [0.4, 0.42, 0.2, 1.0];
    let rock = [0.42, 0.4, 0.37, 1.0];
    let mut all = MeshData::default();
    let (chunks_x, chunks_z) = field.chunk_count(32);
    for z in 0..chunks_z {
        for x in 0..chunks_x {
            let chunk = field.chunk_mesh(x, z, 32, 0, 1.0);
            place(
                &mut all,
                &chunk,
                &Mat4::from_translation(Vec3::new(-HALF, 0.0, -HALF)),
            );
        }
    }
    all.colors = all
        .positions
        .iter()
        .zip(&all.normals)
        .enumerate()
        .map(|(index, (position, normal))| {
            let height = (position[1] / 7.0).clamp(0.0, 1.0);
            let speckle = hash01(index as u32) * 0.12;
            let grass = mix(lush, dry, height * 0.8 + speckle);
            mix(grass, rock, ((0.92 - normal[1]) * 5.0).clamp(0.0, 1.0))
        })
        .collect();
    all
}

/// The road: an asphalt deck with a raised kerb on either side, and
/// white dashes down the middle.
fn road(path: &Path) -> MeshData {
    let slab = |left: f32, right: f32, top: f32, color: [f32; 4]| {
        Profile::polygon(&[
            Vec2::new(left, -0.3),
            Vec2::new(right, -0.3),
            Vec2::new(right, top),
            Vec2::new(left, top),
        ])
        .with_color(color)
    };
    let profile = slab(-3.2, 3.2, 0.0, [0.11, 0.11, 0.12, 1.0])
        .combined(&slab(3.2, 3.7, 0.14, [0.62, 0.6, 0.56, 1.0]))
        .combined(&slab(-3.7, -3.2, 0.14, [0.62, 0.6, 0.56, 1.0]));
    let mut deck = sweep(&profile, path, &SweepOptions::default());
    let dashes = sweep_dashed(
        &Profile::ribbon(0.16).with_color([0.92, 0.9, 0.82, 1.0]),
        &path.offset(0.0, 0.012),
        &SweepOptions::default(),
        2.5,
        3.5,
    );
    place(&mut deck, &dashes, &Mat4::IDENTITY);
    deck
}

/// One tree: a trunk and two stacked cones, with a little variety from
/// `seed`.
fn tree(seed: u32) -> MeshData {
    let height = 0.8 + hash01(seed) * 0.6;
    let leaf = mix(
        [0.07, 0.22, 0.08, 1.0],
        [0.2, 0.34, 0.1, 1.0],
        hash01(seed + 7),
    );
    let mut all = tinted(
        primitives::cylinder(0.18, 1.4, 8, true),
        [0.24, 0.16, 0.1, 1.0],
    );
    let lower = tinted(primitives::cone(1.5, 2.6, 10, true), leaf);
    let upper = tinted(
        primitives::cone(1.05, 2.0, 10, true),
        mix(leaf, [0.3, 0.42, 0.14, 1.0], 0.3),
    );
    place(
        &mut all,
        &lower,
        &Mat4::from_translation(Vec3::new(0.0, 1.3, 0.0)),
    );
    place(
        &mut all,
        &upper,
        &Mat4::from_translation(Vec3::new(0.0, 2.6, 0.0)),
    );
    let mut scaled = MeshData::default();
    place(
        &mut scaled,
        &all,
        &Mat4::from_scale(Vec3::new(height, height, height)),
    );
    scaled
}

/// Trees and rocks over the land, kept off the road and out of the
/// garden.
fn vegetation(field: &Heightfield, road: &Path, pad: Option<Pad>) -> Result<MeshData, AppError> {
    let mut all = MeshData::default();
    let points = scatter::poisson_disc(
        Vec2::new(2.0, 2.0),
        Vec2::new(2.0 * HALF - 2.0, 2.0 * HALF - 2.0),
        4.2,
        11,
    )
    .context("scattering trees")?;
    for (index, p) in points.iter().enumerate() {
        let (x, z) = (p.x - HALF, p.y - HALF);
        let at = Vec3::new(x, field.height_at(p.x, p.y) - 0.1, z);
        let on_pad = pad.is_some_and(|pad| {
            Vec2::new(x - pad.centre.x, z - pad.centre.z).length() < pad.radius + PAD_CLEAR + 1.5
        });
        if road.closest_point(at).distance < 7.5
            || (x * x + z * z).sqrt() < GARDEN_CLEAR - 2.0
            || on_pad
        {
            continue;
        }
        let seed = index as u32;
        let turn = Quat::from_rotation_y(hash01(seed + 3) * core::f32::consts::TAU);
        if hash01(seed + 11) < 0.16 {
            let mut rock = tinted(
                primitives::icosphere(0.9, 1),
                mix(
                    [0.36, 0.35, 0.33, 1.0],
                    [0.5, 0.47, 0.42, 1.0],
                    hash01(seed + 5),
                ),
            );
            renew_geom::ops::compute_normals_crease(&mut rock, 0.2);
            let size = 0.6 + hash01(seed + 9) * 1.2;
            place(
                &mut all,
                &rock,
                &Mat4::from_trs(at, turn, Vec3::new(size * 1.4, size * 0.7, size)),
            );
        } else {
            place(&mut all, &tree(seed), &Mat4::from_trs(at, turn, Vec3::ONE));
        }
    }
    Ok(all)
}

/// Lamp posts at even spacing along both sides of the road; returns the
/// posts' mesh and the position of every bulb.
fn lamps(road: &Path) -> (MeshData, Vec<Vec3>) {
    let mut posts = MeshData::default();
    let mut bulbs = Vec::new();
    let pole = tinted(
        primitives::cylinder(0.08, 4.2, 10, true),
        [0.16, 0.17, 0.19, 1.0],
    );
    let arm = tinted(
        primitives::cuboid(Vec3::new(0.08, 0.08, 1.1)),
        [0.16, 0.17, 0.19, 1.0],
    );
    let count = 24;
    for (index, frame) in road.sample_even(count).into_iter().enumerate() {
        let side = if index % 2 == 0 { 4.4 } else { -4.4 };
        let foot = frame.point(side, 0.0);
        place(
            &mut posts,
            &pole,
            &Mat4::from_translation(foot + Vec3::new(0.0, 2.1, 0.0)),
        );
        let inward = (frame.point(0.0, 0.0) - foot).normalize();
        let head = foot + Vec3::new(0.0, 4.1, 0.0) + inward * 0.5;
        let yaw = Quat::from_rotation_y(inward.x.atan2(inward.z));
        place(&mut posts, &arm, &Mat4::from_trs(head, yaw, Vec3::ONE));
        bulbs.push(foot + Vec3::new(0.0, 3.95, 0.0) + inward * 0.95);
    }
    (posts, bulbs)
}

/// The skid pad: a slab of concrete with a painted border and an
/// orange cone at its middle.
fn pad_mesh(pad: Pad) -> MeshData {
    let mut all = MeshData::default();
    let top = pad.centre.y;
    let paint = [0.86, 0.84, 0.78, 1.0];
    let slab = tinted(
        primitives::cylinder(pad.radius, 0.3, 128, true),
        [0.29, 0.29, 0.28, 1.0],
    );
    place(
        &mut all,
        &slab,
        &Mat4::from_translation(Vec3::new(pad.centre.x, top - 0.15, pad.centre.z)),
    );
    let border = tinted(
        primitives::annulus(pad.radius - 0.55, pad.radius - 0.4, 128),
        paint,
    );
    place(
        &mut all,
        &border,
        &Mat4::from_translation(Vec3::new(pad.centre.x, top + 0.01, pad.centre.z)),
    );
    // The circle to drive round, in dashes.
    let dashes = 36;
    let dash = tinted(
        primitives::cuboid(Vec3::new(
            core::f32::consts::TAU * pad.line / dashes as f32 * 0.55,
            0.004,
            0.12,
        )),
        paint,
    );
    for index in 0..dashes {
        let angle = index as f32 / dashes as f32 * core::f32::consts::TAU;
        let at = Vec3::new(
            pad.centre.x + angle.cos() * pad.line,
            top + 0.008,
            pad.centre.z + angle.sin() * pad.line,
        );
        // Each dash lies along the circle: its long side across the radius's normal.
        place(
            &mut all,
            &dash,
            &Mat4::from_trs(
                at,
                Quat::from_rotation_y(-angle - core::f32::consts::FRAC_PI_2),
                Vec3::ONE,
            ),
        );
    }
    let orange = [0.95, 0.32, 0.06, 1.0];
    let base = tinted(
        primitives::cuboid(Vec3::new(0.46, 0.04, 0.46)),
        [0.12, 0.12, 0.13, 1.0],
    );
    let foot = Vec3::new(pad.centre.x, top, pad.centre.z);
    place(
        &mut all,
        &base,
        &Mat4::from_translation(foot + Vec3::new(0.0, 0.02, 0.0)),
    );
    // The cone in three bands: orange, a white reflective collar, orange.
    let bands: [(f32, f32, f32, f32, [f32; 4]); 3] = [
        (0.04, 0.34, 0.19, 0.12, orange),
        (0.34, 0.48, 0.12, 0.085, [0.94, 0.94, 0.92, 1.0]),
        (0.48, 0.72, 0.085, 0.03, orange),
    ];
    for (low, high, bottom, top_radius, color) in bands {
        let band = tinted(
            primitives::frustum(bottom, top_radius, high - low, 32, 1, true),
            color,
        );
        place(
            &mut all,
            &band,
            &Mat4::from_translation(foot + Vec3::new(0.0, low.midpoint(high), 0.0)),
        );
    }
    all
}

/// Everything the garden at the centre is drawn with.
struct Garden {
    plinth: MeshHandle,
    urn: MeshHandle,
    sphere: MeshHandle,
    block: MeshHandle,
    ring: MeshHandle,
    stone: MaterialHandle,
    bronze: MaterialHandle,
    chrome: MaterialHandle,
    toon_red: MaterialHandle,
    toon_teal: MaterialHandle,
    toon_gold: MaterialHandle,
    glazed: MaterialHandle,
}

impl Garden {
    fn new(renderer: &mut Renderer) -> Result<Self, AppError> {
        let urn_outline = [
            Vec2::new(0.0, 2.2),
            Vec2::new(0.55, 2.2),
            Vec2::new(0.42, 1.9),
            Vec2::new(0.75, 1.3),
            Vec2::new(0.5, 0.45),
            Vec2::new(0.62, 0.0),
            Vec2::new(0.0, 0.0),
        ];
        let toon = |color: [f32; 4], bands: u32| Material {
            outline: Some(Outline {
                width: 0.035,
                color: OutlineColor::Darken {
                    factor: 0.25,
                    saturation: 1.2,
                },
                ..Outline::default()
            }),
            ..Material::toon(
                color,
                ToonParams {
                    rim_strength: 0.5,
                    rim_color: [1.0, 0.93, 0.8],
                    specular_strength: 0.8,
                    specular_size: 0.2,
                    shadow_tint: [0.42, 0.42, 0.7],
                    ..ToonParams::bands(bands)
                },
            )
        };
        let smooth = MeshOptions {
            smooth_outline_normals: true,
            ..MeshOptions::default()
        };
        Ok(Self {
            plinth: renderer
                .create_mesh(&primitives::cylinder(9.0, 0.3, 64, true))
                .context("plinth")?,
            urn: renderer
                .create_mesh(&lathe(&urn_outline, 48, core::f32::consts::TAU))
                .context("urn")?,
            sphere: renderer
                .create_mesh(&primitives::uv_sphere(0.7, 48, 24))
                .context("sphere")?,
            block: renderer
                .create_mesh_with(
                    &primitives::rounded_box(Vec3::new(1.4, 1.4, 1.4), 0.18, 4),
                    &smooth,
                )
                .context("block")?,
            ring: renderer
                .create_mesh(&primitives::torus(1.3, 0.22, 64, 24))
                .context("ring")?,
            stone: renderer
                .create_material(&Material::pbr([0.62, 0.6, 0.56, 1.0], 0.0, 0.8))
                .context("stone")?,
            bronze: renderer
                .create_material(&Material::pbr([0.86, 0.58, 0.34, 1.0], 1.0, 0.32))
                .context("bronze")?,
            chrome: renderer
                .create_material(&Material::pbr([0.95, 0.95, 0.97, 1.0], 1.0, 0.08))
                .context("chrome")?,
            toon_red: renderer
                .create_material(&toon([0.9, 0.3, 0.22, 1.0], 2))
                .context("toon red")?,
            toon_teal: renderer
                .create_material(&Material {
                    flat_shading: true,
                    ..toon([0.2, 0.66, 0.72, 1.0], 3)
                })
                .context("toon teal")?,
            toon_gold: renderer
                .create_material(&toon([0.95, 0.74, 0.22, 1.0], 3))
                .context("toon gold")?,
            glazed: renderer
                .create_material(&Material::pbr([0.12, 0.2, 0.48, 1.0], 0.0, 0.18))
                .context("glazed")?,
        })
    }

    /// Draws the garden; the chrome ring only when it has a `spin`.
    fn draw(&self, frame: &mut Frame, spin: Option<f32>) {
        frame.draw(
            self.plinth,
            self.stone,
            Mat4::from_translation(Vec3::new(0.0, 0.0, 0.0)),
        );
        frame.draw(
            self.urn,
            self.bronze,
            Mat4::from_translation(Vec3::new(0.0, 0.3, 0.0)),
        );
        if let Some(spin) = spin {
            frame.draw(
                self.ring,
                self.chrome,
                Mat4::from_trs(
                    Vec3::new(0.0, 3.6, 0.0),
                    Quat::from_rotation_y(spin) * Quat::from_axis_angle(Vec3::X, 1.2),
                    Vec3::ONE,
                ),
            );
        }
        let placements: [(f32, f32, MeshHandle, MaterialHandle, f32); 6] = [
            (0.0, 5.4, self.sphere, self.toon_red, 0.7),
            (1.05, 5.6, self.block, self.toon_teal, 0.7),
            (2.1, 5.2, self.sphere, self.glazed, 0.7),
            (3.15, 5.6, self.block, self.toon_gold, 0.7),
            (4.2, 5.4, self.sphere, self.chrome, 0.7),
            (5.25, 5.6, self.block, self.toon_red, 0.7),
        ];
        for (angle, radius, mesh, material, lift) in placements {
            let at = Vec3::new(angle.sin() * radius, 0.3 + lift, angle.cos() * radius);
            frame.draw(
                mesh,
                material,
                Mat4::from_trs(at, Quat::from_rotation_y(angle + 0.4), Vec3::ONE),
            );
        }
    }
}

/// The landscape scene.
pub(crate) struct Landscape {
    look: Look,
    road: Path,
    ground: MeshHandle,
    road_mesh: MeshHandle,
    plants: MeshHandle,
    posts: MeshHandle,
    bulb: MeshHandle,
    painted: MaterialHandle,
    asphalt: MaterialHandle,
    lamp_glass: MaterialHandle,
    glow: TextureHandle,
    bulbs: Vec<Vec3>,
    garden: Garden,
    /// The skid pad, when the scene has one.
    pad: Option<MeshHandle>,
    /// Seconds in one day of the `Cycle` look.
    period: f32,
}

/// Smooth 0..1 ramp of `x` between `low` and `high`.
fn ramp(x: f32, low: f32, high: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Linear interpolation between two colours.
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let m = mix([a[0], a[1], a[2], 1.0], [b[0], b[1], b[2], 1.0], t);
    [m[0], m[1], m[2]]
}

impl Landscape {
    /// Sets the length of the `Cycle` look's day, in seconds.
    pub(crate) fn with_period(mut self, period: f32) -> Self {
        self.period = period;
        self
    }

    pub(crate) fn new(renderer: &mut Renderer, look: Look) -> Result<Self, AppError> {
        Self::build(renderer, look, None)
    }

    /// The landscape with `pad` laid on level ground among its hills.
    pub(crate) fn with_pad(
        renderer: &mut Renderer,
        look: Look,
        pad: Pad,
    ) -> Result<Self, AppError> {
        Self::build(renderer, look, Some(pad))
    }

    fn build(renderer: &mut Renderer, look: Look, pad: Option<Pad>) -> Result<Self, AppError> {
        let path = road_path();
        let field = terrain(&path, pad);
        let (posts, bulbs) = lamps(&path);
        let glow = glow_pixels(64);
        Ok(Self {
            look,
            ground: renderer.create_mesh(&ground(&field)).context("ground")?,
            road_mesh: renderer.create_mesh(&road(&path)).context("road")?,
            plants: renderer
                .create_mesh(&vegetation(&field, &path, pad)?)
                .context("vegetation")?,
            posts: renderer.create_mesh(&posts).context("lamp posts")?,
            bulb: renderer
                .create_mesh(&primitives::uv_sphere(0.16, 16, 8))
                .context("bulb")?,
            painted: renderer
                .create_material(&if look == Look::Toon {
                    Material {
                        outline: Some(Outline {
                            width: 0.05,
                            color: OutlineColor::Darken {
                                factor: 0.3,
                                saturation: 1.3,
                            },
                            ..Outline::default()
                        }),
                        ..Material::toon(
                            [1.0, 1.0, 1.0, 1.0],
                            ToonParams {
                                shadow_tint: [0.45, 0.45, 0.78],
                                rim_strength: 0.35,
                                rim_color: [1.0, 0.9, 0.75],
                                ..ToonParams::bands(2)
                            },
                        )
                    }
                } else {
                    Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.85)
                })
                .context("painted")?,
            asphalt: renderer
                .create_material(&Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.55))
                .context("asphalt")?,
            lamp_glass: renderer
                .create_material(&Material {
                    emissive: [1.0, 0.72, 0.38],
                    emissive_strength: if look == Look::Night { 24.0 } else { 0.0 },
                    ..Material::pbr([0.9, 0.85, 0.75, 1.0], 0.0, 0.3)
                })
                .context("lamp glass")?,
            glow: renderer
                .create_texture(&TextureDesc::srgb(64, 64, &glow))
                .context("glow texture")?,
            bulbs,
            garden: Garden::new(renderer)?,
            pad: match pad {
                Some(pad) => Some(renderer.create_mesh(&pad_mesh(pad)).context("skid pad")?),
                None => None,
            },
            road: path,
            period: 8.0,
        })
    }

    /// Draws the scene as it stands `seconds` into the run.
    pub(crate) fn render(&self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let phase = (seconds / self.period).fract();
        if self.look == Look::Cycle {
            // The lamps' glass glows as the daylight goes.
            let dark = 1.0 - Self::daylight(phase);
            if let Some(renderer) = ctx.resources.get_mut::<Renderer>() {
                let glass = Material {
                    emissive: [1.0, 0.72, 0.38],
                    emissive_strength: 24.0 * dark,
                    ..Material::pbr([0.9, 0.85, 0.75, 1.0], 0.0, 0.3)
                };
                renderer
                    .set_material(self.lamp_glass, &glass)
                    .context("lamp glass")?;
            }
        }
        let sway = crate::common::sway(ctx, phase * core::f32::consts::TAU);
        let frame = ctx.resources.require_mut::<Frame>()?;
        let (target, radius, height, start) = match self.look {
            Look::Day | Look::Toon => (Vec3::new(0.0, 1.5, 0.0), 17.5, 5.2, 0.62),
            Look::Night => (Vec3::new(-2.0, 1.4, 4.0), 21.0, 5.0, 2.2),
            Look::Hud => (Vec3::new(0.0, 1.8, 0.0), 15.0, 4.2, 0.95),
            Look::Cycle => (Vec3::new(4.0, 1.0, 6.0), 30.0, 9.0, 0.35),
        };
        let angle = if self.look == Look::Cycle {
            start + 0.6 * sway
        } else {
            start + seconds * 0.09
        };
        let mut view = View::new(
            orbit(target, radius, height, angle),
            Mat4::perspective(0.95, aspect, 0.2, 400.0),
        );
        view.prepass = true;
        frame.views.push(view);

        match self.look {
            Look::Day | Look::Hud | Look::Toon => Self::light_day(frame),
            Look::Night => self.light_night(frame),
            Look::Cycle => self.light_cycle(frame, phase),
        }

        self.draw_world(frame, Some(seconds * 0.6));

        if self.look == Look::Hud {
            self.hud(ctx, seconds, angle)?;
        }
        Ok(())
    }

    /// How far `point` is from the middle of the road, in metres.
    pub(crate) fn road_distance(&self, point: Vec3) -> f32 {
        self.road.closest_point(point).distance
    }

    /// Draws the land, the road, the trees, the lamp posts and the
    /// garden, with the garden's ring turned `spin` radians (no ring
    /// without one).
    pub(crate) fn draw_world(&self, frame: &mut Frame, spin: Option<f32>) {
        frame.draw(self.ground, self.painted, Mat4::IDENTITY);
        frame.draw(self.road_mesh, self.asphalt, Mat4::IDENTITY);
        frame.draw(self.plants, self.painted, Mat4::IDENTITY);
        frame.draw(self.posts, self.painted, Mat4::IDENTITY);
        for bulb in &self.bulbs {
            frame.draw(self.bulb, self.lamp_glass, Mat4::from_translation(*bulb));
        }
        self.garden.draw(frame, spin);
        if let Some(pad) = self.pad {
            frame.draw(pad, self.painted, Mat4::IDENTITY);
        }
    }

    pub(crate) fn light_day(frame: &mut Frame) {
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(0.55, -0.42, 0.62).normalize(),
            color: [1.0, 0.9, 0.76],
            illuminance: 2.9,
            shadows: Some(SunShadows {
                distance: 90.0,
                tint: [0.06, 0.08, 0.18],
                ..SunShadows::default()
            }),
        });
        frame.environment.ambient = Ambient::Trilight {
            sky: [0.2, 0.28, 0.46],
            equator: [0.15, 0.15, 0.14],
            ground: [0.06, 0.06, 0.045],
        };
        frame.environment.sky = Sky::Gradient {
            zenith: [0.08, 0.22, 0.6],
            horizon: [0.6, 0.7, 0.84],
            ground: [0.2, 0.2, 0.18],
            horizon_sharpness: 4.0,
            sun_disc: Some(SunDisc {
                angular_radius: 0.025,
                intensity: 40.0,
                glow: 0.35,
            }),
        };
        frame.environment.fog = Fog {
            mode: FogMode::Exponential,
            color: [0.6, 0.68, 0.8],
            start: 25.0,
            density: 0.004,
            max_opacity: 0.7,
            height: Some(HeightFog {
                base: 0.0,
                falloff: 0.45,
                density: 0.006,
            }),
            sun_scatter: 0.5,
            affect_sky: false,
            ..Fog::default()
        };
        frame.post = Some(day_look());
    }

    /// Where the sun is at `phase` of the day (a unit vector toward it).
    /// Phase 0 is mid-afternoon; the sun sets, stays down for about a
    /// third of the day and rises on the other side.
    fn sun_position(phase: f32) -> Vec3 {
        let angle = 0.2 - phase * core::f32::consts::TAU;
        Vec3::new(
            angle.cos() * 0.8,
            angle.sin() * 0.85 + 0.42,
            angle.cos() * 0.35 + 0.3,
        )
        .normalize()
    }

    /// How much daylight there is at `phase`: 1 by day, 0 at night.
    fn daylight(phase: f32) -> f32 {
        ramp(Self::sun_position(phase).y, -0.1, 0.1)
    }

    /// The light of `phase` of a whole day: the sun and a moon, the sky,
    /// the fog, and the lamps fading in as the daylight goes.
    fn light_cycle(&self, frame: &mut Frame, phase: f32) {
        let sun = Self::sun_position(phase);
        let day = Self::daylight(phase);
        let dark = 1.0 - day;
        // Golden light near the horizon, either side of it.
        let golden = (1.0 - sun.y.abs() / 0.3).clamp(0.0, 1.0);
        let (direction, color, illuminance) = if sun.y >= 0.0 {
            (
                -sun,
                mix3([1.0, 0.5, 0.26], [1.0, 0.92, 0.8], ramp(sun.y, 0.05, 0.45)),
                3.0 * ramp(sun.y, -0.01, 0.07),
            )
        } else {
            (sun, [0.55, 0.65, 1.0], 0.3 * ramp(-sun.y, 0.0, 0.2))
        };
        frame.sun = Some(DirectionalLight {
            direction,
            color,
            illuminance,
            shadows: Some(SunShadows {
                distance: 90.0,
                tint: mix3([0.0, 0.0, 0.0], [0.06, 0.08, 0.18], day),
                ..SunShadows::default()
            }),
        });
        frame.environment.ambient = Ambient::Trilight {
            sky: mix3([0.024, 0.032, 0.06], [0.2, 0.28, 0.46], day),
            equator: mix3([0.016, 0.02, 0.032], [0.15, 0.15, 0.14], day),
            ground: mix3([0.004, 0.004, 0.006], [0.06, 0.06, 0.045], day),
        };
        let sunset = mix3([0.0; 3], [1.0, 0.45, 0.2], golden * ramp(sun.y, -0.15, 0.0));
        let horizon = mix3([0.03, 0.04, 0.08], [0.6, 0.7, 0.84], day);
        frame.environment.sky = Sky::Gradient {
            zenith: mix3([0.004, 0.007, 0.02], [0.08, 0.22, 0.6], day),
            horizon: [
                horizon[0] + sunset[0],
                horizon[1] + sunset[1],
                horizon[2] + sunset[2],
            ],
            ground: mix3([0.01, 0.01, 0.012], [0.2, 0.2, 0.18], day),
            horizon_sharpness: 4.0,
            sun_disc: (sun.y > -0.05).then_some(SunDisc {
                angular_radius: 0.03,
                intensity: 40.0 * day,
                glow: 0.35 + 0.4 * golden,
            }),
        };
        frame.environment.fog = Fog {
            mode: FogMode::Exponential,
            color: mix3(
                mix3([0.025, 0.035, 0.07], [0.6, 0.68, 0.8], day),
                [0.9, 0.55, 0.35],
                golden * day * 0.7,
            ),
            start: 20.0,
            density: 0.004 + 0.006 * dark,
            max_opacity: 0.75,
            height: Some(HeightFog {
                base: 0.0,
                falloff: 0.45,
                density: 0.006 + 0.012 * dark,
            }),
            sun_scatter: 0.5 * day,
            affect_sky: false,
            ..Fog::default()
        };
        if dark > 0.01 {
            for (index, bulb) in self.bulbs.iter().enumerate() {
                let warm = if index % 5 == 0 {
                    [0.55, 0.75, 1.0]
                } else {
                    [1.0, 0.66, 0.32]
                };
                frame.lights.push(Light::Point(PointLight {
                    position: *bulb - Vec3::new(0.0, 0.25, 0.0),
                    color: warm,
                    intensity: 9.0 * dark,
                    range: 11.0,
                    ..PointLight::default()
                }));
                frame.billboards.push(Billboard {
                    position: *bulb,
                    size: [1.1, 1.1],
                    color: [warm[0] * 2.5, warm[1] * 2.5, warm[2] * 2.5, dark],
                    texture: Some(self.glow),
                    blend: BillboardBlend::Additive,
                    ..Billboard::default()
                });
            }
        }
        let mut post = day_look();
        post.bloom.intensity *= 1.0 + 0.6 * dark;
        frame.post = Some(post);
    }

    /// Moonlight, the lamps, the fireflies and the two spot lights.
    pub(crate) fn light_night(&self, frame: &mut Frame) {
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(-0.3, -0.7, -0.5).normalize(),
            color: [0.55, 0.65, 1.0],
            illuminance: 0.16,
            shadows: Some(SunShadows {
                distance: 70.0,
                tint: [0.0, 0.0, 0.0],
                ..SunShadows::default()
            }),
        });
        frame.environment.ambient = Ambient::Constant([0.012, 0.016, 0.03]);
        frame.environment.sky = Sky::Gradient {
            zenith: [0.004, 0.007, 0.02],
            horizon: [0.03, 0.04, 0.08],
            ground: [0.01, 0.01, 0.012],
            horizon_sharpness: 3.0,
            sun_disc: None,
        };
        frame.environment.fog = Fog {
            mode: FogMode::Exponential,
            color: [0.025, 0.035, 0.07],
            start: 8.0,
            density: 0.02,
            max_opacity: 0.92,
            height: Some(HeightFog {
                base: 0.0,
                falloff: 0.5,
                density: 0.03,
            }),
            affect_sky: true,
            ..Fog::default()
        };
        for (index, bulb) in self.bulbs.iter().enumerate() {
            let warm = if index % 5 == 0 {
                [0.55, 0.75, 1.0]
            } else {
                [1.0, 0.66, 0.32]
            };
            frame.lights.push(Light::Point(PointLight {
                position: *bulb - Vec3::new(0.0, 0.25, 0.0),
                color: warm,
                intensity: 9.0,
                range: 11.0,
                ..PointLight::default()
            }));
            frame.billboards.push(Billboard {
                position: *bulb,
                size: [1.1, 1.1],
                color: [warm[0] * 2.5, warm[1] * 2.5, warm[2] * 2.5, 1.0],
                texture: Some(self.glow),
                blend: BillboardBlend::Additive,
                ..Billboard::default()
            });
        }
        // Fireflies over the garden: small coloured lights with glows.
        for index in 0..24_u32 {
            let around = hash01(index) * core::f32::consts::TAU;
            let reach = 3.0 + hash01(index + 40) * 6.0;
            let position = Vec3::new(
                around.sin() * reach,
                0.6 + hash01(index + 80) * 2.2,
                around.cos() * reach,
            );
            let color = mix(
                [0.5, 1.0, 0.35, 1.0],
                [1.0, 0.85, 0.3, 1.0],
                hash01(index + 120),
            );
            frame.lights.push(Light::Point(PointLight {
                position,
                color: [color[0], color[1], color[2]],
                intensity: 1.6,
                range: 2.5,
                ..PointLight::default()
            }));
            frame.billboards.push(Billboard {
                position,
                size: [0.28, 0.28],
                color: [color[0] * 6.0, color[1] * 6.0, color[2] * 6.0, 1.0],
                texture: Some(self.glow),
                blend: BillboardBlend::Additive,
                ..Billboard::default()
            });
        }
        // Two shadowed spot lights wash the garden.
        for (x, z, color) in [(-6.0, 6.0, [1.0, 0.8, 0.55]), (6.5, -5.0, [0.6, 0.75, 1.0])] {
            let position = Vec3::new(x, 7.0, z);
            frame.lights.push(Light::Spot(SpotLight {
                position,
                direction: (Vec3::new(0.0, 0.8, 0.0) - position).normalize(),
                color,
                intensity: 60.0,
                range: 16.0,
                inner_angle: 0.35,
                outer_angle: 0.6,
                shadows: Some(LocalShadows::default()),
                layers: u32::MAX,
            }));
        }
        frame.post = Some(night_look());
    }

    /// A heads-up display over the frame: vitals, a minimap with the
    /// road on it, ability slots with cooldowns, a crosshair and pips.
    fn hud(&self, ctx: &mut Context, seconds: f32, heading: f32) -> Result<(), AppError> {
        let canvas = ctx.resources.require_mut::<CanvasLayer>()?;
        let size = canvas.size();
        let panel = Color::rgba(0.02, 0.03, 0.05, 0.72);
        let rim = Color::rgba(1.0, 1.0, 1.0, 0.16);

        // Vitals, top left.
        let bars = [
            (
                0.72,
                Color::rgba(0.9, 0.24, 0.22, 1.0),
                Color::rgba(0.98, 0.45, 0.35, 1.0),
            ),
            (
                0.46,
                Color::rgba(0.2, 0.7, 0.36, 1.0),
                Color::rgba(0.45, 0.88, 0.5, 1.0),
            ),
            (
                0.88,
                Color::rgba(0.2, 0.42, 0.95, 1.0),
                Color::rgba(0.45, 0.66, 1.0, 1.0),
            ),
        ];
        canvas.fill_rounded_rect(Rect::from_xywh(24.0, 24.0, 300.0, 104.0), 12.0, panel);
        for (row, (fill, from, to)) in bars.into_iter().enumerate() {
            let y = 42.0 + row as f32 * 26.0;
            let track = Rect::from_xywh(44.0, y, 260.0, 14.0);
            canvas.fill_rounded_rect(track, 7.0, Color::rgba(1.0, 1.0, 1.0, 0.08));
            let filled = Rect::from_xywh(44.0, y, 260.0 * fill, 14.0);
            canvas.fill_rounded_rect(filled, 7.0, LinearGradient::horizontal(filled, from, to));
        }

        // Minimap, top right: the land, the road, the garden and you.
        let centre = Vec2::new(size.x - 112.0, 112.0);
        let radius = 84.0;
        canvas.fill_circle(centre, radius + 6.0, panel);
        canvas.fill_circle(centre, radius, Color::rgba(0.1, 0.2, 0.1, 0.9));
        canvas.save();
        canvas.clip_rounded_rect(
            Rect::from_xywh(
                centre.x - radius,
                centre.y - radius,
                radius * 2.0,
                radius * 2.0,
            ),
            radius,
        );
        let scale = radius / 40.0;
        let (sin, cos) = heading.sin_cos();
        let to_map = |p: Vec3| {
            let x = p.x * cos - p.z * sin;
            let z = p.x * sin + p.z * cos;
            centre + Vec2::new(-x, z) * scale
        };
        let road_points: Vec<Vec2> = self
            .road
            .sample_even(96)
            .iter()
            .map(|frame| to_map(frame.position))
            .collect();
        canvas.polyline(&road_points, false, 7.0, Color::rgba(0.75, 0.74, 0.7, 0.95));
        canvas.fill_circle(
            to_map(Vec3::ZERO),
            9.0 * scale,
            Color::rgba(0.6, 0.58, 0.54, 0.9),
        );
        for bulb in &self.bulbs {
            canvas.fill_circle(to_map(*bulb), 2.2, Color::rgba(1.0, 0.8, 0.4, 0.9));
        }
        canvas.restore();
        canvas.stroke_circle(centre, radius, 2.0, rim);
        let player = centre + Vec2::new(0.0, 16.0);
        canvas.fill_triangle(
            player + Vec2::new(0.0, -9.0),
            player + Vec2::new(6.5, 7.0),
            player + Vec2::new(-6.5, 7.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
        );
        let north = centre + Vec2::new(0.0, -radius - 1.0);
        canvas.fill_triangle(
            north + Vec2::new(0.0, -8.0),
            north + Vec2::new(6.0, 4.0),
            north + Vec2::new(-6.0, 4.0),
            Color::rgba(0.95, 0.35, 0.3, 1.0),
        );

        // Ability slots with cooldown sweeps, bottom centre.
        let slot = 64.0;
        let gap = 14.0;
        let row_width = slot * 4.0 + gap * 3.0;
        let left = (size.x - row_width) * 0.5;
        let top = size.y - slot - 32.0;
        let accents = [
            Color::rgba(0.95, 0.45, 0.3, 1.0),
            Color::rgba(0.3, 0.6, 1.0, 1.0),
            Color::rgba(0.35, 0.85, 0.5, 1.0),
            Color::rgba(0.75, 0.45, 0.95, 1.0),
        ];
        for (index, accent) in accents.into_iter().enumerate() {
            let x = left + index as f32 * (slot + gap);
            let rect = Rect::from_xywh(x, top, slot, slot);
            canvas.fill_rounded_rect(rect, 10.0, panel);
            let middle = Vec2::new(x + slot * 0.5, top + slot * 0.5);
            canvas.fill_circle(middle, 18.0, accent);
            let cooldown = [0.0, 0.62, 0.3, 0.0][index];
            if cooldown > 0.0 {
                let left_over = (cooldown - seconds * 0.12).max(0.0);
                canvas.fill_pie(
                    middle,
                    30.0,
                    -core::f32::consts::FRAC_PI_2,
                    core::f32::consts::TAU * left_over,
                    Color::rgba(0.0, 0.0, 0.0, 0.62),
                );
            }
            let border = if index == 0 {
                Color::rgba(1.0, 0.8, 0.3, 1.0)
            } else {
                rim
            };
            canvas.stroke_rounded_rect(rect, 10.0, 2.0, border);
        }

        // Crosshair.
        let aim = Vec2::new(size.x * 0.5, size.y * 0.5);
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            let along = Vec2::new(dx, dy);
            canvas.line(
                aim + along * 7.0,
                aim + along * 15.0,
                2.0,
                Color::rgba(1.0, 1.0, 1.0, 0.85),
            );
        }
        canvas.fill_circle(aim, 2.0, Color::rgba(1.0, 1.0, 1.0, 0.9));

        // Ammunition pips, bottom right.
        for pip in 0..10 {
            let x = size.x - 40.0 - pip as f32 * 16.0;
            let lit = pip >= 3;
            let color = if lit {
                Color::rgba(0.4, 0.7, 1.0, 1.0)
            } else {
                Color::rgba(1.0, 1.0, 1.0, 0.15)
            };
            canvas.fill_rounded_rect(Rect::from_xywh(x, size.y - 52.0, 10.0, 20.0), 3.0, color);
        }
        Ok(())
    }
}
