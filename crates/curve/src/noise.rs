//! Coherent noise: value, gradient (improved Perlin) and simplex noise
//! in up to four dimensions, cellular noise, fractal sums, domain
//! warping and curl noise.
//!
//! Everything is a pure function of a seed and a position. There is no
//! permutation table: lattice points are hashed directly, so a
//! [`Noise`] is eight bytes, costs one hash to create, and different
//! seeds give unrelated fields. The tileable variants wrap the lattice
//! at a whole number of cells, so the field repeats exactly with that
//! period.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "lattice arithmetic: floats are floored to cell indices and small integers become offsets"
)]
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "coordinates are named as the mathematics names them"
)]

//!
//! # Coordinates
//!
//! Positions are `f32`. Near zero a lattice cell holds millions of
//! distinct positions; near 1e5 it holds about a hundred, and the
//! field looks stepped; from 1.7e7 on every position is a lattice point
//! and the field is constant. Keep coordinates within a few thousand
//! cells of the origin — wrap them, or use a tileable variant — for
//! smooth results. A coordinate that is not finite reads as 0, and a
//! parameter that is not finite takes its default, so every function
//! here returns a finite number for every input.

use renew_math::{Vec2, Vec3};

use crate::num::{Bound, finite_or, unit};

const PRIME_X: u32 = 0x9E37_79B1;
const PRIME_Y: u32 = 0x85EB_CA77;
const PRIME_Z: u32 = 0xC2B2_AE3D;
const PRIME_W: u32 = 0x27D4_EB2F;

/// Scrambles a 32-bit value so that every input bit affects every
/// output bit.
#[inline]
#[must_use]
pub const fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x
}

/// A seed scrambled into the key the lattice hashes are built on.
///
/// The key is combined with the lattice coordinates by exclusive-or,
/// so two keys that differ by a coordinate's multiplier would be the
/// same field with two lattice columns exchanged. Hashing the seed
/// first means no simple relation between two seeds produces that.
#[inline]
const fn key_of(seed: u32) -> u32 {
    hash_u32(seed ^ 0x5EED_1A77)
}

#[inline]
fn lattice1(key: u32, x: i32) -> u32 {
    hash_u32(key ^ (x as u32).wrapping_mul(PRIME_X))
}

#[inline]
fn lattice2(key: u32, x: i32, y: i32) -> u32 {
    hash_u32(key ^ (x as u32).wrapping_mul(PRIME_X) ^ (y as u32).wrapping_mul(PRIME_Y))
}

#[inline]
fn lattice3(key: u32, x: i32, y: i32, z: i32) -> u32 {
    hash_u32(
        key ^ (x as u32).wrapping_mul(PRIME_X)
            ^ (y as u32).wrapping_mul(PRIME_Y)
            ^ (z as u32).wrapping_mul(PRIME_Z),
    )
}

#[inline]
fn lattice4(key: u32, x: i32, y: i32, z: i32, w: i32) -> u32 {
    hash_u32(
        key ^ (x as u32).wrapping_mul(PRIME_X)
            ^ (y as u32).wrapping_mul(PRIME_Y)
            ^ (z as u32).wrapping_mul(PRIME_Z)
            ^ (w as u32).wrapping_mul(PRIME_W),
    )
}

/// Hash of a 1D lattice point: the value [`Noise::new`]`(seed)` builds
/// its fields from.
#[inline]
#[must_use]
pub fn hash1(seed: u32, x: i32) -> u32 {
    lattice1(key_of(seed), x)
}

/// Hash of a 2D lattice point.
#[inline]
#[must_use]
pub fn hash2(seed: u32, x: i32, y: i32) -> u32 {
    lattice2(key_of(seed), x, y)
}

/// Hash of a 3D lattice point.
#[inline]
#[must_use]
pub fn hash3(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    lattice3(key_of(seed), x, y, z)
}

/// Hash of a 4D lattice point.
#[inline]
#[must_use]
pub fn hash4(seed: u32, x: i32, y: i32, z: i32, w: i32) -> u32 {
    lattice4(key_of(seed), x, y, z, w)
}

