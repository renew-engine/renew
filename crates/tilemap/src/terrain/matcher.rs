//! Choosing the tile of a terrain set that best fits what a cell wants.

use super::{TerrainError, TerrainMode, TileTerrain, TransformRules};
use crate::coord::TileCoord;
use crate::grid::GridShape;
use crate::map::TileMap;
use crate::tile::{Tile, TileTransform};
use crate::tileset::cell_phase;

/// Index of the middle in a [`Wanted`] key, after the eight peering positions.
const CENTER: usize = 8;

/// Probability weights are scaled by this before being shared between the variants of one tile
/// that look the same; it divides evenly by every count from one to eight.
const SHARE: u128 = 840;

/// What a cell asks of its tile: a terrain at its middle and at each side and corner, each
/// either required (hard) or merely preferred (soft).
///
/// Positions the terrain set's mode does not match on are ignored, whatever they hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Wanted {
    /// The terrain wanted in the middle (`0` = none).
    pub center: u8,
    /// The terrain wanted at each side and corner, indexed like
    /// [`Direction::ALL`](crate::Direction::ALL).
    pub peering: [u8; 8],
    /// Which positions are hard: bit `i` for `peering[i]`, bit 8 ([`Wanted::CENTER_BIT`]) for
    /// the middle. A clear bit makes the position soft.
    pub hard: u16,
}

impl Wanted {
    /// The bit of [`hard`](Self::hard) for the middle.
    pub const CENTER_BIT: u16 = 1 << 8;
    /// Every position hard.
    pub const ALL_HARD: u16 = 0x1FF;

    /// Every position required.
    #[must_use]
    pub const fn hard(center: u8, peering: [u8; 8]) -> Self {
        Self {
            center,
            peering,
            hard: Self::ALL_HARD,
        }
    }

    /// Every position merely preferred.
    #[must_use]
    pub const fn soft(center: u8, peering: [u8; 8]) -> Self {
        Self {
            center,
            peering,
            hard: 0,
        }
    }

    /// The values compared, with the positions `matched` leaves out cleared.
    const fn key(&self, matched: u16) -> [u8; 9] {
        let mut key = [0u8; 9];
        let mut i = 0;
        while i < 8 {
            if matched & (1 << i) != 0 {
                key[i] = self.peering[i];
            }
            i += 1;
        }
        if matched & Self::CENTER_BIT != 0 {
            key[CENTER] = self.center;
        }
        key
    }
}

/// One tile in one placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candidate {
    /// What it shows at the matched positions (see [`Wanted::key`]).
    key: [u8; 9],
    /// The tile with its transform.
    tile: Tile,
    /// Its share of the tile's probability, scaled by [`SHARE`].
    weight: u128,
    /// [`TileTerrain::effective_center`].
    vote: u8,
}

/// Every tile one terrain set can place, flipped and rotated as its rules allow, ready to
/// choose from. Built once per operation; choosing a tile does not allocate beyond a scratch
/// buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainMatcher {
    tile_set: u16,
    terrain_set: u16,
    mode: TerrainMode,
    prefer_untransformed: bool,
    /// For each transform (by its bits), the source position of each shown position.
    gather: [[u8; 8]; 8],
    /// Matched positions: bits 0..8 the peering positions, bit 8 the middle.
    matched: u16,
    /// Peering positions at which some candidate shows no terrain.
    shows_none: u8,
    /// Sorted by key, then by tile bits.
    candidates: Vec<Candidate>,
    /// The terrain data of every tile in the terrain set, by id (ascending).
    terrains: Vec<(u32, TileTerrain)>,
}

