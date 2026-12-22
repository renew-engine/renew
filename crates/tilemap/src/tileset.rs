//! Tile sets: per-tile properties, collision shapes, one-way flags, animations and terrains.

use crate::property::Properties;
use crate::terrain::{TerrainSet, TileTerrain};
use crate::tile::TileTransform;
use core::fmt;
use renew_fixed::{Digest, Fixed};
use std::collections::BTreeMap;

/// The largest tile width or height, in layout units.
pub const MAX_TILE_SIZE: i32 = 1 << 15;

/// The most corners a collision polygon may have. Checking that a polygon does not cross itself
/// compares every pair of edges, so the cap bounds that work (about half a million pairs).
pub const MAX_POLYGON_POINTS: usize = 1024;

/// Why a polygon was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolygonError {
    /// More than [`MAX_POLYGON_POINTS`] points.
    TooManyPoints {
        /// Points given.
        found: usize,
    },
    /// Fewer than three distinct points.
    TooFewPoints {
        /// Distinct points given.
        found: usize,
    },
    /// The points enclose no area.
    ZeroArea,
    /// Two edges cross or touch away from their shared corner.
    SelfIntersecting {
        /// The first edge (from point `first` to the next).
        first: usize,
        /// The second edge.
        second: usize,
    },
    /// A point lies outside the tile box.
    OutsideTile {
        /// The point's index.
        index: usize,
    },
}

impl fmt::Display for PolygonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyPoints { found } => write!(
                f,
                "a polygon has at most {MAX_POLYGON_POINTS} points, found {found}"
            ),
            Self::TooFewPoints { found } => {
                write!(f, "a polygon needs three distinct points, found {found}")
            }
            Self::ZeroArea => f.write_str("the polygon encloses no area"),
            Self::SelfIntersecting { first, second } => {
                write!(f, "polygon edges {first} and {second} cross")
            }
            Self::OutsideTile { index } => write!(f, "polygon point {index} is outside the tile"),
        }
    }
}

impl core::error::Error for PolygonError {}

/// A simple polygon in integer layout units, measured from the top-left of a tile box (y down).
///
/// Consecutive duplicate points are dropped and the winding is normalised, so two polygons with
/// the same outline compare equal however they were written down.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Polygon {
    points: Vec<[i32; 2]>,
}

impl Polygon {
    /// A polygon from its corners in either winding.
    ///
    /// # Errors
    ///
    /// [`PolygonError::TooManyPoints`], [`PolygonError::TooFewPoints`],
    /// [`PolygonError::ZeroArea`] or [`PolygonError::SelfIntersecting`].
    pub fn new(points: &[[i32; 2]]) -> Result<Self, PolygonError> {
        if points.len() > MAX_POLYGON_POINTS {
            return Err(PolygonError::TooManyPoints {
                found: points.len(),
            });
        }
        let mut pts: Vec<[i32; 2]> = Vec::with_capacity(points.len());
        for &p in points {
            if pts.last() != Some(&p) {
                pts.push(p);
            }
        }
        while pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        if pts.len() < 3 {
            return Err(PolygonError::TooFewPoints { found: pts.len() });
        }
        if pts.iter().all(|&p| orient(pts[0], pts[1], p) == 0) {
            return Err(PolygonError::ZeroArea);
        }
        let n = pts.len();
        for i in 0..n {
            for j in (i + 1)..n {
                // Adjacent edges share a corner and may only meet there.
                let adjacent = j == i + 1 || (i == 0 && j == n - 1);
                let (a0, a1) = (pts[i], pts[(i + 1) % n]);
                let (b0, b1) = (pts[j], pts[(j + 1) % n]);
                if adjacent {
                    if folds_back(a0, a1, b0, b1, j == i + 1) {
                        return Err(PolygonError::SelfIntersecting {
                            first: i,
                            second: j,
                        });
                    }
                } else if segments_touch(a0, a1, b0, b1) {
                    return Err(PolygonError::SelfIntersecting {
                        first: i,
                        second: j,
                    });
                }
            }
        }
        let area = twice_area(&pts);
        if area == 0 {
            return Err(PolygonError::ZeroArea);
        }
        if area < 0 {
            pts.reverse();
        }
        // Start at the smallest corner (by row, then column) so equal outlines compare equal.
        if let Some(first) = (0..pts.len()).min_by_key(|&i| (pts[i][1], pts[i][0])) {
            pts.rotate_left(first);
        }
        Ok(Self { points: pts })
    }