/// A hash mapped to `[0, 1)`.
#[inline]
#[must_use]
pub fn hash_to_unit(hash: u32) -> f32 {
    (hash >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// A hash mapped to `[-1, 1)`.
#[inline]
fn hash_to_signed(hash: u32) -> f32 {
    hash_to_unit(hash) * 2.0 - 1.0
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Derivative of [`fade`].
#[inline]
fn fade_slope(t: f32) -> f32 {
    30.0 * t * t * (t - 1.0) * (t - 1.0)
}

#[inline]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A coordinate made safe: not finite reads as 0, and anything beyond
/// a billion cells — far past where `f32` can tell positions apart — is
/// held there so no later arithmetic can overflow.
#[inline]
fn coordinate(x: f32) -> f32 {
    finite_or(x, 0.0).clamp(-1.0e9, 1.0e9)
}

/// Cell index and position within the cell.
#[inline]
fn split(x: f32) -> (i32, f32) {
    let x = coordinate(x);
    let floor = x.floor();
    (floor as i32, x - floor)
}

#[inline]
fn wrap(index: i32, period: u32) -> i32 {
    index.rem_euclid(period.clamp(1, i32::MAX as u32) as i32)
}

/// One over the largest value 3D gradient noise can reach with the
/// twelve edge gradients (1.036 354, found by searching positions and
/// gradient choices), less a hair for rounding.
const PERLIN3_SCALE: f32 = 0.9649;

/// One over the largest value 4D gradient noise can reach with its 32
/// gradients (1.536 582).
const PERLIN4_SCALE: f32 = 0.6507;

/// One over the largest value 3D simplex noise can reach with a
/// falloff radius² of 0.5 (0.013 007 2).
const SIMPLEX3_SCALE: f32 = 76.8;

/// One over the largest value 4D simplex noise can reach with a
/// falloff radius² of 0.5 (0.015 929 2).
const SIMPLEX4_SCALE: f32 = 62.7;

/// The squared reach of a simplex corner's contribution. One half is
/// the squared distance from a corner to the far side of the simplices
/// that share it, in two, three and four dimensions alike: a larger
/// reach leaks into simplices that do not count the corner, and the
/// field jumps at their faces.
const SIMPLEX_REACH: f32 = 0.5;

/// Eight unit gradient directions for 2D.
const GRAD2: [[f32; 2]; 8] = {
    const D: f32 = core::f32::consts::FRAC_1_SQRT_2;
    [
        [1.0, 0.0],
        [-1.0, 0.0],
        [0.0, 1.0],
        [0.0, -1.0],
        [D, D],
        [-D, D],
        [D, -D],
        [-D, -D],
    ]
};

#[inline]
fn grad2(hash: u32, x: f32, y: f32) -> f32 {
    let g = GRAD2[(hash & 7) as usize];
    g[0] * x + g[1] * y
}

/// The sixteen gradient directions of improved Perlin noise in 3D: the
/// twelve cube-edge directions (length √2) with four repeated so that
/// four hash bits select one without a branch.
const GRAD3: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

/// The 32 gradient directions of Perlin noise in 4D: `(0, ±1, ±1, ±1)`
/// and its permutations (length √3), laid out so five hash bits select
/// one.
const GRAD4: [[f32; 4]; 32] = {
    let mut table = [[0.0f32; 4]; 32];
    let mut h = 0;
    while h < 32 {
        let first = if h < 24 { 0 } else { 1 };
        let second = if h < 16 { 1 } else { 2 };
        let third = if h < 8 { 2 } else { 3 };
        table[h][first] = if h & 1 != 0 { -1.0 } else { 1.0 };
        table[h][second] = if h & 2 != 0 { -1.0 } else { 1.0 };
        table[h][third] = if h & 4 != 0 { -1.0 } else { 1.0 };
        h += 1;
    }
    table
};

/// The gradient direction a hash selects in 3D.
#[inline]
fn grad3_vector(hash: u32) -> [f32; 3] {
    GRAD3[(hash & 15) as usize]
}

/// Dot product with one of the twelve cube-edge directions (length √2).
#[inline]
fn grad3(hash: u32, x: f32, y: f32, z: f32) -> f32 {
    let g = grad3_vector(hash);
    g[0] * x + g[1] * y + g[2] * z
}

/// Value and exact gradient of `N` (at most four) gradient-noise fields
/// that share one hash per lattice point: field `k` picks its gradient
/// from bits `8k..8k+4`. Field 0 is the field of `perlin3`.
fn perlin3_channels<const N: usize>(key: u32, p: [f32; 3]) -> [(f32, [f32; 3]); N] {
    let (xi, xf) = split(p[0]);
    let (yi, yf) = split(p[1]);
    let (zi, zf) = split(p[2]);
    let fades = [fade(xf), fade(yf), fade(zf)];
    let slopes = [fade_slope(xf), fade_slope(yf), fade_slope(zf)];
    let mut out = [(0.0f32, [0.0f32; 3]); N];
    for corner in 0..8i32 {
        let d = [corner & 1, (corner >> 1) & 1, (corner >> 2) & 1];
        let (mut w, mut dw) = ([0.0f32; 3], [0.0f32; 3]);
        for axis in 0..3 {
            if d[axis] == 0 {
                w[axis] = 1.0 - fades[axis];
                dw[axis] = -slopes[axis];
            } else {
                w[axis] = fades[axis];
                dw[axis] = slopes[axis];
            }
        }
        let weight = w[0] * w[1] * w[2];
        let weight_slopes = [
            dw[0] * w[1] * w[2],
            w[0] * dw[1] * w[2],
            w[0] * w[1] * dw[2],
        ];
        let offset = [xf - d[0] as f32, yf - d[1] as f32, zf - d[2] as f32];
        let hash = lattice3(
            key,
            xi.wrapping_add(d[0]),
            yi.wrapping_add(d[1]),
            zi.wrapping_add(d[2]),
        );
        for (channel, slot) in out.iter_mut().enumerate() {
            let g = grad3_vector(hash >> ((channel as u32 & 3) * 8));
            let dot = g[0] * offset[0] + g[1] * offset[1] + g[2] * offset[2];
            slot.0 += weight * dot;
            for axis in 0..3 {
                slot.1[axis] += weight_slopes[axis] * dot + weight * g[axis];
            }
        }
    }
    // The same normalisation as `perlin3_with`.
    for slot in &mut out {
        slot.0 *= PERLIN3_SCALE;
        for component in &mut slot.1 {
            *component *= PERLIN3_SCALE;
        }
    }
    out
}

/// Dot product with one of the 32 directions `(0, ±1, ±1, ±1)` and
/// permutations (length √3).
#[inline]
fn grad4(hash: u32, x: f32, y: f32, z: f32, w: f32) -> f32 {
    let g = GRAD4[(hash & 31) as usize];
    g[0] * x + g[1] * y + g[2] * z + g[3] * w
}

fn value2_with(x: f32, y: f32, lattice: impl Fn(i32, i32) -> u32) -> f32 {
    let (xi, xf) = split(x);
    let (yi, yf) = split(y);
    let (x1, y1) = (xi.wrapping_add(1), yi.wrapping_add(1));
    let u = fade(xf);
    let v = fade(yf);
    let bottom = mix(
        hash_to_signed(lattice(xi, yi)),
        hash_to_signed(lattice(x1, yi)),
        u,
    );
    let top = mix(
        hash_to_signed(lattice(xi, y1)),
        hash_to_signed(lattice(x1, y1)),
        u,
    );
    mix(bottom, top, v)
}

fn value3_with(x: f32, y: f32, z: f32, lattice: impl Fn(i32, i32, i32) -> u32) -> f32 {
    let (xi, xf) = split(x);
    let (yi, yf) = split(y);
    let (zi, zf) = split(z);
    let (u, v, w) = (fade(xf), fade(yf), fade(zf));
    let mut sum = 0.0;
    for corner in 0..8i32 {
        let (dx, dy, dz) = (corner & 1, (corner >> 1) & 1, (corner >> 2) & 1);
        let weight = if dx == 0 { 1.0 - u } else { u }
            * if dy == 0 { 1.0 - v } else { v }
            * if dz == 0 { 1.0 - w } else { w };
        let hash = lattice(
            xi.wrapping_add(dx),
            yi.wrapping_add(dy),
            zi.wrapping_add(dz),
        );
        sum += weight * hash_to_signed(hash);
    }
    sum
}

fn perlin2_with(x: f32, y: f32, lattice: impl Fn(i32, i32) -> u32) -> f32 {
    let (xi, xf) = split(x);
    let (yi, yf) = split(y);
    let (x1, y1) = (xi.wrapping_add(1), yi.wrapping_add(1));
    let u = fade(xf);
    let v = fade(yf);
    let bottom = mix(
        grad2(lattice(xi, yi), xf, yf),
        grad2(lattice(x1, yi), xf - 1.0, yf),
        u,
    );
    let top = mix(
        grad2(lattice(xi, y1), xf, yf - 1.0),
        grad2(lattice(x1, y1), xf - 1.0, yf - 1.0),
        u,
    );
    // Unit gradients bound the sum by √2 / 2.
    (mix(bottom, top, v) * core::f32::consts::SQRT_2).clamp(-1.0, 1.0)
}

fn perlin3_with(x: f32, y: f32, z: f32, lattice: impl Fn(i32, i32, i32) -> u32) -> f32 {
    let (xi, xf) = split(x);
    let (yi, yf) = split(y);
    let (zi, zf) = split(z);
    let (u, v, w) = (fade(xf), fade(yf), fade(zf));
    let mut sum = 0.0;
    for corner in 0..8i32 {
        let (dx, dy, dz) = (corner & 1, (corner >> 1) & 1, (corner >> 2) & 1);
        let weight = if dx == 0 { 1.0 - u } else { u }
            * if dy == 0 { 1.0 - v } else { v }
            * if dz == 0 { 1.0 - w } else { w };
        let hash = lattice(
            xi.wrapping_add(dx),
            yi.wrapping_add(dy),
            zi.wrapping_add(dz),
        );
        sum += weight * grad3(hash, xf - dx as f32, yf - dy as f32, zf - dz as f32);
    }
    // The largest value any choice of gradients can produce is 1.0364.
    (sum * PERLIN3_SCALE).clamp(-1.0, 1.0)
}

fn perlin4_with(p: [f32; 4], lattice: impl Fn(i32, i32, i32, i32) -> u32) -> f32 {
    let (xi, xf) = split(p[0]);
    let (yi, yf) = split(p[1]);
    let (zi, zf) = split(p[2]);
    let (wi, wf) = split(p[3]);
    let fades = [fade(xf), fade(yf), fade(zf), fade(wf)];
    let mut sum = 0.0;
    for corner in 0..16i32 {
        let d = [
            corner & 1,
            (corner >> 1) & 1,
            (corner >> 2) & 1,
            (corner >> 3) & 1,
        ];
        let mut weight = 1.0;
        for axis in 0..4 {
            weight *= if d[axis] == 0 {
                1.0 - fades[axis]
            } else {
                fades[axis]
            };
        }
        let hash = lattice(
            xi.wrapping_add(d[0]),
            yi.wrapping_add(d[1]),
            zi.wrapping_add(d[2]),
            wi.wrapping_add(d[3]),
        );
        sum += weight
            * grad4(
                hash,
                xf - d[0] as f32,
                yf - d[1] as f32,
                zf - d[2] as f32,
                wf - d[3] as f32,
            );
    }
    // The largest value any choice of gradients can produce is 1.5366.
    (sum * PERLIN4_SCALE).clamp(-1.0, 1.0)
}

/// How far apart two points are, for cellular noise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Distance {
    /// Straight-line distance: round cells.
    #[default]
    Euclidean,
    /// Sum of the axis distances: diamond cells.
    Manhattan,
    /// Largest axis distance: square cells.
    Chebyshev,
}

/// The result of a cellular (Worley) noise lookup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    /// Distance to the nearest feature point, in cells (zero at the
    /// point itself).
    pub f1: f32,
    /// Distance to the second-nearest feature point. `f2 − f1` is zero
    /// on cell borders.
    pub f2: f32,
    /// A hash identifying the nearest feature point: constant across
    /// its cell, usable as a per-cell random number.
    pub id: u32,
}

impl Cell {
    fn new() -> Self {
        Self {
            f1: f32::INFINITY,
            f2: f32::INFINITY,
            id: 0,
        }
    }

    #[inline]
    fn offer(&mut self, distance: f32, id: u32) {
        if distance < self.f1 {
            self.f2 = self.f1;
            self.f1 = distance;
            self.id = id;
        } else if distance < self.f2 {
            self.f2 = distance;
        }
    }

    fn finish(mut self, metric: Distance) -> Self {
        if metric == Distance::Euclidean {
            self.f1 = self.f1.sqrt();
            self.f2 = self.f2.sqrt();
        }
        self
    }
}

/// The furthest ring of cells a cellular search may reach. A feature
/// point can sit anywhere in its cell, so the 3×3 block is not always
/// enough; each further ring is searched only while a point in it
/// could still beat the second-nearest found, and by the fourth none
/// can.
const CELL_RINGS: i32 = 4;

fn cellular2_with(
    x: f32,
    y: f32,
    jitter: f32,
    metric: Distance,
    lattice: impl Fn(i32, i32) -> u32,
) -> Cell {
    let (xi, xf) = split(x);
    let (yi, yf) = split(y);
    let jitter = unit(jitter);
    let mut cell = Cell::new();
    let visit = |dx: i32, dy: i32, cell: &mut Cell| {
        let hash = lattice(xi.wrapping_add(dx), yi.wrapping_add(dy));
        let jx = (hash & 0xFFFF) as f32 * (1.0 / 65_536.0) - 0.5;
        let jy = (hash >> 16) as f32 * (1.0 / 65_536.0) - 0.5;
        let px = dx as f32 + 0.5 + jx * jitter - xf;
        let py = dy as f32 + 0.5 + jy * jitter - yf;
        let distance = match metric {
            Distance::Euclidean => px * px + py * py,
            Distance::Manhattan => px.abs() + py.abs(),
            Distance::Chebyshev => px.abs().max(py.abs()),
        };
        cell.offer(distance, hash);
    };
    for dy in -1..=1i32 {
        for dx in -1..=1i32 {
            visit(dx, dy, &mut cell);
        }
    }
    // Every point in ring `r` is at least `r − 1` cells plus the gap
    // to this cell's nearest wall away, along some axis.
    let gap = xf.min(1.0 - xf).min(yf).min(1.0 - yf);
    for ring in 2..=CELL_RINGS {
        let nearest = (ring - 1) as f32 + gap;
        let bound = if metric == Distance::Euclidean {
            nearest * nearest
        } else {
            nearest
        };
        if cell.f2 <= bound {
            break;
        }
        for dy in -ring..=ring {
            for dx in -ring..=ring {
                if dx.abs().max(dy.abs()) == ring {
                    visit(dx, dy, &mut cell);
                }
            }
        }
    }
    cell.finish(metric)
}

fn cellular3_with(
    p: [f32; 3],
    jitter: f32,
    metric: Distance,
    lattice: impl Fn(i32, i32, i32) -> u32,
) -> Cell {
    let (xi, xf) = split(p[0]);
    let (yi, yf) = split(p[1]);
    let (zi, zf) = split(p[2]);
    let jitter = unit(jitter);
    let mut cell = Cell::new();
    let visit = |dx: i32, dy: i32, dz: i32, cell: &mut Cell| {
        let hash = lattice(
            xi.wrapping_add(dx),
            yi.wrapping_add(dy),
            zi.wrapping_add(dz),
        );
        let jx = (hash & 0x3FF) as f32 * (1.0 / 1024.0) - 0.5;
        let jy = ((hash >> 10) & 0x3FF) as f32 * (1.0 / 1024.0) - 0.5;
        let jz = ((hash >> 20) & 0x3FF) as f32 * (1.0 / 1024.0) - 0.5;
        let px = dx as f32 + 0.5 + jx * jitter - xf;
        let py = dy as f32 + 0.5 + jy * jitter - yf;
        let pz = dz as f32 + 0.5 + jz * jitter - zf;
        let distance = match metric {
            Distance::Euclidean => px * px + py * py + pz * pz,
            Distance::Manhattan => px.abs() + py.abs() + pz.abs(),
            Distance::Chebyshev => px.abs().max(py.abs()).max(pz.abs()),
        };
        cell.offer(distance, hash);
    };
    for dz in -1..=1i32 {
        for dy in -1..=1i32 {
            for dx in -1..=1i32 {
                visit(dx, dy, dz, &mut cell);
            }
        }
    }
    let gap = xf.min(1.0 - xf).min(yf).min(1.0 - yf).min(zf).min(1.0 - zf);
    for ring in 2..=CELL_RINGS {
        let nearest = (ring - 1) as f32 + gap;
        let bound = if metric == Distance::Euclidean {
            nearest * nearest
        } else {
            nearest
        };
        if cell.f2 <= bound {
            break;
        }
        for dz in -ring..=ring {
            for dy in -ring..=ring {
                for dx in -ring..=ring {
                    if dx.abs().max(dy.abs()).max(dz.abs()) == ring {
                        visit(dx, dy, dz, &mut cell);
                    }
                }
            }
        }
    }
    cell.finish(metric)
}

/// Which smooth noise a fractal sum is built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Basis {
    /// Interpolated random values: cheapest, blockiest.
    Value,
    /// Improved gradient noise.
    #[default]
    Perlin,
    /// Simplex noise: fewer directional artefacts, cheaper in 4D. The
    /// tileable fractal sums use gradient noise in its place.
    Simplex,
}

