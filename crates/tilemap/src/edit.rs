//! Editing: set, fill, flood fill, rectangles, lines and stamps, each returning the change list
//! that undoes it, and a history of them.

use crate::coord::{TileCoord, TileRect};
use crate::layer::LayerId;
use crate::line::line_cells;
use crate::map::{MapError, TileMap};
use crate::tile::{Tile, TileTransform, cell_bits};
use renew_fixed::Digest;

/// The most cells a flood fill may consider (its limit rectangle's area).
pub const MAX_FLOOD_AREA: u64 = 1 << 26;

/// One cell's edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    /// The layer.
    pub layer: LayerId,
    /// The cell.
    pub cell: TileCoord,
    /// What it held before.
    pub before: Option<Tile>,
    /// What it holds after.
    pub after: Option<Tile>,
}

/// The cell edits one operation made, in the order it made them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeList {
    changes: Vec<Change>,
}

/// Which way to replay a change list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apply {
    /// Put every cell back as it was before (last change first).
    Undo,
    /// Make every change again (first change first).
    Redo,
}

impl ChangeList {
    /// No changes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            changes: Vec::new(),
        }
    }

    /// The changes, in the order they were made.
    #[must_use]
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Whether nothing changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// How many cells changed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    /// Record a change made after the ones already here. Crate-internal: a change list records
    /// what the map did, so only the map writes one.
    pub(crate) fn push(&mut self, change: Change) {
        self.changes.push(change);
    }

    /// Append another operation's changes, made after these.
    pub fn merge(&mut self, other: Self) {
        self.changes.extend(other.changes);
    }

    /// The cells touched on `layer`, as the smallest rectangle holding them.
    #[must_use]
    pub fn bounds(&self, layer: LayerId) -> Option<TileRect> {
        self.changes
            .iter()
            .filter(|c| c.layer == layer)
            .map(|c| TileRect::spanning(c.cell, c.cell))
            .reduce(TileRect::union)
    }

    /// FNV-1a over the changes.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        self.write_digest(&mut d);
        d.finish()
    }

    fn write_digest(&self, d: &mut Digest) {
        d.write_len(self.changes.len());
        for c in &self.changes {
            d.write_u32(c.layer.0);
            d.write_i32(c.cell.x);
            d.write_i32(c.cell.y);
            d.write_u32(cell_bits(c.before));
            d.write_u32(cell_bits(c.after));
        }
    }
}

/// What a stamp does to one cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StampCell {
    /// Leave the cell as it is.
    #[default]
    Keep,
    /// Clear the cell.
    Clear,
    /// Put this tile.
    Tile(Tile),
}

/// A rectangular pattern of tiles to paint in one go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    width: u32,
    height: u32,
    cells: Vec<StampCell>,
}

impl Stamp {
    /// A `width` x `height` stamp that keeps every cell.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            cells: vec![StampCell::Keep; width as usize * height as usize],
        }
    }

    /// The stamp's width in cells.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// The stamp's height in cells.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The cell at `(x, y)`.
    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> Option<StampCell> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.cells.get((y * self.width + x) as usize).copied()
    }

    /// Set the cell at `(x, y)`; ignored outside the stamp.
    pub fn set(&mut self, x: u32, y: u32, cell: StampCell) {
        if x < self.width && y < self.height {
            let i = (y * self.width + x) as usize;
            if let Some(c) = self.cells.get_mut(i) {
                *c = cell;
            }
        }
    }

    /// Copy a rectangle of a layer. Empty cells become `empty` (usually [`StampCell::Keep`] or
    /// [`StampCell::Clear`]).
    ///
    /// # Errors
    ///
    /// A bad layer.
    pub fn capture(
        map: &TileMap,
        layer: LayerId,
        rect: TileRect,
        empty: StampCell,
    ) -> Result<Self, MapError> {
        let tiles = map.tile_layer(layer)?;
        let mut stamp = Self::new(rect.width(), rect.height());
        for (i, cell) in rect.cells().enumerate() {
            stamp.cells[i] = tiles.get(cell).map_or(empty, StampCell::Tile);
        }
        Ok(stamp)
    }

    /// The stamp flipped or rotated as a whole: the pattern moves and every tile in it turns
    /// with it. Quarter turns swap the stamp's width and height; they suit square-lattice grids.
    #[must_use]
    pub fn transformed(&self, transform: TileTransform) -> Self {
        let (w, h) = (
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.height).unwrap_or(i32::MAX),
        );
        let (nw, nh) = transform.transformed_size(w, h);
        let mut out = Self::new(nw.unsigned_abs(), nh.unsigned_abs());
        for y in 0..h {
            for x in 0..w {
                // Move the cell's centre in a box of doubled size, where centres are integers.
                let [cx, cy] = transform.apply_wide(
                    [2 * i64::from(x) + 1, 2 * i64::from(y) + 1],
                    2 * i64::from(w),
                    2 * i64::from(h),
                );
                let (tx, ty) = ((cx - 1) / 2, (cy - 1) / 2);
                let cell = match self.cells[(y * w + x) as usize] {
                    StampCell::Tile(t) => StampCell::Tile(t.transformed(transform)),
                    other => other,
                };
                out.set(
                    u32::try_from(tx).unwrap_or(u32::MAX),
                    u32::try_from(ty).unwrap_or(u32::MAX),
                    cell,
                );
            }
        }
        out
    }
}