    /// The axis-aligned rectangle from `(x, y)` with the given size.
    ///
    /// # Errors
    ///
    /// [`PolygonError::ZeroArea`] when either side is not positive.
    pub fn rect(x: i32, y: i32, width: i32, height: i32) -> Result<Self, PolygonError> {
        if width <= 0 || height <= 0 {
            return Err(PolygonError::ZeroArea);
        }
        Self::new(&[
            [x, y],
            [x.saturating_add(width), y],
            [x.saturating_add(width), y.saturating_add(height)],
            [x, y.saturating_add(height)],
        ])
    }

    /// The corners, wound so the shoelace area of the raw coordinates is positive.
    #[must_use]
    pub fn points(&self) -> &[[i32; 2]] {
        &self.points
    }

    /// Twice the area, in square layout units.
    #[must_use]
    pub fn twice_area(&self) -> i64 {
        twice_area(&self.points)
    }

    /// Whether every corner lies in the box `[0, width] x [0, height]`.
    #[must_use]
    pub fn fits(&self, width: i32, height: i32) -> bool {
        self.points
            .iter()
            .all(|p| (0..=width).contains(&p[0]) && (0..=height).contains(&p[1]))
    }

    fn write_digest(&self, d: &mut Digest) {
        d.write_len(self.points.len());
        for p in &self.points {
            d.write_i32(p[0]);
            d.write_i32(p[1]);
        }
    }
}

fn twice_area(pts: &[[i32; 2]]) -> i64 {
    let n = pts.len();
    let mut sum = 0i64;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += i64::from(a[0]) * i64::from(b[1]) - i64::from(b[0]) * i64::from(a[1]);
    }
    sum
}

fn orient(a: [i32; 2], b: [i32; 2], c: [i32; 2]) -> i64 {
    (i64::from(b[0]) - i64::from(a[0])) * (i64::from(c[1]) - i64::from(a[1]))
        - (i64::from(b[1]) - i64::from(a[1])) * (i64::from(c[0]) - i64::from(a[0]))
}

fn on_segment(a: [i32; 2], b: [i32; 2], p: [i32; 2]) -> bool {
    orient(a, b, p) == 0
        && p[0] >= a[0].min(b[0])
        && p[0] <= a[0].max(b[0])
        && p[1] >= a[1].min(b[1])
        && p[1] <= a[1].max(b[1])
}

/// Whether two closed segments share any point.
fn segments_touch(a0: [i32; 2], a1: [i32; 2], b0: [i32; 2], b1: [i32; 2]) -> bool {
    let d1 = orient(b0, b1, a0).signum();
    let d2 = orient(b0, b1, a1).signum();
    let d3 = orient(a0, a1, b0).signum();
    let d4 = orient(a0, a1, b1).signum();
    if d1 * d2 < 0 && d3 * d4 < 0 {
        return true;
    }
    on_segment(b0, b1, a0)
        || on_segment(b0, b1, a1)
        || on_segment(a0, a1, b0)
        || on_segment(a0, a1, b1)
}

/// Whether two edges sharing a corner overlap along a line (the outline doubles back).
fn folds_back(a0: [i32; 2], a1: [i32; 2], b0: [i32; 2], b1: [i32; 2], a_then_b: bool) -> bool {
    // a_then_b: a1 == b0, the shared corner; otherwise b1 == a0.
    let (shared, pa, pb) = if a_then_b { (a1, a0, b1) } else { (a0, a1, b0) };
    if orient(shared, pa, pb) != 0 {
        return false;
    }
    let da = [
        i64::from(pa[0]) - i64::from(shared[0]),
        i64::from(pa[1]) - i64::from(shared[1]),
    ];
    let db = [
        i64::from(pb[0]) - i64::from(shared[0]),
        i64::from(pb[1]) - i64::from(shared[1]),
    ];
    da[0] * db[0] + da[1] * db[1] > 0
}

/// A side of a tile, in its local layout space (Top is towards the top of the tile image).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    /// The top edge; the outward normal is `(0, -1)` in layout space.
    Top,
    /// The right edge; normal `(1, 0)`.
    Right,
    /// The bottom edge; normal `(0, 1)`.
    Bottom,
    /// The left edge; normal `(-1, 0)`.
    Left,
}

