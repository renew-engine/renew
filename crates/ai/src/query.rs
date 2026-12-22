//! Environment queries: generate candidate positions around the querier, a target or a point,
//! filter and score them with tests, and pick one.
//!
//! A query is defined once ([`EnvQuery`]) and run against the caller's world through
//! [`QueryWorld`]: projection onto walkable ground, line of sight, path cost and game values.
//! [`NavMeshWorld`] answers projection and path cost from a navigation mesh. Tests run in a
//! fixed order: filters before scoring-only tests, and within each, cheap tests (distance,
//! direction, game values) before line checks and path searches, so the expensive tests see only
//! the items that survived the cheap ones.

use core::num::NonZeroU32;

use renew_fixed::{Angle, Fixed, Vec3};
use renew_nav::{AreaFilter, NavMesh, PathPoint, Search};
use renew_rng::Rng;

use crate::{AiError, Curve, DebugKind, DebugSnapshot, EntityId, InputId, unit};

/// The most items one query considers.
pub const MAX_QUERY_ITEMS: usize = 4096;

/// A place a query measures from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryContext {
    /// The querier's position.
    Querier,
    /// The target's position (items or tests that need it are dropped when there is none).
    Target,
    /// A fixed point.
    Point(Vec3),
}

/// A reference direction for [`TestKind::Dot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Where the querier faces.
    QuerierForward,
    /// From the querier toward the target.
    TowardTarget,
    /// From the target toward the querier.
    FromTarget,
}

/// A candidate: a position, and the entity it stands for when it came from the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct QueryItem {
    /// Where the candidate is.
    pub position: Vec3,
    /// The entity, for caller-supplied items.
    pub entity: Option<EntityId>,
}

/// What a query run knows about the situation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryInput<'a> {
    /// The querier's position.
    pub querier: Vec3,
    /// The querier's facing (any length; zero means no facing).
    pub forward: Vec3,
    /// The target's position, if there is one.
    pub target: Option<Vec3>,
    /// Items for [`Generator::Items`]: cover points, pickups, other agents.
    pub items: &'a [QueryItem],
}

/// How candidates are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Generator {
    /// `count` points evenly round a circle.
    Ring {
        /// The centre.
        around: QueryContext,
        /// Circle radius.
        radius: Fixed,
        /// Number of points.
        count: u16,
    },
    /// Rings from `inner` to `outer` radius, `per_ring` points each, alternate rings turned
    /// half a step so the points interleave. One ring sits half-way between the radii.
    Donut {
        /// The centre.
        around: QueryContext,
        /// Radius of the innermost ring.
        inner: Fixed,
        /// Radius of the outermost ring.
        outer: Fixed,
        /// Number of rings.
        rings: u16,
        /// Points on each ring.
        per_ring: u16,
    },
    /// A square grid in the horizontal plane, `spacing` apart, centred on the context and
    /// reaching at most `half_extent` from it on each side.
    Grid {
        /// The centre.
        around: QueryContext,
        /// Half the side of the square.
        half_extent: Fixed,
        /// Distance between neighbouring points.
        spacing: Fixed,
    },
    /// The caller's items ([`QueryInput::items`]), not projected.
    Items,
}

/// What a test measures for each item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TestKind {
    /// Distance from a context to the item (horizontal only when `planar`).
    Distance {
        /// Measured from here.
        to: QueryContext,
        /// Ignore height.
        planar: bool,
    },
    /// Cosine of the angle between a reference direction and the line from a context to the
    /// item, in `[-1, 1]`: 1 straight ahead, -1 straight behind.
    Dot {
        /// The reference direction.
        direction: Direction,
        /// Where the line to the item starts.
        from: QueryContext,
        /// Ignore height.
        planar: bool,
    },
    /// 1 when the line from the context (raised by `eye_height`) to the item (raised by
    /// `item_height`) is clear, 0 when blocked ([`QueryWorld::clear`]).
    Visible {
        /// The viewpoint.
        from: QueryContext,
        /// Height added at the viewpoint.
        eye_height: Fixed,
        /// Height added at the item.
        item_height: Fixed,
    },
    /// The cost of the path from the context to the item ([`QueryWorld::path_cost`]);
    /// unreachable items are dropped.
    PathCost {
        /// Where the path starts.
        from: QueryContext,
    },
    /// A game value per item ([`QueryWorld::value`]).
    Game(InputId),
}

impl TestKind {
    const fn cost(&self) -> u8 {
        match self {
            TestKind::Distance { .. } | TestKind::Dot { .. } => 0,
            TestKind::Game(_) => 1,
            TestKind::Visible { .. } => 2,
            TestKind::PathCost { .. } => 3,
        }
    }
}

