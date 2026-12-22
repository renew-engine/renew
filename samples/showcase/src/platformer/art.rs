//! The platformer's pixel art, drawn in code: a tile sheet with two
//! 47-tile auto-tiling sets (grassy earth and ruined stone), plank
//! platforms, a back wall and ground decoration; a sprite sheet with
//! the runner, the two creatures, the props and the light sources; and
//! the night backdrop's layers. Every lit picture carries a height map
//! that becomes its tangent-space normal map.

#![allow(
    clippy::unreadable_literal,
    reason = "colours are written 0xRRGGBB, the way a paint program shows them"
)]
#![allow(
    clippy::many_single_char_names,
    reason = "texel arithmetic: x, y, colour and height"
)]

use renew_tilemap::terrain::BLOB47_MASKS;

use crate::common::hash01;

/// One tile's side in texels.
pub(crate) const TILE: u32 = 16;

/// An RGBA picture with a height per texel, for its normal map.
pub(crate) struct Pixmap {
    pub(crate) width: u32,
    pub(crate) height: u32,
    rgba: Vec<[u8; 4]>,
    bump: Vec<f32>,
}

impl Pixmap {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let count = (width * height) as usize;
        Self {
            width,
            height,
            rgba: vec![[0, 0, 0, 0]; count],
            bump: vec![0.0; count],
        }
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        (x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height)
            .then(|| (y as u32 * self.width + x as u32) as usize)
    }

    /// Sets texel (`x`, `y`) to `color` at height `bump`; outside the
    /// picture nothing happens.
    pub(crate) fn put(&mut self, x: i32, y: i32, color: [u8; 4], bump: f32) {
        if let Some(i) = self.index(x, y) {
            self.rgba[i] = color;
            self.bump[i] = bump;
        }
    }

    pub(crate) fn get(&self, x: i32, y: i32) -> [u8; 4] {
        self.index(x, y).map_or([0, 0, 0, 0], |i| self.rgba[i])
    }

    fn bump_at(&self, x: i32, y: i32) -> f32 {
        self.index(x, y).map_or(0.0, |i| self.bump[i])
    }

    fn opaque(&self, x: i32, y: i32) -> bool {
        self.get(x, y)[3] > 0
    }

    pub(crate) fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4], bump: f32) {
        for j in y..y + h {
            for i in x..x + w {
                self.put(i, j, color, bump);
            }
        }
    }

    /// A filled ellipse centred on (`cx`, `cy`) with radii `rx`, `ry`,
    /// domed: the height rises toward the middle.
    pub(crate) fn ellipse(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        color: [u8; 4],
        bump: f32,
    ) {
        let (x0, x1) = ((cx - rx).floor() as i32, (cx + rx).ceil() as i32);
        let (y0, y1) = ((cy - ry).floor() as i32, (cy + ry).ceil() as i32);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = (x as f32 + 0.5 - cx) / rx;
                let dy = (y as f32 + 0.5 - cy) / ry;
                let d = dx * dx + dy * dy;
                if d <= 1.0 {
                    self.put(x, y, color, bump * (1.0 - d).sqrt());
                }
            }
        }
    }

    /// A line of single texels from (`x0`, `y0`) to (`x1`, `y1`).
    pub(crate) fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4], bump: f32) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let (mut x, mut y, mut err) = (x0, y0, dx + dy);
        loop {
            self.put(x, y, color, bump);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// A one-texel dark rim round the silhouette, coloured from the
    /// texel it borders, so sprites read against any background.
    pub(crate) fn outline(&mut self, darkness: f32) {
        let mut rim = Vec::new();
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                if self.opaque(x, y) {
                    continue;
                }
                let next = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .find(|(dx, dy)| self.opaque(x + dx, y + dy));
                if let Some((dx, dy)) = next {
                    let c = self.get(x + dx, y + dy);
                    rim.push((x, y, shade(c, darkness)));
                }
            }
        }
        for (x, y, c) in rim {
            self.put(x, y, c, 0.0);
        }
    }

    /// Raises every opaque texel by how far it is from the silhouette's
    /// edge, up to `reach` texels: rounded, pillowy shapes under light.
    pub(crate) fn bevel(&mut self, reach: i32, amount: f32) {
        let mut add = vec![0.0f32; self.bump.len()];
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                if !self.opaque(x, y) {
                    continue;
                }
                let mut nearest = reach;
                for d in 1..=reach {
                    let open = (-d..=d).any(|k| {
                        !self.opaque(x + k, y - d)
                            || !self.opaque(x + k, y + d)
                            || !self.opaque(x - d, y + k)
                            || !self.opaque(x + d, y + k)
                    });
                    if open {
                        nearest = d - 1;
                        break;
                    }
                }
                let t = nearest as f32 / reach as f32;
                if let Some(i) = self.index(x, y) {
                    add[i] = amount * (1.0 - (1.0 - t) * (1.0 - t));
                }
            }
        }
        for (b, a) in self.bump.iter_mut().zip(add) {
            *b += a;
        }
    }

    /// Copies `src` into this picture with its top-left at (`x`, `y`).
    pub(crate) fn blit(&mut self, src: &Pixmap, x: i32, y: i32) {
        for j in 0..src.height as i32 {
            for i in 0..src.width as i32 {
                let c = src.get(i, j);
                if c[3] > 0 {
                    self.put(x + i, y + j, c, src.bump_at(i, j));
                }
            }
        }
    }

    /// The colour texels, sRGB, straight alpha, row by row.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.rgba.iter().flatten().copied().collect()
    }

    /// The tangent-space normal map of the height field (+Y up, linear
    /// bytes): steeper with `strength`. Texels whose neighbours are
    /// transparent take the height of the texel itself, so edges tilt
    /// only where the height says so.
    pub(crate) fn normals(&self, strength: f32) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len() * 4);
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                let here = self.bump_at(x, y);
                let sample = |sx: i32, sy: i32| {
                    if self.opaque(sx, sy) {
                        self.bump_at(sx, sy)
                    } else {
                        here
                    }
                };
                let dx = (sample(x + 1, y) - sample(x - 1, y)) * 0.5 * strength;
                let dy = (sample(x, y + 1) - sample(x, y - 1)) * 0.5 * strength;
                let n = [-dx, dy, 1.0];
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                let enc = |v: f32| ((v / len * 0.5 + 0.5) * 255.0).round() as u8;
                out.extend_from_slice(&[enc(n[0]), enc(n[1]), enc(n[2]), 255]);
            }
        }
        out
    }
}

