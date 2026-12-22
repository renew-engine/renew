//! Peering bitmasks, the standard blob and Wang layouts, and building tile terrain data from
//! them.

use super::{TerrainMode, TileTerrain};
use crate::coord::Direction;
use crate::tile::TileTransform;
use crate::tileset::{TileSet, TileSetError};

/// The side bits of a peering mask: North, East, South and West.
pub const SIDE_BITS: u8 = 0b0101_0101;

/// The corner bits of a peering mask: North-East, South-East, South-West and North-West.
pub const CORNER_BITS: u8 = 0b1010_1010;

/// The bit of `direction` in a peering mask: `1 << direction.index()`.
#[must_use]
pub const fn mask_bit(direction: Direction) -> u8 {
    1 << direction.index()
}

/// The 8-neighbour mask of a cell: bit `i` set when `same(Direction::ALL[i])` holds, with each
/// corner kept only when both sides next to it are set too ([`reduce_blob`]). This is the mask
/// the 47-tile blob layout is indexed by ([`blob47_index`]).
#[must_use]
pub fn blob_mask(same: impl Fn(Direction) -> bool) -> u8 {
    reduce_blob(raw_mask(&same, SIDE_BITS | CORNER_BITS))
}

/// The 4-neighbour mask of a cell: the side bits whose direction `same` accepts (corners are
/// never set). See [`side16_index`] for the compact 16-tile index.
#[must_use]
pub fn side_mask(same: impl Fn(Direction) -> bool) -> u8 {
    raw_mask(&same, SIDE_BITS)
}

fn raw_mask(same: &impl Fn(Direction) -> bool, keep: u8) -> u8 {
    Direction::ALL
        .iter()
        .filter(|&&d| mask_bit(d) & keep != 0 && same(d))
        .fold(0, |m, &d| m | mask_bit(d))
}

/// `mask` with every corner bit cleared whose two neighbouring side bits are not both set.
///
/// A corner only shows when the cell joins up on both sides next to it, so the 256 raw masks
/// collapse to the 47 of [`BLOB47_MASKS`].
#[must_use]
pub const fn reduce_blob(mask: u8) -> u8 {
    let mut out = mask & SIDE_BITS;
    let mut i = 1;
    while i < 8 {
        let before = 1u8 << (i - 1);
        let after = 1u8 << ((i + 1) % 8);
        let corner = 1u8 << i;
        if mask & corner != 0 && mask & before != 0 && mask & after != 0 {
            out |= corner;
        }
        i += 2;
    }
    out
}

/// The 47 masks [`reduce_blob`] leaves unchanged, in ascending order: the tiles of a full blob
/// set. A tile's place in this array is its [`blob47_index`].
pub const BLOB47_MASKS: [u8; 47] = {
    let mut out = [0u8; 47];
    let mut n = 0;
    let mut m = 0usize;
    while m < 256 {
        if reduce_blob(m as u8) == m as u8 {
            out[n] = m as u8;
            n += 1;
        }
        m += 1;
    }
    out
};

/// [`blob47_index`] for every raw mask.
const BLOB47_INDEX: [u8; 256] = {
    let mut out = [0u8; 256];
    let mut m = 0usize;
    while m < 256 {
        let reduced = reduce_blob(m as u8);
        let mut i = 0;
        while i < 47 {
            if BLOB47_MASKS[i] == reduced {
                out[m] = i as u8;
            }
            i += 1;
        }
        m += 1;
    }
    out
};

/// The position in [`BLOB47_MASKS`] of `mask` once reduced ([`reduce_blob`]), `0..47`.
#[must_use]
pub const fn blob47_index(mask: u8) -> u8 {
    BLOB47_INDEX[mask as usize]
}

/// The peering mask of each tile of the 16-tile side layout: index bit 0 is North, 1 East,
/// 2 South, 3 West.
pub const SIDE16_MASKS: [u8; 16] = compact_table(SIDE_BITS);

/// The peering mask of each tile of the 16-tile Wang corner layout: index bit 0 is North-East,
/// 1 South-East, 2 South-West, 3 North-West.
pub const CORNER16_MASKS: [u8; 16] = compact_table(CORNER_BITS);

/// Spread each 4-bit index over the four peering bits of `positions`, lowest bit first.
const fn compact_table(positions: u8) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut index = 0usize;
    while index < 16 {
        let mut bit = 0;
        let mut seen = 0;
        while bit < 8 {
            if positions & (1 << bit) != 0 {
                if index & (1 << seen) != 0 {
                    out[index] |= 1 << bit;
                }
                seen += 1;
            }
            bit += 1;
        }
        index += 1;
    }
    out
}

/// The index of `mask`'s sides in the 16-tile side layout ([`SIDE16_MASKS`]); corner bits are
/// ignored.
#[must_use]
pub const fn side16_index(mask: u8) -> u8 {
    compact_index(mask, SIDE_BITS)
}

/// The index of `mask`'s corners in the 16-tile Wang corner layout ([`CORNER16_MASKS`]); side
/// bits are ignored.
#[must_use]
pub const fn corner16_index(mask: u8) -> u8 {
    compact_index(mask, CORNER_BITS)
}

