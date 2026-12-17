//! Navigation meshes: convex polygons joined along shared edges.
//!
//! Vertices are world points (`+Y` up). All containment and visibility tests
//! run on the XZ projection with exact arithmetic; heights are interpolated
//! across each polygon.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::num::NonZeroU64;

use renew_fixed::{Angle, Fixed, Vec2, Vec3, Wide};
use renew_rng::Rng;

use crate::math::{Fnv, clamp, closest_on_segment, cross_wide, div_or, orient, xz};
use crate::search::{EntryTable, Graph, ReverseGraph, Search, SearchStatus};
use crate::service::PathOutcome;
use crate::surface::{Corner, PathQuery, PathScratch, PathStep, Plan, Surface, corners_with};
use crate::{NONE, NavError, from_plane};

/// The number of distinct area types a polygon or link can have.
pub const NAV_AREAS: usize = 32;

/// How far an off-mesh link end or a path end may be from the mesh and still
/// attach to it.
const SNAP: Fixed = Fixed::from_int(2);
/// How far inside a wall a sliding point is kept, so the next step starts
/// from within the polygon rather than on its edge.
const NUDGE: Fixed = Fixed::from_bits(128);
/// Marks a link traversed from its `to` end back to its `from` end.
const REVERSED: u32 = 1 << 31;

/// Options for building a [`NavMesh`].
#[derive(Clone, Copy, Debug)]
pub struct NavMeshConfig {
    /// The steepest walkable slope, measured from horizontal. Applies to
    /// triangle input only; polygons given directly are taken as walkable.
    pub max_slope: Angle,
    /// Merge neighbouring polygons of the same area and region into larger
    /// convex ones, which shortens searches.
    pub merge_convex: bool,
    /// The most vertices a merged polygon may have (3 to 32).
    pub max_poly_verts: u8,
    /// Two polygons merge only when the vertices of one are within this
    /// height of the other's plane, so merging never flattens a ramp. With
    /// a negative tolerance nothing merges.
    pub max_height_error: Fixed,
}

impl Default for NavMeshConfig {
    fn default() -> Self {
        Self {
            max_slope: Angle::from_degrees(45),
            merge_convex: true,
            max_poly_verts: 6,
            max_height_error: Fixed::from_ratio(1, 20),
        }
    }
}

/// One walkable convex polygon handed to the builder.
#[derive(Clone, Copy, Debug)]
pub struct PolygonInput<'a> {
    /// The outline, in either winding, convex when seen from above.
    pub vertices: &'a [Vec3],
    /// The area type (taken modulo [`NAV_AREAS`]).
    pub area: u8,
    /// The region (tile) the polygon belongs to, for partial rebuilds.
    pub region: u32,
}

/// Per-agent traversal rules: a cost multiplier for each area type and
/// whether the agent may enter it at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AreaFilter {
    cost: [Fixed; NAV_AREAS],
    walkable: u32,
    min_cost: Fixed,
    /// True while every area costs the same, so that the shortest way is
    /// also the cheapest.
    even: bool,
}

impl Default for AreaFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl AreaFilter {
    /// Every area walkable at cost 1.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cost: [Fixed::ONE; NAV_AREAS],
            walkable: u32::MAX,
            min_cost: Fixed::ONE,
            even: true,
        }
    }

    /// Sets the cost multiplier of an area (negative values become zero).
    pub fn set_cost(&mut self, area: u8, cost: Fixed) {
        self.cost[area as usize % NAV_AREAS] = cost.max(Fixed::ZERO);
        self.min_cost = self.cost.iter().copied().fold(Fixed::MAX, Fixed::min);
        self.even = self.cost.iter().all(|&c| c == self.cost[0]);
    }

    /// Whether every area costs the same.
    #[must_use]
    pub fn is_uniform(&self) -> bool {
        self.even
    }

    /// Allows or forbids an area.
    pub fn set_walkable(&mut self, area: u8, walkable: bool) {
        let bit = 1 << (u32::from(area) % NAV_AREAS as u32);
        if walkable {
            self.walkable |= bit;
        } else {
            self.walkable &= !bit;
        }
    }

    /// The cost multiplier of an area.
    #[must_use]
    pub fn cost(&self, area: u8) -> Fixed {
        self.cost[area as usize % NAV_AREAS]
    }

    /// Whether the agent may enter an area.
    #[must_use]
    pub fn passes(&self, area: u8) -> bool {
        self.walkable & (1 << (u32::from(area) % NAV_AREAS as u32)) != 0
    }

    /// A hash of the costs and the forbidden areas: equal filters give equal
    /// fingerprints.
    fn fingerprint(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(u64::from(self.walkable));
        for &cost in &self.cost {
            hash.fixed(cost);
        }
        hash.finish()
    }
}

/// What a point of a straight path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathPointKind {
    /// A turning point on the mesh.
    Corner,
    /// Where an off-mesh link is entered; the next point is its other end.
    LinkStart(u32),
    /// Where an off-mesh link is left.
    LinkEnd(u32),
    /// The end of the path.
    End,
}

/// One point of a straight path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathPoint {
    /// World position on the mesh.
    pub position: Vec3,
    /// What the point is.
    pub kind: PathPointKind,
    /// The polygon the path is in from this point on.
    pub poly: u32,
}

/// An off-mesh link as it was added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkInfo {
    /// Where the link is entered (on the mesh).
    pub from: Vec3,
    /// Where it is left (on the mesh).
    pub to: Vec3,
    /// Whether it can also be taken from `to` to `from`.
    pub bidirectional: bool,
    /// Its area type.
    pub area: u8,
    /// The cost of crossing it, before the area multiplier.
    pub cost: Fixed,
    /// Whether it is open.
    pub enabled: bool,
}

/// The result of a walkability line test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RayHit {
    /// Where the walk stopped: the wall hit, or the end of the line.
    pub point: Vec3,
    /// The polygon containing `point`.
    pub poly: u32,
    /// True when a wall was hit before the end.
    pub hit: bool,
    /// The fraction of the line covered, in `[0, 1]`.
    pub t: Fixed,
}

struct Poly {
    first: u32,
    count: u8,
    area: u8,
    region: u32,
    centre: Vec3,
    low: Vec2,
    high: Vec2,
    /// The height of a level polygon, where no interpolation is needed.
    level: Option<Fixed>,
}

#[derive(Clone)]
struct Link {
    from: Vec3,
    to: Vec3,
    from_poly: u32,
    to_poly: u32,
    bidirectional: bool,
    enabled: bool,
    area: u8,
    cost: Fixed,
}

struct RawPoly {
    verts: Vec<Vec3>,
    area: u8,
    region: u32,
}

enum Step {
    /// Across the shared boundary: `count` consecutive edges starting at
    /// edge `first` of the polygon being left.
    Edge {
        first: usize,
        count: usize,
    },
    Link(u32),
}

struct Cast {
    t: Fixed,
    /// The line's cost per unit of its whole length: the fraction of it in
    /// each polygon it crossed, times that polygon's area cost.
    weight: Fixed,
    poly: u32,
    /// The edge of `poly` that stopped the walk; `None` when the end was
    /// reached.
    edge: Option<usize>,
}

/// A navigation mesh.
///
/// Polygon ids are dense and stable until a region is replaced or removed;
/// [`NavMesh::version`] changes whenever ids or connectivity may have.
pub struct NavMesh {
    verts: Vec<Vec3>,
    indices: Vec<u32>,
    neighbours: Vec<u32>,
    polys: Vec<Poly>,
    links: Vec<Link>,
    /// `(source polygon, link code)` sorted, for the links leaving a polygon.
    links_out: Vec<(u32, u32)>,
    /// `(target polygon, link code)` sorted, for the links arriving at one.
    links_in: Vec<(u32, u32)>,
    /// True while every link costs at least its length, which keeps
    /// straight-line distance a valid lower bound.
    metric: bool,
    /// Which polygons lie over which part of the plane, for point queries.
    index: PolyIndex,
    version: u64,
}

/// The most cells along one side of the polygon index.
const INDEX_SIDE: u32 = 128;
/// A polygon whose bounding box covers more cells than this is kept on a
/// list of its own rather than entered under every one of them.
const INDEX_SPREAD: u32 = 16;

/// A coarse grid over the mesh's bounding rectangle, each cell listing the
/// polygons whose bounding boxes touch it. Its size is fixed by the polygon
/// count — at most `INDEX_SIDE` squared cells and `INDEX_SPREAD` entries per
/// polygon — whatever the extent of the mesh.
#[derive(Default)]
struct PolyIndex {
    low: Vec2,
    high: Vec2,
    cell: Vec2,
    side: u32,
    starts: Vec<u32>,
    items: Vec<u32>,
    large: Vec<u32>,
}

impl PolyIndex {
    fn build(polys: &[Poly]) -> Self {
        let Some(first) = polys.first() else {
            return Self::default();
        };
        let (low, high) = polys
            .iter()
            .fold((first.low, first.high), |(low, high), p| {
                (
                    Vec2::new(low.x.min(p.low.x), low.y.min(p.low.y)),
                    Vec2::new(high.x.max(p.high.x), high.y.max(p.high.y)),
                )
            });
        let side = (polys.len().isqrt() as u32).clamp(1, INDEX_SIDE);
        // A hair over an exact division, so the far edge falls in the last
        // cell rather than one past it.
        let span = |extent: Fixed| {
            div_or(extent, Fixed::from_int(side as i32), Fixed::ZERO) + Fixed::EPSILON
        };
        let mut index = Self {
            low,
            high,
            cell: Vec2::new(span(high.x - low.x), span(high.y - low.y)),
            side,
            starts: vec![0; (side * side) as usize + 1],
            items: Vec::new(),
            large: Vec::new(),
        };
        let mut entries: Vec<(u32, u32)> = Vec::new();
        for (id, poly) in polys.iter().enumerate() {
            let ((x0, z0), (x1, z1)) = (index.cell_of(poly.low), index.cell_of(poly.high));
            if (x1 - x0 + 1) * (z1 - z0 + 1) > INDEX_SPREAD {
                index.large.push(id as u32);
                continue;
            }
            for z in z0..=z1 {
                for x in x0..=x1 {
                    entries.push((z * side + x, id as u32));
                }
            }
        }
        entries.sort_unstable();
        for &(cell, _) in &entries {
            index.starts[cell as usize + 1] += 1;
        }
        for cell in 0..(side * side) as usize {
            index.starts[cell + 1] += index.starts[cell];
        }
        index.items = entries.into_iter().map(|(_, id)| id).collect();
        index
    }

    /// The cell of a point, clamped into the grid.
    fn cell_of(&self, point: Vec2) -> (u32, u32) {
        let along = |value: Fixed, low: Fixed, cell: Fixed| {
            div_or(value - low, cell, Fixed::ZERO)
                .floor_int()
                .clamp(0, i64::from(self.side) - 1) as u32
        };
        (
            along(point.x, self.low.x, self.cell.x),
            along(point.y, self.low.y, self.cell.y),
        )
    }

    /// Calls `visit` for every polygon that may touch the rectangle
    /// `low..high`; a polygon may be visited more than once. Returns `false`
    /// without visiting anything when the rectangle covers so many cells
    /// that scanning all polygons is the cheaper way.
    fn each_near(&self, low: Vec2, high: Vec2, mut visit: impl FnMut(u32)) -> bool {
        if self.side == 0 {
            return true;
        }
        if high.x < self.low.x || high.y < self.low.y || low.x > self.high.x || low.y > self.high.y
        {
            return true;
        }
        let ((x0, z0), (x1, z1)) = (self.cell_of(low), self.cell_of(high));
        if (x1 - x0 + 1) * (z1 - z0 + 1) > 256 {
            return false;
        }
        for z in z0..=z1 {
            for x in x0..=x1 {
                let cell = (z * self.side + x) as usize;
                for &poly in &self.items[self.starts[cell] as usize..self.starts[cell + 1] as usize]
                {
                    visit(poly);
                }
            }
        }
        for &poly in &self.large {
            visit(poly);
        }
        true
    }
}

