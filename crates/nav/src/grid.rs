//! Grid navigation: a 2D lattice of cells with a cost and a blocked state.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::num::NonZeroU32;

use renew_fixed::{Fixed, Vec2};
use renew_rng::Rng;

use crate::NONE;
use crate::math::{Fnv, SQRT2, div_or};
use crate::search::{DistanceField, Graph, ReverseGraph, Search};

/// Bit set in a cell's block word when the cell is statically blocked; the
/// remaining bits count the obstacles stamped over it.
const STATIC_BLOCK: u16 = 0x8000;
/// Cost multipliers are stored in 1/256ths.
const COST_ONE: u16 = 256;
/// The largest grid edge, so that a node id always fits a `u32`.
const MAX_EDGE: u32 = 32_768;
/// The most cells a grid holds (4096 x 4096, 64 MB), so that a mistaken
/// size cannot ask for gigabytes.
const MAX_CELLS: u32 = 1 << 24;

/// The four straight steps, then the four diagonal ones. The order is part
/// of the contract: it decides which of two equal paths is found.
const STEPS: [(i32, i32); 8] = [
    (1, 0),
    (0, 1),
    (-1, 0),
    (0, -1),
    (1, 1),
    (-1, 1),
    (-1, -1),
    (1, -1),
];

/// A cell address: column `x`, row `y`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cell {
    /// Column, from zero.
    pub x: i32,
    /// Row, from zero.
    pub y: i32,
}

impl Cell {
    /// A cell address.
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Which neighbours a cell has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connectivity {
    /// The four cells sharing an edge.
    Four,
    /// Those and the four diagonals. A diagonal step is allowed only when
    /// both cells it passes between are walkable, so a path never cuts a
    /// corner.
    Eight,
}

/// A rectangular grid of cells, each walkable or blocked and each with a
/// cost multiplier.
///
/// Entering a cell costs the step length (1, or √2 for a diagonal) times the
/// cell's multiplier. A cell is blocked when it was blocked with
/// [`Grid::set_blocked`] or while at least one obstacle is stamped over it.
#[derive(Clone)]
pub struct Grid {
    width: u32,
    height: u32,
    cost: Vec<u16>,
    block: Vec<u16>,
    /// How many cells cost more than 1; while none does, straightening a
    /// path needs no cost comparison.
    dear: u32,
    version: u64,
    origin: Vec2,
    cell_size: Fixed,
}

impl Grid {
    /// A grid with every cell walkable at cost 1, its corner at the origin
    /// and cells one unit wide. Each dimension is limited to 32768 and the
    /// grid to 16,777,216 cells in all; a larger request is cut down (the
    /// height first), which `width()` and `height()` then show.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.min(MAX_EDGE);
        let height = height.min(MAX_EDGE).min(MAX_CELLS / width.max(1));
        let cells = width as usize * height as usize;
        Self {
            width,
            height,
            cost: vec![COST_ONE; cells],
            block: vec![0; cells],
            dear: 0,
            version: 0,
            origin: Vec2::ZERO,
            cell_size: Fixed::ONE,
        }
    }

    /// Places the grid in the plane: `origin` is the corner of cell (0, 0)
    /// and `cell_size` the edge of a cell (made positive if it is not).
    #[must_use]
    pub fn with_layout(mut self, origin: Vec2, cell_size: Fixed) -> Self {
        self.origin = origin;
        self.cell_size = cell_size.max(Fixed::EPSILON);
        self
    }

    /// Columns.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Rows.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The edge length of one cell.
    #[must_use]
    pub fn cell_size(&self) -> Fixed {
        self.cell_size
    }

    /// A counter that advances whenever walkability or cost changes. Paths
    /// and fields computed under an older version may be stale.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether `cell` lies inside the grid.
    #[must_use]
    pub fn contains(&self, cell: Cell) -> bool {
        cell.x >= 0 && cell.y >= 0 && (cell.x as u32) < self.width && (cell.y as u32) < self.height
    }

    /// The node id of `cell` (`y * width + x`), or `None` outside the grid.
    #[must_use]
    pub fn node(&self, cell: Cell) -> Option<u32> {
        self.contains(cell)
            .then(|| cell.y as u32 * self.width + cell.x as u32)
    }

    /// The cell of a node id.
    #[must_use]
    pub fn cell(&self, node: u32) -> Cell {
        if self.width == 0 {
            return Cell::default();
        }
        Cell::new((node % self.width) as i32, (node / self.width) as i32)
    }

    fn index(&self, cell: Cell) -> Option<usize> {
        self.node(cell).map(|n| n as usize)
    }

    /// Whether (x, y) is inside the grid and not blocked. A negative
    /// coordinate wraps to a huge unsigned one and fails the range test.
    #[inline]
    fn open(&self, x: i32, y: i32) -> bool {
        (x as u32) < self.width
            && (y as u32) < self.height
            && self.block[(y as u32 * self.width + x as u32) as usize] == 0
    }

    /// Whether `cell` is inside the grid and not blocked.
    #[must_use]
    pub fn is_walkable(&self, cell: Cell) -> bool {
        self.open(cell.x, cell.y)
    }

    /// Blocks or unblocks a cell. Independent of stamped obstacles.
    pub fn set_blocked(&mut self, cell: Cell, blocked: bool) {
        let Some(i) = self.index(cell) else { return };
        let old = self.block[i];
        let new = if blocked {
            old | STATIC_BLOCK
        } else {
            old & !STATIC_BLOCK
        };
        if new != old {
            self.block[i] = new;
            self.version += 1;
        }
    }

