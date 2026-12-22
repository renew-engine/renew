//! Grid geometry: where each cell sits in the world, and which cell a world point falls in.
//!
//! All geometry is computed in *half layout units* (twice the layout coordinate), where every
//! cell corner of every supported grid is an integer, so nothing rounds. World positions are
//! `origin + scale * layout`; the way back divides nothing: a world point is compared against
//! cell edges by cross-multiplying in 128-bit integers.

use crate::coord::{Direction, TileCoord, TileRect};
use crate::tileset::MAX_TILE_SIZE;
use core::fmt;
use renew_fixed::{Digest, Fixed, Vec2};

/// The largest scale component, in raw fixed-point bits (2^31, i.e. 32768 world units per
/// layout unit). Keeps every exact comparison inside 128 bits.
const MAX_SCALE_BITS: i64 = 1 << 31;

/// Which axis a staggered or hexagonal grid shifts every other line along.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StaggerAxis {
    /// Every other column is shifted down by half a cell.
    X,
    /// Every other row is shifted right by half a cell.
    Y,
}

/// Which lines a staggered or hexagonal grid shifts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StaggerIndex {
    /// Odd rows (or columns) are shifted.
    Odd,
    /// Even rows (or columns) are shifted.
    Even,
}

/// Which way a hexagonal grid's cells point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HexOrientation {
    /// A corner at the top: rows are staggered.
    PointyTop,
    /// A flat side at the top: columns are staggered.
    FlatTop,
}

/// How a hexagonal grid numbers its cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HexLayout {
    /// Offset coordinates: column and row, every other line shifted by half a cell.
    Offset(StaggerIndex),
    /// Axial coordinates `(q, r)`: for pointy-top cells `q` runs east and `r` south-east-ish
    /// down the rows; for flat-top cells `q` runs along columns and `r` down. Cell `(q, r)` is
    /// offset cell `(q + floor(r / 2), r)` (pointy) or `(q, r + floor(q / 2))` (flat) of the
    /// odd-shifted offset grid.
    Axial,
}

/// The shape of a grid's cells and how they are numbered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridShape {
    /// Rectangles in rows and columns.
    Orthogonal,
    /// Diamonds, with tile-space axes running diagonally (tile `(0, 0)` at the top).
    Isometric,
    /// Diamonds in zig-zag rows (or columns): every other line shifted by half a cell.
    Staggered {
        /// The shifted axis.
        axis: StaggerAxis,
        /// Which lines are shifted.
        index: StaggerIndex,
    },
    /// Hexagons.
    Hexagonal {
        /// Pointy or flat top.
        orientation: HexOrientation,
        /// Offset or axial numbering.
        layout: HexLayout,
        /// The length of the sides parallel to the stagger axis (vertical sides for pointy-top
        /// cells, horizontal for flat-top), in layout units; at most the cell height (pointy)
        /// or width (flat).
        side: i32,
    },
}

/// Why a grid was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridError {
    /// A cell size outside `1..=32768` layout units.
    InvalidTileSize {
        /// The width given.
        width: i32,
        /// The height given.
        height: i32,
    },
    /// A hexagon side length outside `0..=` the cell height (pointy) or width (flat).
    InvalidHexSide {
        /// The side length given.
        side: i32,
    },
    /// A scale component that is zero or larger than 32768 world units per layout unit.
    InvalidScale {
        /// The scale given.
        scale: Vec2,
    },
}

impl fmt::Display for GridError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTileSize { width, height } => write!(
                f,
                "cell size {width}x{height} is outside 1..={MAX_TILE_SIZE} layout units"
            ),
            Self::InvalidHexSide { side } => write!(
                f,
                "hexagon side {side} is negative or longer than the cell along the stagger axis"
            ),
            Self::InvalidScale { scale } => write!(
                f,
                "scale ({}, {}) has a zero component or one past 32768",
                scale.x, scale.y
            ),
        }
    }
}

impl core::error::Error for GridError {}

/// The neighbours of a cell: first the ones sharing a side, then the ones sharing only a corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Neighbours {
    cells: [TileCoord; 8],
    len: u8,
    sides: u8,
}

impl Neighbours {
    fn push(&mut self, c: Option<TileCoord>) {
        if let Some(c) = c {
            self.cells[usize::from(self.len)] = c;
            self.len += 1;
        }
    }

    /// Every neighbour.
    #[must_use]
    pub fn all(&self) -> &[TileCoord] {
        &self.cells[..usize::from(self.len)]
    }

    /// The neighbours sharing a side.
    #[must_use]
    pub fn sides(&self) -> &[TileCoord] {
        &self.cells[..usize::from(self.sides.min(self.len))]
    }

    /// The neighbours sharing only a corner (none on a hexagonal grid).
    #[must_use]
    pub fn corners(&self) -> &[TileCoord] {
        &self.cells[usize::from(self.sides.min(self.len))..usize::from(self.len)]
    }
}

/// A cell's outline in the world: up to six corners, counter-clockwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellPolygon {
    points: [Vec2; 6],
    len: u8,
}

