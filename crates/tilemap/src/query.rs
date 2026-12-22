//! Rays through the grid and lines of sight.
//!
//! A ray walks from cell to cell across the edges it leaves by, on every grid shape alike. Which
//! edge it leaves by is decided by exact orientation tests on the cell's corners (products of
//! up to 128-bit values, compared at 256 bits), so the walk never skips or repeats a cell. A ray
//! running exactly through a corner or along an edge is treated as shifted an infinitesimal
//! amount to its right, the same way in every cell, so the walk stays well defined. Hit
//! distances and points are then computed in fixed point.

use crate::collision::{tile_shapes, world_normal};
use crate::coord::TileCoord;
use crate::grid::Grid;
use crate::layer::{LayerId, TileLayer};
use crate::map::{MapError, TileMap};
use crate::tile::Tile;
use core::cmp::Ordering;
use renew_fixed::{Aabb2, Fixed, Ray2, Vec2};

/// The most cells one walk visits; a longer ray stops there as if it had reached its end.
pub const MAX_RAY_CELLS: u32 = 1 << 22;

/// A ray in the world: the points `origin + direction * t` for `t >= 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ray {
    /// Where it starts.
    pub origin: Vec2,
    /// Which way it goes; its length scales `t` (it need not be a unit vector).
    pub direction: Vec2,
}

impl Ray {
    /// The ray from `from` towards `to`, reaching `to` at `t = 1`.
    #[must_use]
    pub fn between(from: Vec2, to: Vec2) -> Self {
        Self {
            origin: from,
            direction: to - from,
        }
    }

    /// The point at `t`.
    #[must_use]
    pub fn at(&self, t: Fixed) -> Vec2 {
        self.origin + self.direction * t
    }
}

/// Where a ray hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RayHit {
    /// The cell hit.
    pub cell: TileCoord,
    /// Its tile.
    pub tile: Tile,
    /// The ray parameter of the hit point.
    pub t: Fixed,
    /// The hit point in the world.
    pub point: Vec2,
    /// The unit surface normal at the hit, facing the ray; zero when the ray starts inside.
    pub normal: Vec2,
}

/// `a * b` as a signed 256-bit value `(high, low)`.
fn mul_wide(a: i128, b: i128) -> (i128, u128) {
    const MASK: u128 = u64::MAX as u128;
    let negative = (a < 0) != (b < 0);
    let (ua, ub) = (a.unsigned_abs(), b.unsigned_abs());
    let (a1, a0) = (ua >> 64, ua & MASK);
    let (b1, b0) = (ub >> 64, ub & MASK);
    let (mid, carry_mid) = (a0 * b1).overflowing_add(a1 * b0);
    let (lo, carry_lo) = (a0 * b0).overflowing_add(mid << 64);
    let hi = a1 * b1 + (mid >> 64) + (u128::from(carry_mid) << 64) + u128::from(carry_lo);
    if negative {
        let lo2 = (!lo).wrapping_add(1);
        let hi2 = (!hi).wrapping_add(u128::from(lo == 0));
        (hi2 as i128, lo2)
    } else {
        (hi as i128, lo)
    }
}

/// How `a * b` compares with `c * d`, exactly.
fn cmp_products(a: i128, b: i128, c: i128, d: i128) -> Ordering {
    let (h1, l1) = mul_wide(a, b);
    let (h2, l2) = mul_wide(c, d);
    h1.cmp(&h2).then(l1.cmp(&l2))
}

fn cross(a: Vec2, b: Vec2) -> Fixed {
    a.x * b.y - a.y * b.x
}

/// Walks the cells a ray passes through.
struct Walker<'a> {
    grid: &'a Grid,
    /// Twice the origin, in raw fixed-point bits.
    o2: [i128; 2],
    /// The direction, in raw bits.
    d: [i128; 2],
    origin: Vec2,
    direction: Vec2,
}

/// One step of a walk: the cell entered, the edge crossed (half layout units, in the world
/// counter-clockwise order of the cell left) and the ray parameter there.
#[derive(Clone, Copy, Debug)]
struct Step {
    cell: TileCoord,
    a: [i64; 2],
    b: [i64; 2],
    t: Fixed,
}

impl<'a> Walker<'a> {
    fn new(grid: &'a Grid, ray: &Ray) -> Self {
        Self {
            grid,
            o2: [
                2 * i128::from(ray.origin.x.to_bits()),
                2 * i128::from(ray.origin.y.to_bits()),
            ],
            d: [
                i128::from(ray.direction.x.to_bits()),
                i128::from(ray.direction.y.to_bits()),
            ],
            origin: ray.origin,
            direction: ray.direction,
        }
    }

    /// A half-unit layout point as twice its exact world position in raw bits.
    fn world2(&self, v: [i64; 2]) -> [i128; 2] {
        let g = self.grid.origin();
        let s = self.grid.scale();
        [
            2 * i128::from(g.x.to_bits()) + i128::from(s.x.to_bits()) * i128::from(v[0]),
            2 * i128::from(g.y.to_bits()) + i128::from(s.y.to_bits()) * i128::from(v[1]),
        ]
    }