impl NavMesh {
    /// Builds a mesh from walkable convex polygons. Polygons that share an
    /// edge — the same two vertex positions, exactly — become neighbours.
    ///
    /// # Errors
    ///
    /// [`NavError::EmptyInput`] for no polygons and
    /// [`NavError::InvalidPolygon`] for one that is degenerate or not convex.
    pub fn from_polygons(
        polygons: &[PolygonInput<'_>],
        config: &NavMeshConfig,
    ) -> Result<Self, NavError> {
        let mut raw = Vec::with_capacity(polygons.len());
        for (index, polygon) in polygons.iter().enumerate() {
            raw.push(
                prepare(polygon.vertices, polygon.area, polygon.region)
                    .ok_or(NavError::InvalidPolygon { index })?,
            );
        }
        if raw.is_empty() {
            return Err(NavError::EmptyInput);
        }
        let mut mesh = Self {
            verts: Vec::new(),
            indices: Vec::new(),
            neighbours: Vec::new(),
            polys: Vec::new(),
            links: Vec::new(),
            links_out: Vec::new(),
            links_in: Vec::new(),
            metric: true,
            index: PolyIndex::default(),
            version: 0,
        };
        mesh.assemble(raw, config);
        Ok(mesh)
    }

    /// Builds a mesh from a triangle soup, keeping the triangles that face
    /// up (counter-clockwise seen from above) and are no steeper than
    /// `config.max_slope`. Degenerate triangles are skipped.
    ///
    /// # Errors
    ///
    /// [`NavError::IndexOutOfRange`] when `indices` is not a list of valid
    /// triples, [`NavError::EmptyInput`] when no triangle is walkable.
    pub fn from_triangles(
        vertices: &[Vec3],
        indices: &[u32],
        area: u8,
        region: u32,
        config: &NavMeshConfig,
    ) -> Result<Self, NavError> {
        if !indices.len().is_multiple_of(3) {
            return Err(NavError::IndexOutOfRange);
        }
        let limit = config.max_slope.cos();
        let mut triangles = Vec::new();
        for triple in indices.as_chunks::<3>().0 {
            let corner = |i: usize| vertices.get(triple[i] as usize).copied();
            let (Some(a), Some(b), Some(c)) = (corner(0), corner(1), corner(2)) else {
                return Err(NavError::IndexOutOfRange);
            };
            let Some(normal) = (b - a).cross_unit(c - a) else {
                continue;
            };
            if normal.y > Fixed::ZERO && normal.y >= limit {
                triangles.push([a, b, c]);
            }
        }
        let polygons: Vec<PolygonInput<'_>> = triangles
            .iter()
            .filter(|t| prepare(&t[..], area, region).is_some())
            .map(|t| PolygonInput {
                vertices: &t[..],
                area,
                region,
            })
            .collect();
        Self::from_polygons(&polygons, config)
    }

    /// Replaces every polygon of `region` with `polygons` and reconnects the
    /// mesh. This is how part of the world is rebuilt after it changes.
    /// Polygon ids are reassigned; paths held from before are stale.
    ///
    /// # Errors
    ///
    /// [`NavError::InvalidPolygon`] for a bad polygon (the mesh is then left
    /// unchanged).
    pub fn replace_region(
        &mut self,
        region: u32,
        polygons: &[PolygonInput<'_>],
        config: &NavMeshConfig,
    ) -> Result<(), NavError> {
        let mut added = Vec::with_capacity(polygons.len());
        for (index, polygon) in polygons.iter().enumerate() {
            added.push(
                prepare(polygon.vertices, polygon.area, region)
                    .ok_or(NavError::InvalidPolygon { index })?,
            );
        }
        let mut raw: Vec<RawPoly> = (0..self.polys.len())
            .filter(|&p| self.polys[p].region != region)
            .map(|p| RawPoly {
                verts: self
                    .poly_loop(p as u32)
                    .iter()
                    .map(|&v| self.verts[v as usize])
                    .collect(),
                area: self.polys[p].area,
                region: self.polys[p].region,
            })
            .collect();
        raw.append(&mut added);
        self.assemble(raw, config);
        Ok(())
    }

    /// Removes every polygon of `region`. Polygon ids are reassigned.
    pub fn remove_region(&mut self, region: u32) {
        let config = NavMeshConfig {
            merge_convex: false,
            ..NavMeshConfig::default()
        };
        // An empty replacement cannot fail: there is no polygon to reject.
        let _ = self.replace_region(region, &[], &config);
    }

    fn assemble(&mut self, raw: Vec<RawPoly>, config: &NavMeshConfig) {
        // Weld equal positions into shared vertices.
        let mut lookup: BTreeMap<(i64, i64, i64), u32> = BTreeMap::new();
        let mut verts: Vec<Vec3> = Vec::new();
        let mut loops: Vec<(Vec<u32>, u8, u32)> = Vec::with_capacity(raw.len());
        for poly in raw {
            let mut ring: Vec<u32> = Vec::with_capacity(poly.verts.len());
            for v in poly.verts {
                let key = (v.x.to_bits(), v.y.to_bits(), v.z.to_bits());
                let id = *lookup.entry(key).or_insert_with(|| {
                    verts.push(v);
                    verts.len() as u32 - 1
                });
                if ring.last() != Some(&id) {
                    ring.push(id);
                }
            }
            if ring.len() > 1 && ring.first() == ring.last() {
                ring.pop();
            }
            // Every polygon that got this far has area, so at least three
            // distinct corners survive the welding: polygons stay in the
            // order they were given.
            if ring.len() >= 3 {
                loops.push((ring, poly.area, poly.region));
            }
        }
        if config.merge_convex {
            merge_loops(&verts, &mut loops, config);
        }

        self.verts = verts;
        self.indices.clear();
        self.polys.clear();
        for (ring, area, region) in &loops {
            let first = self.indices.len() as u32;
            self.indices.extend_from_slice(ring);
            let sum = ring
                .iter()
                .fold(Vec3::ZERO, |sum, &v| sum + self.verts[v as usize]);
            let start = xz(self.verts[ring[0] as usize]);
            let (mut low, mut high) = (start, start);
            for &v in ring {
                let p = self.verts[v as usize];
                low = Vec2::new(low.x.min(p.x), low.y.min(p.z));
                high = Vec2::new(high.x.max(p.x), high.y.max(p.z));
            }
            let scale = div_or(Fixed::ONE, Fixed::from_int(ring.len() as i32), Fixed::ZERO);
            self.polys.push(Poly {
                first,
                count: ring.len() as u8,
                area: *area,
                region: *region,
                centre: sum * scale,
                low,
                high,
                level: ring
                    .iter()
                    .all(|&v| self.verts[v as usize].y == self.verts[ring[0] as usize].y)
                    .then(|| self.verts[ring[0] as usize].y),
            });
        }

        // Neighbours: two polygons that use the same pair of vertices.
        self.neighbours.clear();
        self.neighbours.resize(self.indices.len(), NONE);
        let mut edges: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(self.indices.len());
        for (p, poly) in self.polys.iter().enumerate() {
            let ring = &self.indices[poly.first as usize..][..poly.count as usize];
            for e in 0..ring.len() {
                let (a, b) = (ring[e], ring[(e + 1) % ring.len()]);
                edges.push((a.min(b), a.max(b), p as u32, e as u32));
            }
        }
        edges.sort_unstable();
        for pair in edges.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if (a.0, a.1) != (b.0, b.1) {
                continue;
            }
            let slot_a = (self.polys[a.2 as usize].first + a.3) as usize;
            let slot_b = (self.polys[b.2 as usize].first + b.3) as usize;
            if self.neighbours[slot_a] == NONE && self.neighbours[slot_b] == NONE {
                self.neighbours[slot_a] = b.2;
                self.neighbours[slot_b] = a.2;
            }
        }
        self.index = PolyIndex::build(&self.polys);
        self.version += 1;
        self.reattach_links();
    }

    fn reattach_links(&mut self) {
        let mut links = core::mem::take(&mut self.links);
        for link in &mut links {
            link.from_poly = self.nearest_point(link.from, SNAP).map_or(NONE, |(p, _)| p);
            link.to_poly = self.nearest_point(link.to, SNAP).map_or(NONE, |(p, _)| p);
        }
        self.links = links;
        self.index_links();
    }

    fn index_links(&mut self) {
        self.links_out.clear();
        self.links_in.clear();
        self.metric = true;
        for (id, link) in self.links.iter().enumerate() {
            if link.cost < link.from.distance(link.to) {
                self.metric = false;
            }
            if link.from_poly == NONE || link.to_poly == NONE {
                continue;
            }
            let id = id as u32;
            self.links_out.push((link.from_poly, id));
            self.links_in.push((link.to_poly, id));
            if link.bidirectional {
                self.links_out.push((link.to_poly, id | REVERSED));
                self.links_in.push((link.from_poly, id | REVERSED));
            }
        }
        self.links_out.sort_unstable();
        self.links_in.sort_unstable();
    }

    /// The number of polygons.
    #[must_use]
    pub fn poly_count(&self) -> usize {
        self.polys.len()
    }

    fn poly_loop(&self, poly: u32) -> &[u32] {
        match self.polys.get(poly as usize) {
            Some(p) => &self.indices[p.first as usize..][..p.count as usize],
            None => &[],
        }
    }

    fn point(&self, vertex: u32) -> Vec2 {
        xz(self.verts[vertex as usize])
    }

    /// Writes a polygon's vertices to `out` (cleared first), counter-clockwise
    /// in the XZ plane.
    pub fn poly_vertices(&self, poly: u32, out: &mut Vec<Vec3>) {
        out.clear();
        out.extend(self.poly_loop(poly).iter().map(|&v| self.verts[v as usize]));
    }

    /// A polygon's area type; zero for an unknown polygon.
    #[must_use]
    pub fn poly_area(&self, poly: u32) -> u8 {
        self.polys.get(poly as usize).map_or(0, |p| p.area)
    }

    /// Changes a polygon's area type (taken modulo [`NAV_AREAS`]).
    pub fn set_poly_area(&mut self, poly: u32, area: u8) {
        if let Some(p) = self.polys.get_mut(poly as usize) {
            p.area = area % NAV_AREAS as u8;
            self.version += 1;
        }
    }

    /// A polygon's region; [`NONE`] for an unknown polygon.
    #[must_use]
    pub fn poly_region(&self, poly: u32) -> u32 {
        self.polys.get(poly as usize).map_or(NONE, |p| p.region)
    }

    /// The average of a polygon's vertices.
    #[must_use]
    pub fn poly_centre(&self, poly: u32) -> Vec3 {
        self.polys
            .get(poly as usize)
            .map_or(Vec3::ZERO, |p| p.centre)
    }

    /// The polygon across edge `edge` of `poly`, if there is one.
    #[must_use]
    pub fn poly_neighbour(&self, poly: u32, edge: usize) -> Option<u32> {
        let p = self.polys.get(poly as usize)?;
        if edge >= p.count as usize {
            return None;
        }
        Some(self.neighbours[p.first as usize + edge]).filter(|&n| n != NONE)
    }

    fn contains(&self, poly: u32, point: Vec2) -> bool {
        let Some(p) = self.polys.get(poly as usize) else {
            return false;
        };
        if point.x < p.low.x || point.y < p.low.y || point.x > p.high.x || point.y > p.high.y {
            return false;
        }
        let ring = self.poly_loop(poly);
        (0..ring.len()).all(|e| {
            orient(
                self.point(ring[e]),
                self.point(ring[(e + 1) % ring.len()]),
                point,
            ) >= 0
        })
    }

    /// The height of the mesh surface at the XZ of `point` within `poly`.
    /// Outside the polygon the nearest face's plane is extended.
    #[must_use]
    pub fn height_at(&self, poly: u32, point: Vec3) -> Fixed {
        self.height_in(poly, xz(point))
    }

    fn height_in(&self, poly: u32, point: Vec2) -> Fixed {
        if let Some(level) = self.polys.get(poly as usize).and_then(|p| p.level) {
            return level;
        }
        let ring = self.poly_loop(poly);
        if ring.len() < 3 {
            return Fixed::ZERO;
        }
        let a = self.verts[ring[0] as usize];
        let mut fallback = None;
        for i in 1..ring.len() - 1 {
            let b = self.verts[ring[i] as usize];
            let c = self.verts[ring[i + 1] as usize];
            let Some(height) = plane_height(a, b, c, point) else {
                continue;
            };
            let inside = orient(xz(a), xz(b), point) >= 0
                && orient(xz(b), xz(c), point) >= 0
                && orient(xz(c), xz(a), point) >= 0;
            if inside {
                return height;
            }
            fallback.get_or_insert(height);
        }
        fallback.unwrap_or(a.y)
    }

    /// The polygon whose outline contains the XZ of `point`. Where several
    /// floors overlap, the one nearest in height wins.
    #[must_use]
    pub fn locate(&self, point: Vec3) -> Option<u32> {
        self.floor_under(xz(point), Some((point.y, Fixed::MAX)))
    }

    /// Like [`NavMesh::locate`], but only floors within `reach` of the
    /// point's height count: the floor an agent of that height and step
    /// stands on, not one a storey away.
    #[must_use]
    pub fn locate_near(&self, point: Vec3, reach: Fixed) -> Option<u32> {
        self.floor_under(xz(point), Some((point.y, reach.max(Fixed::ZERO))))
    }

    /// The polygon whose outline contains `flat`. With `near` as
    /// `(height, reach)` it is the floor nearest that height among those
    /// within `reach` of it; with `None`, the lowest floor.
    fn floor_under(&self, flat: Vec2, near: Option<(Fixed, Fixed)>) -> Option<u32> {
        // The best floor as (key, polygon): among equal keys the lower id,
        // whatever order the index offers the polygons in.
        let mut best: Option<(Fixed, u32)> = None;
        self.index.each_near(flat, flat, |poly| {
            if !self.contains(poly, flat) {
                return;
            }
            let height = self.height_in(poly, flat);
            let key = match near {
                Some((wanted, reach)) => {
                    let gap = (height - wanted).abs();
                    if gap > reach {
                        return;
                    }
                    gap
                }
                None => height,
            };
            if best.is_none_or(|b| (key, poly) < b) {
                best = Some((key, poly));
            }
        });
        best.map(|(_, poly)| poly)
    }

    /// The point of the mesh nearest to `point`, and its polygon, if one lies
    /// within `max_distance`.
    #[must_use]
    pub fn nearest_point(&self, point: Vec3, max_distance: Fixed) -> Option<(u32, Vec3)> {
        self.nearest(point, Some(max_distance), false)
    }

    /// The nearest point of the mesh to `point` and its polygon; `reach`
    /// bounds how far away it may be (a negative reach finds nothing). With
    /// `level` set, distance is measured in the XZ plane only, as for a
    /// point whose height is not known.
    fn nearest(&self, point: Vec3, reach: Option<Fixed>, level: bool) -> Option<(u32, Vec3)> {
        if reach.is_some_and(|r| r < Fixed::ZERO) {
            return None;
        }
        let limit = reach.map(|r| r.wide_mul(r));
        let flat = xz(point);
        let apart = |candidate: Vec3| {
            if level {
                (xz(candidate) - flat).length_squared_wide()
            } else {
                (candidate - point).length_squared_wide()
            }
        };
        // The best so far as (distance, polygon, point): among equals the
        // lower id, whatever order the polygons are offered in.
        let mut best: Option<(Wide, u32, Vec3)> = None;
        let mut consider = |id: u32| {
            let poly = &self.polys[id as usize];
            // No point of the polygon is nearer than its bounding box is in
            // the plane, which rules most polygons out cheaply.
            let dx = (poly.low.x - flat.x)
                .max(flat.x - poly.high.x)
                .max(Fixed::ZERO);
            let dz = (poly.low.y - flat.y)
                .max(flat.y - poly.high.y)
                .max(Fixed::ZERO);
            let bound = dx.wide_mul(dx) + dz.wide_mul(dz);
            if limit.is_some_and(|l| bound > l) || best.is_some_and(|(k, _, _)| bound > k) {
                return;
            }
            let candidate = if self.contains(id, flat) {
                from_plane(flat, self.height_in(id, flat))
            } else {
                let ring = self.poly_loop(id);
                let mut nearest: Option<(Wide, Vec3)> = None;
                for e in 0..ring.len() {
                    let a = self.verts[ring[e] as usize];
                    let b = self.verts[ring[(e + 1) % ring.len()] as usize];
                    let (on_edge, t) = closest_on_segment(flat, xz(a), xz(b));
                    let lifted = from_plane(on_edge, a.y + (b.y - a.y) * t);
                    let key = apart(lifted);
                    if nearest.is_none_or(|(k, _)| key < k) {
                        nearest = Some((key, lifted));
                    }
                }
                match nearest {
                    Some((_, lifted)) => lifted,
                    None => return,
                }
            };
            let key = apart(candidate);
            if best.is_none_or(|(k, b, _)| (key, id) < (k, b)) {
                best = Some((key, id, candidate));
            }
        };
        // Within a known reach only the polygons near the point need
        // looking at; without one, or when the reach covers most of the
        // mesh, all of them do.
        let indexed = reach.is_some_and(|r| {
            let around = Vec2::new(r, r);
            self.index
                .each_near(flat - around, flat + around, &mut consider)
        });
        if !indexed {
            for id in 0..self.polys.len() as u32 {
                consider(id);
            }
        }
        best.filter(|(key, _, _)| limit.is_none_or(|l| *key <= l))
            .map(|(_, poly, at)| (poly, at))
    }

    /// Adds an off-mesh link — a jump, a ladder, a door — between two points
    /// on or within two units of the mesh. `cost` of `None` uses the link's
    /// length. Returns the link id, or `None` when an end is not near the
    /// mesh.
    pub fn add_link(
        &mut self,
        from: Vec3,
        to: Vec3,
        bidirectional: bool,
        area: u8,
        cost: Option<Fixed>,
    ) -> Option<u32> {
        let (from_poly, from) = self.nearest_point(from, SNAP)?;
        let (to_poly, to) = self.nearest_point(to, SNAP)?;
        self.links.push(Link {
            from,
            to,
            from_poly,
            to_poly,
            bidirectional,
            enabled: true,
            area: area % NAV_AREAS as u8,
            cost: cost.map_or_else(|| from.distance(to), |c| c.max(Fixed::ZERO)),
        });
        self.index_links();
        self.version += 1;
        Some(self.links.len() as u32 - 1)
    }

    /// Opens or closes a link (a door locking, a bridge raising).
    pub fn set_link_enabled(&mut self, link: u32, enabled: bool) {
        if let Some(l) = self.links.get_mut(link as usize)
            && l.enabled != enabled
        {
            l.enabled = enabled;
            self.version += 1;
        }
    }

    /// The two ends of a link, in its forward direction.
    #[must_use]
    pub fn link_ends(&self, link: u32) -> Option<(Vec3, Vec3)> {
        self.links.get(link as usize).map(|l| (l.from, l.to))
    }

    /// The number of off-mesh links, enabled or not.
    #[must_use]
    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Everything about a link, in the form [`NavMesh::add_link`] takes it.
    ///
    /// Together with [`NavMesh::poly_vertices`], [`NavMesh::poly_area`] and
    /// [`NavMesh::poly_region`] this is all a mesh is: to store one, keep
    /// those; to restore it, hand the polygons to
    /// [`NavMesh::from_polygons`] with merging off and add the links in
    /// order. Polygon and link ids come back the same, and so does the
    /// digest.
    #[must_use]
    pub fn link(&self, link: u32) -> Option<LinkInfo> {
        self.links.get(link as usize).map(|l| LinkInfo {
            from: l.from,
            to: l.to,
            bidirectional: l.bidirectional,
            area: l.area,
            cost: l.cost,
            enabled: l.enabled,
        })
    }

    /// This mesh as a search graph over polygons, for [`Search`] and
    /// [`crate::PathService`]. Node ids are polygon ids.
    #[must_use]
    pub fn graph<'a>(&'a self, filter: &'a AreaFilter) -> NavMeshGraph<'a> {
        NavMeshGraph { mesh: self, filter }
    }

    /// Finds the cheapest chain of polygons from `start` to `goal`. Costs
    /// are measured between polygon centres and scaled by the filter's area
    /// costs.
    pub fn find_corridor(
        &self,
        search: &mut Search,
        filter: &AreaFilter,
        start: u32,
        goal: u32,
        out: &mut Vec<u32>,
    ) -> Option<Fixed> {
        search.find_path(&self.graph(filter), start, goal, out)
    }

    /// The codes of the links in `list` attached to `poly`.
    fn links_of(list: &[(u32, u32)], poly: u32) -> impl Iterator<Item = u32> + '_ {
        let first = list.partition_point(|&(p, _)| p < poly);
        list[first..]
            .iter()
            .take_while(move |&&(p, _)| p == poly)
            .map(|&(_, code)| code)
    }