impl TileMap {
    /// Write many cells in one operation, recording what changed (cells that already held the
    /// tile are left out). Cells outside a bounded map are skipped.
    ///
    /// # Errors
    ///
    /// An unknown tile or a bad layer; nothing is changed then.
    pub fn set_cells(
        &mut self,
        layer: LayerId,
        cells: impl IntoIterator<Item = (TileCoord, Option<Tile>)>,
    ) -> Result<ChangeList, MapError> {
        self.tile_layer(layer)?;
        let mut list = ChangeList::new();
        for (cell, tile) in cells {
            if !self.in_bounds(cell) {
                continue;
            }
            if let Some(t) = tile
                && let Err(e) = self.check_tile(t)
            {
                // Put back what this operation already wrote; it recorded every write.
                self.apply(&list, Apply::Undo)?;
                return Err(e);
            }
            let before = self.tile_layer_mut(layer)?.put(cell, tile);
            if before != tile {
                list.push(Change {
                    layer,
                    cell,
                    before,
                    after: tile,
                });
            }
        }
        Ok(list)
    }

    /// Put `tile` at `cell` (or clear it).
    ///
    /// # Errors
    ///
    /// [`MapError::OutOfBounds`], an unknown tile, or a bad layer.
    pub fn set_tile(
        &mut self,
        layer: LayerId,
        cell: TileCoord,
        tile: Option<Tile>,
    ) -> Result<ChangeList, MapError> {
        if !self.in_bounds(cell) {
            return Err(MapError::OutOfBounds { cell });
        }
        self.set_cells(layer, [(cell, tile)])
    }

    /// Fill a rectangle with `tile` (or clear it).
    ///
    /// # Errors
    ///
    /// An unknown tile or a bad layer.
    pub fn fill_rect(
        &mut self,
        layer: LayerId,
        rect: TileRect,
        tile: Option<Tile>,
    ) -> Result<ChangeList, MapError> {
        let rect = self.bounds().map_or(rect, |b| rect.intersection(b));
        self.set_cells(layer, rect.cells().map(|c| (c, tile)))
    }

