//! Baking a navigation mesh from level geometry.
//!
//! The geometry is voxelised into columns of solid spans; the tops of spans
//! that are flat enough, have headroom, and are far enough from an edge
//! become walkable cells; cells are then joined into polygons. The result is
//! an ordinary [`NavMesh`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use renew_fixed::{Angle, Fixed, Vec2, Vec3};

use crate::math::{div_or, orient, xz};
use crate::navmesh::{NavMesh, NavMeshConfig, PolygonInput};
use crate::{NONE, NavError};

/// The four neighbour directions in the XZ grid: +x, +z, -x, -z. The opposite
/// of direction `d` is `(d + 2) % 4`.
const DIRECTIONS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];
/// The longest side, in cells, of one flat polygon.
const MAX_RECTANGLE: u32 = 32;
/// The most columns a bake may cover: about four million, a level 512
/// units square on quarter-unit cells. A larger world is baked as tiles.
const MAX_COLUMNS: u64 = 4 << 20;
/// A vertex bends a side when it is further than this from the line through
/// its neighbours.
const STRAIGHT: Fixed = Fixed::from_bits(256);

/// How a level is turned into a navigation mesh. Lengths are world units.
///
/// The two cell sizes must be positive (a bake with either at zero or below
/// is refused). A negative agent height, radius or climb counts as zero.
#[derive(Clone, Copy, Debug)]
pub struct BakeConfig {
    /// Horizontal voxel size. Smaller follows walls more closely and costs
    /// more; a third to a half of the agent radius is usual. A binary
    /// fraction (1/4, 3/8, ...) is stored exactly, which keeps whole-number
    /// coordinates on the voxel lattice.
    pub cell_size: Fixed,
    /// Vertical voxel size: two surfaces in one column closer than this are
    /// taken as one. Headroom and step heights are measured on the exact
    /// geometry, not in voxels.
    pub cell_height: Fixed,
    /// Headroom an agent needs.
    pub agent_height: Fixed,
    /// The walkable area is kept this far from every edge and wall.
    pub agent_radius: Fixed,
    /// The highest step an agent walks up without a ramp. Neighbouring
    /// cells join when their surfaces differ by no more than this, and that
    /// holds on slopes too: a slope rises `cell_size * tan(angle)` from one
    /// cell to the next, so the steepest slope that bakes as walkable is the
    /// lesser of `max_slope` and `atan(max_climb / cell_size)` — 58 degrees
    /// with the defaults, 39 degrees with cells of 0.5.
    pub max_climb: Fixed,
    /// The steepest walkable slope, from horizontal. See `max_climb` for the
    /// second limit that applies.
    pub max_slope: Angle,
    /// Walkable islands of fewer cells than this are discarded.
    pub min_region_cells: u32,
    /// Area type given to every polygon.
    pub area: u8,
    /// Region given to every polygon, for [`NavMesh::replace_region`].
    pub region: u32,
    /// Bake only this rectangle of the XZ plane (`min`, `max`): one tile of a
    /// larger world. Geometry just outside it is still taken into account, so
    /// the tile's border is not treated as an edge, and its polygons meet
    /// those of the neighbouring tiles vertex for vertex. Each side of the
    /// rectangle is moved to the nearest voxel boundary, the same way for
    /// every tile, so two tiles given the same border coordinate share the
    /// same border whatever the cell size. `None` bakes everything.
    pub bounds: Option<(Vec2, Vec2)>,
    /// How the polygons are merged and connected.
    pub mesh: NavMeshConfig,
}

impl Default for BakeConfig {
    /// A person: 2 units tall, 0.4 wide, steps of 0.4, slopes to 45 degrees,
    /// on voxels a quarter of a unit wide and an eighth high.
    fn default() -> Self {
        Self {
            cell_size: Fixed::from_ratio(1, 4),
            cell_height: Fixed::from_ratio(1, 8),
            agent_height: Fixed::from_int(2),
            agent_radius: Fixed::from_ratio(2, 5),
            max_climb: Fixed::from_ratio(2, 5),
            max_slope: Angle::from_degrees(45),
            min_region_cells: 8,
            area: 0,
            region: 0,
            bounds: None,
            mesh: NavMeshConfig::default(),
        }
    }
}

/// A solid stretch of one column, in voxel heights.
#[derive(Clone, Copy)]
struct Span {
    column: u32,
    low: i32,
    high: i32,
    walkable: bool,
    /// The exact height of the highest point of the walkable surface on top.
    top: Fixed,
    /// The exact height of the lowest point of that same surface.
    top_low: Fixed,
    /// The exact height of the lowest point of the solid, for the headroom
    /// of whatever is underneath.
    bottom: Fixed,
}

/// A place an agent can stand: the top of a walkable span with headroom.
#[derive(Clone, Copy)]
struct Open {
    x: u32,
    z: u32,
    /// The exact underside of whatever is overhead; `None` for open sky.
    ceiling: Option<Fixed>,
    /// The highest and lowest points of the walkable surface in the cell.
    top: Fixed,
    top_low: Fixed,
    links: [u32; 4],
    alive: bool,
    /// False for cells in the margin around a tile: they shape the tile's
    /// edge but produce no polygons.
    inside: bool,
}

/// The voxel grid's placement.
#[derive(Clone, Copy)]
struct Lattice {
    origin: Vec3,
    cell_size: Fixed,
    cell_height: Fixed,
    columns_x: u32,
    columns_z: u32,
    /// The columns that produce polygons: `x0..x1` by `z0..z1`.
    inner: [u32; 4],
}

impl Lattice {
    fn corner(&self, x: u32, z: u32, height: Fixed) -> Vec3 {
        Vec3::new(
            self.origin.x + Fixed::from_int(x as i32) * self.cell_size,
            height,
            self.origin.z + Fixed::from_int(z as i32) * self.cell_size,
        )
    }
}

