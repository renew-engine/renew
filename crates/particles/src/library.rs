//! Ready-made effects, and the procedural atlas their tiles refer to.
//!
//! Each function returns plain [`Effect`] data: use it as is, or as a
//! starting point to edit. Together they exercise every module — if an
//! effect here cannot be described, the description is missing
//! something. All of them sample [`atlas`]; a game with its own art
//! swaps the tiles.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    reason = "procedural texture arithmetic over small pixel coordinates, and effects written out as the data they are"
)]

use core::f32::consts::{PI, TAU};

use crate::desc::{
    BlendMode, Burst, CollisionDesc, DrawDesc, Effect, EffectRibbon, EmitterDesc, Flipbook,
    ForcesDesc, InitDesc, LodDesc, OverLifetime, RenderMode, RibbonDesc, RibbonFacing, RibbonStyle,
    RibbonUv, SortMode, SpawnDesc, SpawnShape, SubEmitter, SubTrigger, TrailDesc, Turbulence,
};
use renew_curve::{Curve, Gradient, MinMaxCurve, MinMaxGradient};

use crate::value::{color, color_between, fade_in_out, gradient_two, over, sampled};

/// Width and height of [`atlas`], in pixels.
pub const ATLAS_SIZE: u32 = 512;
const CELL: u32 = 128;

/// The atlas rectangle of grid cell `(column, row)`, inset half a texel
/// so neighbours never bleed in.
const fn cell(column: u32, row: u32) -> [f32; 4] {
    let size = ATLAS_SIZE as f32;
    [
        (column * CELL) as f32 / size + 0.5 / size,
        (row * CELL) as f32 / size + 0.5 / size,
        ((column + 1) * CELL) as f32 / size - 0.5 / size,
        ((row + 1) * CELL) as f32 / size - 0.5 / size,
    ]
}

/// A soft round glow.
pub const TILE_GLOW: [f32; 4] = cell(0, 0);
/// A ragged smoke puff.
pub const TILE_SMOKE: [f32; 4] = cell(1, 0);
/// A streak, bright along its vertical middle.
pub const TILE_STREAK: [f32; 4] = cell(2, 0);
/// A crisp-edged dot.
pub const TILE_DOT: [f32; 4] = cell(3, 0);
/// A solid square.
pub const TILE_SQUARE: [f32; 4] = cell(0, 1);
/// A six-armed flake.
pub const TILE_FLAKE: [f32; 4] = cell(1, 1);
/// A thin ring.
pub const TILE_RING: [f32; 4] = cell(2, 1);
/// A strip that is solid along `v` and soft-edged across `u` — what
/// ribbons and trails sample.
pub const TILE_STRIP: [f32; 4] = cell(3, 1);
/// The flame flipbook: four columns by two rows, eight frames.
pub const TILE_FLAME: [f32; 4] = [0.0, 0.5, 1.0, 1.0];

fn hash(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8DA6_B343)
        ^ (y as u32).wrapping_mul(0xD816_3841)
        ^ (z as u32).wrapping_mul(0xCB1A_B31F);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5BD1_E995);
    h ^= h >> 15;
    (h & 0xFFFF) as f32 / 65_535.0
}

fn value_noise(x: f32, y: f32, z: f32) -> f32 {
    let (fx, fy, fz) = (x.floor(), y.floor(), z.floor());
    let (ix, iy, iz) = (fx as i32, fy as i32, fz as i32);
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (u, v, w) = (smooth(x - fx), smooth(y - fy), smooth(z - fz));
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let plane = |k: i32| {
        lerp(
            lerp(hash(ix, iy, iz + k), hash(ix + 1, iy, iz + k), u),
            lerp(hash(ix, iy + 1, iz + k), hash(ix + 1, iy + 1, iz + k), u),
            v,
        )
    };
    lerp(plane(0), plane(1), w)
}