    /// Sets a cell's cost multiplier, limited to `[1, 255]` and stored in
    /// steps of 1/256. One is the floor so that distance stays a valid lower
    /// bound for the search.
    pub fn set_cost(&mut self, cell: Cell, cost: Fixed) {
        let Some(i) = self.index(cell) else { return };
        let raw = (cost.to_bits() >> 8).clamp(i64::from(COST_ONE), 255 * 256) as u16;
        let old = self.cost[i];
        if old != raw {
            self.cost[i] = raw;
            self.dear = self.dear + u32::from(raw != COST_ONE) - u32::from(old != COST_ONE);
            self.version += 1;
        }
    }

    /// A cell's cost multiplier; one outside the grid.
    #[must_use]
    pub fn cost(&self, cell: Cell) -> Fixed {
        self.index(cell)
            .map_or(Fixed::ONE, |i| cost_of(self.cost[i]))
    }

    fn stamp(&mut self, min: Cell, max: Cell, add: bool) {
        let x0 = min.x.max(0);
        let y0 = min.y.max(0);
        let x1 = max.x.min(self.width as i32 - 1);
        let y1 = max.y.min(self.height as i32 - 1);
        let mut changed = false;
        for y in y0..=y1 {
            for x in x0..=x1 {
                changed |= self.stamp_cell(Cell::new(x, y), add);
            }
        }
        if changed {
            self.version += 1;
        }
    }

    fn stamp_cell(&mut self, cell: Cell, add: bool) -> bool {
        let Some(i) = self.index(cell) else {
            return false;
        };
        let old = self.block[i];
        let count = old & !STATIC_BLOCK;
        let count = if add {
            (count + 1).min(STATIC_BLOCK - 1)
        } else {
            count.saturating_sub(1)
        };
        self.block[i] = (old & STATIC_BLOCK) | count;
        (old == 0) != (self.block[i] == 0)
    }

    /// Stamps a dynamic obstacle over the cells `min..=max`. Stamps are
    /// counted, so overlapping obstacles are removed independently.
    pub fn stamp_obstacle(&mut self, min: Cell, max: Cell) {
        self.stamp(min, max, true);
    }

    /// Removes one obstacle stamp from the cells `min..=max`.
    pub fn unstamp_obstacle(&mut self, min: Cell, max: Cell) {
        self.stamp(min, max, false);
    }

    /// Stamps (`add`) or removes a circular obstacle: every cell whose centre
    /// is within `radius` of `centre`, in plane units.
    pub fn stamp_circle(&mut self, centre: Vec2, radius: Fixed, add: bool) {
        let reach = Vec2::new(radius, radius);
        let low = self.cell_floor(centre - reach);
        let high = self.cell_floor(centre + reach);
        let limit = radius.wide_mul(radius);
        let mut changed = false;
        for y in low.y.max(0)..=high.y.min(self.height as i32 - 1) {
            for x in low.x.max(0)..=high.x.min(self.width as i32 - 1) {
                let cell = Cell::new(x, y);
                if (self.cell_centre(cell) - centre).length_squared_wide() <= limit {
                    changed |= self.stamp_cell(cell, add);
                }
            }
        }
        if changed {
            self.version += 1;
        }
    }

    fn cell_floor(&self, point: Vec2) -> Cell {
        let local = point - self.origin;
        let x = div_or(local.x, self.cell_size, Fixed::ZERO).floor_int();
        let y = div_or(local.y, self.cell_size, Fixed::ZERO).floor_int();
        Cell::new(
            x.clamp(-1, i64::from(MAX_EDGE)) as i32,
            y.clamp(-1, i64::from(MAX_EDGE)) as i32,
        )
    }

    /// The cell containing a plane point, or `None` outside the grid.
    #[must_use]
    pub fn cell_at(&self, point: Vec2) -> Option<Cell> {
        let cell = self.cell_floor(point);
        self.contains(cell).then_some(cell)
    }

    /// The plane position of a cell's centre.
    #[must_use]
    pub fn cell_centre(&self, cell: Cell) -> Vec2 {
        let half = Fixed::from_ratio(1, 2);
        self.origin
            + Vec2::new(
                (Fixed::from_int(cell.x) + half) * self.cell_size,
                (Fixed::from_int(cell.y) + half) * self.cell_size,
            )
    }