/// The lattice line at or below `value`, as a whole number of cells.
fn cells_down(value: Fixed, cell: Fixed) -> i64 {
    div_or(value, cell, Fixed::ZERO).floor_int()
}

/// Whole cells needed to cover `length`, rounding up.
///
/// A length within 1/256 of a cell over a whole number of cells counts as
/// that whole number: sizes such as 0.2 are not stored exactly, and "ten
/// cells" must not turn into eleven over the last bit. A length too large to
/// count is answered with a number larger than any bake allows.
fn cells_up(length: Fixed, cell: Fixed) -> i64 {
    if cell <= Fixed::ZERO || length <= Fixed::ZERO {
        return 0;
    }
    let Some(ratio) = length.checked_div(cell) else {
        return i64::MAX / 8;
    };
    ratio.floor_int() + i64::from(ratio.fract() > Fixed::from_bits(256))
}

/// The lattice line nearest to `value`, as a whole number of cells.
fn cells_round(value: Fixed, cell: Fixed) -> i64 {
    div_or(value + cell * Fixed::from_ratio(1, 2), cell, Fixed::ZERO).floor_int()
}

/// Bakes level geometry into the polygons of a navigation mesh.
///
/// `vertices` and `indices` describe triangles; those facing up (counter-
/// clockwise seen from above) and no steeper than `max_slope` are floors,
/// everything else is an obstacle. Each returned polygon is convex and they
/// share edges exactly, ready for [`NavMesh::from_polygons`] or
/// [`NavMesh::replace_region`].
///
/// Surface heights are exact on level floors and on even slopes away from
/// their edges. Where the ground bends — the foot and top of a ramp, a kerb
/// — the mesh cuts the corner within one cell, so it can lie above or below
/// the geometry there by up to half the height change across that cell.
///
/// # Errors
///
/// [`NavError::IndexOutOfRange`] for a bad index list,
/// [`NavError::EmptyInput`] when there is no geometry or the voxel sizes are
/// not positive, [`NavError::TooManyNodes`] when the level would need more
/// than 4,194,304 (`4 << 20`) columns.
pub fn bake_polygons(
    vertices: &[Vec3],
    indices: &[u32],
    config: &BakeConfig,
) -> Result<Vec<Vec<Vec3>>, NavError> {
    if !indices.len().is_multiple_of(3) {
        return Err(NavError::IndexOutOfRange);
    }
    if indices.iter().any(|&i| i as usize >= vertices.len()) {
        return Err(NavError::IndexOutOfRange);
    }
    let Some(&first) = vertices.first() else {
        return Err(NavError::EmptyInput);
    };
    if config.cell_size <= Fixed::ZERO || config.cell_height <= Fixed::ZERO || indices.is_empty() {
        return Err(NavError::EmptyInput);
    }
    let (low, high) = vertices.iter().fold((first, first), |(low, high), v| {
        (
            Vec3::new(low.x.min(v.x), low.y.min(v.y), low.z.min(v.z)),
            Vec3::new(high.x.max(v.x), high.y.max(v.y), high.z.max(v.z)),
        )
    });
    // Lattice lines sit on whole multiples of the cell size measured from
    // the world origin, so separate bakes of neighbouring tiles agree on
    // every vertex.
    let size = config.cell_size;
    let radius = cells_up(config.agent_radius, size).max(0);
    // A tile gets a margin wide enough that the lattice's own edge erodes
    // nothing inside it.
    let margin = if config.bounds.is_some() {
        radius.saturating_add(2)
    } else {
        0
    };
    let (x0, z0, x1, z1) = match config.bounds {
        // A tile: every side goes to the nearest lattice line, so that the
        // tile on the other side of a border puts it on the same line.
        Some((least, most)) => (
            cells_round(least.x, size),
            cells_round(least.y, size),
            cells_round(most.x, size),
            cells_round(most.y, size),
        ),
        // Everything: out to the lattice lines that enclose the geometry.
        None => (
            cells_down(low.x, size),
            cells_down(low.z, size),
            cells_down(high.x, size).saturating_add(1),
            cells_down(high.z, size).saturating_add(1),
        ),
    };
    let (x1, z1) = (x1.max(x0.saturating_add(1)), z1.max(z0.saturating_add(1)));
    let (first_x, first_z) = (x0.saturating_sub(margin), z0.saturating_sub(margin));
    let widen = margin.saturating_mul(2);
    let columns_x = x1.saturating_sub(x0).saturating_add(widen);
    let columns_z = z1.saturating_sub(z0).saturating_add(widen);
    if columns_x
        .unsigned_abs()
        .saturating_mul(columns_z.unsigned_abs())
        > MAX_COLUMNS
    {
        return Err(NavError::TooManyNodes);
    }
    let whole = |cells: i64, cell: Fixed| Fixed::from_bits(cells.saturating_mul(cell.to_bits()));
    let lattice = Lattice {
        origin: Vec3::new(
            whole(first_x, size),
            whole(cells_down(low.y, config.cell_height), config.cell_height),
            whole(first_z, size),
        ),
        cell_size: size,
        cell_height: config.cell_height,
        columns_x: columns_x as u32,
        columns_z: columns_z as u32,
        inner: [
            margin as u32,
            margin as u32,
            (columns_x - margin) as u32,
            (columns_z - margin) as u32,
        ],
    };
    let spans = merge_spans(rasterise(vertices, indices, config, &lattice));
    let mut cells = open_cells(&spans, config, &lattice);
    link_cells(&mut cells, config, &lattice);
    erode(&mut cells, radius);
    drop_islands(&mut cells, config.min_region_cells);
    let tolerance = config.mesh.max_height_error.max(Fixed::ZERO);
    let polygons = polygonise(&cells, &lattice, tolerance);
    // Vertices on a tile's border stay, so the tile next door, which keeps
    // them too, shares every edge along it.
    let border = config.bounds.map(|_| {
        let [x0, z0, x1, z1] = lattice.inner;
        (
            lattice.corner(x0, z0, Fixed::ZERO),
            lattice.corner(x1, z1, Fixed::ZERO),
        )
    });
    Ok(drop_straight_vertices(polygons, border))
}

