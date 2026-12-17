//! What a crowd walks on: the interface between agents and a walkable
//! representation, with implementations for the open plane and for grids.

use renew_fixed::{Fixed, Vec2};

use crate::NONE;
use crate::grid::{Cell, Connectivity, Grid};
use crate::navmesh::{MeshPlan, PathPoint};
use crate::search::{Search, SearchStatus};
use crate::service::PathOutcome;

/// One turning point of an agent's path, in the navigation plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corner {
    /// Where to go.
    pub position: Vec2,
    /// The surface's location hint at this corner (for a navigation mesh,
    /// the polygon); [`NONE`] when the surface has none.
    pub hint: u32,
    /// True when the stretch that ends at this corner leaves the surface (an
    /// off-mesh link such as a jump or a door). The agent then moves straight
    /// to the corner without consulting the surface.
    pub link: bool,
    /// A caller-defined label carried along with the corner (a crossing, a
    /// stair, a kind of ground). The crowd does not interpret it.
    pub tag: u8,
}

impl Corner {
    /// An ordinary corner at `position` with no hint and no tag.
    #[must_use]
    pub const fn at(position: Vec2) -> Self {
        Self {
            position,
            hint: NONE,
            link: false,
            tag: 0,
        }
    }
}

/// A request for a path across a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathQuery {
    /// The hint of the starting point, as [`Surface::locate`] gave it.
    pub hint: u32,
    /// Where the path starts.
    pub from: Vec2,
    /// Where it should end.
    pub to: Vec2,
    /// The height the walker stands at, as given to [`Surface::locate`];
    /// used to find the start again when `hint` no longer names it.
    pub from_height: Option<Fixed>,
    /// The height of the target, to choose between floors that overlap;
    /// `None` takes the floor under the target nearest the start's own
    /// height.
    pub to_height: Option<Fixed>,
    /// The most nodes the search may expand before it settles for the path
    /// to the nearest place it found. Zero means no limit.
    pub max_expansions: u32,
}

/// What one call of [`Surface::advance_path`] achieved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathStep {
    /// Node expansions spent in this call.
    pub used: u32,
    /// `None` while the search needs more calls; otherwise how it ended,
    /// with the corners written when the outcome is not
    /// [`PathOutcome::NoPath`].
    pub outcome: Option<PathOutcome>,
}

/// The working state of a path search: the search itself, what the surface
/// needs to finish it, and the buffers it fills.
///
/// It belongs to the caller of [`Surface::start_path`] and
/// [`Surface::advance_path`] (a [`crate::Crowd`] keeps one), not to the
/// surface, so that a search spread over many steps survives the surface
/// value that began it. Surfaces borrow their grid or mesh and are usually
/// made afresh each step. A search carries on across changes to a grid (its
/// result may be out of date, like any path made before a change); a
/// change to a mesh's version or to the area filter starts it again, since
/// polygon ids and costs may no longer mean what they did.
#[derive(Default)]
pub struct PathScratch {
    pub(crate) search: Search,
    pub(crate) plan: Plan,
    pub(crate) cells: Vec<Cell>,
    pub(crate) nodes: Vec<u32>,
    pub(crate) points: Vec<PathPoint>,
}

/// What a surface needs to carry a search on, and what it was begun on.
#[derive(Clone, Copy, Default)]
pub(crate) enum Plan {
    /// No search under way.
    #[default]
    Idle,
    /// A grid search between two cells, on a grid of this width, height and
    /// connectivity.
    Grid {
        start: Cell,
        goal: Cell,
        shape: (u32, u32, Connectivity),
    },
    /// A mesh search, on a mesh of this version and polygon count, with an
    /// area filter of this fingerprint.
    Mesh {
        plan: MeshPlan,
        shape: (u64, usize, u64),
    },
}

impl PathScratch {
    /// Empty working state; buffers are sized on first use and then kept.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a search is under way.
    #[must_use]
    pub fn is_searching(&self) -> bool {
        !matches!(self.plan, Plan::Idle)
    }

    /// Nodes expanded by the search under way (or the last one).
    #[must_use]
    pub fn expanded(&self) -> u32 {
        self.search.expanded()
    }

    /// Drops the search under way, keeping the buffers.
    pub fn clear(&mut self) {
        self.plan = Plan::Idle;
    }

    /// The underlying search, for a surface of the caller's own that runs
    /// [`Search::begin`] and [`Search::advance`] over its own graph.
    pub fn search_mut(&mut self) -> &mut Search {
        &mut self.search
    }
}