    /// A link code resolved to `(link, entry point, exit point, exit polygon)`.
    fn link_ends_for(&self, code: u32) -> (&Link, Vec3, Vec3, u32, u32) {
        let link = &self.links[(code & !REVERSED) as usize];
        if code & REVERSED == 0 {
            (link, link.from, link.to, link.from_poly, link.to_poly)
        } else {
            (link, link.to, link.from, link.to_poly, link.from_poly)
        }
    }

    fn edge_cost(&self, filter: &AreaFilter, a: u32, b: u32) -> Fixed {
        let (pa, pb) = (&self.polys[a as usize], &self.polys[b as usize]);
        let mean = (filter.cost(pa.area) + filter.cost(pb.area)) * Fixed::from_ratio(1, 2);
        pa.centre.distance(pb.centre) * mean
    }

    fn link_cost(&self, filter: &AreaFilter, code: u32) -> Option<(u32, u32, Fixed)> {
        let (link, entry, exit, source, target) = self.link_ends_for(code);
        if !link.enabled || !filter.passes(link.area) {
            return None;
        }
        let (ps, pt) = (
            self.polys.get(source as usize)?,
            self.polys.get(target as usize)?,
        );
        if !filter.passes(pt.area) {
            return None;
        }
        let cost = ps.centre.distance(entry) * filter.cost(ps.area)
            + link.cost * filter.cost(link.area)
            + exit.distance(pt.centre) * filter.cost(pt.area);
        Some((source, target, cost))
    }

    /// How the corridor gets from polygon `a` to polygon `b`: the cheaper of
    /// their shared boundary and any link between them.
    ///
    /// Two convex polygons can share several edges in a row (where a third
    /// polygon's corner touches one of them, an outline keeps a vertex in the
    /// middle of a straight side); together those edges are one straight
    /// doorway, and the whole of it is the portal.
    fn step_between(&self, filter: &AreaFilter, a: u32, b: u32) -> Option<Step> {
        let offset = self.polys.get(a as usize)?.first as usize;
        let n = self.poly_loop(a).len();
        let shared = |e: usize| self.neighbours[offset + e % n] == b;
        let mut best: Option<(Fixed, Step)> = (0..n)
            .find(|&e| shared(e) && !shared(e + n - 1))
            .map(|first| {
                let count = (1..n).find(|&k| !shared(first + k)).unwrap_or(1);
                (self.edge_cost(filter, a, b), Step::Edge { first, count })
            });
        for code in Self::links_of(&self.links_out, a) {
            if let Some((_, target, cost)) = self.link_cost(filter, code)
                && target == b
                && best.as_ref().is_none_or(|(c, _)| cost < *c)
            {
                best = Some((cost, Step::Link(code)));
            }
        }
        best.map(|(_, step)| step)
    }

    /// Pulls a corridor of polygons taut: the shortest path from `start` to
    /// `end` that stays inside the corridor (the funnel algorithm).
    ///
    /// `out` receives the turning points after `start`, ending with an
    /// [`PathPointKind::End`] at `end`; an off-mesh link contributes its two
    /// ends. `agent_radius` keeps turning points that far from the ends of
    /// the edges they pass, so an agent of that size clears the corners.
    pub fn straight_path(
        &self,
        corridor: &[u32],
        start: Vec3,
        end: Vec3,
        agent_radius: Fixed,
        out: &mut Vec<PathPoint>,
    ) {
        let mut portals = Vec::with_capacity(corridor.len() + 1);
        self.straight_path_filtered(
            corridor,
            (start, end),
            agent_radius,
            &AreaFilter::new(),
            &mut portals,
            out,
        );
    }