impl Side {
    /// The outward normal in layout space (y down).
    #[must_use]
    pub const fn normal(self) -> [i32; 2] {
        match self {
            Self::Top => [0, -1],
            Self::Right => [1, 0],
            Self::Bottom => [0, 1],
            Self::Left => [-1, 0],
        }
    }

    /// The side with this outward normal, if it is axis-aligned and of unit length.
    #[must_use]
    pub const fn from_normal(n: [i32; 2]) -> Option<Self> {
        match n {
            [0, -1] => Some(Self::Top),
            [1, 0] => Some(Self::Right),
            [0, 1] => Some(Self::Bottom),
            [-1, 0] => Some(Self::Left),
            _ => None,
        }
    }

    /// Where this side ends up once the tile is placed with `transform`.
    #[must_use]
    pub const fn transformed(self, transform: TileTransform) -> Self {
        let m = transform.matrix();
        let n = self.normal();
        let t = [
            m[0][0] * n[0] + m[0][1] * n[1],
            m[1][0] * n[0] + m[1][1] * n[1],
        ];
        match Self::from_normal(t) {
            Some(s) => s,
            None => self,
        }
    }
}

/// The shape a tile collides with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CollisionShape {
    /// The whole cell: a square, a diamond or a hexagon, whatever the grid's cells are.
    Full,
    /// One or more polygons in the tile box. They must not overlap each other.
    Polygons(Vec<Polygon>),
}

/// How a tile collides.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TileCollision {
    /// The solid shape.
    pub shape: CollisionShape,
    /// For a one-way tile, the side that is solid when approached from outside (a platform is
    /// `Some(Side::Top)`: things land on it from above and pass through from below). Turned with
    /// the tile's transform. `None` for a tile solid from every side.
    pub one_way: Option<Side>,
    /// The collision layers the shape is on, one bit each (default: layer 0 only). Geometry
    /// builds and collision rays pick layers with a mask, so walls, water and hazards can come
    /// out as separate geometry from one tile layer.
    pub layers: u32,
}

impl TileCollision {
    /// A whole cell, solid from every side.
    #[must_use]
    pub const fn full() -> Self {
        Self {
            shape: CollisionShape::Full,
            one_way: None,
            layers: 1,
        }
    }

    /// A whole cell, solid only when approached through `side`.
    #[must_use]
    pub const fn one_way(side: Side) -> Self {
        Self {
            shape: CollisionShape::Full,
            one_way: Some(side),
            layers: 1,
        }
    }

    /// The given polygons, solid from every side.
    #[must_use]
    pub const fn polygons(polygons: Vec<Polygon>) -> Self {
        Self {
            shape: CollisionShape::Polygons(polygons),
            one_way: None,
            layers: 1,
        }
    }

    /// The same collision on the given layers (bit mask).
    #[must_use]
    pub const fn on_layers(mut self, layers: u32) -> Self {
        self.layers = layers;
        self
    }

    /// Whether the shape is the whole cell.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self.shape, CollisionShape::Full)
    }

    fn write_digest(&self, d: &mut Digest) {
        match &self.shape {
            CollisionShape::Full => d.write_u8(0),
            CollisionShape::Polygons(p) => {
                d.write_u8(1);
                d.write_len(p.len());
                for poly in p {
                    poly.write_digest(d);
                }
            }
        }
        d.write_u8(self.one_way.map_or(0, |s| s as u8 + 1));
        d.write_u32(self.layers);
    }
}

/// One frame of an animated tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    /// The tile shown, by id in the same tile set.
    pub tile: u32,
    /// How long it shows, in ticks (at least one).
    pub ticks: u32,
}

/// A tile's animation: frames shown in order, looping.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Animation {
    frames: Vec<Frame>,
    /// Tick at which each frame ends, cumulative.
    ends: Vec<u64>,
}