impl NavMesh {
    /// Bakes level geometry straight into a mesh; see [`bake_polygons`].
    ///
    /// # Errors
    ///
    /// Those of [`bake_polygons`], and [`NavError::EmptyInput`] when nothing
    /// in the level is walkable.
    pub fn bake(vertices: &[Vec3], indices: &[u32], config: &BakeConfig) -> Result<Self, NavError> {
        let polygons = bake_polygons(vertices, indices, config)?;
        let inputs: Vec<PolygonInput<'_>> = polygons
            .iter()
            .map(|vertices| PolygonInput {
                vertices,
                area: config.area,
                region: config.region,
            })
            .collect();
        Self::from_polygons(&inputs, &config.mesh)
    }

    /// Bakes the tile `config.bounds` again and swaps it in for the polygons
    /// of region `config.region`: how a mesh follows a world that changes.
    /// Give every tile its own region number. Polygon ids are reassigned.
    ///
    /// # Errors
    ///
    /// Those of [`bake_polygons`]; the mesh is unchanged on error.
    pub fn rebake_region(
        &mut self,
        vertices: &[Vec3],
        indices: &[u32],
        config: &BakeConfig,
    ) -> Result<(), NavError> {
        let polygons = bake_polygons(vertices, indices, config)?;
        let inputs: Vec<PolygonInput<'_>> = polygons
            .iter()
            .map(|vertices| PolygonInput {
                vertices,
                area: config.area,
                region: config.region,
            })
            .collect();
        self.replace_region(config.region, &inputs, &config.mesh)
    }
}

/// Keeps the part of a polygon on one side of an axis-aligned plane.
fn clip(input: &[Vec3], out: &mut Vec<Vec3>, along_z: bool, bound: Fixed, keep_above: bool) {
    out.clear();
    let side = |p: Vec3| {
        let offset = if along_z { p.z } else { p.x } - bound;
        if keep_above { offset } else { -offset }
    };
    for (i, &a) in input.iter().enumerate() {
        let b = input[(i + 1) % input.len()];
        let (da, db) = (side(a), side(b));
        if da >= Fixed::ZERO {
            out.push(a);
        }
        if (da > Fixed::ZERO && db < Fixed::ZERO) || (da < Fixed::ZERO && db > Fixed::ZERO) {
            out.push(a + (b - a) * div_or(da, da - db, Fixed::ZERO));
        }
    }
}

/// Turns every triangle into solid spans, one per column it passes through.
fn rasterise(
    vertices: &[Vec3],
    indices: &[u32],
    config: &BakeConfig,
    lattice: &Lattice,
) -> Vec<Span> {
    let size = lattice.cell_size;
    let steepest = config.max_slope.cos();
    let column_of = |offset: Fixed, count: u32| {
        div_or(offset, size, Fixed::ZERO)
            .floor_int()
            .clamp(0, i64::from(count) - 1) as u32
    };
    let mut spans = Vec::new();
    let (mut row, mut cell, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
    for triple in indices.as_chunks::<3>().0 {
        let [a, b, c] = triple.map(|i| vertices[i as usize]);
        // The normal comes from the exact cross product: a triangle with
        // sides of a few thousandths still has one.
        let walkable = (b - a)
            .cross_unit(c - a)
            .is_some_and(|n| n.y > Fixed::ZERO && n.y >= steepest);
        let x0 = column_of(a.x.min(b.x).min(c.x) - lattice.origin.x, lattice.columns_x);
        let x1 = column_of(a.x.max(b.x).max(c.x) - lattice.origin.x, lattice.columns_x);
        let z0 = column_of(a.z.min(b.z).min(c.z) - lattice.origin.z, lattice.columns_z);
        let z1 = column_of(a.z.max(b.z).max(c.z) - lattice.origin.z, lattice.columns_z);
        for z in z0..=z1 {
            let z_low = lattice.origin.z + Fixed::from_int(z as i32) * size;
            clip(&[a, b, c], &mut scratch, true, z_low, true);
            clip(&scratch, &mut row, true, z_low + size, false);
            if row.len() < 3 || !reaches_into(&row, true, z_low, z_low + size, walkable) {
                continue;
            }
            for x in x0..=x1 {
                let x_low = lattice.origin.x + Fixed::from_int(x as i32) * size;
                clip(&row, &mut scratch, false, x_low, true);
                clip(&scratch, &mut cell, false, x_low + size, false);
                if cell.len() < 3 || !reaches_into(&cell, false, x_low, x_low + size, walkable) {
                    continue;
                }
                let bottom = cell.iter().fold(Fixed::MAX, |m, p| m.min(p.y));
                let top = cell.iter().fold(Fixed::MIN, |m, p| m.max(p.y));
                let low = div_or(bottom - lattice.origin.y, lattice.cell_height, Fixed::ZERO)
                    .floor_int() as i32;
                let high = cells_up(top - lattice.origin.y, lattice.cell_height) as i32;
                spans.push(Span {
                    column: z * lattice.columns_x + x,
                    low,
                    high: high.max(low + 1),
                    walkable,
                    top,
                    top_low: bottom,
                    bottom,
                });
            }
        }
    }
    spans
}

/// Whether a clipped polygon really enters the slab `low..high` rather than
/// only touching its border. A floor must reach inside; an obstacle lying
/// exactly on the lower border still counts, so a wall along a voxel boundary
/// is not lost.
fn reaches_into(polygon: &[Vec3], along_z: bool, low: Fixed, high: Fixed, floor: bool) -> bool {
    let value = |p: &Vec3| if along_z { p.z } else { p.x };
    let least = polygon.iter().map(value).fold(Fixed::MAX, Fixed::min);
    let most = polygon.iter().map(value).fold(Fixed::MIN, Fixed::max);
    least < high && (most > low || !floor)
}

/// Sorts spans by column and height and fuses the ones that overlap. The
/// fused span takes its top surface from whichever input reached highest.
fn merge_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable_by_key(|s| {
        (
            s.column, s.low, s.high, s.walkable, s.top, s.top_low, s.bottom,
        )
    });
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(current) if current.column == span.column && span.low <= current.high => {
                current.bottom = current.bottom.min(span.bottom);
                if span.high > current.high {
                    current.high = span.high;
                    current.walkable = span.walkable;
                    current.top = span.top;
                    current.top_low = span.top_low;
                } else if span.high == current.high && span.walkable {
                    if current.walkable {
                        current.top = current.top.max(span.top);
                        current.top_low = current.top_low.min(span.top_low);
                    } else {
                        current.top = span.top;
                        current.top_low = span.top_low;
                    }
                    current.walkable = true;
                }
            }
            _ => merged.push(span),
        }
    }
    merged
}