    fn straight_path_filtered(
        &self,
        corridor: &[u32],
        (start, end): (Vec3, Vec3),
        agent_radius: Fixed,
        filter: &AreaFilter,
        portals: &mut Vec<(Vec3, Vec3, u32)>,
        out: &mut Vec<PathPoint>,
    ) {
        out.clear();
        portals.clear();
        let Some(&last) = corridor.last() else {
            return;
        };
        let mut from = start;
        portals.push((from, from, corridor[0]));
        for pair in corridor.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            match self.step_between(filter, a, b) {
                Some(Step::Edge { first, count }) => {
                    let ring = self.poly_loop(a);
                    // Walking out through an edge of a counter-clockwise
                    // polygon, the edge's end vertex is on the left.
                    let right = self.verts[ring[first] as usize];
                    let left = self.verts[ring[(first + count) % ring.len()] as usize];
                    let (left, right) = inset(left, right, agent_radius);
                    portals.push((left, right, b));
                }
                Some(Step::Link(code)) => {
                    let (_, entry, exit, _, _) = self.link_ends_for(code);
                    let id = code & !REVERSED;
                    portals.push((entry, entry, a));
                    funnel(portals, out);
                    push_point(out, entry, PathPointKind::LinkStart(id), a, true);
                    push_point(out, exit, PathPointKind::LinkEnd(id), b, true);
                    from = exit;
                    portals.clear();
                    portals.push((from, from, b));
                }
                None => {
                    // The corridor is broken here; end the path where it
                    // stops being connected.
                    let stop = self.poly_centre(a);
                    portals.push((stop, stop, a));
                    funnel(portals, out);
                    push_point(out, stop, PathPointKind::End, a, true);
                    return;
                }
            }
        }
        portals.push((end, end, last));
        funnel(portals, out);
        push_point(out, end, PathPointKind::End, last, true);
    }

    /// Finds a path between two world points: locates both on the mesh
    /// (within two units), searches the polygons and pulls the result taut.
    /// With `agent_radius` zero (a mesh that already keeps its distance from
    /// walls, such as a baked one) turning points that can be seen past are
    /// removed as well.
    /// Returns `false`, with `out` empty, when either point is off the mesh
    /// or there is no route.
    pub fn find_path(
        &self,
        search: &mut Search,
        filter: &AreaFilter,
        start: Vec3,
        end: Vec3,
        agent_radius: Fixed,
        out: &mut Vec<PathPoint>,
    ) -> bool {
        let outcome = self.find_nearest_path(search, filter, start, end, agent_radius, out);
        if outcome != PathOutcome::Complete {
            out.clear();
        }
        outcome == PathOutcome::Complete
    }

    /// Like [`Self::find_path`], but when `end` cannot be reached — it is off
    /// the mesh, or on a part with no route to it — the path leads as near
    /// to it as the search got and the outcome is
    /// [`PathOutcome::Partial`]. [`PathOutcome::NoPath`], with `out` empty,
    /// only when `start` is off the mesh.
    ///
    /// "As near as the search got" is the point closest to the target, in
    /// the XZ plane, among all the polygons that can be reached from the
    /// start.
    pub fn find_nearest_path(
        &self,
        search: &mut Search,
        filter: &AreaFilter,
        start: Vec3,
        end: Vec3,
        agent_radius: Fixed,
        out: &mut Vec<PathPoint>,
    ) -> PathOutcome {
        out.clear();
        let Some((start_poly, start)) = self.nearest_point(start, SNAP) else {
            return PathOutcome::NoPath;
        };
        let Some(plan) = self.plan_begin(
            search,
            filter,
            (start_poly, start),
            Target::Point(end),
            SNAP,
        ) else {
            return PathOutcome::NoPath;
        };
        self.plan_advance(search, filter, &plan, (u32::MAX, 0), agent_radius, out)
            .1
            .unwrap_or(PathOutcome::NoPath)
    }

    /// Starts a point-to-point search from `start`, which lies in
    /// `start_poly`, towards `target`. `snap` is how far the target may be
    /// from the mesh and still count as reached.
    fn plan_begin(
        &self,
        search: &mut Search,
        filter: &AreaFilter,
        (start_poly, start): (u32, Vec3),
        target: Target,
        snap: Fixed,
    ) -> Option<MeshPlan> {
        if start_poly as usize >= self.polys.len() {
            return None;
        }
        // A target in the plane is on the floor under it, the one nearest
        // the height given, before any floor whose edge is merely near.
        let (end, under) = match target {
            Target::Point(end) => (end, None),
            Target::Plane(end) => {
                let flat = xz(end);
                let floor = self.floor_under(flat, Some((end.y, Fixed::MAX)));
                (
                    end,
                    floor.map(|poly| (poly, from_plane(flat, self.height_in(poly, flat)))),
                )
            }
        };
        // The target's polygon guides the search even when the target is
        // out of reach.
        let within_reach = under.or_else(|| self.nearest(end, Some(snap), false));
        let near = within_reach.is_some();
        let (end_poly, on_mesh) = within_reach.or_else(|| self.nearest(end, None, false))?;
        search.entries.reset(self.polys.len());
        search.entries.set(start_poly, Fixed::ZERO, start);
        let graph = EntryGraph::new(self, filter, (end_poly, on_mesh), &mut search.entries);
        search.begin(&graph, start_poly, end_poly);
        search.entries = graph.table.into_inner();
        Some(MeshPlan {
            start_poly,
            start,
            end_poly,
            end: on_mesh,
            wanted: end,
            near,
        })
    }

    /// Continues a search for at most `budget` node expansions, and for at
    /// most `limit` in all when that is not zero. Returns the expansions
    /// spent and, once the search is over, how it ended with the path in
    /// `out`.
    fn plan_advance(
        &self,
        search: &mut Search,
        filter: &AreaFilter,
        plan: &MeshPlan,
        (budget, limit): (u32, u32),
        agent_radius: Fixed,
        out: &mut Vec<PathPoint>,
    ) -> (u32, Option<PathOutcome>) {
        out.clear();
        let before = search.expanded();
        let mut step = budget;
        let mut limited = false;
        if limit > 0 {
            let left = limit.saturating_sub(before);
            if left <= step {
                step = left;
                limited = true;
            }
        }
        let graph = EntryGraph::new(self, filter, (plan.end_poly, plan.end), &mut search.entries);
        let status = search.advance(&graph, step);
        search.entries = graph.table.into_inner();
        let used = search.expanded() - before;
        if status == SearchStatus::InProgress && !limited {
            return (used, None);
        }
        let mut corridor = core::mem::take(&mut search.corridor);
        let reached = status == SearchStatus::Found && search.path(&mut corridor).is_some();
        let target = if reached {
            Some(plan.end)
        } else {
            // The search ran dry or out of budget: of the polygons it
            // reached, take the one that comes closest to the target.
            let flat = xz(plan.wanted);
            let mut best: Option<(Wide, u32, Vec2)> = None;
            search.reached(|poly| {
                let nearest = if self.contains(poly, flat) {
                    flat
                } else {
                    closest_in_ring(self, poly, flat)
                };
                let key = (nearest - flat).length_squared_wide();
                if best.is_none_or(|(k, _, _)| key < k) {
                    best = Some((key, poly, nearest));
                }
            });
            best.filter(|&(_, last, _)| search.path_to(last, &mut corridor).is_some())
                .map(|(_, last, nearest)| from_plane(nearest, self.height_in(last, nearest)))
        };
        let outcome = match target {
            Some(target) => {
                let mut portals = core::mem::take(&mut search.portals);
                self.straight_path_filtered(
                    &corridor,
                    (plan.start, target),
                    agent_radius,
                    filter,
                    &mut portals,
                    out,
                );
                search.portals = portals;
                if agent_radius <= Fixed::ZERO {
                    self.shortcut(plan.start_poly, plan.start, filter, out);
                }
                if reached && plan.near {
                    PathOutcome::Complete
                } else {
                    PathOutcome::Partial
                }
            }
            None => PathOutcome::NoPath,
        };
        search.corridor = corridor;
        (used, Some(outcome))
    }

    /// Drops every turning point that the points either side of it can walk
    /// straight past, provided the straight walk costs no more than the two
    /// legs it replaces. The search weighs doorways, not whole polygons, so
    /// the corridor it picks can hold small detours; this removes them
    /// without ever cutting across ground the search paid to go round. Link
    /// ends are kept.
    fn shortcut(
        &self,
        start_poly: u32,
        start: Vec3,
        filter: &AreaFilter,
        path: &mut Vec<PathPoint>,
    ) {
        let mut from = (start, start_poly);
        let mut i = 0;
        while i + 1 < path.len() {
            if path[i].kind == PathPointKind::Corner
                && self.may_skip(
                    from.1,
                    xz(from.0),
                    xz(path[i].position),
                    xz(path[i + 1].position),
                    filter,
                )
            {
                path.remove(i);
                continue;
            }
            from = (path[i].position, path[i].poly);
            i += 1;
        }
    }

    /// Whether a walker at `from` (in `poly`) bound for `to` by way of `via`
    /// may go straight to `to`: the line must be open, and where area costs
    /// differ it must not cost more than the two legs.
    fn may_skip(&self, poly: u32, from: Vec2, via: Vec2, to: Vec2, filter: &AreaFilter) -> bool {
        if poly as usize >= self.polys.len() {
            return false;
        }
        let direct = self.cast(poly, from, to, filter);
        if direct.edge.is_some() {
            return false;
        }
        if filter.is_uniform() {
            return true;
        }
        let first = self.cast(poly, from, via, filter);
        if first.edge.is_some() {
            return false;
        }
        let second = self.cast(first.poly, via, to, filter);
        second.edge.is_none()
            && direct.weight * (to - from).length()
                <= first.weight * (via - from).length() + second.weight * (to - via).length()
    }

    /// Walks the segment `from..to` across the mesh, polygon by polygon.
    ///
    /// Which edge the segment leaves a polygon through is decided with exact
    /// side tests rather than by comparing rounded crossing times: the exit
    /// edge is the one whose start lies right of the segment and whose end
    /// lies left of it. A segment that leaves exactly through a vertex is
    /// handed to [`Self::enter_at_vertex`], which finds the polygon it
    /// continues into among those around that vertex.
    fn cast(&self, start_poly: u32, from: Vec2, to: Vec2, filter: &AreaFilter) -> Cast {
        let direction = to - from;
        let mut poly = start_poly;
        let mut reached = Fixed::ZERO;
        // Where the line entered the current polygon, and the cost gathered
        // in the polygons before it.
        let mut entered = Fixed::ZERO;
        let mut weight = Fixed::ZERO;
        let rate = |poly: u32| filter.cost(self.polys[poly as usize].area);
        for _ in 0..self.polys.len() * 2 + 8 {
            let first = self.polys[poly as usize].first as usize;
            let ring = self.poly_loop(poly);
            let mut inside = true;
            let mut across: Option<usize> = None;
            let mut corner: Option<(usize, u32)> = None;
            let mut outside: Option<usize> = None;
            for e in 0..ring.len() {
                let (start, end) = (ring[e], ring[(e + 1) % ring.len()]);
                let (a, b) = (self.point(start), self.point(end));
                if orient(a, b, to) >= 0 {
                    continue;
                }
                inside = false;
                outside = Some(e);
                match (orient(from, to, a), orient(from, to, b)) {
                    (-1, 1) => across = Some(e),
                    (-1, 0) => corner = Some((e, end)),
                    (0, 1) => corner = Some((e, start)),
                    _ => {}
                }
            }
            if inside {
                return Cast {
                    t: Fixed::ONE,
                    weight: weight + (Fixed::ONE - entered) * rate(poly),
                    poly,
                    edge: None,
                };
            }
            let next = if let Some(e) = across {
                let a = self.point(ring[e]);
                let edge = self.point(ring[(e + 1) % ring.len()]) - a;
                reached = clamp(
                    div_or((a - from).cross(edge), direction.cross(edge), reached),
                    reached,
                    Fixed::ONE,
                );
                let next = self.neighbours[first + e];
                (next != NONE && filter.passes(self.polys[next as usize].area))
                    .then_some(next)
                    .ok_or(Some(e))
            } else if let Some((e, vertex)) = corner {
                let along = (self.point(vertex) - from).dot(direction);
                reached = clamp(
                    div_or(along, direction.length_squared(), reached),
                    reached,
                    Fixed::ONE,
                );
                self.enter_at_vertex(poly, vertex, direction, filter)
                    .ok_or(Some(e))
            } else {
                // The segment does not pass through this polygon at all: the
                // start was not inside it. Stop where the walk stands.
                Err(outside)
            };
            weight += (reached - entered) * rate(poly);
            entered = reached;
            match next {
                Ok(next) => poly = next,
                Err(edge) => {
                    return Cast {
                        t: reached,
                        weight,
                        poly,
                        edge: edge.or(Some(0)),
                    };
                }
            }
        }
        Cast {
            t: reached,
            weight,
            poly,
            edge: Some(0),
        }
    }

    /// The polygon a segment heading in `direction` continues into after
    /// passing exactly through `vertex` on the boundary of `poly`: the one
    /// whose corner at that vertex contains the direction. The polygons
    /// around the vertex are visited by turning each way through shared,
    /// passable edges; `None` means walls close the vertex off.
    fn enter_at_vertex(
        &self,
        poly: u32,
        vertex: u32,
        direction: Vec2,
        filter: &AreaFilter,
    ) -> Option<u32> {
        let at = self.point(vertex);
        for clockwise in [false, true] {
            let mut current = poly;
            for _ in 0..64 {
                let ring = self.poly_loop(current);
                let n = ring.len();
                let k = ring.iter().position(|&v| v == vertex)?;
                let before = self.point(ring[(k + n - 1) % n]);
                let after = self.point(ring[(k + 1) % n]);
                if current != poly
                    && cross_wide(at - before, direction).signum() >= 0
                    && cross_wide(after - at, direction).signum() >= 0
                {
                    return Some(current);
                }
                let edge = if clockwise { (k + n - 1) % n } else { k };
                let next = self.neighbours[self.polys[current as usize].first as usize + edge];
                if next == NONE || next == poly || !filter.passes(self.polys[next as usize].area) {
                    break;
                }
                current = next;
            }
        }
        None
    }

    /// Walks the straight line from `start` (inside `start_poly`) towards
    /// `end` across the mesh and reports where it first meets a wall — an
    /// edge with no neighbour, or one the filter forbids. Heights are
    /// ignored; the test runs on the XZ projection.
    ///
    /// A line that only touches the boundary — running along a wall or
    /// through a corner between two walkable polygons — is not a hit.
    #[must_use]
    pub fn raycast(&self, start_poly: u32, start: Vec3, end: Vec3, filter: &AreaFilter) -> RayHit {
        if start_poly as usize >= self.polys.len() {
            return RayHit {
                point: start,
                poly: start_poly,
                hit: true,
                t: Fixed::ZERO,
            };
        }
        let (from, to) = (xz(start), xz(end));
        let cast = self.cast(start_poly, from, to, filter);
        let flat = from + (to - from) * cast.t;
        RayHit {
            point: from_plane(flat, self.height_in(cast.poly, flat)),
            poly: cast.poly,
            hit: cast.edge.is_some(),
            t: cast.t,
        }
    }

    /// Moves a point from `from` (inside `start_poly`) towards `to`, sliding
    /// along walls it runs into. Returns the reached position, on the mesh
    /// surface, and its polygon.
    #[must_use]
    pub fn move_along(
        &self,
        start_poly: u32,
        from: Vec3,
        to: Vec3,
        filter: &AreaFilter,
    ) -> (Vec3, u32) {
        if start_poly as usize >= self.polys.len() {
            return (from, start_poly);
        }
        let (at, poly) = self.slide(start_poly, xz(from), xz(to), filter);
        (from_plane(at, self.height_in(poly, at)), poly)
    }

    /// [`Self::move_along`] in the plane, for a valid `start_poly`.
    fn slide(&self, start_poly: u32, from: Vec2, to: Vec2, filter: &AreaFilter) -> (Vec2, u32) {
        let mut poly = start_poly;
        let mut at = from;
        let mut target = to;
        for _ in 0..3 {
            let cast = self.cast(poly, at, target, filter);
            poly = cast.poly;
            let Some(edge) = cast.edge else {
                at = target;
                break;
            };
            let hit = at + (target - at) * cast.t;
            let ring = self.poly_loop(poly);
            let a = self.point(ring[edge]);
            let b = self.point(ring[(edge + 1) % ring.len()]);
            let Some(along) = (b - a).normalize() else {
                at = self.settle(poly, hit);
                break;
            };
            // Step just inside the wall, then spend what is left of the move
            // along it.
            at = self.settle(poly, hit + along.perpendicular() * NUDGE);
            let rest = along * (target - hit).dot(along);
            if rest == Vec2::ZERO {
                break;
            }
            target = at + rest;
        }
        (at, poly)
    }

    /// `point` if it is inside `poly`, otherwise a point just inside the
    /// polygon on the way to its centre.
    fn settle(&self, poly: u32, point: Vec2) -> Vec2 {
        if self.contains(poly, point) {
            return point;
        }
        let centre = xz(self.polys[poly as usize].centre);
        for step in [NUDGE, NUDGE * Fixed::from_int(16)] {
            if let Some(toward) = (centre - point).normalize() {
                let moved = point + toward * step;
                if self.contains(poly, moved) {
                    return moved;
                }
            }
        }
        closest_in_ring(self, poly, point)
    }

    /// Writes every wall of the mesh — the polygon edges with no neighbour,
    /// with straight runs of them joined into one — to `out` (cleared first)
    /// as segments in the XZ plane, the walkable side on the left of each.
    /// For a crowd: on a baked mesh, which already keeps the agent radius
    /// clear, give them to `Crowd::add_boundary`; on a hand-made mesh, to
    /// `Crowd::add_obstacle`, which keeps agents a radius away from them.
    pub fn boundary_segments(&self, out: &mut Vec<(Vec2, Vec2)>) {
        out.clear();
        // Wall edges as vertex pairs, each running with the walkable side on
        // its left; a wall continues where another edge starts at its end.
        let mut edges: Vec<(u32, u32)> = Vec::new();
        for (p, poly) in self.polys.iter().enumerate() {
            let ring = self.poly_loop(p as u32);
            for e in 0..ring.len() {
                if self.neighbours[poly.first as usize + e] == NONE {
                    edges.push((ring[e], ring[(e + 1) % ring.len()]));
                }
            }
        }
        let starts: BTreeMap<u32, usize> = edges
            .iter()
            .enumerate()
            .rev()
            .map(|(i, &(start, _))| (start, i))
            .collect();
        let ends: BTreeMap<u32, usize> = edges
            .iter()
            .enumerate()
            .rev()
            .map(|(i, &(_, end))| (end, i))
            .collect();
        // Two edges form one straight wall when the second starts where the
        // first ends and carries straight on.
        let continues = |first: (u32, u32), second: (u32, u32)| {
            let (a, b, c) = (
                self.point(first.0),
                self.point(first.1),
                self.point(second.1),
            );
            first.1 == second.0 && orient(a, b, c) == 0 && (b - a).dot(c - b) > Fixed::ZERO
        };
        let mut joined = vec![false; edges.len()];
        for i in 0..edges.len() {
            // Start only from the first edge of a straight run.
            let follows = ends
                .get(&edges[i].0)
                .is_some_and(|&before| before != i && continues(edges[before], edges[i]));
            if joined[i] || follows {
                continue;
            }
            joined[i] = true;
            let mut last = i;
            while let Some(&next) = starts.get(&edges[last].1) {
                if joined[next] || !continues(edges[last], edges[next]) {
                    break;
                }
                joined[next] = true;
                last = next;
            }
            out.push((self.point(edges[i].0), self.point(edges[last].1)));
        }
        // Whatever is left belongs to runs whose first edge could not be
        // told (several walls meeting at one vertex); emit those as they are.
        for (i, &(start, end)) in edges.iter().enumerate() {
            if !joined[i] {
                out.push((self.point(start), self.point(end)));
            }
        }
    }

    /// A random point on the mesh, uniform over the walkable area the filter
    /// allows, with its polygon.
    #[expect(
        clippy::many_single_char_names,
        reason = "a, b, c are the triangle's corners and u, v its barycentric coordinates"
    )]
    pub fn random_point(&self, rng: &mut Rng, filter: &AreaFilter) -> Option<(u32, Vec3)> {
        let weight = |poly: u32| -> u64 {
            if !filter.passes(self.polys[poly as usize].area) {
                return 0;
            }
            let outline = self.poly_loop(poly);
            let a = self.point(outline[0]);
            let twice = (1..outline.len() - 1).fold(Wide::ZERO, |sum, i| {
                sum + cross_wide(self.point(outline[i]) - a, self.point(outline[i + 1]) - a)
            });
            // Scaled down so the sum over any mesh fits; only ratios matter.
            (twice.to_bits().max(0) >> 24).min(i128::from(u32::MAX)) as u64
        };
        let total: u64 = (0..self.polys.len() as u32).map(weight).sum();
        let mut pick = rng.below_u64(NonZeroU64::new(total)?);
        let mut chosen = None;
        for poly in 0..self.polys.len() as u32 {
            let w = weight(poly);
            if pick < w {
                chosen = Some(poly);
                break;
            }
            pick -= w;
        }
        let poly = chosen?;
        // A uniform point of one fan triangle, chosen by area.
        let outline = self.poly_loop(poly);
        let a = self.verts[outline[0] as usize];
        let area = |i: usize| -> u64 {
            let twice = cross_wide(
                self.point(outline[i]) - xz(a),
                self.point(outline[i + 1]) - xz(a),
            );
            (twice.to_bits().max(0) >> 24).min(i128::from(u32::MAX)) as u64
        };
        let fan: u64 = (1..outline.len() - 1).map(area).sum();
        // A sliver's triangles can all round to no weight; the first then
        // stands for the polygon.
        let mut pick = NonZeroU64::new(fan).map_or(0, |total| rng.below_u64(total));
        let mut triangle = 1;
        for i in 1..outline.len() - 1 {
            let w = area(i);
            if pick < w {
                triangle = i;
                break;
            }
            pick -= w;
        }
        let b = self.verts[outline[triangle] as usize];
        let c = self.verts[outline[triangle + 1] as usize];
        let mut u = Fixed::from_bits(i64::from(rng.next_u32() >> 16));
        let mut v = Fixed::from_bits(i64::from(rng.next_u32() >> 16));
        if u + v > Fixed::ONE {
            u = Fixed::ONE - u;
            v = Fixed::ONE - v;
        }
        Some((poly, a + (b - a) * u + (c - a) * v))
    }

    /// A counter that advances whenever polygons, areas or links change.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// A digest of the polygons (outline positions, area, region, in
    /// polygon order) and the links. Neighbour tables are derived from the
    /// geometry, vertex numbering is an accident of construction and the
    /// version counter is bookkeeping; all three are left out.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(self.polys.len() as u64);
        for (p, poly) in self.polys.iter().enumerate() {
            hash.word(
                u64::from(poly.count) << 40 | u64::from(poly.area) << 32 | u64::from(poly.region),
            );
            for &v in self.poly_loop(p as u32) {
                hash.vec3(self.verts[v as usize]);
            }
        }
        hash.word(self.links.len() as u64);
        for link in &self.links {
            hash.vec3(link.from);
            hash.vec3(link.to);
            hash.fixed(link.cost);
            hash.word(
                u64::from(link.bidirectional) << 9
                    | u64::from(link.enabled) << 8
                    | u64::from(link.area),
            );
        }
        hash.finish()
    }
}

