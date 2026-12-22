//! Layers: chunked tile layers, object layers and image layers.

use crate::coord::{CHUNK_AREA, CHUNK_SIZE, ChunkCoord, TileCoord, TileRect};
use crate::property::Properties;
use crate::tile::{Tile, cell_bits};
use renew_fixed::{Angle, Digest, Fixed, Vec2};
use std::collections::{BTreeMap, BTreeSet};

/// A layer's index in its map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u32);

/// What every layer carries besides its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerInfo {
    /// The layer's name.
    pub name: String,
    /// The layer's class name.
    pub class: String,
    /// Whether it is drawn.
    pub visible: bool,
    /// Opacity in `[0, 1]`.
    pub opacity: Fixed,
    /// Drawing offset, in layout units.
    pub offset: Vec2,
    /// Parallax factor (one moves with the camera).
    pub parallax: Vec2,
    /// Tint as straight sRGB bytes, red first (opaque white leaves colours alone).
    pub tint: [u8; 4],
    /// Custom properties.
    pub properties: Properties,
}

impl LayerInfo {
    /// A visible, opaque, unshifted layer called `name`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            class: String::new(),
            visible: true,
            opacity: Fixed::ONE,
            offset: Vec2::ZERO,
            parallax: Vec2::new(Fixed::ONE, Fixed::ONE),
            tint: [255; 4],
            properties: Properties::new(),
        }
    }

    fn write_digest(&self, d: &mut Digest) {
        d.write_str(&self.name);
        d.write_str(&self.class);
        d.write_bool(self.visible);
        d.write_fixed(self.opacity);
        d.write_vec2(self.offset);
        d.write_vec2(self.parallax);
        d.write_bytes(&self.tint);
        self.properties.write_digest(d);
    }
}

/// Below this many set cells a chunk keeps a sorted list (8 bytes a cell) instead of the full
/// 4 KiB array, so scattered tiles cost what they use.
const SPARSE_MAX: usize = 64;

/// A chunk's cells: a sorted list of the set ones while there are few, the whole array after.
/// Two chunks holding the same cells are equal whichever form each is in.
#[derive(Clone, Debug)]
pub(crate) enum Cells {
    /// `(index, tile)` pairs, sorted by row-major index.
    Sparse(Vec<(u16, Tile)>),
    /// Every cell, row-major.
    Dense(Box<[Option<Tile>]>),
}

impl PartialEq for Cells {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for Cells {}

impl Cells {
    fn get(&self, index: usize) -> Option<Tile> {
        match self {
            Self::Sparse(v) => v
                .binary_search_by_key(&(index as u16), |e| e.0)
                .ok()
                .map(|i| v[i].1),
            Self::Dense(d) => d.get(index).copied().flatten(),
        }
    }

    /// Set one cell; `count` is the number set after the change, used to pick the form.
    fn set(&mut self, index: usize, tile: Option<Tile>, count: u32) {
        match self {
            Self::Sparse(v) => {
                let at = v.binary_search_by_key(&(index as u16), |e| e.0);
                match (at, tile) {
                    (Ok(i), Some(t)) => v[i].1 = t,
                    (Ok(i), None) => {
                        v.remove(i);
                    }
                    (Err(i), Some(t)) => v.insert(i, (index as u16, t)),
                    (Err(_), None) => {}
                }
                if v.len() > SPARSE_MAX {
                    let mut dense = vec![None; CHUNK_AREA].into_boxed_slice();
                    for &(i, t) in v.iter() {
                        dense[usize::from(i)] = Some(t);
                    }
                    *self = Self::Dense(dense);
                }
            }
            Self::Dense(d) => {
                if let Some(c) = d.get_mut(index) {
                    *c = tile;
                }
                // Back to a list once it is well below the switch, so a cell toggled at the
                // threshold does not flip the form back and forth.
                if (count as usize) < SPARSE_MAX / 4 {
                    let list = d
                        .iter()
                        .enumerate()
                        .filter_map(|(i, t)| t.map(|t| (i as u16, t)))
                        .collect();
                    *self = Self::Sparse(list);
                }
            }
        }
    }

    /// The set cells in row-major order.
    fn iter(&self) -> impl Iterator<Item = (usize, Tile)> + '_ {
        let (sparse, dense) = match self {
            Self::Sparse(v) => (Some(v.iter().map(|&(i, t)| (usize::from(i), t))), None),
            Self::Dense(d) => (
                None,
                Some(d.iter().enumerate().filter_map(|(i, t)| t.map(|t| (i, t)))),
            ),
        };
        sparse
            .into_iter()
            .flatten()
            .chain(dense.into_iter().flatten())
    }
}