/// The walkable span tops with enough headroom, in column order.
fn open_cells(spans: &[Span], config: &BakeConfig, lattice: &Lattice) -> Vec<Open> {
    let mut cells = Vec::new();
    for (i, span) in spans.iter().enumerate() {
        if !span.walkable {
            continue;
        }
        // Headroom is measured on the geometry itself: from the highest
        // point of the floor to the lowest point of what is overhead.
        let ceiling = spans
            .get(i + 1)
            .filter(|above| above.column == span.column)
            .map(|above| above.bottom);
        if ceiling.is_none_or(|ceiling| ceiling - span.top >= config.agent_height) {
            let (x, z) = (
                span.column % lattice.columns_x,
                span.column / lattice.columns_x,
            );
            let [x0, z0, x1, z1] = lattice.inner;
            cells.push(Open {
                x,
                z,
                ceiling,
                top: span.top,
                top_low: span.top_low,
                links: [NONE; 4],
                alive: true,
                inside: x >= x0 && x < x1 && z >= z0 && z < z1,
            });
        }
    }
    cells
}

/// Connects each cell to the cell beside it in each direction when the step
/// between them is climbable and the gap they share is tall enough.
fn link_cells(cells: &mut [Open], config: &BakeConfig, lattice: &Lattice) {
    // Cells are in column order, so one column is one contiguous run.
    let columns = lattice.columns_x as usize * lattice.columns_z as usize;
    let mut first = vec![0u32; columns + 1];
    for cell in cells.iter() {
        first[(cell.z * lattice.columns_x + cell.x) as usize + 1] += 1;
    }
    for i in 0..columns {
        first[i + 1] += first[i];
    }
    for i in 0..cells.len() {
        let cell = cells[i];
        for (d, &(dx, dz)) in DIRECTIONS.iter().enumerate() {
            let (x, z) = (cell.x as i32 + dx, cell.z as i32 + dz);
            if x < 0 || z < 0 || x >= lattice.columns_x as i32 || z >= lattice.columns_z as i32 {
                continue;
            }
            let column = (z as u32 * lattice.columns_x + x as u32) as usize;
            let found = (first[column]..first[column + 1]).find(|&n| {
                let other = &cells[n as usize];
                // The gap the two cells share must be tall enough to walk
                // through: from the higher floor to the lower ceiling.
                let roof = match (other.ceiling, cell.ceiling) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (one, two) => one.or(two),
                };
                (other.top - cell.top).abs() <= config.max_climb.max(Fixed::ZERO)
                    && roof.is_none_or(|roof| roof - other.top.max(cell.top) >= config.agent_height)
            });
            cells[i].links[d] = found.unwrap_or(NONE);
        }
    }
    // Keep only links that are returned, so "connected" is symmetric.
    for i in 0..cells.len() {
        for d in 0..4 {
            let n = cells[i].links[d];
            if n != NONE && cells[n as usize].links[(d + 2) % 4] != i as u32 {
                cells[i].links[d] = NONE;
            }
        }
    }
}

/// The live cell reached from `cell` in direction `d`, if any.
fn step(cells: &[Open], cell: u32, d: usize) -> Option<u32> {
    let next = cells[cell as usize].links[d];
    (next != NONE && cells[next as usize].alive).then_some(next)
}

/// Removes every cell closer than `radius` cells to an edge of the walkable
/// area. Distances are measured in half cells with straight steps costing 2
/// and diagonal steps 3, which approximates a round agent.
fn erode(cells: &mut [Open], radius: i64) {
    if radius <= 0 {
        return;
    }
    let mut distance = vec![u32::MAX; cells.len()];
    let mut heap = BinaryHeap::new();
    for (i, cell) in cells.iter().enumerate() {
        if cell.links.contains(&NONE) {
            distance[i] = 0;
            heap.push(Reverse((0u32, i as u32)));
        }
    }
    while let Some(Reverse((reached, i))) = heap.pop() {
        if reached > distance[i as usize] {
            continue;
        }
        for d in 0..4 {
            let Some(straight) = step(cells, i, d) else {
                continue;
            };
            let diagonal = step(cells, straight, (d + 1) % 4);
            for (next, cost) in [(Some(straight), 2), (diagonal, 3)] {
                let Some(next) = next else { continue };
                if reached + cost < distance[next as usize] {
                    distance[next as usize] = reached + cost;
                    heap.push(Reverse((reached + cost, next)));
                }
            }
        }
    }
    let limit = radius.saturating_mul(2).min(i64::from(u32::MAX)) as u32;
    for (cell, &reached) in cells.iter_mut().zip(&distance) {
        if reached < limit {
            cell.alive = false;
        }
    }
}