/// The closest point of a polygon's outline to `point`.
fn closest_in_ring(mesh: &NavMesh, poly: u32, point: Vec2) -> Vec2 {
    let ring = mesh.poly_loop(poly);
    let mut best: Option<(Wide, Vec2)> = None;
    for e in 0..ring.len() {
        let (on_edge, _) = closest_on_segment(
            point,
            mesh.point(ring[e]),
            mesh.point(ring[(e + 1) % ring.len()]),
        );
        let key = (on_edge - point).length_squared_wide();
        if best.is_none_or(|(k, _)| key < k) {
            best = Some((key, on_edge));
        }
    }
    best.map_or(point, |(_, p)| p)
}

/// Checks a polygon and returns it wound counter-clockwise in XZ.
fn prepare(vertices: &[Vec3], area: u8, region: u32) -> Option<RawPoly> {
    let n = vertices.len();
    if !(3..=255).contains(&n) {
        return None;
    }
    let mut verts = vertices.to_vec();
    let origin = xz(verts[0]);
    let twice = (1..n - 1).fold(Wide::ZERO, |sum, i| {
        sum + cross_wide(xz(verts[i]) - origin, xz(verts[i + 1]) - origin)
    });
    match twice.signum() {
        0 => return None,
        -1 => verts.reverse(),
        _ => {}
    }
    // Convex and simple: every vertex lies on or to the left of every edge.
    // Testing only consecutive turns would let through an outline that turns
    // left all the way round but crosses itself, like a star drawn in one
    // stroke.
    let convex = (0..n).all(|i| {
        let (a, b) = (xz(verts[i]), xz(verts[(i + 1) % n]));
        verts.iter().all(|&v| orient(a, b, xz(v)) >= 0)
    });
    // A simple outline visits each corner once. Repeats next to each other
    // are one corner (they are welded); a corner that comes round again
    // later means the outline goes round more than once.
    let key = |v: Vec3| (v.x.to_bits(), v.y.to_bits(), v.z.to_bits());
    let mut corners: Vec<(i64, i64, i64)> = Vec::with_capacity(n);
    for &v in &verts {
        if corners.last() != Some(&key(v)) {
            corners.push(key(v));
        }
    }
    if corners.len() > 1 && corners.first() == corners.last() {
        corners.pop();
    }
    corners.sort_unstable();
    let simple = corners.windows(2).all(|pair| pair[0] != pair[1]);
    (convex && simple).then_some(RawPoly {
        verts,
        area: area % NAV_AREAS as u8,
        region,
    })
}

/// The height at `point` of the plane through three vertices, or `None`
/// when they are collinear in XZ.
#[expect(
    clippy::many_single_char_names,
    reason = "a, b, c are the triangle's corners and u, v its barycentric coordinates"
)]
fn plane_height(a: Vec3, b: Vec3, c: Vec3, point: Vec2) -> Option<Fixed> {
    let (e1, e2, d) = (xz(b) - xz(a), xz(c) - xz(a), point - xz(a));
    let determinant = cross_wide(e1, e2).to_bits();
    if determinant == 0 {
        return None;
    }
    let ratio = |numerator: Wide| -> Fixed {
        let scaled = numerator
            .to_bits()
            .saturating_mul(1 << 16)
            .checked_div(determinant)
            .unwrap_or(0);
        Fixed::from_bits(scaled.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
    };
    let u = ratio(cross_wide(d, e2));
    let v = ratio(cross_wide(e1, d));
    Some(a.y + (b.y - a.y) * u + (c.y - a.y) * v)
}

/// Moves both ends of a portal inwards by `radius` (or to the middle when
/// the portal is narrower than a diameter).
fn inset(left: Vec3, right: Vec3, radius: Fixed) -> (Vec3, Vec3) {
    if radius <= Fixed::ZERO {
        return (left, right);
    }
    let width = xz(right - left).length();
    let share = div_or(radius, width, Fixed::ONE).min(Fixed::from_ratio(1, 2));
    let across = right - left;
    (left + across * share, right - across * share)
}

fn push_point(
    out: &mut Vec<PathPoint>,
    position: Vec3,
    kind: PathPointKind,
    poly: u32,
    force: bool,
) {
    if !force && out.last().is_some_and(|p| xz(p.position) == xz(position)) {
        return;
    }
    out.push(PathPoint {
        position,
        kind,
        poly,
    });
}

/// The funnel algorithm over a list of portals `(left, right, polygon after
/// the portal)`. The first portal is the start point twice and the last the
/// target twice; turning points strictly between them are appended to `out`.
fn funnel(portals: &[(Vec3, Vec3, u32)], out: &mut Vec<PathPoint>) {
    let (Some(&(start, _, _)), Some(&(target, _, _))) = (portals.first(), portals.last()) else {
        return;
    };
    let flat = |i: usize, left: bool| {
        let (l, r, _) = portals[i];
        xz(if left { l } else { r })
    };
    let emit = |index: usize, left: bool, out: &mut Vec<PathPoint>| {
        let (l, r, poly) = portals[index];
        let position = if left { l } else { r };
        if xz(position) != xz(start) && xz(position) != xz(target) {
            push_point(out, position, PathPointKind::Corner, poly, false);
        }
    };
    let (mut apex, mut left, mut right) = (xz(start), xz(start), xz(start));
    let (mut left_at, mut right_at) = (0usize, 0usize);
    let mut i = 1;
    while i < portals.len() {
        let (new_left, new_right) = (flat(i, true), flat(i, false));
        // Narrow the right side.
        if orient(apex, right, new_right) >= 0 {
            if apex == right || orient(apex, left, new_right) < 0 {
                right = new_right;
                right_at = i;
            } else {
                // The right side crossed the left: the left vertex is a
                // corner, and the funnel restarts from it.
                emit(left_at, true, out);
                apex = left;
                right = apex;
                right_at = left_at;
                i = left_at + 1;
                continue;
            }
        }
        // Narrow the left side.
        if orient(apex, left, new_left) <= 0 {
            if apex == left || orient(apex, right, new_left) > 0 {
                left = new_left;
                left_at = i;
            } else {
                emit(right_at, false, out);
                apex = right;
                left = apex;
                left_at = right_at;
                i = right_at + 1;
                continue;
            }
        }
        i += 1;
    }
}

/// Merges neighbouring loops into larger convex ones, greedily and in index
/// order.
#[expect(
    clippy::many_single_char_names,
    reason = "p and q are the two polygons, e and f their shared edge, a and b its ends"
)]
fn merge_loops(verts: &[Vec3], loops: &mut Vec<(Vec<u32>, u8, u32)>, config: &NavMeshConfig) {
    let limit = usize::from(config.max_poly_verts.clamp(3, 32));
    let flat = |v: u32| xz(verts[v as usize]);
    // Directed edge -> the loop that owns it.
    let mut owner: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    for (p, (ring, _, _)) in loops.iter().enumerate() {
        for e in 0..ring.len() {
            owner.insert((ring[e], ring[(e + 1) % ring.len()]), p as u32);
        }
    }
    let mut alive = vec![true; loops.len()];
    for p in 0..loops.len() {
        if !alive[p] {
            continue;
        }
        'again: loop {
            let ring = loops[p].0.clone();
            let np = ring.len();
            for e in 0..np {
                let (a, b) = (ring[e], ring[(e + 1) % np]);
                let Some(&q) = owner.get(&(b, a)) else {
                    continue;
                };
                let q = q as usize;
                if q == p || !alive[q] || loops[q].1 != loops[p].1 || loops[q].2 != loops[p].2 {
                    continue;
                }
                let other = loops[q].0.clone();
                let nq = other.len();
                let Some(f) = (0..nq).find(|&f| other[f] == b && other[(f + 1) % nq] == a) else {
                    continue;
                };
                if np + nq - 2 > limit {
                    continue;
                }
                // The two vertices where the outlines join must stay convex
                // and must not fold back on themselves.
                let turn_ok = |before: u32, at: u32, after: u32| {
                    let (x, y, z) = (flat(before), flat(at), flat(after));
                    match orient(x, y, z) {
                        1 => true,
                        0 => (y - x).dot(z - y) > Fixed::ZERO,
                        _ => false,
                    }
                };
                if !turn_ok(ring[(e + np - 1) % np], a, other[(f + 2) % nq])
                    || !turn_ok(other[(f + nq - 1) % nq], b, ring[(e + 2) % np])
                {
                    continue;
                }
                if !coplanar(verts, &ring, &other, config.max_height_error) {
                    continue;
                }
                let mut merged = Vec::with_capacity(np + nq - 2);
                merged.extend((0..np).map(|k| ring[(e + 1 + k) % np]));
                merged.extend((0..nq - 2).map(|k| other[(f + 2 + k) % nq]));
                for (old, id) in [(&ring, p), (&other, q)] {
                    for k in 0..old.len() {
                        let key = (old[k], old[(k + 1) % old.len()]);
                        if owner.get(&key) == Some(&(id as u32)) {
                            owner.remove(&key);
                        }
                    }
                }
                for k in 0..merged.len() {
                    owner.insert((merged[k], merged[(k + 1) % merged.len()]), p as u32);
                }
                loops[p].0 = merged;
                alive[q] = false;
                continue 'again;
            }
            break;
        }
    }
    let mut keep = alive.into_iter();
    loops.retain(|_| keep.next().unwrap_or(false));
}

/// Whether every vertex of `other` lies within `tolerance` of the plane of
/// `ring` (taken from its first non-degenerate fan triangle).
fn coplanar(verts: &[Vec3], ring: &[u32], other: &[u32], tolerance: Fixed) -> bool {
    let a = verts[ring[0] as usize];
    for i in 1..ring.len() - 1 {
        let (b, c) = (verts[ring[i] as usize], verts[ring[i + 1] as usize]);
        if plane_height(a, b, c, xz(a)).is_none() {
            continue;
        }
        return other.iter().all(|&v| {
            let p = verts[v as usize];
            plane_height(a, b, c, xz(p)).is_some_and(|h| (h - p.y).abs() <= tolerance)
        });
    }
    false
}

