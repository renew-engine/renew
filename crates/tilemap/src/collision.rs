//! Collision geometry from a tile layer: merged rectangles, closed outlines and one-sided
//! chains, built for a region or kept per chunk and rebuilt only where cells changed.
//!
//! Solid tiles (collision with no one-way side) become, as asked:
//! - **rectangles**: whole-cell solids merged into the fewest rectangles (on orthogonal and
//!   isometric grids, where a rectangle of cells is one convex shape), with partial shapes and
//!   other grids' cells as polygons of their own;
//! - **outlines**: the boundary of the union of every solid shape, as closed loops
//!   (counter-clockwise around solid, clockwise around holes) where they close inside the
//!   region, and open chains with ghost corners where they cross the region's border.
//!
//! One-way tiles never join solid geometry. As rectangles they are merged per one-way side; as
//! outlines they become one-sided chains made of the surfaces facing their one-way side only,
//! with any stretch lying against a solid tile removed. Every chain keeps solid on its left
//! (its outward normal to the right of travel), the orientation a 2D chain shape expects.

mod outline;
mod rects;

pub use rects::merge_rectangles;

use crate::coord::{ChunkCoord, TileCoord, TileRect};
use crate::grid::{Grid, GridShape};
use crate::layer::{ChunkView, LayerId, TileLayer};
use crate::map::{MapError, TileMap};
use crate::tile::Tile;
use crate::tileset::{CollisionShape, Side};
use outline::{EdgeSet, RawChain, Seg, Stretch};
use renew_fixed::{Digest, Fixed, Vec2};
use std::collections::BTreeMap;

/// Which kinds of geometry to build, from which collision layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CollisionOptions {
    /// Merged rectangles and per-tile polygons.
    pub rectangles: bool,
    /// Closed loops and one-sided chains.
    pub outlines: bool,
    /// Only tiles whose [`TileCollision::layers`](crate::TileCollision::layers) share a bit
    /// with this mask collide (every layer by default).
    pub layers: u32,
}

impl CollisionOptions {
    /// Rectangles and polygons only.
    pub const RECTANGLES: Self = Self {
        rectangles: true,
        outlines: false,
        layers: u32::MAX,
    };
    /// Loops and chains only.
    pub const OUTLINES: Self = Self {
        rectangles: false,
        outlines: true,
        layers: u32::MAX,
    };
    /// Both.
    pub const BOTH: Self = Self {
        rectangles: true,
        outlines: true,
        layers: u32::MAX,
    };

    /// The same options, limited to the collision layers in `mask`.
    #[must_use]
    pub const fn with_layers(mut self, mask: u32) -> Self {
        self.layers = mask;
        self
    }
}

/// A rectangle of whole solid cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SolidRect {
    /// The cells it covers.
    pub cells: TileRect,
    /// Its corners in the world, counter-clockwise (a parallelogram on an isometric grid).
    pub corners: [Vec2; 4],
    /// For one-way cells, the world direction their solid side faces (up for a platform).
    pub one_way: Option<Vec2>,
}

/// One tile's own collision polygon in the world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolidPolygon {
    /// The cell it belongs to.
    pub cell: TileCoord,
    /// Its corners in the world, counter-clockwise.
    pub points: Vec<Vec2>,
    /// For a one-way tile, the world direction its solid side faces.
    pub one_way: Option<Vec2>,
}

/// A closed outline in the world: counter-clockwise around solid, clockwise around a hole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loop {
    /// The corners, without repeating the first.
    pub points: Vec<Vec2>,
}

/// An open, one-sided run of outline in the world, solid on its left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    /// The corners, in order.
    pub points: Vec<Vec2>,
    /// The corner before the first, where the outline continues past this chain's start
    /// (outside the region built); `None` where the outline really ends.
    pub ghost_prev: Option<Vec2>,
    /// The corner after the last, where the outline continues past this chain's end.
    pub ghost_next: Option<Vec2>,
    /// For a one-way chain, the world direction its solid side faces; `None` for part of a
    /// solid outline.
    pub one_way: Option<Vec2>,
}