/// Removes connected groups of fewer than `least` cells.
fn drop_islands(cells: &mut [Open], least: u32) {
    let mut seen = vec![false; cells.len()];
    let mut group = Vec::new();
    for start in 0..cells.len() as u32 {
        if seen[start as usize] || !cells[start as usize].alive {
            continue;
        }
        group.clear();
        group.push(start);
        seen[start as usize] = true;
        let mut at = 0;
        while at < group.len() {
            let cell = group[at];
            at += 1;
            for d in 0..4 {
                if let Some(next) = step(cells, cell, d)
                    && !seen[next as usize]
                {
                    seen[next as usize] = true;
                    group.push(next);
                }
            }
        }
        if (group.len() as u64) < u64::from(least) {
            for &cell in &group {
                cells[cell as usize].alive = false;
            }
        }
    }
}

/// The surface height at one corner of a cell: the mean height of the
/// connected cells that meet at that corner. `towards_x` and `towards_z` are
/// the directions from the cell to the corner.
fn corner_height(cells: &[Open], cell: u32, towards_x: usize, towards_z: usize) -> Fixed {
    // The (up to) four cells around the corner, by their place in the 2x2
    // block: [same column, across x, across z, across both].
    let mut block = [Some(cell), None, None, None];
    for _ in 0..3 {
        for slot in 0..4 {
            let Some(member) = block[slot] else { continue };
            let x_step = if slot & 1 == 0 {
                towards_x
            } else {
                (towards_x + 2) % 4
            };
            let z_step = if slot & 2 == 0 {
                towards_z
            } else {
                (towards_z + 2) % 4
            };
            if block[slot ^ 1].is_none() {
                block[slot ^ 1] = step(cells, member, x_step);
            }
            if block[slot ^ 2].is_none() {
                block[slot ^ 2] = step(cells, member, z_step);
            }
        }
    }
    // The mean of the cells' middle heights. On a level floor that is the
    // floor; on an even slope each cell's middle height is the slope's
    // height at the cell's centre, and the mean of the four centres round a
    // corner is the slope's height at the corner.
    let (sum, count) = block
        .iter()
        .flatten()
        .map(|&member| &cells[member as usize])
        .fold((Fixed::ZERO, 0), |(sum, count), cell| {
            (sum + cell.top + cell.top_low, count + 2)
        });
    div_or(sum, Fixed::from_int(count), Fixed::ZERO)
}

/// Every cell's corner heights, in the order (x0,z0), (x1,z0), (x1,z1),
/// (x0,z1). Dead cells get zeros.
fn corner_heights(cells: &[Open]) -> Vec<[Fixed; 4]> {
    (0..cells.len() as u32)
        .map(|i| {
            if cells[i as usize].alive {
                [
                    corner_height(cells, i, 2, 3),
                    corner_height(cells, i, 0, 3),
                    corner_height(cells, i, 0, 1),
                    corner_height(cells, i, 2, 1),
                ]
            } else {
                [Fixed::ZERO; 4]
            }
        })
        .collect()
}

/// Joins cells into polygons. A cell whose four corners lie on one plane
/// seeds a rectangle that grows over the neighbouring cells on that same
/// plane (level floors and even ramps alike); any other cell becomes a quad
/// of its own. Rectangle outlines carry a vertex at every cell boundary so
/// that neighbours of any size share whole edges.
fn polygonise(cells: &[Open], lattice: &Lattice, tolerance: Fixed) -> Vec<Vec<Vec3>> {
    let corners = corner_heights(cells);
    let mut used = vec![false; cells.len()];
    let mut polygons = Vec::new();
    for start in 0..cells.len() as u32 {
        let cell = cells[start as usize];
        if !cell.alive || !cell.inside || used[start as usize] {
            continue;
        }
        used[start as usize] = true;
        let [base, along_x, across, along_z] = corners[start as usize];
        let (slope_x, slope_z) = (along_x - base, along_z - base);
        if (across - (base + slope_x + slope_z)).abs() > tolerance {
            // A twisted cell: its own quad.
            polygons.push(vec![
                lattice.corner(cell.x, cell.z, base),
                lattice.corner(cell.x + 1, cell.z, along_x),
                lattice.corner(cell.x + 1, cell.z + 1, across),
                lattice.corner(cell.x, cell.z + 1, along_z),
            ]);
            continue;
        }
        // Whether a free cell's corners all lie on the seed cell's plane.
        let fits = |i: u32, used: &[bool]| {
            let other = &cells[i as usize];
            let (dx, dz) = (
                other.x as i32 - cell.x as i32,
                other.z as i32 - cell.z as i32,
            );
            let on_plane = |height: Fixed, x: i32, z: i32| {
                let expected = base + slope_x * Fixed::from_int(x) + slope_z * Fixed::from_int(z);
                (height - expected).abs() <= tolerance
            };
            let c = corners[i as usize];
            !used[i as usize]
                && other.inside
                && on_plane(c[0], dx, dz)
                && on_plane(c[1], dx + 1, dz)
                && on_plane(c[2], dx + 1, dz + 1)
                && on_plane(c[3], dx, dz + 1)
        };
        // Grow a row along +x, then stack rows along +z while every cell of
        // the next row is free, on the plane and joined to its neighbours.
        let mut rows = vec![vec![start]];
        while (rows[0].len() as u32) < MAX_RECTANGLE {
            match step(cells, rows[0][rows[0].len() - 1], 0) {
                Some(next) if fits(next, &used) => rows[0].push(next),
                _ => break,
            }
        }
        let width = rows[0].len();
        while (rows.len() as u32) < MAX_RECTANGLE {
            let mut above: Vec<u32> = Vec::with_capacity(width);
            for &below in &rows[rows.len() - 1] {
                match step(cells, below, 1) {
                    Some(next)
                        if fits(next, &used)
                            && above
                                .last()
                                .is_none_or(|&left| step(cells, left, 0) == Some(next)) =>
                    {
                        above.push(next);
                    }
                    _ => break,
                }
            }
            if above.len() != width {
                break;
            }
            rows.push(above);
        }
        for &i in rows.iter().flatten() {
            used[i as usize] = true;
        }
        // The outline, counter-clockwise, with each lattice point at the
        // height its own cell computed for it.
        let depth = rows.len();
        let point = |i: usize, j: usize| {
            let (ci, cj) = (i.min(width - 1), j.min(depth - 1));
            let corner = match (i - ci, j - cj) {
                (0, 0) => 0,
                (_, 0) => 1,
                (0, _) => 3,
                _ => 2,
            };
            lattice.corner(
                cell.x + i as u32,
                cell.z + j as u32,
                corners[rows[cj][ci] as usize][corner],
            )
        };
        let mut outline = Vec::with_capacity(2 * (width + depth));
        outline.extend((0..width).map(|i| point(i, 0)));
        outline.extend((0..depth).map(|j| point(width, j)));
        outline.extend((1..=width).rev().map(|i| point(i, depth)));
        outline.extend((1..=depth).rev().map(|j| point(0, j)));
        polygons.push(outline);
    }
    polygons
}