/// How a test turns its raw values into score.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TestScore {
    /// Applied to the normalised value.
    pub curve: Curve,
    /// Multiplies the curve's output before the tests are summed (negative penalises).
    pub weight: Fixed,
    /// Raw values mapped to 0 and 1. `None` normalises over the surviving items' own range
    /// (all equal: every item gets 1).
    pub range: Option<(Fixed, Fixed)>,
}

/// One test: a measurement, an optional filter, an optional score.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QueryTest {
    /// What is measured.
    pub kind: TestKind,
    /// Keep only items whose raw value lies in `[min, max]`.
    pub keep: Option<(Fixed, Fixed)>,
    /// Add to the item's score.
    pub score: Option<TestScore>,
}

impl QueryTest {
    /// A filter-only test.
    #[must_use]
    pub fn filter(kind: TestKind, min: Fixed, max: Fixed) -> Self {
        QueryTest {
            kind,
            keep: Some((min, max)),
            score: None,
        }
    }

    /// A scoring-only test normalised over the items' own range.
    #[must_use]
    pub fn score(kind: TestKind, curve: Curve, weight: Fixed) -> Self {
        QueryTest {
            kind,
            keep: None,
            score: Some(TestScore {
                curve,
                weight,
                range: None,
            }),
        }
    }
}

/// How the answer is drawn from the ranked items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryPick {
    /// The highest score (ties to the item generated first).
    Best,
    /// Uniformly among the best `fraction` of the surviving items (at least one), so agents
    /// running one query do not all pick the same spot.
    RandomTop {
        /// In `(0, 1]`.
        fraction: Fixed,
    },
}

/// The caller's world as a query sees it. Every method has a permissive default.
pub trait QueryWorld {
    /// Snap a generated point to walkable ground; `None` drops it. Default: unchanged.
    fn project(&mut self, point: Vec3) -> Option<Vec3> {
        Some(point)
    }
    /// Whether nothing blocks the segment. Default: clear.
    fn clear(&mut self, from: Vec3, to: Vec3) -> bool {
        let _ = (from, to);
        true
    }
    /// Cost of travelling from `from` to `to`; `None` when unreachable. Default: straight-line
    /// distance.
    fn path_cost(&mut self, from: Vec3, to: Vec3) -> Option<Fixed> {
        Some(from.distance(to))
    }
    /// A game value for `item`. Default: zero.
    fn value(&mut self, input: InputId, item: &QueryItem) -> Fixed {
        let _ = (input, item);
        Fixed::ZERO
    }
}

/// Answers projection and path cost from a navigation mesh; lines of sight are clear and game
/// values zero (wrap it in your own [`QueryWorld`] to add them).
pub struct NavMeshWorld<'a> {
    mesh: &'a NavMesh,
    filter: &'a AreaFilter,
    search: &'a mut Search,
    path: &'a mut Vec<PathPoint>,
    snap: Fixed,
    radius: Fixed,
}

impl<'a> NavMeshWorld<'a> {
    /// Project within `snap` of the mesh; paths keep `agent_radius` from walls. `search` and
    /// `path` are reusable scratch.
    pub fn new(
        mesh: &'a NavMesh,
        filter: &'a AreaFilter,
        search: &'a mut Search,
        path: &'a mut Vec<PathPoint>,
        snap: Fixed,
        agent_radius: Fixed,
    ) -> Self {
        NavMeshWorld {
            mesh,
            filter,
            search,
            path,
            snap,
            radius: agent_radius,
        }
    }

    /// The nearest point of the mesh within the snap distance.
    #[must_use]
    pub fn project_point(&self, point: Vec3) -> Option<Vec3> {
        self.mesh.nearest_point(point, self.snap).map(|(_, p)| p)
    }

    /// The length of the taut path between two points on the mesh.
    #[must_use]
    pub fn path_length(&mut self, from: Vec3, to: Vec3) -> Option<Fixed> {
        if !self
            .mesh
            .find_path(self.search, self.filter, from, to, self.radius, self.path)
        {
            return None;
        }
        let mut at = from;
        let mut length = Fixed::ZERO;
        for p in self.path.iter() {
            length += at.distance(p.position);
            at = p.position;
        }
        Some(length)
    }
}

impl QueryWorld for NavMeshWorld<'_> {
    fn project(&mut self, point: Vec3) -> Option<Vec3> {
        self.project_point(point)
    }
    fn path_cost(&mut self, from: Vec3, to: Vec3) -> Option<Fixed> {
        self.path_length(from, to)
    }
}

/// Reusable working space for running queries, and the ranked result of the last run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryScratch {
    items: Vec<QueryItem>,
    alive: Vec<bool>,
    raw: Vec<Fixed>,
    scores: Vec<Fixed>,
    ranked: Vec<u32>,
}