    /// This grid as a search graph with the given connectivity.
    #[must_use]
    pub fn graph(&self, connectivity: Connectivity) -> GridGraph<'_> {
        GridGraph {
            grid: self,
            connectivity,
        }
    }

    /// Finds the cheapest path between two cells with A*.
    ///
    /// `out` receives every cell from `start` to `goal` inclusive; the return
    /// value is the path cost. `None` when either end is blocked or outside,
    /// or when no path exists.
    pub fn find_path(
        &self,
        search: &mut Search,
        start: Cell,
        goal: Cell,
        connectivity: Connectivity,
        out: &mut Vec<Cell>,
    ) -> Option<Fixed> {
        out.clear();
        if !self.is_walkable(start) || !self.is_walkable(goal) {
            return None;
        }
        let graph = self.graph(connectivity);
        let (from, to) = (self.node(start)?, self.node(goal)?);
        search.begin(&graph, from, to);
        while search.advance(&graph, u32::MAX) == crate::SearchStatus::InProgress {}
        let cost = search.cost_to(to)?;
        search.walk_back(to, |node| out.push(self.cell(node)));
        out.reverse();
        Some(cost)
    }

    /// Whether every cell costs 1, so that distance alone decides a path.
    #[must_use]
    pub fn has_uniform_cost(&self) -> bool {
        self.dear == 0
    }

    /// Walks the cells that the straight line between two cell centres
    /// passes through, calling `enter` for each cell after the first.
    /// Returns `false` as soon as the line meets a blocked cell or leaves
    /// the grid; where it passes exactly through a cell corner, both cells
    /// beside the corner must be walkable. The walk never leaves the grid,
    /// so its length is bounded by the grid whatever `to` is.
    fn walk_line(&self, from: Cell, to: Cell, mut enter: impl FnMut(Cell)) -> bool {
        if !self.is_walkable(from) {
            return false;
        }
        let across = (i64::from(to.x) - i64::from(from.x)).abs();
        let down = (i64::from(to.y) - i64::from(from.y)).abs();
        let step_x = (i64::from(to.x) - i64::from(from.x)).signum() as i32;
        let step_y = (i64::from(to.y) - i64::from(from.y)).signum() as i32;
        let (mut x, mut y) = (from.x, from.y);
        let (mut i, mut j) = (0i64, 0i64);
        while i < across || j < down {
            // Compare the parameters at which the line reaches the next
            // vertical and the next horizontal cell boundary. Each product
            // is below 2^65, so the comparison is made at 128 bits.
            let left = i128::from(1 + 2 * i) * i128::from(down);
            let right = i128::from(1 + 2 * j) * i128::from(across);
            match left.cmp(&right) {
                Ordering::Equal => {
                    if !self.open(x + step_x, y) || !self.open(x, y + step_y) {
                        return false;
                    }
                    x += step_x;
                    y += step_y;
                    i += 1;
                    j += 1;
                }
                Ordering::Less => {
                    x += step_x;
                    i += 1;
                }
                Ordering::Greater => {
                    y += step_y;
                    j += 1;
                }
            }
            if !self.open(x, y) {
                return false;
            }
            enter(Cell::new(x, y));
        }
        true
    }

    /// Whether the straight line between two cell centres stays on walkable
    /// cells. Where the line passes exactly through a cell corner, both cells
    /// beside the corner must be walkable. Cells outside the grid are not
    /// walkable, so a line to or from one is never clear.
    #[must_use]
    pub fn line_of_sight(&self, from: Cell, to: Cell) -> bool {
        self.walk_line(from, to, |_| {})
    }

    /// What walking the straight line between two cell centres costs: its
    /// length times the mean cost of the cells it enters. `None` when the
    /// line is blocked. On ground of even cost this is the plain distance.
    #[must_use]
    pub fn line_cost(&self, from: Cell, to: Cell) -> Option<Fixed> {
        let (mut sum, mut cells) = (0i64, 0i64);
        if !self.walk_line(from, to, |cell| {
            sum += self.index(cell).map_or(0, |i| i64::from(self.cost[i]));
            cells += 1;
        }) {
            return None;
        }
        if cells == 0 {
            return Some(Fixed::ZERO);
        }
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let length = Vec2::from_ints(dx, dy).length();
        // `sum / cells` is the mean cost in 1/256ths.
        let mean = div_or(
            Fixed::from_bits(sum << 8),
            Fixed::from_bits(cells << 16),
            Fixed::ONE,
        );
        Some(length * mean)
    }

    /// Shortens a cell path in place by dropping every cell that the cells
    /// around it can walk straight past (string pulling). The result is a
    /// list of turning points; consecutive entries have line of sight.
    ///
    /// A stretch is only straightened when the straight line costs no more
    /// than the stretch it replaces, so a path that went round dear ground
    /// is not pulled across it. On a grid of even cost that is always so.
    pub fn smooth_path(&self, path: &mut Vec<Cell>) {
        if path.len() <= 2 {
            return;
        }
        let even = self.has_uniform_cost();
        // The cost of one step of the given path.
        let step = |a: Cell, b: Cell| -> Fixed {
            if even {
                Fixed::ZERO
            } else {
                self.line_cost(a, b).unwrap_or(Fixed::MAX)
            }
        };
        let mut anchor = path[0];
        let mut kept = 1;
        // What the path costs from the anchor to the cell before `i`.
        let mut along = step(path[0], path[1]);
        for i in 2..path.len() {
            let further = step(path[i - 1], path[i]);
            let straight = if even {
                self.line_of_sight(anchor, path[i])
            } else {
                self.line_cost(anchor, path[i])
                    .is_some_and(|direct| direct <= along + further)
            };
            if straight {
                along += further;
            } else {
                anchor = path[i - 1];
                path[kept] = anchor;
                kept += 1;
                along = further;
            }
        }
        path[kept] = path[path.len() - 1];
        path.truncate(kept + 1);
    }

    /// The index of the first entry of `path` that can no longer be reached
    /// from the one before it (or of a now-blocked first cell). `None` means
    /// the path is still walkable; use this after stamping an obstacle to
    /// decide which agents must replan.
    #[must_use]
    pub fn first_blocked(&self, path: &[Cell]) -> Option<usize> {
        let first = *path.first()?;
        if !self.is_walkable(first) {
            return Some(0);
        }
        (1..path.len()).find(|&i| !self.line_of_sight(path[i - 1], path[i]))
    }

    /// The walkable cell nearest to `cell`, searching square rings out to
    /// `max_radius` cells. Within the first ring that holds one, the cell
    /// closest in a straight line wins, then the lower row, then the lower
    /// column.
    #[must_use]
    pub fn nearest_walkable(&self, cell: Cell, max_radius: u32) -> Option<Cell> {
        if self.is_walkable(cell) {
            return Some(cell);
        }
        let (cx, cy) = (i64::from(cell.x), i64::from(cell.y));
        let (wide, high) = (i64::from(self.width), i64::from(self.height));
        // Rings that do not reach the grid hold nothing, and neither does any
        // ring past its far corner; only the part of a ring inside the grid
        // is looked at, so the whole search visits each cell at most once.
        let gap_x = (-cx).max(cx - (wide - 1)).max(0);
        let gap_y = (-cy).max(cy - (high - 1)).max(0);
        let first = gap_x.max(gap_y).max(1);
        let last = i64::from(max_radius).min(
            cx.abs()
                .max((cx - (wide - 1)).abs())
                .max(cy.abs().max((cy - (high - 1)).abs())),
        );
        let mut radius = first;
        while radius <= last {
            let mut best: Option<(i64, Cell)> = None;
            let mut consider = |x: i64, y: i64| {
                if x < 0 || y < 0 || x >= wide || y >= high {
                    return;
                }
                if self.open(x as i32, y as i32) {
                    let (dx, dy) = (x - cx, y - cy);
                    let key = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
                    if best.is_none_or(|(k, _)| key < k) {
                        best = Some((key, Cell::new(x as i32, y as i32)));
                    }
                }
            };
            let (x0, x1) = ((cx - radius).max(0), (cx + radius).min(wide - 1));
            for y in (cy - radius).max(0)..=(cy + radius).min(high - 1) {
                if (y - cy).abs() == radius {
                    for x in x0..=x1 {
                        consider(x, y);
                    }
                } else {
                    consider(cx - radius, y);
                    consider(cx + radius, y);
                }
            }
            if let Some((_, found)) = best {
                return Some(found);
            }
            radius += 1;
        }
        None
    }

    /// A uniformly chosen walkable cell, or `None` when there is none.
    pub fn random_walkable(&self, rng: &mut Rng) -> Option<Cell> {
        let open = self.block.iter().filter(|&&b| b == 0).count() as u32;
        let pick = rng.below_u32(NonZeroU32::new(open)?);
        self.block
            .iter()
            .enumerate()
            .filter(|&(_, &b)| b == 0)
            .nth(pick as usize)
            .map(|(i, _)| self.cell(i as u32))
    }

    /// A digest of everything that affects navigation: size, layout, cost and
    /// blocked state. The version counter is bookkeeping and is left out.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(u64::from(self.width));
        hash.word(u64::from(self.height));
        hash.vec2(self.origin);
        hash.fixed(self.cell_size);
        for (&cost, &block) in self.cost.iter().zip(&self.block) {
            hash.word(u64::from(cost) << 16 | u64::from(block));
        }
        hash.finish()
    }
}