/// `c` darkened (factor below 1) or lightened (above 1), alpha kept.
pub(crate) fn shade(c: [u8; 4], factor: f32) -> [u8; 4] {
    let s = |v: u8| (f32::from(v) * factor).round().clamp(0.0, 255.0) as u8;
    [s(c[0]), s(c[1]), s(c[2]), c[3]]
}

/// An opaque colour from a 0xRRGGBB literal.
pub(crate) const fn hex(rgb: u32) -> [u8; 4] {
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255]
}

/// A stable hash of a texel and a salt to `[0, 1)`.
fn noise(x: i32, y: i32, salt: u32) -> f32 {
    hash01(
        (x as u32)
            .wrapping_mul(73_856_093)
            .wrapping_add((y as u32).wrapping_mul(19_349_663))
            .wrapping_add(salt.wrapping_mul(83_492_791)),
    )
}

/// Smooth value noise over a lattice of `cell` texels, repeating every
/// `period` lattice cells so a tile's noise meets its neighbour's.
fn smooth_noise(x: f32, y: f32, cell: f32, period: i32, salt: u32) -> f32 {
    let (fx, fy) = (x / cell, y / cell);
    let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
    let (tx, ty) = (fx - fx.floor(), fy - fy.floor());
    let (sx, sy) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let wrap = |v: i32| v.rem_euclid(period);
    let a = noise(wrap(ix), wrap(iy), salt);
    let b = noise(wrap(ix + 1), wrap(iy), salt);
    let c = noise(wrap(ix), wrap(iy + 1), salt);
    let d = noise(wrap(ix + 1), wrap(iy + 1), salt);
    let top = a + (b - a) * sx;
    let bottom = c + (d - c) * sx;
    top + (bottom - top) * sy
}

// ---- the tile sheet ----------------------------------------------------

/// Where each kind of tile sits in the sheet (tile indices, sixteen to
/// a row).
pub(crate) struct TileIds {
    /// The 47 blob tiles of grassy earth, in `BLOB47_MASKS` order.
    pub(crate) earth: [u32; 47],
    /// Three more earth middles (roots, stones) chosen now and then.
    pub(crate) earth_extra: [u32; 3],
    /// Earth middles one and two or more tiles under the surface.
    pub(crate) earth_deep: [u32; 2],
    /// The 47 blob tiles of ruined stone.
    pub(crate) stone: [u32; 47],
    /// Stone middles one and two or more tiles under the surface.
    pub(crate) stone_deep: [u32; 2],
    /// Plank platform: left end, middle, right end.
    pub(crate) planks: [u32; 3],
    /// The ruins' back wall, plain and with a crack.
    pub(crate) wall: [u32; 2],
    /// Ground decoration: grass tufts, flowers, mushrooms, a skull.
    pub(crate) decor: [u32; 8],
    /// A plain solid tile for the collision layer.
    pub(crate) solid: u32,
    /// How many tiles the sheet holds.
    pub(crate) count: u32,
}

/// The tile sheet: colour, normal map, and where everything is.
pub(crate) struct TileSheet {
    pub(crate) pixels: Pixmap,
    pub(crate) ids: TileIds,
}

const N: u8 = 1;
const NE: u8 = 2;
const E: u8 = 4;
const SE: u8 = 8;
const S: u8 = 16;
const SW: u8 = 32;
const W: u8 = 64;
const NW: u8 = 128;

/// How far texel (`x`, `y`) of a tile with neighbour mask `mask` is from
/// the terrain's open edge: the sides without a neighbour, and the
/// corners notched where both sides join but the diagonal does not.
fn edge_distance(mask: u8, x: i32, y: i32) -> i32 {
    let last = TILE as i32 - 1;
    let mut d = i32::MAX;
    if mask & N == 0 {
        d = d.min(y);
    }
    if mask & S == 0 {
        d = d.min(last - y);
    }
    if mask & W == 0 {
        d = d.min(x);
    }
    if mask & E == 0 {
        d = d.min(last - x);
    }
    let notch = |corner: u8, a: u8, b: u8, cx: i32, cy: i32| {
        if mask & a != 0 && mask & b != 0 && mask & corner == 0 {
            (x - cx).abs().max((y - cy).abs())
        } else {
            i32::MAX
        }
    };
    d = d.min(notch(NE, N, E, last, 0));
    d = d.min(notch(SE, S, E, last, last));
    d = d.min(notch(SW, S, W, 0, last));
    d = d.min(notch(NW, N, W, 0, 0));
    d
}

/// One grassy-earth tile for neighbour mask `mask`; `variant` changes
/// the stones and roots of a full middle.
fn earth_tile(mask: u8, variant: u32) -> Pixmap {
    let mut p = Pixmap::new(TILE, TILE);
    let dirt = [hex(0x5b3c2a), hex(0x6e4a31), hex(0x7d5737), hex(0x4a3022)];
    let grass = [hex(0x2c5e34), hex(0x3d7f3e), hex(0x5aa548), hex(0x93d36a)];
    let rim = hex(0x231710);
    let last = TILE as i32 - 1;
    let open_top = mask & N == 0;
    for y in 0..TILE as i32 {
        for x in 0..TILE as i32 {
            let d = edge_distance(mask, x, y);
            // Dirt: broad patches, light and dark, that run on across
            // tile borders.
            let patch = smooth_noise(x as f32, y as f32, 4.0, 4, 3 + variant);
            let mut color = if patch > 0.68 {
                dirt[2]
            } else if patch < 0.32 {
                dirt[3]
            } else {
                dirt[1]
            };
            let mut bump = 0.6 + patch * 0.9;
            // A few buried stones.
            for k in 0..2 + variant as i32 {
                let sx = 2 + (noise(k, 1, 41 + variant) * 11.0) as i32;
                let sy = 5 + (noise(k, 2, 41 + variant) * 9.0) as i32;
                let (dx, dy) = (x - sx, y - sy);
                if (0..3).contains(&dx) && (0..2).contains(&dy) {
                    color = if dy == 0 {
                        hex(0x9a8670)
                    } else {
                        hex(0x6f6152)
                    };
                    bump += 1.2 - dy as f32 * 0.5;
                }
            }
            // The underside darkens toward an open bottom.
            if mask & S == 0 && last - y < 4 {
                color = shade(color, 0.55 + 0.12 * (last - y) as f32);
            }
            // Grass over an open top, ragged at its lower edge, and
            // draped a little way down open sides.
            let depth = 3 + (noise(x, 0, 5) * 3.0) as i32;
            let side_drape = (mask & W == 0 && x < 2) || (mask & E == 0 && x > last - 2);
            if open_top && (y < depth || (side_drape && y < depth + 3)) {
                color = if y == 0 {
                    grass[3]
                } else if y == 1 {
                    grass[2]
                } else if y + 1 >= depth {
                    grass[0]
                } else {
                    grass[1]
                };
                if y > 0 && noise(x, y, 9) > 0.8 {
                    color = grass[2];
                }
                bump = 2.2 - y as f32 * 0.25;
            }
            // Rounded edge: the height falls off near open sides.
            let edge = d.clamp(0, 4) as f32 / 4.0;
            bump *= 0.35 + 0.65 * edge;
            if d == 0 && !(open_top && y == 0) {
                color = rim;
            } else if d == 1 && !(open_top && y < depth) {
                color = shade(color, 0.78);
            }
            p.put(x, y, color, bump);
        }
    }
    p
}