impl QueryScratch {
    /// Empty scratch.
    #[must_use]
    pub fn new() -> Self {
        QueryScratch::default()
    }

    /// The surviving items of the last run, best first, with their scores.
    pub fn results(&self) -> impl Iterator<Item = (QueryItem, Fixed)> + '_ {
        self.ranked
            .iter()
            .map(|&i| (self.items[i as usize], self.scores[i as usize]))
    }

    /// How many items survived the last run.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ranked.len()
    }

    /// True when no item survived the last run.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranked.is_empty()
    }

    /// How many items the last run generated.
    #[must_use]
    pub fn generated(&self) -> usize {
        self.items.len()
    }

    /// One line per surviving item, best first: generation index, score, entity or "point".
    pub fn inspect(&self, out: &mut DebugSnapshot) {
        for (rank, &i) in self.ranked.iter().enumerate() {
            let item = self.items[i as usize];
            let name = if item.entity.is_some() {
                "entity"
            } else {
                "point"
            };
            out.push(
                0,
                DebugKind::Item,
                u64::from(i),
                rank == 0,
                None,
                self.scores[i as usize],
                name,
            );
        }
    }
}

/// An environment query: a generator, tests and a pick rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvQuery {
    generator: Generator,
    tests: Vec<QueryTest>,
    order: Vec<u16>,
    pick: QueryPick,
}

impl EnvQuery {
    /// Check and freeze a query.
    ///
    /// # Errors
    /// [`AiError::InvalidParameter`] for an empty ring or donut, a donut whose inner radius is
    /// above its outer one, a grid spacing not above zero, a filter or score range with `min`
    /// above `max` (or equal, for a score range), a pick fraction outside `(0, 1]`;
    /// [`AiError::TooLarge`] for a generator making more than [`MAX_QUERY_ITEMS`] points or
    /// more than 65535 tests; [`AiError::InvalidCurve`] for a bad curve.
    pub fn new(
        generator: Generator,
        tests: Vec<QueryTest>,
        pick: QueryPick,
    ) -> Result<Self, AiError> {
        match generator {
            Generator::Ring { count: 0, .. } => return Err(AiError::InvalidParameter),
            Generator::Ring { count, .. } if usize::from(count) > MAX_QUERY_ITEMS => {
                return Err(AiError::TooLarge);
            }
            Generator::Donut {
                inner,
                outer,
                rings,
                per_ring,
                ..
            } => {
                if rings == 0 || per_ring == 0 || inner > outer || inner < Fixed::ZERO {
                    return Err(AiError::InvalidParameter);
                }
                if usize::from(rings) * usize::from(per_ring) > MAX_QUERY_ITEMS {
                    return Err(AiError::TooLarge);
                }
            }
            Generator::Grid {
                half_extent,
                spacing,
                ..
            } => {
                if spacing <= Fixed::ZERO || half_extent < Fixed::ZERO {
                    return Err(AiError::InvalidParameter);
                }
                let side = grid_side(half_extent, spacing);
                if side.saturating_mul(side) > MAX_QUERY_ITEMS as u64 {
                    return Err(AiError::TooLarge);
                }
            }
            _ => {}
        }
        if let QueryPick::RandomTop { fraction } = pick
            && (fraction <= Fixed::ZERO || fraction > Fixed::ONE)
        {
            return Err(AiError::InvalidParameter);
        }
        if tests.len() > usize::from(u16::MAX) {
            return Err(AiError::TooLarge);
        }
        for t in &tests {
            if let Some((lo, hi)) = t.keep
                && lo > hi
            {
                return Err(AiError::InvalidParameter);
            }
            if let Some(s) = &t.score {
                s.curve.validate()?;
                if let Some((lo, hi)) = s.range
                    && lo >= hi
                {
                    return Err(AiError::InvalidParameter);
                }
            }
        }
        let mut order: Vec<u16> = (0..tests.len() as u16).collect();
        order.sort_by_key(|&i| {
            let t = &tests[usize::from(i)];
            (t.keep.is_none(), t.kind.cost(), i)
        });
        Ok(EnvQuery {
            generator,
            tests,
            order,
            pick,
        })
    }

    /// The tests, in authored order.
    #[must_use]
    pub fn tests(&self) -> &[QueryTest] {
        &self.tests
    }