    /// Which side of the ray's line a point is on: `Greater` to the left, `Equal` on it.
    fn side(&self, v: [i64; 2]) -> Ordering {
        let w = self.world2(v);
        cmp_products(self.d[0], w[1] - self.o2[1], self.d[1], w[0] - self.o2[0])
    }

    /// Sign of the dot product of `w - from` with the direction.
    fn along(&self, w: [i128; 2], from: [i128; 2]) -> Ordering {
        cmp_products(self.d[0], w[0] - from[0], self.d[1], from[1] - w[1])
    }

    /// The cell's corners, counter-clockwise in the world, in half layout units.
    fn corners(&self, cell: TileCoord, out: &mut [[i64; 2]; 6]) -> usize {
        let poly = self.grid.polygon_half(cell);
        let n = poly.len;
        let mirror = self.grid.mirrors();
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            *slot = if mirror {
                poly.points[n - 1 - i]
            } else {
                poly.points[i]
            };
        }
        n
    }

    /// The side neighbour of `cell` sharing the edge `a`-`b`.
    fn across(&self, cell: TileCoord, a: [i64; 2], b: [i64; 2]) -> Option<TileCoord> {
        self.grid
            .neighbours(cell)
            .sides()
            .iter()
            .copied()
            .find(|&n| {
                let p = self.grid.polygon_half(n);
                p.points().contains(&a) && p.points().contains(&b)
            })
    }

    /// The edge the ray leaves `cell` by: corners right of the line before corners left of
    /// (or on) it, in counter-clockwise order.
    fn exit_edge(&self, cell: TileCoord) -> Option<([i64; 2], [i64; 2])> {
        let mut c = [[0; 2]; 6];
        let n = self.corners(cell, &mut c);
        let left: [bool; 6] = core::array::from_fn(|i| i < n && self.side(c[i]) != Ordering::Less);
        (0..n)
            .find(|&k| !left[k] && left[(k + 1) % n])
            .map(|k| (c[k], c[(k + 1) % n]))
    }

    /// The edge the ray enters `cell` by (corners left of the line before corners right of
    /// it, counter-clockwise), in the cell's own order.
    fn entry_edge(&self, cell: TileCoord) -> Option<([i64; 2], [i64; 2])> {
        let mut c = [[0; 2]; 6];
        let n = self.corners(cell, &mut c);
        let left: [bool; 6] = core::array::from_fn(|i| i < n && self.side(c[i]) != Ordering::Less);
        (0..n)
            .find(|&k| left[k] && !left[(k + 1) % n])
            .map(|k| (c[k], c[(k + 1) % n]))
    }

    /// Whether the ray, shifted the infinitesimal amount right that the walk assumes, starts
    /// inside `cell`: the origin is inside or on its outline, and where it lies on an edge's
    /// line the ray heads inwards (or runs along the edge with the cell on its right).
    fn starts_in(&self, cell: TileCoord) -> bool {
        let mut c = [[0; 2]; 6];
        let n = self.corners(cell, &mut c);
        for k in 0..n {
            let p = self.world2(c[k]);
            let q = self.world2(c[(k + 1) % n]);
            let e = [q[0] - p[0], q[1] - p[1]];
            // Counter-clockwise outline: inside is left of every edge.
            match cmp_products(e[0], self.o2[1] - p[1], e[1], self.o2[0] - p[0]) {
                Ordering::Greater => {}
                Ordering::Less => return false,
                Ordering::Equal => match cmp_products(e[0], self.d[1], e[1], self.d[0]) {
                    Ordering::Greater => {}
                    Ordering::Less => return false,
                    // Along the edge: the right shift is inside when the ray runs against
                    // the edge's direction.
                    Ordering::Equal => {
                        if cmp_products(e[0], self.d[0], e[1], -self.d[1]) != Ordering::Less {
                            return false;
                        }
                    }
                },
            }
        }
        true
    }

    /// The cell to start in: the one the shifted ray starts inside. That is the cell holding
    /// the origin unless the origin lies on an edge or corner, when it is one of the cells
    /// sharing it.
    fn start(&self) -> TileCoord {
        let cell = self.grid.world_to_tile(self.origin);
        if self.d == [0, 0] || self.starts_in(cell) {
            return cell;
        }
        self.grid
            .neighbours(cell)
            .all()
            .iter()
            .copied()
            .find(|&n| self.starts_in(n))
            .unwrap_or(cell)
    }

    /// The ray parameter where it crosses the edge `a`-`b`'s line.
    fn t_at(&self, a: [i64; 2], b: [i64; 2]) -> Option<Fixed> {
        let p = self.grid.half_to_world(a);
        let q = self.grid.half_to_world(b);
        let e = q - p;
        cross(p - self.origin, e).checked_div(cross(self.direction, e))
    }

    fn step(&self, cell: TileCoord) -> Option<Step> {
        let (a, b) = self.exit_edge(cell)?;
        let next = self.across(cell, a, b)?;
        let t = self.t_at(a, b)?;
        Some(Step {
            cell: next,
            a,
            b,
            t,
        })
    }

    /// The unit normal of the edge `a`-`b` (counter-clockwise order of the cell left), facing
    /// back into that cell, which is towards the ray's origin.
    fn entry_normal(&self, a: [i64; 2], b: [i64; 2]) -> Vec2 {
        let e = self.grid.half_to_world(b) - self.grid.half_to_world(a);
        Vec2::new(-e.y, e.x).normalize().unwrap_or(Vec2::ZERO)
    }
}