/// `tile` darkened for depth below the surface: `gradient` fades from
/// full light at the top to the deep shade at the bottom through an
/// ordered dither, otherwise the whole tile takes the deep shade.
fn deepened(tile: &Pixmap, gradient: bool) -> Pixmap {
    const BAYER: [[f32; 4]; 4] = [
        [0.0, 8.0, 2.0, 10.0],
        [12.0, 4.0, 14.0, 6.0],
        [3.0, 11.0, 1.0, 9.0],
        [15.0, 7.0, 13.0, 5.0],
    ];
    let mut p = Pixmap::new(tile.width, tile.height);
    for y in 0..tile.height as i32 {
        for x in 0..tile.width as i32 {
            let level = if gradient {
                let t = BAYER[(y % 4) as usize][(x % 4) as usize] / 16.0;
                ((y as f32 / tile.height as f32) * 2.0 + t).floor() / 2.0
            } else {
                1.0
            };
            let c = shade(tile.get(x, y), 1.0 - 0.42 * level);
            p.put(x, y, c, tile.bump_at(x, y));
        }
    }
    p
}

/// One ruined-stone tile for neighbour mask `mask`: bricks in running
/// bond, moss over an open top, chipped open edges.
fn stone_tile(mask: u8) -> Pixmap {
    let mut p = Pixmap::new(TILE, TILE);
    let bricks = [hex(0x6d7189), hex(0x7f849b), hex(0x8d92a8), hex(0x5d6178)];
    let mortar = hex(0x34364a);
    let moss = [hex(0x3f6b3a), hex(0x5a8f45), hex(0x7db55a)];
    let rim = hex(0x1d1e2b);
    let last = TILE as i32 - 1;
    for y in 0..TILE as i32 {
        for x in 0..TILE as i32 {
            let d = edge_distance(mask, x, y);
            let row = y / 4;
            let shift = if row % 2 == 0 { 0 } else { 4 };
            let bx = (x + shift) / 8;
            let in_x = (x + shift) % 8;
            let in_y = y % 4;
            let joint = in_y == 3 || in_x == 7;
            let brick = (hash01((row * 7 + bx * 13) as u32 + 101) * 4.0) as usize % 4;
            let (mut color, mut bump) = if joint {
                (mortar, 0.0)
            } else {
                let to_joint = (3 - in_y).min(7 - in_x).min(in_x + 1).min(in_y + 1);
                let lit = if in_y == 0 { 1.12 } else { 1.0 };
                (
                    shade(bricks[brick], lit * (0.94 + noise(x, y, 23) * 0.1)),
                    1.0 + (to_joint.min(2) as f32) * 0.5,
                )
            };
            // Cracks.
            if !joint && noise(bx, row, 77) > 0.8 && (in_x + in_y) % 3 == 0 && in_x > 1 {
                color = shade(color, 0.7);
                bump -= 0.6;
            }
            if mask & N == 0 && y < 3 + (noise(x, 1, 17) * 2.5) as i32 {
                color = moss[(y as usize + (noise(x, y, 4) * 2.0) as usize).min(2)];
                if y == 0 {
                    color = moss[2];
                }
                bump = 2.0;
            }
            if mask & S == 0 && last - y < 3 {
                color = shade(color, 0.7);
            }
            let edge = d.clamp(0, 3) as f32 / 3.0;
            bump *= 0.4 + 0.6 * edge;
            if d == 0 && !(mask & N == 0 && y == 0) {
                color = rim;
            }
            p.put(x, y, color, bump);
        }
    }
    p
}

/// A plank platform tile: `part` 0 is the left end, 1 the middle, 2 the
/// right end. The planks sit in the top five texels; the ends hang on
/// short ropes.
fn plank_tile(part: u32) -> Pixmap {
    let mut p = Pixmap::new(TILE, TILE);
    let wood = [hex(0x8a5a33), hex(0xa8723f), hex(0xc58e52), hex(0x5e3b22)];
    for y in 0..5 {
        for x in 0..TILE as i32 {
            let seam = (x == 7 || x == 15) && y > 0;
            let mut c = match y {
                0 => wood[2],
                4 => wood[3],
                _ => wood[1],
            };
            if seam {
                c = wood[3];
            } else if noise(x, y, 61) > 0.85 && y > 0 && y < 4 {
                c = wood[0];
            }
            let bump = if y == 0 || y == 4 { 0.6 } else { 1.4 };
            p.put(x, y, c, bump);
        }
    }
    // Nails.
    for x in [3, 11] {
        p.put(x, 2, hex(0x2b2b33), 0.8);
    }
    if part == 0 {
        p.rect(0, 0, 1, 5, wood[3], 0.2);
        p.line(2, 5, 2, 9, hex(0xc9b48a), 0.6);
    }
    if part == 2 {
        p.rect(15, 0, 1, 5, wood[3], 0.2);
        p.line(13, 5, 13, 9, hex(0xc9b48a), 0.6);
    }
    p
}

/// The ruins' back wall: big dark blocks, optionally cracked.
fn wall_tile(cracked: bool) -> Pixmap {
    let mut p = Pixmap::new(TILE, TILE);
    for y in 0..TILE as i32 {
        for x in 0..TILE as i32 {
            let shift = if (y / 8) % 2 == 0 { 0 } else { 8 };
            let joint = y % 8 == 7 || (x + shift) % 16 == 15;
            let block = (y / 8) * 2 + (x + shift) / 16;
            let base = shade(hex(0x3a3c52), 0.9 + hash01(block as u32 + 9) * 0.2);
            let (mut c, mut bump) = if joint {
                (hex(0x23243a), 0.0)
            } else {
                (shade(base, 0.95 + noise(x, y, 31) * 0.1), 1.2)
            };
            if cracked && ((x - 4) - (y - 3) / 2).abs() == 0 && (2..13).contains(&y) {
                c = hex(0x1d1e30);
                bump = 0.2;
            }
            p.put(x, y, c, bump);
        }
    }
    p
}