impl CellPolygon {
    /// The corners, counter-clockwise in the world.
    #[must_use]
    pub fn points(&self) -> &[Vec2] {
        &self.points[..usize::from(self.len)]
    }
}

/// A cell outline in half layout units (y down), wound so the shoelace area is positive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HalfPolygon {
    pub(crate) points: [[i64; 2]; 6],
    pub(crate) len: usize,
}

impl HalfPolygon {
    pub(crate) fn points(&self) -> &[[i64; 2]] {
        &self.points[..self.len]
    }
}

/// A world point relative to the grid origin, as half layout units `nx / ax`, `ny / ay`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutPoint {
    pub(crate) nx: i128,
    pub(crate) ny: i128,
    pub(crate) ax: i128,
    pub(crate) ay: i128,
}

impl LayoutPoint {
    /// Sign of `a * x + b * y - c` for the half-unit point `(x, y)`.
    pub(crate) fn side(&self, a: i64, b: i64, c: i128) -> i32 {
        let lhs = i128::from(a) * self.nx * self.ay + i128::from(b) * self.ny * self.ax;
        let rhs = c * self.ax * self.ay;
        match lhs.cmp(&rhs) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        }
    }

    /// `floor(x / d)` for a positive half-unit divisor.
    fn floor_x(&self, d: i64) -> i64 {
        clamp_i64(self.nx.div_euclid(self.ax * i128::from(d)))
    }

    /// `floor(y / d)` for a positive half-unit divisor.
    fn floor_y(&self, d: i64) -> i64 {
        clamp_i64(self.ny.div_euclid(self.ay * i128::from(d)))
    }

    /// Whether the point lies in the closed convex polygon (positive winding).
    fn in_polygon(&self, poly: &HalfPolygon) -> bool {
        let pts = poly.points();
        let n = pts.len();
        (0..n).all(|i| {
            let p = pts[i];
            let q = pts[(i + 1) % n];
            // Inside is on the side where cross(q - p, point - p) >= 0 for positive winding.
            let ex = q[0] - p[0];
            let ey = q[1] - p[1];
            // cross = ex * (y - py) - ey * (x - px) = -ey * x + ex * y - (ex * py - ey * px)
            self.side(
                -ey,
                ex,
                i128::from(ex) * i128::from(p[1]) - i128::from(ey) * i128::from(p[0]),
            ) >= 0
        })
    }
}

fn clamp_i64(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

fn clamp_i32(v: i64) -> i32 {
    i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX })
}

/// The staggered-or-hexagonal model both those shapes reduce to (a staggered diamond grid is a
/// hexagonal grid whose straight sides have length zero).
#[derive(Clone, Copy, Debug)]
struct Hex {
    axis: StaggerAxis,
    index: StaggerIndex,
    side: i64,
    axial: bool,
}

impl Hex {
    fn shifted(self, line: i32) -> bool {
        let odd = line & 1 != 0;
        match self.index {
            StaggerIndex::Odd => odd,
            StaggerIndex::Even => !odd,
        }
    }

    /// Stored coordinates to offset coordinates of this grid's model.
    fn stored_to_offset(self, c: TileCoord) -> TileCoord {
        if !self.axial {
            return c;
        }
        match self.axis {
            StaggerAxis::Y => TileCoord::new(c.x.wrapping_add(c.y >> 1), c.y),
            StaggerAxis::X => TileCoord::new(c.x, c.y.wrapping_add(c.x >> 1)),
        }
    }

    /// Offset coordinates back to stored coordinates.
    fn offset_to_stored(self, c: TileCoord) -> TileCoord {
        if !self.axial {
            return c;
        }
        match self.axis {
            StaggerAxis::Y => TileCoord::new(c.x.wrapping_sub(c.y >> 1), c.y),
            StaggerAxis::X => TileCoord::new(c.x, c.y.wrapping_sub(c.x >> 1)),
        }
    }
}

/// A grid: the cell shape, the cell size in layout units, and where layout space sits in the
/// world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Grid {
    shape: GridShape,
    tile_width: i32,
    tile_height: i32,
    origin: Vec2,
    scale: Vec2,
}

impl Grid {
    fn checked(shape: GridShape, tile_width: i32, tile_height: i32) -> Result<Self, GridError> {
        if !(1..=MAX_TILE_SIZE).contains(&tile_width) || !(1..=MAX_TILE_SIZE).contains(&tile_height)
        {
            return Err(GridError::InvalidTileSize {
                width: tile_width,
                height: tile_height,
            });
        }
        if let GridShape::Hexagonal {
            orientation, side, ..
        } = shape
        {
            let limit = match orientation {
                HexOrientation::PointyTop => tile_height,
                HexOrientation::FlatTop => tile_width,
            };
            if !(0..=limit).contains(&side) {
                return Err(GridError::InvalidHexSide { side });
            }
        }
        Ok(Self {
            shape,
            tile_width,
            tile_height,
            origin: Vec2::ZERO,
            scale: Vec2::new(Fixed::ONE, -Fixed::ONE),
        })
    }