/// A [`NavMesh`] seen as a graph of polygons under one agent's
/// [`AreaFilter`].
#[derive(Clone, Copy)]
pub struct NavMeshGraph<'a> {
    mesh: &'a NavMesh,
    filter: &'a AreaFilter,
}

impl Graph for NavMeshGraph<'_> {
    fn node_count(&self) -> usize {
        self.mesh.polys.len()
    }

    fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        let mesh = self.mesh;
        let Some(poly) = mesh.polys.get(node as usize) else {
            return;
        };
        for e in 0..poly.count as usize {
            let next = mesh.neighbours[poly.first as usize + e];
            if next != NONE && self.filter.passes(mesh.polys[next as usize].area) {
                visit(next, mesh.edge_cost(self.filter, node, next));
            }
        }
        for code in NavMesh::links_of(&mesh.links_out, node) {
            if let Some((_, target, cost)) = mesh.link_cost(self.filter, code) {
                visit(target, cost);
            }
        }
    }

    fn heuristic(&self, from: u32, to: u32) -> Fixed {
        let mesh = self.mesh;
        if !mesh.metric || self.filter.min_cost == Fixed::ZERO {
            return Fixed::ZERO;
        }
        match (mesh.polys.get(from as usize), mesh.polys.get(to as usize)) {
            (Some(a), Some(b)) => a.centre.distance(b.centre) * self.filter.min_cost,
            _ => Fixed::ZERO,
        }
    }
}

impl ReverseGraph for NavMeshGraph<'_> {
    fn predecessors(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        let mesh = self.mesh;
        let Some(poly) = mesh.polys.get(node as usize) else {
            return;
        };
        if !self.filter.passes(poly.area) {
            return;
        }
        for e in 0..poly.count as usize {
            let from = mesh.neighbours[poly.first as usize + e];
            if from != NONE {
                visit(from, mesh.edge_cost(self.filter, from, node));
            }
        }
        for code in NavMesh::links_of(&mesh.links_in, node) {
            if let Some((source, _, cost)) = mesh.link_cost(self.filter, code) {
                visit(source, cost);
            }
        }
    }
}

/// Where a point-to-point search should end.
#[derive(Clone, Copy)]
enum Target {
    /// At this point, or the point of the mesh nearest it.
    Point(Vec3),
    /// At this plane position on the floor under it nearest this height, or
    /// the point of the mesh nearest it where no floor lies under it.
    Plane(Vec3),
}

/// The ends of a point-to-point search in progress.
#[derive(Clone, Copy)]
pub(crate) struct MeshPlan {
    start_poly: u32,
    start: Vec3,
    end_poly: u32,
    /// The point of the mesh nearest the target.
    end: Vec3,
    /// The target as it was asked for.
    wanted: Vec3,
    /// Whether the target is close enough to the mesh to count as on it.
    near: bool,
}

/// The polygon graph as one point-to-point request sees it.
///
/// Here the cost of stepping into a polygon is the walk from where the path
/// entered the polygon before it to the middle of the doorway between them —
/// not the distance between polygon centres, which says little when polygons
/// are large. Entry points depend on the route taken, so the view keeps, per
/// polygon, the best cost offered so far and the entry point that came with
/// it; the search accepts exactly the offers that improve on that cost, which
/// keeps the two in step. The table is borrowed from the search's scratch
/// for the length of one call and handed back, so a search can pause
/// between calls and no query allocates one.
struct EntryGraph<'a> {
    mesh: &'a NavMesh,
    filter: &'a AreaFilter,
    goal: Vec3,
    goal_poly: u32,
    table: RefCell<EntryTable>,
}

impl<'a> EntryGraph<'a> {
    fn new(
        mesh: &'a NavMesh,
        filter: &'a AreaFilter,
        (goal_poly, goal): (u32, Vec3),
        table: &mut EntryTable,
    ) -> Self {
        Self {
            mesh,
            filter,
            goal,
            goal_poly,
            table: RefCell::new(core::mem::take(table)),
        }
    }

    /// Records an offer to reach `poly` at `cost` through `entry`, and adds
    /// the last stretch to the goal when `poly` is the goal's polygon.
    /// Returns the cost of the step as the search should see it.
    fn offer(&self, poly: u32, base: Fixed, step: Fixed, entry: Vec3) -> Fixed {
        let area = self.mesh.polys[poly as usize].area;
        let step = if poly == self.goal_poly {
            step + entry.distance(self.goal) * self.filter.cost(area)
        } else {
            step
        };
        let mut table = self.table.borrow_mut();
        if base + step < table.get(poly).0 {
            table.set(poly, base + step, entry);
        }
        step
    }
}

impl Graph for EntryGraph<'_> {
    fn node_count(&self) -> usize {
        self.mesh.polys.len()
    }

    fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        let mesh = self.mesh;
        let Some(poly) = mesh.polys.get(node as usize) else {
            return;
        };
        let (base, from) = self.table.borrow().get(node);
        if base == Fixed::MAX {
            return;
        }
        let rate = self.filter.cost(poly.area);
        let ring = mesh.poly_loop(node);
        let n = ring.len();
        let across = |e: usize| mesh.neighbours[poly.first as usize + e % n];
        for e in 0..n {
            let next = across(e);
            if next == NONE
                || (e > 0 && across(e - 1) == next)
                || !self.filter.passes(mesh.polys[next as usize].area)
            {
                continue;
            }
            // The doorway is the whole run of edges shared with `next`.
            let run = (1..n).find(|&k| across(e + k) != next).unwrap_or(1);
            let (a, b) = (
                mesh.verts[ring[e] as usize],
                mesh.verts[ring[(e + run) % n] as usize],
            );
            let middle = a + (b - a) * Fixed::from_ratio(1, 2);
            let step = self.offer(next, base, from.distance(middle) * rate, middle);
            visit(next, step);
        }
        for code in NavMesh::links_of(&mesh.links_out, node) {
            let (link, entry, exit, _, target) = mesh.link_ends_for(code);
            let Some(landing) = mesh.polys.get(target as usize) else {
                continue;
            };
            if !link.enabled || !self.filter.passes(link.area) || !self.filter.passes(landing.area)
            {
                continue;
            }
            let walk = from.distance(entry) * rate + link.cost * self.filter.cost(link.area);
            let step = self.offer(target, base, walk, exit);
            visit(target, step);
        }
    }

    fn heuristic(&self, from: u32, _to: u32) -> Fixed {
        if from == self.goal_poly || !self.mesh.metric || self.filter.min_cost == Fixed::ZERO {
            return Fixed::ZERO;
        }
        let (_, entry) = self.table.borrow().get(from);
        entry.distance(self.goal) * self.filter.min_cost
    }
}

/// A [`NavMesh`] as a crowd surface. The hint is the polygon an agent is in.
///
/// An agent is kept on its polygon from step to step while that polygon
/// still lies under it within the vertical reach of its height. When it does
/// not — the agent is new, it was teleported, or the mesh was rebuilt and
/// ids now name other polygons — it is found again under its plane
/// position: on the floor nearest its last height among those within the
/// vertical reach; failing that on the nearest point of the mesh within the
/// snap distance; failing that on the floor under it nearest its height,
/// however far. An agent whose height was never given is put on the lowest
/// floor under it.
///
/// The surface holds no search of its own: the state of a path search lives
/// in the [`PathScratch`] its caller passes, so a surface may be made afresh
/// every step.
pub struct NavMeshSurface<'a> {
    mesh: &'a NavMesh,
    filter: AreaFilter,
    /// The filter's fingerprint, for knowing a search begun under it.
    filter_print: u64,
    agent_radius: Fixed,
    snap: Fixed,
    reach: Fixed,
    /// Working state for [`Surface::find_corners`].
    own: PathScratch,
}

impl<'a> NavMeshSurface<'a> {
    /// A surface over `mesh` for agents of `agent_radius` obeying `filter`.
    /// The snap distance is 2 units and the vertical reach 2.5 (an agent
    /// 2 tall that steps up half a unit).
    #[must_use]
    pub fn new(mesh: &'a NavMesh, filter: AreaFilter, agent_radius: Fixed) -> Self {
        Self {
            mesh,
            filter_print: filter.fingerprint(),
            filter,
            agent_radius,
            snap: SNAP,
            reach: Fixed::from_ratio(5, 2),
            own: PathScratch::new(),
        }
    }

    /// Sets how far from the mesh a point may be and still be put on it: an
    /// agent just off an edge, or a destination beside the floor. Negative
    /// values count as zero.
    #[must_use]
    pub fn with_snap_distance(mut self, distance: Fixed) -> Self {
        self.snap = distance.max(Fixed::ZERO);
        self
    }

    /// Sets how far above or below an agent's known height a floor may be
    /// and still be the floor it stands on: about the agent's height plus
    /// the step it can climb. Keep it under the spacing of storeys. Negative
    /// values count as zero.
    #[must_use]
    pub fn with_vertical_reach(mut self, reach: Fixed) -> Self {
        self.reach = reach.max(Fixed::ZERO);
        self
    }

    /// The world position of a plane point given the hint of the agent
    /// standing there.
    #[must_use]
    pub fn lift(&self, hint: u32, position: Vec2) -> Vec3 {
        from_plane(position, self.mesh.height_in(hint, position))
    }

    fn valid(&self, hint: u32) -> bool {
        (hint as usize) < self.mesh.polys.len()
    }

    /// What a search begun on this surface must find again to carry on.
    fn shape(&self) -> (u64, usize, u64) {
        (self.mesh.version, self.mesh.polys.len(), self.filter_print)
    }
}