/// A walkable representation as a crowd sees it.
///
/// The `hint` is an opaque location token the surface hands out and receives
/// back (a polygon id on a navigation mesh), so that a surface with several
/// floors knows which one an agent is on. A crowd calls
/// [`Surface::locate`] for each agent at the start of every step; the other
/// methods may rely on the hint it returned.
pub trait Surface {
    /// Confirms or finds where an agent stands. `hint` is what the agent
    /// carried from the previous step ([`NONE`] for a new or teleported
    /// agent) and is the first guess; `height` is the last height the
    /// surface reported for it, or the height it was placed at, if any.
    /// Returns the hint to use, or [`NONE`] when the point is not on the
    /// surface. The default keeps the hint: a flat surface has nothing to
    /// look up.
    fn locate(&mut self, hint: u32, position: Vec2, height: Option<Fixed>) -> u32 {
        let _ = (position, height);
        hint
    }

    /// The height of the surface under a located point, on the world's up
    /// axis. Zero for a surface that is a plane.
    fn height(&mut self, hint: u32, position: Vec2) -> Fixed {
        let _ = (hint, position);
        Fixed::ZERO
    }

    /// Moves a point from `from` towards `to`, stopping at or sliding along
    /// whatever cannot be walked through. Returns where it ends up and the
    /// hint there. The result is always on the surface.
    fn move_along(&mut self, hint: u32, from: Vec2, to: Vec2) -> (Vec2, u32);

    /// Whether an agent at `from`, on its way to `to` by way of `via`, may
    /// walk straight to `to` instead: the straight walk must be unobstructed
    /// and must not cost more than the two legs it replaces, so that ground
    /// the path went round on purpose is not cut across. The default only
    /// checks, with [`Surface::move_along`], that the walk gets there.
    fn can_skip(&mut self, hint: u32, from: Vec2, via: Vec2, to: Vec2) -> bool {
        let _ = via;
        self.move_along(hint, from, to).0 == to
    }

    /// Starts searching for a path, in `scratch`; any search it held is
    /// dropped. The default does nothing, for surfaces that answer at once.
    fn start_path(&mut self, query: &PathQuery, scratch: &mut PathScratch) {
        let _ = (query, scratch);
    }

    /// Continues the search for `query` held in `scratch`, expanding at most
    /// `budget` nodes. When it finishes, `out` (cleared first) receives the
    /// turning points: the start is left out, the last corner is the target
    /// or the reachable point nearest it. A surface given a scratch with no
    /// search for it, or one begun on a world that has since changed in a
    /// way that matters, starts the search again from `query`.
    fn advance_path(
        &mut self,
        query: &PathQuery,
        budget: u32,
        scratch: &mut PathScratch,
        out: &mut Vec<Corner>,
    ) -> PathStep;

    /// Finds a whole path in one call, without limits; `false` when there is
    /// none. A convenience over [`Surface::start_path`] and
    /// [`Surface::advance_path`] for use outside a crowd; this default
    /// allocates its working state on every call.
    fn find_corners(&mut self, hint: u32, from: Vec2, to: Vec2, out: &mut Vec<Corner>) -> bool {
        corners_with(self, &mut PathScratch::new(), hint, from, to, out)
    }
}

/// [`Surface::find_corners`] with the working state supplied.
pub(crate) fn corners_with<S: Surface + ?Sized>(
    surface: &mut S,
    scratch: &mut PathScratch,
    hint: u32,
    from: Vec2,
    to: Vec2,
    out: &mut Vec<Corner>,
) -> bool {
    let query = PathQuery {
        hint,
        from,
        to,
        from_height: None,
        to_height: None,
        max_expansions: 0,
    };
    surface.start_path(&query, scratch);
    // One call with an unlimited budget finishes any honest search; the
    // bound only keeps a surface that never answers from hanging.
    for _ in 0..64 {
        if let Some(outcome) = surface.advance_path(&query, u32::MAX, scratch, out).outcome {
            return outcome != PathOutcome::NoPath;
        }
    }
    scratch.clear();
    out.clear();
    false
}

/// The unobstructed plane: every move succeeds and every path is one
/// straight line.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenPlane;

impl Surface for OpenPlane {
    fn move_along(&mut self, hint: u32, _from: Vec2, to: Vec2) -> (Vec2, u32) {
        (to, hint)
    }

    fn advance_path(
        &mut self,
        query: &PathQuery,
        _budget: u32,
        _scratch: &mut PathScratch,
        out: &mut Vec<Corner>,
    ) -> PathStep {
        out.clear();
        out.push(Corner::at(query.to));
        PathStep {
            used: 1,
            outcome: Some(PathOutcome::Complete),
        }
    }
}