/// Ground decoration standing on the bottom of its cell: `kind` 0..2
/// grass tufts, 3..4 flowers, 5..6 mushrooms, 7 a skull.
fn decor_tile(kind: u32) -> Pixmap {
    let mut p = Pixmap::new(TILE, TILE);
    let base = TILE as i32 - 1;
    match kind {
        0..=2 => {
            let blades = [hex(0x3d7f3e), hex(0x5aa548), hex(0x93d36a)];
            for i in 0..(5 + kind as i32 * 2) {
                let x = 2 + ((noise(i, kind as i32, 3) * 12.0) as i32);
                let h = 2 + (noise(i, kind as i32, 8) * (3.0 + kind as f32 * 1.5)) as i32;
                let lean = if noise(i, 1, kind) > 0.5 { 1 } else { -1 };
                p.line(
                    x,
                    base,
                    x + lean * (h / 3),
                    base - h,
                    blades[(i % 3) as usize],
                    1.0,
                );
            }
        }
        3 | 4 => {
            let petal = if kind == 3 {
                hex(0xe8d36b)
            } else {
                hex(0xd66a9a)
            };
            for (i, x) in [4, 9, 12].iter().enumerate() {
                let h = 3 + i as i32 * 2;
                p.line(*x, base, *x, base - h, hex(0x3d7f3e), 0.8);
                p.put(*x, base - h - 1, petal, 1.5);
                p.put(*x - 1, base - h, petal, 1.2);
                p.put(*x + 1, base - h, petal, 1.2);
                p.put(*x, base - h, hex(0xf6efc0), 1.8);
            }
        }
        5 | 6 => {
            // Glowing caps: drawn pale, lit by their own light.
            let cap = if kind == 5 {
                hex(0x6fe0ff)
            } else {
                hex(0xb08cff)
            };
            for (x, h, r) in [(5, 4, 2.6f32), (10, 6, 3.2), (13, 2, 1.8)] {
                p.line(x, base, x, base - h, hex(0xd8d0c0), 0.8);
                p.ellipse(
                    x as f32 + 0.5,
                    (base - h) as f32 + 0.2,
                    r,
                    r * 0.6,
                    cap,
                    1.6,
                );
            }
        }
        _ => {
            let bone = hex(0xd9d2bd);
            p.ellipse(8.0, 12.0, 3.6, 3.0, bone, 1.5);
            p.rect(6, 14, 5, 2, bone, 1.0);
            p.put(6, 12, hex(0x2a2a30), 0.0);
            p.put(9, 12, hex(0x2a2a30), 0.0);
            p.put(7, 14, hex(0x5a5650), 0.4);
            p.put(9, 14, hex(0x5a5650), 0.4);
        }
    }
    p
}

impl TileSheet {
    /// Draws every tile into one sheet, sixteen tiles to a row.
    pub(crate) fn new() -> Self {
        let columns = 16u32;
        let total: u32 = 47 + 3 + 2 + 47 + 2 + 3 + 2 + 8 + 1;
        let rows = total.div_ceil(columns);
        let mut pixels = Pixmap::new(columns * TILE, rows * TILE);
        let mut next = 0u32;
        let mut place = |pixels: &mut Pixmap, tile: &Pixmap| {
            let id = next;
            next += 1;
            let x = (id % columns * TILE) as i32;
            let y = (id / columns * TILE) as i32;
            pixels.blit(tile, x, y);
            id
        };
        let earth = BLOB47_MASKS.map(|mask| place(&mut pixels, &earth_tile(mask, 0)));
        let earth_extra = [1, 2, 3].map(|v| place(&mut pixels, &earth_tile(0xFF, v)));
        let earth_deep =
            [true, false].map(|g| place(&mut pixels, &deepened(&earth_tile(0xFF, 0), g)));
        let stone = BLOB47_MASKS.map(|mask| place(&mut pixels, &stone_tile(mask)));
        let stone_deep = [true, false].map(|g| place(&mut pixels, &deepened(&stone_tile(0xFF), g)));
        let planks = [0, 1, 2].map(|part| place(&mut pixels, &plank_tile(part)));
        let wall = [false, true].map(|cracked| place(&mut pixels, &wall_tile(cracked)));
        let decor = [0, 1, 2, 3, 4, 5, 6, 7].map(|kind| place(&mut pixels, &decor_tile(kind)));
        let mut solid = Pixmap::new(TILE, TILE);
        solid.rect(0, 0, TILE as i32, TILE as i32, hex(0xff00ff), 0.0);
        let solid = place(&mut pixels, &solid);
        Self {
            pixels,
            ids: TileIds {
                earth,
                earth_extra,
                earth_deep,
                stone,
                stone_deep,
                planks,
                wall,
                decor,
                solid,
                count: next,
            },
        }
    }
}

// ---- the sprite sheet --------------------------------------------------

/// A rectangle of the sprite sheet, in texels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

/// Where every sprite sits in the sheet.
pub(crate) struct SpriteIds {
    /// Runner: idle 2, run 6, jump, fall, push 2.
    pub(crate) runner_idle: [Cell; 2],
    pub(crate) runner_run: [Cell; 6],
    pub(crate) runner_jump: Cell,
    pub(crate) runner_fall: Cell,
    pub(crate) runner_push: [Cell; 2],
    /// Slime: four bounce frames and an alerted one.
    pub(crate) slime: [Cell; 4],
    pub(crate) slime_alert: Cell,
    /// Beetle: four walking frames.
    pub(crate) beetle: [Cell; 4],
    pub(crate) crate_box: Cell,
    pub(crate) plank: Cell,
    pub(crate) post: Cell,
    pub(crate) torch: Cell,
    pub(crate) lantern: Cell,
    pub(crate) bubble: Cell,
    pub(crate) rope: Cell,
}

/// Unlit sprites: light sources and glows, drawn at full brightness.
pub(crate) struct GlowIds {
    pub(crate) flame: [Cell; 4],
    pub(crate) glow: Cell,
    pub(crate) crystal_cyan: Cell,
    pub(crate) crystal_violet: Cell,
    pub(crate) moon: Cell,
    pub(crate) spark: Cell,
    pub(crate) dust: [Cell; 3],
}

/// The lit sprite sheet and the unlit glow sheet.
pub(crate) struct SpriteSheets {
    pub(crate) lit: Pixmap,
    pub(crate) lit_ids: SpriteIds,
    pub(crate) glow: Pixmap,
    pub(crate) glow_ids: GlowIds,
}