impl Animation {
    /// An animation from its frames.
    ///
    /// # Errors
    ///
    /// [`TileSetError::EmptyAnimation`] for no frames, [`TileSetError::ZeroDuration`] for a
    /// frame of no ticks.
    pub fn new(frames: Vec<Frame>) -> Result<Self, TileSetError> {
        if frames.is_empty() {
            return Err(TileSetError::EmptyAnimation);
        }
        let mut ends = Vec::with_capacity(frames.len());
        let mut total = 0u64;
        for (index, f) in frames.iter().enumerate() {
            if f.ticks == 0 {
                return Err(TileSetError::ZeroDuration { frame: index });
            }
            total += u64::from(f.ticks);
            ends.push(total);
        }
        Ok(Self { frames, ends })
    }

    /// The frames, in order.
    #[must_use]
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// Ticks in one loop.
    #[must_use]
    pub fn period(&self) -> u64 {
        self.ends.last().copied().unwrap_or(1)
    }

    /// The index of the frame showing at `tick`.
    #[must_use]
    pub fn frame_index_at(&self, tick: u64) -> usize {
        let t = tick % self.period();
        self.ends.partition_point(|&end| end <= t)
    }

    /// The tile id showing at `tick`.
    #[must_use]
    pub fn tile_at(&self, tick: u64) -> u32 {
        let i = self
            .frame_index_at(tick)
            .min(self.frames.len().saturating_sub(1));
        self.frames.get(i).map_or(0, |f| f.tile)
    }
}

/// How a tile weighs on path search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavCost {
    /// Blocked when the tile's collision is solid from every side and covers the whole cell,
    /// otherwise a cost of one.
    #[default]
    Default,
    /// Never walkable.
    Blocked,
    /// Walkable at this cost multiplier (positive).
    Cost(Fixed),
}

/// Everything a tile set says about one tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileData {
    /// The tile's class (type) name.
    pub class: String,
    /// Custom properties.
    pub properties: Properties,
    /// Relative chance of being picked among equally fitting tiles when auto-tiling (default one).
    pub probability: Fixed,
    /// Path-search cost.
    pub nav: NavCost,
    /// The tile's own image, for tile sets that are a collection of images (empty otherwise).
    pub image: String,
    collision: Option<TileCollision>,
    animation: Option<Animation>,
    terrain: Option<TileTerrain>,
}

/// What a tile without data reads as.
static DEFAULT_TILE: TileData = TileData {
    class: String::new(),
    properties: Properties::new(),
    probability: Fixed::ONE,
    nav: NavCost::Default,
    image: String::new(),
    collision: None,
    animation: None,
    terrain: None,
};

impl Default for TileData {
    fn default() -> Self {
        DEFAULT_TILE.clone()
    }
}

impl TileData {
    /// How the tile collides, if it does.
    #[must_use]
    pub const fn collision(&self) -> Option<&TileCollision> {
        self.collision.as_ref()
    }

    /// The tile's animation, if it has one.
    #[must_use]
    pub const fn animation(&self) -> Option<&Animation> {
        self.animation.as_ref()
    }

    /// The tile's place in a terrain set, if it has one.
    #[must_use]
    pub const fn terrain(&self) -> Option<&TileTerrain> {
        self.terrain.as_ref()
    }

    /// Whether the tile blocks path search.
    #[must_use]
    pub fn blocks_navigation(&self) -> bool {
        match self.nav {
            NavCost::Blocked => true,
            NavCost::Cost(_) => false,
            NavCost::Default => self
                .collision
                .as_ref()
                .is_some_and(|c| c.is_full() && c.one_way.is_none()),
        }
    }

    fn write_digest(&self, d: &mut Digest) {
        d.write_str(&self.class);
        self.properties.write_digest(d);
        d.write_fixed(self.probability);
        match self.nav {
            NavCost::Default => d.write_u8(0),
            NavCost::Blocked => d.write_u8(1),
            NavCost::Cost(c) => {
                d.write_u8(2);
                d.write_fixed(c);
            }
        }
        d.write_str(&self.image);
        match &self.collision {
            Some(c) => {
                d.write_bool(true);
                c.write_digest(d);
            }
            None => d.write_bool(false),
        }
        match &self.animation {
            Some(a) => {
                d.write_len(a.frames.len());
                for f in &a.frames {
                    d.write_u32(f.tile);
                    d.write_u32(f.ticks);
                }
            }
            None => d.write_len(0),
        }
        match &self.terrain {
            Some(t) => {
                d.write_bool(true);
                t.write_digest(d);
            }
            None => d.write_bool(false),
        }
    }
}