    /// Draw the outline of a rectangle, one cell thick.
    ///
    /// # Errors
    ///
    /// An unknown tile or a bad layer.
    pub fn outline_rect(
        &mut self,
        layer: LayerId,
        rect: TileRect,
        tile: Option<Tile>,
    ) -> Result<ChangeList, MapError> {
        if rect.is_empty() {
            return self.set_cells(layer, core::iter::empty());
        }
        let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x - 1, rect.max.y - 1);
        let top = (x0..=x1).map(move |x| TileCoord::new(x, y0));
        let bottom = (x0..=x1)
            .filter(move |_| y1 != y0)
            .map(move |x| TileCoord::new(x, y1));
        let sides = ((y0 + 1)..y1).flat_map(move |y| {
            core::iter::once(TileCoord::new(x0, y))
                .chain(core::iter::once(TileCoord::new(x1, y)).filter(move |_| x1 != x0))
        });
        self.set_cells(layer, top.chain(bottom).chain(sides).map(|c| (c, tile)))
    }

    /// Draw a line of cells from `a` to `b` (see [`line_cells`]).
    ///
    /// # Errors
    ///
    /// An unknown tile or a bad layer.
    pub fn line(
        &mut self,
        layer: LayerId,
        a: TileCoord,
        b: TileCoord,
        tile: Option<Tile>,
    ) -> Result<ChangeList, MapError> {
        let mut cells = Vec::new();
        line_cells(self.grid(), a, b, &mut cells);
        self.set_cells(layer, cells.into_iter().map(|c| (c, tile)))
    }

    /// Replace the region connected to `start` (through side-sharing neighbours, inside `limit`
    /// and the map's bounds) whose cells hold exactly what `start` holds, with `tile`.
    ///
    /// # Errors
    ///
    /// [`MapError::RegionTooLarge`] when `limit` covers more than [`MAX_FLOOD_AREA`] cells, an
    /// unknown tile, or a bad layer.
    pub fn flood_fill(
        &mut self,
        layer: LayerId,
        start: TileCoord,
        tile: Option<Tile>,
        limit: TileRect,
    ) -> Result<ChangeList, MapError> {
        let limit = self.bounds().map_or(limit, |b| limit.intersection(b));
        if limit.area() > MAX_FLOOD_AREA {
            return Err(MapError::RegionTooLarge {
                cells: limit.area(),
            });
        }
        let layer_ref = self.tile_layer(layer)?;
        if let Some(t) = tile {
            self.check_tile(t)?;
        }
        if !limit.contains(start) {
            return Ok(ChangeList::new());
        }
        let target = layer_ref.get(start);
        if target == tile {
            return Ok(ChangeList::new());
        }
        let width = u64::from(limit.width());
        let index = |c: TileCoord| -> usize {
            let x = (i64::from(c.x) - i64::from(limit.min.x)).unsigned_abs();
            let y = (i64::from(c.y) - i64::from(limit.min.y)).unsigned_abs();
            usize::try_from(y * width + x).unwrap_or(usize::MAX)
        };
        let mut seen = vec![0u64; usize::try_from(limit.area().div_ceil(64)).unwrap_or(0)];
        let mut mark = |c: TileCoord| -> bool {
            let i = index(c);
            match seen.get_mut(i / 64) {
                Some(word) if *word & (1 << (i % 64)) == 0 => {
                    *word |= 1 << (i % 64);
                    true
                }
                _ => false,
            }
        };
        let grid = *self.grid();
        let mut region = Vec::new();
        let mut stack = vec![start];
        mark(start);
        while let Some(c) = stack.pop() {
            region.push(c);
            for &n in grid.neighbours(c).sides() {
                if limit.contains(n) && layer_ref.get(n) == target && mark(n) {
                    stack.push(n);
                }
            }
        }
        region.sort_unstable();
        self.set_cells(layer, region.into_iter().map(|c| (c, tile)))
    }

    /// Paint a stamp with its top-left cell at `at`.
    ///
    /// # Errors
    ///
    /// An unknown tile or a bad layer.
    pub fn stamp(
        &mut self,
        layer: LayerId,
        at: TileCoord,
        stamp: &Stamp,
    ) -> Result<ChangeList, MapError> {
        let mut cells = Vec::with_capacity(stamp.cells.len());
        for y in 0..stamp.height {
            for x in 0..stamp.width {
                let tile = match stamp.get(x, y) {
                    Some(StampCell::Tile(t)) => Some(t),
                    Some(StampCell::Clear) => None,
                    Some(StampCell::Keep) | None => continue,
                };
                let (Ok(dx), Ok(dy)) = (i32::try_from(x), i32::try_from(y)) else {
                    continue;
                };
                if let Some(cell) = at.offset(dx, dy) {
                    cells.push((cell, tile));
                }
            }
        }
        self.set_cells(layer, cells)
    }

    /// Undo or redo a change list. Atomic: if a cell no longer holds what the list expects,
    /// everything already replayed is put back and [`MapError::Conflict`] is returned. A list
    /// recorded on another map is checked against this one first: every cell must be inside
    /// its bounds and every tile it would put must exist here.
    ///
    /// # Errors
    ///
    /// [`MapError::Conflict`], [`MapError::OutOfBounds`], an unknown tile, or a bad layer.
    pub fn apply(&mut self, list: &ChangeList, direction: Apply) -> Result<(), MapError> {
        for c in &list.changes {
            if !self.in_bounds(c.cell) {
                return Err(MapError::OutOfBounds { cell: c.cell });
            }
            let put = match direction {
                Apply::Undo => c.before,
                Apply::Redo => c.after,
            };
            if let Some(t) = put {
                self.check_tile(t)?;
            }
        }
        let n = list.changes.len();
        let order = |i: usize| match direction {
            Apply::Undo => n - 1 - i,
            Apply::Redo => i,
        };
        let mut done = 0;
        let mut failure = None;
        for i in 0..n {
            let c = list.changes[order(i)];
            let (expect, put) = match direction {
                Apply::Undo => (c.after, c.before),
                Apply::Redo => (c.before, c.after),
            };
            match self.tile_layer_mut(c.layer) {
                Ok(l) if l.get(c.cell) == expect => {
                    l.put(c.cell, put);
                    done += 1;
                }
                Ok(_) => {
                    failure = Some(MapError::Conflict {
                        layer: c.layer,
                        cell: c.cell,
                    });
                    break;
                }
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = failure {
            // Put back what was replayed, newest first.
            for i in (0..done).rev() {
                let c = list.changes[order(i)];
                let back = match direction {
                    Apply::Undo => c.after,
                    Apply::Redo => c.before,
                };
                if let Ok(l) = self.tile_layer_mut(c.layer) {
                    l.put(c.cell, back);
                }
            }
            return Err(e);
        }
        Ok(())
    }
}

/// Undo and redo stacks of change lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    undo: Vec<ChangeList>,
    redo: Vec<ChangeList>,
    limit: usize,
}