    /// Rectangular cells of `tile_width` x `tile_height` layout units.
    ///
    /// # Errors
    ///
    /// [`GridError::InvalidTileSize`].
    pub fn orthogonal(tile_width: i32, tile_height: i32) -> Result<Self, GridError> {
        Self::checked(GridShape::Orthogonal, tile_width, tile_height)
    }

    /// Diamond cells whose bounding box is `tile_width` x `tile_height`. Tile `(0, 0)` has its
    /// top corner at the layout origin; `+x` runs down-right and `+y` down-left.
    ///
    /// # Errors
    ///
    /// [`GridError::InvalidTileSize`].
    pub fn isometric(tile_width: i32, tile_height: i32) -> Result<Self, GridError> {
        Self::checked(GridShape::Isometric, tile_width, tile_height)
    }

    /// Diamond cells in staggered rows or columns; cell `(0, 0)`'s bounding box has its top-left
    /// at the layout origin.
    ///
    /// # Errors
    ///
    /// [`GridError::InvalidTileSize`].
    pub fn staggered(
        tile_width: i32,
        tile_height: i32,
        axis: StaggerAxis,
        index: StaggerIndex,
    ) -> Result<Self, GridError> {
        Self::checked(
            GridShape::Staggered { axis, index },
            tile_width,
            tile_height,
        )
    }

    /// Hexagonal cells with a `tile_width` x `tile_height` bounding box; cell `(0, 0)`'s bounding
    /// box has its top-left at the layout origin. A regular hexagon has `side = height / 2`
    /// (pointy) and `width ≈ 0.866 * height`.
    ///
    /// # Errors
    ///
    /// [`GridError::InvalidTileSize`] or [`GridError::InvalidHexSide`].
    pub fn hexagonal(
        tile_width: i32,
        tile_height: i32,
        side: i32,
        orientation: HexOrientation,
        layout: HexLayout,
    ) -> Result<Self, GridError> {
        Self::checked(
            GridShape::Hexagonal {
                orientation,
                layout,
                side,
            },
            tile_width,
            tile_height,
        )
    }

    /// The same grid with layout `(0, 0)` at `origin` in the world.
    #[must_use]
    pub const fn with_origin(mut self, origin: Vec2) -> Self {
        self.origin = origin;
        self
    }

    /// The same grid with one layout unit spanning `scale` world units on each axis. The
    /// default `(1, -1)` makes rows go down in a +Y-up world; a negative component mirrors.
    ///
    /// # Errors
    ///
    /// [`GridError::InvalidScale`] for a zero component or one past 32768.
    pub fn with_scale(mut self, scale: Vec2) -> Result<Self, GridError> {
        let ok = |v: Fixed| v.to_bits() != 0 && v.to_bits().unsigned_abs() <= MAX_SCALE_BITS as u64;
        if !ok(scale.x) || !ok(scale.y) {
            return Err(GridError::InvalidScale { scale });
        }
        self.scale = scale;
        Ok(self)
    }

    /// The cell shape.
    #[must_use]
    pub const fn shape(&self) -> GridShape {
        self.shape
    }

    /// Cell width in layout units.
    #[must_use]
    pub const fn tile_width(&self) -> i32 {
        self.tile_width
    }

    /// Cell height in layout units.
    #[must_use]
    pub const fn tile_height(&self) -> i32 {
        self.tile_height
    }

    /// Where layout `(0, 0)` is in the world.
    #[must_use]
    pub const fn origin(&self) -> Vec2 {
        self.origin
    }

    /// World units per layout unit, per axis.
    #[must_use]
    pub const fn scale(&self) -> Vec2 {
        self.scale
    }

    /// Whether the cells sit on a lattice that a linear map takes to tile space (orthogonal and
    /// isometric): rectangles of cells are then parallelograms in the world.
    #[must_use]
    pub const fn is_lattice(&self) -> bool {
        matches!(self.shape, GridShape::Orthogonal | GridShape::Isometric)
    }

    /// The grid whose cells are this grid's chunks, on lattice grids: the same lattice with
    /// cells `CHUNK_SIZE` times larger, so coarse cell `(cx, cy)` is exactly chunk `(cx, cy)`.
    pub(crate) fn chunk_grid(&self) -> Option<Self> {
        if !self.is_lattice() {
            return None;
        }
        Some(Self {
            tile_width: self.tile_width.checked_mul(crate::CHUNK_SIZE)?,
            tile_height: self.tile_height.checked_mul(crate::CHUNK_SIZE)?,
            ..*self
        })
    }

    /// Whether the world mapping mirrors (turns layout winding around).
    pub(crate) fn mirrors(&self) -> bool {
        (self.scale.x.to_bits() < 0) != (self.scale.y.to_bits() < 0)
    }

