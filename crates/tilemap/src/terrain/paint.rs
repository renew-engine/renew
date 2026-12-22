//! Painting terrains onto a tile layer, and recomputing a region from its cells' centres.

use super::mask::direction_from_delta;
use super::{TerrainError, TerrainMatcher, TerrainMode, Wanted};
use crate::coord::{Direction, TileCoord, TileRect};
use crate::edit::ChangeList;
use crate::layer::{LayerId, TileLayer};
use crate::map::TileMap;
use crate::tile::Tile;

/// Paint `terrain` of terrain set `terrain_set` (in the map's tile set `tile_set`) onto `cells`
/// of `layer`, or erase them when `terrain` is `0`, and re-fit the tiles around them.
///
/// Every cell votes for a terrain at its centre: painted cells vote `terrain`, other cells the
/// [`effective_center`](super::TileTerrain::effective_center) of their tile when it belongs to
/// this terrain set, and no terrain otherwise. A side (shared by two cells) or corner (shared by
/// four) takes the common vote when all agree, no terrain when any of them votes none, and
/// `terrain` otherwise.
///
/// - Painted cells get the tile fitting `terrain` in the middle and those values at every
///   matched position, all required; erased cells are cleared, whatever they held.
/// - Unpainted cells sharing a matched side or corner with a painted cell, and holding a tile of
///   this terrain set, are chosen again: their middle and the positions they share with a
///   painted cell are required, every other position keeps what their tile shows now if a tile
///   allows it. Their current tile wins ties, so nothing changes without need.
/// - Other cells are left alone.
///
/// Cells outside a bounded map are ignored. Tiles are picked by [`TerrainMatcher::choose`]:
/// ties between equally fitting tiles are broken by probability with
/// [`cell_phase`](crate::cell_phase)`(cell, seed)`, and "no terrain" next to empty cells is
/// not asked of a set whose tiles never show it. Everything is written in one edit; the
/// returned list undoes it.
///
/// # Errors
///
/// [`TerrainError::UnknownTileSet`], [`TerrainError::UnknownTerrainSet`],
/// [`TerrainError::UnknownTerrain`], [`TerrainError::NoTile`] when no tile has `terrain` in its
/// middle, [`TerrainError::UnsupportedGrid`], or [`TerrainError::Map`] for a bad layer. Nothing
/// is changed then.
pub fn paint(
    map: &mut TileMap,
    layer: LayerId,
    tile_set: u16,
    terrain_set: u16,
    cells: &[TileCoord],
    terrain: u8,
    seed: u64,
) -> Result<ChangeList, TerrainError> {
    let matcher = TerrainMatcher::new(map, tile_set, terrain_set)?;
    let count = map
        .tile_set(tile_set)
        .and_then(|s| s.terrain_set(terrain_set))
        .map_or(0, |s| s.terrains.len());
    if usize::from(terrain) > count {
        return Err(TerrainError::UnknownTerrain {
            set: terrain_set,
            terrain,
        });
    }
    if terrain != 0 && !matcher.has_terrain(terrain) {
        return Err(TerrainError::NoTile {
            set: terrain_set,
            terrain,
        });
    }
    let tiles = map.tile_layer(layer)?;
    let mut painted: Vec<TileCoord> = cells
        .iter()
        .copied()
        .filter(|&c| map.in_bounds(c))
        .collect();
    painted.sort_unstable();
    painted.dedup();

    let field = Field {
        tiles,
        matcher: &matcher,
        painted: &painted,
        terrain: Some(terrain),
    };
    let mode = matcher.mode();
    let positions = matched_positions(mode);
    let mut writes: Vec<(TileCoord, Option<Tile>)> = Vec::new();
    let mut scratch = Vec::new();

    for &cell in &painted {
        let current = tiles.get(cell);
        if terrain == 0 {
            if current.is_some() {
                writes.push((cell, None));
            }
            continue;
        }
        let mut want = Wanted::hard(terrain, [0; 8]);
        for &d in &positions {
            want.peering[d.index()] = field.value(cell, d);
        }
        if let Some(t) = matcher.choose_with(&want, current, cell, seed, &mut scratch)
            && current != Some(t)
        {
            writes.push((cell, Some(t)));
        }
    }

    for cell in field.neighbours(mode) {
        let Some(current) = tiles.get(cell) else {
            continue;
        };
        let Some(shown) = matcher.shown(current) else {
            continue;
        };
        let mut want = Wanted {
            center: shown.effective_center(mode),
            peering: [0; 8],
            hard: Wanted::CENTER_BIT,
        };
        for &d in &positions {
            let i = d.index();
            let around = Around::new(cell, d);
            let shared = around
                .others()
                .iter()
                .any(|&(c, _)| c.is_some_and(|c| field.is_painted(c)));
            if shared {
                want.peering[i] = field.value(cell, d);
                want.hard |= 1 << i;
            } else {
                want.peering[i] = shown.peering[i];
            }
        }
        if let Some(t) = matcher.choose_with(&want, Some(current), cell, seed, &mut scratch)
            && t != current
        {
            writes.push((cell, Some(t)));
        }
    }

    writes.sort_unstable_by_key(|&(c, _)| c);
    Ok(map.set_cells(layer, writes)?)
}