/// One chunk of a tile layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub(crate) cells: Cells,
    pub(crate) count: u32,
    pub(crate) revision: u64,
    /// The layer revision at which a cell on the chunk's outer ring last changed (0: never).
    pub(crate) edge_revision: u64,
}

/// A read-only view of one chunk.
#[derive(Clone, Copy, Debug)]
pub struct ChunkView<'a> {
    coord: ChunkCoord,
    chunk: &'a Chunk,
}

impl<'a> ChunkView<'a> {
    /// Which chunk this is.
    #[must_use]
    pub const fn coord(&self) -> ChunkCoord {
        self.coord
    }

    /// The set cells with their tiles, row-major.
    pub fn tiles(self) -> impl Iterator<Item = (TileCoord, Tile)> + 'a {
        let origin = self.coord.origin();
        let chunk: &'a Chunk = self.chunk;
        chunk.cells.iter().map(move |(i, t)| {
            let i = i as i32;
            (
                TileCoord::new(origin.x + i % CHUNK_SIZE, origin.y + i / CHUNK_SIZE),
                t,
            )
        })
    }

    /// The cell at local `(x, y)` in `0..CHUNK_SIZE`.
    #[must_use]
    pub fn get(&self, x: i32, y: i32) -> Option<Tile> {
        if !(0..CHUNK_SIZE).contains(&x) || !(0..CHUNK_SIZE).contains(&y) {
            return None;
        }
        self.chunk.cells.get((y * CHUNK_SIZE + x) as usize)
    }

    /// How many cells are set.
    #[must_use]
    pub const fn count(&self) -> u32 {
        self.chunk.count
    }

    /// The layer revision at which this chunk last changed.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.chunk.revision
    }
}

/// Whether a cell is on the outer ring of its chunk.
fn on_chunk_edge(cell: TileCoord) -> bool {
    let (x, y) = (cell.x & (CHUNK_SIZE - 1), cell.y & (CHUNK_SIZE - 1));
    x == 0 || y == 0 || x == CHUNK_SIZE - 1 || y == CHUNK_SIZE - 1
}

/// A layer of tiles, stored in chunks that exist only where a cell is set.
///
/// Every change stamps the chunk with a new layer revision and marks it dirty, so a renderer can
/// rebuild only the chunks that changed ([`take_dirty`](Self::take_dirty)) and any number of
/// other consumers can compare revisions ([`chunk_revision`](Self::chunk_revision)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileLayer {
    /// Name, visibility and the rest.
    pub info: LayerInfo,
    chunks: BTreeMap<ChunkCoord, Chunk>,
    dirty: BTreeSet<ChunkCoord>,
    revision: u64,
    count: u64,
    /// Every chunk ever stored since the layer was last empty lies in here (it grows as chunks
    /// are created and resets when the layer empties), so queries can skip what lies outside.
    chunk_span: Option<(ChunkCoord, ChunkCoord)>,
}