/// Where a tile set's tiles sit in its atlas image, for renderers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Atlas {
    /// The image path, as written in the source document.
    pub image: String,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Pixels around the tiles at the image border.
    pub margin: u32,
    /// Pixels between neighbouring tiles.
    pub spacing: u32,
    /// Tiles per row.
    pub columns: u32,
}

/// Why a tile set refused something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TileSetError {
    /// A tile size not in `1..=MAX_TILE_SIZE`.
    InvalidTileSize {
        /// The width given.
        width: i32,
        /// The height given.
        height: i32,
    },
    /// More tiles than a [`Tile`](crate::Tile) can address.
    TooManyTiles {
        /// The count given.
        count: u32,
    },
    /// A tile id past the end of the set.
    UnknownTile {
        /// The id.
        id: u32,
    },
    /// A collision polygon was refused.
    Polygon {
        /// The tile.
        id: u32,
        /// Which polygon of the tile.
        index: usize,
        /// Why.
        error: PolygonError,
    },
    /// An animation with no frames.
    EmptyAnimation,
    /// An animation frame lasting no ticks.
    ZeroDuration {
        /// The frame's index.
        frame: usize,
    },
    /// An animation frame showing a tile the set does not have.
    UnknownFrameTile {
        /// The frame's index.
        frame: usize,
        /// The tile id it names.
        tile: u32,
    },
    /// A terrain set index the tile set does not have.
    UnknownTerrainSet {
        /// The index.
        set: u16,
    },
    /// A terrain value past the end of its set.
    UnknownTerrain {
        /// The terrain set.
        set: u16,
        /// The value (`n` names terrain `n - 1`).
        terrain: u8,
    },
    /// A terrain set with more than 255 terrains.
    TooManyTerrains {
        /// The count.
        count: usize,
    },
    /// A probability that is negative.
    NegativeProbability {
        /// The tile.
        id: u32,
    },
}

impl fmt::Display for TileSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTileSize { width, height } => write!(
                f,
                "tile size {width}x{height} is outside 1..={MAX_TILE_SIZE} layout units"
            ),
            Self::TooManyTiles { count } => write!(
                f,
                "{count} tiles is more than a tile can address ({})",
                u64::from(crate::Tile::MAX_ID) + 1
            ),
            Self::UnknownTile { id } => write!(f, "tile {id} is not in the tile set"),
            Self::Polygon { id, index, error } => {
                write!(f, "tile {id}, collision polygon {index}: {error}")
            }
            Self::EmptyAnimation => f.write_str("an animation needs at least one frame"),
            Self::ZeroDuration { frame } => write!(f, "animation frame {frame} lasts no ticks"),
            Self::UnknownFrameTile { frame, tile } => {
                write!(
                    f,
                    "animation frame {frame} shows tile {tile}, which is not in the set"
                )
            }
            Self::UnknownTerrainSet { set } => write!(f, "terrain set {set} does not exist"),
            Self::UnknownTerrain { set, terrain } => {
                write!(f, "terrain {terrain} is not in terrain set {set}")
            }
            Self::TooManyTerrains { count } => {
                write!(f, "{count} terrains is more than a terrain set holds (255)")
            }
            Self::NegativeProbability { id } => write!(f, "tile {id} has a negative probability"),
        }
    }
}

impl core::error::Error for TileSetError {}

/// A set of tiles sharing a size: the data every placed [`Tile`](crate::Tile) refers to.
///
/// Equality and the digest compare what the set says; the count of collision changes kept for
/// caches is left out of both.
#[derive(Clone, Debug)]
pub struct TileSet {
    /// The set's name.
    pub name: String,
    /// The set's class name.
    pub class: String,
    /// Custom properties.
    pub properties: Properties,
    /// Where the tiles are in an image, if they come from one.
    pub atlas: Option<Atlas>,
    /// Offset applied when drawing the tiles, in layout units.
    pub draw_offset: [i32; 2],
    tile_width: i32,
    tile_height: i32,
    count: u32,
    /// Only tiles carrying data are stored; the rest read as [`TileData::default`].
    tiles: BTreeMap<u32, TileData>,
    terrain_sets: Vec<TerrainSet>,
    /// Bumped by every collision change, so caches rebuild only when a shape may have moved.
    shape_revision: u64,
}