impl Surface for NavMeshSurface<'_> {
    fn locate(&mut self, hint: u32, position: Vec2, height: Option<Fixed>) -> u32 {
        // The polygon from the last step is nearly always still right; but
        // after a rebuild the same id can name a polygon on another floor,
        // so it must also be at the agent's height.
        if self.mesh.contains(hint, position)
            && height.is_none_or(|h| (self.mesh.height_in(hint, position) - h).abs() <= self.reach)
        {
            return hint;
        }
        let limit = Some(self.snap);
        let found = match height {
            Some(height) => self
                .mesh
                .floor_under(position, Some((height, self.reach)))
                .or_else(|| {
                    self.mesh
                        .nearest(from_plane(position, height), limit, false)
                        .map(|(poly, _)| poly)
                })
                .or_else(|| self.mesh.floor_under(position, Some((height, Fixed::MAX)))),
            None => self.mesh.floor_under(position, None).or_else(|| {
                self.mesh
                    .nearest(from_plane(position, Fixed::ZERO), limit, true)
                    .map(|(poly, _)| poly)
            }),
        };
        found.unwrap_or(NONE)
    }

    fn height(&mut self, hint: u32, position: Vec2) -> Fixed {
        self.mesh.height_in(hint, position)
    }

    fn move_along(&mut self, hint: u32, from: Vec2, to: Vec2) -> (Vec2, u32) {
        if !self.valid(hint) {
            return (from, hint);
        }
        self.mesh.slide(hint, from, to, &self.filter)
    }

    fn can_skip(&mut self, hint: u32, from: Vec2, via: Vec2, to: Vec2) -> bool {
        self.mesh.may_skip(hint, from, via, to, &self.filter)
    }

    fn start_path(&mut self, query: &PathQuery, scratch: &mut PathScratch) {
        scratch.plan = Plan::Idle;
        // The hint may come from before a rebuild: confirm it first.
        let hint = self.locate(query.hint, query.from, query.from_height);
        if !self.valid(hint) {
            return;
        }
        let start = self.lift(hint, query.from);
        // A target given with a height is found nearest that point; one
        // given in the plane is on the floor under it nearest the start's
        // own height.
        let end = match query.to_height {
            Some(height) => Target::Point(from_plane(query.to, height)),
            None => Target::Plane(from_plane(query.to, start.y)),
        };
        let shape = self.shape();
        if let Some(plan) = self.mesh.plan_begin(
            &mut scratch.search,
            &self.filter,
            (hint, start),
            end,
            self.snap,
        ) {
            scratch.plan = Plan::Mesh { plan, shape };
        }
    }

    fn advance_path(
        &mut self,
        query: &PathQuery,
        budget: u32,
        scratch: &mut PathScratch,
        out: &mut Vec<Corner>,
    ) -> PathStep {
        out.clear();
        if !matches!(scratch.plan, Plan::Mesh { shape, .. } if shape == self.shape()) {
            // Not begun here, or the mesh has changed under it since:
            // polygon ids may name other polygons now. Begin again.
            self.start_path(query, scratch);
        }
        let Plan::Mesh { plan, .. } = scratch.plan else {
            return PathStep {
                used: 1,
                outcome: Some(PathOutcome::NoPath),
            };
        };
        let (used, outcome) = self.mesh.plan_advance(
            &mut scratch.search,
            &self.filter,
            &plan,
            (budget, query.max_expansions),
            self.agent_radius,
            &mut scratch.points,
        );
        if outcome.is_some() {
            scratch.plan = Plan::Idle;
            out.extend(scratch.points.iter().map(|p| Corner {
                position: xz(p.position),
                hint: p.poly,
                link: matches!(p.kind, PathPointKind::LinkEnd(_)),
                tag: self.mesh.poly_area(p.poly),
            }));
        }
        PathStep { used, outcome }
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
    use renew_rng::{Seed, StreamId};

    fn quad(x0: i32, z0: i32, x1: i32, z1: i32) -> [Vec3; 4] {
        [
            Vec3::from_ints(x0, 0, z0),
            Vec3::from_ints(x1, 0, z0),
            Vec3::from_ints(x1, 0, z1),
            Vec3::from_ints(x0, 0, z1),
        ]
    }

    /// An L-shaped floor: a hall along x, a corner piece, and a hall along z.
    /// The inside corner of the L is at (4, 2).
    fn ell(config: &NavMeshConfig) -> NavMesh {
        let (a, b, c) = (quad(0, 0, 4, 2), quad(4, 0, 6, 2), quad(4, 2, 6, 8));
        let input = |vertices, region| PolygonInput {
            vertices,
            area: 0,
            region,
        };
        NavMesh::from_polygons(
            &[input(&a[..], 0), input(&b[..], 0), input(&c[..], 1)],
            config,
        )
        .unwrap()
    }

    fn at(x: i32, z: i32) -> Vec3 {
        Vec3::from_ints(x, 0, z)
    }

    #[test]
    fn funnel_turns_at_the_inside_corner() {
        let unmerged = NavMeshConfig {
            merge_convex: false,
            ..NavMeshConfig::default()
        };
        for config in [unmerged, NavMeshConfig::default()] {
            let mesh = ell(&config);
            assert_eq!(mesh.poly_count(), if config.merge_convex { 2 } else { 3 });
            let mut search = Search::new();
            let mut path = Vec::new();
            let filter = AreaFilter::new();
            assert!(mesh.find_path(
                &mut search,
                &filter,
                at(1, 1),
                at(5, 7),
                Fixed::ZERO,
                &mut path
            ));
            let points: Vec<(Vec3, PathPointKind)> =
                path.iter().map(|p| (p.position, p.kind)).collect();
            assert_eq!(
                points,
                [
                    (at(4, 2), PathPointKind::Corner),
                    (at(5, 7), PathPointKind::End)
                ]
            );
            // A straight shot needs no corner at all.
            assert!(mesh.find_path(
                &mut search,
                &filter,
                at(1, 1),
                at(5, 1),
                Fixed::ZERO,
                &mut path
            ));
            assert_eq!(path.len(), 1);
            // With a radius the corner moves off the wall, along the doorway.
            let half = Fixed::from_ratio(1, 2);
            assert!(mesh.find_path(&mut search, &filter, at(1, 1), at(5, 7), half, &mut path));
            let moved = Vec3::new(Fixed::from_ratio(9, 2), Fixed::ZERO, Fixed::from_int(2));
            assert!(path.iter().any(|p| p.position == moved));
            assert!(path.iter().all(|p| p.position != at(4, 2)));
        }
    }

    #[test]
    fn lines_stop_at_walls_and_moves_slide_along_them() {
        let mesh = ell(&NavMeshConfig::default());
        let filter = AreaFilter::new();
        let start = mesh.locate(at(1, 1)).unwrap();
        let clear = mesh.raycast(start, at(1, 1), at(5, 1), &filter);
        assert!(!clear.hit);
        let blocked = mesh.raycast(start, at(1, 1), at(5, 7), &filter);
        assert!(blocked.hit);
        assert!((blocked.point.z - Fixed::from_int(2)).abs() < Fixed::from_ratio(1, 1000));
        assert!((blocked.t - Fixed::from_ratio(1, 6)).abs() < Fixed::from_ratio(1, 1000));

        let (reached, poly) = mesh.move_along(start, at(1, 1), at(3, 5), &filter);
        assert_eq!(poly, start);
        assert!((reached.x - Fixed::from_int(3)).abs() < Fixed::from_ratio(1, 100));
        assert!(reached.z < Fixed::from_int(2) && reached.z > Fixed::from_ratio(19, 10));
        assert_eq!(mesh.locate(at(1, 5)), None);
        let (_, near) = mesh.nearest_point(at(1, 3), Fixed::from_int(2)).unwrap();
        assert_eq!(near, at(1, 2));
    }

    /// A mesh is its polygons and links: rebuilt from them it is the same
    /// mesh, id for id.
    fn rebuilt(mesh: &NavMesh) -> NavMesh {
        let mut outlines = Vec::new();
        for poly in 0..mesh.poly_count() as u32 {
            let mut outline = Vec::new();
            mesh.poly_vertices(poly, &mut outline);
            outlines.push((outline, mesh.poly_area(poly), mesh.poly_region(poly)));
        }
        let inputs: Vec<PolygonInput<'_>> = outlines
            .iter()
            .map(|(vertices, area, region)| PolygonInput {
                vertices,
                area: *area,
                region: *region,
            })
            .collect();
        let unmerged = NavMeshConfig {
            merge_convex: false,
            ..NavMeshConfig::default()
        };
        let mut copy = NavMesh::from_polygons(&inputs, &unmerged).unwrap();
        for id in 0..mesh.link_count() as u32 {
            let info = mesh.link(id).unwrap();
            let added = copy.add_link(
                info.from,
                info.to,
                info.bidirectional,
                info.area,
                Some(info.cost),
            );
            assert_eq!(added, Some(id));
            copy.set_link_enabled(id, info.enabled);
        }
        copy
    }

    #[test]
    fn links_areas_and_regions() {
        let mut mesh = ell(&NavMeshConfig::default());
        let island = quad(10, 0, 12, 2);
        let mut both = vec![PolygonInput {
            vertices: &island[..],
            area: 2,
            region: 7,
        }];
        mesh.replace_region(7, &both, &NavMeshConfig::default())
            .unwrap();
        let mut search = Search::new();
        let mut path = Vec::new();
        let mut filter = AreaFilter::new();
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));

        let link = mesh.add_link(at(5, 1), at(10, 1), true, 0, None).unwrap();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
        let kinds: Vec<PathPointKind> = path.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                PathPointKind::LinkStart(link),
                PathPointKind::LinkEnd(link),
                PathPointKind::End
            ]
        );
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(11, 1),
            at(1, 1),
            Fixed::ZERO,
            &mut path
        ));

        mesh.set_link_enabled(link, false);
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
        // Out of reach: the nearest-path form walks to the nearest point of
        // the part that can be reached.
        let outcome = mesh.find_nearest_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path,
        );
        assert_eq!(outcome, PathOutcome::Partial);
        assert_eq!(path.last().map(|p| p.position), Some(at(6, 1)));
        mesh.set_link_enabled(link, true);
        filter.set_walkable(2, false);
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));

        assert_eq!(rebuilt(&mesh).digest(), mesh.digest());

        // Take the far hall away and put it back: the link survives.
        let before = mesh.poly_count();
        mesh.remove_region(1);
        assert_eq!(mesh.poly_count(), before - 1);
        assert_eq!(mesh.locate(at(5, 7)), None);
        let hall = quad(4, 2, 6, 8);
        both[0] = PolygonInput {
            vertices: &hall[..],
            area: 0,
            region: 1,
        };
        mesh.replace_region(1, &both, &NavMeshConfig::default())
            .unwrap();
        assert_eq!(mesh.poly_count(), before);
        let filter = AreaFilter::new();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(5, 7),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
    }

    #[test]
    fn triangle_soup_keeps_gentle_upward_faces() {
        let vertices = [
            at(0, 0),
            at(2, 0),
            at(2, 2),
            at(0, 2),
            Vec3::from_ints(0, 9, 2),
        ];
        // Two floor triangles (counter-clockwise from above), a wall and a
        // downward-facing copy of the floor.
        let indices = [0, 2, 1, 0, 3, 2, 0, 3, 4, 0, 1, 2];
        let mesh =
            NavMesh::from_triangles(&vertices, &indices, 0, 0, &NavMeshConfig::default()).unwrap();
        assert_eq!(mesh.poly_count(), 1);
        let mut outline = Vec::new();
        mesh.poly_vertices(0, &mut outline);
        assert_eq!(outline.len(), 4);
        let mut walls = Vec::new();
        mesh.boundary_segments(&mut walls);
        assert_eq!(walls.len(), 4);
    }

    fn unmerged() -> NavMeshConfig {
        NavMeshConfig {
            merge_convex: false,
            ..NavMeshConfig::default()
        }
    }

    fn input(vertices: &[Vec3]) -> PolygonInput<'_> {
        PolygonInput {
            vertices,
            area: 0,
            region: 0,
        }
    }

    #[test]
    fn a_polygon_much_larger_than_the_rest_is_still_found_by_every_query() {
        // Four hundred unit squares, and one long strip beside them that
        // covers far more of the lookup grid than a small polygon does.
        let squares: Vec<[Vec3; 4]> = (0..400)
            .map(|i| quad(i % 20, i / 20, i % 20 + 1, i / 20 + 1))
            .collect();
        let strip = quad(20, 0, 40, 4);
        let mut polygons: Vec<PolygonInput<'_>> = squares.iter().map(|q| input(&q[..])).collect();
        polygons.push(input(&strip[..]));
        let mesh = NavMesh::from_polygons(&polygons, &unmerged()).unwrap();
        assert_eq!(mesh.poly_count(), 401);
        assert_eq!(mesh.locate(at(30, 2)), Some(400));
        assert_eq!(
            mesh.locate(Vec3::new(
                Fixed::from_ratio(7, 2),
                Fixed::ZERO,
                Fixed::from_ratio(5, 2)
            )),
            Some(2 * 20 + 3)
        );
        assert_eq!(mesh.locate(at(30, 9)), None);
        // Off the mesh to the right: the strip is nearest.
        let (poly, point) = mesh.nearest_point(at(60, 2), Fixed::from_int(100)).unwrap();
        assert_eq!((poly, point), (400, at(40, 2)));
        // A reach that spans the whole lookup grid gives the same answer as
        // looking at every polygon.
        let (poly, point) = mesh
            .nearest_point(at(-30, -30), Fixed::from_int(1000))
            .unwrap();
        assert_eq!((poly, point), (0, at(0, 0)));
        assert_eq!(mesh.nearest_point(at(-30, -30), Fixed::from_int(10)), None);
    }

    #[test]
    fn an_outline_that_repeats_its_first_corner_is_the_same_polygon() {
        let open = quad(0, 0, 4, 4);
        let mut closed = open.to_vec();
        closed.push(open[0]);
        let mesh = NavMesh::from_polygons(&[input(&closed)], &unmerged()).unwrap();
        let mut outline = Vec::new();
        mesh.poly_vertices(0, &mut outline);
        assert_eq!(outline.len(), 4);
        assert_eq!(
            mesh.digest(),
            NavMesh::from_polygons(&[input(&open[..])], &unmerged())
                .unwrap()
                .digest()
        );
    }

    #[test]
    fn a_triangle_soup_skips_triangles_without_area_and_rejects_bad_indices() {
        let vertices = [at(0, 0), at(2, 0), at(4, 0), at(0, 2)];
        // The first triangle is a straight line; the second is a floor.
        let mesh = NavMesh::from_triangles(
            &vertices,
            &[0, 1, 2, 0, 3, 1],
            0,
            0,
            &NavMeshConfig::default(),
        )
        .unwrap();
        assert_eq!(mesh.poly_count(), 1);
        assert_eq!(
            NavMesh::from_triangles(&vertices, &[0, 1, 9], 0, 0, &NavMeshConfig::default()).err(),
            Some(NavError::IndexOutOfRange)
        );
        assert_eq!(
            NavMesh::from_triangles(&vertices, &[0, 1], 0, 0, &NavMeshConfig::default()).err(),
            Some(NavError::IndexOutOfRange)
        );
        assert_eq!(
            NavMesh::from_triangles(&vertices, &[0, 1, 2], 0, 0, &NavMeshConfig::default()).err(),
            Some(NavError::EmptyInput)
        );
    }

    #[test]
    fn polygon_areas_neighbours_and_versions_can_be_read_and_changed() {
        let mut mesh = ell(&unmerged());
        let version = mesh.version();
        mesh.set_poly_area(0, 32 + 3);
        assert_eq!(mesh.poly_area(0), 3);
        assert_eq!(mesh.version(), version + 1);
        mesh.set_poly_area(99, 1);
        assert_eq!(mesh.version(), version + 1);

        let neighbours: Vec<u32> = (0..4).filter_map(|e| mesh.poly_neighbour(0, e)).collect();
        assert_eq!(neighbours, [1]);
        assert_eq!(mesh.poly_neighbour(0, 4), None);
        assert_eq!(mesh.poly_neighbour(99, 0), None);
        assert_eq!(AreaFilter::default().cost(5), Fixed::ONE);
        assert!(AreaFilter::default().passes(5));
    }

    #[test]
    fn height_follows_the_plane_of_a_sloped_polygon_even_beyond_its_edge() {
        // A ramp rising one unit over four, with an extra vertex along its
        // first edge, so the first corner of its fan is collinear.
        let ramp = [
            Vec3::from_ints(0, 0, 0),
            Vec3::from_ints(2, 0, 0),
            Vec3::from_ints(4, 1, 0),
            Vec3::from_ints(4, 1, 4),
            Vec3::from_ints(0, 0, 4),
        ];
        // The two halves of the ramp's top edge are not collinear in height,
        // so this outline bends; use the plain ramp for the slope itself.
        let plain = [
            Vec3::from_ints(0, 0, 0),
            Vec3::from_ints(4, 1, 0),
            Vec3::from_ints(4, 1, 4),
            Vec3::from_ints(0, 0, 4),
        ];
        let mesh = NavMesh::from_polygons(&[input(&plain)], &unmerged()).unwrap();
        let near = |a: Fixed, b: Fixed| (a - b).abs() < Fixed::from_ratio(1, 100);
        assert!(near(mesh.height_at(0, at(2, 2)), Fixed::from_ratio(1, 2)));
        // The plane carries on past the edge.
        assert!(near(mesh.height_at(0, at(8, 2)), Fixed::from_int(2)));
        assert!(near(mesh.height_at(0, at(-4, 2)), Fixed::from_int(-1)));
        // A vertex on the edge between two corners adds a flat fan triangle,
        // which has no plane of its own and is passed over.
        let bent = NavMesh::from_polygons(&[input(&ramp)], &unmerged()).unwrap();
        assert!(near(bent.height_at(0, at(3, 3)), Fixed::from_ratio(3, 4)));
    }

    /// The L, with an island of area 2 and region 7 far to its right, joined
    /// by a link of area 1 from the corner piece (polygon 1) to the island
    /// (polygon 3).
    fn linked(bidirectional: bool, cost: Option<Fixed>) -> (NavMesh, u32) {
        let mut mesh = ell(&unmerged());
        let island = quad(10, 0, 12, 2);
        mesh.replace_region(
            7,
            &[PolygonInput {
                vertices: &island[..],
                area: 2,
                region: 7,
            }],
            &unmerged(),
        )
        .unwrap();
        let link = mesh
            .add_link(at(5, 1), at(10, 1), bidirectional, 1, cost)
            .unwrap();
        (mesh, link)
    }

    #[test]
    fn the_polygon_graph_crosses_links_and_obeys_the_filter() {
        let (mut mesh, link) = linked(true, None);
        let mut filter = AreaFilter::new();
        let mut search = Search::new();
        let (mut forward, mut both, mut back) = (Vec::new(), Vec::new(), Vec::new());
        let graph = mesh.graph(&filter);
        let cost = search.find_path(&graph, 0, 3, &mut forward);
        assert_eq!(forward, [0, 1, 3]);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 3, &mut both),
            cost
        );
        assert_eq!(both, forward);
        assert!(
            search
                .find_path_bidirectional(&graph, 3, 0, &mut back)
                .is_some()
        );
        assert_eq!(back, [3, 1, 0]);
        assert!(graph.heuristic(0, 3) > Fixed::ZERO);
        assert_eq!(graph.heuristic(0, 99), Fixed::ZERO);

        // A closed link, a forbidden link area and a forbidden island each
        // cut the way.
        mesh.set_link_enabled(link, false);
        let graph = mesh.graph(&filter);
        assert_eq!(search.find_path(&graph, 0, 3, &mut forward), None);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 3, &mut both),
            None
        );
        mesh.set_link_enabled(link, true);
        filter.set_walkable(1, false);
        let graph = mesh.graph(&filter);
        assert_eq!(search.find_path(&graph, 0, 3, &mut forward), None);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 3, &mut both),
            None
        );
        filter.set_walkable(1, true);
        filter.set_walkable(2, false);
        let graph = mesh.graph(&filter);
        assert_eq!(search.find_path(&graph, 0, 3, &mut forward), None);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 3, &mut both),
            None
        );

        // A node that is not there has no neighbours, either way.
        let mut seen = 0;
        graph.neighbours(99, &mut |_, _| seen += 1);
        graph.predecessors(99, &mut |_, _| seen += 1);
        assert_eq!(seen, 0);
    }

    #[test]
    fn a_free_area_or_a_cheap_link_turns_the_polygon_heuristic_off() {
        let (mesh, _) = linked(true, None);
        let mut filter = AreaFilter::new();
        filter.set_cost(0, Fixed::ZERO);
        assert_eq!(mesh.graph(&filter).heuristic(0, 3), Fixed::ZERO);
        // A link cheaper than the walk between its ends breaks the bound.
        let (cheap, _) = linked(true, Some(Fixed::ONE));
        assert_eq!(cheap.graph(&AreaFilter::new()).heuristic(0, 3), Fixed::ZERO);
    }

    #[test]
    fn a_one_way_link_is_walked_in_one_direction_only() {
        let (mesh, _) = linked(false, None);
        let filter = AreaFilter::new();
        let mut search = Search::new();
        let mut path = Vec::new();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(11, 1),
            at(1, 1),
            Fixed::ZERO,
            &mut path
        ));
        let graph = mesh.graph(&filter);
        assert_eq!(search.find_path(&graph, 3, 0, &mut Vec::new()), None);
        assert_eq!(
            search.find_path_bidirectional(&graph, 3, 0, &mut Vec::new()),
            None
        );
    }

    #[test]
    fn a_link_whose_landing_is_removed_goes_quiet_and_comes_back_with_the_region() {
        let (mut mesh, link) = linked(true, None);
        let filter = AreaFilter::new();
        let mut search = Search::new();
        let mut path = Vec::new();
        mesh.remove_region(7);
        assert_eq!(mesh.link_count(), 1);
        assert!(mesh.link(link).is_some());
        assert!(!mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
        let island = quad(10, 0, 12, 2);
        mesh.replace_region(
            7,
            &[PolygonInput {
                vertices: &island[..],
                area: 2,
                region: 7,
            }],
            &unmerged(),
        )
        .unwrap();
        assert!(mesh.find_path(
            &mut search,
            &filter,
            at(1, 1),
            at(11, 1),
            Fixed::ZERO,
            &mut path
        ));
    }

    #[test]
    fn a_link_beside_an_edge_is_taken_only_when_it_is_cheaper() {
        let mut mesh = ell(&unmerged());
        let filter = AreaFilter::new();
        // The shared edge between polygons 0 and 1 costs about three.
        mesh.add_link(at(3, 1), at(5, 1), false, 0, Some(Fixed::from_int(50)))
            .unwrap();
        assert!(matches!(
            mesh.step_between(&filter, 0, 1),
            Some(Step::Edge { .. })
        ));
        mesh.add_link(at(3, 1), at(5, 1), false, 0, Some(Fixed::ZERO))
            .unwrap();
        assert!(matches!(
            mesh.step_between(&filter, 0, 1),
            Some(Step::Link(_))
        ));
        assert!(mesh.step_between(&filter, 99, 1).is_none());
    }

    #[test]
    fn points_are_drawn_only_from_the_areas_the_filter_allows() {
        let (a, b, c) = (quad(0, 0, 2, 2), quad(2, 0, 3, 2), quad(3, 0, 7, 2));
        let mesh = NavMesh::from_polygons(
            &[
                PolygonInput {
                    vertices: &a[..],
                    area: 0,
                    region: 0,
                },
                PolygonInput {
                    vertices: &b[..],
                    area: 1,
                    region: 0,
                },
                PolygonInput {
                    vertices: &c[..],
                    area: 2,
                    region: 0,
                },
            ],
            &unmerged(),
        )
        .unwrap();
        let mut rng = Rng::new(Seed::from_u64(11), StreamId::from_name("points"));
        let mut filter = AreaFilter::new();
        filter.set_walkable(1, false);
        let mut seen = [0u32; 3];
        for _ in 0..600 {
            let (poly, point) = mesh.random_point(&mut rng, &filter).unwrap();
            assert_ne!(poly, 1);
            assert_eq!(mesh.locate(point), Some(poly));
            seen[poly as usize] += 1;
        }
        // The larger polygon gets more than half again as many points.
        assert!(seen[0] > 100 && seen[2] > seen[0] * 3 / 2, "{seen:?}");
        assert_eq!(seen[1], 0);
        // Nothing allowed, nothing to draw.
        for area in 0..3 {
            filter.set_walkable(area, false);
        }
        assert_eq!(mesh.random_point(&mut rng, &filter), None);
    }

    #[test]
    fn walls_that_meet_at_one_vertex_are_all_reported() {
        // Two rooms touching at a corner where one's bottom wall carries on
        // straight into the other's.
        let (left, right) = (quad(0, 0, 4, 2), quad(4, 0, 8, 4));
        let mesh =
            NavMesh::from_polygons(&[input(&left[..]), input(&right[..])], &unmerged()).unwrap();
        let mut walls = Vec::new();
        mesh.boundary_segments(&mut walls);
        let flat = |x, z| Vec2::from_ints(x, z);
        assert_eq!(walls.len(), 8);
        assert!(walls.contains(&(flat(4, 0), flat(8, 0))));
        assert!(walls.contains(&(flat(0, 0), flat(4, 0))));
    }

    #[test]
    fn a_funnel_without_portals_adds_nothing_and_a_repeated_point_is_not_added_twice() {
        let mut out = Vec::new();
        funnel(&[], &mut out);
        assert_eq!(out, []);
        push_point(&mut out, at(1, 1), PathPointKind::Corner, 0, false);
        push_point(
            &mut out,
            Vec3::from_ints(1, 5, 1),
            PathPointKind::Corner,
            0,
            false,
        );
        assert_eq!(out.len(), 1);
        push_point(&mut out, at(1, 1), PathPointKind::End, 0, true);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn polygons_merge_only_when_the_result_is_convex_flat_and_small_enough() {
        let a = quad(0, 0, 4, 2);
        // A triangle on a's top edge whose far corner juts out past the end
        // of the edge: joined to a it would have a reflex corner.
        let jutting = [
            Vec3::from_ints(0, 0, 2),
            Vec3::from_ints(4, 0, 2),
            Vec3::from_ints(6, 0, 6),
        ];
        let pair = || [input(&a[..]), input(&jutting)];
        // Two squares side by side make one rectangle; two that would make an
        // L stay apart.
        let side = quad(4, 0, 8, 2);
        let rect = NavMesh::from_polygons(
            &[input(&a[..]), input(&side[..])],
            &NavMeshConfig::default(),
        )
        .unwrap();
        assert_eq!(rect.poly_count(), 1);
        let ell_shape = NavMesh::from_polygons(&pair(), &NavMeshConfig::default()).unwrap();
        assert_eq!(ell_shape.poly_count(), 2);
        // A limit of three corners forbids every merge.
        let tight = NavMeshConfig {
            max_poly_verts: 3,
            ..NavMeshConfig::default()
        };
        assert_eq!(
            NavMesh::from_polygons(&[input(&a[..]), input(&side[..])], &tight)
                .unwrap()
                .poly_count(),
            2
        );
        // A tilted neighbour is not in the plane of a flat one.
        let tilted = [
            Vec3::from_ints(4, 0, 0),
            Vec3::from_ints(8, 3, 0),
            Vec3::from_ints(8, 3, 2),
            Vec3::from_ints(4, 0, 2),
        ];
        let kinked =
            NavMesh::from_polygons(&[input(&a[..]), input(&tilted)], &NavMeshConfig::default())
                .unwrap();
        assert_eq!(kinked.poly_count(), 2);
        // An outline that starts with three collinear corners still gives a
        // plane to test against, from its next fan triangle.
        let long = [
            Vec3::from_ints(0, 0, 0),
            Vec3::from_ints(2, 0, 0),
            Vec3::from_ints(4, 0, 0),
            Vec3::from_ints(4, 0, 2),
            Vec3::from_ints(0, 0, 2),
        ];
        let roomy = NavMeshConfig {
            max_poly_verts: 8,
            ..NavMeshConfig::default()
        };
        let joined =
            NavMesh::from_polygons(&[input(&long), input(&quad(4, 0, 8, 2))], &roomy).unwrap();
        assert_eq!(joined.poly_count(), 1);
    }

    #[test]
    fn an_outline_on_one_line_has_no_plane() {
        let verts = [at(0, 0), at(1, 0), at(2, 0), at(0, 1)];
        // The first three corners are collinear and so are all the fans of
        // a ring made of them alone.
        assert!(!coplanar(&verts, &[0, 1, 2], &[0, 1, 3], Fixed::ONE));
        assert!(coplanar(&verts, &[0, 2, 3], &[0, 1, 3], Fixed::ONE));
    }

    #[test]
    fn searches_from_places_off_the_mesh_end_where_they_began() {
        let mesh = ell(&unmerged());
        let filter = AreaFilter::new();
        let mut search = Search::new();
        let mut path = Vec::new();
        assert_eq!(
            mesh.find_nearest_path(
                &mut search,
                &filter,
                at(50, 50),
                at(1, 1),
                Fixed::ZERO,
                &mut path
            ),
            PathOutcome::NoPath
        );
        assert_eq!(path, []);
        assert!(
            mesh.plan_begin(
                &mut search,
                &filter,
                (99, at(1, 1)),
                Target::Point(at(2, 1)),
                SNAP
            )
            .is_none()
        );
        assert!(!mesh.may_skip(99, Vec2::ZERO, Vec2::ONE, Vec2::from_ints(2, 2), &filter));
    }

    #[test]
    fn the_entry_view_of_the_graph_ignores_polygons_nobody_has_reached() {
        let mesh = ell(&unmerged());
        let filter = AreaFilter::new();
        let mut table = EntryTable::default();
        table.reset(3);
        let view = EntryGraph::new(&mesh, &filter, (2, at(5, 5)), &mut table);
        let mut seen = 0;
        view.neighbours(99, &mut |_, _| seen += 1);
        view.neighbours(1, &mut |_, _| seen += 1);
        assert_eq!(seen, 0);
    }

    #[test]
    fn polygons_given_twice_still_have_only_mutual_neighbours() {
        let (a, b) = (quad(0, 0, 2, 2), quad(2, 0, 4, 2));
        for (config, count) in [(unmerged(), 3), (NavMeshConfig::default(), 2)] {
            let mesh =
                NavMesh::from_polygons(&[input(&a[..]), input(&a[..]), input(&b[..])], &config)
                    .unwrap();
            assert_eq!(mesh.poly_count(), count);
            for poly in 0..count as u32 {
                for edge in 0..8 {
                    if let Some(other) = mesh.poly_neighbour(poly, edge) {
                        assert_ne!(other, poly);
                        assert!((0..8).any(|e| mesh.poly_neighbour(other, e) == Some(poly)));
                    }
                }
            }
        }
    }

    #[test]
    fn a_dearer_area_makes_a_shortcut_across_it_depend_on_the_way_round() {
        let mesh = ell(&unmerged());
        let mut filter = AreaFilter::new();
        filter.set_cost(0, Fixed::from_int(2));
        filter.set_cost(1, Fixed::ONE);
        assert!(!filter.is_uniform());
        let flat = |x, z| Vec2::from_ints(x, z);
        // A via point off the mesh cannot be walked to, so the walk through
        // it is not what a shortcut would replace.
        assert!(!mesh.may_skip(0, flat(1, 1), flat(1, 5), flat(3, 1), &filter));
        // Within the one polygon the straight walk is as cheap as any.
        assert!(mesh.may_skip(0, flat(1, 1), flat(2, 1), flat(3, 1), &filter));
    }

    #[test]
    fn a_point_far_outside_a_polygon_is_settled_onto_its_edge() {
        let mesh = ell(&unmerged());
        let settled = mesh.settle(0, Vec2::from_ints(40, 40));
        assert!(mesh.contains(0, settled));
        assert_eq!(settled, Vec2::from_ints(4, 2));
        // A point inside stays where it is.
        assert_eq!(mesh.settle(0, Vec2::from_ints(1, 1)), Vec2::from_ints(1, 1));
    }
}