/// A [`Grid`] as a crowd surface: paths are found with A* and smoothed by
/// line of sight, and movement slides along blocked cells.
pub struct GridSurface<'a> {
    grid: &'a Grid,
    connectivity: Connectivity,
    snap_radius: u32,
    /// Working state for [`Surface::find_corners`].
    own: PathScratch,
}

impl<'a> GridSurface<'a> {
    /// A surface over `grid`. Path ends that fall on blocked cells snap to
    /// the nearest walkable cell within eight cells.
    #[must_use]
    pub fn new(grid: &'a Grid, connectivity: Connectivity) -> Self {
        Self {
            grid,
            connectivity,
            snap_radius: 8,
            own: PathScratch::new(),
        }
    }

    /// Sets how far, in cells, a blocked path end may snap to a walkable
    /// cell.
    #[must_use]
    pub fn with_snap_radius(mut self, cells: u32) -> Self {
        self.snap_radius = cells;
        self
    }

    /// What a search begun on this surface must find again to carry on.
    fn shape(&self) -> (u32, u32, Connectivity) {
        (self.grid.width(), self.grid.height(), self.connectivity)
    }

    fn can_step(&self, from: Vec2, to: Vec2) -> bool {
        let Some(target) = self.grid.cell_at(to) else {
            return false;
        };
        if !self.grid.is_walkable(target) {
            return false;
        }
        match self.grid.cell_at(from) {
            // Covers the diagonal case: both cells beside the shared corner
            // must be open, and longer steps must not skip over a wall.
            Some(origin) if self.grid.is_walkable(origin) => {
                self.grid.line_of_sight(origin, target)
            }
            // Standing on a cell that has just been blocked, or outside the
            // grid: any walkable cell is a way out.
            _ => true,
        }
    }
}