/// Choose again every tile of terrain set `terrain_set` (in the map's tile set `tile_set`) that
/// `layer` holds inside `region`, from the cells' centres alone.
///
/// Each cell votes for the [`effective_center`](super::TileTerrain::effective_center) of its
/// tile (cells outside the region vote too; cells without a tile of the set vote no terrain).
/// A side or corner takes the common vote when all agree and no terrain when any votes none.
/// Where different terrains meet, it keeps the terrain the tiles around it already agree on if
/// that is one of the votes, and otherwise takes the highest terrain value, so later terrains
/// of a set cover earlier ones. Every matched position and the middle are required. A region
/// that already fits is left unchanged.
///
/// # Errors
///
/// [`TerrainError::UnknownTileSet`], [`TerrainError::UnknownTerrainSet`],
/// [`TerrainError::UnsupportedGrid`], or [`TerrainError::Map`] for a bad layer. Nothing is
/// changed then.
pub fn retile(
    map: &mut TileMap,
    layer: LayerId,
    tile_set: u16,
    terrain_set: u16,
    region: TileRect,
    seed: u64,
) -> Result<ChangeList, TerrainError> {
    let matcher = TerrainMatcher::new(map, tile_set, terrain_set)?;
    let tiles = map.tile_layer(layer)?;
    let field = Field {
        tiles,
        matcher: &matcher,
        painted: &[],
        terrain: None,
    };
    let positions = matched_positions(matcher.mode());

    // Walk only stored chunks, so a huge region over a sparse layer costs what the layer holds.
    let mut cells: Vec<(TileCoord, Tile)> = Vec::new();
    for chunk in tiles.chunks() {
        let r = chunk.coord().rect().intersection(region);
        let origin = chunk.coord().origin();
        for cell in r.cells() {
            if let Some(t) = chunk.get(cell.x - origin.x, cell.y - origin.y)
                && matcher.shown(t).is_some()
            {
                cells.push((cell, t));
            }
        }
    }

    let mut writes: Vec<(TileCoord, Option<Tile>)> = Vec::new();
    let mut scratch = Vec::new();
    for (cell, current) in cells {
        let mut want = Wanted::hard(matcher.vote(Some(current)), [0; 8]);
        for &d in &positions {
            want.peering[d.index()] = field.value(cell, d);
        }
        if let Some(t) = matcher.choose_with(&want, Some(current), cell, seed, &mut scratch)
            && t != current
        {
            writes.push((cell, Some(t)));
        }
    }
    writes.sort_unstable_by_key(|&(c, _)| c);
    Ok(map.set_cells(layer, writes)?)
}

/// The peering directions `mode` matches on, clockwise from North.
fn matched_positions(mode: TerrainMode) -> Vec<Direction> {
    Direction::ALL
        .into_iter()
        .filter(|&d| mode.peering_mask() & (1 << d.index()) != 0)
        .collect()
}