/// The cells a ray passes through up to `t = max_t`, in order, appended to `out`.
pub fn ray_cells(grid: &Grid, ray: &Ray, max_t: Fixed, out: &mut Vec<TileCoord>) {
    let walker = Walker::new(grid, ray);
    let mut cell = walker.start();
    out.push(cell);
    if ray.direction == Vec2::ZERO {
        return;
    }
    for _ in 0..MAX_RAY_CELLS {
        match walker.step(cell) {
            Some(s) if s.t <= max_t => {
                cell = s.cell;
                out.push(cell);
            }
            _ => return,
        }
    }
}

/// What skipping empty chunks found.
enum Skip {
    /// The first cell, in a chunk holding cells, the ray enters after the empty chunks.
    Resume(Step),
    /// The ray ends (passes `max_t`) before reaching a stored chunk.
    Ended,
    /// The resume cell could not be placed exactly; walk on cell by cell instead.
    Walk,
}

/// Skip the empty chunk holding `cell`, and any empty chunks after it, in one coarse step each.
fn skip_empty(
    walker: &Walker<'_>,
    coarse: &Walker<'_>,
    tiles: &TileLayer,
    cell: TileCoord,
    max_t: Fixed,
    max_cells: u32,
) -> Skip {
    let start = cell.chunk();
    let mut chunk = TileCoord::new(start.x, start.y);
    for _ in 0..max_cells {
        let Some((a, b)) = coarse.exit_edge(chunk) else {
            return Skip::Walk;
        };
        let (Some(next), Some(t)) = (coarse.across(chunk, a, b), coarse.t_at(a, b)) else {
            return Skip::Walk;
        };
        if t > max_t {
            return Skip::Ended;
        }
        let next_chunk = crate::ChunkCoord::new(next.x, next.y);
        if tiles.chunk(next_chunk).is_none() {
            chunk = next;
            continue;
        }
        // The crossing point on the chunk border, to find the fine cells near it; the cell is
        // then confirmed exactly: the ray enters it straight from the empty chunk.
        let p = coarse.grid.half_to_world(a);
        let e = coarse.grid.half_to_world(b) - p;
        let Some(u) =
            cross(p - coarse.origin, coarse.direction).checked_div(cross(coarse.direction, e))
        else {
            return Skip::Walk;
        };
        let guess = walker
            .grid
            .world_to_tile(p + e * u.clamp(Fixed::ZERO, Fixed::ONE));
        let previous = crate::ChunkCoord::new(chunk.x, chunk.y);
        let near = walker.grid.neighbours(guess);
        for f in core::iter::once(guess).chain(near.all().iter().copied()) {
            if f.chunk() != next_chunk {
                continue;
            }
            let Some((ea, eb)) = walker.entry_edge(f) else {
                continue;
            };
            let Some(before) = walker.across(f, ea, eb) else {
                continue;
            };
            if before.chunk() == previous
                && let Some(t) = walker.t_at(eb, ea)
            {
                // In the order of the cell left, like every other step.
                return Skip::Resume(Step {
                    cell: f,
                    a: eb,
                    b: ea,
                    t,
                });
            }
        }
        return Skip::Walk;
    }
    Skip::Walk
}

/// The part of a ray, up to `max_t`, near anything the layer stores: `None` when the ray
/// passes nothing stored.
fn stored_span(grid: &Grid, tiles: &TileLayer, ray: &Ray, max_t: Fixed) -> Option<(Fixed, Fixed)> {
    // Two cells of margin, so the walk always starts in an empty cell outside what is stored,
    // and hexagonal rows shifted by half a cell stay inside.
    let r = tiles.chunk_bounds()?.expand(2);
    let corners = [
        r.min,
        TileCoord::new(r.max.x - 1, r.min.y),
        TileCoord::new(r.min.x, r.max.y - 1),
        TileCoord::new(r.max.x - 1, r.max.y - 1),
    ];
    let mut points = [Vec2::ZERO; 24];
    let mut n = 0;
    for c in corners {
        for &p in grid.tile_polygon(c).points() {
            points[n] = p;
            n += 1;
        }
    }
    let bounds = Aabb2::from_points(&points[..n]);
    bounds.ray_cast_range(&Ray2::new(ray.origin, ray.direction), max_t)
}