impl PartialEq for TileSet {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.class == other.class
            && self.properties == other.properties
            && self.atlas == other.atlas
            && self.draw_offset == other.draw_offset
            && self.tile_width == other.tile_width
            && self.tile_height == other.tile_height
            && self.count == other.count
            && self.tiles == other.tiles
            && self.terrain_sets == other.terrain_sets
    }
}

impl Eq for TileSet {}

impl TileSet {
    /// A set of `tile_count` tiles of `tile_width` x `tile_height` layout units, all without data.
    ///
    /// # Errors
    ///
    /// [`TileSetError::InvalidTileSize`] or [`TileSetError::TooManyTiles`].
    pub fn new(
        name: &str,
        tile_width: i32,
        tile_height: i32,
        tile_count: u32,
    ) -> Result<Self, TileSetError> {
        if !(1..=MAX_TILE_SIZE).contains(&tile_width) || !(1..=MAX_TILE_SIZE).contains(&tile_height)
        {
            return Err(TileSetError::InvalidTileSize {
                width: tile_width,
                height: tile_height,
            });
        }
        if u64::from(tile_count) > u64::from(crate::Tile::MAX_ID) + 1 {
            return Err(TileSetError::TooManyTiles { count: tile_count });
        }
        Ok(Self {
            name: name.to_owned(),
            class: String::new(),
            properties: Properties::new(),
            atlas: None,
            draw_offset: [0, 0],
            tile_width,
            tile_height,
            count: tile_count,
            tiles: BTreeMap::new(),
            terrain_sets: Vec::new(),
            shape_revision: 0,
        })
    }

    /// Tile width in layout units.
    #[must_use]
    pub const fn tile_width(&self) -> i32 {
        self.tile_width
    }

    /// Tile height in layout units.
    #[must_use]
    pub const fn tile_height(&self) -> i32 {
        self.tile_height
    }

    /// How many tiles the set has; ids run from zero to one less.
    #[must_use]
    pub fn tile_count(&self) -> u32 {
        self.count
    }

    /// Grow the set to `count` tiles (new ones without data); never shrinks.
    ///
    /// # Errors
    ///
    /// [`TileSetError::TooManyTiles`].
    pub fn grow(&mut self, count: u32) -> Result<(), TileSetError> {
        if u64::from(count) > u64::from(crate::Tile::MAX_ID) + 1 {
            return Err(TileSetError::TooManyTiles { count });
        }
        self.count = self.count.max(count);
        Ok(())
    }

    /// The data of tile `id` (the default for a tile that carries none); `None` past the end
    /// of the set.
    #[must_use]
    pub fn tile(&self, id: u32) -> Option<&TileData> {
        (id < self.count).then(|| self.tiles.get(&id).unwrap_or(&DEFAULT_TILE))
    }

    /// The data of tile `id`, to change its class, properties, probability or path cost.
    pub fn tile_mut(&mut self, id: u32) -> Option<&mut TileData> {
        (id < self.count).then(|| self.tiles.entry(id).or_default())
    }

    /// Bumps whenever a tile's collision is set, so collision caches know to rebuild.
    #[must_use]
    pub const fn shape_revision(&self) -> u64 {
        self.shape_revision
    }

    /// The tiles that carry data, by id. Tiles not listed read as [`TileData::default`].
    pub fn tiles(&self) -> impl Iterator<Item = (u32, &TileData)> {
        self.tiles.iter().map(|(&id, data)| (id, data))
    }

    fn data_mut(&mut self, id: u32) -> Result<&mut TileData, TileSetError> {
        self.tile_mut(id).ok_or(TileSetError::UnknownTile { id })
    }

    /// Give tile `id` a collision shape (or none). Polygons must fit the tile box.
    ///
    /// # Errors
    ///
    /// [`TileSetError::UnknownTile`], or [`TileSetError::Polygon`] with
    /// [`PolygonError::OutsideTile`] for a polygon reaching past the tile box.
    pub fn set_collision(
        &mut self,
        id: u32,
        collision: Option<TileCollision>,
    ) -> Result<(), TileSetError> {
        let (w, h) = (self.tile_width, self.tile_height);
        if let Some(TileCollision {
            shape: CollisionShape::Polygons(polys),
            ..
        }) = &collision
        {
            for (index, p) in polys.iter().enumerate() {
                if let Some(bad) = p
                    .points()
                    .iter()
                    .position(|q| !(0..=w).contains(&q[0]) || !(0..=h).contains(&q[1]))
                {
                    return Err(TileSetError::Polygon {
                        id,
                        index,
                        error: PolygonError::OutsideTile { index: bad },
                    });
                }
            }
        }
        self.data_mut(id)?.collision = collision;
        self.shape_revision += 1;
        Ok(())
    }