impl TerrainMatcher {
    /// The candidates of terrain set `terrain_set` of the map's tile set `tile_set`: each tile
    /// whose terrain data names that set, in every placement the set's [`TransformRules`] allow.
    /// Quarter turns need square tiles and square cells.
    ///
    /// # Errors
    ///
    /// [`TerrainError::UnknownTileSet`], [`TerrainError::UnknownTerrainSet`] or
    /// [`TerrainError::UnsupportedGrid`].
    pub fn new(map: &TileMap, tile_set: u16, terrain_set: u16) -> Result<Self, TerrainError> {
        let grid = map.grid();
        let isometric = match grid.shape() {
            GridShape::Orthogonal => false,
            GridShape::Isometric => true,
            shape @ (GridShape::Staggered { .. } | GridShape::Hexagonal { .. }) => {
                return Err(TerrainError::UnsupportedGrid { shape });
            }
        };
        let tiles = map
            .tile_set(tile_set)
            .ok_or(TerrainError::UnknownTileSet { set: tile_set })?;
        let set = tiles
            .terrain_set(terrain_set)
            .ok_or(TerrainError::UnknownTerrainSet {
                tile_set,
                set: terrain_set,
            })?;
        let mode = set.mode;
        let square =
            tiles.tile_width() == tiles.tile_height() && grid.tile_width() == grid.tile_height();
        let transforms = allowed_transforms(set.transforms, square);
        let gather = gather_table(isometric);
        let matched = u16::from(mode.peering_mask())
            | if mode.matches_center() {
                Wanted::CENTER_BIT
            } else {
                0
            };

        let mut terrains = Vec::new();
        let mut candidates = Vec::new();
        let mut variants: Vec<Candidate> = Vec::with_capacity(8);
        for (id, data) in tiles.tiles() {
            let Some(&terrain) = data.terrain().filter(|t| t.set == terrain_set) else {
                continue;
            };
            let Some(base) = Tile::new(tile_set, id) else {
                continue;
            };
            terrains.push((id, terrain));
            let probability = u128::try_from(data.probability.to_bits()).unwrap_or(0) * SHARE;
            variants.clear();
            for &t in &transforms {
                let shown = place(terrain, t, &gather);
                let key = Wanted {
                    center: shown.center,
                    peering: shown.peering,
                    hard: 0,
                }
                .key(matched);
                variants.push(Candidate {
                    key,
                    tile: base.with_transform(t),
                    weight: 0,
                    vote: shown.effective_center(mode),
                });
            }
            // Placements of one tile that look alike share its weight, so a symmetric tile is
            // not picked more often than an asymmetric one of the same probability.
            for v in &variants {
                let alike = variants.iter().filter(|w| w.key == v.key).count();
                candidates.push(Candidate {
                    weight: probability / alike as u128,
                    ..*v
                });
            }
        }
        candidates.sort_by_key(|c| (c.key, c.tile.to_bits()));
        let shows_none = candidates.iter().fold(0u8, |acc, c| {
            (0..8).fold(acc, |acc, i| match c.key.get(i) {
                Some(0) => acc | (1 << i),
                _ => acc,
            })
        }) & mode.peering_mask();

        Ok(Self {
            tile_set,
            terrain_set,
            mode,
            prefer_untransformed: set.transforms.prefer_untransformed,
            gather,
            matched,
            shows_none,
            candidates,
            terrains,
        })
    }

    /// The map's tile set index the candidates come from.
    #[must_use]
    pub const fn tile_set(&self) -> u16 {
        self.tile_set
    }

    /// The terrain set index.
    #[must_use]
    pub const fn terrain_set(&self) -> u16 {
        self.terrain_set
    }

    /// What the terrain set matches on.
    #[must_use]
    pub const fn mode(&self) -> TerrainMode {
        self.mode
    }

    /// How many placements there are to choose from (tiles times allowed transforms).
    #[must_use]
    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    /// Whether the terrain set has no tiles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// Whether some tile stands for `terrain` as a whole
    /// ([`TileTerrain::effective_center`]), which painting it needs.
    #[must_use]
    pub fn has_terrain(&self, terrain: u8) -> bool {
        self.candidates.iter().any(|c| c.vote == terrain)
    }

    /// What `tile` shows as placed (its transform applied), or `None` when it is not a tile of
    /// this terrain set.
    #[must_use]
    pub fn shown(&self, tile: Tile) -> Option<TileTerrain> {
        if tile.set() != self.tile_set {
            return None;
        }
        let i = self
            .terrains
            .binary_search_by_key(&tile.id(), |&(id, _)| id)
            .ok()?;
        let (_, terrain) = self.terrains.get(i)?;
        Some(place(*terrain, tile.transform(), &self.gather))
    }

    /// The terrain a cell holding `tile` stands for: its tile's
    /// [`effective_center`](TileTerrain::effective_center), or `0` for an empty cell or a tile
    /// of another set.
    #[must_use]
    pub fn vote(&self, tile: Option<Tile>) -> u8 {
        tile.and_then(|t| self.shown(t))
            .map_or(0, |t| t.effective_center(self.mode))
    }

    /// The tile that best fits `wanted` at `cell`, or `None` when the set has no tiles.
    ///
    /// Fewest mismatches at hard positions first, then at soft ones. Among equally good tiles:
    /// `current` if it is one of them, then untransformed tiles if the set prefers them, then a
    /// pick weighted by probability using [`cell_phase`]`(cell, seed)` (tiles of zero
    /// probability only when all are zero).
    ///
    /// A wanted "no terrain" at a position where no tile of the set ever shows none (a
    /// two-terrain Wang set, say) cannot be met; it is read as a soft wish for the wanted
    /// middle instead, so terrain painted next to empty cells ends in whole tiles rather than
    /// arbitrary ones.
    #[must_use]
    pub fn choose(
        &self,
        wanted: &Wanted,
        current: Option<Tile>,
        cell: TileCoord,
        seed: u64,
    ) -> Option<Tile> {
        let mut scratch = Vec::new();
        self.choose_with(wanted, current, cell, seed, &mut scratch)
    }