/// What a traced ray reports for each stored cell it enters.
struct Visit<'w, 'a> {
    walker: &'w Walker<'a>,
    cell: TileCoord,
    tile: Tile,
    /// The step that entered the cell, `None` for the cell the ray starts in.
    entry: Option<Step>,
    /// Ray parameters of the stretch inside the cell, in the walker's own ray.
    t_in: Fixed,
    t_out: Fixed,
    /// Add to the walker's parameters to get the caller's.
    offset: Fixed,
}

/// Walk a ray through the cells of a tile layer up to `max_t`, calling `visit` for every cell
/// that holds a tile, in order, until it answers. Space far from anything stored is cut off
/// first, and on orthogonal and isometric grids whole empty chunks are crossed in one step.
fn trace<R>(
    map: &TileMap,
    tiles: &TileLayer,
    ray: &Ray,
    max_t: Fixed,
    max_cells: u32,
    mut visit: impl FnMut(&Visit<'_, '_>) -> Option<R>,
) -> Option<R> {
    let grid = map.grid();
    let (t0, t1) = stored_span(grid, tiles, ray, max_t)?;
    // Start where the ray reaches the stored area (inside the empty margin).
    let (sub, offset) = if t0 > Fixed::ZERO {
        (
            Ray {
                origin: ray.at(t0),
                direction: ray.direction,
            },
            t0,
        )
    } else {
        (*ray, Fixed::ZERO)
    };
    let limit = t1 - offset;
    let walker = Walker::new(grid, &sub);
    let chunk_grid = grid.chunk_grid();
    let coarse = chunk_grid.as_ref().map(|g| Walker::new(g, &sub));
    let mut cell = walker.start();
    let mut entry: Option<Step> = None;
    let mut t_in = Fixed::ZERO;
    for _ in 0..max_cells {
        let next = match (&coarse, tiles.chunk(cell.chunk()).is_none()) {
            (Some(c), true) => match skip_empty(&walker, c, tiles, cell, limit, max_cells) {
                Skip::Resume(step) => Some(step),
                Skip::Ended => None,
                Skip::Walk => walker.step(cell),
            },
            _ => walker.step(cell),
        };
        let t_out = next.map_or(limit, |s| s.t.min(limit));
        if let Some(tile) = tiles.get(cell)
            && let Some(r) = visit(&Visit {
                walker: &walker,
                cell,
                tile,
                entry,
                t_in,
                t_out,
                offset,
            })
        {
            return Some(r);
        }
        match next {
            Some(s) if s.t <= limit => {
                cell = s.cell;
                t_in = s.t;
                entry = Some(s);
            }
            _ => return None,
        }
    }
    None
}

/// Cast a ray through a tile layer and report the first cell, up to `t = max_t`, whose tile
/// `solid` accepts. The cell holding the origin counts, with `t = 0` and a zero normal.
/// Stretches of the ray far from anything stored, and whole empty chunks on orthogonal and
/// isometric grids, cost one step each.
///
/// # Errors
///
/// A bad layer.
pub fn cast_ray(
    map: &TileMap,
    layer: LayerId,
    ray: &Ray,
    max_t: Fixed,
    mut solid: impl FnMut(TileCoord, Tile) -> bool,
) -> Result<Option<RayHit>, MapError> {
    let tiles = map.tile_layer(layer)?;
    Ok(trace(map, tiles, ray, max_t, MAX_RAY_CELLS, |v| {
        if !solid(v.cell, v.tile) {
            return None;
        }
        let t = v.offset + v.t_in;
        Some(RayHit {
            cell: v.cell,
            tile: v.tile,
            t,
            point: ray.at(t),
            normal: v
                .entry
                .map_or(Vec2::ZERO, |s| v.walker.entry_normal(s.a, s.b)),
        })
    }))
}