impl TileLayer {
    /// An empty layer called `name`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            info: LayerInfo::new(name),
            chunks: BTreeMap::new(),
            dirty: BTreeSet::new(),
            revision: 0,
            count: 0,
            chunk_span: None,
        }
    }

    /// The tile at `cell`.
    #[must_use]
    pub fn get(&self, cell: TileCoord) -> Option<Tile> {
        self.chunks
            .get(&cell.chunk())
            .and_then(|c| c.cells.get(cell.index_in_chunk()))
    }

    /// Put `tile` at `cell` (or clear it), returning what was there. Creates the chunk on first
    /// use and drops it when its last cell is cleared.
    pub(crate) fn put(&mut self, cell: TileCoord, tile: Option<Tile>) -> Option<Tile> {
        let key = cell.chunk();
        let index = cell.index_in_chunk();
        let before = if let Some(chunk) = self.chunks.get_mut(&key) {
            {
                let before = chunk.cells.get(index);
                if before == tile {
                    return before;
                }
                match (before.is_some(), tile.is_some()) {
                    (false, true) => {
                        chunk.count += 1;
                        self.count += 1;
                    }
                    (true, false) => {
                        chunk.count -= 1;
                        self.count -= 1;
                    }
                    _ => {}
                }
                chunk.cells.set(index, tile, chunk.count);
                self.revision += 1;
                chunk.revision = self.revision;
                if on_chunk_edge(cell) {
                    chunk.edge_revision = self.revision;
                }
                if chunk.count == 0 {
                    self.chunks.remove(&key);
                    if self.count == 0 {
                        self.chunk_span = None;
                    }
                }
                before
            }
        } else {
            {
                let first = tile?;
                let cells = Cells::Sparse(vec![(index as u16, first)]);
                self.revision += 1;
                self.chunks.insert(
                    key,
                    Chunk {
                        cells,
                        count: 1,
                        revision: self.revision,
                        edge_revision: if on_chunk_edge(cell) {
                            self.revision
                        } else {
                            0
                        },
                    },
                );
                self.count += 1;
                self.chunk_span = Some(match self.chunk_span {
                    Some((lo, hi)) => (
                        ChunkCoord::new(lo.x.min(key.x), lo.y.min(key.y)),
                        ChunkCoord::new(hi.x.max(key.x), hi.y.max(key.y)),
                    ),
                    None => (key, key),
                });
                None
            }
        };
        self.dirty.insert(key);
        before
    }

    /// The number of cells set.
    #[must_use]
    pub const fn cell_count(&self) -> u64 {
        self.count
    }

    /// A rectangle holding every stored chunk's cells: the tightest one when chunks are only
    /// ever added, possibly larger after chunks were emptied. `None` for an empty layer.
    #[must_use]
    pub fn chunk_bounds(&self) -> Option<TileRect> {
        let (lo, hi) = self.chunk_span?;
        Some(lo.rect().union(hi.rect()))
    }

    /// The number of chunks stored.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// The latest revision stamped on any chunk; bumps on every change.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The revision at which a chunk last changed, or `None` if it holds no cells.
    #[must_use]
    pub fn chunk_revision(&self, chunk: ChunkCoord) -> Option<u64> {
        self.chunks.get(&chunk).map(|c| c.revision)
    }

    /// The revision at which a cell on a chunk's outer ring (the cells its neighbours see across
    /// the border) last changed: 0 if none has since the chunk was created, `None` if the chunk
    /// holds no cells. Consumers that read one cell past a chunk's border compare this for the
    /// neighbouring chunks instead of their full revision, so an edit deep inside one chunk does
    /// not disturb its neighbours.
    #[must_use]
    pub fn chunk_edge_revision(&self, chunk: ChunkCoord) -> Option<u64> {
        self.chunks.get(&chunk).map(|c| c.edge_revision)
    }

    /// One chunk, if it holds any cells.
    #[must_use]
    pub fn chunk(&self, chunk: ChunkCoord) -> Option<ChunkView<'_>> {
        self.chunks.get(&chunk).map(|c| ChunkView {
            coord: chunk,
            chunk: c,
        })
    }

    /// Every chunk holding cells, row-major.
    pub fn chunks(&self) -> impl Iterator<Item = ChunkView<'_>> {
        self.chunks
            .iter()
            .map(|(&coord, chunk)| ChunkView { coord, chunk })
    }

    /// Every set cell with its tile, chunk by chunk and row-major inside each chunk.
    pub fn cells(&self) -> impl Iterator<Item = (TileCoord, Tile)> + '_ {
        self.chunks().flat_map(ChunkView::tiles)
    }

    /// Move the chunks changed since the last call into `out` (sorted, each once) and forget
    /// them. Chunks emptied since then are reported too, so their drawing can be dropped.
    pub fn take_dirty(&mut self, out: &mut Vec<ChunkCoord>) {
        out.extend(self.dirty.iter().copied());
        self.dirty.clear();
    }

    /// Whether any chunk changed since the last [`take_dirty`](Self::take_dirty).
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// The smallest rectangle holding every set cell, or `None` for an empty layer.
    #[must_use]
    pub fn bounds(&self) -> Option<TileRect> {
        let mut out: Option<TileRect> = None;
        for (coord, chunk) in &self.chunks {
            let origin = coord.origin();
            let (mut x0, mut y0, mut x1, mut y1) = (CHUNK_SIZE, CHUNK_SIZE, -1, -1);
            for (i, _) in chunk.cells.iter() {
                let (x, y) = (i as i32 % CHUNK_SIZE, i as i32 / CHUNK_SIZE);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            if x1 < 0 {
                continue;
            }
            let r = TileRect::spanning(
                TileCoord::new(origin.x + x0, origin.y + y0),
                TileCoord::new(origin.x + x1, origin.y + y1),
            );
            out = Some(out.map_or(r, |o| o.union(r)));
        }
        out
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        // Revisions and the dirty set are bookkeeping for consumers of the layer; they never
        // change what the layer holds or how any edit behaves, so they are left out.
        self.info.write_digest(d);
        d.write_u64(self.count);
        d.write_len(self.chunks.len());
        for (coord, chunk) in &self.chunks {
            d.write_i32(coord.x);
            d.write_i32(coord.y);
            // The set cells by index: the same bytes whichever form the chunk is stored in.
            d.write_u32(chunk.count);
            for (i, t) in chunk.cells.iter() {
                d.write_u32(i as u32);
                d.write_u32(cell_bits(Some(t)));
            }
        }
    }
}