/// Collision geometry of a region.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Geometry {
    /// Merged rectangles of whole solid cells (lattice grids, rectangle mode).
    pub rects: Vec<SolidRect>,
    /// Shapes that are not whole cells of a lattice grid (rectangle mode).
    pub polygons: Vec<SolidPolygon>,
    /// Closed outlines (outline mode).
    pub loops: Vec<Loop>,
    /// Open chains: solid outlines crossing the region's border, and every one-way surface
    /// (outline mode).
    pub chains: Vec<Chain>,
}

impl Geometry {
    /// Whether nothing collides here.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
            && self.polygons.is_empty()
            && self.loops.is_empty()
            && self.chains.is_empty()
    }

    fn clear(&mut self) {
        self.rects.clear();
        self.polygons.clear();
        self.loops.clear();
        self.chains.clear();
    }

    fn write_digest(&self, d: &mut Digest) {
        let opt = |d: &mut Digest, v: Option<Vec2>| match v {
            Some(v) => {
                d.write_bool(true);
                d.write_vec2(v);
            }
            None => d.write_bool(false),
        };
        d.write_len(self.rects.len());
        for r in &self.rects {
            r.cells.write_digest(d);
            for c in r.corners {
                d.write_vec2(c);
            }
            opt(d, r.one_way);
        }
        d.write_len(self.polygons.len());
        for p in &self.polygons {
            d.write_i32(p.cell.x);
            d.write_i32(p.cell.y);
            d.write_len(p.points.len());
            for &q in &p.points {
                d.write_vec2(q);
            }
            opt(d, p.one_way);
        }
        d.write_len(self.loops.len());
        for l in &self.loops {
            d.write_len(l.points.len());
            for &q in &l.points {
                d.write_vec2(q);
            }
        }
        d.write_len(self.chains.len());
        for c in &self.chains {
            d.write_len(c.points.len());
            for &q in &c.points {
                d.write_vec2(q);
            }
            opt(d, c.ghost_prev);
            opt(d, c.ghost_next);
            opt(d, c.one_way);
        }
    }
}

/// Reusable buffers for building geometry.
#[derive(Debug, Default)]
struct Scratch {
    edges: EdgeSet,
    segs: Vec<Seg>,
    loops: Vec<Vec<[i64; 2]>>,
    chains: Vec<RawChain>,
    points: Vec<[i64; 2]>,
    rects: Vec<TileRect>,
}

/// One collision shape of a placed tile, in half layout units, positive winding.
pub(crate) fn tile_shapes(
    map: &TileMap,
    cell: TileCoord,
    tile: Tile,
    mask: u32,
    points: &mut Vec<[i64; 2]>,
    mut f: impl FnMut(&[[i64; 2]], Option<Side>, bool),
) {
    let Some(collision) = map.tile_data(tile).and_then(|d| d.collision()) else {
        return;
    };
    if collision.layers & mask == 0 {
        return;
    }
    let grid = map.grid();
    let transform = tile.transform();
    let one_way = collision.one_way.map(|s| s.transformed(transform));
    match &collision.shape {
        CollisionShape::Full => {
            let poly = grid.polygon_half(cell);
            f(poly.points(), one_way, true);
        }
        CollisionShape::Polygons(polys) => {
            let Some(set) = map.tile_set(tile.set()) else {
                return;
            };
            let (tw, th) = (i64::from(set.tile_width()), i64::from(set.tile_height()));
            let (tw2, th2) = if transform.flip_d() {
                (th, tw)
            } else {
                (tw, th)
            };
            let (w, h) = (i64::from(grid.tile_width()), i64::from(grid.tile_height()));
            let b = grid.cell_box_half(cell);
            // The tile box sits on the cell box's bottom edge: at its left on orthogonal grids,
            // centred on the others (the map editors' convention).
            let left = match grid.shape() {
                GridShape::Orthogonal => b[0],
                _ => b[0] + w - tw2,
            };
            let top = b[1] + 2 * h - 2 * th2;
            for poly in polys {
                points.clear();
                points.extend(poly.points().iter().map(|p| {
                    let q = transform.apply_wide([i64::from(p[0]), i64::from(p[1])], tw, th);
                    [left + 2 * q[0], top + 2 * q[1]]
                }));
                if transform.is_mirror() {
                    points.reverse();
                }
                f(points, one_way, false);
            }
        }
    }
}