/// The cells sharing one side or corner of a cell, each with the direction in which that
/// position lies from it. The cell itself comes first.
struct Around {
    cells: [(Option<TileCoord>, Direction); 4],
    len: usize,
}

impl Around {
    fn new(cell: TileCoord, d: Direction) -> Self {
        let (dx, dy) = d.delta();
        let offsets: &[(i32, i32)] = if d.is_side() {
            &[(0, 0), (dx, dy)]
        } else {
            &[(0, 0), (dx, 0), (0, dy), (dx, dy)]
        };
        let mut cells = [(None, d); 4];
        for (slot, &(ox, oy)) in cells.iter_mut().zip(offsets) {
            // Seen from the cell at offset `o`, the position lies at `d - 2o`.
            let seen = direction_from_delta(dx - 2 * ox, dy - 2 * oy).unwrap_or(d);
            *slot = (cell.offset(ox, oy), seen);
        }
        Self {
            cells,
            len: offsets.len(),
        }
    }

    fn all(&self) -> &[(Option<TileCoord>, Direction)] {
        self.cells.get(..self.len).unwrap_or(&[])
    }

    fn others(&self) -> &[(Option<TileCoord>, Direction)] {
        self.all().get(1..).unwrap_or(&[])
    }
}

/// The terrain field over a layer: each cell's vote and the value at each shared position.
struct Field<'a> {
    tiles: &'a TileLayer,
    matcher: &'a TerrainMatcher,
    /// Sorted, without repeats.
    painted: &'a [TileCoord],
    /// The painted terrain, which wins where terrains meet; `None` when retiling.
    terrain: Option<u8>,
}

impl Field<'_> {
    fn is_painted(&self, cell: TileCoord) -> bool {
        self.painted.binary_search(&cell).is_ok()
    }

    /// The unpainted cells sharing a position `mode` matches with a painted cell (only side
    /// neighbours when only sides are matched, all eight otherwise), sorted, each once.
    fn neighbours(&self, mode: TerrainMode) -> Vec<TileCoord> {
        let reach: &[Direction] = match mode {
            TerrainMode::Sides => &Direction::SIDES,
            TerrainMode::Corners | TerrainMode::CornersAndSides => &Direction::ALL,
        };
        let mut near: Vec<TileCoord> = Vec::new();
        for &p in self.painted {
            for &d in reach {
                if let Some(n) = p.step(d)
                    && !self.is_painted(n)
                {
                    near.push(n);
                }
            }
        }
        near.sort_unstable();
        near.dedup();
        near
    }

    fn vote(&self, cell: Option<TileCoord>) -> u8 {
        match (cell, self.terrain) {
            (None, _) => 0,
            (Some(c), Some(t)) if self.is_painted(c) => t,
            (Some(c), _) => self.matcher.vote(self.tiles.get(c)),
        }
    }

    /// The terrain at position `d` of `cell`.
    fn value(&self, cell: TileCoord, d: Direction) -> u8 {
        let around = Around::new(cell, d);
        let mut votes = [0u8; 4];
        for (v, &(c, _)) in votes.iter_mut().zip(around.all()) {
            *v = self.vote(c);
        }
        let votes = votes.get(..around.len).unwrap_or(&[]);
        let first = votes.first().copied().unwrap_or(0);
        if votes.iter().all(|&v| v == first) {
            return first;
        }
        if votes.contains(&0) {
            return 0;
        }
        if let Some(t) = self.terrain
            && votes.contains(&t)
        {
            return t;
        }
        // Different terrains meet and nothing was painted here: keep what the tiles around the
        // position agree on, if it is one of the votes.
        let mut agreed = None;
        let mut agree = true;
        for &(c, seen) in around.all() {
            let shown = c
                .and_then(|c| self.tiles.get(c))
                .and_then(|t| self.matcher.shown(t));
            if let Some(shown) = shown {
                let v = shown.peering[seen.index()];
                match agreed {
                    None => agreed = Some(v),
                    Some(a) if a != v => agree = false,
                    Some(_) => {}
                }
            }
        }
        match agreed {
            Some(a) if agree && votes.contains(&a) => a,
            _ => votes.iter().copied().max().unwrap_or(0),
        }
    }
}