    fn hex(&self) -> Option<Hex> {
        match self.shape {
            GridShape::Staggered { axis, index } => Some(Hex {
                axis,
                index,
                side: 0,
                axial: false,
            }),
            GridShape::Hexagonal {
                orientation,
                layout,
                side,
            } => {
                let axis = match orientation {
                    HexOrientation::PointyTop => StaggerAxis::Y,
                    HexOrientation::FlatTop => StaggerAxis::X,
                };
                let (index, axial) = match layout {
                    HexLayout::Offset(i) => (i, false),
                    HexLayout::Axial => (StaggerIndex::Odd, true),
                };
                Some(Hex {
                    axis,
                    index,
                    side: i64::from(side),
                    axial,
                })
            }
            GridShape::Orthogonal | GridShape::Isometric => None,
        }
    }

    /// The top-left of a cell's bounding box, in half layout units.
    pub(crate) fn cell_box_half(&self, cell: TileCoord) -> [i64; 2] {
        let (w, h) = (i64::from(self.tile_width), i64::from(self.tile_height));
        let (x, y) = (i64::from(cell.x), i64::from(cell.y));
        match self.hex() {
            None => match self.shape {
                GridShape::Isometric => [(x - y) * w - w, (x + y) * h],
                _ => [2 * x * w, 2 * y * h],
            },
            Some(hex) => {
                let o = hex.stored_to_offset(cell);
                let (ox, oy) = (i64::from(o.x), i64::from(o.y));
                match hex.axis {
                    StaggerAxis::Y => {
                        let shift = if hex.shifted(o.y) { w } else { 0 };
                        [2 * ox * w + shift, oy * (h + hex.side)]
                    }
                    StaggerAxis::X => {
                        let shift = if hex.shifted(o.x) { h } else { 0 };
                        [ox * (w + hex.side), 2 * oy * h + shift]
                    }
                }
            }
        }
    }

    /// The cell's centre, in half layout units.
    pub(crate) fn center_half(&self, cell: TileCoord) -> [i64; 2] {
        let b = self.cell_box_half(cell);
        [
            b[0] + i64::from(self.tile_width),
            b[1] + i64::from(self.tile_height),
        ]
    }

    /// The cell's outline in half layout units, positive winding.
    pub(crate) fn polygon_half(&self, cell: TileCoord) -> HalfPolygon {
        let (w, h) = (i64::from(self.tile_width), i64::from(self.tile_height));
        let [bx, by] = self.cell_box_half(cell);
        let mut out = HalfPolygon {
            points: [[0; 2]; 6],
            len: 0,
        };
        let mut push = |x: i64, y: i64| {
            let p = [bx + x, by + y];
            if out.len == 0 || out.points[out.len - 1] != p {
                out.points[out.len] = p;
                out.len += 1;
            }
        };
        match self.hex() {
            None => {
                if self.shape == GridShape::Isometric {
                    push(w, 0);
                    push(2 * w, h);
                    push(w, 2 * h);
                    push(0, h);
                } else {
                    push(0, 0);
                    push(2 * w, 0);
                    push(2 * w, 2 * h);
                    push(0, 2 * h);
                }
            }
            Some(hex) => {
                let s = hex.side;
                match hex.axis {
                    StaggerAxis::Y => {
                        push(w, 0);
                        push(2 * w, h - s);
                        push(2 * w, h + s);
                        push(w, 2 * h);
                        push(0, h + s);
                        push(0, h - s);
                    }
                    StaggerAxis::X => {
                        push(w - s, 0);
                        push(w + s, 0);
                        push(2 * w, h);
                        push(w + s, 2 * h);
                        push(w - s, 2 * h);
                        push(0, h);
                    }
                }
            }
        }
        // A zero-length side leaves the last corner equal to the first.
        if out.len > 1 && out.points[out.len - 1] == out.points[0] {
            out.len -= 1;
        }
        out
    }

    /// A half-unit layout point in the world. Exact when the scale's raw bits are even or the
    /// point is on whole layout units; otherwise rounded to the nearest raw unit.
    pub(crate) fn half_to_world(&self, p: [i64; 2]) -> Vec2 {
        let conv = |o: Fixed, s: Fixed, v: i64| {
            let scaled = i128::from(s.to_bits()) * i128::from(v);
            // Divide by two, rounding half up.
            let halved = (scaled + 1).div_euclid(2);
            Fixed::from_bits(clamp_i64(i128::from(o.to_bits()) + halved))
        };
        Vec2::new(
            conv(self.origin.x, self.scale.x, p[0]),
            conv(self.origin.y, self.scale.y, p[1]),
        )
    }

    /// A world point as an exact half-unit layout point.
    pub(crate) fn world_to_half(&self, p: Vec2) -> LayoutPoint {
        let dx = i128::from(p.x.to_bits()) - i128::from(self.origin.x.to_bits());
        let dy = i128::from(p.y.to_bits()) - i128::from(self.origin.y.to_bits());
        let sx = i128::from(self.scale.x.to_bits());
        let sy = i128::from(self.scale.y.to_bits());
        LayoutPoint {
            nx: 2 * dx * sx.signum(),
            ny: 2 * dy * sy.signum(),
            ax: sx.abs(),
            ay: sy.abs(),
        }
    }