fn cost_of(raw: u16) -> Fixed {
    Fixed::from_bits(i64::from(raw) << 8)
}

/// `cost_of(raw) * SQRT2`, rounded the way `Fixed` multiplication rounds; the
/// operands are small and positive, so 64 bits hold the product.
fn diagonal_cost_of(raw: u16) -> Fixed {
    Fixed::from_bits(((i64::from(raw) << 8) * SQRT2.to_bits() + (1 << 15)) >> 16)
}

/// The octile distance between two cells: straight steps plus diagonal ones.
fn octile(a: Cell, b: Cell) -> Fixed {
    let dx = i64::from((a.x - b.x).abs());
    let dy = i64::from((a.y - b.y).abs());
    let (long, short) = if dx > dy { (dx, dy) } else { (dy, dx) };
    Fixed::from_bits(long * Fixed::ONE.to_bits() + short * (SQRT2 - Fixed::ONE).to_bits())
}

/// A [`Grid`] seen as a graph: node `y * width + x`, edges to the walkable
/// neighbours.
#[derive(Clone, Copy)]
pub struct GridGraph<'a> {
    grid: &'a Grid,
    connectivity: Connectivity,
}

impl GridGraph<'_> {
    /// Visits the cells adjacent to `node`; `entering` selects whether the
    /// cost is that of entering the neighbour (out-edges) or of entering
    /// `node` from it (in-edges).
    fn adjacent(&self, node: u32, entering: bool, visit: &mut impl FnMut(u32, Fixed)) {
        let grid = self.grid;
        // A blocked cell has no edges in either direction: nothing leaves a
        // wall and nothing enters one.
        if grid.block.get(node as usize).is_none_or(|&b| b != 0) {
            return;
        }
        let cell = grid.cell(node);
        let own = grid.cost[node as usize];
        let raw_cost = |other: u32| {
            if entering {
                grid.cost[other as usize]
            } else {
                own
            }
        };
        // Straight steps first, remembering which are open: a diagonal is
        // allowed only between two open straight neighbours.
        let mut open = [false; 4];
        for (k, &(dx, dy)) in STEPS[..4].iter().enumerate() {
            let (x, y) = (cell.x + dx, cell.y + dy);
            if grid.open(x, y) {
                open[k] = true;
                let other = y as u32 * grid.width + x as u32;
                visit(other, cost_of(raw_cost(other)));
            }
        }
        if self.connectivity == Connectivity::Four {
            return;
        }
        for &(dx, dy) in &STEPS[4..] {
            let beside_x = if dx > 0 { 0 } else { 2 };
            let beside_y = if dy > 0 { 1 } else { 3 };
            let (x, y) = (cell.x + dx, cell.y + dy);
            if open[beside_x] && open[beside_y] && grid.open(x, y) {
                let other = y as u32 * grid.width + x as u32;
                visit(other, diagonal_cost_of(raw_cost(other)));
            }
        }
    }
}