/// Removes vertices that lie in the middle of a straight side and are used
/// by at most two polygons, except on a tile's border. Such a vertex is on the same straight side
/// in both, so dropping it from both leaves their shared edge whole.
fn drop_straight_vertices(
    mut polygons: Vec<Vec<Vec3>>,
    border: Option<(Vec3, Vec3)>,
) -> Vec<Vec<Vec3>> {
    let on_border = |p: Vec3| {
        border.is_some_and(|(low, high)| {
            p.x == low.x || p.x == high.x || p.z == low.z || p.z == high.z
        })
    };
    // Position -> (polygons using it, straight in all of them).
    let mut usage: BTreeMap<(i64, i64, i64), (u32, bool)> = BTreeMap::new();
    let key = |p: Vec3| (p.x.to_bits(), p.y.to_bits(), p.z.to_bits());
    for polygon in &polygons {
        let n = polygon.len();
        for i in 0..n {
            let (before, at, after) = (polygon[(i + n - 1) % n], polygon[i], polygon[(i + 1) % n]);
            // Lattice points along a side are evenly spaced, so the three
            // are in line when the middle height is the mean of the others.
            let bend = (before.y - at.y) + (after.y - at.y);
            let straight = bend.abs() <= STRAIGHT && orient(xz(before), xz(at), xz(after)) == 0;
            let entry = usage.entry(key(at)).or_insert((0, true));
            entry.0 += 1;
            entry.1 &= straight;
        }
    }
    for polygon in &mut polygons {
        polygon.retain(|&p| {
            on_border(p)
                || usage
                    .get(&key(p))
                    .is_none_or(|&(count, straight)| count > 2 || !straight)
        });
    }
    polygons
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navmesh::{AreaFilter, PathPointKind};
    use crate::search::Search;

    /// Appends an axis-aligned box as twelve triangles facing outwards.
    fn add_box(
        vertices: &mut Vec<Vec3>,
        indices: &mut Vec<u32>,
        low: (i32, i32, i32),
        high: (i32, i32, i32),
    ) {
        let base = vertices.len() as u32;
        for i in 0..8 {
            vertices.push(Vec3::from_ints(
                if i & 1 == 0 { low.0 } else { high.0 },
                if i & 2 == 0 { low.1 } else { high.1 },
                if i & 4 == 0 { low.2 } else { high.2 },
            ));
        }
        // Corner i has bit 0 = x, bit 1 = y, bit 2 = z.
        let faces = [
            [2, 6, 7, 3], // top (+y)
            [0, 1, 5, 4], // bottom
            [0, 4, 6, 2], // -x
            [1, 3, 7, 5], // +x
            [0, 2, 3, 1], // -z
            [4, 5, 7, 6], // +z
        ];
        for face in faces {
            for corner in [0, 1, 2, 0, 2, 3] {
                indices.push(base + face[corner]);
            }
        }
    }

    #[test]
    fn a_pillar_on_a_floor_is_walked_around() {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        // A 12 x 12 floor slab with its top at y = 0, and a pillar in the
        // middle that reaches well above head height.
        add_box(&mut vertices, &mut indices, (0, -1, 0), (12, 0, 12));
        add_box(&mut vertices, &mut indices, (5, 0, 5), (7, 4, 7));
        let config = BakeConfig::default();
        let mesh = NavMesh::bake(&vertices, &indices, &config).unwrap();
        assert!(mesh.poly_count() > 3);

        let at = |x: i32, z: i32| Vec3::from_ints(x, 0, z);
        let floor = mesh.locate(at(2, 2)).unwrap();
        assert_eq!(mesh.height_at(floor, at(2, 2)), Fixed::ZERO);
        // Nothing under the pillar can be walked to. (The pillar is a hollow
        // box, so the floor inside it may bake as an island of its own.)
        assert!(!mesh.find_path(
            &mut Search::new(),
            &AreaFilter::new(),
            at(2, 2),
            at(6, 6),
            Fixed::ZERO,
            &mut Vec::new()
        ));
        // The walkable area stops a radius short of the slab's edge and of
        // the pillar.
        let margin = Fixed::from_ratio(1, 4);
        assert_eq!(
            mesh.locate(Vec3::new(margin, Fixed::ZERO, Fixed::from_int(6))),
            None
        );
        assert_eq!(
            mesh.locate(Vec3::new(
                Fixed::from_int(5) - margin,
                Fixed::ZERO,
                Fixed::from_int(6)
            )),
            None
        );

        let mut search = Search::new();
        let mut path = Vec::new();
        let filter = AreaFilter::new();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(2, 6),
            at(10, 6),
            Fixed::ZERO,
            &mut path
        ));
        assert!(
            path.len() >= 2,
            "the straight line is blocked by the pillar"
        );
        assert_eq!(path[path.len() - 1].kind, PathPointKind::End);
        let radius = config.agent_radius;
        for point in &path {
            let p = point.position;
            let inside_x = p.x > Fixed::from_int(5) - radius && p.x < Fixed::from_int(7) + radius;
            let inside_z = p.z > Fixed::from_int(5) - radius && p.z < Fixed::from_int(7) + radius;
            assert!(!(inside_x && inside_z), "path point {p:?} hugs the pillar");
        }
        // Baking the same level twice gives the same mesh.
        let again = NavMesh::bake(&vertices, &indices, &config).unwrap();
        assert_eq!(mesh.digest(), again.digest());
    }

    #[test]
    fn tiles_join_at_their_border_and_can_be_rebaked() {
        let quarter = Fixed::from_ratio(1, 4);
        let tile = |region: u32, x0: i32, x1: i32| BakeConfig {
            cell_size: quarter,
            cell_height: quarter,
            region,
            bounds: Some((Vec2::from_ints(x0, 0), Vec2::from_ints(x1, 6))),
            ..BakeConfig::default()
        };
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        add_box(&mut vertices, &mut indices, (0, -1, 0), (12, 0, 6));
        let mut mesh = NavMesh::bake(&vertices, &indices, &tile(1, 0, 6)).unwrap();
        mesh.rebake_region(&vertices, &indices, &tile(2, 6, 12))
            .unwrap();

        let at = |x: i32, z: i32| Vec3::from_ints(x, 0, z);
        let mut search = Search::new();
        let mut path = Vec::new();
        let filter = AreaFilter::new();
        // The seam between the tiles is open floor, not an eroded edge.
        let seam = mesh.locate(at(6, 3)).unwrap();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 3),
            at(11, 3),
            Fixed::ZERO,
            &mut path
        ));
        assert_eq!(path.len(), 1, "nothing to walk around: {path:?}");
        assert_ne!(
            mesh.poly_region(mesh.locate(at(1, 3)).unwrap()),
            mesh.poly_region(mesh.locate(at(11, 3)).unwrap())
        );
        assert!(mesh.poly_region(seam) == 1 || mesh.poly_region(seam) == 2);

        // A wall goes up across the second tile; only that tile is rebaked.
        let before = (vertices.len(), indices.len());
        add_box(&mut vertices, &mut indices, (8, 0, 0), (9, 4, 6));
        mesh.rebake_region(&vertices, &indices, &tile(2, 6, 12))
            .unwrap();
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(1, 3),
            at(11, 3),
            Fixed::ZERO,
            &mut path
        ));
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 3),
            at(7, 3),
            Fixed::ZERO,
            &mut path
        ));

        // And comes down again.
        vertices.truncate(before.0);
        indices.truncate(before.1);
        mesh.rebake_region(&vertices, &indices, &tile(2, 6, 12))
            .unwrap();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 3),
            at(11, 3),
            Fixed::ZERO,
            &mut path
        ));
    }

    #[test]
    fn a_bridge_and_the_floor_under_it_are_separate_levels() {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        add_box(&mut vertices, &mut indices, (0, -1, 0), (20, 0, 10));
        // A deck from x = 8 to 14, three units up, with headroom beneath.
        add_box(&mut vertices, &mut indices, (8, 3, 2), (14, 4, 8));
        for v in &mut vertices[8..16] {
            // Make the deck half a unit thick: its top stays at 3.5.
            v.y = if v.y == Fixed::from_int(3) {
                Fixed::from_int(3)
            } else {
                Fixed::from_ratio(7, 2)
            };
        }
        // A ramp from the floor at x = 1 up to the deck's edge at x = 8.
        let base = vertices.len() as u32;
        let top = Fixed::from_ratio(7, 2);
        vertices.extend([
            Vec3::from_ints(1, 0, 4),
            Vec3::new(Fixed::from_int(8), top, Fixed::from_int(4)),
            Vec3::new(Fixed::from_int(8), top, Fixed::from_int(6)),
            Vec3::from_ints(1, 0, 6),
        ]);
        indices.extend([base, base + 3, base + 2, base, base + 2, base + 1]);
        let mesh = NavMesh::bake(&vertices, &indices, &BakeConfig::default()).unwrap();

        let under = Vec3::from_ints(11, 0, 5);
        let over = Vec3::new(Fixed::from_int(11), top, Fixed::from_int(5));
        let (low, high) = (mesh.locate(under).unwrap(), mesh.locate(over).unwrap());
        assert_ne!(low, high);
        assert_eq!(mesh.height_at(low, under), Fixed::ZERO);
        assert_eq!(mesh.height_at(high, over), top);

        let mut search = Search::new();
        let mut path = Vec::new();
        let filter = AreaFilter::new();
        let start = Vec3::from_ints(18, 0, 1);
        // Under the deck: stays on the floor.
        assert!(mesh.find_path(&mut search, &filter, start, under, Fixed::ZERO, &mut path));
        assert!(path.iter().all(|p| p.position.y == Fixed::ZERO));
        // Onto the deck: round to the foot of the ramp and up it.
        assert!(mesh.find_path(&mut search, &filter, start, over, Fixed::ZERO, &mut path));
        assert_eq!(path[path.len() - 1].position.y, top);
        assert!(path.iter().any(|p| p.position.x < Fixed::from_int(4)));
    }

    #[test]
    fn steps_are_climbed_and_ledges_are_not() {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        // Ground, a low platform one small step up, and a high platform
        // beyond it that is too tall to step onto.
        add_box(&mut vertices, &mut indices, (0, -1, 0), (6, 0, 6));
        add_box(&mut vertices, &mut indices, (6, -1, 0), (12, 0, 6));
        add_box(&mut vertices, &mut indices, (12, -1, 0), (18, 2, 6));
        // Raise the middle platform by 0.4 (two voxels): move its top face.
        let lift = Fixed::from_ratio(2, 5);
        for v in &mut vertices[8..16] {
            if v.y == Fixed::ZERO {
                v.y = lift;
            }
        }
        let mesh = NavMesh::bake(&vertices, &indices, &BakeConfig::default()).unwrap();
        let mut search = Search::new();
        let mut path = Vec::new();
        let filter = AreaFilter::new();
        let ground = Vec3::from_ints(2, 0, 3);
        let low = Vec3::new(Fixed::from_int(9), lift, Fixed::from_int(3));
        let high = Vec3::from_ints(15, 2, 3);
        assert!(mesh.locate(low).is_some() && mesh.locate(high).is_some());
        assert!(mesh.find_path(&mut search, &filter, ground, low, Fixed::ZERO, &mut path));
        assert!(!mesh.find_path(&mut search, &filter, ground, high, Fixed::ZERO, &mut path));
    }

    #[test]
    fn a_floor_that_steps_up_at_a_corner_bakes_with_a_height_at_every_point() {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        // Ground, with a platform a step high filling one quarter of it, so
        // the cell at the platform's inner corner has corners that do not lie
        // in one plane.
        let lift = Fixed::from_ratio(2, 5);
        add_box(&mut vertices, &mut indices, (0, -1, 0), (12, 0, 12));
        add_box(&mut vertices, &mut indices, (6, -1, 6), (12, 0, 12));
        for v in &mut vertices[8..16] {
            if v.y == Fixed::ZERO {
                v.y = lift;
            }
        }
        let config = BakeConfig {
            agent_radius: Fixed::ZERO,
            mesh: NavMeshConfig {
                max_height_error: Fixed::from_ratio(1, 100),
                ..NavMeshConfig::default()
            },
            ..BakeConfig::default()
        };
        let mesh = NavMesh::bake(&vertices, &indices, &config).unwrap();
        let ground = Vec3::from_ints(2, 0, 2);
        let platform = Vec3::new(Fixed::from_int(10), lift, Fixed::from_int(10));
        let (low, high) = (mesh.locate(ground).unwrap(), mesh.locate(platform).unwrap());
        assert_eq!(mesh.height_at(low, ground), Fixed::ZERO);
        assert_eq!(mesh.height_at(high, platform), lift);
        // The twisted cell is part of the mesh, between the two heights.
        let corner = Vec3::new(
            Fixed::from_ratio(23, 4),
            Fixed::ZERO,
            Fixed::from_ratio(23, 4),
        );
        let poly = mesh.locate(corner).unwrap();
        let height = mesh.height_at(poly, corner);
        assert!(height >= Fixed::ZERO && height < lift, "{height:?}");
        let mut path = Vec::new();
        assert!(mesh.find_path(
            &mut Search::new(),
            &AreaFilter::new(),
            ground,
            platform,
            Fixed::ZERO,
            &mut path
        ));
    }

    #[test]
    fn a_deck_is_joined_to_the_floor_only_where_both_ways_agree() {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        add_box(&mut vertices, &mut indices, (0, -1, 0), (12, 0, 10));
        // A deck over the left half, 3 units up with headroom beneath it.
        add_box(&mut vertices, &mut indices, (0, 3, 0), (6, 4, 10));
        // A climb tall enough to take the deck's edge in one step.
        let config = BakeConfig {
            max_climb: Fixed::from_int(4),
            agent_radius: Fixed::ZERO,
            ..BakeConfig::default()
        };
        let mesh = NavMesh::bake(&vertices, &indices, &config).unwrap();
        let open = Vec3::from_ints(9, 0, 5);
        let under = Vec3::from_ints(3, 0, 5);
        let top = Vec3::from_ints(3, 4, 5);
        assert!(mesh.locate(top).is_some());
        let filter = AreaFilter::new();
        let mut search = Search::new();
        let mut path = Vec::new();
        assert!(mesh.find_path(&mut search, &filter, open, under, Fixed::ZERO, &mut path));
        // From the deck down and from the floor up must agree.
        let up = mesh.find_path(&mut search, &filter, open, top, Fixed::ZERO, &mut path);
        let down = mesh.find_path(&mut search, &filter, top, open, Fixed::ZERO, &mut path);
        assert_eq!(up, down);
    }

    #[test]
    fn a_link_that_is_not_returned_is_dropped_so_connections_run_both_ways() {
        let open = |x: u32, top: i32, ceiling: Option<i32>| Open {
            x,
            z: 0,
            ceiling: ceiling.map(Fixed::from_int),
            top: Fixed::from_int(top),
            top_low: Fixed::from_int(top),
            links: [NONE; 4],
            alive: true,
            inside: true,
        };
        // Two columns side by side. The first holds a floor with a deck
        // over it; the second holds one floor. With a climb as tall as the
        // deck, the deck would step down to the second column's floor, but
        // that floor steps back to the floor under the deck, not to the
        // deck: the one-way link goes.
        let mut cells = [open(0, 0, Some(3)), open(0, 4, None), open(1, 0, None)];
        let config = BakeConfig {
            agent_height: Fixed::from_int(2),
            max_climb: Fixed::from_int(4),
            ..BakeConfig::default()
        };
        let lattice = Lattice {
            origin: Vec3::ZERO,
            cell_size: Fixed::ONE,
            cell_height: Fixed::ONE,
            columns_x: 2,
            columns_z: 1,
            inner: [0, 0, 2, 1],
        };
        link_cells(&mut cells, &config, &lattice);
        // +x is direction 0, -x direction 2.
        assert_eq!(cells[0].links[0], 2, "floor under the deck to the floor");
        assert_eq!(cells[2].links[2], 0, "and back");
        assert_eq!(cells[1].links[0], NONE, "the deck is not joined one-way");
    }
}