/// Packs pictures left to right in rows of a fixed height.
struct Packer {
    sheet: Pixmap,
    x: u32,
    y: u32,
    row: u32,
}

impl Packer {
    fn new(width: u32, height: u32) -> Self {
        Self {
            sheet: Pixmap::new(width, height),
            x: 1,
            y: 1,
            row: 0,
        }
    }

    /// Places `p` with a one-texel transparent gutter round it.
    fn add(&mut self, p: &Pixmap) -> Cell {
        if self.x + p.width + 1 > self.sheet.width {
            self.x = 1;
            self.y += self.row + 1;
            self.row = 0;
        }
        let cell = Cell {
            x: self.x,
            y: self.y,
            w: p.width,
            h: p.height,
        };
        self.sheet.blit(p, self.x as i32, self.y as i32);
        self.x += p.width + 1;
        self.row = self.row.max(p.height);
        cell
    }
}

/// One pose of the run cycle: each foot's (forward, lift), each hand's
/// swing, and how far the body is lifted.
type Pose = ([(i32, i32); 2], [i32; 2], i32);

/// The runner's palette.
struct Look {
    cloak: [[u8; 4]; 3],
    skin: [u8; 4],
    scarf: [[u8; 4]; 2],
    trousers: [u8; 4],
    boots: [u8; 4],
    tunic: [u8; 4],
}

const RUNNER: Look = Look {
    cloak: [hex(0x1f4d6b), hex(0x2d6f94), hex(0x4fa3cc)],
    skin: hex(0xf2c28e),
    scarf: [hex(0xd9483b), hex(0x9e2d26)],
    trousers: hex(0x3d4060),
    boots: hex(0x4a2f22),
    tunic: hex(0x7a5a3a),
};

/// One frame of the runner, 16 x 24, feet on the bottom row. `legs`
/// gives each foot's (forward, lift) and `arms` each hand's forward
/// swing; `bob` lifts the body, `lean` tips the head forward, `scarf`
/// waves the scarf's tail.
fn runner(legs: [(i32, i32); 2], arms: [i32; 2], bob: i32, lean: i32, scarf: i32) -> Pixmap {
    let mut p = Pixmap::new(16, 24);
    let l = &RUNNER;
    let hip_y = 16 - bob;
    let hip_x = 7;
    // Back leg and arm first, darker.
    let draw_leg = |p: &mut Pixmap, (fwd, lift): (i32, i32), back: bool| {
        let shade_by = if back { 0.72 } else { 1.0 };
        let foot_x = hip_x + fwd;
        let foot_y = 22 - lift;
        let knee_x = hip_x + fwd / 2 + if lift > 1 { 2 } else { 0 };
        let knee_y = i32::midpoint(hip_y, foot_y) - lift / 2;
        for t in 0..2 {
            p.line(
                hip_x + t,
                hip_y,
                knee_x + t,
                knee_y,
                shade(l.trousers, shade_by),
                1.2,
            );
            p.line(
                knee_x + t,
                knee_y,
                foot_x + t,
                foot_y,
                shade(l.trousers, shade_by),
                1.2,
            );
        }
        p.rect(foot_x - 1, foot_y, 4, 2, shade(l.boots, shade_by), 1.0);
        p.put(foot_x + 2, foot_y, shade(l.boots, shade_by * 1.25), 1.2);
    };
    let draw_arm = |p: &mut Pixmap, swing: i32, back: bool| {
        let shade_by = if back { 0.7 } else { 1.0 };
        let sx = 8 + lean;
        let sy = hip_y - 6;
        let hx = sx + swing;
        let hy = sy + 5 - swing.abs() / 2;
        p.line(sx, sy, hx, hy, shade(l.cloak[1], shade_by), 1.4);
        p.put(hx, hy + 1, shade(l.skin, shade_by), 1.2);
    };
    draw_leg(&mut p, legs[1], true);
    draw_arm(&mut p, arms[1], true);
    // Cloak and body.
    for y in (hip_y - 8)..=(hip_y + 1) {
        let half = 2 + (y - (hip_y - 8)) / 4;
        for x in (8 + lean / 2 - half)..(8 + lean / 2 + half) {
            let edge = x == 8 + lean / 2 - half;
            let c = if edge {
                l.cloak[0]
            } else if x > 8 + lean / 2 {
                l.cloak[2]
            } else {
                l.cloak[1]
            };
            p.put(x, y, c, 1.6);
        }
    }
    p.rect(6 + lean / 2, hip_y - 1, 5, 1, l.tunic, 1.4);
    // Head: hood, face, eye.
    let hx = 6 + lean;
    let hy = hip_y - 14;
    p.ellipse(hx as f32 + 3.0, hy as f32 + 3.2, 3.6, 3.6, l.cloak[1], 2.4);
    p.rect(hx + 2, hy + 2, 4, 4, l.skin, 2.2);
    p.put(hx + 5, hy + 3, hex(0x1c1c28), 2.0);
    p.put(hx + 2, hy + 1, l.cloak[2], 2.6);
    p.put(hx + 3, hy, l.cloak[2], 2.6);
    // Scarf round the neck and its tail streaming back.
    p.rect(hx + 1, hy + 6, 5, 2, l.scarf[0], 2.0);
    let tail_y = hy + 6 + scarf;
    p.line(hx, hy + 7, hx - 3, tail_y, l.scarf[0], 1.6);
    p.line(hx, hy + 8, hx - 3, tail_y + 1, l.scarf[1], 1.4);
    draw_leg(&mut p, legs[0], false);
    draw_arm(&mut p, arms[0], false);
    p.bevel(2, 0.8);
    p.outline(0.28);
    p
}

/// One slime frame, 18 x 14: `squash` widens and flattens the body,
/// `alert` opens the eyes wide and reddens them.
fn slime(squash: f32, alert: bool) -> Pixmap {
    let mut p = Pixmap::new(18, 14);
    let body = [hex(0x2f8f6a), hex(0x45b583), hex(0x8be3b0)];
    let rx = 6.5 * (1.0 + squash * 0.25);
    let ry = 5.5 * (1.0 - squash * 0.3);
    let cy = 12.5 - ry;
    p.ellipse(9.0, cy + 0.5, rx, ry, body[0], 3.0);
    p.ellipse(9.0, cy, rx - 1.0, ry - 1.0, body[1], 3.5);
    p.ellipse(7.0, cy - ry * 0.45, 1.6, 1.0, body[2], 4.0);
    p.rect(
        (9.0 - rx).round() as i32 + 1,
        12,
        (rx * 2.0) as i32 - 1,
        1,
        body[0],
        1.0,
    );
    let eye = if alert { hex(0xff5a4a) } else { hex(0x1a2030) };
    let ey = (cy + 0.5) as i32;
    let size = if alert { 2 } else { 1 };
    p.rect(10, ey - size + 1, size, size + 1, eye, 2.0);
    p.rect(13, ey - size + 1, size, size + 1, eye, 2.0);
    if !alert {
        p.put(10, ey - 1, hex(0xffffff), 2.5);
        p.put(13, ey - 1, hex(0xffffff), 2.5);
    }
    p.outline(0.3);
    p
}