impl Graph for GridGraph<'_> {
    fn node_count(&self) -> usize {
        self.grid.cost.len()
    }

    fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        self.adjacent(node, true, visit);
    }

    fn heuristic(&self, from: u32, to: u32) -> Fixed {
        let (a, b) = (self.grid.cell(from), self.grid.cell(to));
        match self.connectivity {
            Connectivity::Four => Fixed::from_int((a.x - b.x).abs() + (a.y - b.y).abs()),
            Connectivity::Eight => octile(a, b),
        }
    }
}

impl ReverseGraph for GridGraph<'_> {
    fn predecessors(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        self.adjacent(node, false, visit);
    }
}

/// Jump-point search: A* for uniform-cost, eight-connected grids that skips
/// the cells along straight runs.
///
/// It finds a path of the same cost as [`Grid::find_path`] with
/// [`Connectivity::Eight`] on a grid whose cells all cost 1, while putting
/// far fewer nodes on the open list. Cell costs are ignored; diagonals obey
/// the same no-corner-cutting rule.
#[derive(Default)]
pub struct JumpSearch {
    cost: Vec<Fixed>,
    parent: Vec<u32>,
    stamp: Vec<u32>,
    closed: Vec<u32>,
    heap: BinaryHeap<Reverse<(Fixed, Fixed, u32)>>,
    generation: u32,
    expanded: u32,
}

impl JumpSearch {
    /// An empty search with no buffers allocated yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Nodes expanded by the last search.
    #[must_use]
    pub fn expanded(&self) -> u32 {
        self.expanded
    }

    /// Finds a shortest path between two cells.
    ///
    /// `out` receives every cell from `start` to `goal` inclusive and the
    /// length is returned. `None` when either end is blocked or outside, or
    /// when no path exists.
    pub fn find_path(
        &mut self,
        grid: &Grid,
        start: Cell,
        goal: Cell,
        out: &mut Vec<Cell>,
    ) -> Option<Fixed> {
        out.clear();
        if !grid.is_walkable(start) || !grid.is_walkable(goal) {
            return None;
        }
        let cells = grid.cost.len();
        if self.cost.len() < cells {
            self.cost.resize(cells, Fixed::MAX);
            self.parent.resize(cells, NONE);
            self.stamp.resize(cells, 0);
            self.closed.resize(cells, 0);
        }
        self.heap.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.closed.fill(0);
            self.generation = 1;
        }
        self.expanded = 0;
        let generation = self.generation;
        let (from, to) = (grid.node(start)?, grid.node(goal)?);
        self.cost[from as usize] = Fixed::ZERO;
        self.parent[from as usize] = NONE;
        self.stamp[from as usize] = generation;
        let estimate = octile(start, goal);
        self.heap.push(Reverse((estimate, estimate, from)));

        let mut found = false;
        while let Some(Reverse((_, _, node))) = self.heap.pop() {
            let index = node as usize;
            if self.closed[index] == generation {
                continue;
            }
            if node == to {
                found = true;
                break;
            }
            self.closed[index] = generation;
            self.expanded += 1;
            let cell = grid.cell(node);
            let parent = self.parent[index];
            let (dx, dy) = if parent == NONE {
                (0, 0)
            } else {
                let p = grid.cell(parent);
                ((cell.x - p.x).signum(), (cell.y - p.y).signum())
            };
            // The directions worth trying after arriving along (dx, dy);
            // `jump` refuses any whose first step is not allowed.
            let all = STEPS;
            let diagonal = [(0, dy), (dx, 0), (dx, dy)];
            let across = [(dx, 0), (dx, 1), (dx, -1), (0, 1), (0, -1)];
            let down = [(0, dy), (1, dy), (-1, dy), (1, 0), (-1, 0)];
            let directions: &[(i32, i32)] = if parent == NONE {
                &all
            } else if dx != 0 && dy != 0 {
                &diagonal
            } else if dx != 0 {
                &across
            } else {
                &down
            };
            let base = self.cost[index];
            for &direction in directions {
                let Some(landing) = jump(grid, cell, direction, goal) else {
                    continue;
                };
                let Some(next) = grid.node(landing) else {
                    continue;
                };
                let i = next as usize;
                let candidate = base + octile(cell, landing);
                if self.stamp[i] == generation && self.cost[i] <= candidate {
                    continue;
                }
                self.cost[i] = candidate;
                self.parent[i] = node;
                self.stamp[i] = generation;
                self.closed[i] = 0;
                let estimate = octile(landing, goal);
                self.heap
                    .push(Reverse((candidate + estimate, estimate, next)));
            }
        }
        if !found {
            return None;
        }
        // Jump points are joined by straight or exactly diagonal runs; fill
        // in the cells between them, walking back from the goal.
        let mut node = to;
        out.push(goal);
        while self.parent[node as usize] != NONE {
            let previous = self.parent[node as usize];
            let target = grid.cell(previous);
            let mut cell = grid.cell(node);
            while cell != target {
                cell.x += (target.x - cell.x).signum();
                cell.y += (target.y - cell.y).signum();
                out.push(cell);
            }
            node = previous;
        }
        out.reverse();
        Some(self.cost[to as usize])
    }
}

