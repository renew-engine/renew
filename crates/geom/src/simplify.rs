//! Mesh simplification by quadric error metrics, for level-of-detail
//! chains.
//!
//! Edges are collapsed cheapest first, where the cost of moving a vertex
//! is the sum of its squared distances to the planes of the triangles it
//! has absorbed so far. A collapse always moves one end of the edge onto
//! the other, so every surviving vertex is an original one and keeps its
//! normal, texture coordinates, colour and skin weights untouched.
//!
//! Connectivity is taken by position: vertices doubled for texture seams
//! and hard edges move together, so simplifying never opens a crack.
//! Collapses that would flip a triangle, turn one more than sixty
//! degrees from the way it first faced, fold a solid flat onto itself,
//! pinch the surface into a non-manifold shape, pull an open boundary
//! inward, or drag a seam off its line are refused. A closed mesh
//! therefore never goes below four triangles.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use renew_mesh::{MeshData, Submesh};

use crate::ops::{indices_valid, position_ids, rebuilt};

/// Limits on [`simplify`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimplifyOptions {
    /// Stop collapsing once the cheapest remaining collapse would move
    /// the surface by more than this fraction of the bounds' diagonal
    /// (root-mean-square distance to the absorbed planes). Infinite by
    /// default: only the triangle target stops the work.
    pub max_error: f32,
    /// Keep the edges of an open surface exactly as they are. Off by
    /// default, which lets boundary vertices slide along the boundary.
    pub lock_boundary: bool,
}

impl Default for SimplifyOptions {
    fn default() -> Self {
        Self {
            max_error: f32::INFINITY,
            lock_boundary: false,
        }
    }
}

/// A symmetric 4×4 quadric (ten distinct terms) and the weight it sums.
#[derive(Clone, Copy, Default)]
struct Quadric {
    m: [f64; 10],
    weight: f64,
}

impl Quadric {
    /// The squared distance to the plane `n · p + d = 0`, times `weight`.
    fn plane(n: [f64; 3], d: f64, weight: f64) -> Self {
        let [a, b, c] = n;
        Self {
            m: [
                a * a * weight,
                a * b * weight,
                a * c * weight,
                a * d * weight,
                b * b * weight,
                b * c * weight,
                b * d * weight,
                c * c * weight,
                c * d * weight,
                d * d * weight,
            ],
            weight,
        }
    }

    fn add(&mut self, other: &Self) {
        for (x, y) in self.m.iter_mut().zip(&other.m) {
            *x += y;
        }
        self.weight += other.weight;
    }

    fn sum(a: &Self, b: &Self) -> Self {
        let mut q = *a;
        q.add(b);
        q
    }

    fn eval(&self, p: [f64; 3]) -> f64 {
        let [x, y, z] = p;
        let m = &self.m;
        let value = m[0] * x * x
            + 2.0 * m[1] * x * y
            + 2.0 * m[2] * x * z
            + 2.0 * m[3] * x
            + m[4] * y * y
            + 2.0 * m[5] * y * z
            + 2.0 * m[6] * y
            + m[7] * z * z
            + 2.0 * m[8] * z
            + m[9];
        value.max(0.0)
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// A directed collapse waiting in the queue: move `from` onto `to`.
#[derive(Clone, Copy)]
struct Candidate {
    cost: f64,
    from: u32,
    to: u32,
    stamp_from: u32,
    stamp_to: u32,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    /// Cheapest first out of a max-heap; ties broken by vertex numbers so
    /// the order never depends on insertion history.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.from.cmp(&self.from))
            .then_with(|| other.to.cmp(&self.to))
    }
}

/// The working state of one simplification.
struct Simplifier {
    /// Position of each distinct point.
    pos: Vec<[f64; 3]>,
    /// The point each original vertex sits at.
    point_of: Vec<u32>,
    /// Triangles as original vertex numbers.
    tris: Vec<[u32; 3]>,
    /// Each triangle's unit normal as it was to begin with.
    facing: Vec<[f64; 3]>,
    alive: Vec<bool>,
    /// Triangles around each point (may list dead ones).
    around: Vec<Vec<u32>>,
    quadric: Vec<Quadric>,
    stamp: Vec<u32>,
    removed: Vec<bool>,
    live: usize,
    lock_boundary: bool,
    heap: BinaryHeap<Candidate>,
    /// Scratch: neighbouring points of the vertex being examined.
    near_from: Vec<(u32, u32)>,
    near_to: Vec<u32>,
}

impl Simplifier {
    fn points(&self, t: u32) -> [u32; 3] {
        let tri = self.tris[t as usize];
        [
            self.point_of[tri[0] as usize],
            self.point_of[tri[1] as usize],
            self.point_of[tri[2] as usize],
        ]
    }