/// One beetle frame, 22 x 14: a domed shell, a horn, three legs a side
/// that step with `phase` (0..4).
fn beetle(phase: u32) -> Pixmap {
    let mut p = Pixmap::new(22, 14);
    let shell = [hex(0x5a3a8c), hex(0x8a5cc8), hex(0xc6a4f2)];
    let leg = hex(0x3a2a50);
    for i in 0..3 {
        let x = 6 + i * 4;
        let step = if (phase as i32 + i) % 2 == 0 { 1 } else { -1 };
        p.line(x, 9, x + step, 12, leg, 0.6);
        p.put(x + step, 13, leg, 0.4);
    }
    p.ellipse(10.5, 7.5, 7.5, 5.0, shell[0], 3.2);
    p.ellipse(10.0, 7.0, 6.5, 4.2, shell[1], 3.6);
    p.line(5, 6, 14, 3, shell[2], 4.2);
    p.line(10, 3, 10, 10, shell[0], 3.0);
    // Head and horn.
    p.ellipse(17.5, 8.5, 3.0, 2.6, hex(0x46345e), 2.0);
    p.line(18, 6, 21, 3, hex(0x6c5a8c), 1.8);
    p.put(19, 8, hex(0xd8c06a), 2.0);
    p.outline(0.3);
    p
}

/// A wooden crate, 16 x 16: a frame of planks, a cross brace, iron
/// corners.
fn crate_box() -> Pixmap {
    let mut p = Pixmap::new(16, 16);
    let wood = [hex(0x7a4e2b), hex(0x9a6637), hex(0xbb8247), hex(0x55361f)];
    for y in 0..16i32 {
        for x in 0..16i32 {
            let frame = !(2..14).contains(&x) || !(2..14).contains(&y);
            let brace = (x - y).abs() <= 1 || (x + y - 15).abs() <= 1;
            let (c, b) = if frame {
                (if y < 2 { wood[2] } else { wood[1] }, 1.6)
            } else if brace {
                (wood[2], 1.4)
            } else {
                let board = if (y - 2) % 4 == 3 { wood[3] } else { wood[0] };
                (board, 0.6)
            };
            p.put(x, y, c, b);
        }
    }
    let iron = hex(0x4a4c58);
    for (x, y) in [(0, 0), (13, 0), (0, 13), (13, 13)] {
        p.rect(x, y, 3, 3, iron, 2.0);
        p.put(x + 1, y + 1, hex(0x9da0ad), 2.4);
    }
    p.outline(0.35);
    p
}

/// A bridge plank, 14 x 4.
fn plank() -> Pixmap {
    let mut p = Pixmap::new(14, 4);
    let wood = [hex(0x8a5a33), hex(0xa8723f), hex(0xc58e52), hex(0x5e3b22)];
    for y in 0..4 {
        for x in 0..14 {
            let c = match y {
                0 => wood[2],
                3 => wood[3],
                _ => {
                    if noise(x, y, 5) > 0.85 {
                        wood[0]
                    } else {
                        wood[1]
                    }
                }
            };
            p.put(x, y, c, if y == 0 || y == 3 { 0.5 } else { 1.3 });
        }
    }
    p.put(2, 1, hex(0x2b2b33), 0.6);
    p.put(11, 1, hex(0x2b2b33), 0.6);
    p
}

/// A bridge post, 6 x 28, with rope lashing at the top.
fn post() -> Pixmap {
    let mut p = Pixmap::new(6, 28);
    for y in 0..28 {
        for x in 0..6 {
            let c = if x == 0 {
                hex(0x4f321d)
            } else if x >= 4 {
                hex(0x9a6a3e)
            } else {
                hex(0x7a5030)
            };
            p.put(x, y, c, 1.0 + if (1..5).contains(&x) { 0.6 } else { 0.0 });
        }
    }
    for y in [3, 5, 7] {
        p.rect(0, y, 6, 1, hex(0xc9b48a), 1.8);
    }
    p.rect(1, 0, 4, 1, hex(0xb07c48), 1.4);
    p.outline(0.35);
    p
}

/// A torch stand, 8 x 20: an iron bowl on a wooden pole.
fn torch() -> Pixmap {
    let mut p = Pixmap::new(8, 20);
    p.rect(3, 5, 2, 15, hex(0x6a4528), 1.2);
    p.rect(4, 5, 1, 15, hex(0x8a5c36), 1.4);
    p.rect(1, 3, 6, 2, hex(0x4a4c58), 2.0);
    p.rect(2, 5, 4, 1, hex(0x3a3c46), 1.6);
    p.put(2, 3, hex(0x9da0ad), 2.2);
    p.rect(2, 19, 4, 1, hex(0x4a3020), 0.8);
    p.outline(0.35);
    p
}

/// A hanging lantern, 8 x 11.
fn lantern() -> Pixmap {
    let mut p = Pixmap::new(8, 11);
    let iron = hex(0x3f414c);
    p.rect(3, 0, 2, 1, iron, 1.0);
    p.rect(1, 1, 6, 2, iron, 1.6);
    p.rect(1, 3, 1, 6, iron, 1.4);
    p.rect(6, 3, 1, 6, iron, 1.4);
    p.rect(2, 3, 4, 6, hex(0xffe2a0), 1.0);
    p.rect(1, 9, 6, 2, iron, 1.6);
    p.outline(0.35);
    p
}

/// The alert mark over a creature's head, 6 x 10.
fn bubble() -> Pixmap {
    let mut p = Pixmap::new(6, 10);
    p.rect(1, 0, 4, 10, hex(0xfff4d6), 1.0);
    p.rect(2, 1, 2, 5, hex(0xd9363e), 1.4);
    p.rect(2, 7, 2, 2, hex(0xd9363e), 1.4);
    p.outline(0.25);
    p
}