/// Runs from `from` in a straight line until a cell with a forced neighbour
/// or the goal; `None` when the run hits a wall first.
fn jump_straight(grid: &Grid, from: Cell, (dx, dy): (i32, i32), goal: Cell) -> Option<Cell> {
    let (mut x, mut y) = (from.x, from.y);
    loop {
        if !grid.open(x + dx, y + dy) {
            return None;
        }
        x += dx;
        y += dy;
        if x == goal.x && y == goal.y {
            return Some(goal);
        }
        // A side cell that is open here but was walled off one step back can
        // only be reached optimally by turning at this cell.
        let forced = if dx != 0 {
            (grid.open(x, y - 1) && !grid.open(x - dx, y - 1))
                || (grid.open(x, y + 1) && !grid.open(x - dx, y + 1))
        } else {
            (grid.open(x - 1, y) && !grid.open(x - 1, y - dy))
                || (grid.open(x + 1, y) && !grid.open(x + 1, y - dy))
        };
        if forced {
            return Some(Cell::new(x, y));
        }
    }
}

/// The next jump point from `from` in `direction`, if any.
fn jump(grid: &Grid, from: Cell, direction: (i32, i32), goal: Cell) -> Option<Cell> {
    let (dx, dy) = direction;
    if dx == 0 && dy == 0 {
        return None;
    }
    if dx == 0 || dy == 0 {
        return jump_straight(grid, from, direction, goal);
    }
    let (mut x, mut y) = (from.x, from.y);
    loop {
        if !grid.open(x + dx, y) || !grid.open(x, y + dy) || !grid.open(x + dx, y + dy) {
            return None;
        }
        x += dx;
        y += dy;
        let here = Cell::new(x, y);
        if here == goal
            || jump_straight(grid, here, (dx, 0), goal).is_some()
            || jump_straight(grid, here, (0, dy), goal).is_some()
        {
            return Some(here);
        }
    }
}

/// A flow field over a grid: for every cell, the distance to the nearest
/// goal and the neighbouring cell to step to.
///
/// Build it once per goal set; any number of agents then steer by reading
/// their own cell.
#[derive(Default)]
pub struct FlowField {
    field: DistanceField,
    goals: Vec<u32>,
    width: u32,
    height: u32,
    version: u64,
}

impl FlowField {
    /// An empty field.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes the field toward `goals`, reusing the buffers. Goals that
    /// are blocked or outside the grid are ignored.
    pub fn build(&mut self, grid: &Grid, goals: &[Cell], connectivity: Connectivity) {
        self.goals.clear();
        self.goals.extend(
            goals
                .iter()
                .filter(|&&c| grid.is_walkable(c))
                .filter_map(|&c| grid.node(c)),
        );
        self.width = grid.width;
        self.height = grid.height;
        self.version = grid.version;
        self.field
            .build(&grid.graph(connectivity), &self.goals, None);
    }

    fn node(&self, cell: Cell) -> Option<u32> {
        (cell.x >= 0
            && cell.y >= 0
            && (cell.x as u32) < self.width
            && (cell.y as u32) < self.height)
            .then(|| cell.y as u32 * self.width + cell.x as u32)
    }