impl Surface for GridSurface<'_> {
    fn move_along(&mut self, hint: u32, from: Vec2, to: Vec2) -> (Vec2, u32) {
        if self.can_step(from, to) {
            return (to, hint);
        }
        // Blocked: keep whichever axis of the move is still free.
        let along_x = Vec2::new(to.x, from.y);
        if along_x != from && self.can_step(from, along_x) {
            return (along_x, hint);
        }
        let along_y = Vec2::new(from.x, to.y);
        if along_y != from && self.can_step(from, along_y) {
            return (along_y, hint);
        }
        (from, hint)
    }

    fn can_skip(&mut self, _hint: u32, from: Vec2, via: Vec2, to: Vec2) -> bool {
        if !self.can_step(from, to) {
            return false;
        }
        let grid = self.grid;
        if grid.has_uniform_cost() {
            return true;
        }
        // Dearer ground: the straight walk must not cost more than the way
        // round that the search chose.
        let (Some(a), Some(b), Some(c)) = (grid.cell_at(from), grid.cell_at(via), grid.cell_at(to))
        else {
            return false;
        };
        match (
            grid.line_cost(a, c),
            grid.line_cost(a, b),
            grid.line_cost(b, c),
        ) {
            (Some(direct), Some(first), Some(second)) => direct <= first + second,
            _ => false,
        }
    }

    fn start_path(&mut self, query: &PathQuery, scratch: &mut PathScratch) {
        let grid = self.grid;
        let snap = |point: Vec2| {
            let cell = grid.cell_at(point)?;
            grid.nearest_walkable(cell, self.snap_radius)
        };
        let shape = self.shape();
        scratch.plan = match (snap(query.from), snap(query.to)) {
            (Some(start), Some(goal)) => {
                grid.node(start)
                    .zip(grid.node(goal))
                    .map_or(Plan::Idle, |(a, b)| {
                        scratch.search.begin(&grid.graph(self.connectivity), a, b);
                        Plan::Grid { start, goal, shape }
                    })
            }
            _ => Plan::Idle,
        };
    }

    fn advance_path(
        &mut self,
        query: &PathQuery,
        budget: u32,
        scratch: &mut PathScratch,
        out: &mut Vec<Corner>,
    ) -> PathStep {
        out.clear();
        let grid = self.grid;
        let fits = |plan: &Plan| matches!(plan, Plan::Grid { shape, .. } if *shape == self.shape());
        if !fits(&scratch.plan) {
            // Not begun here, or on a grid of another shape: begin again.
            self.start_path(query, scratch);
        }
        let Plan::Grid { start, goal, .. } = scratch.plan else {
            return PathStep {
                used: 1,
                outcome: Some(PathOutcome::NoPath),
            };
        };
        let search = &mut scratch.search;
        let before = search.expanded();
        let mut step = budget;
        let mut limited = false;
        if query.max_expansions > 0 {
            let left = query.max_expansions.saturating_sub(before);
            if left <= step {
                step = left;
                limited = true;
            }
        }
        let status = search.advance(&grid.graph(self.connectivity), step);
        let used = search.expanded() - before;
        let nodes = &mut scratch.nodes;
        let reached = match status {
            SearchStatus::InProgress if !limited => {
                return PathStep {
                    used,
                    outcome: None,
                };
            }
            SearchStatus::Found => search.path(nodes).is_some(),
            _ => false,
        };
        scratch.plan = Plan::Idle;
        // Walled off, or out of budget: go as near as the search got.
        if !reached && search.partial_path(nodes).is_none() {
            return PathStep {
                used,
                outcome: Some(PathOutcome::NoPath),
            };
        }
        let cells = &mut scratch.cells;
        cells.clear();
        cells.extend(nodes.iter().map(|&node| grid.cell(node)));
        let end = cells.last().copied().unwrap_or(goal);
        grid.smooth_path(cells);
        out.extend(
            cells
                .iter()
                .skip(1)
                .map(|&cell| Corner::at(grid.cell_centre(cell))),
        );
        // Finish on the exact target when it lies in the last cell.
        let on_target = grid.cell_at(query.to) == Some(end);
        if on_target {
            if start == end {
                out.push(Corner::at(query.to));
            } else if let Some(last) = out.last_mut() {
                last.position = query.to;
            }
        } else if start == end {
            out.push(Corner::at(grid.cell_centre(end)));
        }
        PathStep {
            used,
            outcome: Some(if reached && on_target {
                PathOutcome::Complete
            } else {
                PathOutcome::Partial
            }),
        }
    }

    fn find_corners(&mut self, hint: u32, from: Vec2, to: Vec2, out: &mut Vec<Corner>) -> bool {
        let mut own = core::mem::take(&mut self.own);
        let found = corners_with(self, &mut own, hint, from, to, out);
        self.own = own;
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: i32, y: i32) -> Vec2 {
        Vec2::new(
            Fixed::from_int(x) + Fixed::from_ratio(1, 2),
            Fixed::from_int(y) + Fixed::from_ratio(1, 2),
        )
    }

    fn query(from: Vec2, to: Vec2) -> PathQuery {
        PathQuery {
            hint: NONE,
            from,
            to,
            from_height: None,
            to_height: None,
            max_expansions: 0,
        }
    }

    /// A surface that never finishes a search, and moves only if allowed.
    struct Stub {
        moves: bool,
    }

    impl Surface for Stub {
        fn move_along(&mut self, hint: u32, from: Vec2, to: Vec2) -> (Vec2, u32) {
            (if self.moves { to } else { from }, hint)
        }

        fn advance_path(
            &mut self,
            _query: &PathQuery,
            _budget: u32,
            _scratch: &mut PathScratch,
            out: &mut Vec<Corner>,
        ) -> PathStep {
            out.push(Corner::at(Vec2::ZERO));
            PathStep {
                used: 1,
                outcome: None,
            }
        }
    }

    #[test]
    fn a_surface_that_never_answers_gives_up_with_no_path() {
        let mut out = vec![Corner::at(Vec2::ONE)];
        assert!(!Stub { moves: true }.find_corners(NONE, Vec2::ZERO, Vec2::ONE, &mut out));
        assert_eq!(out, []);
    }

    #[test]
    fn the_default_behaviour_of_a_surface_is_a_flat_open_one() {
        let mut flat = OpenPlane;
        assert_eq!(flat.locate(5, Vec2::ZERO, None), 5);
        assert_eq!(flat.height(5, Vec2::ZERO), Fixed::ZERO);
        let (a, b, c) = (Vec2::ZERO, Vec2::from_ints(1, 1), Vec2::from_ints(2, 0));
        assert!(flat.can_skip(NONE, a, b, c));
        assert!(Stub { moves: true }.can_skip(NONE, a, b, c));
        let mut out = Vec::new();
        assert!(flat.find_corners(NONE, a, c, &mut out));
        assert_eq!(out, [Corner::at(c)]);
        // A step that stops short is not one to skip to.
        assert!(!Stub { moves: false }.can_skip(NONE, a, b, c));
    }

    #[test]
    fn a_grid_search_is_tracked_in_the_scratch_until_it_ends() {
        let grid = Grid::new(20, 1);
        let mut surface = GridSurface::new(&grid, Connectivity::Four);
        let mut scratch = PathScratch::new();
        let q = query(point(0, 0), point(19, 0));
        assert!(!scratch.is_searching());
        surface.start_path(&q, &mut scratch);
        assert!(scratch.is_searching());
        assert_eq!(scratch.expanded(), 0);
        assert_eq!(scratch.search_mut().status(), SearchStatus::InProgress);
        let mut out = Vec::new();
        let step = surface.advance_path(&q, 3, &mut scratch, &mut out);
        assert_eq!((step.used, step.outcome), (3, None));
        assert_eq!(scratch.expanded(), 3);
        let step = surface.advance_path(&q, u32::MAX, &mut scratch, &mut out);
        assert_eq!(step.outcome, Some(PathOutcome::Complete));
        assert!(!scratch.is_searching());
        assert_eq!(out.last().map(|c| c.position), Some(q.to));
        // Cleared by hand, a search is dropped but the buffers stay.
        surface.start_path(&q, &mut scratch);
        scratch.clear();
        assert!(!scratch.is_searching());
    }

    #[test]
    fn a_path_from_outside_the_grid_has_no_answer() {
        let grid = Grid::new(4, 4);
        let mut surface = GridSurface::new(&grid, Connectivity::Eight).with_snap_radius(0);
        let mut out = vec![Corner::at(Vec2::ONE)];
        assert!(!surface.find_corners(NONE, Vec2::from_ints(-9, -9), point(1, 1), &mut out));
        assert_eq!(out, []);
        let mut scratch = PathScratch::new();
        let q = query(point(1, 1), Vec2::from_ints(40, 40));
        let step = surface.advance_path(&q, 100, &mut scratch, &mut out);
        assert_eq!(step.outcome, Some(PathOutcome::NoPath));
    }

    #[test]
    fn a_walled_off_goal_leads_to_the_nearest_reachable_point() {
        let mut grid = Grid::new(4, 1);
        grid.set_blocked(Cell::new(1, 0), true);
        let mut surface = GridSurface::new(&grid, Connectivity::Eight).with_snap_radius(0);
        let mut out = Vec::new();
        assert!(surface.find_corners(NONE, point(0, 0), point(3, 0), &mut out));
        // Stuck in the first cell, the walk ends at its centre.
        assert_eq!(out, [Corner::at(point(0, 0))]);
    }

    #[test]
    fn a_blocked_goal_snaps_to_open_ground_and_a_move_into_a_wall_is_refused() {
        let mut grid = Grid::new(6, 3);
        grid.set_blocked(Cell::new(4, 1), true);
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let mut out = Vec::new();
        assert!(surface.find_corners(NONE, point(0, 1), point(4, 1), &mut out));
        let last = out.last().unwrap().position;
        assert_ne!(grid.cell_at(last), Some(Cell::new(4, 1)));
        assert!(grid.is_walkable(grid.cell_at(last).unwrap()));

        assert_eq!(
            surface.move_along(NONE, point(3, 1), point(4, 1)).0,
            point(3, 1)
        );
        assert!(!surface.can_skip(NONE, point(3, 1), point(3, 0), point(4, 1)));
        assert!(!surface.can_skip(NONE, point(3, 1), point(3, 0), Vec2::from_ints(-5, 1)));
    }

    #[test]
    fn skipping_across_dear_ground_is_refused_when_the_way_round_is_cheaper() {
        let mut grid = Grid::new(5, 3);
        for x in 1..4 {
            grid.set_cost(Cell::new(x, 1), Fixed::from_int(9));
        }
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let (from, to) = (point(0, 1), point(4, 1));
        // Round by the open row above, the long way is cheaper than the
        // straight walk over the dear cells.
        assert!(!surface.can_skip(NONE, from, point(2, 0), to));
        // Over open ground the straight walk is as cheap as any.
        assert!(surface.can_skip(NONE, point(0, 0), point(2, 0), point(4, 0)));
        // A via point off the grid cannot be costed, so nothing is skipped.
        assert!(!surface.can_skip(NONE, from, Vec2::from_ints(-3, 1), to));
    }

    #[test]
    fn a_via_point_behind_a_wall_cannot_be_costed_so_nothing_is_skipped() {
        let mut grid = Grid::new(5, 3);
        grid.set_cost(Cell::new(3, 2), Fixed::from_int(3));
        grid.set_blocked(Cell::new(1, 0), true);
        grid.set_blocked(Cell::new(1, 1), true);
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        // The straight walk along the bottom row is open, the leg to the via
        // point beyond the wall is not.
        assert!(!surface.can_skip(NONE, point(0, 2), point(2, 0), point(4, 2)));
    }
}
