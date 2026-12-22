//! Terrains and auto-tiling: which tile fits a cell given the terrains around it.
//!
//! A [`TerrainSet`] groups terrains whose tiles join up. Each tile of the set carries a
//! [`TileTerrain`]: the terrain of its middle and the terrain it shows at each side and corner
//! (its *peering* values, indexed like [`Direction::ALL`](crate::Direction::ALL)). The set's
//! [`TerrainMode`] says which of those positions tiles are matched on.
//!
//! # Painting
//!
//! [`paint`] treats every cell as voting for a terrain at its centre: painted cells vote the
//! painted terrain, other cells the centre of the tile they hold (for a
//! [`Corners`](TerrainMode::Corners) tile, the terrain on most of its corners). The terrain at a
//! side (shared by two cells) or a corner (shared by four) is the common vote when all agree,
//! no terrain when any of them votes none, and otherwise the painted terrain. Painted cells get
//! the tile that fits those values exactly where one exists; neighbouring cells that already hold
//! a tile of the set are chosen again so their shared sides and corners follow, keeping what
//! they show elsewhere where they can. [`retile`] recomputes a region from the centres alone.
//!
//! # Choosing a tile
//!
//! [`TerrainMatcher`] holds every tile of a terrain set and, when the set's [`TransformRules`]
//! allow, their flips and rotations. For a [`Wanted`] it returns the tile with the fewest
//! mismatches at hard positions, then at soft ones. Among equally good tiles it keeps the cell's
//! current tile, then prefers untransformed tiles if the set asks for that, then picks by
//! [`TileData::probability`](crate::TileData::probability) with a per-cell hash of the caller's
//! seed ([`cell_phase`](crate::cell_phase)), so the same inputs always give the same map.
//!
//! # Bitmasks
//!
//! Peering masks use bit `i` for [`Direction::ALL`](crate::Direction::ALL)`[i]`: North 1,
//! North-East 2, East 4, South-East 8, South 16, South-West 32, West 64, North-West 128.
//! [`blob_mask`], [`reduce_blob`], [`BLOB47_MASKS`] and [`blob47_index`] cover the 47-tile blob
//! layout, [`side_mask`] and [`SIDE16_MASKS`] the 16-tile four-neighbour layout, and
//! [`CORNER16_MASKS`] the 16-tile Wang corner layout.
//!
//! Painting works on orthogonal and isometric grids, whose cells form a square lattice in tile
//! space; on isometric grids flips are mirrored on screen, which swaps tile-space axes, and
//! that is accounted for.

use crate::grid::GridShape;
use crate::map::MapError;
use crate::property::Properties;
use core::fmt;
use renew_fixed::Digest;

mod mask;
mod matcher;
mod paint;
#[cfg(test)]
mod tests;

pub use mask::{
    BLOB47_MASKS, CORNER_BITS, CORNER16_MASKS, SIDE_BITS, SIDE16_MASKS, assign_blob47,
    assign_side16, assign_wang_corners, assign_wang_edges, blob_mask, blob47_index, corner16_index,
    mask_bit, reduce_blob, side_mask, side16_index,
};
pub use matcher::{TerrainMatcher, Wanted};
pub use paint::{paint, retile};

/// Why painting or retiling refused to run. Nothing is changed when one of these is returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerrainError {
    /// The map has no tile set with this index.
    UnknownTileSet {
        /// The tile set index.
        set: u16,
    },
    /// The tile set has no terrain set with this index.
    UnknownTerrainSet {
        /// The tile set index.
        tile_set: u16,
        /// The terrain set index.
        set: u16,
    },
    /// A terrain value past the end of the terrain set (`n` names terrain `n - 1`).
    UnknownTerrain {
        /// The terrain set index.
        set: u16,
        /// The value.
        terrain: u8,
    },
    /// No tile of the terrain set has this terrain in its middle, so it cannot be painted.
    NoTile {
        /// The terrain set index.
        set: u16,
        /// The value.
        terrain: u8,
    },
    /// Terrains need cells on a square lattice: orthogonal or isometric grids.
    UnsupportedGrid {
        /// The map's grid shape.
        shape: GridShape,
    },
    /// The map refused the edit (a bad layer, usually).
    Map(MapError),
}