/// The shape of a map object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectShape {
    /// A rectangle `size` wide and tall from `position`.
    Rectangle,
    /// An ellipse inscribed in the rectangle.
    Ellipse,
    /// A single point at `position`.
    Point,
    /// A closed polygon, points relative to `position`.
    Polygon(Vec<Vec2>),
    /// An open polyline, points relative to `position`.
    Polyline(Vec<Vec2>),
    /// A tile drawn as an object, `size` wide and tall.
    Tile(Tile),
    /// Text.
    Text(String),
}

/// An object placed on a map: a spawn point, a trigger area, a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapObject {
    /// Unique id in the map (0 means unassigned).
    pub id: u32,
    /// The object's name.
    pub name: String,
    /// Its class (type) name.
    pub class: String,
    /// Position in layout units (y down), as the source editor placed it.
    pub position: Vec2,
    /// Width and height in layout units.
    pub size: Vec2,
    /// Clockwise rotation as seen on screen, about `position`.
    pub rotation: Angle,
    /// Whether it is shown.
    pub visible: bool,
    /// Its shape.
    pub shape: ObjectShape,
    /// Custom properties.
    pub properties: Properties,
}

impl MapObject {
    /// A visible, unrotated point object.
    #[must_use]
    pub fn new(name: &str, position: Vec2) -> Self {
        Self {
            id: 0,
            name: name.to_owned(),
            class: String::new(),
            position,
            size: Vec2::ZERO,
            rotation: Angle::ZERO,
            visible: true,
            shape: ObjectShape::Point,
            properties: Properties::new(),
        }
    }

    fn write_digest(&self, d: &mut Digest) {
        d.write_u32(self.id);
        d.write_str(&self.name);
        d.write_str(&self.class);
        d.write_vec2(self.position);
        d.write_vec2(self.size);
        d.write_angle(self.rotation);
        d.write_bool(self.visible);
        match &self.shape {
            ObjectShape::Rectangle => d.write_u8(0),
            ObjectShape::Ellipse => d.write_u8(1),
            ObjectShape::Point => d.write_u8(2),
            ObjectShape::Polygon(p) | ObjectShape::Polyline(p) => {
                d.write_u8(if matches!(self.shape, ObjectShape::Polygon(_)) {
                    3
                } else {
                    4
                });
                d.write_len(p.len());
                for &v in p {
                    d.write_vec2(v);
                }
            }
            ObjectShape::Tile(t) => {
                d.write_u8(5);
                d.write_u32(t.to_bits());
            }
            ObjectShape::Text(s) => {
                d.write_u8(6);
                d.write_str(s);
            }
        }
        self.properties.write_digest(d);
    }
}

/// A layer of objects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectLayer {
    /// Name, visibility and the rest.
    pub info: LayerInfo,
    /// The colour editors show the objects in.
    pub color: [u8; 4],
    /// The objects, in drawing order.
    pub objects: Vec<MapObject>,
}

impl ObjectLayer {
    /// An empty object layer called `name`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            info: LayerInfo::new(name),
            color: [160, 160, 164, 255],
            objects: Vec::new(),
        }
    }

    /// The object with id `id`.
    #[must_use]
    pub fn object(&self, id: u32) -> Option<&MapObject> {
        self.objects.iter().find(|o| o.id == id)
    }

    /// The objects of class `class`, in drawing order.
    pub fn of_class<'a>(&'a self, class: &'a str) -> impl Iterator<Item = &'a MapObject> + 'a {
        self.objects.iter().filter(move |o| o.class == class)
    }
}