    fn push(&mut self, a: u32, b: u32) {
        let q = Quadric::sum(&self.quadric[a as usize], &self.quadric[b as usize]);
        for (from, to) in [(a, b), (b, a)] {
            self.heap.push(Candidate {
                cost: q.eval(self.pos[to as usize]),
                from,
                to,
                stamp_from: self.stamp[from as usize],
                stamp_to: self.stamp[to as usize],
            });
        }
    }

    /// Checks every rule a collapse must respect and, when it passes,
    /// returns for each vertex at `from` the vertex at `to` it becomes.
    fn plan(&mut self, from: u32, to: u32) -> Option<Vec<(u32, u32)>> {
        // Neighbours of `from` with the number of triangles shared, the
        // distinct vertices sitting at `from`, and the shared triangles.
        self.near_from.clear();
        let mut wedges: Vec<u32> = Vec::with_capacity(4);
        let mut shared: Vec<u32> = Vec::with_capacity(2);
        for &t in &self.around[from as usize] {
            if !self.alive[t as usize] {
                continue;
            }
            let tri = self.tris[t as usize];
            let pts = self.points(t);
            for k in 0..3 {
                if pts[k] == from {
                    if !wedges.contains(&tri[k]) {
                        wedges.push(tri[k]);
                    }
                } else {
                    match self.near_from.iter_mut().find(|entry| entry.0 == pts[k]) {
                        Some(entry) => entry.1 += 1,
                        None => self.near_from.push((pts[k], 1)),
                    }
                }
            }
            if pts.contains(&to) {
                shared.push(t);
            }
        }
        if shared.is_empty() || shared.len() > 2 {
            return None;
        }
        // Boundaries: a vertex on an open edge may only slide along it.
        let on_boundary = self.near_from.iter().any(|entry| entry.1 == 1);
        if on_boundary && (self.lock_boundary || shared.len() != 1) {
            return None;
        }
        // Off the boundary every neighbour is met twice, `to` included, so
        // `shared` holds exactly the two triangles on the edge.
        debug_assert!(on_boundary || shared.len() == 2);
        // Link condition: the two ends may have no neighbours in common
        // beyond the corners of the triangles that disappear.
        self.near_to.clear();
        for &t in &self.around[to as usize] {
            if !self.alive[t as usize] {
                continue;
            }
            for p in self.points(t) {
                if p != to && !self.near_to.contains(&p) {
                    self.near_to.push(p);
                }
            }
        }
        let common = self
            .near_from
            .iter()
            .filter(|entry| entry.0 != to && self.near_to.contains(&entry.0))
            .count();
        if common != shared.len() {
            return None;
        }
        // Seams: each vertex at `from` needs a partner at `to` on its own
        // side, which only an edge running along the seam provides.
        let partner = |sim: &Self, wedge: u32| -> Option<u32> {
            shared.iter().find_map(|&t| {
                let tri = sim.tris[t as usize];
                if !tri.contains(&wedge) {
                    return None;
                }
                tri.iter()
                    .copied()
                    .find(|&w| sim.point_of[w as usize] == to)
            })
        };
        if wedges.len() > 2 {
            return None;
        }
        let mut map = Vec::with_capacity(wedges.len());
        for &wedge in &wedges {
            map.push((wedge, partner(self, wedge)?));
        }
        // No surviving triangle may flip or lose its area.
        let target = self.pos[to as usize];
        for &t in &self.around[from as usize] {
            if !self.alive[t as usize] || shared.contains(&t) {
                continue;
            }
            let pts = self.points(t);
            let p = [
                self.pos[pts[0] as usize],
                self.pos[pts[1] as usize],
                self.pos[pts[2] as usize],
            ];
            let mut q = p;
            for k in 0..3 {
                if pts[k] == from {
                    q[k] = target;
                }
            }
            let before = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            let after = cross(sub(q[1], q[0]), sub(q[2], q[0]));
            let scale = (dot(before, before) * dot(after, after)).sqrt();
            if !(scale > 0.0) || dot(before, after) < 0.2 * scale {
                return None;
            }
            // Nor may it lean more than sixty degrees from the way it
            // faced in the original mesh, however many small steps it
            // has taken to get there.
            if dot(after, self.facing[t as usize]) < 0.5 * dot(after, after).sqrt() {
                return None;
            }
            // Nor may it land on top of a triangle that is already
            // there: that is a solid collapsing into a sheet.
            let moved = pts.map(|point| if point == from { to } else { point });
            for &other in &self.around[to as usize] {
                if !self.alive[other as usize] || shared.contains(&other) {
                    continue;
                }
                let theirs = self.points(other);
                if moved.iter().all(|point| theirs.contains(point)) {
                    return None;
                }
            }
        }
        Some(map)
    }