const fn compact_index(mask: u8, positions: u8) -> u8 {
    let mut out = 0u8;
    let mut bit = 0;
    let mut seen = 0;
    while bit < 8 {
        if positions & (1 << bit) != 0 {
            if mask & (1 << bit) != 0 {
                out |= 1 << seen;
            }
            seen += 1;
        }
        bit += 1;
    }
    out
}

/// The direction whose cell step is `(dx, dy)`.
pub(super) const fn direction_from_delta(dx: i32, dy: i32) -> Option<Direction> {
    let mut i = 0;
    while i < 8 {
        let d = Direction::ALL[i];
        let (x, y) = d.delta();
        if x == dx && y == dy {
            return Some(d);
        }
        i += 1;
    }
    None
}

/// The terrain filling most of `values`, ties going to the lowest non-zero value among the
/// tied ones (to zero only when zero alone has the most).
const fn dominant(values: [u8; 4]) -> u8 {
    let mut best = 0u8;
    let mut best_count = 0;
    let mut i = 0;
    while i < 4 {
        let v = values[i];
        let mut count = 0;
        let mut j = 0;
        while j < 4 {
            if values[j] == v {
                count += 1;
            }
            j += 1;
        }
        let wins =
            count > best_count || (count == best_count && (best == 0 || (v != 0 && v < best)));
        if wins {
            best = v;
            best_count = count;
        }
        i += 1;
    }
    best
}

impl TileTerrain {
    /// The tile of terrain set `set` with `terrain` in its middle and at every position whose
    /// bit is set in `mask` and which `mode` matches on; every other position shows no terrain.
    #[must_use]
    pub const fn from_mask(set: u16, terrain: u8, mode: TerrainMode, mask: u8) -> Self {
        let keep = mask & mode.peering_mask();
        let mut peering = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            if keep & (1 << i) != 0 {
                peering[i] = terrain;
            }
            i += 1;
        }
        Self {
            set,
            center: terrain,
            peering,
        }
    }

    /// A Wang corner tile of terrain set `set` showing `corners` = `[north_east, south_east,
    /// south_west, north_west]`. Its middle is the terrain on most corners, ties going to the
    /// lowest non-zero one.
    #[must_use]
    pub const fn wang_corners(set: u16, corners: [u8; 4]) -> Self {
        let [ne, se, sw, nw] = corners;
        Self {
            set,
            center: dominant(corners),
            peering: [0, ne, 0, se, 0, sw, 0, nw],
        }
    }

    /// A Wang edge tile of terrain set `set` showing `edges` = `[north, east, south, west]`. Its
    /// middle is the terrain on most edges, ties going to the lowest non-zero one.
    #[must_use]
    pub const fn wang_edges(set: u16, edges: [u8; 4]) -> Self {
        let [n, e, s, w] = edges;
        Self {
            set,
            center: dominant(edges),
            peering: [n, 0, e, 0, s, 0, w, 0],
        }
    }

    /// The peering mask of the positions showing `terrain`.
    #[must_use]
    pub const fn mask_of(&self, terrain: u8) -> u8 {
        let mut out = 0u8;
        let mut i = 0;
        while i < 8 {
            if self.peering[i] == terrain {
                out |= 1 << i;
            }
            i += 1;
        }
        out
    }

    /// The terrain this tile stands for as a whole under `mode`: its middle, or for
    /// [`Corners`](TerrainMode::Corners) tiles (whose middle is not matched) the terrain on most
    /// corners, ties going to the lowest non-zero one.
    #[must_use]
    pub const fn effective_center(&self, mode: TerrainMode) -> u8 {
        match mode {
            TerrainMode::Corners => {
                let p = self.peering;
                dominant([p[1], p[3], p[5], p[7]])
            }
            TerrainMode::Sides | TerrainMode::CornersAndSides => self.center,
        }
    }

    /// What the tile shows once placed with `transform` on a grid whose tile-space axes are the
    /// image axes (orthogonal): the value it had towards `d` now faces the direction `transform`
    /// turns `d` into.
    #[must_use]
    pub const fn transformed(&self, transform: TileTransform) -> Self {
        self.permuted(transform.matrix())
    }

    /// What the tile shows once placed with `transform` on an isometric grid. The flips mirror
    /// the diamond on screen, which swaps the tile-space axes: a horizontal flip exchanges North
    /// and West (and South and East), a vertical flip exchanges North and East.
    #[must_use]
    pub const fn transformed_isometric(&self, transform: TileTransform) -> Self {
        // Screen = B * tile with B = [[1, -1], [1, 1]] (up to the cell's half sizes), so the
        // tile-space map is B^-1 * M * B, and B^-1 = C / 2 with C = [[1, 1], [-1, 1]].
        let m = transform.matrix();
        let b = [[1, -1], [1, 1]];
        let c = [[1, 1], [-1, 1]];
        let mb = mul(m, b);
        let cmb = mul(c, mb);
        let iso = [
            [cmb[0][0] / 2, cmb[0][1] / 2],
            [cmb[1][0] / 2, cmb[1][1] / 2],
        ];
        self.permuted(iso)
    }

    /// The peering values moved by the signed permutation `m`: the value at `d` goes to `m * d`.
    const fn permuted(&self, m: [[i32; 2]; 2]) -> Self {
        let mut peering = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            let (x, y) = Direction::ALL[i].delta();
            let tx = m[0][0] * x + m[0][1] * y;
            let ty = m[1][0] * x + m[1][1] * y;
            if let Some(to) = direction_from_delta(tx, ty) {
                peering[to.index()] = self.peering[i];
            }
            i += 1;
        }
        Self {
            set: self.set,
            center: self.center,
            peering,
        }
    }
}