    /// Generate, test, rank and pick. The full ranking stays in `scratch`
    /// ([`QueryScratch::results`]). `None` when no item survives.
    pub fn run<W: QueryWorld + ?Sized>(
        &self,
        input: &QueryInput<'_>,
        world: &mut W,
        scratch: &mut QueryScratch,
        rng: &mut Rng,
    ) -> Option<QueryItem> {
        self.generate(input, world, scratch);
        let n = scratch.items.len();
        let t = self.tests.len();
        scratch.alive.clear();
        scratch.alive.resize(n, true);
        scratch.raw.clear();
        scratch.raw.resize(n * t, Fixed::ZERO);
        scratch.scores.clear();
        scratch.scores.resize(n, Fixed::ZERO);
        for &ti in &self.order {
            let ti = usize::from(ti);
            let test = &self.tests[ti];
            for i in 0..n {
                if !scratch.alive[i] {
                    continue;
                }
                let item = scratch.items[i];
                let raw = measure(&test.kind, input, &item, world);
                match raw {
                    Some(v) if test.keep.is_none_or(|(lo, hi)| v >= lo && v <= hi) => {
                        scratch.raw[ti * n + i] = v;
                    }
                    _ => scratch.alive[i] = false,
                }
            }
        }
        for (ti, test) in self.tests.iter().enumerate() {
            let Some(score) = &test.score else {
                continue;
            };
            let column = &scratch.raw[ti * n..(ti + 1) * n];
            let (lo, hi) = score.range.unwrap_or_else(|| {
                let mut lo = Fixed::MAX;
                let mut hi = Fixed::MIN;
                for (v, alive) in column.iter().zip(&scratch.alive) {
                    if *alive {
                        lo = lo.min(*v);
                        hi = hi.max(*v);
                    }
                }
                (lo, hi)
            });
            for i in 0..n {
                if !scratch.alive[i] {
                    continue;
                }
                let x = if hi > lo {
                    // Clamped first, so the quotient lies in [0, 1] and cannot overflow.
                    (column[i].clamp(lo, hi) - lo).mul_div(Fixed::ONE, hi - lo)
                } else {
                    Fixed::ONE
                };
                scratch.scores[i] += score.curve.evaluate(unit(x)) * score.weight;
            }
        }
        scratch.ranked.clear();
        scratch
            .ranked
            .extend((0..n as u32).filter(|&i| scratch.alive[i as usize]));
        let scores = &scratch.scores;
        // Total order (ties by index), so the unstable sort needs no scratch and is exact.
        scratch
            .ranked
            .sort_unstable_by(|&a, &b| scores[b as usize].cmp(&scores[a as usize]).then(a.cmp(&b)));
        let count = scratch.ranked.len();
        if count == 0 {
            return None;
        }
        let pick = match self.pick {
            QueryPick::Best => 0,
            QueryPick::RandomTop { fraction } => {
                let top = Fixed::from_int(i32::try_from(count).unwrap_or(i32::MAX)) * fraction;
                let top = (top.ceil_int().max(1) as usize).min(count);
                NonZeroU32::new(top as u32).map_or(0, |b| rng.below_u32(b) as usize)
            }
        };
        Some(scratch.items[scratch.ranked[pick] as usize])
    }

    fn generate<W: QueryWorld + ?Sized>(
        &self,
        input: &QueryInput<'_>,
        world: &mut W,
        scratch: &mut QueryScratch,
    ) {
        scratch.items.clear();
        let mut push = |p: Vec3, scratch: &mut QueryScratch| {
            if scratch.items.len() < MAX_QUERY_ITEMS
                && let Some(q) = world.project(p)
            {
                scratch.items.push(QueryItem {
                    position: q,
                    entity: None,
                });
            }
        };
        match self.generator {
            Generator::Ring {
                around,
                radius,
                count,
            } => {
                let Some(c) = position(around, input) else {
                    return;
                };
                for k in 0..u32::from(count) {
                    push(c + on_circle(k, u32::from(count), false, radius), scratch);
                }
            }
            Generator::Donut {
                around,
                inner,
                outer,
                rings,
                per_ring,
            } => {
                let Some(c) = position(around, input) else {
                    return;
                };
                for r in 0..rings {
                    let radius = if rings == 1 {
                        (inner + outer) * Fixed::HALF
                    } else {
                        inner
                            + (outer - inner).mul_div(
                                Fixed::from_int(i32::from(r)),
                                Fixed::from_int(i32::from(rings) - 1),
                            )
                    };
                    for k in 0..u32::from(per_ring) {
                        push(
                            c + on_circle(k, u32::from(per_ring), r % 2 == 1, radius),
                            scratch,
                        );
                    }
                }
            }
            Generator::Grid {
                around,
                half_extent,
                spacing,
            } => {
                let Some(c) = position(around, input) else {
                    return;
                };
                let side = grid_side(half_extent, spacing) as i32;
                // Centred on the context: the points span (side - 1) spacings, which is at most
                // twice the half extent.
                let first = -(Fixed::from_int(side - 1) * spacing) * Fixed::HALF;
                for z in 0..side {
                    for x in 0..side {
                        let dx = first + Fixed::from_int(x) * spacing;
                        let dz = first + Fixed::from_int(z) * spacing;
                        push(c + Vec3::new(dx, Fixed::ZERO, dz), scratch);
                    }
                }
            }
            Generator::Items => {
                let n = input.items.len().min(MAX_QUERY_ITEMS);
                scratch.items.extend_from_slice(&input.items[..n]);
            }
        }
    }
}