    fn collapse(&mut self, from: u32, to: u32, map: &[(u32, u32)]) {
        let list = core::mem::take(&mut self.around[from as usize]);
        for &t in &list {
            if !self.alive[t as usize] {
                continue;
            }
            if self.points(t).contains(&to) {
                self.alive[t as usize] = false;
                self.live -= 1;
                continue;
            }
            for k in 0..3 {
                let wedge = self.tris[t as usize][k];
                if self.point_of[wedge as usize] == from {
                    let replacement = map
                        .iter()
                        .find(|pair| pair.0 == wedge)
                        .map_or(map[0].1, |pair| pair.1);
                    self.tris[t as usize][k] = replacement;
                }
            }
            self.around[to as usize].push(t);
        }
        let absorbed = self.quadric[from as usize];
        self.quadric[to as usize].add(&absorbed);
        self.removed[from as usize] = true;
        self.stamp[to as usize] += 1;
        let alive = &self.alive;
        self.around[to as usize].retain(|&t| alive[t as usize]);
        // Everything touching the survivor has a new cost.
        self.near_to.clear();
        for i in 0..self.around[to as usize].len() {
            let t = self.around[to as usize][i];
            for p in self.points(t) {
                if p != to && !self.near_to.contains(&p) {
                    self.near_to.push(p);
                }
            }
        }
        for i in 0..self.near_to.len() {
            let neighbour = self.near_to[i];
            self.push(to, neighbour);
        }
    }
}

/// A simplified mesh and how far it strays from the original.
#[derive(Clone, Debug, PartialEq)]
pub struct Simplified {
    /// The simplified mesh.
    pub mesh: MeshData,
    /// The largest error of any collapse made, in metres: the
    /// root-mean-square distance from where a vertex ended up to the
    /// planes of the original triangles it stands in for. A level of
    /// detail is safe to show once this, seen from the camera, is
    /// smaller than a pixel.
    pub error: f32,
}

/// Reduces a mesh to about `target_triangles` triangles by quadric error
/// metrics. Returns a new mesh whose vertices are a subset of the
/// original's, with every stream intact and material runs preserved.
///
/// The result can hold more triangles than asked when the remaining
/// collapses are all refused (they would flip a face, break the
/// surface's topology, move a locked boundary or exceed
/// [`SimplifyOptions::max_error`]).
#[must_use]
pub fn simplify(mesh: &MeshData, target_triangles: usize, options: &SimplifyOptions) -> MeshData {
    simplify_measured(mesh, target_triangles, options).mesh
}

/// [`simplify`], also reporting the error of the result — what a
/// level-of-detail system needs to choose its switching distances.
#[must_use]
pub fn simplify_measured(
    mesh: &MeshData,
    target_triangles: usize,
    options: &SimplifyOptions,
) -> Simplified {
    if !indices_valid(mesh) || mesh.indices.is_empty() {
        return Simplified {
            mesh: mesh.clone(),
            error: 0.0,
        };
    }
    let (point_of, point_count) = position_ids(&mesh.positions);
    let point_count = point_count as usize;
    // Work relative to the bounds' centre, in double precision.
    let (low, high) = mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let centre = [
        f64::from(low[0] + high[0]) * 0.5,
        f64::from(low[1] + high[1]) * 0.5,
        f64::from(low[2] + high[2]) * 0.5,
    ];
    let extent = sub(
        [f64::from(high[0]), f64::from(high[1]), f64::from(high[2])],
        [f64::from(low[0]), f64::from(low[1]), f64::from(low[2])],
    );
    let diagonal = dot(extent, extent).sqrt();
    let mut pos = vec![[0.0_f64; 3]; point_count];
    for (v, &id) in point_of.iter().enumerate() {
        let p = mesh.positions[v];
        pos[id as usize] = sub([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])], centre);
    }
    // Triangles, each remembering its material run.
    let runs = mesh.runs();
    let mut tris = Vec::with_capacity(mesh.indices.len() / 3);
    let mut run_of = Vec::with_capacity(mesh.indices.len() / 3);
    for (which, run) in runs.iter().enumerate() {
        let start = (run.first_index as usize).min(mesh.indices.len());
        let end = (start + run.index_count as usize).min(mesh.indices.len());
        for tri in mesh.indices[start..end].as_chunks::<3>().0 {
            tris.push([tri[0], tri[1], tri[2]]);
            run_of.push(which as u32);
        }
    }
    let mut sim = Simplifier {
        pos,
        point_of,
        facing: vec![[0.0; 3]; tris.len()],
        alive: vec![true; tris.len()],
        around: vec![Vec::new(); point_count],
        quadric: vec![Quadric::default(); point_count],
        stamp: vec![0; point_count],
        removed: vec![false; point_count],
        live: tris.len(),
        lock_boundary: options.lock_boundary,
        heap: BinaryHeap::with_capacity(tris.len() * 3),
        near_from: Vec::new(),
        near_to: Vec::new(),
        tris,
    };
    // Plane quadrics, weighted by area. Triangles without area are
    // dropped up front.
    for t in 0..sim.tris.len() {
        let pts = sim.points(t as u32);
        let p = [
            sim.pos[pts[0] as usize],
            sim.pos[pts[1] as usize],
            sim.pos[pts[2] as usize],
        ];
        let normal = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let length = dot(normal, normal).sqrt();
        if pts[0] == pts[1]
            || pts[1] == pts[2]
            || pts[0] == pts[2]
            || !(length > 0.0)
            || !length.is_finite()
        {
            sim.alive[t] = false;
            sim.live -= 1;
            continue;
        }
        let unit = [normal[0] / length, normal[1] / length, normal[2] / length];
        sim.facing[t] = unit;
        let q = Quadric::plane(unit, -dot(unit, p[0]), length * 0.5);
        for point in pts {
            sim.quadric[point as usize].add(&q);
            sim.around[point as usize].push(t as u32);
        }
    }
    // Open edges get a plane standing on the edge, perpendicular to the
    // triangle, so sliding a boundary vertex off its line is expensive.
    // Every edge is also queued here, once.
    for t in 0..sim.tris.len() {
        if !sim.alive[t] {
            continue;
        }
        let pts = sim.points(t as u32);
        for k in 0..3 {
            let (a, b, c) = (pts[k], pts[(k + 1) % 3], pts[(k + 2) % 3]);
            let uses = sim.around[a as usize]
                .iter()
                .filter(|&&other| sim.alive[other as usize] && sim.points(other).contains(&b))
                .count();
            if uses == 1 {
                let (pa, pb, pc) = (
                    sim.pos[a as usize],
                    sim.pos[b as usize],
                    sim.pos[c as usize],
                );
                let edge = sub(pb, pa);
                let face = cross(edge, sub(pc, pa));
                let wall = cross(edge, face);
                // Triangles without area were dropped above, so the wall
                // has a direction.
                let length = dot(wall, wall).sqrt().max(f64::MIN_POSITIVE);
                let unit = [wall[0] / length, wall[1] / length, wall[2] / length];
                let q = Quadric::plane(unit, -dot(unit, pa), dot(edge, edge) * 8.0);
                sim.quadric[a as usize].add(&q);
                sim.quadric[b as usize].add(&q);
            }
        }
    }
    for t in 0..sim.tris.len() {
        if !sim.alive[t] {
            continue;
        }
        let pts = sim.points(t as u32);
        for k in 0..3 {
            let (a, b) = (pts[k], pts[(k + 1) % 3]);
            // An interior edge is seen from both sides; queue it from the
            // side that runs low to high, and a boundary edge always.
            let twin = sim.around[b as usize].iter().any(|&other| {
                sim.alive[other as usize] && {
                    let o = sim.points(other);
                    (0..3).any(|j| o[j] == b && o[(j + 1) % 3] == a)
                }
            });
            if a < b || !twin {
                sim.push(a, b);
            }
        }
    }
    let limit = if options.max_error.is_finite() {
        f64::from(options.max_error.max(0.0)) * diagonal
    } else {
        f64::INFINITY
    };
    let mut worst = 0.0_f64;
    while sim.live > target_triangles {
        let Some(candidate) = sim.heap.pop() else {
            break;
        };
        let (from, to) = (candidate.from, candidate.to);
        if sim.removed[from as usize]
            || sim.removed[to as usize]
            || sim.stamp[from as usize] != candidate.stamp_from
            || sim.stamp[to as usize] != candidate.stamp_to
        {
            continue;
        }
        // Every point of a live triangle carries its area as weight.
        let weight = (sim.quadric[from as usize].weight + sim.quadric[to as usize].weight)
            .max(f64::MIN_POSITIVE);
        let error = (candidate.cost / weight).sqrt();
        if error > limit {
            break;
        }
        if let Some(map) = sim.plan(from, to) {
            sim.collapse(from, to, &map);
            worst = worst.max(error);
        }
    }
    // Gather the survivors, run by run, in their original order.
    let mut remap = vec![u32::MAX; mesh.positions.len()];
    let mut order: Vec<u32> = Vec::new();
    let mut indices = Vec::with_capacity(sim.live * 3);
    let mut submeshes = Vec::with_capacity(mesh.submeshes.len());
    let mut t = 0;
    for (which, run) in runs.iter().enumerate() {
        let start = indices.len();
        while t < sim.tris.len() && run_of[t] == which as u32 {
            if sim.alive[t] {
                for wedge in sim.tris[t] {
                    if remap[wedge as usize] == u32::MAX {
                        remap[wedge as usize] = order.len() as u32;
                        order.push(wedge);
                    }
                    indices.push(remap[wedge as usize]);
                }
            }
            t += 1;
        }
        if !mesh.submeshes.is_empty() {
            submeshes.push(Submesh {
                first_index: start as u32,
                index_count: (indices.len() - start) as u32,
                material: run.material,
            });
        }
    }
    Simplified {
        mesh: rebuilt(mesh, &order, indices, submeshes),
        error: worst as f32,
    }
}