    /// Give tile `id` an animation (or none). Every frame must show a tile of this set.
    ///
    /// # Errors
    ///
    /// [`TileSetError::UnknownTile`] or [`TileSetError::UnknownFrameTile`].
    pub fn set_animation(
        &mut self,
        id: u32,
        animation: Option<Animation>,
    ) -> Result<(), TileSetError> {
        if let Some(a) = &animation
            && let Some((frame, f)) = a
                .frames
                .iter()
                .enumerate()
                .find(|(_, f)| f.tile >= self.count)
        {
            return Err(TileSetError::UnknownFrameTile {
                frame,
                tile: f.tile,
            });
        }
        self.data_mut(id)?.animation = animation;
        Ok(())
    }

    /// Give tile `id` a place in a terrain set (or none).
    ///
    /// # Errors
    ///
    /// [`TileSetError::UnknownTile`], [`TileSetError::UnknownTerrainSet`] or
    /// [`TileSetError::UnknownTerrain`].
    pub fn set_terrain(
        &mut self,
        id: u32,
        terrain: Option<TileTerrain>,
    ) -> Result<(), TileSetError> {
        if let Some(t) = &terrain {
            let set = self
                .terrain_sets
                .get(usize::from(t.set))
                .ok_or(TileSetError::UnknownTerrainSet { set: t.set })?;
            let count = set.terrains.len();
            for &v in core::iter::once(&t.center).chain(t.peering.iter()) {
                if usize::from(v) > count {
                    return Err(TileSetError::UnknownTerrain {
                        set: t.set,
                        terrain: v,
                    });
                }
            }
        }
        self.data_mut(id)?.terrain = terrain;
        Ok(())
    }

    /// Set tile `id`'s auto-tiling probability.
    ///
    /// # Errors
    ///
    /// [`TileSetError::UnknownTile`] or [`TileSetError::NegativeProbability`].
    pub fn set_probability(&mut self, id: u32, probability: Fixed) -> Result<(), TileSetError> {
        if probability < Fixed::ZERO {
            return Err(TileSetError::NegativeProbability { id });
        }
        self.data_mut(id)?.probability = probability;
        Ok(())
    }

    /// Add a terrain set, returning its index.
    ///
    /// # Errors
    ///
    /// [`TileSetError::TooManyTerrains`].
    pub fn add_terrain_set(&mut self, set: TerrainSet) -> Result<u16, TileSetError> {
        if set.terrains.len() > 255 {
            return Err(TileSetError::TooManyTerrains {
                count: set.terrains.len(),
            });
        }
        let index = u16::try_from(self.terrain_sets.len())
            .map_err(|_| TileSetError::UnknownTerrainSet { set: u16::MAX })?;
        self.terrain_sets.push(set);
        Ok(index)
    }

    /// The terrain sets.
    #[must_use]
    pub fn terrain_sets(&self) -> &[TerrainSet] {
        &self.terrain_sets
    }

    /// Terrain set `index`.
    #[must_use]
    pub fn terrain_set(&self, index: u16) -> Option<&TerrainSet> {
        self.terrain_sets.get(usize::from(index))
    }

    /// The id shown for tile `id` at `tick`: its animation frame, or `id` itself when it is not
    /// animated. `phase` shifts the animation (see [`cell_phase`]); pass zero to keep every copy
    /// of the tile in step.
    #[must_use]
    pub fn animated_id(&self, id: u32, tick: u64, phase: u64) -> u32 {
        match self.tile(id).and_then(|t| t.animation.as_ref()) {
            Some(a) => a.tile_at(tick.wrapping_add(phase)),
            None => id,
        }
    }

