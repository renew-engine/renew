//! Polygon triangulation by ear clipping, with holes.
//!
//! Holes are joined to the outline by bridge edges (the mutually visible
//! vertex construction), after which the single resulting ring is clipped
//! ear by ear. Only the input points are used as triangle corners, so the
//! triangulation's boundary matches the polygon's edges exactly — walls
//! built along those edges meet it without cracks.
//!
//! All the geometry is done in double precision on coordinates measured
//! from the outline's first point, so a small polygon a long way from
//! the origin is handled as well as the same polygon at the origin.

use renew_math::Vec2;

use crate::util::{REACH, index};

/// The triangles of a polygon.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Triangulation {
    /// The outline's points followed by each hole's points, in input
    /// order (holes with fewer than three points are left out).
    pub points: Vec<Vec2>,
    /// Three indices into `points` per triangle, counter-clockwise in the
    /// plane the points are given in. A point that only repeats the one
    /// before it in its ring is never referenced.
    pub indices: Vec<u32>,
}

/// A point relative to the polygon's own origin.
type P = [f64; 2];

/// Twice the signed area of the triangle `a, b, c`: positive when the
/// three turn counter-clockwise.
fn cross(a: P, b: P, c: P) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn distance(a: P, b: P) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// Twice the signed area of a ring of point numbers.
fn doubled_area(points: &[P], ring: &[u32]) -> f64 {
    let mut sum = 0.0;
    for (k, &i) in ring.iter().enumerate() {
        let (a, b) = (
            points[i as usize],
            points[ring[(k + 1) % ring.len()] as usize],
        );
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum
}

/// The signed area of a ring: positive when counter-clockwise. Measured
/// from the ring's first point in double precision, so the answer does
/// not depend on where the ring is.
#[must_use]
pub fn signed_area(ring: &[Vec2]) -> f32 {
    let Some(&origin) = ring.first() else {
        return 0.0;
    };
    let local = |p: Vec2| {
        [
            f64::from(p.x) - f64::from(origin.x),
            f64::from(p.y) - f64::from(origin.y),
        ]
    };
    let mut sum = 0.0;
    for (i, &a) in ring.iter().enumerate() {
        let (a, b) = (local(a), local(ring[(i + 1) % ring.len()]));
        sum += a[0] * b[1] - b[0] * a[1];
    }
    (sum * 0.5) as f32
}

/// Whether `p` lies in or on the counter-clockwise triangle `a, b, c`.
fn in_triangle(p: P, a: P, b: P, c: P) -> bool {
    cross(a, b, p) >= 0.0 && cross(b, c, p) >= 0.0 && cross(c, a, p) >= 0.0
}

/// A ring of point numbers without the points that only repeat the one
/// before them (the last counting as before the first).
fn without_repeats(points: &[P], numbers: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut ring: Vec<u32> = Vec::new();
    for i in numbers {
        if ring
            .last()
            .is_none_or(|&last| points[last as usize] != points[i as usize])
        {
            ring.push(i);
        }
    }
    while ring.len() > 1 && points[ring[0] as usize] == points[ring[ring.len() - 1] as usize] {
        ring.pop();
    }
    ring
}

/// Triangulates a simple polygon with holes.
///
/// The outline and the holes may wind either way; holes must lie inside
/// the outline and must not touch it or each other. Points that repeat
/// the point before them are skipped. An outline with fewer than three
/// distinct points gives no triangles, and so does a polygon with a
/// coordinate that is NaN, infinite or beyond 1e15.
#[must_use]
pub fn triangulate(outline: &[Vec2], holes: &[Vec<Vec2>]) -> Triangulation {
    let mut points = outline.to_vec();
    let mut starts = vec![(0, index(outline.len()))];
    for hole in holes {
        if hole.len() >= 3 {
            starts.push((index(points.len()), index(hole.len())));
            points.extend_from_slice(hole);
        }
    }
    let none = |points: Vec<Vec2>| Triangulation {
        points,
        indices: Vec::new(),
    };
    let usable = points
        .iter()
        .all(|p| p.x.abs() <= REACH && p.y.abs() <= REACH);
    if outline.len() < 3 || !usable {
        return none(points);
    }
    // Coordinates from the first point, and how coarse the input is out
    // where it lies: points meant to be in line can each be off by half a
    // step of `f32` at that distance.
    let origin = [f64::from(points[0].x), f64::from(points[0].y)];
    let local: Vec<P> = points
        .iter()
        .map(|p| [f64::from(p.x) - origin[0], f64::from(p.y) - origin[1]])
        .collect();
    let reach = points
        .iter()
        .fold(0.0_f32, |m, p| m.max(p.x.abs()).max(p.y.abs()));
    let grain = 4.0 * f64::from(reach) * f64::from(f32::EPSILON);

    let mut ring = without_repeats(&local, 0..starts[0].1);
    if ring.len() < 3 {
        return none(points);
    }
    if doubled_area(&local, &ring) < 0.0 {
        ring.reverse();
    }
    let mut hole_rings: Vec<Vec<u32>> = Vec::new();
    for &(base, count) in &starts[1..] {
        let mut hole_ring = without_repeats(&local, base..base + count);
        if hole_ring.len() < 3 {
            continue;
        }
        if doubled_area(&local, &hole_ring) > 0.0 {
            hole_ring.reverse();
        }
        hole_rings.push(hole_ring);
    }
    // Rightmost hole first: its bridge cannot cross a hole not yet joined.
    let rightmost = |ring: &Vec<u32>| {
        ring.iter()
            .map(|&i| local[i as usize][0])
            .fold(f64::MIN, f64::max)
    };
    hole_rings.sort_by(|a, b| rightmost(b).total_cmp(&rightmost(a)));
    for hole in &hole_rings {
        ring = bridge(&local, &ring, hole);
    }
    let indices = clip(&local, &ring, grain);
    Triangulation { points, indices }
}

/// Whether the direction from ring position `at` toward `target` points
/// into the polygon's interior at that corner.
fn locally_inside(points: &[P], ring: &[u32], at: usize, target: P) -> bool {
    let n = ring.len();
    let prev = points[ring[(at + n - 1) % n] as usize];
    let here = points[ring[at] as usize];
    let next = points[ring[(at + 1) % n] as usize];
    if cross(prev, here, next) >= 0.0 {
        // Convex corner: inside both edges.
        cross(here, next, target) >= 0.0 && cross(prev, here, target) >= 0.0
    } else {
        // Reflex corner: outside neither.
        !(cross(here, next, target) < 0.0 && cross(prev, here, target) < 0.0)
    }
}

/// Joins a clockwise hole into a counter-clockwise ring by a pair of
/// coincident bridge edges, returning the combined ring.
fn bridge(points: &[P], ring: &[u32], hole: &[u32]) -> Vec<u32> {
    let n = ring.len();
    // The hole's rightmost vertex sees the ring along +x.
    let mut hole_at = 0;
    for (k, &i) in hole.iter().enumerate() {
        if points[i as usize][0] > points[hole[hole_at] as usize][0] {
            hole_at = k;
        }
    }
    let m = points[hole[hole_at] as usize];
    // Nearest ring edge crossed by the ray from `m` toward +x.
    let mut best_x = f64::INFINITY;
    let mut best: Option<usize> = None;
    for k in 0..n {
        let a = points[ring[k] as usize];
        let b = points[ring[(k + 1) % n] as usize];
        if a[1] > m[1] || b[1] < m[1] || a[1] == b[1] {
            continue;
        }
        let x = a[0] + (m[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
        if x >= m[0] && x < best_x {
            best_x = x;
            best = Some(if a[0] > b[0] { k } else { (k + 1) % n });
        }
    }
    let Some(mut at) = best else {
        // No edge to the right: the hole is not inside the ring. Leave
        // the ring as it was rather than build a crossing bridge.
        return ring.to_vec();
    };
    let hit = [best_x, m[1]];
    let p = points[ring[at] as usize];
    if p != hit {
        // A reflex ring vertex inside the triangle (m, hit, p) hides `p`;
        // the one closest in angle to the ray is visible instead.
        let (ta, tb, tc) = if p[1] < m[1] {
            (m, p, hit)
        } else {
            (m, hit, p)
        };
        let mut best_tan = f64::INFINITY;
        let mut best_dist = f64::INFINITY;
        for k in 0..n {
            let q = points[ring[k] as usize];
            if q == p || q[0] < m[0] || !in_triangle(q, ta, tb, tc) {
                continue;
            }
            if !locally_inside(points, ring, k, m) {
                continue;
            }
            let tan = (q[1] - m[1]).abs() / (q[0] - m[0]).max(f64::MIN_POSITIVE);
            let dist = (q[0] - m[0]) * (q[0] - m[0]) + (q[1] - m[1]) * (q[1] - m[1]);
            if tan < best_tan || (tan == best_tan && dist < best_dist) {
                best_tan = tan;
                best_dist = dist;
                at = k;
            }
        }
    }
    let mut joined = Vec::with_capacity(n + hole.len() + 2);
    joined.extend_from_slice(&ring[..=at]);
    joined.extend_from_slice(&hole[hole_at..]);
    joined.extend_from_slice(&hole[..=hole_at]);
    joined.extend_from_slice(&ring[at..]);
    joined
}

/// The ring's vertices sorted into a square grid of buckets, so that
/// asking "is any vertex inside this triangle?" looks only at the
/// vertices near the triangle.
struct Buckets {
    low: P,
    per_unit: P,
    side: usize,
    cells: Vec<Vec<u32>>,
}

impl Buckets {
    fn new(points: &[P], ring: &[u32]) -> Self {
        let (mut low, mut high) = ([f64::MAX; 2], [f64::MIN; 2]);
        for &i in ring {
            for k in 0..2 {
                low[k] = low[k].min(points[i as usize][k]);
                high[k] = high[k].max(points[i as usize][k]);
            }
        }
        let side = ((ring.len() as f64).sqrt().ceil() as usize).clamp(1, 1024);
        let per_unit = [0, 1].map(|k| {
            let extent = high[k] - low[k];
            if extent > 0.0 {
                side as f64 / extent
            } else {
                0.0
            }
        });
        let mut buckets = Self {
            low,
            per_unit,
            side,
            cells: vec![Vec::new(); side * side],
        };
        for (at, &i) in ring.iter().enumerate() {
            let (x, y) = buckets.cell(points[i as usize]);
            buckets.cells[y * side + x].push(at as u32);
        }
        buckets
    }

    /// The bucket a point falls in (the nearest one for a point outside
    /// the grid).
    fn cell(&self, p: P) -> (usize, usize) {
        let along =
            |k: usize| (((p[k] - self.low[k]) * self.per_unit[k]) as usize).min(self.side - 1);
        (along(0), along(1))
    }
}

/// Clips ears off a counter-clockwise ring of point numbers.
///
/// `grain` is how far a point may be from where it was meant to be. A
/// corner that is straight to within that is not cut as an ear while a
/// better one exists, and blocks any ear whose far side it lies on: that
/// keeps points strung along a straight edge from being left behind as a
/// remainder with no area. When no such ear is left the rules are
/// relaxed a step at a time — exact tests, then corners that are exactly
/// straight, then whatever corner is next — so the loop always ends, and
/// a simple ring of `n` distinct points always yields `n - 2` triangles.
fn clip(points: &[P], ring: &[u32], grain: f64) -> Vec<u32> {
    let n = ring.len();
    let mut out = Vec::with_capacity(n.saturating_sub(2) * 3);
    if n < 3 {
        return out;
    }
    let at = |i: usize| points[ring[i] as usize];
    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    let mut gone = vec![false; n];
    let buckets = Buckets::new(points, ring);
    // How large a doubled area can be for a corner that is really flat.
    let flat = |a: P, b: P, c: P| {
        let (ab, bc) = (distance(a, b), distance(b, c));
        1e-12 * ab * bc + grain * (ab + bc)
    };
    // Whether some other vertex of the ring lies in the triangle on the
    // corner `i` (between `a` and `c`): exactly, or to within the grain.
    let blocked = |gone: &[bool], a: usize, i: usize, c: usize, exact: bool| -> bool {
        let (pa, pb, pc) = (at(a), at(i), at(c));
        let margin = if exact { 0.0 } else { grain * 4.0 };
        let low = [
            pa[0].min(pb[0]).min(pc[0]) - margin,
            pa[1].min(pb[1]).min(pc[1]) - margin,
        ];
        let high = [
            pa[0].max(pb[0]).max(pc[0]) + margin,
            pa[1].max(pb[1]).max(pc[1]) + margin,
        ];
        let ((x0, y0), (x1, y1)) = (buckets.cell(low), buckets.cell(high));
        for y in y0..=y1 {
            for x in x0..=x1 {
                for &k in &buckets.cells[y * buckets.side + x] {
                    let k = k as usize;
                    if gone[k] || k == a || k == i || k == c {
                        continue;
                    }
                    let q = at(k);
                    if q == pa || q == pb || q == pc {
                        continue;
                    }
                    let inside = if exact {
                        in_triangle(q, pa, pb, pc)
                    } else {
                        cross(pa, pb, q) >= -flat(pa, pb, q)
                            && cross(pb, pc, q) >= -flat(pb, pc, q)
                            && cross(pc, pa, q) >= -flat(pc, pa, q)
                    };
                    if inside {
                        return true;
                    }
                }
            }
        }
        false
    };
    let mut remaining = n;
    let mut i = 0;
    // How many corners in a row were not ears, and how far the rules
    // have been relaxed because of it.
    let mut stalled = 0;
    let mut relaxed = 0;
    // Corners visited since the rules were relaxed. Relaxed rules hold
    // for one lap of the ring (so a ring whose every corner is within the
    // grain of straight, a fine circle, is not walked once per ear) and
    // then the strict rules are tried again.
    let mut lap = 0;
    let mut progressed = false;
    while remaining > 3 {
        let (a, c) = (prev[i], next[i]);
        let (pa, pb, pc) = (at(a), at(i), at(c));
        let area = cross(pa, pb, pc);
        // A corner whose neighbours coincide with it or with each other
        // (the two sides of a bridge, once the hole is used up) encloses
        // nothing: drop it without a triangle.
        let empty = pa == pb || pb == pc || pa == pc;
        let (cut, emit) = if empty {
            (true, false)
        } else {
            match relaxed {
                0 => (
                    area > flat(pa, pb, pc) && !blocked(&gone, a, i, c, false),
                    true,
                ),
                1 => (area > 0.0 && !blocked(&gone, a, i, c, true), true),
                // Exactly straight, the middle point between the others:
                // a triangle without area keeps the point in the mesh.
                2 => {
                    let between = (pb[0] - pa[0]) * (pc[0] - pb[0])
                        + (pb[1] - pa[1]) * (pc[1] - pb[1])
                        >= 0.0;
                    (area == 0.0 && between, true)
                }
                // Nothing left that is sound (the ring crosses itself):
                // cut on regardless, keeping only triangles with area.
                _ => (true, area > 0.0),
            }
        };
        if cut {
            if emit {
                out.extend_from_slice(&[ring[a], ring[i], ring[c]]);
            }
            gone[i] = true;
            next[a] = c;
            prev[c] = a;
            remaining -= 1;
            // Go on past the corner just joined up rather than back to it:
            // ears are then cut all round the ring in turn, so they stay
            // small and each test looks at few vertices. (Going back would
            // fan long slivers out of one corner, every one of them
            // spanning much of the ring.)
            i = next[c];
            stalled = 0;
            // Cutting on regardless is for one corner at a time only.
            relaxed = relaxed.min(1);
            progressed = true;
        } else {
            i = next[i];
            stalled += 1;
            if stalled > remaining {
                stalled = 0;
                lap = 0;
                progressed = false;
                relaxed += 1;
            }
        }
        if relaxed > 0 {
            lap += 1;
            // Only a lap that cut something goes back to the strict rules;
            // one that did not has relaxed them further already.
            if lap > remaining && progressed {
                lap = 0;
                stalled = 0;
                progressed = false;
                relaxed = 0;
            }
        }
    }
    let (a, c) = (prev[i], next[i]);
    if cross(at(a), at(i), at(c)) > 0.0 {
        out.extend_from_slice(&[ring[a], ring[i], ring[c]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cross(a: Vec2, b: Vec2, c: Vec2) -> f32 {
        (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
    }

    fn area_of(t: &Triangulation) -> f32 {
        t.indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| {
                0.5 * cross(
                    t.points[tri[0] as usize],
                    t.points[tri[1] as usize],
                    t.points[tri[2] as usize],
                )
            })
            .sum()
    }

    #[test]
    fn a_concave_outline_with_two_holes_keeps_its_area() {
        // An L shape, 4 x 4 with a 2 x 2 bite, and two unit-square holes.
        let outline = [
            Vec2::new(0.0, 0.0),
            Vec2::new(4.0, 0.0),
            Vec2::new(4.0, 2.0),
            Vec2::new(2.0, 2.0),
            Vec2::new(2.0, 4.0),
            Vec2::new(0.0, 4.0),
        ];
        let square = |x: f32, y: f32, s: f32| {
            vec![
                Vec2::new(x, y),
                Vec2::new(x + s, y),
                Vec2::new(x + s, y + s),
                Vec2::new(x, y + s),
            ]
        };
        let holes = vec![square(0.5, 0.5, 1.0), square(2.5, 0.5, 1.0)];
        let t = triangulate(&outline, &holes);
        assert_eq!(t.points.len(), 14);
        // n + 2h - 2 triangles for a polygon with h holes.
        assert_eq!(t.indices.len() / 3, 14 + 2 * 2 - 2);
        assert!((area_of(&t) - 10.0).abs() < 1e-4, "area {}", area_of(&t));
        for tri in t.indices.as_chunks::<3>().0 {
            let a = cross(
                t.points[tri[0] as usize],
                t.points[tri[1] as usize],
                t.points[tri[2] as usize],
            );
            assert!(a > 0.0);
        }
    }

    #[test]
    fn points_strung_along_straight_edges_make_no_slivers() {
        // A triangle whose sides carry extra points that are in line only
        // to within rounding, as a cut through a mesh produces.
        let (p, q, r) = (
            Vec2::new(0.37, 0.11),
            Vec2::new(7.93, 2.57),
            Vec2::new(3.1, 9.4),
        );
        let mut outline = Vec::new();
        for (from, to) in [(p, q), (q, r), (r, p)] {
            for k in 0..7 {
                outline.push(from.lerp(to, k as f32 / 7.0));
            }
        }
        let t = triangulate(&outline, &[]);
        assert_eq!(t.indices.len() / 3, outline.len() - 2);
        let whole = signed_area(&[p, q, r]);
        assert!((area_of(&t) - whole).abs() < 1e-4 * whole);
        for tri in t.indices.as_chunks::<3>().0 {
            let ring = [
                t.points[tri[0] as usize],
                t.points[tri[1] as usize],
                t.points[tri[2] as usize],
            ];
            // No triangle is a sliver lying along one of the sides.
            assert!(
                signed_area(&ring) > 1e-3 * whole / outline.len() as f32,
                "{ring:?}"
            );
        }
    }

    #[test]
    fn a_clockwise_outline_is_accepted() {
        let outline = [
            Vec2::new(0.0, 0.0),
            Vec2::new(0.0, 1.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(1.0, 0.0),
        ];
        let t = triangulate(&outline, &[]);
        assert_eq!(t.indices.len(), 6);
        assert!((area_of(&t) - 1.0).abs() < 1e-6);
    }

    fn p(x: f64, y: f64) -> P {
        [x, y]
    }

    #[test]
    fn a_direction_into_a_convex_corner_is_inside_only_between_its_edges() {
        // A counter-clockwise square seen from its corner at the origin.
        let points = [p(0.0, 1.0), p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0)];
        let ring = [0_u32, 1, 2, 3];
        // At vertex 1 (the origin) the interior lies up and to the right.
        assert!(locally_inside(&points, &ring, 1, p(1.0, 1.0)));
        assert!(!locally_inside(&points, &ring, 1, p(-1.0, 1.0)));
        assert!(!locally_inside(&points, &ring, 1, p(1.0, -1.0)));
    }

    #[test]
    fn clipping_fewer_than_three_points_gives_no_triangles() {
        let points = [p(0.0, 0.0), p(1.0, 0.0)];
        assert_eq!(clip(&points, &[0, 1], 0.0).len(), 0);
    }

    #[test]
    fn a_corner_whose_neighbours_coincide_with_it_is_dropped_without_a_triangle() {
        // The square's fifth point repeats its first.
        let points = [
            p(0.0, 0.0),
            p(2.0, 0.0),
            p(2.0, 2.0),
            p(0.0, 2.0),
            p(0.0, 0.0),
        ];
        let indices = clip(&points, &[0, 1, 2, 3, 4], 0.0);
        assert_eq!(indices.len(), 6);
    }
}