    /// A digest of the field: every distance and next cell, and the grid
    /// version it was built from.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(u64::from(self.width) << 32 | u64::from(self.height));
        hash.word(self.version);
        hash.word(self.field.digest());
        hash.finish()
    }

    /// The path cost from `cell` to the nearest goal, or `None` when no goal
    /// is reachable.
    #[must_use]
    pub fn distance(&self, cell: Cell) -> Option<Fixed> {
        self.field.distance(self.node(cell)?)
    }

    /// The cell to step to from `cell`; `None` at a goal and where no goal is
    /// reachable.
    #[must_use]
    pub fn next_cell(&self, cell: Cell) -> Option<Cell> {
        let next = self.field.next_hop(self.node(cell)?)?;
        Some(Cell::new(
            (next % self.width) as i32,
            (next / self.width) as i32,
        ))
    }

    /// The unit direction to move in from `cell`, in cell axes; zero at a
    /// goal and where no goal is reachable.
    #[must_use]
    pub fn direction(&self, cell: Cell) -> Vec2 {
        let Some(next) = self.next_cell(cell) else {
            return Vec2::ZERO;
        };
        let (dx, dy) = (next.x - cell.x, next.y - cell.y);
        if dx != 0 && dy != 0 {
            let unit = div_or(Fixed::ONE, SQRT2, Fixed::ONE);
            Vec2::new(unit * Fixed::from_int(dx), unit * Fixed::from_int(dy))
        } else {
            Vec2::from_ints(dx, dy)
        }
    }

    /// The grid version this field was built from; compare with
    /// [`Grid::version`] to see whether it is stale.
    #[must_use]
    pub fn grid_version(&self) -> u64 {
        self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maze(rows: &[&str]) -> Grid {
        let mut grid = Grid::new(rows[0].len() as u32, rows.len() as u32);
        for (y, row) in rows.iter().enumerate() {
            for (x, ch) in row.bytes().enumerate() {
                grid.set_blocked(Cell::new(x as i32, y as i32), ch == b'#');
            }
        }
        grid
    }

    #[test]
    fn four_connected_path_has_the_known_length() {
        let grid = maze(&[
            ".....", //
            ".###.", //
            ".#...", //
            ".#.#.", //
            "...#.",
        ]);
        let mut search = Search::new();
        let mut path = Vec::new();
        let cost = grid.find_path(
            &mut search,
            Cell::new(0, 4),
            Cell::new(4, 4),
            Connectivity::Four,
            &mut path,
        );
        // Around the wall: (2,4) (2,3) (2,2) (3,2) (4,2) (4,3) (4,4).
        assert_eq!(cost, Some(Fixed::from_int(8)));
        assert_eq!(path.len(), 9);
        assert!(path.iter().all(|&c| grid.is_walkable(c)));
    }

    #[test]
    fn diagonals_never_cut_a_corner() {
        let grid = maze(&[
            "..", //
            "#.",
        ]);
        let mut search = Search::new();
        let mut path = Vec::new();
        // (0,0) -> (1,1): the diagonal would clip the blocked cell (0,1).
        let cost = grid.find_path(
            &mut search,
            Cell::new(0, 0),
            Cell::new(1, 1),
            Connectivity::Eight,
            &mut path,
        );
        assert_eq!(cost, Some(Fixed::from_int(2)));
        assert_eq!(path, [Cell::new(0, 0), Cell::new(1, 0), Cell::new(1, 1)]);
        assert!(!grid.line_of_sight(Cell::new(0, 0), Cell::new(1, 1)));

        let open = Grid::new(3, 3);
        let cost = open.find_path(
            &mut search,
            Cell::new(0, 0),
            Cell::new(2, 2),
            Connectivity::Eight,
            &mut path,
        );
        assert_eq!(cost, Some(SQRT2 + SQRT2));
    }

    #[test]
    fn jump_search_matches_a_star_on_scattered_obstacles() {
        let mut rng = Rng::new(
            renew_rng::Seed::from_u64(7),
            renew_rng::StreamId::from_name("grid"),
        );
        let mut grid = Grid::new(48, 48);
        for _ in 0..600 {
            let cell = grid.random_walkable(&mut rng).unwrap();
            grid.set_blocked(cell, true);
        }
        let mut search = Search::new();
        let mut jumps = JumpSearch::new();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for _ in 0..60 {
            let start = grid.random_walkable(&mut rng).unwrap();
            let goal = grid.random_walkable(&mut rng).unwrap();
            let exact = grid.find_path(&mut search, start, goal, Connectivity::Eight, &mut a);
            let jumped = jumps.find_path(&grid, start, goal, &mut b);
            assert_eq!(exact, jumped, "{start:?} -> {goal:?}");
            if jumped.is_some() {
                assert_eq!(grid.first_blocked(&b), None);
                assert_eq!((b[0], b[b.len() - 1]), (start, goal));
            }
        }
    }

    #[test]
    fn stamping_invalidates_and_smoothing_keeps_line_of_sight() {
        let mut grid = Grid::new(16, 16);
        let mut search = Search::new();
        let mut path = Vec::new();
        grid.find_path(
            &mut search,
            Cell::new(0, 8),
            Cell::new(15, 8),
            Connectivity::Eight,
            &mut path,
        );
        assert_eq!(grid.first_blocked(&path), None);
        let version = grid.version();
        grid.stamp_obstacle(Cell::new(7, 0), Cell::new(8, 12));
        grid.stamp_obstacle(Cell::new(7, 4), Cell::new(8, 9));
        assert_ne!(grid.version(), version);
        assert!(grid.first_blocked(&path).is_some());
        grid.unstamp_obstacle(Cell::new(7, 4), Cell::new(8, 9));
        assert!(
            !grid.is_walkable(Cell::new(7, 8)),
            "the other stamp remains"
        );

        let cost = grid.find_path(
            &mut search,
            Cell::new(0, 8),
            Cell::new(15, 8),
            Connectivity::Eight,
            &mut path,
        );
        assert!(cost.is_some());
        let full = path.len();
        grid.smooth_path(&mut path);
        assert!(path.len() < full);
        assert_eq!(grid.first_blocked(&path), None);
    }

    #[test]
    fn flow_field_agrees_with_search() {
        let grid = maze(&[
            "......", //
            ".####.", //
            "......",
        ]);
        let mut field = FlowField::new();
        field.build(&grid, &[Cell::new(5, 2)], Connectivity::Four);
        let mut search = Search::new();
        let mut path = Vec::new();
        let cost = grid.find_path(
            &mut search,
            Cell::new(0, 0),
            Cell::new(5, 2),
            Connectivity::Four,
            &mut path,
        );
        assert_eq!(field.distance(Cell::new(0, 0)), cost);
        let mut cell = Cell::new(0, 0);
        let mut steps = 0;
        while let Some(next) = field.next_cell(cell) {
            cell = next;
            steps += 1;
        }
        assert_eq!((cell, steps), (Cell::new(5, 2), 7));
        assert_eq!(field.distance(Cell::new(2, 1)), None);
    }

    #[test]
    fn accessors_report_the_layout_and_versions() {
        let grid = Grid::new(4, 3).with_layout(Vec2::from_ints(10, 20), Fixed::from_int(2));
        assert_eq!(grid.cell_size(), Fixed::from_int(2));
        assert_eq!(grid.cell_at(Vec2::from_ints(11, 21)), Some(Cell::new(0, 0)));
        assert_eq!(grid.cell_at(Vec2::from_ints(9, 21)), None);
        // A grid with no width has only the default cell.
        assert_eq!(Grid::new(0, 5).cell(7), Cell::default());

        let mut field = FlowField::new();
        let empty = field.digest();
        assert_eq!(field.grid_version(), 0);
        field.build(&grid, &[Cell::new(3, 2)], Connectivity::Eight);
        assert_eq!(field.grid_version(), grid.version());
        assert_ne!(field.digest(), empty);
        let first = field.digest();
        field.build(&grid, &[Cell::new(0, 0)], Connectivity::Eight);
        assert_ne!(field.digest(), first);
        field.build(&grid, &[Cell::new(3, 2)], Connectivity::Eight);
        assert_eq!(field.digest(), first);
    }

    #[test]
    fn a_flow_field_points_nowhere_from_a_goal_or_outside_the_grid() {
        let grid = maze(&["...", "..."]);
        let mut field = FlowField::new();
        field.build(&grid, &[Cell::new(2, 0)], Connectivity::Four);
        assert_eq!(field.direction(Cell::new(2, 0)), Vec2::ZERO);
        assert_eq!(field.direction(Cell::new(-1, 0)), Vec2::ZERO);
        assert_eq!(field.direction(Cell::new(0, 0)), Vec2::from_ints(1, 0));
        assert_eq!(field.distance(Cell::new(9, 9)), None);
        assert_eq!(field.next_cell(Cell::new(0, 9)), None);
        // A diagonal step is a unit vector, not a vector of length root two.
        field.build(&grid, &[Cell::new(1, 1)], Connectivity::Eight);
        let d = field.direction(Cell::new(0, 0));
        assert_eq!(d.x, d.y);
        assert!(d.x > Fixed::ZERO);
        assert!((d.length() - Fixed::ONE).abs() < Fixed::from_ratio(1, 100));
    }

    #[test]
    fn a_circle_obstacle_partly_off_the_grid_stamps_only_the_cells_on_it() {
        let mut grid = Grid::new(6, 6);
        let version = grid.version();
        grid.stamp_circle(Vec2::from_ints(0, 0), Fixed::from_int(2), true);
        assert_ne!(grid.version(), version);
        assert!(!grid.is_walkable(Cell::new(0, 0)));
        assert!(!grid.is_walkable(Cell::new(1, 0)));
        assert!(grid.is_walkable(Cell::new(3, 3)));
        grid.stamp_circle(Vec2::from_ints(0, 0), Fixed::from_int(2), false);
        assert!(grid.is_walkable(Cell::new(0, 0)));
        // Nothing under it: nothing changes.
        let version = grid.version();
        grid.stamp_circle(Vec2::from_ints(-50, -50), Fixed::from_int(2), true);
        assert_eq!(grid.version(), version);
    }

    #[test]
    fn the_nearest_walkable_cell_is_looked_for_ring_by_ring_and_up_to_a_limit() {
        let mut grid = Grid::new(9, 9);
        grid.stamp_obstacle(Cell::new(2, 2), Cell::new(6, 6));
        // The middle is three rings from open ground.
        assert_eq!(grid.nearest_walkable(Cell::new(4, 4), 2), None);
        let found = grid.nearest_walkable(Cell::new(4, 4), 3).unwrap();
        assert!(grid.is_walkable(found));
        assert_eq!(found, Cell::new(4, 1));
        // From outside the grid the first ring that touches it is used.
        assert_eq!(
            grid.nearest_walkable(Cell::new(-3, 0), 8),
            Some(Cell::new(0, 0))
        );
        assert_eq!(grid.nearest_walkable(Cell::new(-30, 0), 8), None);
    }

    #[test]
    fn a_jump_search_works_on_after_its_generation_counter_wraps() {
        let grid = maze(&["....", ".##.", "...."]);
        let mut jumps = JumpSearch::new();
        let mut path = Vec::new();
        let expected = jumps.find_path(&grid, Cell::new(0, 1), Cell::new(3, 1), &mut path);
        assert!(expected.is_some());
        assert!(jumps.expanded() > 0);
        let expected_path = path.clone();
        jumps.generation = u32::MAX;
        let cost = jumps.find_path(&grid, Cell::new(0, 1), Cell::new(3, 1), &mut path);
        assert_eq!(jumps.generation, 1);
        assert_eq!(cost, expected);
        assert_eq!(path, expected_path);
    }

    #[test]
    fn a_jump_needs_a_direction() {
        let grid = Grid::new(4, 4);
        assert_eq!(jump(&grid, Cell::new(1, 1), (0, 0), Cell::new(3, 3)), None);
    }

    #[test]
    fn a_grid_digest_follows_its_contents() {
        let mut grid = Grid::new(4, 4);
        let before = grid.digest();
        assert_eq!(Grid::new(4, 4).digest(), before);
        grid.set_blocked(Cell::new(1, 1), true);
        assert_ne!(grid.digest(), before);
    }
}