const fn mul(a: [[i32; 2]; 2], b: [[i32; 2]; 2]) -> [[i32; 2]; 2] {
    [
        [
            a[0][0] * b[0][0] + a[0][1] * b[1][0],
            a[0][0] * b[0][1] + a[0][1] * b[1][1],
        ],
        [
            a[1][0] * b[0][0] + a[1][1] * b[1][0],
            a[1][0] * b[0][1] + a[1][1] * b[1][1],
        ],
    ]
}

/// Give tiles `ids` the 47 blob masks of terrain `terrain` in terrain set `terrain_set`: tile
/// `ids[i]` gets [`BLOB47_MASKS`]`[i]`, matched on sides and corners.
///
/// # Errors
///
/// [`TileSetError::UnknownTile`], [`TileSetError::UnknownTerrainSet`] or
/// [`TileSetError::UnknownTerrain`]; tiles before the failing one keep their new data.
pub fn assign_blob47(
    tiles: &mut TileSet,
    terrain_set: u16,
    terrain: u8,
    ids: &[u32; 47],
) -> Result<(), TileSetError> {
    for (&id, &mask) in ids.iter().zip(BLOB47_MASKS.iter()) {
        let t = TileTerrain::from_mask(terrain_set, terrain, TerrainMode::CornersAndSides, mask);
        tiles.set_terrain(id, Some(t))?;
    }
    Ok(())
}

/// Give tiles `ids` the 16 side masks of terrain `terrain` in terrain set `terrain_set`: tile
/// `ids[i]` gets [`SIDE16_MASKS`]`[i]`.
///
/// # Errors
///
/// As [`assign_blob47`].
pub fn assign_side16(
    tiles: &mut TileSet,
    terrain_set: u16,
    terrain: u8,
    ids: &[u32; 16],
) -> Result<(), TileSetError> {
    for (&id, &mask) in ids.iter().zip(SIDE16_MASKS.iter()) {
        let t = TileTerrain::from_mask(terrain_set, terrain, TerrainMode::Sides, mask);
        tiles.set_terrain(id, Some(t))?;
    }
    Ok(())
}

/// Give tiles `ids` the 16 Wang corner combinations of two terrains in terrain set
/// `terrain_set`: tile `ids[i]` shows `terrains[1]` at the corners set in
/// [`CORNER16_MASKS`]`[i]` and `terrains[0]` at the others.
///
/// # Errors
///
/// As [`assign_blob47`].
pub fn assign_wang_corners(
    tiles: &mut TileSet,
    terrain_set: u16,
    terrains: [u8; 2],
    ids: &[u32; 16],
) -> Result<(), TileSetError> {
    for (&id, &mask) in ids.iter().zip(CORNER16_MASKS.iter()) {
        let pick = |bit: u8| terrains[usize::from(mask & bit != 0)];
        let corners = [pick(2), pick(8), pick(32), pick(128)];
        tiles.set_terrain(id, Some(TileTerrain::wang_corners(terrain_set, corners)))?;
    }
    Ok(())
}

/// Give tiles `ids` the 16 Wang edge combinations of two terrains in terrain set
/// `terrain_set`: tile `ids[i]` shows `terrains[1]` at the sides set in [`SIDE16_MASKS`]`[i]`
/// and `terrains[0]` at the others.
///
/// # Errors
///
/// As [`assign_blob47`].
pub fn assign_wang_edges(
    tiles: &mut TileSet,
    terrain_set: u16,
    terrains: [u8; 2],
    ids: &[u32; 16],
) -> Result<(), TileSetError> {
    for (&id, &mask) in ids.iter().zip(SIDE16_MASKS.iter()) {
        let pick = |bit: u8| terrains[usize::from(mask & bit != 0)];
        let edges = [pick(1), pick(4), pick(16), pick(64)];
        tiles.set_terrain(id, Some(TileTerrain::wang_edges(terrain_set, edges)))?;
    }
    Ok(())
}

#[test]
fn compact_masks_round_trip_by_orientation() {
    for (i, mask) in compact_table(SIDE_BITS).into_iter().enumerate() {
        assert_eq!(usize::from(side16_index(mask)), i);
        assert_eq!(mask & CORNER_BITS, 0);
    }
    for (i, mask) in compact_table(CORNER_BITS).into_iter().enumerate() {
        assert_eq!(usize::from(corner16_index(mask)), i);
        assert_eq!(mask & SIDE_BITS, 0);
    }
    assert_eq!(direction_from_delta(0, 0), None);
}