/// One texel of rope, stretched along a span when drawn.
fn rope() -> Pixmap {
    let mut p = Pixmap::new(4, 2);
    p.rect(0, 0, 4, 1, hex(0xc9b48a), 1.0);
    p.rect(0, 1, 4, 1, hex(0x8d7a58), 0.6);
    p
}

/// A flame flipbook frame, 8 x 12, `frame` 0..4.
fn flame(frame: u32) -> Pixmap {
    let mut p = Pixmap::new(8, 12);
    let sway = [0.0, 0.8, 0.2, -0.7][frame as usize];
    let tall = [1.0, 0.85, 1.1, 0.92][frame as usize];
    for y in 0..12 {
        for x in 0..8 {
            let t = (11 - y) as f32 / 11.0;
            let cx = 4.0 + sway * t * 1.5;
            let width = 3.4 * (1.0 - t / tall).max(0.0).powf(0.7);
            let dx = ((x as f32 + 0.5) - cx).abs();
            if dx < width && t < tall {
                let heat = 1.0 - dx / width.max(0.01) * 0.5 - t * 0.6;
                let c = if heat > 0.7 {
                    hex(0xfff3c4)
                } else if heat > 0.45 {
                    hex(0xffc24a)
                } else if heat > 0.25 {
                    hex(0xff7a1f)
                } else {
                    hex(0xc8361a)
                };
                p.put(x, y, c, 0.0);
            }
        }
    }
    p
}

/// A soft radial glow, white, `size` texels across; alpha carries the
/// falloff (drawn additively, so it brightens).
fn glow(size: u32) -> Pixmap {
    let mut p = Pixmap::new(size, size);
    let r = size as f32 * 0.5;
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let dx = (x as f32 + 0.5 - r) / r;
            let dy = (y as f32 + 0.5 - r) / r;
            let f = (1.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let a = (f * f * 255.0) as u8;
            if a > 0 {
                p.put(x, y, [255, 255, 255, a], 0.0);
            }
        }
    }
    p
}

/// A crystal cluster, 14 x 16, in a cyan or violet family.
fn crystal(colors: [[u8; 4]; 3]) -> Pixmap {
    let mut p = Pixmap::new(14, 16);
    let shard = |p: &mut Pixmap, base_x: i32, top: i32, width: i32, lean: i32| {
        for y in top..16 {
            let t = (y - top) as f32 / (16 - top) as f32;
            let half = ((width as f32) * (0.3 + 0.7 * t.min(0.4) / 0.4)).round() as i32;
            let cx = base_x + ((1.0 - t) * lean as f32).round() as i32;
            for x in (cx - half)..=(cx + half) {
                let c = match x.cmp(&cx) {
                    core::cmp::Ordering::Less => colors[0],
                    core::cmp::Ordering::Equal => colors[2],
                    core::cmp::Ordering::Greater => colors[1],
                };
                p.put(x, y, c, 0.0);
            }
        }
    };
    shard(&mut p, 4, 5, 2, -2);
    shard(&mut p, 9, 7, 2, 2);
    shard(&mut p, 7, 0, 2, 0);
    p.outline(0.45);
    p
}

/// The moon, 22 x 22, with a few craters.
fn moon() -> Pixmap {
    let mut p = Pixmap::new(22, 22);
    p.ellipse(11.0, 11.0, 10.0, 10.0, hex(0xf3ecd2), 1.0);
    p.ellipse(13.0, 9.0, 8.0, 8.5, hex(0xfffbe8), 1.0);
    for (x, y, r) in [
        (7.0, 8.0, 2.0f32),
        (13.0, 14.0, 2.6),
        (15.0, 6.0, 1.3),
        (8.0, 15.0, 1.2),
    ] {
        p.ellipse(x, y, r, r, hex(0xd9d0b4), 1.0);
    }
    p
}

/// A small soft dot, 3 x 3.
fn spark() -> Pixmap {
    let mut p = Pixmap::new(3, 3);
    p.put(1, 0, [255, 255, 255, 140], 0.0);
    p.put(0, 1, [255, 255, 255, 140], 0.0);
    p.put(1, 1, [255, 255, 255, 255], 0.0);
    p.put(2, 1, [255, 255, 255, 140], 0.0);
    p.put(1, 2, [255, 255, 255, 140], 0.0);
    p
}

/// A dust puff frame, 10 x 6, `frame` 0..3 growing and thinning.
fn dust(frame: u32) -> Pixmap {
    let mut p = Pixmap::new(10, 6);
    let a = [200u8, 140, 80][frame as usize];
    let r = 1.6 + frame as f32 * 0.9;
    for (cx, cy, size) in [(3.0, 4.0, 1.0), (7.0, 4.0, 1.0), (5.0, 3.2, 0.8)] {
        let rr = r * size;
        p.ellipse(cx, cy, rr, rr * 0.75, [214, 200, 170, a], 0.0);
    }
    p
}

impl SpriteSheets {
    pub(crate) fn new() -> Self {
        let mut lit = Packer::new(256, 128);
        let runner_idle = [
            lit.add(&runner([(1, 0), (-1, 0)], [1, -1], 0, 0, 1)),
            lit.add(&runner([(1, 0), (-1, 0)], [1, -1], 1, 0, 2)),
        ];
        let stride: [Pose; 6] = [
            ([(4, 0), (-3, 1)], [-3, 3], 0),
            ([(2, 0), (-2, 3)], [-2, 2], 1),
            ([(-1, 0), (1, 4)], [0, 0], 1),
            ([(-3, 1), (4, 0)], [3, -3], 0),
            ([(-2, 3), (2, 0)], [2, -2], 1),
            ([(1, 4), (-1, 0)], [0, 0], 1),
        ];
        let runner_run =
            stride.map(|(legs, arms, bob)| lit.add(&runner(legs, arms, bob, 1, 3 + bob)));
        let runner_jump = lit.add(&runner([(3, 2), (-2, 4)], [-4, 3], 1, 1, 4));
        let runner_fall = lit.add(&runner([(2, 3), (-3, 1)], [3, -4], 0, 0, -1));
        let runner_push = [
            lit.add(&runner([(-4, 0), (2, 1)], [5, 5], 0, 2, 3)),
            lit.add(&runner([(-2, 1), (-5, 0)], [5, 5], 1, 2, 4)),
        ];
        let slime_frames = [
            lit.add(&slime(0.0, false)),
            lit.add(&slime(0.35, false)),
            lit.add(&slime(0.0, false)),
            lit.add(&slime(-0.3, false)),
        ];
        let slime_alert = lit.add(&slime(-0.2, true));
        let beetle_frames = [0, 1, 2, 3].map(|phase| lit.add(&beetle(phase)));
        let crate_box = lit.add(&crate_box());
        let plank = lit.add(&plank());
        let post = lit.add(&post());
        let torch = lit.add(&torch());
        let lantern = lit.add(&lantern());
        let bubble = lit.add(&bubble());
        let rope = lit.add(&rope());

        let mut unlit = Packer::new(128, 64);
        let flame = [0, 1, 2, 3].map(|frame| unlit.add(&flame(frame)));
        let glow_cell = unlit.add(&glow(32));
        let crystal_cyan = unlit.add(&crystal([hex(0x2aa7c9), hex(0x7fe6ff), hex(0xe6fbff)]));
        let crystal_violet = unlit.add(&crystal([hex(0x7a45c9), hex(0xb48cff), hex(0xf0e6ff)]));
        let moon = unlit.add(&moon());
        let spark = unlit.add(&spark());
        let dust = [0, 1, 2].map(|frame| unlit.add(&dust(frame)));
        Self {
            lit: lit.sheet,
            lit_ids: SpriteIds {
                runner_idle,
                runner_run,
                runner_jump,
                runner_fall,
                runner_push,
                slime: slime_frames,
                slime_alert,
                beetle: beetle_frames,
                crate_box,
                plank,
                post,
                torch,
                lantern,
                bubble,
                rope,
            },
            glow: unlit.sheet,
            glow_ids: GlowIds {
                flame,
                glow: glow_cell,
                crystal_cyan,
                crystal_violet,
                moon,
                spark,
                dust,
            },
        }
    }
}