/// The earliest place in `[t_in, t_out]` where the ray enters one of a tile's collision shapes
/// (through a surface facing its one-way side, for a one-way tile).
fn hit_shapes(
    map: &TileMap,
    walker: &Walker<'_>,
    cell: TileCoord,
    tile: Tile,
    (t_in, t_out): (Fixed, Fixed),
    mask: u32,
    scratch: &mut RayScratch,
) -> Option<(Fixed, Vec2)> {
    let grid = map.grid();
    let mirror = grid.mirrors();
    let (o, d) = (walker.origin, walker.direction);
    // A hair of slack so a ray through a shared corner cannot slip between two shapes.
    let slack = Fixed::from_bits(4);
    let mut best: Option<(Fixed, Vec2)> = None;
    let RayScratch { half, world } = scratch;
    tile_shapes(map, cell, tile, mask, half, |pts, one_way, _| {
        world.clear();
        world.extend(pts.iter().map(|&p| grid.half_to_world(p)));
        if mirror {
            world.reverse();
        }
        let facing = one_way.map(|s| world_normal(grid, s));
        let n = world.len();
        for i in 0..n {
            let (p, q) = (world[i], world[(i + 1) % n]);
            let e = q - p;
            let den = cross(d, e);
            // Entering through this edge needs the direction against its outward normal.
            if den >= Fixed::ZERO {
                continue;
            }
            let outward = Vec2::new(e.y, -e.x);
            if let Some(f) = facing
                && outward.dot(f) <= Fixed::ZERO
            {
                continue;
            }
            let (Some(t), Some(u)) = (
                cross(p - o, e).checked_div(den),
                cross(p - o, d).checked_div(den),
            ) else {
                continue;
            };
            if u < -slack || u > Fixed::ONE + slack || t < t_in - slack || t > t_out {
                continue;
            }
            let t = t.max(t_in);
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, outward.normalize().unwrap_or(Vec2::ZERO)));
            }
        }
    });
    best
}

/// Reusable buffers for [`cast_ray_collision_with`], so repeated casts allocate nothing once
/// warm.
#[derive(Debug, Default)]
pub struct RayScratch {
    half: Vec<[i64; 2]>,
    world: Vec<Vec2>,
}

/// Cast a ray against the tile layer's collision shapes on the collision layers in `mask`, up
/// to `t = max_t`: whole cells, per-tile polygons, and one-way tiles only through their one-way
/// side. Shapes the ray starts inside are ignored. Allocates its buffers per call; use
/// [`cast_ray_collision_with`] in a loop.
///
/// # Errors
///
/// A bad layer.
pub fn cast_ray_collision(
    map: &TileMap,
    layer: LayerId,
    ray: &Ray,
    max_t: Fixed,
    mask: u32,
) -> Result<Option<RayHit>, MapError> {
    cast_ray_collision_with(map, layer, ray, max_t, mask, &mut RayScratch::default())
}

/// [`cast_ray_collision`] with caller-kept buffers.
///
/// # Errors
///
/// A bad layer.
pub fn cast_ray_collision_with(
    map: &TileMap,
    layer: LayerId,
    ray: &Ray,
    max_t: Fixed,
    mask: u32,
    scratch: &mut RayScratch,
) -> Result<Option<RayHit>, MapError> {
    let tiles = map.tile_layer(layer)?;
    Ok(trace(map, tiles, ray, max_t, MAX_RAY_CELLS, |v| {
        let (t, normal) = hit_shapes(
            map,
            v.walker,
            v.cell,
            v.tile,
            (v.t_in, v.t_out),
            mask,
            scratch,
        )?;
        let t = v.offset + t;
        Some(RayHit {
            cell: v.cell,
            tile: v.tile,
            t,
            point: ray.at(t),
            normal,
        })
    }))
}

/// Whether the straight line between the centres of `a` and `b` touches no cell whose tile
/// `blocks` accepts (the end cells themselves are not tested). Conservative: a line passing
/// exactly through a corner or along an edge is blocked by any cell touching it there, so the
/// answer is the same in both directions.
///
/// # Errors
///
/// A bad layer.
pub fn line_of_sight(
    map: &TileMap,
    layer: LayerId,
    a: TileCoord,
    b: TileCoord,
    blocks: impl FnMut(TileCoord, Tile) -> bool,
) -> Result<bool, MapError> {
    let tiles = map.tile_layer(layer)?;
    Ok(clear_path(map.grid(), tiles, a, b, MAX_RAY_CELLS, blocks))
}