    /// The cell's centre in the world.
    #[must_use]
    pub fn tile_center(&self, cell: TileCoord) -> Vec2 {
        self.half_to_world(self.center_half(cell))
    }

    /// The cell's outline in the world, counter-clockwise.
    #[must_use]
    pub fn tile_polygon(&self, cell: TileCoord) -> CellPolygon {
        let half = self.polygon_half(cell);
        let mut out = CellPolygon {
            points: [Vec2::ZERO; 6],
            len: 0,
        };
        // Positive layout winding is counter-clockwise in the raw coordinates; a mirroring
        // world mapping turns it clockwise.
        let reverse = self.mirrors();
        for (i, slot) in out.points.iter_mut().enumerate().take(half.len) {
            let j = if reverse { half.len - 1 - i } else { i };
            *slot = self.half_to_world(half.points[j]);
        }
        out.len = u8::try_from(half.len).unwrap_or(6);
        out
    }

    /// The four world corners of a rectangle of cells on a lattice grid (orthogonal or
    /// isometric), counter-clockwise; `None` on other grids or for an empty rectangle.
    #[must_use]
    pub fn rect_polygon(&self, rect: TileRect) -> Option<[Vec2; 4]> {
        if !self.is_lattice() || rect.is_empty() {
            return None;
        }
        let (w, h) = (i64::from(self.tile_width), i64::from(self.tile_height));
        let (x0, y0) = (i64::from(rect.min.x), i64::from(rect.min.y));
        let (x1, y1) = (i64::from(rect.max.x), i64::from(rect.max.y));
        // Lattice corner (i, j) in half units.
        let corner = |i: i64, j: i64| -> [i64; 2] {
            match self.shape {
                GridShape::Isometric => [(i - j) * w, (i + j) * h],
                _ => [2 * i * w, 2 * j * h],
            }
        };
        // Positive layout winding: (x0,y0) -> (x1,y0) -> (x1,y1) -> (x0,y1).
        let half = [
            corner(x0, y0),
            corner(x1, y0),
            corner(x1, y1),
            corner(x0, y1),
        ];
        let mut out = [Vec2::ZERO; 4];
        let reverse = self.mirrors();
        for (i, slot) in out.iter_mut().enumerate() {
            let j = if reverse { 3 - i } else { i };
            *slot = self.half_to_world(half[j]);
        }
        Some(out)
    }

    /// The cell containing a world point. Exact: a point on an edge belongs to the cell further
    /// along layout +x (and +y), the same answer every time. Clamped to the `i32` range.
    #[must_use]
    pub fn world_to_tile(&self, point: Vec2) -> TileCoord {
        self.locate(&self.world_to_half(point))
    }

    /// The cell containing a half-unit layout point.
    pub(crate) fn locate(&self, p: &LayoutPoint) -> TileCoord {
        let (w, h) = (i64::from(self.tile_width), i64::from(self.tile_height));
        match self.hex() {
            None => match self.shape {
                GridShape::Isometric => {
                    // x = floor((y*w + x*h) / (2wh)), y = floor((y*w - x*h) / (2wh)).
                    let den = 2 * i128::from(w) * i128::from(h) * p.ax * p.ay;
                    let a = p.ny * i128::from(w) * p.ax + p.nx * i128::from(h) * p.ay;
                    let b = p.ny * i128::from(w) * p.ax - p.nx * i128::from(h) * p.ay;
                    TileCoord::new(
                        clamp_i32(clamp_i64(a.div_euclid(den))),
                        clamp_i32(clamp_i64(b.div_euclid(den))),
                    )
                }
                _ => TileCoord::new(clamp_i32(p.floor_x(2 * w)), clamp_i32(p.floor_y(2 * h))),
            },
            Some(hex) => self.hex_locate(hex, p),
        }
    }

    fn hex_locate(&self, hex: Hex, p: &LayoutPoint) -> TileCoord {
        let (w, h) = (i64::from(self.tile_width), i64::from(self.tile_height));
        let s = hex.side;
        // Lines (rows for axis Y, columns for X) overlap in a zig-zag band: the point is in the
        // line its band starts, or in the one before.
        let (pitch, across) = match hex.axis {
            StaggerAxis::Y => (h + s, 2 * w),
            StaggerAxis::X => (w + s, 2 * h),
        };
        let line0 = match hex.axis {
            StaggerAxis::Y => p.floor_y(pitch),
            StaggerAxis::X => p.floor_x(pitch),
        };
        let mut fallback = None;
        for line in [line0, line0 - 1] {
            let line32 = clamp_i32(line);
            let shift = if hex.shifted(line32) { across / 2 } else { 0 };
            // floor((coordinate - shift) / across) along the line.
            let pos = match hex.axis {
                StaggerAxis::Y => LayoutPoint {
                    nx: p.nx - i128::from(shift) * p.ax,
                    ..*p
                }
                .floor_x(across),
                StaggerAxis::X => LayoutPoint {
                    ny: p.ny - i128::from(shift) * p.ay,
                    ..*p
                }
                .floor_y(across),
            };
            let offset = match hex.axis {
                StaggerAxis::Y => TileCoord::new(clamp_i32(pos), line32),
                StaggerAxis::X => TileCoord::new(line32, clamp_i32(pos)),
            };
            let cell = hex.offset_to_stored(offset);
            if fallback.is_none() {
                fallback = Some(cell);
            }
            if p.in_polygon(&self.polygon_half(cell)) {
                return cell;
            }
        }
        // Only reachable for points beyond the i32 range, where clamping broke the tiling.
        fallback.unwrap_or_default()
    }