    /// The pixel rectangle `[x, y, width, height]` of tile `id` in the atlas image.
    #[must_use]
    pub fn atlas_rect(&self, id: u32) -> Option<[u32; 4]> {
        let atlas = self.atlas.as_ref()?;
        if id >= self.count || atlas.columns == 0 {
            return None;
        }
        let (w, h) = (
            self.tile_width.unsigned_abs(),
            self.tile_height.unsigned_abs(),
        );
        let col = id % atlas.columns;
        let row = id / atlas.columns;
        // Imported margins and spacings can be anything; an atlas whose arithmetic overflows
        // has no such tile.
        let x = col
            .checked_mul(w.checked_add(atlas.spacing)?)?
            .checked_add(atlas.margin)?;
        let y = row
            .checked_mul(h.checked_add(atlas.spacing)?)?
            .checked_add(atlas.margin)?;
        x.checked_add(w)?;
        y.checked_add(h)?;
        Some([x, y, w, h])
    }

    /// FNV-1a over everything in the set.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        self.write_digest(&mut d);
        d.finish()
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_str(&self.name);
        d.write_str(&self.class);
        self.properties.write_digest(d);
        match &self.atlas {
            Some(a) => {
                d.write_bool(true);
                d.write_str(&a.image);
                for v in [a.width, a.height, a.margin, a.spacing, a.columns] {
                    d.write_u32(v);
                }
            }
            None => d.write_bool(false),
        }
        d.write_i32(self.draw_offset[0]);
        d.write_i32(self.draw_offset[1]);
        d.write_i32(self.tile_width);
        d.write_i32(self.tile_height);
        d.write_u32(self.count);
        // Tiles stored with default data read exactly like tiles not stored, so they are left
        // out: the digest follows what the set says, not how it got there.
        for (&id, t) in &self.tiles {
            if *t != DEFAULT_TILE {
                d.write_u32(id);
                t.write_digest(d);
            }
        }
        d.write_len(self.terrain_sets.len());
        for s in &self.terrain_sets {
            s.write_digest(d);
        }
    }
}

/// A per-cell animation phase, so copies of an animated tile need not move in step: a fixed
/// scramble of the cell and a caller's seed.
#[must_use]
pub const fn cell_phase(cell: crate::TileCoord, seed: u64) -> u64 {
    let mut z = seed
        ^ ((cell.x as u32 as u64) << 32 | cell.y as u32 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_validation() {
        let sq = Polygon::new(&[[0, 0], [0, 16], [16, 16], [16, 0]]).expect("square");
        assert!(sq.twice_area() > 0);
        assert_eq!(sq, Polygon::rect(0, 0, 16, 16).expect("rect"));
        assert_eq!(
            Polygon::new(&[[0, 0], [1, 1], [2, 2]]),
            Err(PolygonError::ZeroArea)
        );
        assert_eq!(
            Polygon::new(&[[0, 0], [4, 4], [4, 0], [0, 4]]),
            Err(PolygonError::SelfIntersecting {
                first: 0,
                second: 2
            })
        );
        assert_eq!(
            Polygon::new(&[[0, 0], [0, 0], [1, 0]]),
            Err(PolygonError::TooFewPoints { found: 2 })
        );
    }

    #[test]
    fn animation_frames_by_tick() {
        let a = Animation::new(vec![
            Frame { tile: 4, ticks: 2 },
            Frame { tile: 5, ticks: 3 },
        ])
        .expect("valid");
        let shown: Vec<u32> = (0..7).map(|t| a.tile_at(t)).collect();
        assert_eq!(shown, [4, 4, 5, 5, 5, 4, 4]);
        assert_eq!(
            Animation::new(vec![Frame { tile: 0, ticks: 0 }]),
            Err(TileSetError::ZeroDuration { frame: 0 })
        );
        let mut set = TileSet::new("s", 16, 16, 6).expect("set");
        set.set_animation(1, Some(a)).expect("frames exist");
        assert_eq!(set.animated_id(1, 3, 0), 5);
        assert_eq!(set.animated_id(2, 3, 0), 2);
        let bad = Animation::new(vec![Frame { tile: 9, ticks: 1 }]).expect("valid");
        assert!(set.set_animation(1, Some(bad)).is_err());
    }

    #[test]
    fn one_way_side_follows_the_transform() {
        assert_eq!(Side::Top.transformed(TileTransform::ROTATE_90), Side::Right);
        assert_eq!(Side::Top.transformed(TileTransform::FLIP_V), Side::Bottom);
        assert_eq!(Side::Left.transformed(TileTransform::FLIP_D), Side::Top);
    }
}