    /// [`choose`](Self::choose) reusing `scratch` for the list of best candidates.
    pub(super) fn choose_with(
        &self,
        wanted: &Wanted,
        current: Option<Tile>,
        cell: TileCoord,
        seed: u64,
        scratch: &mut Vec<usize>,
    ) -> Option<Tile> {
        scratch.clear();
        let mut wanted = *wanted;
        for (i, v) in wanted.peering.iter_mut().enumerate() {
            let bit = 1u8 << i;
            if *v == 0 && self.shows_none & bit == 0 {
                *v = wanted.center;
                wanted.hard &= !u16::from(bit);
            }
        }
        let key = wanted.key(self.matched);
        let lo = self.candidates.partition_point(|c| c.key < key);
        let hi = self.candidates.partition_point(|c| c.key <= key);
        if lo < hi {
            // Something fits exactly; nothing can beat that.
            scratch.extend(lo..hi);
        } else {
            let hard = wanted.hard & self.matched;
            let mut best = u32::MAX;
            for (i, c) in self.candidates.iter().enumerate() {
                let s = score(&c.key, &key, hard);
                if s < best {
                    best = s;
                    scratch.clear();
                }
                if s == best {
                    scratch.push(i);
                }
            }
        }
        let cand = |i: &usize| self.candidates.get(*i);
        if let Some(cur) = current
            && scratch.iter().filter_map(cand).any(|c| c.tile == cur)
        {
            return Some(cur);
        }
        if self.prefer_untransformed
            && scratch
                .iter()
                .filter_map(cand)
                .any(|c| c.tile.transform() == TileTransform::IDENTITY)
        {
            scratch
                .retain(|i| cand(i).is_some_and(|c| c.tile.transform() == TileTransform::IDENTITY));
        }
        let phase = cell_phase(cell, seed);
        let total: u128 = scratch.iter().filter_map(cand).map(|c| c.weight).sum();
        if total == 0 {
            let n = scratch.len() as u64;
            if n == 0 {
                return None;
            }
            let pick = scratch.get((phase % n) as usize)?;
            return cand(pick).map(|c| c.tile);
        }
        let mut r = u128::from(phase) % total;
        for c in scratch.iter().filter_map(cand) {
            if r < c.weight {
                return Some(c.tile);
            }
            r -= c.weight;
        }
        None
    }
}

/// Mismatches against `want`: hard ones in the high bits, soft ones in the low four.
fn score(have: &[u8; 9], want: &[u8; 9], hard: u16) -> u32 {
    let mut hard_misses = 0u32;
    let mut soft_misses = 0u32;
    for (i, (a, b)) in have.iter().zip(want.iter()).enumerate() {
        if a != b {
            if hard & (1 << i) != 0 {
                hard_misses += 1;
            } else {
                soft_misses += 1;
            }
        }
    }
    hard_misses << 4 | soft_misses
}

/// What a tile with `terrain` shows when placed with `transform`, from a [`gather_table`].
fn place(terrain: TileTerrain, transform: TileTransform, gather: &[[u8; 8]; 8]) -> TileTerrain {
    let from = gather[usize::from(transform.bits())];
    let mut peering = [0u8; 8];
    for (p, &i) in peering.iter_mut().zip(from.iter()) {
        *p = terrain.peering[usize::from(i)];
    }
    TileTerrain { peering, ..terrain }
}

/// For each transform, the position each shown peering value comes from: transforming a tile
/// whose peering values are their own indices reads the table off directly.
fn gather_table(isometric: bool) -> [[u8; 8]; 8] {
    let probe = TileTerrain {
        set: 0,
        center: 0,
        peering: [0, 1, 2, 3, 4, 5, 6, 7],
    };
    let mut out = [[0u8; 8]; 8];
    for (row, t) in out.iter_mut().zip(TileTransform::ALL) {
        *row = if isometric {
            probe.transformed_isometric(t).peering
        } else {
            probe.transformed(t).peering
        };
    }
    out
}

/// The transforms the rules allow: the group their flips and turns generate, in bit order (the
/// identity first). Quarter turns only when `square`.
fn allowed_transforms(rules: TransformRules, square: bool) -> Vec<TileTransform> {
    let mut generators = Vec::with_capacity(3);
    if rules.flip_h {
        generators.push(TileTransform::FLIP_H);
    }
    if rules.flip_v {
        generators.push(TileTransform::FLIP_V);
    }
    if rules.rotate && square {
        generators.push(TileTransform::ROTATE_90);
    }
    let mut reached = 1u8; // bit `t.bits()` for each transform reached
    let mut frontier = vec![TileTransform::IDENTITY];
    while let Some(t) = frontier.pop() {
        for &g in &generators {
            let next = t.then(g);
            if reached & (1 << next.bits()) == 0 {
                reached |= 1 << next.bits();
                frontier.push(next);
            }
        }
    }
    TileTransform::ALL
        .into_iter()
        .filter(|t| reached & (1 << t.bits()) != 0)
        .collect()
}