// ---- the backdrop ------------------------------------------------------

/// The night sky, `width` x `height`: a gradient from deep blue to a
/// pale horizon, and stars.
pub(crate) fn sky(width: u32, height: u32) -> Pixmap {
    let mut p = Pixmap::new(width, height);
    let top = [0.03f32, 0.05, 0.14];
    let mid = [0.1, 0.13, 0.3];
    let low = [0.3, 0.3, 0.46];
    for y in 0..height as i32 {
        let t = y as f32 / height as f32;
        let c = if t < 0.6 {
            let k = t / 0.6;
            [0, 1, 2].map(|i| top[i] + (mid[i] - top[i]) * k)
        } else {
            let k = (t - 0.6) / 0.4;
            [0, 1, 2].map(|i| mid[i] + (low[i] - mid[i]) * k * k)
        };
        for x in 0..width as i32 {
            // Banding into a few steps reads as pixel art.
            let dither = if (x + y) % 2 == 0 { 0.004 } else { -0.004 };
            let q = |v: f32| (((v + dither) * 255.0 / 4.0).round() * 4.0).clamp(0.0, 255.0) as u8;
            p.put(x, y, [q(c[0]), q(c[1]), q(c[2]), 255], 0.0);
        }
    }
    for i in 0..170 {
        let x = (noise(i, 0, 91) * width as f32) as i32;
        let y = (noise(i, 1, 91) * height as f32 * 0.72) as i32;
        let b = noise(i, 2, 91);
        let c = if b > 0.93 {
            [255, 250, 230, 255]
        } else if b > 0.6 {
            [200, 210, 255, 255]
        } else {
            [120, 130, 180, 255]
        };
        p.put(x, y, c, 0.0);
        if b > 0.97 {
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                p.put(x + dx, y + dy, [150, 160, 220, 255], 0.0);
            }
        }
    }
    p
}

/// A tileable ridge line: the height (texels from the top) of a
/// silhouette at column `x` of a strip `width` wide.
fn ridge(x: i32, width: u32, base: f32, amplitude: f32, salt: u32) -> f32 {
    let w = width as f32;
    let t = x as f32 / w * core::f32::consts::TAU;
    let mut h = base;
    for (octave, (freq, amp)) in [(1.0f32, 1.0f32), (2.0, 0.5), (5.0, 0.22), (11.0, 0.1)]
        .iter()
        .enumerate()
    {
        let phase = hash01(salt + octave as u32) * core::f32::consts::TAU;
        h -= amplitude * amp * (0.5 + 0.5 * (t * freq + phase).sin());
    }
    h
}

/// Distant mountains, a tileable strip: snow-lit ridges.
pub(crate) fn mountains(width: u32, height: u32) -> Pixmap {
    let mut p = Pixmap::new(width, height);
    let body = hex(0x2a3360);
    let lit = hex(0x46518a);
    let snow = hex(0x8f9ccc);
    for x in 0..width as i32 {
        let top = ridge(x, width, height as f32 * 0.9, height as f32 * 0.75, 7) as i32;
        let slope = ridge(x + 1, width, height as f32 * 0.9, height as f32 * 0.75, 7)
            - ridge(x - 1, width, height as f32 * 0.9, height as f32 * 0.75, 7);
        for y in top.max(0)..height as i32 {
            let depth = y - top;
            let c = if depth < 2 && top < height as i32 / 3 {
                snow
            } else if slope > 0.0 && depth < 6 {
                lit
            } else {
                body
            };
            p.put(x, y, c, 0.0);
        }
    }
    p
}

/// Rolling hills closer in, a tileable strip.
pub(crate) fn hills(width: u32, height: u32) -> Pixmap {
    let mut p = Pixmap::new(width, height);
    for x in 0..width as i32 {
        let top = ridge(x, width, height as f32 * 0.75, height as f32 * 0.45, 31) as i32;
        for y in top.max(0)..height as i32 {
            let c = if y - top < 1 {
                hex(0x2c3a5e)
            } else {
                hex(0x1c2544)
            };
            p.put(x, y, c, 0.0);
        }
    }
    p
}

/// A pine forest's edge, a tileable strip of tree silhouettes.
pub(crate) fn forest(width: u32, height: u32, color: [u8; 4], salt: u32) -> Pixmap {
    let mut p = Pixmap::new(width, height);
    let base = height as i32 - 14;
    p.rect(0, base, width as i32, 14, color, 0.0);
    let mut x = 0i32;
    let mut i = 0;
    while x < width as i32 {
        let tall = 18 + (noise(i, 3, salt) * (height as f32 - 30.0)) as i32;
        let half = 4 + (noise(i, 4, salt) * 4.0) as i32;
        for k in 0..tall {
            let y = base - k;
            let w = (half as f32 * (1.0 - k as f32 / tall as f32)) as i32 + i32::from(k % 5 < 2);
            for dx in -w..=w {
                let px = (x + dx).rem_euclid(width as i32);
                p.put(px, y, color, 0.0);
            }
        }
        x += half + 2 + (noise(i, 5, salt) * 6.0) as i32;
        i += 1;
    }
    p
}