/// Points per side of a grid.
fn grid_side(half_extent: Fixed, spacing: Fixed) -> u64 {
    let steps = (half_extent * Fixed::TWO)
        .checked_div(spacing)
        .unwrap_or(Fixed::ZERO)
        .floor_int();
    steps.max(0) as u64 + 1
}

/// Point `k` of `n` round a horizontal circle (optionally turned half a step).
fn on_circle(k: u32, n: u32, half_step: bool, radius: Fixed) -> Vec3 {
    let turn = u64::from(k) * 2 + u64::from(half_step);
    let bits = (turn << 31) / u64::from(n.max(1));
    let (sin, cos) = Angle::from_bits(bits as u32).sin_cos();
    Vec3::new(cos * radius, Fixed::ZERO, sin * radius)
}

fn position(c: QueryContext, input: &QueryInput<'_>) -> Option<Vec3> {
    match c {
        QueryContext::Querier => Some(input.querier),
        QueryContext::Target => input.target,
        QueryContext::Point(p) => Some(p),
    }
}

fn flatten(v: Vec3, planar: bool) -> Vec3 {
    if planar {
        Vec3::new(v.x, Fixed::ZERO, v.z)
    } else {
        v
    }
}

fn measure<W: QueryWorld + ?Sized>(
    kind: &TestKind,
    input: &QueryInput<'_>,
    item: &QueryItem,
    world: &mut W,
) -> Option<Fixed> {
    match *kind {
        TestKind::Distance { to, planar } => {
            let from = position(to, input)?;
            Some(flatten(item.position - from, planar).length())
        }
        TestKind::Dot {
            direction,
            from,
            planar,
        } => {
            let reference = match direction {
                Direction::QuerierForward => input.forward,
                Direction::TowardTarget => input.target? - input.querier,
                Direction::FromTarget => input.querier - input.target?,
            };
            let start = position(from, input)?;
            let a = flatten(reference, planar).normalize_or_zero();
            let b = flatten(item.position - start, planar).normalize_or_zero();
            Some(a.dot(b))
        }
        TestKind::Visible {
            from,
            eye_height,
            item_height,
        } => {
            let eye = position(from, input)? + Vec3::new(Fixed::ZERO, eye_height, Fixed::ZERO);
            let at = item.position + Vec3::new(Fixed::ZERO, item_height, Fixed::ZERO);
            Some(if world.clear(eye, at) {
                Fixed::ONE
            } else {
                Fixed::ZERO
            })
        }
        TestKind::PathCost { from } => world.path_cost(position(from, input)?, item.position),
        TestKind::Game(id) => Some(world.value(id, item)),
    }
}

#[cfg(test)]
mod tests {
    use renew_nav::{NavMeshConfig, PolygonInput};
    use renew_rng::{Seed, StreamId};

    use super::*;

    struct Wall;
    impl QueryWorld for Wall {
        // A wall along x = 0 from z = -1 to z = 1 blocks lines that cross it there.
        fn clear(&mut self, from: Vec3, to: Vec3) -> bool {
            let crosses = (from.x < Fixed::ZERO) != (to.x < Fixed::ZERO);
            if !crosses {
                return true;
            }
            let t = (Fixed::ZERO - from.x)
                .checked_div(to.x - from.x)
                .unwrap_or(Fixed::ZERO);
            let z = from.z + (to.z - from.z) * t;
            z.abs() > Fixed::ONE
        }
        fn value(&mut self, _: InputId, item: &QueryItem) -> Fixed {
            Fixed::from_int(item.entity.map_or(0, |e| e.0 as i32))
        }
    }

    fn rng() -> Rng {
        Rng::new(Seed::from_u64(11), StreamId::from_name("query"))
    }