/// A layer showing one image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageLayer {
    /// Name, visibility and the rest.
    pub info: LayerInfo,
    /// The image path, as written in the source document.
    pub image: String,
    /// Whether the image repeats across the map horizontally.
    pub repeat_x: bool,
    /// Whether it repeats vertically.
    pub repeat_y: bool,
}

impl ImageLayer {
    /// An image layer called `name` showing `image`.
    #[must_use]
    pub fn new(name: &str, image: &str) -> Self {
        Self {
            info: LayerInfo::new(name),
            image: image.to_owned(),
            repeat_x: false,
            repeat_y: false,
        }
    }
}

/// One layer of a map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layer {
    /// Tiles in cells.
    Tiles(TileLayer),
    /// Free-standing objects.
    Objects(ObjectLayer),
    /// One image.
    Image(ImageLayer),
}

impl Layer {
    /// Name, visibility and the rest.
    #[must_use]
    pub const fn info(&self) -> &LayerInfo {
        match self {
            Self::Tiles(l) => &l.info,
            Self::Objects(l) => &l.info,
            Self::Image(l) => &l.info,
        }
    }

    /// Name, visibility and the rest, to change.
    pub const fn info_mut(&mut self) -> &mut LayerInfo {
        match self {
            Self::Tiles(l) => &mut l.info,
            Self::Objects(l) => &mut l.info,
            Self::Image(l) => &mut l.info,
        }
    }

    /// The layer's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.info().name
    }

    /// The tile layer, if this is one.
    #[must_use]
    pub const fn as_tiles(&self) -> Option<&TileLayer> {
        match self {
            Self::Tiles(l) => Some(l),
            _ => None,
        }
    }

    /// The object layer, if this is one.
    #[must_use]
    pub const fn as_objects(&self) -> Option<&ObjectLayer> {
        match self {
            Self::Objects(l) => Some(l),
            _ => None,
        }
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        match self {
            Self::Tiles(l) => {
                d.write_u8(0);
                l.write_digest(d);
            }
            Self::Objects(l) => {
                d.write_u8(1);
                l.info.write_digest(d);
                d.write_bytes(&l.color);
                d.write_len(l.objects.len());
                for o in &l.objects {
                    o.write_digest(d);
                }
            }
            Self::Image(l) => {
                d.write_u8(2);
                l.info.write_digest(d);
                d.write_str(&l.image);
                d.write_bool(l.repeat_x);
                d.write_bool(l.repeat_y);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_exist_only_where_cells_are_set() {
        let mut layer = TileLayer::new("ground");
        let t = Tile::new(0, 1);
        assert_eq!(layer.put(TileCoord::new(-40, 70), t), None);
        assert_eq!(layer.put(TileCoord::new(5, 5), t), None);
        assert_eq!(layer.chunk_count(), 2);
        assert_eq!(layer.cell_count(), 2);
        assert_eq!(
            layer.bounds(),
            Some(TileRect::new(TileCoord::new(-40, 5), TileCoord::new(6, 71)))
        );
        let mut dirty = Vec::new();
        layer.take_dirty(&mut dirty);
        assert_eq!(dirty, vec![ChunkCoord::new(0, 0), ChunkCoord::new(-2, 2)]);
        let r0 = layer.chunk_revision(ChunkCoord::new(0, 0)).expect("chunk");
        assert_eq!(layer.put(TileCoord::new(5, 5), None), t);
        assert_eq!(layer.chunk_count(), 1);
        assert_eq!(layer.chunk_revision(ChunkCoord::new(0, 0)), None);
        assert!(layer.revision() > r0);
        dirty.clear();
        layer.take_dirty(&mut dirty);
        assert_eq!(dirty, vec![ChunkCoord::new(0, 0)]);
        let cells: Vec<_> = layer.cells().collect();
        assert_eq!(cells, vec![(TileCoord::new(-40, 70), t.expect("tile"))]);
    }
}

#[test]
fn sparse_and_dense_storage_compare_by_contents() {
    let Some(t) = Tile::new(0, 0) else { panic!() };
    let mut small = Cells::Sparse(Vec::new());
    let mut dense = Cells::Dense(vec![None; CHUNK_AREA].into_boxed_slice());
    small.set(0, None, 0);
    small.set(5, Some(t), 1);
    dense.set(5, Some(t), 1);
    assert_eq!(small, dense);
    assert_ne!(small, Cells::Sparse(Vec::new()));
}
