//! Cell and chunk coordinates, rectangles of cells, and the eight tile-space directions.

use renew_fixed::Digest;

/// Cells per chunk side. Chunks are square and aligned to multiples of this.
pub const CHUNK_SIZE: i32 = 32;

/// `log2(CHUNK_SIZE)`, so a cell's chunk is an arithmetic shift away.
pub(crate) const CHUNK_SHIFT: u32 = 5;

/// Cells in one chunk.
pub(crate) const CHUNK_AREA: usize = (CHUNK_SIZE * CHUNK_SIZE) as usize;

/// A cell of the map, in tile space.
///
/// Row 0 is the top row and rows grow downwards (the editor convention); on hexagonal grids these
/// are offset coordinates. Ordered row-major: by `y`, then by `x`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TileCoord {
    /// Column.
    pub x: i32,
    /// Row.
    pub y: i32,
}

impl TileCoord {
    /// A cell from its column and row.
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// The chunk this cell belongs to.
    #[must_use]
    pub const fn chunk(self) -> ChunkCoord {
        ChunkCoord {
            x: self.x >> CHUNK_SHIFT,
            y: self.y >> CHUNK_SHIFT,
        }
    }

    /// The cell's index inside its chunk, row-major.
    pub(crate) const fn index_in_chunk(self) -> usize {
        let lx = self.x & (CHUNK_SIZE - 1);
        let ly = self.y & (CHUNK_SIZE - 1);
        (ly * CHUNK_SIZE + lx) as usize
    }

    /// This cell moved by `(dx, dy)`, or `None` if that leaves the `i32` range.
    #[must_use]
    pub const fn offset(self, dx: i32, dy: i32) -> Option<Self> {
        match (self.x.checked_add(dx), self.y.checked_add(dy)) {
            (Some(x), Some(y)) => Some(Self { x, y }),
            _ => None,
        }
    }

    /// The neighbouring cell in a tile-space direction, or `None` at the edge of the `i32` range.
    #[must_use]
    pub const fn step(self, direction: Direction) -> Option<Self> {
        let (dx, dy) = direction.delta();
        self.offset(dx, dy)
    }
}

impl PartialOrd for TileCoord {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TileCoord {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        (self.y, self.x).cmp(&(other.y, other.x))
    }
}

/// A chunk of `CHUNK_SIZE` x `CHUNK_SIZE` cells. Chunk `(cx, cy)` holds cells
/// `cx * CHUNK_SIZE ..` and `cy * CHUNK_SIZE ..`. Ordered row-major like [`TileCoord`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChunkCoord {
    /// Chunk column.
    pub x: i32,
    /// Chunk row.
    pub y: i32,
}

impl ChunkCoord {
    /// A chunk from its column and row.
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// The cells this chunk covers.
    #[must_use]
    pub const fn rect(self) -> TileRect {
        let x0 = (self.x as i64) << CHUNK_SHIFT;
        let y0 = (self.y as i64) << CHUNK_SHIFT;
        TileRect::from_wide(x0, y0, x0 + CHUNK_SIZE as i64, y0 + CHUNK_SIZE as i64)
    }

    /// The first cell of the chunk (its top-left).
    #[must_use]
    pub const fn origin(self) -> TileCoord {
        TileCoord {
            x: self.x << CHUNK_SHIFT,
            y: self.y << CHUNK_SHIFT,
        }
    }
}

impl PartialOrd for ChunkCoord {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ChunkCoord {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        (self.y, self.x).cmp(&(other.y, other.x))
    }
}

/// A rectangle of cells, `min` inclusive and `max` exclusive. Empty when either side is not positive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TileRect {
    /// The first cell inside.
    pub min: TileCoord,
    /// One past the last cell, on both axes.
    pub max: TileCoord,
}

impl TileRect {
    /// The rectangle from `min` (inclusive) to `max` (exclusive).
    #[must_use]
    pub const fn new(min: TileCoord, max: TileCoord) -> Self {
        Self { min, max }
    }

    /// The rectangle with its top-left cell at `min` and the given size in cells; clamped at the
    /// top of the `i32` range.
    #[must_use]
    pub const fn from_size(min: TileCoord, width: u32, height: u32) -> Self {
        Self::from_wide(
            min.x as i64,
            min.y as i64,
            min.x as i64 + width as i64,
            min.y as i64 + height as i64,
        )
    }

    /// The smallest rectangle containing both cells.
    #[must_use]
    pub fn spanning(a: TileCoord, b: TileCoord) -> Self {
        Self::from_wide(
            i64::from(a.x.min(b.x)),
            i64::from(a.y.min(b.y)),
            i64::from(a.x.max(b.x)) + 1,
            i64::from(a.y.max(b.y)) + 1,
        )
    }

    pub(crate) const fn from_wide(x0: i64, y0: i64, x1: i64, y1: i64) -> Self {
        const fn clamp(v: i64) -> i32 {
            if v > i32::MAX as i64 {
                i32::MAX
            } else if v < i32::MIN as i64 {
                i32::MIN
            } else {
                v as i32
            }
        }
        Self {
            min: TileCoord::new(clamp(x0), clamp(y0)),
            max: TileCoord::new(clamp(x1), clamp(y1)),
        }
    }

    /// Columns covered (0 when empty).
    #[must_use]
    pub const fn width(self) -> u32 {
        let w = self.max.x as i64 - self.min.x as i64;
        if w > 0 { w as u32 } else { 0 }
    }

    /// Rows covered (0 when empty).
    #[must_use]
    pub const fn height(self) -> u32 {
        let h = self.max.y as i64 - self.min.y as i64;
        if h > 0 { h as u32 } else { 0 }
    }