    #[test]
    fn ring_points_are_even_and_distance_scores_rank_them() {
        let q = EnvQuery::new(
            Generator::Ring {
                around: QueryContext::Querier,
                radius: Fixed::from_int(4),
                count: 8,
            },
            vec![QueryTest::score(
                TestKind::Distance {
                    to: QueryContext::Target,
                    planar: true,
                },
                Curve::inverse(),
                Fixed::ONE,
            )],
            QueryPick::Best,
        )
        .unwrap();
        let input = QueryInput {
            querier: Vec3::ZERO,
            forward: Vec3::Z,
            target: Some(Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(10))),
            items: &[],
        };
        let mut scratch = QueryScratch::new();
        let best = q
            .run(&input, &mut QueryWorldDefault, &mut scratch, &mut rng())
            .unwrap();
        // The ring point nearest the target is the one on +z.
        assert!((best.position.z - Fixed::from_int(4)).abs() < Fixed::from_milli(2));
        assert_eq!(scratch.generated(), 8);
        let scores: Vec<Fixed> = scratch.results().map(|r| r.1).collect();
        assert_eq!(scores[0], Fixed::ONE);
        assert_eq!(*scores.last().unwrap(), Fixed::ZERO);
        assert!(scores.windows(2).all(|w| w[0] >= w[1]));
    }

    struct QueryWorldDefault;
    impl QueryWorld for QueryWorldDefault {}

    #[test]
    fn cover_search_filters_visible_points_and_prefers_near_ones() {
        // Points hidden from the target behind the wall, nearest to the querier.
        let q = EnvQuery::new(
            Generator::Grid {
                around: QueryContext::Point(Vec3::ZERO),
                half_extent: Fixed::from_int(3),
                spacing: Fixed::ONE,
            },
            vec![
                QueryTest::score(
                    TestKind::Distance {
                        to: QueryContext::Querier,
                        planar: true,
                    },
                    Curve::inverse(),
                    Fixed::ONE,
                ),
                QueryTest::filter(
                    TestKind::Visible {
                        from: QueryContext::Target,
                        eye_height: Fixed::ZERO,
                        item_height: Fixed::ZERO,
                    },
                    Fixed::ZERO,
                    Fixed::ZERO,
                ),
            ],
            QueryPick::Best,
        )
        .unwrap();
        let input = QueryInput {
            querier: Vec3::new(Fixed::from_int(-3), Fixed::ZERO, Fixed::from_int(3)),
            forward: Vec3::Z,
            target: Some(Vec3::new(Fixed::from_int(5), Fixed::ZERO, Fixed::ZERO)),
            items: &[],
        };
        let mut scratch = QueryScratch::new();
        let best = q.run(&input, &mut Wall, &mut scratch, &mut rng()).unwrap();
        assert_eq!(scratch.generated(), 49);
        // Hidden points are those with x < 0 behind the wall's shadow.
        for (item, _) in scratch.results() {
            assert!(item.position.x < Fixed::ZERO, "{item:?}");
        }
        // (-3, 1) is in the wall's shadow (the line from the target crosses x = 0 at z = 5/8)
        // and two units from the querier; (-3, 2) is seen past the wall's end.
        assert_eq!(
            best.position,
            Vec3::new(Fixed::from_int(-3), Fixed::ZERO, Fixed::ONE)
        );
    }

    #[test]
    fn dot_and_game_tests_and_random_top() {
        let items: Vec<QueryItem> = (0..10)
            .map(|i| QueryItem {
                position: Vec3::new(Fixed::from_int(i - 5), Fixed::ZERO, Fixed::ONE),
                entity: Some(EntityId(i as u64)),
            })
            .collect();
        let q = EnvQuery::new(
            Generator::Items,
            vec![
                QueryTest::filter(
                    TestKind::Dot {
                        direction: Direction::QuerierForward,
                        from: QueryContext::Querier,
                        planar: true,
                    },
                    Fixed::from_milli(500),
                    Fixed::ONE,
                ),
                QueryTest::score(TestKind::Game(InputId(0)), Curve::linear(), Fixed::ONE),
            ],
            QueryPick::RandomTop {
                fraction: Fixed::from_milli(400),
            },
        )
        .unwrap();
        let input = QueryInput {
            querier: Vec3::ZERO,
            forward: Vec3::Z,
            target: None,
            items: &items,
        };
        let mut scratch = QueryScratch::new();
        let mut r = rng();
        let mut picks = Vec::new();
        for _ in 0..50 {
            let p = q.run(&input, &mut Wall, &mut scratch, &mut r).unwrap();
            picks.push(p.entity.unwrap().0);
        }
        // Within 60 degrees of +z at z = 1 means |x| <= 1.73: entities 4, 5 and 6 (x = -1, 0, 1),
        // ranked by their game value (the entity number).
        let ranked: Vec<u64> = scratch.results().map(|r| r.0.entity.unwrap().0).collect();
        assert_eq!(ranked, vec![6, 5, 4]);
        // Top 40 % of three items is two: entities 6 and 5.
        assert!(picks.iter().all(|&e| e == 6 || e == 5));
        assert!(picks.contains(&6) && picks.contains(&5));
    }

    #[test]
    fn navmesh_world_projects_and_measures_paths() {
        // An L-shaped floor: two squares joined at a corner square.
        let v = |x: i32, z: i32| Vec3::new(Fixed::from_int(x), Fixed::ZERO, Fixed::from_int(z));
        let a = [v(0, 0), v(4, 0), v(4, 4), v(0, 4)];
        let b = [v(4, 0), v(8, 0), v(8, 4), v(4, 4)];
        let c = [v(0, 4), v(4, 4), v(4, 8), v(0, 8)];
        let polys = [
            PolygonInput {
                vertices: &a,
                area: 1,
                region: 0,
            },
            PolygonInput {
                vertices: &b,
                area: 1,
                region: 0,
            },
            PolygonInput {
                vertices: &c,
                area: 1,
                region: 0,
            },
        ];
        let mesh = NavMesh::from_polygons(&polys, &NavMeshConfig::default()).unwrap();
        let filter = AreaFilter::new();
        let mut search = Search::new();
        let mut path = Vec::new();
        let mut world = NavMeshWorld::new(
            &mesh,
            &filter,
            &mut search,
            &mut path,
            Fixed::ONE,
            Fixed::ZERO,
        );
        // Off the mesh by half a unit: projected; far off: dropped.
        assert!(
            world
                .project(v(9, 2) - Vec3::new(Fixed::HALF, Fixed::ZERO, Fixed::ZERO))
                .is_some()
        );
        assert!(world.project(v(7, 7)).is_none());
        // Path from the right arm to the top arm goes round the inside corner at (4, 4).
        let cost = world.path_cost(v(7, 2), v(2, 7)).unwrap();
        let straight = v(7, 2).distance(v(2, 7));
        assert!(cost > straight);
        let mut blocked = AreaFilter::new();
        blocked.set_walkable(1, false);
        let mut world = NavMeshWorld::new(
            &mesh,
            &blocked,
            &mut search,
            &mut path,
            Fixed::ONE,
            Fixed::ZERO,
        );
        assert!(world.path_cost(v(7, 2), v(2, 7)).is_none());
    }

    #[test]
    fn grid_is_centred_and_explicit_ranges_clamp() {
        let q = EnvQuery::new(
            Generator::Grid {
                around: QueryContext::Querier,
                half_extent: Fixed::ONE,
                spacing: Fixed::from_milli(750),
            },
            vec![QueryTest {
                kind: TestKind::Distance {
                    to: QueryContext::Querier,
                    planar: true,
                },
                keep: None,
                score: Some(TestScore {
                    curve: Curve::linear(),
                    weight: Fixed::ONE,
                    range: Some((Fixed::ZERO, Fixed::from_milli(500))),
                }),
            }],
            QueryPick::Best,
        )
        .unwrap();
        let input = QueryInput {
            querier: Vec3::ZERO,
            forward: Vec3::Z,
            target: None,
            items: &[],
        };
        let mut scratch = QueryScratch::new();
        q.run(&input, &mut QueryWorldDefault, &mut scratch, &mut rng());
        let mut xs: Vec<Fixed> = scratch.results().map(|r| r.0.position.x).collect();
        xs.sort_unstable();
        xs.dedup();
        let h = Fixed::from_milli(375);
        assert_eq!(xs, vec![-h - h, Fixed::ZERO, h + h]);
        // Every point but the centre lies beyond the range's top: all score 1, the centre 0.
        let worst = scratch.results().last().unwrap();
        assert_eq!(worst.0.position, Vec3::ZERO);
        assert_eq!(worst.1, Fixed::ZERO);
        assert_eq!(scratch.results().next().unwrap().1, Fixed::ONE);
        // A ring larger than the item limit is refused.
        assert_eq!(
            EnvQuery::new(
                Generator::Ring {
                    around: QueryContext::Querier,
                    radius: Fixed::ONE,
                    count: 5000,
                },
                vec![],
                QueryPick::Best,
            ),
            Err(AiError::TooLarge)
        );
    }

    #[test]
    fn invalid_queries_are_refused() {
        assert_eq!(
            EnvQuery::new(
                Generator::Grid {
                    around: QueryContext::Querier,
                    half_extent: Fixed::from_int(100),
                    spacing: Fixed::ONE,
                },
                vec![],
                QueryPick::Best,
            ),
            Err(AiError::TooLarge)
        );
        assert_eq!(
            EnvQuery::new(
                Generator::Items,
                vec![],
                QueryPick::RandomTop {
                    fraction: Fixed::ZERO
                }
            ),
            Err(AiError::InvalidParameter)
        );
        assert_eq!(
            EnvQuery::new(
                Generator::Items,
                vec![QueryTest::filter(
                    TestKind::Game(InputId(0)),
                    Fixed::ONE,
                    Fixed::ZERO
                )],
                QueryPick::Best
            ),
            Err(AiError::InvalidParameter)
        );
    }

    #[test]
    fn donut_radii_include_endpoints_or_midpoint_and_require_the_target() {
        struct OffMesh;
        impl QueryWorld for OffMesh {
            fn project(&mut self, _: Vec3) -> Option<Vec3> {
                None
            }
        }
        let around = QueryContext::Target;
        let donut = |rings, per_ring| Generator::Donut {
            around,
            inner: Fixed::ONE,
            outer: Fixed::from_int(3),
            rings,
            per_ring,
        };
        let run = |generator| EnvQuery::new(generator, vec![], QueryPick::Best);
        let ring = |count| Generator::Ring {
            around,
            radius: Fixed::ONE,
            count,
        };
        let grid = |spacing| Generator::Grid {
            around,
            half_extent: Fixed::ONE,
            spacing,
        };
        assert_eq!(run(donut(0, 5)), Err(AiError::InvalidParameter));
        assert_eq!(run(donut(255, 255)), Err(AiError::TooLarge));
        assert_eq!(run(ring(0)), Err(AiError::InvalidParameter));
        assert_eq!(run(grid(Fixed::ZERO)), Err(AiError::InvalidParameter));
        let mut input = QueryInput {
            querier: Vec3::ZERO,
            forward: Vec3::Z,
            target: None,
            items: &[],
        };
        let mut scratch = QueryScratch::new();
        for generator in [donut(1, 3), ring(3), grid(Fixed::ONE)] {
            assert!(
                run(generator)
                    .unwrap()
                    .run(&input, &mut QueryWorldDefault, &mut scratch, &mut rng())
                    .is_none()
            );
            assert!(scratch.is_empty());
        }
        input.target = Some(Vec3::ZERO);
        for (rings, radii) in [(1, &[2][..]), (2, &[1, 3][..])] {
            let q = run(donut(rings, 4)).unwrap();
            assert!(
                q.run(&input, &mut QueryWorldDefault, &mut scratch, &mut rng())
                    .is_some()
            );
            assert_eq!(scratch.len(), 4 * radii.len());
            for (i, (item, _)) in scratch.results().enumerate() {
                assert!(
                    (item.position.length() - Fixed::from_int(radii[i / 4])).abs()
                        < Fixed::from_milli(2)
                );
            }
        }
        assert!(
            run(ring(2))
                .unwrap()
                .run(&input, &mut OffMesh, &mut scratch, &mut rng())
                .is_none()
        );
        assert_eq!(scratch.generated(), 0);
    }

    #[test]
    fn equal_path_costs_preserve_input_order_and_inspection_labels() {
        let items = [
            QueryItem {
                position: Vec3::Y,
                entity: Some(EntityId(3)),
            },
            QueryItem {
                position: -Vec3::Y,
                entity: None,
            },
        ];
        let input = QueryInput {
            querier: Vec3::ZERO,
            forward: Vec3::Z,
            target: Some(Vec3::Y),
            items: &items,
        };
        let from = QueryContext::Querier;
        let test = QueryTest::score(TestKind::PathCost { from }, Curve::linear(), Fixed::ONE);
        let query = |tests| EnvQuery::new(Generator::Items, tests, QueryPick::Best);
        assert_eq!(query(vec![test.clone(); 65536]), Err(AiError::TooLarge));
        let mut invalid = test.clone();
        invalid.score.as_mut().unwrap().range = Some((Fixed::ONE, Fixed::ONE));
        assert_eq!(query(vec![invalid]), Err(AiError::InvalidParameter));
        let extra = QueryTest::score(TestKind::Game(InputId(0)), Curve::linear(), Fixed::ZERO);
        let q = query(vec![test.clone(), extra.clone()]).unwrap();
        assert_eq!(q.tests(), &[test, extra]);
        let mut scratch = QueryScratch::new();
        let mut world = QueryWorldDefault;
        assert_eq!(
            q.run(&input, &mut world, &mut scratch, &mut rng()),
            Some(items[0])
        );
        let mut debug = DebugSnapshot::new();
        scratch.inspect(&mut debug);
        assert_eq!(debug.name(&debug.lines()[0]), "entity");
        assert_eq!(debug.name(&debug.lines()[1]), "point");
        for (direction, x) in [
            (Direction::TowardTarget, Fixed::ONE),
            (Direction::FromTarget, -Fixed::ONE),
        ] {
            assert_eq!(
                measure(
                    &TestKind::Dot {
                        direction,
                        from,
                        planar: false
                    },
                    &input,
                    &items[0],
                    &mut world
                ),
                Some(x)
            );
        }
        assert!(world.clear(Vec3::ZERO, Vec3::Y));
        assert_eq!(world.value(InputId(0), &items[0]), Fixed::ZERO);
    }
}