/// The world direction of a layout side's outward normal.
pub(crate) fn world_normal(grid: &Grid, side: Side) -> Vec2 {
    let n = side.normal();
    let sx = grid.scale().x.signum();
    let sy = grid.scale().y.signum();
    Vec2::new(sx * Fixed::from_int(n[0]), sy * Fixed::from_int(n[1]))
}

pub(crate) fn to_world(grid: &Grid, points: &[[i64; 2]], reverse: bool) -> Vec<Vec2> {
    let mut out: Vec<Vec2> = points.iter().map(|&p| grid.half_to_world(p)).collect();
    if reverse {
        out.reverse();
    }
    out
}

/// Visit every cell of `rect` holding a tile, chunk by chunk.
/// The stored chunks a rectangle touches, row-major. Walks whichever is shorter: the chunk
/// coordinates of the rectangle, or the chunks the layer stores, so a huge, nearly empty region
/// costs what is stored.
fn stored_chunks(layer: &TileLayer, rect: TileRect, mut f: impl FnMut(ChunkView<'_>)) {
    if rect.is_empty() {
        return;
    }
    let first = rect.min.chunk();
    let last = TileCoord::new(rect.max.x - 1, rect.max.y - 1).chunk();
    let span = (i64::from(last.x) - i64::from(first.x) + 1)
        .saturating_mul(i64::from(last.y) - i64::from(first.y) + 1);
    if span <= i64::try_from(layer.chunk_count()).unwrap_or(i64::MAX) {
        for chunk in rect.chunks() {
            if let Some(view) = layer.chunk(chunk) {
                f(view);
            }
        }
    } else {
        for view in layer.chunks() {
            let c = view.coord();
            if (first.x..=last.x).contains(&c.x) && (first.y..=last.y).contains(&c.y) {
                f(view);
            }
        }
    }
}

/// Visit every cell of `rect` holding a tile, chunk by chunk.
fn for_cells(layer: &TileLayer, rect: TileRect, mut f: impl FnMut(TileCoord, Tile)) {
    stored_chunks(layer, rect, |view| {
        let chunk = view.coord();
        let part = rect.intersection(chunk.rect());
        let origin = chunk.origin();
        for cell in part.cells() {
            if let Some(t) = view.get(cell.x - origin.x, cell.y - origin.y) {
                f(cell, t);
            }
        }
    });
}

fn build_into(
    map: &TileMap,
    layer: &TileLayer,
    region: TileRect,
    options: CollisionOptions,
    scratch: &mut Scratch,
    out: &mut Geometry,
) {
    out.clear();
    if options.rectangles {
        build_rects(map, layer, region, options.layers, scratch, out);
    }
    if options.outlines {
        build_outlines(map, layer, region, options.layers, scratch, out);
    }
}

fn build_rects(
    map: &TileMap,
    layer: &TileLayer,
    region: TileRect,
    mask: u32,
    scratch: &mut Scratch,
    out: &mut Geometry,
) {
    let grid = map.grid();
    let mirror = grid.mirrors();
    // Which cells are whole-cell solids, by one-way side (index 0 = solid from everywhere).
    let full_kind = |cell: TileCoord| -> Option<usize> {
        let tile = layer.get(cell)?;
        let c = map.tile_data(tile)?.collision()?;
        if !c.is_full() || c.layers & mask == 0 {
            return None;
        }
        Some(
            c.one_way
                .map_or(0, |s| s.transformed(tile.transform()) as usize + 1),
        )
    };
    let lattice = grid.is_lattice();
    // Merged chunk by chunk: the work and memory follow the stored cells, not the region's
    // area, and the rectangles are the fewest within each chunk.
    let mut parts = Vec::new();
    if lattice {
        stored_chunks(layer, region, |view| {
            parts.push(region.intersection(view.coord().rect()));
        });
    }
    for part in parts {
        let mut kinds = [false; 5];
        for c in part.cells() {
            if let Some(k) = full_kind(c) {
                kinds[k] = true;
            }
        }
        for kind in (0..5).filter(|&k| kinds[k]) {
            scratch.rects.clear();
            merge_rectangles(part, |c| full_kind(c) == Some(kind), &mut scratch.rects);
            let one_way = match kind {
                1 => Some(Side::Top),
                2 => Some(Side::Right),
                3 => Some(Side::Bottom),
                4 => Some(Side::Left),
                _ => None,
            };
            for &cells in &scratch.rects {
                if let Some(corners) = grid.rect_polygon(cells) {
                    out.rects.push(SolidRect {
                        cells,
                        corners,
                        one_way: one_way.map(|s| world_normal(grid, s)),
                    });
                }
            }
        }
    }
    let points = &mut scratch.points;
    let mut polys = Vec::new();
    for_cells(layer, region, |cell, tile| {
        tile_shapes(map, cell, tile, mask, points, |pts, one_way, full| {
            if full && lattice {
                return;
            }
            polys.push(SolidPolygon {
                cell,
                points: to_world(grid, pts, mirror),
                one_way: one_way.map(|s| world_normal(grid, s)),
            });
        });
    });
    out.polygons.extend(polys);
}

fn push_raw(grid: &Grid, mirror: bool, one_way: Option<Vec2>, raw: &RawChain, out: &mut Geometry) {
    let points = to_world(grid, &raw.points, mirror);
    let (mut prev, mut next) = (
        raw.ghost_prev.map(|p| grid.half_to_world(p)),
        raw.ghost_next.map(|p| grid.half_to_world(p)),
    );
    if mirror {
        core::mem::swap(&mut prev, &mut next);
    }
    out.chains.push(Chain {
        points,
        ghost_prev: prev,
        ghost_next: next,
        one_way,
    });
}

fn build_outlines(
    map: &TileMap,
    layer: &TileLayer,
    region: TileRect,
    mask: u32,
    scratch: &mut Scratch,
    out: &mut Geometry,
) {
    let grid = map.grid();
    let mirror = grid.mirrors();
    // The ring of neighbouring cells joins in so shared edges cancel and chain ends can see the
    // corner past the border; only edges of cells inside the region are kept.
    let ring = region.expand(1);
    let mut sides_present = [false; 4];
    scratch.edges.clear();
    {
        let (edges, points) = (&mut scratch.edges, &mut scratch.points);
        for_cells(layer, ring, |cell, tile| {
            let owned = region.contains(cell);
            tile_shapes(
                map,
                cell,
                tile,
                mask,
                points,
                |pts, one_way, _| match one_way {
                    None => edges.push_polygon(pts, owned, false),
                    Some(s) => {
                        if owned {
                            sides_present[s as usize] = true;
                        }
                    }
                },
            );
        });
    }
    if !scratch.edges.is_empty() {
        scratch.segs.clear();
        scratch.edges.resolve(|_| true, &mut scratch.segs);
        scratch.loops.clear();
        scratch.chains.clear();
        outline::link(&scratch.segs, &mut scratch.loops, &mut scratch.chains);
        for l in &scratch.loops {
            out.loops.push(Loop {
                points: to_world(grid, l, mirror),
            });
        }
        for c in &scratch.chains {
            push_raw(grid, mirror, None, c, out);
        }
    }
    for side in [Side::Top, Side::Right, Side::Bottom, Side::Left] {
        if !sides_present[side as usize] {
            continue;
        }
        scratch.edges.clear();
        {
            let (edges, points) = (&mut scratch.edges, &mut scratch.points);
            for_cells(layer, ring, |cell, tile| {
                let owned = region.contains(cell);
                tile_shapes(
                    map,
                    cell,
                    tile,
                    mask,
                    points,
                    |pts, one_way, _| match one_way {
                        None => edges.push_polygon(pts, false, true),
                        Some(s) if s == side => edges.push_polygon(pts, owned, false),
                        Some(_) => {}
                    },
                );
            });
        }
        let n = side.normal();
        scratch.segs.clear();
        scratch.edges.resolve(
            |s: Stretch| {
                // Outward normal of a stretch with the interior on its left: its right side.
                let outward = [s.dir[1], -s.dir[0]];
                let facing = outward[0] * i64::from(n[0]) + outward[1] * i64::from(n[1]) > 0;
                facing && s.blocked >= 0
            },
            &mut scratch.segs,
        );
        scratch.loops.clear();
        scratch.chains.clear();
        outline::link(&scratch.segs, &mut scratch.loops, &mut scratch.chains);
        let normal = Some(world_normal(grid, side));
        for c in &scratch.chains {
            push_raw(grid, mirror, normal, c, out);
        }
        for l in &scratch.loops {
            // Facing surfaces cannot close on themselves; keep anything that did as a chain
            // returning to its start rather than lose it.
            let mut points = l.clone();
            if let Some(&first) = points.first() {
                points.push(first);
            }
            let raw = RawChain {
                points,
                ghost_prev: None,
                ghost_next: None,
            };
            push_raw(grid, mirror, normal, &raw, out);
        }
    }
}

/// Build the collision geometry of `region` of a tile layer. Outlines that leave the region
/// come out as chains with ghost corners; pass the layer's whole extent for closed loops.
/// Work and memory follow the cells stored in the region, however large it is. Rectangles are
/// merged within each chunk (the same rectangles a [`CollisionCache`] keeps); outlines run
/// across chunks.
///
/// # Errors
///
/// A bad layer.
pub fn build_geometry(
    map: &TileMap,
    layer: LayerId,
    region: TileRect,
    options: CollisionOptions,
) -> Result<Geometry, MapError> {
    let tiles = map.tile_layer(layer)?;
    let mut out = Geometry::default();
    build_into(
        map,
        tiles,
        region,
        options,
        &mut Scratch::default(),
        &mut out,
    );
    Ok(out)
}

#[derive(Debug)]
struct CachedChunk {
    stamp: [u64; 9],
    geometry: Geometry,
}

/// Collision geometry of one tile layer kept per chunk, rebuilt only where cells changed.
///
/// A chunk's geometry depends on its own cells and the ring of cells just past its border
/// (shared edges and chain ghosts reach one cell across), so a chunk is rebuilt when it changed,
/// when a neighbour's outer ring changed, or when the grid or a tile set may have changed.
#[derive(Debug)]
pub struct CollisionCache {
    layer: LayerId,
    options: CollisionOptions,
    chunks: BTreeMap<ChunkCoord, CachedChunk>,
    seen: Option<(u64, u64)>,
    scratch: Scratch,
    spare: Geometry,
    candidates: Vec<ChunkCoord>,
}

impl CollisionCache {
    /// An empty cache for `layer`; the first [`update`](Self::update) builds everything.
    #[must_use]
    pub fn new(layer: LayerId, options: CollisionOptions) -> Self {
        Self {
            layer,
            options,
            chunks: BTreeMap::new(),
            seen: None,
            scratch: Scratch::default(),
            spare: Geometry::default(),
            candidates: Vec::new(),
        }
    }

    /// The layer this cache follows.
    #[must_use]
    pub const fn layer(&self) -> LayerId {
        self.layer
    }

    /// Bring the cache up to date with the map, appending to `changed` (sorted) every chunk
    /// whose geometry was rebuilt or dropped. Costs nothing when nothing changed.
    ///
    /// # Errors
    ///
    /// A bad layer.
    pub fn update(&mut self, map: &TileMap, changed: &mut Vec<ChunkCoord>) -> Result<(), MapError> {
        let tiles = map.tile_layer(self.layer)?;
        let now = (tiles.revision(), map.shape_revision());
        if self.seen == Some(now) {
            return Ok(());
        }
        let shapes_changed = self.seen.is_none_or(|(_, s)| s != now.1);
        self.seen = Some(now);
        self.candidates.clear();
        self.candidates.extend(tiles.chunks().map(|c| c.coord()));
        self.candidates.extend(self.chunks.keys().copied());
        self.candidates.sort_unstable();
        self.candidates.dedup();
        let first_changed = changed.len();
        for &coord in &self.candidates {
            if tiles.chunk_revision(coord).is_none() {
                if self.chunks.remove(&coord).is_some() {
                    changed.push(coord);
                }
                continue;
            }
            let mut stamp = [0u64; 9];
            let mut k = 0;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let n = ChunkCoord::new(coord.x.wrapping_add(dx), coord.y.wrapping_add(dy));
                    // The chunk itself by its full revision, the neighbours by the revision of
                    // their outer ring: that is all of them this chunk's geometry reads.
                    stamp[k] = if (dx, dy) == (0, 0) {
                        tiles.chunk_revision(n)
                    } else {
                        tiles.chunk_edge_revision(n)
                    }
                    .unwrap_or(0);
                    k += 1;
                }
            }
            let entry = self.chunks.entry(coord).or_insert_with(|| CachedChunk {
                stamp: [u64::MAX; 9],
                geometry: Geometry::default(),
            });
            if !shapes_changed && entry.stamp == stamp {
                continue;
            }
            entry.stamp = stamp;
            // Build into the spare geometry (its buffers kept from earlier rebuilds), then swap
            // it in; the old geometry becomes the next spare.
            build_into(
                map,
                tiles,
                coord.rect(),
                self.options,
                &mut self.scratch,
                &mut self.spare,
            );
            if self.spare != entry.geometry {
                changed.push(coord);
            }
            core::mem::swap(&mut entry.geometry, &mut self.spare);
        }
        changed[first_changed..].sort_unstable();
        Ok(())
    }

    /// One chunk's geometry, if it has any.
    #[must_use]
    pub fn chunk(&self, coord: ChunkCoord) -> Option<&Geometry> {
        self.chunks.get(&coord).map(|c| &c.geometry)
    }

    /// Every chunk's geometry, row-major.
    pub fn chunks(&self) -> impl Iterator<Item = (ChunkCoord, &Geometry)> {
        self.chunks.iter().map(|(&k, v)| (k, &v.geometry))
    }

    /// FNV-1a over every chunk's geometry (the cache is derived from the map; this compares
    /// two caches' outputs).
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_len(self.chunks.len());
        for (k, v) in &self.chunks {
            d.write_i32(k.x);
            d.write_i32(k.y);
            v.geometry.write_digest(&mut d);
        }
        d.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::Layer;
    use crate::tileset::{Polygon, TileCollision, TileSet};

    /// A map on 16-unit cells, one world unit per cell, +Y up: cell (x, y) covers world
    /// x in [x, x + 1] and y in [-y - 1, -y]. `#` solid, `=` one-way platform, `/` slope.
    fn map_with(rows: &[&str], at: TileCoord) -> (TileMap, LayerId) {
        let mut set = TileSet::new("s", 16, 16, 4).expect("set");
        set.set_collision(1, Some(TileCollision::full()))
            .expect("solid");
        set.set_collision(2, Some(TileCollision::one_way(Side::Top)))
            .expect("platform");
        let slope = Polygon::new(&[[0, 16], [16, 0], [16, 16]]).expect("slope");
        set.set_collision(3, Some(TileCollision::polygons(vec![slope])))
            .expect("slope");
        let grid = Grid::orthogonal(16, 16)
            .expect("grid")
            .with_scale(Vec2::new(
                Fixed::from_ratio(1, 16),
                Fixed::from_ratio(-1, 16),
            ))
            .expect("scale");
        let mut map = TileMap::new(grid);
        map.add_tile_set(set).expect("set");
        let layer = map
            .add_layer(Layer::Tiles(TileLayer::new("l")))
            .expect("layer");
        for (y, row) in rows.iter().enumerate() {
            for (x, ch) in row.bytes().enumerate() {
                let id = match ch {
                    b'#' => 1,
                    b'=' => 2,
                    b'/' => 3,
                    _ => continue,
                };
                let cell = TileCoord::new(at.x + x as i32, at.y + y as i32);
                map.put(layer, cell, Tile::new(0, id)).expect("put");
            }
        }
        (map, layer)
    }

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::new(Fixed::from_int(x), Fixed::from_int(y))
    }

    fn area(points: &[Vec2]) -> Fixed {
        let mut s = Fixed::ZERO;
        for i in 0..points.len() {
            let (a, b) = (points[i], points[(i + 1) % points.len()]);
            s += a.x * b.y - b.x * a.y;
        }
        s
    }

    fn everything(map: &TileMap, layer: LayerId, options: CollisionOptions) -> Geometry {
        let bounds = map
            .tile_layer(layer)
            .expect("layer")
            .bounds()
            .expect("cells");
        build_geometry(map, layer, bounds, options).expect("geometry")
    }

    #[test]
    fn l_shape_outline_is_one_counter_clockwise_loop() {
        let (map, layer) = map_with(&["#..", "###"], TileCoord::new(0, 0));
        let g = everything(&map, layer, CollisionOptions::OUTLINES);
        assert_eq!(g.chains, []);
        assert_eq!(g.loops.len(), 1);
        let pts = &g.loops[0].points;
        assert_eq!(pts.len(), 6);
        assert!(area(pts) > Fixed::ZERO, "counter-clockwise");
        for corner in [v(0, 0), v(1, 0), v(1, -1), v(3, -1), v(3, -2), v(0, -2)] {
            assert!(pts.contains(&corner), "{corner:?} in {pts:?}");
        }
        let r = everything(&map, layer, CollisionOptions::RECTANGLES);
        assert_eq!(r.rects.len(), 2);
        assert_eq!(r.polygons.len(), 0);
        for rect in &r.rects {
            assert!(area(&rect.corners) > Fixed::ZERO);
        }
    }

    #[test]
    fn ring_has_outer_loop_and_clockwise_hole() {
        let (map, layer) = map_with(&["###", "#.#", "###"], TileCoord::new(0, 0));
        let g = everything(&map, layer, CollisionOptions::BOTH);
        assert_eq!(g.loops.len(), 2);
        let mut areas: Vec<Fixed> = g.loops.iter().map(|l| area(&l.points)).collect();
        areas.sort_unstable();
        assert_eq!(areas, vec![Fixed::from_int(-2), Fixed::from_int(18)]);
        assert_eq!(g.rects.len(), 4);
    }

    #[test]
    fn platforms_become_one_sided_top_chains() {
        let (map, layer) = map_with(&["....", "===#", "...."], TileCoord::new(0, 0));
        let g = everything(&map, layer, CollisionOptions::OUTLINES);
        // The solid cell is a closed loop of its own; the platforms' top surface is one chain,
        // running right to left so solid lies on its left and the normal points up.
        assert_eq!(g.loops.len(), 1);
        assert_eq!(g.chains.len(), 1);
        let c = &g.chains[0];
        assert_eq!(c.points, vec![v(3, -1), v(0, -1)]);
        assert_eq!(c.one_way, Some(v(0, 1)));
        assert_eq!((c.ghost_prev, c.ghost_next), (None, None));
        // A wall resting on a platform hides that stretch of its surface.
        let (map, layer) = map_with(&[".#..", "===.", "...."], TileCoord::new(0, 0));
        let g = everything(&map, layer, CollisionOptions::OUTLINES);
        let mut surfaces: Vec<Vec<Vec2>> = g
            .chains
            .iter()
            .filter(|c| c.one_way.is_some())
            .map(|c| c.points.clone())
            .collect();
        surfaces.sort_unstable_by_key(|p| p[0].x);
        assert_eq!(
            surfaces,
            vec![vec![v(1, -1), v(0, -1)], vec![v(3, -1), v(2, -1)]]
        );
    }

    #[test]
    fn slopes_join_the_solid_outline() {
        let (map, layer) = map_with(&["/#"], TileCoord::new(0, 0));
        let g = everything(&map, layer, CollisionOptions::OUTLINES);
        assert_eq!(g.loops.len(), 1);
        // The slope and the block share their full vertical edge: one quadrilateral.
        let pts = &g.loops[0].points;
        assert_eq!(pts.len(), 4, "{pts:?}");
        assert!(area(pts) > Fixed::ZERO);
        let r = everything(&map, layer, CollisionOptions::RECTANGLES);
        assert_eq!((r.rects.len(), r.polygons.len()), (1, 1));
    }

    #[test]
    fn collision_layers_pick_geometry() {
        let (mut map, layer) = map_with(&["##"], TileCoord::new(0, 0));
        let set = map.tile_set_mut(0).expect("set");
        set.set_collision(1, Some(TileCollision::full().on_layers(0b10)))
            .expect("water");
        let bounds = TileRect::from_size(TileCoord::new(0, 0), 2, 1);
        let walls = build_geometry(&map, layer, bounds, CollisionOptions::BOTH.with_layers(1))
            .expect("geometry");
        assert!(walls.is_empty());
        let water = build_geometry(&map, layer, bounds, CollisionOptions::BOTH.with_layers(2))
            .expect("geometry");
        assert_eq!((water.loops.len(), water.rects.len()), (1, 1));
    }

    #[test]
    fn chunk_chains_meet_with_ghosts() {
        // A bar crossing the border between chunks (0, 0) and (1, 0).
        let (map, layer) = map_with(&["####"], TileCoord::new(30, 5));
        let mut cache = CollisionCache::new(layer, CollisionOptions::OUTLINES);
        let mut changed = Vec::new();
        cache.update(&map, &mut changed).expect("update");
        assert_eq!(changed, vec![ChunkCoord::new(0, 0), ChunkCoord::new(1, 0)]);
        let a = cache.chunk(ChunkCoord::new(0, 0)).expect("left");
        let b = cache.chunk(ChunkCoord::new(1, 0)).expect("right");
        assert_eq!((a.loops.len(), b.loops.len()), (0, 0));
        assert_eq!((a.chains.len(), b.chains.len()), (1, 1));
        let (ca, cb) = (&a.chains[0], &b.chains[0]);
        // Each chain ends where the other starts, and its ghost lies on the other's first
        // stretch (as far as one cell past the border lets it see).
        assert_eq!(ca.points.last(), cb.points.first());
        assert_eq!(cb.points.last(), ca.points.first());
        let on = |p: Vec2, a: Vec2, b: Vec2| {
            (p.x - a.x) * (b.y - a.y) == (p.y - a.y) * (b.x - a.x)
                && (p - a).dot(b - a) > Fixed::ZERO
                && (p - b).dot(a - b) >= Fixed::ZERO
        };
        let ghost = ca.ghost_next.expect("ghost past the border");
        assert!(on(ghost, cb.points[0], cb.points[1]), "{ghost:?} on {cb:?}");
        let ghost = cb.ghost_prev.expect("ghost past the border");
        let n = ca.points.len();
        assert!(
            on(ghost, ca.points[n - 1], ca.points[n - 2]),
            "{ghost:?} on {ca:?}"
        );
    }

    #[test]
    fn cache_rebuilds_only_changed_chunks_and_matches_a_fresh_build() {
        let (mut map, layer) = map_with(&["######", "#....#", "######"], TileCoord::new(28, 28));
        let mut cache = CollisionCache::new(layer, CollisionOptions::BOTH);
        let mut changed = Vec::new();
        cache.update(&map, &mut changed).expect("update");
        assert_eq!(changed, vec![ChunkCoord::new(0, 0), ChunkCoord::new(1, 0)]);
        changed.clear();
        cache.update(&map, &mut changed).expect("nothing to do");
        assert_eq!(changed, []);
        // An edit deep inside chunk (2, 2) leaves every other chunk's geometry alone.
        map.put(layer, TileCoord::new(70, 70), Tile::new(0, 1))
            .expect("put");
        cache.update(&map, &mut changed).expect("update");
        assert_eq!(changed, vec![ChunkCoord::new(2, 2)]);
        // Edits next to a border, removals and a whole chunk emptied: the incremental cache
        // still equals one built from scratch.
        map.put(layer, TileCoord::new(32, 29), Tile::new(0, 1))
            .expect("put");
        map.put(layer, TileCoord::new(31, 28), None).expect("clear");
        map.put(layer, TileCoord::new(70, 70), None).expect("clear");
        changed.clear();
        cache.update(&map, &mut changed).expect("update");
        assert!(changed.contains(&ChunkCoord::new(2, 2)));
        let mut fresh = CollisionCache::new(layer, CollisionOptions::BOTH);
        fresh.update(&map, &mut Vec::new()).expect("fresh");
        assert_eq!(cache.digest(), fresh.digest());
    }
}