impl History {
    /// A history keeping at most `limit` operations to undo (0 keeps everything).
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit,
        }
    }

    /// Record an operation just made; forgets anything undone. Empty lists are ignored.
    pub fn record(&mut self, list: ChangeList) {
        if list.is_empty() {
            return;
        }
        self.redo.clear();
        self.undo.push(list);
        if self.limit > 0 && self.undo.len() > self.limit {
            let excess = self.undo.len() - self.limit;
            self.undo.drain(..excess);
        }
    }

    /// Whether there is something to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether there is something to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undo the latest operation; `Ok(false)` when there is none.
    ///
    /// # Errors
    ///
    /// [`MapError::Conflict`] when the map changed outside the history; the history is left as
    /// it was.
    pub fn undo(&mut self, map: &mut TileMap) -> Result<bool, MapError> {
        let Some(list) = self.undo.pop() else {
            return Ok(false);
        };
        if let Err(e) = map.apply(&list, Apply::Undo) {
            self.undo.push(list);
            return Err(e);
        }
        self.redo.push(list);
        Ok(true)
    }

    /// Redo the latest undone operation; `Ok(false)` when there is none.
    ///
    /// # Errors
    ///
    /// [`MapError::Conflict`] when the map changed outside the history; the history is left as
    /// it was.
    pub fn redo(&mut self, map: &mut TileMap) -> Result<bool, MapError> {
        let Some(list) = self.redo.pop() else {
            return Ok(false);
        };
        if let Err(e) = map.apply(&list, Apply::Redo) {
            self.redo.push(list);
            return Err(e);
        }
        self.undo.push(list);
        Ok(true)
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// FNV-1a over both stacks and the limit.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_len(self.limit);
        for stack in [&self.undo, &self.redo] {
            d.write_len(stack.len());
            for l in stack {
                l.write_digest(&mut d);
            }
        }
        d.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Grid;
    use crate::layer::{Layer, TileLayer};
    use crate::tileset::TileSet;

    fn map() -> (TileMap, LayerId) {
        let mut map = TileMap::new(Grid::orthogonal(8, 8).expect("grid"));
        map.add_tile_set(TileSet::new("s", 8, 8, 4).expect("set"))
            .expect("set");
        let layer = map
            .add_layer(Layer::Tiles(TileLayer::new("l")))
            .expect("layer");
        (map, layer)
    }

    fn t(id: u32) -> Option<Tile> {
        Tile::new(0, id)
    }

    #[test]
    fn every_edit_undoes_and_redoes() {
        let (mut map, layer) = map();
        let empty = map.digest();
        let mut history = History::new(0);
        history.record(
            map.fill_rect(layer, TileRect::from_size(TileCoord::new(0, 0), 4, 3), t(1))
                .expect("fill"),
        );
        let filled = map.digest();
        history.record(
            map.outline_rect(layer, TileRect::from_size(TileCoord::new(0, 0), 4, 3), t(2))
                .expect("outline"),
        );
        // The outline of a 4x3 rectangle is ten cells; the middle two keep tile 1.
        assert_eq!(map.get(layer, TileCoord::new(1, 1)), t(1));
        assert_eq!(map.get(layer, TileCoord::new(3, 1)), t(2));
        history.record(
            map.line(layer, TileCoord::new(-3, 5), TileCoord::new(3, 5), t(3))
                .expect("line"),
        );
        assert!(history.undo(&mut map).expect("undo"));
        assert!(history.undo(&mut map).expect("undo"));
        assert_eq!(map.digest(), filled);
        assert!(history.redo(&mut map).expect("redo"));
        assert!(history.undo(&mut map).expect("undo"));
        assert!(history.undo(&mut map).expect("undo"));
        assert!(!history.undo(&mut map).expect("nothing left"));
        assert_eq!(map.digest(), empty);
    }

    #[test]
    fn flood_fill_stays_in_its_region() {
        let (mut map, layer) = map();
        map.outline_rect(layer, TileRect::from_size(TileCoord::new(0, 0), 5, 5), t(1))
            .expect("walls");
        let limit = TileRect::from_size(TileCoord::new(-10, -10), 30, 30);
        let inside = map
            .flood_fill(layer, TileCoord::new(2, 2), t(2), limit)
            .expect("fill");
        assert_eq!(inside.len(), 9);
        let outside = map
            .flood_fill(layer, TileCoord::new(-1, -1), t(3), limit)
            .expect("fill");
        assert_eq!(outside.len(), 30 * 30 - 25);
        let huge = TileRect::from_size(TileCoord::new(0, 0), 1 << 14, 1 << 14);
        assert!(matches!(
            map.flood_fill(layer, TileCoord::new(-1, -1), None, huge),
            Err(MapError::RegionTooLarge { .. })
        ));
    }

    #[test]
    fn conflicting_undo_changes_nothing() {
        let (mut map, layer) = map();
        let list = map
            .fill_rect(layer, TileRect::from_size(TileCoord::new(0, 0), 2, 1), t(1))
            .expect("fill");
        map.put(layer, TileCoord::new(1, 0), t(2)).expect("put");
        let before = map.digest();
        assert_eq!(
            map.apply(&list, Apply::Undo),
            Err(MapError::Conflict {
                layer,
                cell: TileCoord::new(1, 0)
            })
        );
        assert_eq!(map.digest(), before);
        // A bad tile rolls back the cells already written.
        assert!(
            map.set_cells(
                layer,
                [(TileCoord::new(5, 5), t(1)), (TileCoord::new(6, 5), t(9))]
            )
            .is_err()
        );
        assert_eq!(map.get(layer, TileCoord::new(5, 5)), None);
    }

    #[test]
    fn stamps_turn_with_their_tiles() {
        let (mut map, layer) = map();
        let mut stamp = Stamp::new(2, 1);
        stamp.set(0, 0, StampCell::Tile(t(1).expect("tile")));
        stamp.set(1, 0, StampCell::Tile(t(2).expect("tile")));
        let turned = stamp.transformed(TileTransform::ROTATE_90);
        assert_eq!((turned.width(), turned.height()), (1, 2));
        map.stamp(layer, TileCoord::new(0, 0), &turned)
            .expect("stamp");
        let top = map.get(layer, TileCoord::new(0, 0)).expect("top");
        let bottom = map.get(layer, TileCoord::new(0, 1)).expect("bottom");
        assert_eq!((top.id(), bottom.id()), (1, 2));
        assert_eq!(top.transform(), TileTransform::ROTATE_90);
        let captured = Stamp::capture(
            &map,
            layer,
            TileRect::from_size(TileCoord::new(0, 0), 1, 2),
            StampCell::Keep,
        )
        .expect("capture");
        assert_eq!(captured, turned);
    }
}