fn clear_path(
    grid: &Grid,
    tiles: &TileLayer,
    a: TileCoord,
    b: TileCoord,
    max_cells: u32,
    mut blocks: impl FnMut(TileCoord, Tile) -> bool,
) -> bool {
    if a == b {
        return true;
    }

    let ray = Ray::between(grid.tile_center(a), grid.tile_center(b));
    let walker = Walker::new(grid, &ray);
    let end2 = [
        2 * i128::from(ray.at(Fixed::ONE).x.to_bits()),
        2 * i128::from(ray.at(Fixed::ONE).y.to_bits()),
    ];
    let mut test = |cell: TileCoord, tiles: &TileLayer| -> bool {
        cell != a && cell != b && tiles.get(cell).is_some_and(|t| blocks(cell, t))
    };
    let mut cell = walker.start();
    for _ in 0..max_cells {
        if test(cell, tiles) {
            return false;
        }
        // Corners lying exactly on the segment: every cell sharing them touches the line.
        let mut corners = [[0; 2]; 6];
        let n = walker.corners(cell, &mut corners);
        for &v in &corners[..n] {
            if walker.side(v) != Ordering::Equal {
                continue;
            }
            let w = walker.world2(v);
            let inside = walker.along(w, walker.o2) == Ordering::Greater
                && walker.along(w, end2) == Ordering::Less;
            if !inside {
                continue;
            }
            for &m in grid.neighbours(cell).all() {
                if grid.polygon_half(m).points().contains(&v) && test(m, tiles) {
                    return false;
                }
            }
        }
        if cell == b {
            return true;
        }
        match walker.step(cell) {
            Some(s) if s.t <= Fixed::ONE => cell = s.cell,
            _ => return true,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{HexLayout, HexOrientation, StaggerIndex};
    use crate::layer::{Layer, TileLayer};
    use crate::tileset::{Polygon, Side, TileCollision, TileSet};

    #[test]
    fn wide_products_compare_exactly() {
        let big = i128::MAX / 3;
        assert_eq!(cmp_products(big, big, big, big - 1), Ordering::Greater);
        assert_eq!(cmp_products(-big, big, big, -big), Ordering::Equal);
        assert_eq!(cmp_products(-big, 3, 1, 1), Ordering::Less);
        assert_eq!(
            cmp_products(i128::MIN + 1, 2, i128::MIN + 1, 3),
            Ordering::Greater
        );
    }

    fn unit_grid() -> Grid {
        Grid::orthogonal(1, 1).expect("grid")
    }

    #[test]
    fn ray_visits_cells_in_order_without_gaps() {
        let g = unit_grid();
        // From the middle of cell (0, 0) towards the lower right on screen (rows go down, the
        // world y goes up).
        let ray = Ray::between(
            g.tile_center(TileCoord::new(0, 0)),
            g.tile_center(TileCoord::new(5, 2)),
        );
        let mut cells = Vec::new();
        ray_cells(&g, &ray, Fixed::ONE, &mut cells);
        assert_eq!(cells.first(), Some(&TileCoord::new(0, 0)));
        assert_eq!(cells.last(), Some(&TileCoord::new(5, 2)));
        for w in cells.windows(2) {
            assert_eq!(g.distance(w[0], w[1]), 1, "{cells:?}");
        }
        assert_eq!(cells.len(), 8);
    }

    #[test]
    fn hex_ray_walks_side_neighbours() {
        let g = Grid::hexagonal(
            28,
            32,
            8,
            HexOrientation::PointyTop,
            HexLayout::Offset(StaggerIndex::Odd),
        )
        .expect("grid");
        let (a, b) = (TileCoord::new(-2, 3), TileCoord::new(6, -4));
        let ray = Ray::between(g.tile_center(a), g.tile_center(b));
        let mut cells = Vec::new();
        ray_cells(&g, &ray, Fixed::ONE, &mut cells);
        assert_eq!(cells.first(), Some(&a));
        assert_eq!(cells.last(), Some(&b));
        for w in cells.windows(2) {
            assert_eq!(g.distance(w[0], w[1]), 1);
        }
        for &c in &cells {
            // Every visited cell contains a point of the segment: its centre is no further than
            // a cell from the line, checked loosely through the distance to the ends.
            assert!(g.distance(c, a) + g.distance(c, b) <= g.distance(a, b) + 2);
        }
    }

    fn map_with(rows: &[&str]) -> (TileMap, LayerId) {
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
                map.put(layer, TileCoord::new(x as i32, y as i32), Tile::new(0, id))
                    .expect("put");
            }
        }
        (map, layer)
    }

    #[test]
    fn cast_ray_reports_entry_point_and_normal() {
        let (map, layer) = map_with(&["....#"]);
        // Cell (x, 0) spans world x in [x, x + 1] and y in [-1, 0].
        let ray = Ray {
            origin: Vec2::new(Fixed::HALF, -Fixed::HALF),
            direction: Vec2::new(Fixed::ONE, Fixed::ZERO),
        };
        let hit = cast_ray(&map, layer, &ray, Fixed::from_int(10), |_, t| t.id() == 1)
            .expect("layer")
            .expect("hit");
        assert_eq!(hit.cell, TileCoord::new(4, 0));
        assert_eq!(hit.t, Fixed::from_ratio(7, 2));
        assert_eq!(hit.point, Vec2::new(Fixed::from_int(4), -Fixed::HALF));
        assert_eq!(hit.normal, Vec2::new(-Fixed::ONE, Fixed::ZERO));
        assert!(
            cast_ray(&map, layer, &ray, Fixed::from_int(3), |_, t| t.id() == 1)
                .expect("layer")
                .is_none()
        );
    }

    #[test]
    fn collision_ray_respects_one_way_and_slopes() {
        let (map, layer) = map_with(&["...", ".=.", "...", "..."]);
        // Platform at cell (1, 1): world x in [1, 2], y in [-2, -1].
        let down = Ray {
            origin: Vec2::new(Fixed::from_ratio(3, 2), Fixed::ZERO),
            direction: Vec2::new(Fixed::ZERO, -Fixed::ONE),
        };
        let hit = cast_ray_collision(&map, layer, &down, Fixed::from_int(10), u32::MAX)
            .expect("layer")
            .expect("lands on the platform");
        assert_eq!(hit.point.y, -Fixed::ONE);
        assert_eq!(hit.normal, Vec2::new(Fixed::ZERO, Fixed::ONE));
        let up = Ray {
            origin: Vec2::new(Fixed::from_ratio(3, 2), Fixed::from_int(-4)),
            direction: Vec2::new(Fixed::ZERO, Fixed::ONE),
        };
        assert!(
            cast_ray_collision(&map, layer, &up, Fixed::from_int(10), u32::MAX)
                .expect("layer")
                .is_none(),
            "passes up through the platform"
        );
        // A slope rising to the right in cell (0, 0): the ray straight down at x = 0.75 meets
        // the slope surface at y = -0.25.
        let (map, layer) = map_with(&["/"]);
        let ray = Ray {
            origin: Vec2::new(Fixed::from_ratio(3, 4), Fixed::from_int(2)),
            direction: Vec2::new(Fixed::ZERO, -Fixed::ONE),
        };
        let hit = cast_ray_collision(&map, layer, &ray, Fixed::from_int(10), u32::MAX)
            .expect("layer")
            .expect("hits the slope");
        assert_eq!(hit.point.y, -Fixed::from_ratio(1, 4));
        assert!(hit.normal.x < Fixed::ZERO && hit.normal.y > Fixed::ZERO);
    }

    #[test]
    fn line_of_sight_is_conservative_at_corners() {
        // Two walls touching diagonally between the viewers: the line through their shared
        // corner is blocked, from either side.
        let (map, layer) = map_with(&["....", ".#..", "..#.", "...."]);
        let solid = |_: TileCoord, t: Tile| t.id() == 1;
        let (a, b) = (TileCoord::new(0, 3), TileCoord::new(3, 0));
        assert!(!line_of_sight(&map, layer, a, b, solid).expect("layer"));
        assert!(!line_of_sight(&map, layer, b, a, solid).expect("layer"));
        assert!(
            line_of_sight(
                &map,
                layer,
                TileCoord::new(0, 0),
                TileCoord::new(0, 3),
                solid
            )
            .expect("layer")
        );
        assert!(
            !line_of_sight(
                &map,
                layer,
                TileCoord::new(0, 1),
                TileCoord::new(3, 1),
                solid
            )
            .expect("layer")
        );
    }

    #[test]
    fn short_walks_stop_before_distant_occupants() {
        let grid = Grid::orthogonal(1, 1).unwrap();
        let mut map = TileMap::new(grid);
        let set = map
            .add_tile_set(TileSet::new("rock", 1, 1, 1).unwrap())
            .unwrap();
        let id = map
            .add_layer(Layer::Tiles(TileLayer::new("walls")))
            .unwrap();
        let start = TileCoord::new(0, 0);
        let end = TileCoord::new(10, 0);
        let wall = TileCoord::new(5, 0);
        map.put(id, wall, Tile::new(set, 0)).unwrap();
        let tiles = map.tile_layer(id).unwrap();
        let ray = Ray::between(grid.tile_center(start), grid.tile_center(end));
        for (limit, expected) in [(3, None), (8, Some(wall))] {
            assert_eq!(
                trace(&map, tiles, &ray, Fixed::ONE, limit, |v| Some(v.cell)),
                expected
            );
            assert_eq!(
                clear_path(&grid, tiles, start, end, limit, |_, _| true),
                expected.is_none()
            );
        }
        let coarse = grid.chunk_grid().unwrap();
        let far = TileCoord::new(-200, 0);
        let origin = grid.tile_center(far);
        for to in [origin, grid.tile_center(end)] {
            let ray = Ray::between(origin, to);
            let jump = skip_empty(
                &Walker::new(&grid, &ray),
                &Walker::new(&coarse, &ray),
                tiles,
                far,
                Fixed::ONE,
                2,
            );
            assert!(matches!(jump, Skip::Walk));
        }
    }

    #[test]
    fn tiny_scales_stop_walks_when_the_next_fraction_cannot_be_represented() {
        let (mut map, layer) = map_with(&["#"]);
        let grid = Grid::orthogonal(1, 1)
            .unwrap()
            .with_scale(Vec2::new(Fixed::EPSILON, Fixed::EPSILON))
            .unwrap();
        map.set_grid(grid);
        let start = TileCoord::new(-8, 0);
        let end = TileCoord::new(0, 0);
        let ray = Ray::between(grid.tile_center(start), grid.tile_center(end));
        assert_eq!(
            cast_ray(&map, layer, &ray, Fixed::ONE, |_, _| true).unwrap(),
            None
        );
        assert!(line_of_sight(&map, layer, start, end, |_, _| true).unwrap());
    }

    #[test]
    fn almost_parallel_rays_ignore_intersections_beyond_the_fraction_range() {
        let (mut map, layer) = map_with(&["#"]);
        let patch = Polygon::rect(2, 0, 1, 1).unwrap();
        map.tile_set_mut(0)
            .unwrap()
            .set_collision(1, Some(TileCollision::polygons(vec![patch])))
            .unwrap();
        let grid = Grid::orthogonal(16, 16)
            .unwrap()
            .with_scale(Vec2::new(Fixed::from_int(32768), Fixed::ONE))
            .unwrap();
        map.set_grid(grid);
        let ray = Ray {
            origin: Vec2::new(Fixed::HALF, Fixed::HALF),
            direction: Vec2::new(Fixed::EPSILON, Fixed::from_int(100_000)),
        };
        assert_eq!(
            cast_ray_collision(&map, layer, &ray, Fixed::ONE, u32::MAX).unwrap(),
            None
        );
    }

    #[test]
    fn low_precision_chunk_guess_falls_back_to_individual_steps() {
        let (mut map, layer) = map_with(&["#"]);
        let grid = Grid::orthogonal(1, 1)
            .unwrap()
            .with_scale(Vec2::new(Fixed::EPSILON, Fixed::from_bits(2)))
            .unwrap();
        map.set_grid(grid);
        let start = TileCoord::new(-8, 16);
        let ray = Ray {
            origin: grid.tile_center(start),
            direction: Vec2::new(Fixed::from_bits(1024), Fixed::ZERO),
        };
        let coarse = grid.chunk_grid().unwrap();
        let tiles = map.tile_layer(layer).unwrap();
        let jump = skip_empty(
            &Walker::new(&grid, &ray),
            &Walker::new(&coarse, &ray),
            tiles,
            start,
            Fixed::ONE,
            2,
        );
        assert!(matches!(jump, Skip::Walk));
        assert_eq!(
            cast_ray(&map, layer, &ray, Fixed::ONE, |_, _| true).unwrap(),
            None
        );
    }

    #[test]
    fn collision_ray_selects_the_nearest_of_multiple_patches_in_a_cell() {
        let (mut map, layer) = map_with(&["#"]);
        let near = Polygon::rect(4, 0, 2, 16).unwrap();
        let far = Polygon::rect(12, 0, 2, 16).unwrap();
        let ray = Ray {
            origin: Vec2::new(Fixed::ZERO, -Fixed::HALF),
            direction: Vec2::X,
        };
        for order in [[near.clone(), far.clone()], [far, near]] {
            let patches = TileCollision::polygons(order.to_vec());
            map.tile_set_mut(0)
                .unwrap()
                .set_collision(1, Some(patches))
                .unwrap();
            let hit = cast_ray_collision(&map, layer, &ray, Fixed::ONE, u32::MAX)
                .unwrap()
                .unwrap();
            assert_eq!(hit.t, Fixed::from_ratio(1, 4));
            assert_eq!(hit.normal, -Vec2::X);
        }
    }

    #[test]
    fn chunk_boundary_ties_match_cell_walk_in_both_grid_orientations() {
        let (mut map, layer) = map_with(&["#"]);
        for grid in [
            Grid::isometric(2, 2).unwrap(),
            Grid::orthogonal(2, 2).unwrap(),
        ] {
            map.set_grid(grid);
            for y in [-7, -2, -1, 0, 1, 2, 7] {
                let ray = Ray::between(
                    grid.tile_center(TileCoord::new(-48, y)),
                    grid.tile_center(TileCoord::new(47, -y)),
                );
                let mut walked = Vec::new();
                ray_cells(&grid, &ray, Fixed::ONE, &mut walked);
                let actual = cast_ray(&map, layer, &ray, Fixed::ONE, |_, _| true).unwrap();
                assert_eq!(
                    actual.map(|h| h.cell),
                    walked.into_iter().find(|&c| c == TileCoord::new(0, 0))
                );
            }
        }
    }

    #[test]
    fn representable_chunk_time_alone_cannot_resume_a_subpixel_ray() {
        let (mut map, layer) = map_with(&["#"]);
        let grid = Grid::orthogonal(1, 1)
            .unwrap()
            .with_scale(Vec2::new(Fixed::EPSILON, Fixed::from_bits(2)))
            .unwrap();
        map.set_grid(grid);
        let start = TileCoord::new(-8, 0);
        let ray = Ray {
            origin: grid.tile_center(start),
            direction: Vec2::new(Fixed::from_bits(1024), Fixed::ZERO),
        };
        let coarse = grid.chunk_grid().unwrap();
        let tiles = map.tile_layer(layer).unwrap();
        let jump = skip_empty(
            &Walker::new(&grid, &ray),
            &Walker::new(&coarse, &ray),
            tiles,
            start,
            Fixed::ONE,
            2,
        );
        assert!(matches!(jump, Skip::Walk));
        assert_eq!(
            cast_ray(&map, layer, &ray, Fixed::ONE, |_, _| true).unwrap(),
            None
        );
    }
}