/// The shape of a fractal sum: how many layers of noise, and how each
/// layer's frequency and amplitude relate to the one before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fractal {
    /// Number of layers: at least one, at most 32.
    pub octaves: u32,
    /// Frequency multiplier between layers; 2 doubles the detail.
    pub lacunarity: f32,
    /// Amplitude multiplier between layers; 0.5 halves the strength.
    pub gain: f32,
}

impl Default for Fractal {
    fn default() -> Self {
        Self {
            octaves: 5,
            lacunarity: 2.0,
            gain: 0.5,
        }
    }
}

/// More layers than this add detail far below `f32` precision; larger
/// counts are treated as this many.
const MAX_OCTAVES: u32 = 32;

impl Fractal {
    /// A fractal with the given layer count and the customary
    /// lacunarity 2, gain 0.5.
    #[must_use]
    pub fn octaves(octaves: u32) -> Self {
        Self {
            octaves,
            ..Self::default()
        }
    }

    /// The layer count, lacunarity and gain made safe: at most 32
    /// layers; a lacunarity that is not finite reads as 2 and a gain
    /// that is not finite as 0.5; both are limited to a magnitude that
    /// cannot overflow across 32 layers.
    fn layers(&self) -> (u32, f32, f32) {
        (
            self.octaves.clamp(1, MAX_OCTAVES),
            finite_or(self.lacunarity, 2.0).clamp(-1024.0, 1024.0),
            finite_or(self.gain, 0.5).clamp(-8.0, 8.0),
        )
    }

    /// Weighted sum of `sample(frequency, octave)` over the layers,
    /// divided by the sum of the layers' magnitudes so the range of
    /// `sample` is preserved — also for a negative gain, whose layers
    /// alternate in sign.
    pub fn sum(&self, mut sample: impl FnMut(f32, u32) -> f32) -> f32 {
        let (octaves, lacunarity, gain) = self.layers();
        let (mut total, mut norm) = (0.0f32, 0.0f32);
        let (mut amplitude, mut frequency) = (1.0f32, 1.0f32);
        for octave in 0..octaves {
            total += amplitude * sample(frequency, octave);
            norm += amplitude.abs();
            amplitude *= gain;
            frequency *= lacunarity;
        }
        if norm > 0.0 { total / norm } else { 0.0 }
    }

    /// Ridged multifractal over `sample` (expected in `[-1, 1]`):
    /// sharp crests where the noise crosses zero, each layer weighted
    /// by the one above so detail gathers on the ridges. In `[0, 1]`.
    pub fn ridged(&self, mut sample: impl FnMut(f32, u32) -> f32) -> f32 {
        let (octaves, lacunarity, gain) = self.layers();
        let (mut total, mut norm) = (0.0f32, 0.0f32);
        let (mut amplitude, mut frequency, mut weight) = (1.0f32, 1.0f32, 1.0f32);
        for octave in 0..octaves {
            let ridge = 1.0 - sample(frequency, octave).abs();
            let signal = ridge * ridge * weight;
            weight = (signal * 2.0).clamp(0.0, 1.0);
            total += amplitude.abs() * signal;
            norm += amplitude.abs();
            amplitude *= gain;
            frequency *= lacunarity;
        }
        if norm > 0.0 { unit(total / norm) } else { 0.0 }
    }

    /// Turbulence over `sample` (expected in `[-1, 1]`): the sum of
    /// absolute values, billowy with creases at zero. In `[0, 1]`.
    pub fn turbulence(&self, mut sample: impl FnMut(f32, u32) -> f32) -> f32 {
        let positive = Fractal {
            gain: self.layers().2.abs(),
            ..*self
        };
        positive.sum(|frequency, octave| sample(frequency, octave).abs())
    }

    /// The whole-number lacunarity the tileable sums use.
    fn whole_lacunarity(&self) -> u32 {
        finite_or(self.lacunarity, 2.0).round().clamp(1.0, 16.0) as u32
    }
}

const F2: f32 = 0.366_025_4;
const G2: f32 = 0.211_324_87;
const F3: f32 = 1.0 / 3.0;
const G3: f32 = 1.0 / 6.0;
const F4: f32 = 0.309_017;
const G4: f32 = 0.138_196_6;

/// A seeded source of coherent noise.
///
/// Positions are in lattice cells: features are about one unit across,
/// so scale the input to choose a frequency. Unless stated otherwise a
/// result lies in `[-1, 1]` and is zero-centred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Noise {
    seed: u32,
    /// The seed scrambled once, so the per-lattice-point hash does not
    /// have to do it.
    key: u32,
}

impl Default for Noise {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Noise {
    /// A noise source for `seed`. Different seeds give unrelated
    /// fields.
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self {
            seed,
            key: key_of(seed),
        }
    }

    /// The seed this source was made from.
    #[must_use]
    pub const fn seed(self) -> u32 {
        self.seed
    }

    /// An unrelated source derived from this one and `index` — one per
    /// octave, per axis, per channel.
    #[must_use]
    pub fn derive(self, index: u32) -> Self {
        Self::new(hash_u32(
            self.key ^ index.wrapping_mul(PRIME_W).wrapping_add(PRIME_Z),
        ))
    }

    /// 1D value noise.
    #[must_use]
    pub fn value1(self, x: f32) -> f32 {
        let (xi, xf) = split(x);
        mix(
            hash_to_signed(lattice1(self.key, xi)),
            hash_to_signed(lattice1(self.key, xi.wrapping_add(1))),
            fade(xf),
        )
    }

    /// 2D value noise.
    #[must_use]
    pub fn value2(self, x: f32, y: f32) -> f32 {
        value2_with(x, y, |i, j| lattice2(self.key, i, j))
    }

    /// 3D value noise.
    #[must_use]
    pub fn value3(self, x: f32, y: f32, z: f32) -> f32 {
        value3_with(x, y, z, |i, j, k| lattice3(self.key, i, j, k))
    }