/// Builds a level-of-detail chain: one simplified mesh per entry of
/// `ratios`, each holding about that fraction of the original's
/// triangles (`0.5` halves it). Every level is simplified from the
/// original, not from the level before.
#[must_use]
pub fn lod_chain(mesh: &MeshData, ratios: &[f32]) -> Vec<MeshData> {
    let triangles = mesh.triangle_count() as f32;
    ratios
        .iter()
        .map(|&ratio| {
            let target = (triangles * ratio.clamp(0.0, 1.0)).ceil() as usize;
            simplify(mesh, target, &SimplifyOptions::default())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn candidates_with_the_same_cost_and_ends_are_equal() {
        let a = Candidate {
            cost: 1.0,
            from: 1,
            to: 2,
            stamp_from: 0,
            stamp_to: 0,
        };
        let b = Candidate { stamp_to: 9, ..a };
        assert!(a == b);
        assert!(a != Candidate { to: 3, ..a });
        assert!(a > Candidate { cost: 2.0, ..a });
    }

    use super::*;
    use crate::ops::{is_watertight, signed_volume};
    use crate::primitives;
    use renew_math::{Vec2, Vec3};

    #[test]
    fn simplifying_a_sphere_keeps_it_closed_and_keeps_its_bounds() {
        let sphere = primitives::uv_sphere(2.0, 48, 24);
        let before = sphere.triangle_count();
        let lods = lod_chain(&sphere, &[0.5, 0.25, 0.1]);
        let mut previous = before;
        for (level, lod) in lods.iter().enumerate() {
            assert_eq!(lod.validate(), Ok(()));
            assert!(
                lod.triangle_count() < previous,
                "level {level} did not shrink"
            );
            previous = lod.triangle_count();
            assert!(is_watertight(lod), "level {level} tore");
            let (low, high) = lod.bounds().unwrap();
            for axis in 0..3 {
                assert!((low[axis] + 2.0).abs() < 0.12, "level {level} low {low:?}");
                assert!(
                    (high[axis] - 2.0).abs() < 0.12,
                    "level {level} high {high:?}"
                );
            }
            let exact = 4.0 / 3.0 * core::f32::consts::PI * 8.0;
            assert!(signed_volume(lod) > 0.85 * exact, "level {level} caved in");
        }
        assert!(lods[2].triangle_count() <= before / 8);
        // Coarser levels report larger errors, all small beside the radius.
        let fine = simplify_measured(&sphere, before / 2, &SimplifyOptions::default());
        let coarse = simplify_measured(&sphere, before / 10, &SimplifyOptions::default());
        assert!(
            fine.error > 0.0 && fine.error < coarse.error && coarse.error < 0.2,
            "{} {}",
            fine.error,
            coarse.error
        );
    }

    #[test]
    fn hard_edges_and_open_boundaries_survive() {
        // A finely divided box: only its eight corners and twelve edges
        // matter, and they must all still be there.
        let cube = primitives::cuboid_subdivided(Vec3::new(2.0, 2.0, 2.0), [6, 6, 6]);
        let low = simplify(&cube, 12, &SimplifyOptions::default());
        assert!(
            low.triangle_count() <= 60,
            "{} triangles",
            low.triangle_count()
        );
        assert!(is_watertight(&low));
        assert!((signed_volume(&low) - 8.0).abs() < 1e-3);

        // An error limit stops the work before a corner would be cut.
        let sheet = primitives::grid(Vec2::new(4.0, 2.0), 16, 8);
        let exact = SimplifyOptions {
            max_error: 1e-4,
            ..SimplifyOptions::default()
        };
        let low = simplify(&sheet, 2, &exact);
        assert!(
            low.triangle_count() <= 16,
            "{} triangles",
            low.triangle_count()
        );
        let (min, max) = low.bounds().unwrap();
        assert_eq!((min, max), ([-2.0, 0.0, -1.0], [2.0, 0.0, 1.0]));
        let locked = simplify(
            &sheet,
            2,
            &SimplifyOptions {
                lock_boundary: true,
                ..SimplifyOptions::default()
            },
        );
        // Every boundary vertex is still there: 2 * (16 + 8) of them.
        let on_edge = locked
            .positions
            .iter()
            .filter(|p| p[0].abs() == 2.0 || p[2].abs() == 1.0)
            .count();
        assert_eq!(on_edge, 48);
    }
}