    /// The neighbours of a cell: side-sharing first (4 on orthogonal, isometric and staggered
    /// grids, 6 on hexagonal ones, clockwise from the top), then corner-sharing (4 or none).
    /// Neighbours past the `i32` range are left out.
    #[must_use]
    pub fn neighbours(&self, cell: TileCoord) -> Neighbours {
        let mut out = Neighbours {
            cells: [TileCoord::default(); 8],
            len: 0,
            sides: 0,
        };
        match self.hex() {
            None => {
                for d in Direction::SIDES {
                    out.push(cell.step(d));
                }
                out.sides = out.len;
                for d in Direction::CORNERS {
                    out.push(cell.step(d));
                }
            }
            Some(hex) => {
                let steps = hex_steps(hex, cell);
                if hex.side == 0 {
                    // Staggered diamonds: the four diagonal steps share sides, the rest corners.
                    let diagonal = match hex.axis {
                        StaggerAxis::Y => [0, 2, 3, 5],
                        StaggerAxis::X => [1, 2, 4, 5],
                    };
                    for i in diagonal {
                        out.push(steps[i]);
                    }
                    out.sides = out.len;
                    let o = hex.stored_to_offset(cell);
                    let corner = match hex.axis {
                        StaggerAxis::Y => [
                            o.offset(0, -2),
                            o.offset(1, 0),
                            o.offset(0, 2),
                            o.offset(-1, 0),
                        ],
                        StaggerAxis::X => [
                            o.offset(0, -1),
                            o.offset(2, 0),
                            o.offset(0, 1),
                            o.offset(-2, 0),
                        ],
                    };
                    for c in corner {
                        out.push(c.map(|c| hex.offset_to_stored(c)));
                    }
                } else {
                    for s in steps {
                        out.push(s);
                    }
                    out.sides = out.len;
                }
            }
        }
        out
    }

    /// Steps between two cells moving only between side-sharing neighbours.
    #[must_use]
    pub fn distance(&self, a: TileCoord, b: TileCoord) -> u64 {
        match self.hex() {
            None => {
                (i64::from(a.x) - i64::from(b.x)).unsigned_abs()
                    + (i64::from(a.y) - i64::from(b.y)).unsigned_abs()
            }
            Some(hex) if hex.side == 0 => {
                // Staggered diamonds are an isometric lattice renumbered.
                let (pa, pb) = (staggered_to_lattice(hex, a), staggered_to_lattice(hex, b));
                (pa[0] - pb[0]).unsigned_abs() + (pa[1] - pb[1]).unsigned_abs()
            }
            Some(hex) => {
                let (pa, pb) = (hex_axial(hex, a), hex_axial(hex, b));
                let dq = pa[0] - pb[0];
                let dr = pa[1] - pb[1];
                (dq.unsigned_abs() + dr.unsigned_abs() + (dq + dr).unsigned_abs()) / 2
            }
        }
    }

    /// For a hexagonal grid, the axial coordinates `(q, r)` of a cell (the identity on an axial
    /// grid); `None` on other grids.
    #[must_use]
    pub fn to_axial(&self, cell: TileCoord) -> Option<[i64; 2]> {
        if !matches!(self.shape, GridShape::Hexagonal { .. }) {
            return None;
        }
        self.axial_any(cell)
    }

    /// For a hexagonal grid, the cell with axial coordinates `(q, r)` (inverse of
    /// [`to_axial`](Self::to_axial)); `None` on other grids or past the `i32` range.
    #[must_use]
    pub fn from_axial(&self, axial: [i64; 2]) -> Option<TileCoord> {
        if !matches!(self.shape, GridShape::Hexagonal { .. }) {
            return None;
        }
        self.cell_of_axial(axial)
    }

    /// Axial coordinates on any staggered or hexagonal grid (staggered diamonds share the
    /// hexagonal neighbour structure, with sides of length zero).
    pub(crate) fn axial_any(&self, cell: TileCoord) -> Option<[i64; 2]> {
        self.hex().map(|hex| hex_axial(hex, cell))
    }