    /// Cells covered.
    #[must_use]
    pub const fn area(self) -> u64 {
        self.width() as u64 * self.height() as u64
    }

    /// Whether the rectangle covers no cell.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    /// Whether `cell` is inside.
    #[must_use]
    pub const fn contains(self, cell: TileCoord) -> bool {
        cell.x >= self.min.x && cell.x < self.max.x && cell.y >= self.min.y && cell.y < self.max.y
    }

    /// Whether `other` lies wholly inside this rectangle (an empty one always does).
    #[must_use]
    pub const fn contains_rect(self, other: Self) -> bool {
        other.is_empty()
            || (other.min.x >= self.min.x
                && other.min.y >= self.min.y
                && other.max.x <= self.max.x
                && other.max.y <= self.max.y)
    }

    /// The overlap of two rectangles (possibly empty).
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        Self {
            min: TileCoord::new(self.min.x.max(other.min.x), self.min.y.max(other.min.y)),
            max: TileCoord::new(self.max.x.min(other.max.x), self.max.y.min(other.max.y)),
        }
    }

    /// The smallest rectangle containing both (an empty side is ignored).
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            min: TileCoord::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: TileCoord::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    /// The rectangle grown by `cells` on every side, clamped to the `i32` range.
    #[must_use]
    pub const fn expand(self, cells: i32) -> Self {
        Self::from_wide(
            self.min.x as i64 - cells as i64,
            self.min.y as i64 - cells as i64,
            self.max.x as i64 + cells as i64,
            self.max.y as i64 + cells as i64,
        )
    }

    /// Every cell inside, row-major.
    pub fn cells(self) -> impl Iterator<Item = TileCoord> {
        let (x0, x1) = (self.min.x, self.max.x);
        (self.min.y..self.max.y).flat_map(move |y| (x0..x1).map(move |x| TileCoord::new(x, y)))
    }

    /// The chunks this rectangle touches, row-major.
    pub fn chunks(self) -> impl Iterator<Item = ChunkCoord> {
        let empty = self.is_empty();
        let a = self.min.chunk();
        let b = TileCoord::new(self.max.x.wrapping_sub(1), self.max.y.wrapping_sub(1)).chunk();
        let (y0, y1) = if empty { (1, 0) } else { (a.y, b.y) };
        (y0..=y1).flat_map(move |y| (a.x..=b.x).map(move |x| ChunkCoord::new(x, y)))
    }

    pub(crate) const fn write_digest(self, d: &mut Digest) {
        d.write_i32(self.min.x);
        d.write_i32(self.min.y);
        d.write_i32(self.max.x);
        d.write_i32(self.max.y);
    }
}

/// The eight directions of a square-lattice grid, in tile space (North is towards row 0).
///
/// On an isometric diamond grid these are the tile-space axes, which run diagonally on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    /// `(0, -1)`.
    North,
    /// `(1, -1)`.
    NorthEast,
    /// `(1, 0)`.
    East,
    /// `(1, 1)`.
    SouthEast,
    /// `(0, 1)`.
    South,
    /// `(-1, 1)`.
    SouthWest,
    /// `(-1, 0)`.
    West,
    /// `(-1, -1)`.
    NorthWest,
}

impl Direction {
    /// All eight, clockwise from North. A direction's index in this array is its peering-bit index.
    pub const ALL: [Self; 8] = [
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
        Self::NorthWest,
    ];

    /// The four sides, clockwise from North.
    pub const SIDES: [Self; 4] = [Self::North, Self::East, Self::South, Self::West];

    /// The four corners, clockwise from North-East.
    pub const CORNERS: [Self; 4] = [
        Self::NorthEast,
        Self::SouthEast,
        Self::SouthWest,
        Self::NorthWest,
    ];

    /// The cell step this direction makes.
    #[must_use]
    pub const fn delta(self) -> (i32, i32) {
        match self {
            Self::North => (0, -1),
            Self::NorthEast => (1, -1),
            Self::East => (1, 0),
            Self::SouthEast => (1, 1),
            Self::South => (0, 1),
            Self::SouthWest => (-1, 1),
            Self::West => (-1, 0),
            Self::NorthWest => (-1, -1),
        }
    }

    /// Index in [`Direction::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The direction pointing the other way.
    #[must_use]
    pub const fn opposite(self) -> Self {
        Self::ALL[(self as usize + 4) % 8]
    }

    /// Whether this is one of the four sides (not a corner).
    #[must_use]
    pub const fn is_side(self) -> bool {
        (self as usize).is_multiple_of(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_of_negative_cells_floors() {
        assert_eq!(TileCoord::new(-1, -1).chunk(), ChunkCoord::new(-1, -1));
        assert_eq!(TileCoord::new(-32, 31).chunk(), ChunkCoord::new(-1, 0));
        assert_eq!(TileCoord::new(-33, 32).chunk(), ChunkCoord::new(-2, 1));
        assert_eq!(TileCoord::new(-1, 0).index_in_chunk(), 31);
        assert_eq!(ChunkCoord::new(-1, 2).rect().min, TileCoord::new(-32, 64));
    }

    #[test]
    fn rect_chunks_and_cells() {
        let r = TileRect::new(TileCoord::new(-1, 0), TileCoord::new(33, 2));
        let chunks: Vec<_> = r.chunks().collect();
        assert_eq!(
            chunks,
            vec![
                ChunkCoord::new(-1, 0),
                ChunkCoord::new(0, 0),
                ChunkCoord::new(1, 0)
            ]
        );
        assert_eq!(r.cells().count(), 68);
        assert_eq!(TileRect::default().chunks().count(), 0);
    }
}