    /// 4D value noise.
    #[must_use]
    pub fn value4(self, x: f32, y: f32, z: f32, w: f32) -> f32 {
        let (xi, xf) = split(x);
        let (yi, yf) = split(y);
        let (zi, zf) = split(z);
        let (wi, wf) = split(w);
        let fades = [fade(xf), fade(yf), fade(zf), fade(wf)];
        let mut sum = 0.0;
        for corner in 0..16i32 {
            let d = [
                corner & 1,
                (corner >> 1) & 1,
                (corner >> 2) & 1,
                (corner >> 3) & 1,
            ];
            let mut weight = 1.0;
            for axis in 0..4 {
                weight *= if d[axis] == 0 {
                    1.0 - fades[axis]
                } else {
                    fades[axis]
                };
            }
            let hash = lattice4(
                self.key,
                xi.wrapping_add(d[0]),
                yi.wrapping_add(d[1]),
                zi.wrapping_add(d[2]),
                wi.wrapping_add(d[3]),
            );
            sum += weight * hash_to_signed(hash);
        }
        sum
    }

    /// 2D value noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn value2_tiled(self, x: f32, y: f32, period: [u32; 2]) -> f32 {
        value2_with(x, y, |i, j| {
            lattice2(self.key, wrap(i, period[0]), wrap(j, period[1]))
        })
    }

    /// 3D value noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn value3_tiled(self, x: f32, y: f32, z: f32, period: [u32; 3]) -> f32 {
        value3_with(x, y, z, |i, j, k| {
            lattice3(
                self.key,
                wrap(i, period[0]),
                wrap(j, period[1]),
                wrap(k, period[2]),
            )
        })
    }

    /// 1D gradient noise.
    #[must_use]
    pub fn perlin1(self, x: f32) -> f32 {
        let (xi, xf) = split(x);
        let left = hash_to_signed(lattice1(self.key, xi)) * xf;
        let right = hash_to_signed(lattice1(self.key, xi.wrapping_add(1))) * (xf - 1.0);
        (mix(left, right, fade(xf)) * 2.0).clamp(-1.0, 1.0)
    }

    /// 2D improved gradient (Perlin) noise. Zero at lattice points.
    #[must_use]
    pub fn perlin2(self, x: f32, y: f32) -> f32 {
        perlin2_with(x, y, |i, j| lattice2(self.key, i, j))
    }

    /// 3D improved gradient (Perlin) noise, scaled by the largest value
    /// it can reach, so `[-1, 1]` is exact; ordinary samples reach about
    /// ±0.96.
    #[must_use]
    pub fn perlin3(self, x: f32, y: f32, z: f32) -> f32 {
        perlin3_with(x, y, z, |i, j, k| lattice3(self.key, i, j, k))
    }

    /// 4D improved gradient (Perlin) noise, scaled by the largest value
    /// it can reach, so `[-1, 1]` is exact. Its extremes need many
    /// gradients to line up at once and are rare: ordinary samples reach
    /// about ±0.73, so multiply by about 1.35 (and clamp) for the
    /// contrast of the 2D and 3D forms.
    #[must_use]
    pub fn perlin4(self, x: f32, y: f32, z: f32, w: f32) -> f32 {
        perlin4_with([x, y, z, w], |i, j, k, l| lattice4(self.key, i, j, k, l))
    }

    /// 2D gradient noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn perlin2_tiled(self, x: f32, y: f32, period: [u32; 2]) -> f32 {
        perlin2_with(x, y, |i, j| {
            lattice2(self.key, wrap(i, period[0]), wrap(j, period[1]))
        })
    }

    /// 3D gradient noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn perlin3_tiled(self, x: f32, y: f32, z: f32, period: [u32; 3]) -> f32 {
        perlin3_with(x, y, z, |i, j, k| {
            lattice3(
                self.key,
                wrap(i, period[0]),
                wrap(j, period[1]),
                wrap(k, period[2]),
            )
        })
    }

    /// 4D gradient noise repeating every `period` cells on each axis —
    /// for instance a 3D field that also loops in time.
    #[must_use]
    pub fn perlin4_tiled(self, p: [f32; 4], period: [u32; 4]) -> f32 {
        perlin4_with(p, |i, j, k, l| {
            lattice4(
                self.key,
                wrap(i, period[0]),
                wrap(j, period[1]),
                wrap(k, period[2]),
                wrap(l, period[3]),
            )
        })
    }

    /// 2D simplex noise.
    #[must_use]
    pub fn simplex2(self, x: f32, y: f32) -> f32 {
        let (x, y) = (coordinate(x), coordinate(y));
        let skew = (x + y) * F2;
        let i = (x + skew).floor();
        let j = (y + skew).floor();
        let unskew = (i + j) * G2;
        let x0 = x - (i - unskew);
        let y0 = y - (j - unskew);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - i1 as f32 + G2;
        let y1 = y0 - j1 as f32 + G2;
        let x2 = x0 - 1.0 + 2.0 * G2;
        let y2 = y0 - 1.0 + 2.0 * G2;
        let (i, j) = (i as i32, j as i32);
        let corner = |dx: f32, dy: f32, hash: u32| {
            let falloff = SIMPLEX_REACH - dx * dx - dy * dy;
            if falloff <= 0.0 {
                0.0
            } else {
                let squared = falloff * falloff;
                squared * squared * grad2(hash, dx, dy)
            }
        };
        let sum = corner(x0, y0, lattice2(self.key, i, j))
            + corner(
                x1,
                y1,
                lattice2(self.key, i.wrapping_add(i1), j.wrapping_add(j1)),
            )
            + corner(
                x2,
                y2,
                lattice2(self.key, i.wrapping_add(1), j.wrapping_add(1)),
            );
        // Unit gradients peak at the middle of a simplex edge: 1 / 99.2.
        (sum * 99.2).clamp(-1.0, 1.0)
    }

    /// 3D simplex noise.
    #[must_use]
    pub fn simplex3(self, x: f32, y: f32, z: f32) -> f32 {
        let (x, y, z) = (coordinate(x), coordinate(y), coordinate(z));
        let skew = (x + y + z) * F3;
        let i = (x + skew).floor();
        let j = (y + skew).floor();
        let k = (z + skew).floor();
        let unskew = (i + j + k) * G3;
        let x0 = x - (i - unskew);
        let y0 = y - (j - unskew);
        let z0 = z - (k - unskew);
        let (first, second): ([i32; 3], [i32; 3]) = if x0 >= y0 {
            if y0 >= z0 {
                ([1, 0, 0], [1, 1, 0])
            } else if x0 >= z0 {
                ([1, 0, 0], [1, 0, 1])
            } else {
                ([0, 0, 1], [1, 0, 1])
            }
        } else if y0 < z0 {
            ([0, 0, 1], [0, 1, 1])
        } else if x0 < z0 {
            ([0, 1, 0], [0, 1, 1])
        } else {
            ([0, 1, 0], [1, 1, 0])
        };
        let (i, j, k) = (i as i32, j as i32, k as i32);
        let corner = |offset: [i32; 3], shift: f32| {
            let dx = x0 - offset[0] as f32 + shift;
            let dy = y0 - offset[1] as f32 + shift;
            let dz = z0 - offset[2] as f32 + shift;
            let falloff = SIMPLEX_REACH - dx * dx - dy * dy - dz * dz;
            if falloff <= 0.0 {
                return 0.0;
            }
            let hash = lattice3(
                self.key,
                i.wrapping_add(offset[0]),
                j.wrapping_add(offset[1]),
                k.wrapping_add(offset[2]),
            );
            let squared = falloff * falloff;
            squared * squared * grad3(hash, dx, dy, dz)
        };
        let sum = corner([0, 0, 0], 0.0)
            + corner(first, G3)
            + corner(second, 2.0 * G3)
            + corner([1, 1, 1], 3.0 * G3);
        (sum * SIMPLEX3_SCALE).clamp(-1.0, 1.0)
    }

    /// 4D simplex noise.
    #[must_use]
    pub fn simplex4(self, x: f32, y: f32, z: f32, w: f32) -> f32 {
        let p = [x, y, z, w].map(coordinate);
        let [x, y, z, w] = p;
        let skew = (x + y + z + w) * F4;
        let cell = p.map(|c| (c + skew).floor());
        let unskew = (cell[0] + cell[1] + cell[2] + cell[3]) * G4;
        let mut origin = [0.0f32; 4];
        for axis in 0..4 {
            origin[axis] = p[axis] - (cell[axis] - unskew);
        }
        // Rank each coordinate by how many others it exceeds; the
        // simplex is walked from the largest coordinate to the smallest.
        let mut rank = [0i32; 4];
        for a in 0..4 {
            for b in (a + 1)..4 {
                if origin[a] > origin[b] {
                    rank[a] += 1;
                } else {
                    rank[b] += 1;
                }
            }
        }
        let base = cell.map(|c| c as i32);
        let mut sum = 0.0;
        for step in 0..5i32 {
            let mut offset = [0i32; 4];
            for axis in 0..4 {
                offset[axis] = i32::from(rank[axis] >= 4 - step);
            }
            let shift = step as f32 * G4;
            let mut d = [0.0f32; 4];
            let mut falloff = SIMPLEX_REACH;
            for axis in 0..4 {
                d[axis] = origin[axis] - offset[axis] as f32 + shift;
                falloff -= d[axis] * d[axis];
            }
            if falloff <= 0.0 {
                continue;
            }
            let hash = lattice4(
                self.key,
                base[0].wrapping_add(offset[0]),
                base[1].wrapping_add(offset[1]),
                base[2].wrapping_add(offset[2]),
                base[3].wrapping_add(offset[3]),
            );
            let squared = falloff * falloff;
            sum += squared * squared * grad4(hash, d[0], d[1], d[2], d[3]);
        }
        (sum * SIMPLEX4_SCALE).clamp(-1.0, 1.0)
    }

    /// 2D simplex noise that repeats every `period_x` by `period_y`
    /// units (any positive size, not only whole cells), made by
    /// wrapping the plane onto a torus in 4D. The torus is sized so the
    /// detail matches [`Noise::simplex2`] at the same scale. Periods
    /// below about four units curl the torus tightly enough to stretch
    /// the pattern; a period that is not a number reads as the
    /// smallest, 0.001.
    #[must_use]
    pub fn simplex2_tiled(self, x: f32, y: f32, period_x: f32, period_y: f32) -> f32 {
        use core::f32::consts::TAU;
        // 4D simplex noise read along a plane has 2.3 times coarser
        // detail than 2D simplex noise (measured as the ratio of their
        // root-mean-square slopes), so the torus is that much larger.
        const DETAIL: f32 = 2.3;
        // `bound` puts a period that is not a number on the smallest.
        let period_x = period_x.bound(1.0e-3, 1.0e6);
        let period_y = period_y.bound(1.0e-3, 1.0e6);
        let radius_x = period_x / TAU * DETAIL;
        let radius_y = period_y / TAU * DETAIL;
        let (sin_x, cos_x) = (coordinate(x) / period_x * TAU).sin_cos();
        let (sin_y, cos_y) = (coordinate(y) / period_y * TAU).sin_cos();
        self.simplex4(
            cos_x * radius_x,
            sin_x * radius_x,
            cos_y * radius_y,
            sin_y * radius_y,
        )
    }

    /// 2D cellular (Worley) noise. `jitter` in `[0, 1]` moves feature
    /// points off the cell centres: 0 is a regular grid, 1 fully
    /// scattered (not-a-number reads as 0). The two nearest points are
    /// found exactly at every jitter: the search widens beyond the
    /// surrounding 3×3 cells in the rare places that needs it.
    #[must_use]
    pub fn cellular2(self, x: f32, y: f32, jitter: f32, metric: Distance) -> Cell {
        cellular2_with(x, y, jitter, metric, |i, j| lattice2(self.key, i, j))
    }

    /// 3D cellular (Worley) noise.
    #[must_use]
    pub fn cellular3(self, x: f32, y: f32, z: f32, jitter: f32, metric: Distance) -> Cell {
        cellular3_with([x, y, z], jitter, metric, |i, j, k| {
            lattice3(self.key, i, j, k)
        })
    }

    /// 2D cellular noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn cellular2_tiled(
        self,
        x: f32,
        y: f32,
        period: [u32; 2],
        jitter: f32,
        metric: Distance,
    ) -> Cell {
        cellular2_with(x, y, jitter, metric, |i, j| {
            lattice2(self.key, wrap(i, period[0]), wrap(j, period[1]))
        })
    }

    /// 3D cellular noise repeating every `period` cells on each axis.
    #[must_use]
    pub fn cellular3_tiled(
        self,
        p: [f32; 3],
        period: [u32; 3],
        jitter: f32,
        metric: Distance,
    ) -> Cell {
        cellular3_with(p, jitter, metric, |i, j, k| {
            lattice3(
                self.key,
                wrap(i, period[0]),
                wrap(j, period[1]),
                wrap(k, period[2]),
            )
        })
    }

    /// One 2D sample of the chosen basis.
    #[must_use]
    pub fn sample2(self, basis: Basis, x: f32, y: f32) -> f32 {
        match basis {
            Basis::Value => self.value2(x, y),
            Basis::Perlin => self.perlin2(x, y),
            Basis::Simplex => self.simplex2(x, y),
        }
    }

    /// One 3D sample of the chosen basis.
    #[must_use]
    pub fn sample3(self, basis: Basis, x: f32, y: f32, z: f32) -> f32 {
        match basis {
            Basis::Value => self.value3(x, y, z),
            Basis::Perlin => self.perlin3(x, y, z),
            Basis::Simplex => self.simplex3(x, y, z),
        }
    }

    /// One 4D sample of the chosen basis.
    #[must_use]
    pub fn sample4(self, basis: Basis, x: f32, y: f32, z: f32, w: f32) -> f32 {
        match basis {
            Basis::Value => self.value4(x, y, z, w),
            Basis::Perlin => self.perlin4(x, y, z, w),
            Basis::Simplex => self.simplex4(x, y, z, w),
        }
    }

    /// 2D fractal Brownian motion: layered noise, each layer finer and
    /// fainter. In `[-1, 1]`.
    #[must_use]
    pub fn fbm2(self, basis: Basis, x: f32, y: f32, fractal: &Fractal) -> f32 {
        fractal.sum(|f, octave| self.derive(octave).sample2(basis, x * f, y * f))
    }

    /// 3D fractal Brownian motion. In `[-1, 1]`.
    #[must_use]
    pub fn fbm3(self, basis: Basis, x: f32, y: f32, z: f32, fractal: &Fractal) -> f32 {
        fractal.sum(|f, octave| self.derive(octave).sample3(basis, x * f, y * f, z * f))
    }

    /// 4D fractal Brownian motion. In `[-1, 1]`.
    #[must_use]
    pub fn fbm4(self, basis: Basis, p: [f32; 4], fractal: &Fractal) -> f32 {
        fractal.sum(|f, octave| {
            self.derive(octave)
                .sample4(basis, p[0] * f, p[1] * f, p[2] * f, p[3] * f)
        })
    }

    /// 2D ridged multifractal. In `[0, 1]`, crests near one.
    #[must_use]
    pub fn ridged2(self, basis: Basis, x: f32, y: f32, fractal: &Fractal) -> f32 {
        fractal.ridged(|f, octave| self.derive(octave).sample2(basis, x * f, y * f))
    }

    /// 3D ridged multifractal. In `[0, 1]`.
    #[must_use]
    pub fn ridged3(self, basis: Basis, x: f32, y: f32, z: f32, fractal: &Fractal) -> f32 {
        fractal.ridged(|f, octave| self.derive(octave).sample3(basis, x * f, y * f, z * f))
    }

    /// 2D turbulence. In `[0, 1]`.
    #[must_use]
    pub fn turbulence2(self, basis: Basis, x: f32, y: f32, fractal: &Fractal) -> f32 {
        fractal.turbulence(|f, octave| self.derive(octave).sample2(basis, x * f, y * f))
    }

    /// 3D turbulence. In `[0, 1]`.
    #[must_use]
    pub fn turbulence3(self, basis: Basis, x: f32, y: f32, z: f32, fractal: &Fractal) -> f32 {
        fractal.turbulence(|f, octave| self.derive(octave).sample3(basis, x * f, y * f, z * f))
    }

    /// 2D fractal Brownian motion repeating every `period` cells. The
    /// lacunarity is rounded to a whole number so every layer tiles;
    /// [`Basis::Simplex`] is replaced by gradient noise.
    #[must_use]
    pub fn fbm2_tiled(
        self,
        basis: Basis,
        x: f32,
        y: f32,
        period: [u32; 2],
        fractal: &Fractal,
    ) -> f32 {
        let lacunarity = fractal.whole_lacunarity();
        let whole = Fractal {
            lacunarity: lacunarity as f32,
            ..*fractal
        };
        whole.sum(|f, octave| {
            let scale = lacunarity.saturating_pow(octave);
            let layer_period = period.map(|p| p.max(1).saturating_mul(scale));
            let source = self.derive(octave);
            match basis {
                Basis::Value => source.value2_tiled(x * f, y * f, layer_period),
                Basis::Perlin | Basis::Simplex => source.perlin2_tiled(x * f, y * f, layer_period),
            }
        })
    }

    /// 3D fractal Brownian motion repeating every `period` cells; see
    /// [`Noise::fbm2_tiled`].
    #[must_use]
    pub fn fbm3_tiled(self, basis: Basis, p: [f32; 3], period: [u32; 3], fractal: &Fractal) -> f32 {
        let lacunarity = fractal.whole_lacunarity();
        let whole = Fractal {
            lacunarity: lacunarity as f32,
            ..*fractal
        };
        whole.sum(|f, octave| {
            let scale = lacunarity.saturating_pow(octave);
            let layer_period = period.map(|c| c.max(1).saturating_mul(scale));
            let source = self.derive(octave);
            match basis {
                Basis::Value => source.value3_tiled(p[0] * f, p[1] * f, p[2] * f, layer_period),
                Basis::Perlin | Basis::Simplex => {
                    source.perlin3_tiled(p[0] * f, p[1] * f, p[2] * f, layer_period)
                }
            }
        })
    }

    /// Domain warping in 2D: the position pushed by up to `amplitude`
    /// units along two unrelated fractal fields. Feed the result to any
    /// other noise for swirled, folded patterns.
    #[must_use]
    pub fn warp2(self, basis: Basis, x: f32, y: f32, amplitude: f32, fractal: &Fractal) -> Vec2 {
        let (x, y, amplitude) = (coordinate(x), coordinate(y), finite_or(amplitude, 0.0));
        Vec2::new(
            x + amplitude * self.derive(0x57A1).fbm2(basis, x, y, fractal),
            y + amplitude * self.derive(0x57A2).fbm2(basis, x, y, fractal),
        )
    }

    /// Domain warping in 3D; see [`Noise::warp2`].
    #[must_use]
    pub fn warp3(self, basis: Basis, p: Vec3, amplitude: f32, fractal: &Fractal) -> Vec3 {
        let p = Vec3::new(coordinate(p.x), coordinate(p.y), coordinate(p.z));
        let amplitude = finite_or(amplitude, 0.0);
        Vec3::new(
            p.x + amplitude * self.derive(0x57A1).fbm3(basis, p.x, p.y, p.z, fractal),
            p.y + amplitude * self.derive(0x57A2).fbm3(basis, p.x, p.y, p.z, fractal),
            p.z + amplitude * self.derive(0x57A3).fbm3(basis, p.x, p.y, p.z, fractal),
        )
    }

    /// 2D gradient noise together with its exact gradient: the value
    /// [`Noise::perlin2`] returns and its rate of change along `x` and
    /// `y`, from one pass over the lattice. The slope of a noise
    /// height-field without finite differences.
    #[must_use]
    pub fn perlin2_gradient(self, x: f32, y: f32) -> (f32, Vec2) {
        let (xi, xf) = split(x);
        let (yi, yf) = split(y);
        let fades = [fade(xf), fade(yf)];
        let slopes = [fade_slope(xf), fade_slope(yf)];
        let (mut value, mut gradient) = (0.0f32, [0.0f32; 2]);
        for corner in 0..4i32 {
            let d = [corner & 1, (corner >> 1) & 1];
            let (mut w, mut dw) = ([0.0f32; 2], [0.0f32; 2]);
            for axis in 0..2 {
                if d[axis] == 0 {
                    w[axis] = 1.0 - fades[axis];
                    dw[axis] = -slopes[axis];
                } else {
                    w[axis] = fades[axis];
                    dw[axis] = slopes[axis];
                }
            }
            let offset = [xf - d[0] as f32, yf - d[1] as f32];
            let hash = lattice2(self.key, xi.wrapping_add(d[0]), yi.wrapping_add(d[1]));
            let g = GRAD2[(hash & 7) as usize];
            let dot = g[0] * offset[0] + g[1] * offset[1];
            let weight = w[0] * w[1];
            value += weight * dot;
            gradient[0] += dw[0] * w[1] * dot + weight * g[0];
            gradient[1] += w[0] * dw[1] * dot + weight * g[1];
        }
        let scale = core::f32::consts::SQRT_2;
        (
            (value * scale).clamp(-1.0, 1.0),
            Vec2::new(gradient[0] * scale, gradient[1] * scale),
        )
    }

    /// 3D gradient noise together with its exact gradient: the value
    /// [`Noise::perlin3`] returns and its rate of change along each
    /// axis, from one pass over the lattice.
    #[must_use]
    pub fn perlin3_gradient(self, x: f32, y: f32, z: f32) -> (f32, Vec3) {
        let [(value, gradient)] = perlin3_channels::<1>(self.key, [x, y, z]);
        (
            value.clamp(-1.0, 1.0),
            Vec3::new(gradient[0], gradient[1], gradient[2]),
        )
    }

    /// 2D curl noise: a divergence-free flow field (nothing piles up or
    /// thins out), the perpendicular gradient of a fractal potential,
    /// computed from exact derivatives. Magnitude is of order one.
    #[must_use]
    pub fn curl2(self, x: f32, y: f32, fractal: &Fractal) -> Vec2 {
        let (octaves, lacunarity, gain) = fractal.layers();
        let (mut total, mut norm) = (Vec2::new(0.0, 0.0), 0.0f32);
        let (mut amplitude, mut frequency) = (1.0f32, 1.0f32);
        for octave in 0..octaves {
            let (_, slope) = self
                .derive(octave)
                .perlin2_gradient(x * frequency, y * frequency);
            total += Vec2::new(slope.y, -slope.x) * (amplitude * frequency);
            norm += amplitude.abs();
            amplitude *= gain;
            frequency *= lacunarity;
        }
        if norm > 0.0 {
            total * (1.0 / norm)
        } else {
            total
        }
    }

    /// 3D curl noise: the curl of a vector potential made of three
    /// unrelated fractal gradient-noise fields. Divergence-free, so
    /// particles advected by it swirl without bunching. Magnitude is of
    /// order one.
    ///
    /// The three fields share each lattice hash and their derivatives
    /// are exact, so one layer costs a single pass over eight lattice
    /// points — cheap enough to call per particle.
    #[must_use]
    pub fn curl3(self, p: Vec3, fractal: &Fractal) -> Vec3 {
        let (octaves, lacunarity, gain) = fractal.layers();
        let (mut total, mut norm) = (Vec3::new(0.0, 0.0, 0.0), 0.0f32);
        let (mut amplitude, mut frequency) = (1.0f32, 1.0f32);
        for octave in 0..octaves {
            let fields = perlin3_channels::<3>(
                self.derive(octave).key,
                [p.x * frequency, p.y * frequency, p.z * frequency],
            );
            // fields[k].1[axis] is d(potential k) / d(axis).
            let curl = Vec3::new(
                fields[2].1[1] - fields[1].1[2],
                fields[0].1[2] - fields[2].1[0],
                fields[1].1[0] - fields[0].1[1],
            );
            total += curl * (amplitude * frequency);
            norm += amplitude.abs();
            amplitude *= gain;
            frequency *= lacunarity;
        }
        if norm > 0.0 {
            total * (1.0 / norm)
        } else {
            total
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A low-discrepancy sweep of positions, including negatives.
    fn sweep(count: u32) -> impl Iterator<Item = [f32; 4]> {
        (0..count).map(|i| {
            let t = i as f32;
            [
                t * 0.137 - 40.0,
                t * 0.071 + 13.3,
                t * 0.219 - 7.7,
                t * 0.053 + 2.1,
            ]
        })
    }

    #[test]
    fn every_basis_stays_in_range_and_actually_varies() {
        type Sampler = fn(Noise, [f32; 4]) -> f32;
        let noise = Noise::new(1234);
        let kinds: [(&str, Sampler); 11] = [
            ("value1", |n, p| n.value1(p[0])),
            ("value2", |n, p| n.value2(p[0], p[1])),
            ("value3", |n, p| n.value3(p[0], p[1], p[2])),
            ("value4", |n, p| n.value4(p[0], p[1], p[2], p[3])),
            ("perlin1", |n, p| n.perlin1(p[0])),
            ("perlin2", |n, p| n.perlin2(p[0], p[1])),
            ("perlin3", |n, p| n.perlin3(p[0], p[1], p[2])),
            ("perlin4", |n, p| n.perlin4(p[0], p[1], p[2], p[3])),
            ("simplex2", |n, p| n.simplex2(p[0], p[1])),
            ("simplex3", |n, p| n.simplex3(p[0], p[1], p[2])),
            ("simplex4", |n, p| n.simplex4(p[0], p[1], p[2], p[3])),
        ];
        for (name, sample) in kinds {
            let (mut low, mut high, mut total) = (f32::MAX, f32::MIN, 0.0f32);
            for p in sweep(4000) {
                let value = sample(noise, p);
                assert!((-1.0..=1.0).contains(&value), "{name} at {p:?}: {value}");
                low = low.min(value);
                high = high.max(value);
                total += value;
            }
            assert!(low < -0.35 && high > 0.35, "{name} spans {low}..{high}");
            assert!(
                (total / 4000.0).abs() < 0.12,
                "{name} mean {}",
                total / 4000.0
            );
        }
    }

    #[test]
    fn noise_is_continuous_and_seeded() {
        let noise = Noise::new(9);
        for p in sweep(500) {
            let step = 1.0e-3;
            for (name, here, there) in [
                (
                    "perlin3",
                    noise.perlin3(p[0], p[1], p[2]),
                    noise.perlin3(p[0] + step, p[1], p[2]),
                ),
                (
                    "simplex2",
                    noise.simplex2(p[0], p[1]),
                    noise.simplex2(p[0] + step, p[1]),
                ),
                (
                    "simplex4",
                    noise.simplex4(p[0], p[1], p[2], p[3]),
                    noise.simplex4(p[0], p[1], p[2], p[3] + step),
                ),
            ] {
                assert!((here - there).abs() < 0.02, "{name} jumps at {p:?}");
            }
        }
        let other = Noise::new(10);
        let differing = sweep(200)
            .filter(|p| (noise.perlin2(p[0], p[1]) - other.perlin2(p[0], p[1])).abs() > 0.05)
            .count();
        assert!(differing > 100, "seeds should give different fields");
        assert!((noise.perlin2(3.7, -2.2) - Noise::new(9).perlin2(3.7, -2.2)).abs() < f32::EPSILON);
    }

    #[test]
    fn tiled_variants_repeat_with_their_period() {
        let noise = Noise::new(77);
        let fractal = Fractal::octaves(4);
        for p in sweep(300) {
            let (x, y, z) = (p[0] * 0.3, p[1] * 0.3, p[2] * 0.3);
            let pairs = [
                (
                    noise.value2_tiled(x, y, [4, 6]),
                    noise.value2_tiled(x + 4.0, y - 6.0, [4, 6]),
                ),
                (
                    noise.perlin2_tiled(x, y, [5, 3]),
                    noise.perlin2_tiled(x - 5.0, y + 3.0, [5, 3]),
                ),
                (
                    noise.perlin3_tiled(x, y, z, [4, 4, 2]),
                    noise.perlin3_tiled(x + 4.0, y + 8.0, z - 2.0, [4, 4, 2]),
                ),
                (
                    noise.fbm2_tiled(Basis::Perlin, x, y, [4, 4], &fractal),
                    noise.fbm2_tiled(Basis::Perlin, x + 4.0, y + 4.0, [4, 4], &fractal),
                ),
                (
                    noise
                        .cellular2_tiled(x, y, [3, 5], 1.0, Distance::Euclidean)
                        .f1,
                    noise
                        .cellular2_tiled(x + 3.0, y + 5.0, [3, 5], 1.0, Distance::Euclidean)
                        .f1,
                ),
                (
                    noise.simplex2_tiled(x, y, 6.0, 9.0),
                    noise.simplex2_tiled(x + 6.0, y - 9.0, 6.0, 9.0),
                ),
            ];
            for (index, (a, b)) in pairs.into_iter().enumerate() {
                assert!((a - b).abs() < 2e-3, "pair {index} at {p:?}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn cellular_distances_are_ordered_and_ids_are_constant_per_cell() {
        let noise = Noise::new(5);
        for p in sweep(500) {
            let cell = noise.cellular2(p[0], p[1], 1.0, Distance::Euclidean);
            assert!(cell.f1 >= 0.0 && cell.f1 <= cell.f2, "{cell:?}");
            assert!(cell.f1 < 1.5);
            let nearby = noise.cellular2(p[0] + 1e-4, p[1], 1.0, Distance::Euclidean);
            if cell.f2 - cell.f1 > 1e-2 {
                assert_eq!(cell.id, nearby.id, "id changed inside a cell");
            }
            let solid = noise.cellular3(p[0], p[1], p[2], 0.8, Distance::Manhattan);
            assert!(solid.f1 <= solid.f2 && solid.f1.is_finite());
        }
        // No jitter: feature points sit at cell centres.
        let centre = noise.cellular2(2.5, -3.5, 0.0, Distance::Chebyshev);
        assert!(centre.f1.abs() < 1e-6 && (centre.f2 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn fractal_sums_keep_their_ranges() {
        let noise = Noise::new(31);
        let fractal = Fractal::default();
        for p in sweep(600) {
            let fbm = noise.fbm3(Basis::Simplex, p[0], p[1], p[2], &fractal);
            assert!((-1.0..=1.0).contains(&fbm));
            let ridged = noise.ridged2(Basis::Perlin, p[0], p[1], &fractal);
            assert!((0.0..=1.0).contains(&ridged));
            let turbulence = noise.turbulence3(Basis::Value, p[0], p[1], p[2], &fractal);
            assert!((0.0..=1.0).contains(&turbulence));
            let warped = noise.warp2(Basis::Perlin, p[0], p[1], 0.5, &fractal);
            assert!((warped.x - p[0]).abs() <= 0.5 && (warped.y - p[1]).abs() <= 0.5);
        }
    }

    #[test]
    fn analytic_gradients_match_the_fields_they_differentiate() {
        let noise = Noise::new(8);
        let h = 2.0e-3;
        for p in sweep(300) {
            let (x, y, z) = (p[0] * 0.37, p[1] * 0.37, p[2] * 0.37);
            let (value, gradient) = noise.perlin3_gradient(x, y, z);
            assert!((value - noise.perlin3(x, y, z)).abs() < 1e-5);
            let numeric = Vec3::new(
                noise.perlin3(x + h, y, z) - noise.perlin3(x - h, y, z),
                noise.perlin3(x, y + h, z) - noise.perlin3(x, y - h, z),
                noise.perlin3(x, y, z + h) - noise.perlin3(x, y, z - h),
            ) * (0.5 / h);
            assert!(
                (gradient - numeric).length() < 2e-2,
                "{gradient:?} {numeric:?}"
            );
            let (value, gradient) = noise.perlin2_gradient(x, y);
            assert!((value - noise.perlin2(x, y)).abs() < 1e-5);
            let numeric = Vec2::new(
                noise.perlin2(x + h, y) - noise.perlin2(x - h, y),
                noise.perlin2(x, y + h) - noise.perlin2(x, y - h),
            ) * (0.5 / h);
            assert!(
                (gradient - numeric).length() < 2e-2,
                "{gradient:?} {numeric:?}"
            );
        }
        let flow = noise.curl2(1.3, -0.7, &Fractal::octaves(3));
        assert!(flow.length() > 1e-3 && flow.length() < 20.0);
    }

    /// m1: no creases. The largest change over a tiny step is set by
    /// the slope, not by jumps at simplex faces.
    #[test]
    fn simplex_noise_is_continuous_across_simplex_faces() {
        type Line = fn(Noise, f32) -> f32;
        let noise = Noise::new(11);
        let step = 1.0e-5f32;
        let lines: [(&str, Line); 4] = [
            ("simplex2", |n, t| n.simplex2(t, t * 0.37 + 1.0)),
            ("simplex3", |n, t| {
                n.simplex3(t, t * 0.37 + 1.0, t * 0.71 - 2.0)
            }),
            ("simplex4", |n, t| {
                n.simplex4(t, t * 0.37 + 1.0, t * 0.71 - 2.0, 5.0 - t * 0.53)
            }),
            ("simplex2_tiled", |n, t| {
                n.simplex2_tiled(t, t * 0.37 + 1.0, 16.0, 12.0)
            }),
        ];
        for (name, sample) in lines {
            let mut worst = 0.0f32;
            for i in 0..400_000u32 {
                let t = i as f32 * step + 3.0;
                worst = worst.max((sample(noise, t + step) - sample(noise, t)).abs());
            }
            assert!(worst < 4.0e-4, "{name} jumps by {worst}");
        }
    }

    /// m7: at full jitter the two nearest points are still the two
    /// nearest, checked against a search far wider than needed.
    #[test]
    fn cellular_noise_finds_the_true_nearest_points_at_full_jitter() {
        let seed = 77;
        let noise = Noise::new(seed);
        let brute = |x: f32, y: f32| {
            let (xi, yi) = (x.floor() as i32, y.floor() as i32);
            let (mut f1, mut f2) = (f32::INFINITY, f32::INFINITY);
            for dy in -4..=4 {
                for dx in -4..=4 {
                    let hash = hash2(seed, xi + dx, yi + dy);
                    let jx = (hash & 0xFFFF) as f32 * (1.0 / 65_536.0) - 0.5;
                    let jy = (hash >> 16) as f32 * (1.0 / 65_536.0) - 0.5;
                    let px = (xi + dx) as f32 + 0.5 + jx - x;
                    let py = (yi + dy) as f32 + 0.5 + jy - y;
                    let distance = (px * px + py * py).sqrt();
                    if distance < f1 {
                        f2 = f1;
                        f1 = distance;
                    } else if distance < f2 {
                        f2 = distance;
                    }
                }
            }
            (f1, f2)
        };
        for i in 0..200_000u32 {
            let t = i as f32;
            let (x, y) = ((t * 0.618_034) % 97.0 - 48.0, (t * 0.754_877) % 89.0 - 44.0);
            let cell = noise.cellular2(x, y, 1.0, Distance::Euclidean);
            let (f1, f2) = brute(x, y);
            assert!(
                (cell.f1 - f1).abs() < 1e-4 && (cell.f2 - f2).abs() < 1e-4,
                "at ({x}, {y}): {cell:?} against {f1} {f2}"
            );
        }
        let solid = noise.cellular3(0.999, 0.001, 0.5, 1.0, Distance::Manhattan);
        assert!(solid.f1 <= solid.f2);
    }

    /// m8: range under a negative gain, peak normalisation in three
    /// and four dimensions, and seeds that share no lattice columns.
    #[test]
    fn fractal_sums_and_gradient_noise_are_normalised_and_seeds_are_unrelated() {
        let noise = Noise::new(3);
        let alternating = Fractal {
            octaves: 3,
            lacunarity: 2.0,
            gain: -1.0,
        };
        let (mut peak3, mut peak4) = (0.0f32, 0.0f32);
        for p in sweep(40_000) {
            let fbm = noise.fbm2(Basis::Perlin, p[0], p[1], &alternating);
            assert!((-1.0..=1.0).contains(&fbm), "{fbm}");
            let turbulence = noise.turbulence2(Basis::Simplex, p[0], p[1], &alternating);
            assert!((0.0..=1.0).contains(&turbulence));
            peak3 = peak3.max(noise.perlin3(p[0], p[1], p[2]).abs());
            peak4 = peak4.max(noise.perlin4(p[0], p[1], p[2], p[3]).abs());
        }
        assert!(peak3 > 0.8 && peak4 > 0.6, "{peak3} {peak4}");
        // Two seeds that differ by a coordinate's multiplier used to be
        // one field with two columns exchanged.
        let twin = 3 ^ PRIME_X;
        let shared = (0..64)
            .filter(|y| hash2(3, 0, *y) == hash2(twin, 1, *y))
            .count();
        assert_eq!(shared, 0);
        assert_eq!(Noise::new(9).seed(), 9);
        assert_eq!(Noise::default(), Noise::new(0));
    }

    #[test]
    fn hostile_numbers_never_panic_and_every_result_is_finite() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            0.0,
            -1.0,
            1.0e30,
            1.7e7,
        ];
        let noise = Noise::new(1234);
        for x in bad {
            for y in bad {
                let fractal = Fractal {
                    octaves: u32::MAX,
                    lacunarity: x,
                    gain: y,
                };
                let scalars = [
                    noise.value1(x),
                    noise.value2(x, y),
                    noise.value3(x, y, x),
                    noise.value4(x, y, x, y),
                    noise.perlin1(x),
                    noise.perlin2(x, y),
                    noise.perlin3(x, y, x),
                    noise.perlin4(x, y, x, y),
                    noise.simplex2(x, y),
                    noise.simplex3(x, y, x),
                    noise.simplex4(x, y, x, y),
                    noise.simplex2_tiled(x, y, y, x),
                    noise.value2_tiled(x, y, [0, u32::MAX]),
                    noise.value3_tiled(x, y, x, [3, 0, 9]),
                    noise.perlin2_tiled(x, y, [0, 7]),
                    noise.perlin3_tiled(x, y, x, [3, 0, 9]),
                    noise.perlin4_tiled([x, y, x, y], [1, 2, 0, u32::MAX]),
                    noise.fbm2(Basis::Value, x, y, &fractal),
                    noise.fbm3(Basis::Simplex, x, y, x, &fractal),
                    noise.fbm4(Basis::Perlin, [x, y, x, y], &fractal),
                    noise.ridged2(Basis::Perlin, x, y, &fractal),
                    noise.ridged3(Basis::Simplex, x, y, x, &fractal),
                    noise.turbulence2(Basis::Value, x, y, &fractal),
                    noise.turbulence3(Basis::Perlin, x, y, x, &fractal),
                    noise.fbm2_tiled(Basis::Simplex, x, y, [0, 7], &fractal),
                    noise.fbm3_tiled(Basis::Value, [x, y, x], [5, 0, 1], &fractal),
                    noise.perlin2_gradient(x, y).0,
                    noise.perlin3_gradient(x, y, x).0,
                ];
                for (index, value) in scalars.into_iter().enumerate() {
                    assert!(
                        (-1.0..=1.0).contains(&value),
                        "function {index} at ({x}, {y}): {value}"
                    );
                }
                for metric in [
                    Distance::Euclidean,
                    Distance::Manhattan,
                    Distance::Chebyshev,
                ] {
                    let cells = [
                        noise.cellular2(x, y, y, metric),
                        noise.cellular3(x, y, x, x, metric),
                        noise.cellular2_tiled(x, y, [0, u32::MAX], x, metric),
                        noise.cellular3_tiled([x, y, x], [1, 0, 4], y, metric),
                    ];
                    for cell in cells {
                        assert!(cell.f1.is_finite() && cell.f2.is_finite() && cell.f1 <= cell.f2);
                    }
                }
                let vectors = [
                    noise.warp3(Basis::Value, Vec3::new(x, y, x), y, &fractal),
                    noise.curl3(Vec3::new(x, y, x), &Fractal::octaves(2)),
                    noise.perlin3_gradient(x, y, x).1,
                ];
                assert!(
                    vectors.iter().all(|v| v.is_finite()),
                    "({x}, {y}): {vectors:?}"
                );
                assert!(noise.warp2(Basis::Perlin, x, y, x, &fractal).is_finite());
                assert!(noise.curl2(x, y, &Fractal::octaves(3)).is_finite());
                assert!(noise.perlin2_gradient(x, y).1.is_finite());
            }
        }
    }

    #[test]
    fn curl_noise_has_no_divergence() {
        let noise = Noise::new(3);
        let fractal = Fractal::octaves(2);
        // The same step the curl uses, so the two difference operators
        // commute and only rounding is left.
        let h = 0.01;
        let (mut worst, mut strength) = (0.0f32, 0.0f32);
        for p in sweep(40) {
            let at = Vec3::new(p[0] * 0.2, p[1] * 0.2, p[2] * 0.2);
            let curl = |offset: Vec3| noise.curl3(at + offset, &fractal);
            let divergence = (curl(Vec3::new(h, 0.0, 0.0)).x - curl(Vec3::new(-h, 0.0, 0.0)).x
                + curl(Vec3::new(0.0, h, 0.0)).y
                - curl(Vec3::new(0.0, -h, 0.0)).y
                + curl(Vec3::new(0.0, 0.0, h)).z
                - curl(Vec3::new(0.0, 0.0, -h)).z)
                / (2.0 * h);
            worst = worst.max(divergence.abs());
            strength = strength.max(noise.curl3(at, &fractal).length());
        }
        assert!(strength > 0.3, "the field should flow: {strength}");
        assert!(worst < 0.05 * strength.max(1.0), "divergence {worst}");
    }

    #[test]
    fn lattice_hashes_depend_on_every_coordinate_and_the_seed() {
        let base = hash4(7, 1, 2, 3, 4);
        assert_eq!(base, hash4(7, 1, 2, 3, 4), "same input, same hash");
        for other in [
            hash4(8, 1, 2, 3, 4),
            hash4(7, 9, 2, 3, 4),
            hash4(7, 1, 9, 3, 4),
            hash4(7, 1, 2, 9, 4),
            hash4(7, 1, 2, 3, 9),
        ] {
            assert_ne!(base, other);
        }
        assert_ne!(hash1(7, 1), hash1(7, 2));
        assert_ne!(hash1(7, 1), hash1(8, 1));
        assert_ne!(hash2(7, 1, 2), hash2(7, 2, 1));
        assert_ne!(hash3(7, 1, 2, 3), hash3(7, 3, 2, 1));
        assert_ne!(hash3(7, 1, 2, 3), hash3(8, 1, 2, 3));
        for h in [
            hash1(1, 5),
            hash2(1, 5, 6),
            hash3(1, 5, 6, 7),
            hash4(1, 5, 6, 7, 8),
        ] {
            assert!((0.0..1.0).contains(&hash_to_unit(h)));
        }
    }

    #[test]
    fn four_dimensional_sampling_dispatches_every_basis() {
        let noise = Noise::new(5);
        let fractal = Fractal::octaves(3);
        for basis in [Basis::Value, Basis::Perlin, Basis::Simplex] {
            let mut varied = false;
            let mut last = None;
            for [x, y, z, w] in sweep(40) {
                let v = noise.sample4(basis, x, y, z, w);
                assert!((-1.0..=1.0).contains(&v), "{basis:?} {v}");
                let f = noise.fbm4(basis, [x, y, z, w], &fractal);
                assert!((-1.0..=1.0).contains(&f));
                varied |= last.is_some_and(|l: f32| (l - v).abs() > 1e-6);
                last = Some(v);
            }
            assert!(varied, "{basis:?}");
        }
        let (x, y, z, w) = (0.3, 1.7, 2.2, 0.9);
        assert_eq!(
            noise.sample4(Basis::Value, x, y, z, w),
            noise.value4(x, y, z, w)
        );
        assert_eq!(
            noise.sample4(Basis::Perlin, x, y, z, w),
            noise.perlin4(x, y, z, w)
        );
        assert_eq!(
            noise.sample4(Basis::Simplex, x, y, z, w),
            noise.simplex4(x, y, z, w)
        );
    }

    #[test]
    fn tiled_value_fractals_repeat_in_three_dimensions() {
        let noise = Noise::new(11);
        let fractal = Fractal::octaves(3);
        let period = [4, 3, 5];
        for [x, y, z, _] in sweep(20) {
            let a = noise.fbm3_tiled(Basis::Value, [x, y, z], period, &fractal);
            let b = noise.fbm3_tiled(Basis::Value, [x + 4.0, y + 3.0, z + 5.0], period, &fractal);
            assert!((a - b).abs() < 1e-3, "{a} {b}");
        }
    }

    #[test]
    fn tiled_gradient_fractals_repeat_in_three_dimensions() {
        let noise = Noise::new(12);
        let fractal = Fractal::octaves(2);
        let period = [3, 3, 3];
        for [x, y, z, _] in sweep(20) {
            let a = noise.fbm3_tiled(Basis::Perlin, [x, y, z], period, &fractal);
            let b = noise.fbm3_tiled(Basis::Simplex, [x + 3.0, y, z + 3.0], period, &fractal);
            let c = noise.fbm3_tiled(Basis::Simplex, [x, y, z], period, &fractal);
            assert!((b - c).abs() < 1e-3, "{b} {c}");
            assert!((-1.0..=1.0).contains(&a));
        }
    }
}