    /// Inverse of [`axial_any`](Self::axial_any).
    pub(crate) fn cell_of_axial(&self, axial: [i64; 2]) -> Option<TileCoord> {
        let hex = self.hex()?;
        let [q, r] = axial;
        let (major, minor) = match hex.axis {
            StaggerAxis::Y => (r, q),
            StaggerAxis::X => (q, r),
        };
        let term = match hex.index {
            StaggerIndex::Odd => major >> 1,
            StaggerIndex::Even => (major + 1) >> 1,
        };
        let offset_minor = i32::try_from(minor + term).ok()?;
        let major = i32::try_from(major).ok()?;
        let offset = match hex.axis {
            StaggerAxis::Y => TileCoord::new(offset_minor, major),
            StaggerAxis::X => TileCoord::new(major, offset_minor),
        };
        Some(hex.offset_to_stored(offset))
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        match self.shape {
            GridShape::Orthogonal => d.write_u8(0),
            GridShape::Isometric => d.write_u8(1),
            GridShape::Staggered { axis, index } => {
                d.write_u8(2);
                d.write_u8(axis as u8);
                d.write_u8(index as u8);
            }
            GridShape::Hexagonal {
                orientation,
                layout,
                side,
            } => {
                d.write_u8(3);
                d.write_u8(orientation as u8);
                match layout {
                    HexLayout::Offset(i) => d.write_u8(i as u8),
                    HexLayout::Axial => d.write_u8(2),
                }
                d.write_i32(side);
            }
        }
        d.write_i32(self.tile_width);
        d.write_i32(self.tile_height);
        d.write_vec2(self.origin);
        d.write_vec2(self.scale);
    }
}

/// The six side-sharing steps of a staggered or hexagonal cell, clockwise from the top, in the
/// grid's stored coordinates. For axis Y: NE, E, SE, SW, W, NW; for axis X: N, NE, SE, S, SW, NW.
fn hex_steps(hex: Hex, cell: TileCoord) -> [Option<TileCoord>; 6] {
    let o = hex.stored_to_offset(cell);
    let back = |c: Option<TileCoord>| c.map(|c| hex.offset_to_stored(c));
    match hex.axis {
        StaggerAxis::Y => {
            // A shifted row's diagonal neighbours lean right.
            let lean = i32::from(hex.shifted(o.y));
            [
                back(o.offset(lean, -1)),
                back(o.offset(1, 0)),
                back(o.offset(lean, 1)),
                back(o.offset(lean - 1, 1)),
                back(o.offset(-1, 0)),
                back(o.offset(lean - 1, -1)),
            ]
        }
        StaggerAxis::X => {
            let lean = i32::from(hex.shifted(o.x));
            [
                back(o.offset(0, -1)),
                back(o.offset(1, lean - 1)),
                back(o.offset(1, lean)),
                back(o.offset(0, 1)),
                back(o.offset(-1, lean)),
                back(o.offset(-1, lean - 1)),
            ]
        }
    }
}

/// Axial coordinates of a hexagonal cell (any numbering).
fn hex_axial(hex: Hex, cell: TileCoord) -> [i64; 2] {
    let o = hex.stored_to_offset(cell);
    let (major, minor) = match hex.axis {
        StaggerAxis::Y => (i64::from(o.y), i64::from(o.x)),
        StaggerAxis::X => (i64::from(o.x), i64::from(o.y)),
    };
    let term = match hex.index {
        StaggerIndex::Odd => major >> 1,
        StaggerIndex::Even => (major + 1) >> 1,
    };
    let q_minor = minor - term;
    match hex.axis {
        StaggerAxis::Y => [q_minor, major],
        StaggerAxis::X => [major, q_minor],
    }
}