impl fmt::Display for TerrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTileSet { set } => write!(f, "tile set {set} does not exist"),
            Self::UnknownTerrainSet { tile_set, set } => {
                write!(f, "tile set {tile_set} has no terrain set {set}")
            }
            Self::UnknownTerrain { set, terrain } => {
                write!(f, "terrain {terrain} is not in terrain set {set}")
            }
            Self::NoTile { set, terrain } => {
                write!(
                    f,
                    "terrain set {set} has no tile with terrain {terrain} in its middle"
                )
            }
            Self::UnsupportedGrid { shape } => {
                let name = match shape {
                    GridShape::Orthogonal => "orthogonal",
                    GridShape::Isometric => "isometric",
                    GridShape::Staggered { .. } => "staggered",
                    GridShape::Hexagonal { .. } => "hexagonal",
                };
                write!(
                    f,
                    "terrains need an orthogonal or isometric grid, this map's is {name}"
                )
            }
            Self::Map(e) => write!(f, "{e}"),
        }
    }
}

impl core::error::Error for TerrainError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Map(e) => Some(e),
            _ => None,
        }
    }
}

impl From<MapError> for TerrainError {
    fn from(e: MapError) -> Self {
        Self::Map(e)
    }
}

/// What a terrain set's tiles match on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TerrainMode {
    /// The four sides: the 4-neighbour bitmask, and Wang edge sets.
    Sides,
    /// The four corners: Wang corner sets.
    Corners,
    /// Sides and corners: the 8-neighbour bitmask (the 47-tile blob set) and mixed Wang sets.
    CornersAndSides,
}

impl TerrainMode {
    /// The peering positions this mode matches, as a mask (bit `i` for
    /// [`Direction::ALL`](crate::Direction::ALL)`[i]`).
    #[must_use]
    pub const fn peering_mask(self) -> u8 {
        match self {
            Self::Sides => SIDE_BITS,
            Self::Corners => CORNER_BITS,
            Self::CornersAndSides => SIDE_BITS | CORNER_BITS,
        }
    }

    /// Whether this mode matches a tile's middle as well (every mode but
    /// [`Corners`](Self::Corners)).
    #[must_use]
    pub const fn matches_center(self) -> bool {
        !matches!(self, Self::Corners)
    }
}

/// One terrain of a set (grass, water, wall).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Terrain {
    /// The terrain's name.
    pub name: String,
    /// The colour editors show it in, straight sRGB bytes, red first.
    pub color: [u8; 4],
    /// Custom properties.
    pub properties: Properties,
}

/// Which flips and rotations of a tile auto-tiling may use in place of drawing another tile.
#[allow(
    clippy::struct_excessive_bools,
    reason = "four independent switches, as map editors store them"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TransformRules {
    /// Mirrored left to right.
    pub flip_h: bool,
    /// Mirrored top to bottom.
    pub flip_v: bool,
    /// Quarter turns (square tiles only).
    pub rotate: bool,
    /// Prefer an untransformed tile when one matches equally well.
    pub prefer_untransformed: bool,
}

/// A group of terrains whose tiles join up with each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainSet {
    /// The set's name.
    pub name: String,
    /// What its tiles match on.
    pub mode: TerrainMode,
    /// The terrains, at most 255. A tile refers to terrain `i` as `i + 1`; `0` is "no terrain".
    pub terrains: Vec<Terrain>,
    /// Flips and rotations auto-tiling may use.
    pub transforms: TransformRules,
    /// Custom properties.
    pub properties: Properties,
}

impl TerrainSet {
    /// An empty set matching on `mode`.
    #[must_use]
    pub fn new(name: &str, mode: TerrainMode) -> Self {
        Self {
            name: name.to_owned(),
            mode,
            terrains: Vec::new(),
            transforms: TransformRules::default(),
            properties: Properties::new(),
        }
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_str(&self.name);
        d.write_u8(self.mode as u8);
        d.write_len(self.terrains.len());
        for t in &self.terrains {
            d.write_str(&t.name);
            d.write_bytes(&t.color);
            t.properties.write_digest(d);
        }
        let r = self.transforms;
        d.write_bool(r.flip_h);
        d.write_bool(r.flip_v);
        d.write_bool(r.rotate);
        d.write_bool(r.prefer_untransformed);
        self.properties.write_digest(d);
    }
}

/// A tile's place in a terrain set: its own terrain and the terrain it shows towards each
/// neighbour, indexed by [`Direction`](crate::Direction) (`0` = no terrain, `n` = terrain `n - 1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TileTerrain {
    /// The terrain set index in the tile set.
    pub set: u16,
    /// The terrain of the tile's middle.
    pub center: u8,
    /// The terrain at each side and corner, clockwise from North. Entries the set's mode does
    /// not match on are ignored.
    pub peering: [u8; 8],
}

impl TileTerrain {
    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_u16(self.set);
        d.write_u8(self.center);
        d.write_bytes(&self.peering);
    }
}