fn fbm(x: f32, y: f32, z: f32) -> f32 {
    let mut sum = 0.0;
    let mut weight = 0.5;
    let mut scale = 1.0;
    for _ in 0..4 {
        sum += weight * value_noise(x * scale, y * scale, z * scale);
        weight *= 0.5;
        scale *= 2.0;
    }
    sum / 0.9375
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Coverage of tile `(column, row)` at `(x, y)` in `-1.0..=1.0`, `y` up.
fn coverage(column: u32, row: u32, x: f32, y: f32) -> f32 {
    let r = (x * x + y * y).sqrt();
    match (column, row) {
        (0, 0) => (-4.0 * r * r).exp() * smoothstep(1.0, 0.75, r),
        (1, 0) => {
            let ragged = r + 0.45 * (fbm(x * 2.2 + 7.0, y * 2.2 + 3.0, 0.5) - 0.5);
            smoothstep(0.95, 0.25, ragged) * (0.55 + 0.45 * fbm(x * 3.5, y * 3.5, 4.0))
        }
        (2, 0) => (-(x / 0.2) * (x / 0.2)).exp() * smoothstep(1.0, 0.2, y.abs()),
        (3, 0) => smoothstep(0.92, 0.72, r),
        (0, 1) => smoothstep(0.97, 0.9, x.abs().max(y.abs())),
        (1, 1) => {
            let angle = y.atan2(x);
            let arm = (angle * 3.0).cos().abs().powf(18.0);
            let twig =
                ((angle * 3.0).cos().abs().powf(4.0)) * (-(r - 0.55) * (r - 0.55) / 0.004).exp();
            ((arm * smoothstep(0.95, 0.5, r)).max(twig * 0.8) + (-14.0 * r * r).exp()).min(1.0)
        }
        (2, 1) => (-((r - 0.78) / 0.09) * ((r - 0.78) / 0.09)).exp(),
        (3, 1) => smoothstep(1.0, 0.5, x.abs()),
        _ => 0.0,
    }
}

/// Coverage of flame frame `frame` at `(x, y)` in `-1.0..=1.0`, `y` up.
fn flame(frame: u32, x: f32, y: f32) -> f32 {
    let phase = frame as f32;
    let height = y * 0.5 + 0.5;
    // A teardrop that narrows upward, its edge torn by noise that
    // climbs from frame to frame.
    let wobble = fbm(x * 2.5 + 11.0, y * 2.5 - phase * 0.55, phase * 0.31) - 0.5;
    let width = 0.62 * (1.0 - height).powf(0.65) * smoothstep(0.0, 0.22, height) + 0.02;
    let d = (x + wobble * 0.45 * height).abs() / width;
    let body = smoothstep(1.0, 0.25, d + wobble * 0.9);
    let holes = 0.65 + 0.35 * fbm(x * 4.0, y * 4.0 - phase * 0.8, 9.0 + phase * 0.2);
    (body * holes * smoothstep(1.0, 0.8, height)).clamp(0.0, 1.0)
}

/// The procedural atlas every library effect samples: [`ATLAS_SIZE`]
/// squared RGBA8, row-major from the top-left, white with coverage in
/// alpha (straight alpha).
#[must_use]
pub fn atlas() -> Vec<u8> {
    let size = ATLAS_SIZE as usize;
    let mut pixels = vec![255u8; size * size * 4];
    for py in 0..ATLAS_SIZE {
        for px in 0..ATLAS_SIZE {
            let (column, row) = (px / CELL, py / CELL);
            let x = ((px % CELL) as f32 + 0.5) / CELL as f32 * 2.0 - 1.0;
            let y = 1.0 - ((py % CELL) as f32 + 0.5) / CELL as f32 * 2.0;
            let alpha = if row >= 2 {
                flame((row - 2) * 4 + column, x, y)
            } else {
                coverage(column, row, x, y)
            };
            let at = (py as usize * size + px as usize) * 4;
            pixels[at + 3] = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
    pixels
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    [r, g, b, a]
}

fn smoke_draw(tile: [f32; 4]) -> DrawDesc {
    DrawDesc {
        blend: BlendMode::Alpha,
        sort: SortMode::OldestFirst,
        tile,
        soft_distance: 0.35,
        lit: 0.7,
        ..DrawDesc::default()
    }
}

/// A puff of grey smoke that billows out, rises a little and thins.
#[must_use]
pub fn smoke_puff() -> Effect {
    Effect {
        name: "smoke puff".into(),
        emitters: vec![EmitterDesc {
            name: "puff".into(),
            capacity: 48,
            duration: 0.3,
            spawn: SpawnDesc {
                bursts: vec![Burst {
                    count: (14, 18),
                    ..Burst::default()
                }],
                ..SpawnDesc::default()
            },
            shape: SpawnShape::Hemisphere {
                radius: 0.15,
                thickness: 1.0,
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Between(1.6, 2.6),
                speed: MinMaxCurve::Between(0.4, 1.4),
                size: MinMaxCurve::Between(0.45, 0.8),
                rotation: MinMaxCurve::Between(0.0, TAU),
                angular_velocity: MinMaxCurve::Between(-0.6, 0.6),
                color: color_between(rgba(0.55, 0.55, 0.57, 1.0), rgba(0.8, 0.8, 0.82, 1.0)),
                ..InitDesc::default()
            },
            over_life: OverLifetime {
                alpha: Some(over(Curve::from_points(&[
                    (0.0, 0.0),
                    (0.08, 0.75),
                    (0.5, 0.45),
                    (1.0, 0.0),
                ]))),
                size: Some(over(Curve::from_points(&[
                    (0.0, 0.6),
                    (0.2, 1.4),
                    (1.0, 2.4),
                ]))),
                ..OverLifetime::default()
            },
            forces: ForcesDesc {
                gravity_scale: MinMaxCurve::Constant(-0.04),
                drag: 1.6,
                turbulence: Some(Turbulence {
                    strength: 0.7,
                    frequency: 0.8,
                    ..Turbulence::default()
                }),
                wind: 0.6,
                ..ForcesDesc::default()
            },
            render: smoke_draw(TILE_SMOKE),
            ..EmitterDesc::default()
        }],
        ribbons: Vec::new(),
    }
}

/// Dust kicked up from the ground: a low ring of haze and a few
/// pebbles that bounce.
#[must_use]
pub fn dust_kick() -> Effect {
    let dust = rgba(0.62, 0.52, 0.38, 1.0);
    Effect {
        name: "dust kick-up".into(),
        emitters: vec![
            EmitterDesc {
                name: "haze".into(),
                capacity: 48,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (18, 24),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Circle {
                    radius: 0.2,
                    thickness: 0.5,
                    arc: TAU,
                },
                shape_offset: [0.0, 0.1, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.7, 1.3),
                    speed: MinMaxCurve::Between(1.0, 3.2),
                    size: MinMaxCurve::Between(0.25, 0.5),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    angular_velocity: MinMaxCurve::Between(-1.0, 1.0),
                    color: color(dust),
                    velocity: [0.0, 0.7, 0.0],
                    spread: 0.3,
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 0.0),
                        (0.1, 0.6),
                        (1.0, 0.0),
                    ]))),
                    size: Some(over(Curve::linear(0.0, 0.7, 1.0, 2.6))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(0.03),
                    drag: 3.2,
                    wind: 0.8,
                    ..ForcesDesc::default()
                },
                render: smoke_draw(TILE_SMOKE),
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "pebbles".into(),
                capacity: 16,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (7, 10),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.9,
                    radius: 0.1,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.05, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.9, 1.5),
                    speed: MinMaxCurve::Between(2.0, 4.5),
                    size: MinMaxCurve::Between(0.03, 0.07),
                    color: color_between(rgba(0.3, 0.25, 0.2, 1.0), rgba(0.5, 0.42, 0.3, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 1.0),
                        (0.8, 1.0),
                        (1.0, 0.0),
                    ]))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    bounce: 0.35,
                    dampen: 0.4,
                    ..CollisionDesc::default()
                }),
                render: DrawDesc {
                    tile: TILE_DOT,
                    lit: 0.8,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// A shower of sparks: streaks that arc, bounce and throw smaller
/// sparks where they land, with a flash at the source.
#[must_use]
pub fn sparks() -> Effect {
    let heat = Gradient::from_rgba(&[
        (0.0, rgba(1.0, 0.95, 0.8, 1.0)),
        (0.3, rgba(1.0, 0.7, 0.2, 1.0)),
        (0.75, rgba(1.0, 0.3, 0.05, 0.8)),
        (1.0, rgba(0.6, 0.1, 0.0, 0.0)),
    ]);
    Effect {
        name: "sparks".into(),
        emitters: vec![
            EmitterDesc {
                name: "streaks".into(),
                capacity: 96,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (40, 60),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.75,
                    radius: 0.0,
                    length: 0.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.5, 1.2),
                    speed: MinMaxCurve::Between(3.0, 9.0),
                    size: MinMaxCurve::Between(0.03, 0.055),
                    color: color(rgba(3.0, 3.0, 3.0, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    color: Some(MinMaxGradient::Gradient(heat.clone())),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    drag: 0.6,
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    bounce: 0.45,
                    dampen: 0.3,
                    lifetime_loss: 0.15,
                    ..CollisionDesc::default()
                }),
                sub_emitters: vec![SubEmitter {
                    trigger: SubTrigger::Collision,
                    emitter: 2,
                    count: 2,
                    probability: 0.6,
                    inherit_velocity: 0.25,
                    inherit_color: false,
                }],
                render: DrawDesc {
                    mode: RenderMode::Stretched {
                        speed_scale: 0.035,
                        length_scale: 1.5,
                    },
                    blend: BlendMode::Additive,
                    tile: TILE_STREAK,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "flash".into(),
                capacity: 2,
                duration: 0.1,
                spawn: SpawnDesc {
                    bursts: vec![Burst::once(0.0, 1)],
                    ..SpawnDesc::default()
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(0.14),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Constant(1.3),
                    color: color(rgba(1.0, 0.8, 0.45, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
                    size: Some(over(Curve::linear(0.0, 0.5, 1.0, 1.2))),
                    ..OverLifetime::default()
                },
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "secondary".into(),
                capacity: 128,
                duration: 0.05,
                shape: SpawnShape::Hemisphere {
                    radius: 0.02,
                    thickness: 1.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.2, 0.45),
                    speed: MinMaxCurve::Between(0.8, 2.2),
                    size: MinMaxCurve::Between(0.015, 0.03),
                    color: color(rgba(2.5, 1.6, 0.6, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    ..ForcesDesc::default()
                },
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// A campfire-sized fire: flipbook flames, dark smoke above, and
/// embers that wander upward. Loops until stopped.
#[must_use]
pub fn fire() -> Effect {
    Effect {
        name: "fire".into(),
        emitters: vec![
            EmitterDesc {
                name: "smoke".into(),
                capacity: 64,
                duration: 2.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(9.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.2,
                    radius: 0.2,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.9, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(2.2, 3.2),
                    speed: MinMaxCurve::Between(0.9, 1.5),
                    size: MinMaxCurve::Between(0.5, 0.8),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    angular_velocity: MinMaxCurve::Between(-0.5, 0.5),
                    color: color(rgba(0.16, 0.15, 0.15, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 0.0),
                        (0.25, 0.4),
                        (1.0, 0.0),
                    ]))),
                    size: Some(over(Curve::linear(0.0, 0.8, 1.0, 2.6))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(-0.05),
                    drag: 0.4,
                    turbulence: Some(Turbulence {
                        strength: 0.8,
                        frequency: 0.6,
                        ..Turbulence::default()
                    }),
                    wind: 0.5,
                    ..ForcesDesc::default()
                },
                render: smoke_draw(TILE_SMOKE),
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "flames".into(),
                capacity: 96,
                duration: 1.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(34.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.12,
                    radius: 0.28,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.15, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.6, 1.0),
                    speed: MinMaxCurve::Between(0.9, 1.7),
                    size: MinMaxCurve::Between(0.55, 0.85),
                    rotation: MinMaxCurve::Between(-0.25, 0.25),
                    color: color(rgba(1.6, 1.6, 1.6, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    color: Some(MinMaxGradient::Gradient(Gradient::from_rgba(&[
                        (0.0, rgba(1.0, 0.85, 0.45, 0.0)),
                        (0.12, rgba(1.0, 0.7, 0.25, 0.9)),
                        (0.55, rgba(1.0, 0.35, 0.08, 0.6)),
                        (1.0, rgba(0.5, 0.08, 0.0, 0.0)),
                    ]))),
                    size: Some(over(Curve::from_points(&[
                        (0.0, 0.7),
                        (0.3, 1.0),
                        (1.0, 0.45),
                    ]))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(-0.12),
                    radial: -0.5,
                    turbulence: Some(Turbulence {
                        strength: 1.2,
                        frequency: 1.2,
                        scroll: 0.6,
                        ..Turbulence::default()
                    }),
                    ..ForcesDesc::default()
                },
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_FLAME,
                    flipbook: Some(Flipbook {
                        columns: 4,
                        rows: 2,
                        frames: 8,
                        cycles: 1.0,
                        fps: 0.0,
                        random_start: true,
                        blend: true,
                    }),
                    soft_distance: 0.2,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "embers".into(),
                capacity: 48,
                duration: 1.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(9.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Circle {
                    radius: 0.25,
                    thickness: 1.0,
                    arc: TAU,
                },
                shape_offset: [0.0, 0.3, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(1.2, 2.4),
                    speed: MinMaxCurve::Between(0.2, 0.6),
                    size: MinMaxCurve::Between(0.02, 0.045),
                    color: color_between(rgba(3.0, 1.2, 0.3, 1.0), rgba(3.0, 2.0, 0.6, 1.0)),
                    velocity: [0.0, 1.6, 0.0],
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 1.0),
                        (0.7, 0.8),
                        (1.0, 0.0),
                    ]))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(-0.05),
                    drag: 0.5,
                    turbulence: Some(Turbulence {
                        strength: 2.0,
                        frequency: 1.0,
                        scroll: 0.4,
                        octaves: 2,
                        over_life: None,
                    }),
                    ..ForcesDesc::default()
                },
                trail: Some(TrailDesc {
                    max_points: 8,
                    lifetime: 0.25,
                    min_vertex_distance: 0.03,
                    width: 0.6,
                    inherit_color: true,
                    connect: false,
                    die_with_particle: false,
                    style: RibbonStyle {
                        width_over_length: Curve::linear(0.0, 1.0, 1.0, 0.0),
                        color_over_length: gradient_two(
                            rgba(1.0, 1.0, 1.0, 0.8),
                            rgba(1.0, 0.4, 0.1, 0.0),
                        ),
                        tile: TILE_STRIP,
                        blend: BlendMode::Additive,
                        ..RibbonStyle::default()
                    },
                }),
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// Snow falling through a box that travels with the instance — keep
/// the instance on the camera and the flakes wrap around it at
/// constant density. Loops until stopped.
#[must_use]
pub fn snowfall() -> Effect {
    let half = [7.0, 4.0, 7.0];
    Effect {
        name: "snowfall".into(),
        emitters: vec![EmitterDesc {
            name: "flakes".into(),
            capacity: 2400,
            duration: 4.0,
            looping: true,
            prewarm: true,
            wrap_volume: Some(half),
            spawn: SpawnDesc {
                rate_over_time: MinMaxCurve::Constant(380.0),
                ..SpawnDesc::default()
            },
            shape: SpawnShape::Box {
                half_extents: half,
                shell: false,
            },
            shape_offset: [0.0, 2.0, 0.0],
            init: InitDesc {
                lifetime: MinMaxCurve::Between(5.0, 6.0),
                speed: MinMaxCurve::Between(0.0, 0.25),
                size: MinMaxCurve::Between(0.03, 0.075),
                rotation: MinMaxCurve::Between(0.0, TAU),
                angular_velocity: MinMaxCurve::Between(-1.5, 1.5),
                color: color_between(rgba(0.85, 0.9, 1.0, 0.9), rgba(1.0, 1.0, 1.0, 1.0)),
                randomize_direction: 1.0,
                velocity: [0.0, -1.1, 0.0],
                ..InitDesc::default()
            },
            over_life: OverLifetime {
                alpha: Some(over(fade_in_out(0.1, 0.15))),
                ..OverLifetime::default()
            },
            forces: ForcesDesc {
                turbulence: Some(Turbulence {
                    strength: 0.9,
                    frequency: 0.35,
                    scroll: 0.15,
                    ..Turbulence::default()
                }),
                drag: 0.4,
                acceleration: [0.0, -0.45, 0.0],
                wind: 0.9,
                ..ForcesDesc::default()
            },
            render: DrawDesc {
                tile: TILE_FLAKE,
                ..DrawDesc::default()
            },
            lod: LodDesc::default(),
            ..EmitterDesc::default()
        }],
        ribbons: Vec::new(),
    }
}

/// Rain: fast streaks through a box that travels with the instance,
/// each ending in a ripple and a couple of droplets where it lands.
/// Loops until stopped.
#[must_use]
pub fn rain() -> Effect {
    let half = [6.0, 3.5, 6.0];
    Effect {
        name: "rain".into(),
        emitters: vec![
            EmitterDesc {
                name: "streaks".into(),
                capacity: 1600,
                duration: 2.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(900.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Box {
                    half_extents: [half[0], 0.2, half[2]],
                    shell: false,
                },
                shape_offset: [0.0, 7.0, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(1.2, 1.4),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Between(0.012, 0.02),
                    color: color(rgba(0.75, 0.85, 1.0, 0.5)),
                    velocity: [0.6, -13.0, 0.0],
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    wind: 0.5,
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    kill: true,
                    ..CollisionDesc::default()
                }),
                sub_emitters: vec![
                    SubEmitter {
                        trigger: SubTrigger::Collision,
                        emitter: 1,
                        count: 1,
                        probability: 0.7,
                        inherit_velocity: 0.0,
                        inherit_color: false,
                    },
                    SubEmitter {
                        trigger: SubTrigger::Collision,
                        emitter: 2,
                        count: 2,
                        probability: 0.5,
                        inherit_velocity: 0.0,
                        inherit_color: false,
                    },
                ],
                render: DrawDesc {
                    mode: RenderMode::Stretched {
                        speed_scale: 0.03,
                        length_scale: 1.0,
                    },
                    tile: TILE_STREAK,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "ripples".into(),
                capacity: 400,
                duration: 0.05,
                shape_offset: [0.0, 0.02, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.3, 0.45),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Between(0.25, 0.4),
                    color: color(rgba(0.8, 0.9, 1.0, 0.55)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
                    size: Some(over(Curve::linear(0.0, 0.2, 1.0, 1.0))),
                    ..OverLifetime::default()
                },
                render: DrawDesc {
                    mode: RenderMode::Horizontal,
                    tile: TILE_RING,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "droplets".into(),
                capacity: 400,
                duration: 0.05,
                shape: SpawnShape::Cone {
                    angle: 0.8,
                    radius: 0.0,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.03, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.2, 0.35),
                    speed: MinMaxCurve::Between(0.8, 1.8),
                    size: MinMaxCurve::Between(0.015, 0.03),
                    color: color(rgba(0.85, 0.92, 1.0, 0.7)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    ..ForcesDesc::default()
                },
                render: DrawDesc {
                    tile: TILE_DOT,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// A burst of confetti: paper rectangles in a random palette, thrown
/// up, fluttering down and coming to rest.
#[must_use]
pub fn confetti() -> Effect {
    let palette = Gradient::from_rgba(&[
        (0.0, rgba(1.0, 0.15, 0.2, 1.0)),
        (0.2, rgba(1.0, 0.75, 0.1, 1.0)),
        (0.4, rgba(0.2, 0.85, 0.3, 1.0)),
        (0.6, rgba(0.15, 0.55, 1.0, 1.0)),
        (0.8, rgba(0.75, 0.25, 1.0, 1.0)),
        (1.0, rgba(1.0, 0.35, 0.7, 1.0)),
    ]);
    // Width collapsing and returning reads as a rectangle tumbling
    // edge-on.
    let tumble = sampled(33, |t| (t * 9.0 * PI).cos().abs() * 0.9 + 0.1);
    Effect {
        name: "confetti burst".into(),
        emitters: vec![EmitterDesc {
            name: "paper".into(),
            capacity: 200,
            duration: 0.2,
            spawn: SpawnDesc {
                bursts: vec![Burst {
                    count: (130, 160),
                    ..Burst::default()
                }],
                ..SpawnDesc::default()
            },
            shape: SpawnShape::Cone {
                angle: 0.5,
                radius: 0.1,
                length: 0.0,
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Between(3.0, 4.5),
                speed: MinMaxCurve::Between(4.0, 9.5),
                size: MinMaxCurve::Between(0.07, 0.11),
                size_y: Some(MinMaxCurve::Between(0.04, 0.07)),
                rotation: MinMaxCurve::Between(0.0, TAU),
                angular_velocity: MinMaxCurve::Between(2.0, 9.0),
                color: MinMaxGradient::RandomOnGradient(palette),
                flip_rotation: 0.5,
                ..InitDesc::default()
            },
            over_life: OverLifetime {
                alpha: Some(over(Curve::from_points(&[
                    (0.0, 1.0),
                    (0.85, 1.0),
                    (1.0, 0.0),
                ]))),
                size_x: Some(over(tumble)),
                ..OverLifetime::default()
            },
            forces: ForcesDesc {
                gravity_scale: MinMaxCurve::Constant(0.55),
                drag: 1.6,
                drag_by_size: 60.0,
                turbulence: Some(Turbulence {
                    strength: 2.5,
                    frequency: 0.9,
                    scroll: 0.3,
                    ..Turbulence::default()
                }),
                wind: 1.0,
                ..ForcesDesc::default()
            },
            collision: Some(CollisionDesc {
                bounce: 0.0,
                dampen: 0.9,
                radius_scale: 0.2,
                ..CollisionDesc::default()
            }),
            render: DrawDesc {
                tile: TILE_SQUARE,
                lit: 0.5,
                ..DrawDesc::default()
            },
            ..EmitterDesc::default()
        }],
        ribbons: Vec::new(),
    }
}

/// An exhaust jet along the instance's +Y: a tight blue-to-orange
/// flame and a faint haze behind it. Loops until stopped.
#[must_use]
pub fn exhaust_flame() -> Effect {
    Effect {
        name: "exhaust flame".into(),
        emitters: vec![
            EmitterDesc {
                name: "jet".into(),
                capacity: 96,
                duration: 1.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(150.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.07,
                    radius: 0.05,
                    length: 0.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.14, 0.22),
                    speed: MinMaxCurve::Between(6.0, 9.0),
                    size: MinMaxCurve::Between(0.16, 0.22),
                    color: color(rgba(1.2, 1.2, 1.2, 1.0)),
                    inherit_velocity: 1.0,
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    color: Some(MinMaxGradient::Gradient(Gradient::from_rgba(&[
                        (0.0, rgba(0.35, 0.55, 1.0, 0.9)),
                        (0.3, rgba(0.9, 0.8, 0.7, 0.8)),
                        (0.65, rgba(1.0, 0.45, 0.1, 0.5)),
                        (1.0, rgba(0.6, 0.1, 0.0, 0.0)),
                    ]))),
                    size: Some(over(Curve::from_points(&[
                        (0.0, 0.6),
                        (0.3, 1.0),
                        (1.0, 0.3),
                    ]))),
                    ..OverLifetime::default()
                },
                render: DrawDesc {
                    mode: RenderMode::Stretched {
                        speed_scale: 0.03,
                        length_scale: 1.2,
                    },
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "haze".into(),
                capacity: 48,
                duration: 1.0,
                looping: true,
                prewarm: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(16.0),
                    rate_over_distance: 2.0,
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.2,
                    radius: 0.05,
                    length: 0.0,
                },
                shape_offset: [0.0, 1.0, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.8, 1.4),
                    speed: MinMaxCurve::Between(1.5, 3.0),
                    size: MinMaxCurve::Between(0.2, 0.35),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    color: color(rgba(0.4, 0.4, 0.42, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 0.0),
                        (0.2, 0.22),
                        (1.0, 0.0),
                    ]))),
                    size: Some(over(Curve::linear(0.0, 0.8, 1.0, 2.8))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    drag: 2.0,
                    gravity_scale: MinMaxCurve::Constant(-0.03),
                    ..ForcesDesc::default()
                },
                render: smoke_draw(TILE_SMOKE),
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// A splash on water: a crown of droplets, a spreading ring, mist, and
/// a small ripple where each droplet falls back.
#[must_use]
pub fn water_splash() -> Effect {
    let water = rgba(0.78, 0.88, 1.0, 0.85);
    Effect {
        name: "water splash".into(),
        emitters: vec![
            EmitterDesc {
                name: "droplets".into(),
                capacity: 96,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (50, 70),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.55,
                    radius: 0.15,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.05, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(1.2, 1.8),
                    speed: MinMaxCurve::Between(2.5, 6.5),
                    size: MinMaxCurve::Between(0.035, 0.08),
                    color: color(water),
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    drag: 0.3,
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    kill: true,
                    ..CollisionDesc::default()
                }),
                sub_emitters: vec![SubEmitter {
                    trigger: SubTrigger::Collision,
                    emitter: 3,
                    count: 1,
                    probability: 0.8,
                    inherit_velocity: 0.0,
                    inherit_color: false,
                }],
                render: DrawDesc {
                    mode: RenderMode::Stretched {
                        speed_scale: 0.02,
                        length_scale: 1.0,
                    },
                    tile: TILE_DOT,
                    lit: 0.3,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "ring".into(),
                capacity: 4,
                duration: 0.3,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (1, 1),
                        cycles: 2,
                        interval: 0.15,
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape_offset: [0.0, 0.02, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(0.9),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Constant(2.6),
                    color: color(water),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[(0.0, 0.9), (1.0, 0.0)]))),
                    size: Some(over(Curve::from_points(&[
                        (0.0, 0.1),
                        (0.4, 0.75),
                        (1.0, 1.0),
                    ]))),
                    ..OverLifetime::default()
                },
                render: DrawDesc {
                    mode: RenderMode::Horizontal,
                    tile: TILE_RING,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "mist".into(),
                capacity: 24,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (12, 16),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Hemisphere {
                    radius: 0.2,
                    thickness: 1.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.6, 1.1),
                    speed: MinMaxCurve::Between(0.8, 2.2),
                    size: MinMaxCurve::Between(0.3, 0.55),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    color: color(rgba(0.9, 0.95, 1.0, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 0.0),
                        (0.15, 0.35),
                        (1.0, 0.0),
                    ]))),
                    size: Some(over(Curve::linear(0.0, 0.7, 1.0, 2.0))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(0.15),
                    drag: 2.5,
                    ..ForcesDesc::default()
                },
                render: smoke_draw(TILE_SMOKE),
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "ripples".into(),
                capacity: 96,
                duration: 0.05,
                shape_offset: [0.0, 0.02, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.35, 0.5),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Between(0.3, 0.5),
                    color: color(water),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::linear(0.0, 0.8, 1.0, 0.0))),
                    size: Some(over(Curve::linear(0.0, 0.2, 1.0, 1.0))),
                    ..OverLifetime::default()
                },
                render: DrawDesc {
                    mode: RenderMode::Horizontal,
                    tile: TILE_RING,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// Tyre smoke with a skid mark: smoke laid by distance travelled, and
/// a dark ribbon pressed flat on the ground behind the instance that
/// sits for seconds and then fades. Loops until stopped.
#[must_use]
pub fn tyre_smoke() -> Effect {
    Effect {
        name: "tyre smoke".into(),
        emitters: vec![EmitterDesc {
            name: "smoke".into(),
            capacity: 256,
            duration: 1.0,
            looping: true,
            spawn: SpawnDesc {
                rate_over_time: MinMaxCurve::Constant(12.0),
                rate_over_distance: 7.0,
                ..SpawnDesc::default()
            },
            shape: SpawnShape::Hemisphere {
                radius: 0.12,
                thickness: 1.0,
            },
            shape_offset: [0.0, 0.08, 0.0],
            init: InitDesc {
                lifetime: MinMaxCurve::Between(1.1, 1.9),
                speed: MinMaxCurve::Between(0.3, 1.1),
                size: MinMaxCurve::Between(0.35, 0.55),
                rotation: MinMaxCurve::Between(0.0, TAU),
                angular_velocity: MinMaxCurve::Between(-0.8, 0.8),
                color: color_between(rgba(0.82, 0.82, 0.84, 1.0), rgba(0.95, 0.95, 0.96, 1.0)),
                inherit_velocity: 0.2,
                ..InitDesc::default()
            },
            over_life: OverLifetime {
                alpha: Some(over(Curve::from_points(&[
                    (0.0, 0.0),
                    (0.1, 0.5),
                    (0.5, 0.3),
                    (1.0, 0.0),
                ]))),
                size: Some(over(Curve::from_points(&[
                    (0.0, 0.6),
                    (0.3, 1.5),
                    (1.0, 3.0),
                ]))),
                ..OverLifetime::default()
            },
            forces: ForcesDesc {
                gravity_scale: MinMaxCurve::Constant(-0.03),
                drag: 1.8,
                turbulence: Some(Turbulence {
                    strength: 1.0,
                    frequency: 0.7,
                    ..Turbulence::default()
                }),
                wind: 0.7,
                ..ForcesDesc::default()
            },
            render: smoke_draw(TILE_SMOKE),
            lod: LodDesc {
                cull_distance: 150.0,
                lod_start: 40.0,
                min_rate_scale: 0.25,
                pause_when_culled: false,
            },
            ..EmitterDesc::default()
        }],
        ribbons: vec![EffectRibbon {
            desc: skid_mark(),
            offset: [0.0, 0.0, 0.0],
        }],
    }
}

/// The skid-mark ribbon [`tyre_smoke`] lays, on its own: flat on the
/// ground, tiled along its length, dark, holding for most of its life
/// before fading.
#[must_use]
pub fn skid_mark() -> RibbonDesc {
    RibbonDesc {
        max_points: 256,
        lifetime: 8.0,
        min_vertex_distance: 0.15,
        width: 0.26,
        offset: 0.015,
        style: RibbonStyle {
            color_over_length: Gradient::from_rgba(&[
                (0.0, rgba(0.02, 0.02, 0.025, 0.0)),
                (0.03, rgba(0.02, 0.02, 0.025, 0.85)),
                (1.0, rgba(0.02, 0.02, 0.025, 0.85)),
            ]),
            color_over_age: Gradient::from_rgba(&[
                (0.0, rgba(1.0, 1.0, 1.0, 1.0)),
                (0.7, rgba(1.0, 1.0, 1.0, 1.0)),
                (1.0, rgba(1.0, 1.0, 1.0, 0.0)),
            ]),
            uv: RibbonUv::Tile { length: 0.5 },
            tile: TILE_STRIP,
            facing: RibbonFacing::Fixed([0.0, 1.0, 0.0]),
            smoothing: 2,
            ..RibbonStyle::default()
        },
    }
}

/// A light streak for a blade swing or a fast light: camera-facing,
/// additive, tapering to nothing, with a bright core.
#[must_use]
pub fn light_streak() -> RibbonDesc {
    RibbonDesc {
        max_points: 48,
        lifetime: 0.35,
        min_vertex_distance: 0.05,
        width: 0.35,
        offset: 0.0,
        style: RibbonStyle {
            width_over_length: Curve::from_points(&[(0.0, 0.6), (0.15, 1.0), (1.0, 0.0)]),
            color_over_length: gradient_two(rgba(0.4, 0.75, 1.0, 0.9), rgba(0.1, 0.2, 1.0, 0.0)),
            color_over_age: gradient_two(rgba(1.0, 1.0, 1.0, 1.0), rgba(1.0, 1.0, 1.0, 0.0)),
            tile: TILE_STRIP,
            blend: BlendMode::Additive,
            smoothing: 3,
            core_width: 0.25,
            core_gain: 1.5,
            ..RibbonStyle::default()
        },
    }
}

/// Chunks thrown from an impact: tumbling mesh particles (the
/// renderer's mesh 0 — [`chunk_vertices`] is a ready one) that bounce
/// and come to rest, with a puff of dust.
#[must_use]
pub fn debris() -> Effect {
    Effect {
        name: "debris".into(),
        emitters: vec![
            EmitterDesc {
                name: "chunks".into(),
                capacity: 48,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (22, 28),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.7,
                    radius: 0.15,
                    length: 0.0,
                },
                shape_offset: [0.0, 0.1, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(2.0, 3.0),
                    speed: MinMaxCurve::Between(3.0, 7.0),
                    size: MinMaxCurve::Between(0.08, 0.2),
                    size_y: Some(MinMaxCurve::Between(0.06, 0.14)),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    angular_velocity: MinMaxCurve::Between(3.0, 12.0),
                    color: color_between(rgba(0.45, 0.4, 0.34, 1.0), rgba(0.75, 0.72, 0.68, 1.0)),
                    flip_rotation: 0.5,
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    size: Some(over(Curve::from_points(&[
                        (0.0, 1.0),
                        (0.8, 1.0),
                        (1.0, 0.0),
                    ]))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    drag: 0.2,
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    bounce: 0.4,
                    dampen: 0.35,
                    ..CollisionDesc::default()
                }),
                render: DrawDesc {
                    mode: RenderMode::Mesh { mesh: 0 },
                    lit: 1.0,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "dust".into(),
                capacity: 24,
                duration: 0.2,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (10, 14),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Hemisphere {
                    radius: 0.2,
                    thickness: 1.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.8, 1.4),
                    speed: MinMaxCurve::Between(0.6, 2.0),
                    size: MinMaxCurve::Between(0.4, 0.7),
                    rotation: MinMaxCurve::Between(0.0, TAU),
                    color: color(rgba(0.6, 0.56, 0.5, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 0.0),
                        (0.1, 0.5),
                        (1.0, 0.0),
                    ]))),
                    size: Some(over(Curve::linear(0.0, 0.7, 1.0, 2.2))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    drag: 2.5,
                    ..ForcesDesc::default()
                },
                render: smoke_draw(TILE_SMOKE),
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// Fireworks: rockets climb on glowing trails and burst into stars
/// that take their rocket's colour, arc, and fade, their trails
/// lingering a moment after them. Loops until stopped.
#[must_use]
pub fn fireworks() -> Effect {
    let palette = Gradient::from_rgba(&[
        (0.0, rgba(1.0, 0.25, 0.2, 1.0)),
        (0.25, rgba(1.0, 0.8, 0.25, 1.0)),
        (0.5, rgba(0.3, 1.0, 0.45, 1.0)),
        (0.75, rgba(0.3, 0.6, 1.0, 1.0)),
        (1.0, rgba(0.9, 0.4, 1.0, 1.0)),
    ]);
    let spark_trail = |points: u32, lifetime: f32| TrailDesc {
        max_points: points,
        lifetime,
        min_vertex_distance: 0.05,
        width: 0.8,
        inherit_color: true,
        connect: false,
        die_with_particle: false,
        style: RibbonStyle {
            width_over_length: Curve::linear(0.0, 1.0, 1.0, 0.0),
            color_over_length: gradient_two(rgba(1.0, 1.0, 1.0, 0.9), rgba(1.0, 1.0, 1.0, 0.0)),
            tile: TILE_STRIP,
            blend: BlendMode::Additive,
            ..RibbonStyle::default()
        },
    };
    Effect {
        name: "fireworks".into(),
        emitters: vec![
            EmitterDesc {
                name: "rockets".into(),
                capacity: 8,
                duration: 0.9,
                looping: true,
                spawn: SpawnDesc {
                    bursts: vec![Burst {
                        count: (1, 2),
                        ..Burst::default()
                    }],
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.22,
                    radius: 0.6,
                    length: 0.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.9, 1.2),
                    speed: MinMaxCurve::Between(11.0, 14.0),
                    size: MinMaxCurve::Constant(0.1),
                    color: MinMaxGradient::RandomOnGradient(palette),
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(0.7),
                    drag: 0.25,
                    ..ForcesDesc::default()
                },
                sub_emitters: vec![SubEmitter {
                    trigger: SubTrigger::Death,
                    emitter: 1,
                    count: 70,
                    probability: 1.0,
                    inherit_velocity: 0.15,
                    inherit_color: true,
                }],
                trail: Some(spark_trail(12, 0.35)),
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
            EmitterDesc {
                name: "stars".into(),
                capacity: 640,
                duration: 0.05,
                shape: SpawnShape::Sphere {
                    radius: 0.05,
                    thickness: 0.0,
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Between(0.9, 1.5),
                    speed: MinMaxCurve::Between(3.0, 8.5),
                    size: MinMaxCurve::Between(0.05, 0.09),
                    color: color(rgba(2.5, 2.5, 2.5, 1.0)),
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    alpha: Some(over(Curve::from_points(&[
                        (0.0, 1.0),
                        (0.6, 0.9),
                        (1.0, 0.0),
                    ]))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(0.35),
                    drag: 1.7,
                    ..ForcesDesc::default()
                },
                trail: Some(spark_trail(8, 0.3)),
                render: DrawDesc {
                    blend: BlendMode::Additive,
                    tile: TILE_GLOW,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

/// A unit cube's vertices for mesh particles, in the rendering crate's
/// shared mesh record — position, colour, texture coordinate, normal,
/// tangent; sixteen `f32`s, sixty-four bytes per vertex — as bytes,
/// twenty-four vertices so each face shades flat.
#[must_use]
pub fn chunk_vertices() -> Vec<u8> {
    // Each face: its normal and two in-plane axes.
    const FACES: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
    ];
    let mut bytes = Vec::with_capacity(24 * 64);
    for (normal, u, v) in FACES {
        for (a, b) in [(-0.5f32, -0.5f32), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let record = [
                normal[0] * 0.5 + u[0] * a + v[0] * b,
                normal[1] * 0.5 + u[1] * a + v[1] * b,
                normal[2] * 0.5 + u[2] * a + v[2] * b,
                1.0,
                1.0,
                1.0,
                1.0,
                a + 0.5,
                b + 0.5,
                normal[0],
                normal[1],
                normal[2],
                u[0],
                u[1],
                u[2],
                1.0,
            ];
            for value in record {
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
        }
    }
    bytes
}

/// The index list that goes with [`chunk_vertices`]: two triangles per
/// face.
#[must_use]
pub fn chunk_indices() -> Vec<u32> {
    (0..6u32)
        .flat_map(|face| {
            let base = face * 4;
            [base, base + 1, base + 2, base, base + 2, base + 3]
        })
        .collect()
}

/// Every library effect with its name, in a fixed order.
#[must_use]
pub fn all() -> Vec<(&'static str, Effect)> {
    vec![
        ("smoke puff", smoke_puff()),
        ("dust kick-up", dust_kick()),
        ("sparks", sparks()),
        ("fire", fire()),
        ("snowfall", snowfall()),
        ("rain", rain()),
        ("confetti", confetti()),
        ("exhaust flame", exhaust_flame()),
        ("water splash", water_splash()),
        ("tyre smoke", tyre_smoke()),
        ("debris", debris()),
        ("fireworks", fireworks()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_inset_half_a_texel_from_its_grid_square() {
        let [u0, v0, u1, v1] = cell(1, 1);
        let texel = 1.0 / ATLAS_SIZE as f32;
        assert!((u0 - (0.25 + 0.5 * texel)).abs() < 1e-7);
        assert!((v0 - (0.25 + 0.5 * texel)).abs() < 1e-7);
        assert!((u1 - (0.5 - 0.5 * texel)).abs() < 1e-7);
        assert!((v1 - (0.5 - 0.5 * texel)).abs() < 1e-7);
        assert_eq!(cell(2, 0), TILE_STREAK);
    }

    #[test]
    fn a_square_outside_the_tile_grid_has_no_coverage() {
        assert_eq!(coverage(4, 0, 0.0, 0.0), 0.0);
        assert!(
            coverage(0, 0, 0.0, 0.0) > 0.9,
            "the glow is bright at its centre"
        );
    }

    #[test]
    #[allow(
        clippy::chunks_exact_to_as_chunks,
        reason = "a flat float buffer read back in records"
    )]
    fn the_chunk_mesh_is_a_closed_cube_of_twenty_four_vertices() {
        let vertices = chunk_vertices();
        assert_eq!(vertices.len(), 24 * 64);
        let indices = chunk_indices();
        assert_eq!(indices.len(), 36);
        assert!(indices.iter().all(|i| *i < 24));
        let floats: Vec<f32> = vertices
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        for vertex in floats.chunks_exact(16) {
            assert!(
                vertex[..3]
                    .iter()
                    .all(|c| (c.abs() - 0.5).abs() < 1e-6 || c.abs() <= 0.5)
            );
            let n = &vertex[9..12];
            assert!((n.iter().map(|c| c * c).sum::<f32>() - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn the_library_lists_every_effect_once_by_name() {
        let all = all();
        assert_eq!(all.len(), 12);
        let mut names: Vec<_> = all.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 12);
    }
}