/// Lattice coordinates of a staggered diamond cell: side-sharing neighbours differ by one step
/// on exactly one axis.
fn staggered_to_lattice(hex: Hex, cell: TileCoord) -> [i64; 2] {
    let (major, minor) = match hex.axis {
        StaggerAxis::Y => (cell.y, cell.x),
        StaggerAxis::X => (cell.x, cell.y),
    };
    // The centre in units of half a cell: u across the lines, v along the stagger axis. Side
    // neighbours differ by one in both, so (u + v) / 2 and (v - u) / 2 step one at a time; the
    // parity of u + v is the same for every cell of a grid, so flooring is consistent.
    let u = 2 * i64::from(minor) + 1 + i64::from(hex.shifted(major));
    let v = i64::from(major) + 1;
    [(u + v).div_euclid(2), (v - u).div_euclid(2)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grids() -> Vec<Grid> {
        let mut g = vec![
            Grid::orthogonal(16, 12).expect("ortho"),
            Grid::isometric(32, 16).expect("iso"),
        ];
        for axis in [StaggerAxis::X, StaggerAxis::Y] {
            for index in [StaggerIndex::Odd, StaggerIndex::Even] {
                g.push(Grid::staggered(32, 16, axis, index).expect("staggered"));
            }
        }
        for orientation in [HexOrientation::PointyTop, HexOrientation::FlatTop] {
            for layout in [
                HexLayout::Offset(StaggerIndex::Odd),
                HexLayout::Offset(StaggerIndex::Even),
                HexLayout::Axial,
            ] {
                let side = match orientation {
                    HexOrientation::PointyTop => 8,
                    HexOrientation::FlatTop => 10,
                };
                g.push(Grid::hexagonal(28, 32, side, orientation, layout).expect("hex"));
            }
        }
        g
    }

    #[test]
    fn centres_and_corners_round_trip() {
        for base in grids() {
            for grid in [
                base,
                base.with_origin(Vec2::new(Fixed::from_ratio(7, 3), Fixed::from_int(-5)))
                    .with_scale(Vec2::new(
                        Fixed::from_ratio(1, 16),
                        Fixed::from_ratio(-1, 16),
                    ))
                    .expect("scale"),
                base.with_scale(Vec2::new(Fixed::from_int(-2), Fixed::from_int(3)))
                    .expect("mirrored"),
            ] {
                for y in -5..6 {
                    for x in -5..6 {
                        let c = TileCoord::new(x, y);
                        assert_eq!(grid.world_to_tile(grid.tile_center(c)), c, "{grid:?} {c:?}");
                        // Every corner of the cell belongs to some cell whose closed outline
                        // holds it, and points just inside the corners belong to this cell.
                        let poly = grid.polygon_half(c);
                        let centre = grid.center_half(c);
                        for &q in poly.points() {
                            // A point one sixteenth of the way from the corner to the centre.
                            let inner = [q[0] * 15 + centre[0], q[1] * 15 + centre[1]];
                            let p = LayoutPoint {
                                nx: i128::from(inner[0]),
                                ny: i128::from(inner[1]),
                                ax: 16,
                                ay: 16,
                            };
                            assert_eq!(grid.locate(&p), c, "{grid:?} corner {q:?} of {c:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn neighbours_share_edges() {
        for grid in grids() {
            for y in -3..4 {
                for x in -3..4 {
                    let c = TileCoord::new(x, y);
                    let n = grid.neighbours(c);
                    let mine = grid.polygon_half(c);
                    for &s in n.sides() {
                        let theirs = grid.polygon_half(s);
                        let shared = mine
                            .points()
                            .iter()
                            .filter(|p| theirs.points().contains(p))
                            .count();
                        assert_eq!(shared, 2, "{grid:?}: {c:?} and side {s:?}");
                        assert_eq!(grid.distance(c, s), 1, "{grid:?}: {c:?} -> {s:?}");
                    }
                    for &s in n.corners() {
                        let theirs = grid.polygon_half(s);
                        let shared = mine
                            .points()
                            .iter()
                            .filter(|p| theirs.points().contains(p))
                            .count();
                        assert_eq!(shared, 1, "{grid:?}: {c:?} and corner {s:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn axial_round_trip_and_distance() {
        for grid in grids() {
            if !matches!(grid.shape(), GridShape::Hexagonal { .. }) {
                assert!(grid.to_axial(TileCoord::new(1, 1)).is_none());
                continue;
            }
            for y in -4..5 {
                for x in -4..5 {
                    let c = TileCoord::new(x, y);
                    let a = grid.to_axial(c).expect("hex");
                    assert_eq!(grid.from_axial(a), Some(c));
                }
            }
            assert_eq!(grid.distance(TileCoord::new(0, 0), TileCoord::new(3, 0)), 3);
        }
    }

    #[test]
    fn orthogonal_world_mapping_is_exact() {
        let g = Grid::orthogonal(16, 16)
            .expect("grid")
            .with_scale(Vec2::new(
                Fixed::from_ratio(1, 16),
                Fixed::from_ratio(-1, 16),
            ))
            .expect("scale");
        // Cell (2, 3) spans x in [2, 3) and y in (-4, -3] in the world.
        assert_eq!(
            g.tile_center(TileCoord::new(2, 3)),
            Vec2::new(Fixed::from_ratio(5, 2), Fixed::from_ratio(-7, 2))
        );
        assert_eq!(
            g.world_to_tile(Vec2::new(Fixed::from_int(2), Fixed::from_int(-3))),
            TileCoord::new(2, 3)
        );
        let just_left = Vec2::new(
            Fixed::from_int(2) - Fixed::EPSILON,
            Fixed::from_ratio(-7, 2),
        );
        assert_eq!(g.world_to_tile(just_left), TileCoord::new(1, 3));
        let poly = g.tile_polygon(TileCoord::new(0, 0));
        // Counter-clockwise in the world: positive signed area.
        let pts = poly.points();
        let mut area = Fixed::ZERO;
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            area += a.x * b.y - b.x * a.y;
        }
        assert!(area > Fixed::ZERO);
        let rect = g
            .rect_polygon(TileRect::new(TileCoord::new(0, 0), TileCoord::new(2, 1)))
            .expect("lattice");
        assert!(rect.contains(&Vec2::new(Fixed::ZERO, Fixed::ZERO)));
        assert!(rect.contains(&Vec2::new(
            Fixed::from_ratio(2, 1),
            Fixed::from_ratio(-1, 1)
        )));
    }
}
