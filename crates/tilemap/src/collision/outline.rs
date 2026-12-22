//! The boundary of a union of polygons, traced into closed loops and open chains.
//!
//! Every input polygon is wound with its interior on the left (positive shoelace area in the
//! raw half-unit coordinates). Two polygons that touch along an edge contribute that stretch
//! twice, once in each direction, and those stretches cancel: what survives is exactly the
//! boundary of the union. Edges are grouped by supporting line and swept along it with a
//! signed coverage count, so partial overlaps (a half-height block beside a full one) cancel
//! over precisely the shared stretch. The surviving pieces are then joined end to start; where
//! more than two pieces meet (two blocks touching at a corner) the sharpest left turn is taken,
//! which keeps touching solids in separate loops; where holes touch at a corner the walk passes
//! the corner twice and is cut there, so every loop is simple.

use std::collections::BTreeMap;

/// A piece of the traced boundary, in half layout units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seg {
    pub(crate) a: [i64; 2],
    pub(crate) b: [i64; 2],
    /// Whether the piece belongs to the cells being built (rather than to the ring of
    /// neighbouring cells read only so that shared edges cancel and chain ends see past the
    /// border).
    pub(crate) owned: bool,
}

/// One input edge on its supporting line.
#[derive(Clone, Copy, Debug)]
struct LineEdge {
    ux: i64,
    uy: i64,
    c: i128,
    lo: i128,
    hi: i128,
    weight: i32,
    owned: bool,
    blocker: bool,
}

/// What survives of a stretch of line after cancellation, offered to a filter.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stretch {
    /// Direction of the surviving boundary, interior on its left.
    pub(crate) dir: [i64; 2],
    /// Net coverage of the blocker edges over the stretch (their own direction counted along
    /// `dir`): -1 when a blocker polygon lies on the other side of the stretch.
    pub(crate) blocked: i32,
}

/// Input edges collected for one tracing.
#[derive(Debug, Default)]
pub(crate) struct EdgeSet {
    lines: Vec<LineEdge>,
    events: Vec<(i128, i32, i32, i32)>,
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl EdgeSet {
    pub(crate) fn clear(&mut self) {
        self.lines.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Add a closed polygon's edges (interior on the left).
    pub(crate) fn push_polygon(&mut self, points: &[[i64; 2]], owned: bool, blocker: bool) {
        let n = points.len();
        for i in 0..n {
            self.push_edge(points[i], points[(i + 1) % n], owned, blocker);
        }
    }

    fn push_edge(&mut self, a: [i64; 2], b: [i64; 2], owned: bool, blocker: bool) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        if dx == 0 && dy == 0 {
            return;
        }
        let g = gcd(dx.abs(), dy.abs());
        let (mut ux, mut uy, mut weight) = (dx / g, dy / g, 1);
        if ux < 0 || (ux == 0 && uy < 0) {
            ux = -ux;
            uy = -uy;
            weight = -1;
        }
        let along =
            |p: [i64; 2]| i128::from(ux) * i128::from(p[0]) + i128::from(uy) * i128::from(p[1]);
        let (sa, sb) = (along(a), along(b));
        self.lines.push(LineEdge {
            ux,
            uy,
            c: i128::from(ux) * i128::from(a[1]) - i128::from(uy) * i128::from(a[0]),
            lo: sa.min(sb),
            hi: sa.max(sb),
            weight,
            owned,
            blocker,
        });
    }

    /// Cancel coincident edges and return the surviving stretches that `keep` accepts, split at
    /// every breakpoint of their line.
    pub(crate) fn resolve(&mut self, mut keep: impl FnMut(Stretch) -> bool, out: &mut Vec<Seg>) {
        self.lines.sort_unstable_by_key(|e| (e.ux, e.uy, e.c, e.lo));
        let mut start = 0;
        while start < self.lines.len() {
            let first = self.lines[start];
            let mut end = start + 1;
            while end < self.lines.len() {
                let e = &self.lines[end];
                if (e.ux, e.uy, e.c) != (first.ux, first.uy, first.c) {
                    break;
                }
                end += 1;
            }
            self.sweep(start, end, &mut keep, out);
            start = end;
        }
    }

    fn sweep(
        &mut self,
        start: usize,
        end: usize,
        keep: &mut impl FnMut(Stretch) -> bool,
        out: &mut Vec<Seg>,
    ) {
        let first = self.lines[start];
        let (ux, uy, c) = (first.ux, first.uy, first.c);
        self.events.clear();
        for e in &self.lines[start..end] {
            let owned = i32::from(e.owned && !e.blocker);
            let (net, block) = if e.blocker {
                (0, e.weight)
            } else {
                (e.weight, 0)
            };
            self.events.push((e.lo, net, owned, block));
            self.events.push((e.hi, -net, -owned, -block));
        }
        self.events.sort_unstable_by_key(|e| e.0);
        let n2 = i128::from(ux) * i128::from(ux) + i128::from(uy) * i128::from(uy);
        let point = |s: i128| -> [i64; 2] {
            let x = (s * i128::from(ux) - c * i128::from(uy)) / n2;
            let y = (s * i128::from(uy) + c * i128::from(ux)) / n2;
            [
                i64::try_from(x).unwrap_or_default(),
                i64::try_from(y).unwrap_or_default(),
            ]
        };
        let (mut net, mut owned, mut block) = (0i32, 0i32, 0i32);
        let mut i = 0;
        while i < self.events.len() {
            let s = self.events[i].0;
            while i < self.events.len() && self.events[i].0 == s {
                net += self.events[i].1;
                owned += self.events[i].2;
                block += self.events[i].3;
                i += 1;
            }
            let Some(&(until, ..)) = self.events.get(i) else {
                break;
            };
            if net == 0 {
                continue;
            }
            let sign = i64::from(net.signum());
            let dir = [ux * sign, uy * sign];
            let stretch = Stretch {
                dir,
                blocked: block * net.signum(),
            };
            if !keep(stretch) {
                continue;
            }
            let (from, to) = (point(s), point(until));
            let (a, b) = if sign > 0 { (from, to) } else { (to, from) };
            out.push(Seg {
                a,
                b,
                owned: owned > 0,
            });
        }
    }
}

/// Whether turning from direction `din` into `a` is a sharper left turn than into `b`.
fn more_left(din: [i64; 2], a: [i64; 2], b: [i64; 2]) -> bool {
    let cross = |p: [i64; 2], q: [i64; 2]| {
        i128::from(p[0]) * i128::from(q[1]) - i128::from(p[1]) * i128::from(q[0])
    };
    let dot = |p: [i64; 2], q: [i64; 2]| {
        i128::from(p[0]) * i128::from(q[0]) + i128::from(p[1]) * i128::from(q[1])
    };
    // Turn angle in (-pi, pi]; the upper half is (0, pi].
    let upper = |d: [i64; 2]| {
        let c = cross(din, d);
        c > 0 || (c == 0 && dot(din, d) < 0)
    };
    match (upper(a), upper(b)) {
        (true, false) => true,
        (false, true) => false,
        _ => cross(b, a) > 0,
    }
}

/// A traced run of owned pieces, in half layout units.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawChain {
    pub(crate) points: Vec<[i64; 2]>,
    pub(crate) ghost_prev: Option<[i64; 2]>,
    pub(crate) ghost_next: Option<[i64; 2]>,
}

/// Join pieces into closed loops (all owned) and open chains (runs of owned pieces, with the
/// neighbouring corners past each end as ghosts).
pub(crate) fn link(segs: &[Seg], loops: &mut Vec<Vec<[i64; 2]>>, chains: &mut Vec<RawChain>) {
    let n = segs.len();
    let mut by_start: Vec<usize> = (0..n).collect();
    by_start.sort_unstable_by_key(|&i| (segs[i].a, segs[i].b));
    let mut next: Vec<Option<usize>> = vec![None; n];
    let mut prev: Vec<Option<usize>> = vec![None; n];
    let mut taken = vec![false; n];
    for e in 0..n {
        let v = segs[e].b;
        let din = [segs[e].b[0] - segs[e].a[0], segs[e].b[1] - segs[e].a[1]];
        let lo = by_start.partition_point(|&i| segs[i].a < v);
        let mut best: Option<usize> = None;
        for &f in by_start[lo..].iter().take_while(|&&i| segs[i].a == v) {
            if taken[f] {
                continue;
            }
            let d = [segs[f].b[0] - v[0], segs[f].b[1] - v[1]];
            best = match best {
                Some(b) => {
                    let db = [segs[b].b[0] - v[0], segs[b].b[1] - v[1]];
                    if more_left(din, d, db) {
                        Some(f)
                    } else {
                        Some(b)
                    }
                }
                None => Some(f),
            };
        }
        if let Some(f) = best {
            taken[f] = true;
            next[e] = Some(f);
            prev[f] = Some(e);
        }
    }
    let mut visited = vec![false; n];
    // Open runs first: an owned piece whose predecessor is missing or foreign starts one.
    for e in 0..n {
        if !segs[e].owned || visited[e] || prev[e].is_some_and(|p| segs[p].owned) {
            continue;
        }
        let mut chain = RawChain {
            points: vec![segs[e].a, segs[e].b],
            ghost_prev: prev[e].map(|p| ghost_back(segs, &prev, p)),
            ghost_next: None,
        };
        visited[e] = true;
        let mut cur = e;
        while let Some(f) = next[cur] {
            if !segs[f].owned || visited[f] {
                break;
            }
            visited[f] = true;
            chain.points.push(segs[f].b);
            cur = f;
        }
        chain.ghost_next = next[cur].map(|f| ghost_ahead(segs, &next, f));
        simplify_open(&mut chain.points);
        chains.push(chain);
    }
    // What is left owned lies on cycles of owned pieces.
    for e in 0..n {
        if !segs[e].owned || visited[e] {
            continue;
        }
        let mut points = vec![segs[e].a];
        visited[e] = true;
        let mut cur = e;
        let mut closed = false;
        while let Some(f) = next[cur] {
            points.push(segs[cur].b);
            if f == e {
                closed = true;
                break;
            }
            if visited[f] {
                break;
            }
            visited[f] = true;
            cur = f;
        }
        if closed {
            // The last point pushed is the start again.
            points.pop();
            // Where holes (or a hole and the outside) touch at a corner, the walk passes that
            // corner twice; cut the loop there into loops that each pass every corner once.
            split_at_repeats(points, |mut part| {
                simplify_closed(&mut part);
                if part.len() >= 3 {
                    loops.push(part);
                }
            });
        } else {
            // A broken cycle can only come from overlapping input; keep it as a chain.
            points.push(segs[cur].b);
            simplify_open(&mut points);
            chains.push(RawChain {
                points,
                ghost_prev: None,
                ghost_next: None,
            });
        }
    }
}

/// The far end of the straight run of foreign pieces starting with `f`: the next real corner
/// past a chain's end, as far as the pieces read reach.
fn ghost_ahead(segs: &[Seg], next: &[Option<usize>], f: usize) -> [i64; 2] {
    let mut cur = f;
    for _ in 0..segs.len() {
        match next[cur] {
            Some(g) if !segs[g].owned && collinear_on(segs[cur].a, segs[cur].b, segs[g].b) => {
                cur = g;
            }
            _ => break,
        }
    }
    segs[cur].b
}

/// The near end of the straight run of foreign pieces ending with `p`: the real corner before a
/// chain's start.
fn ghost_back(segs: &[Seg], prev: &[Option<usize>], p: usize) -> [i64; 2] {
    let mut cur = p;
    for _ in 0..segs.len() {
        match prev[cur] {
            Some(g) if !segs[g].owned && collinear_on(segs[g].a, segs[cur].a, segs[cur].b) => {
                cur = g;
            }
            _ => break,
        }
    }
    segs[cur].a
}

/// Cut a closed walk into closed walks that visit no corner twice, each keeping the original's
/// direction (so solid stays on the left of every piece).
fn split_at_repeats(points: Vec<[i64; 2]>, mut emit: impl FnMut(Vec<[i64; 2]>)) {
    let mut stack: Vec<[i64; 2]> = Vec::with_capacity(points.len());
    let mut at: BTreeMap<[i64; 2], usize> = BTreeMap::new();
    for p in points {
        if let Some(&j) = at.get(&p) {
            // stack[j] is p: stack[j..] closes on itself.
            let part: Vec<[i64; 2]> = stack.drain(j + 1..).collect();
            for q in &part {
                at.remove(q);
            }
            let mut piece = Vec::with_capacity(part.len() + 1);
            piece.push(p);
            piece.extend(part);
            emit(piece);
        } else {
            at.insert(p, stack.len());
            stack.push(p);
        }
    }
    emit(stack);
}

fn collinear_on(a: [i64; 2], b: [i64; 2], c: [i64; 2]) -> bool {
    let d1 = [i128::from(b[0] - a[0]), i128::from(b[1] - a[1])];
    let d2 = [i128::from(c[0] - b[0]), i128::from(c[1] - b[1])];
    d1[0] * d2[1] - d1[1] * d2[0] == 0 && d1[0] * d2[0] + d1[1] * d2[1] > 0
}

fn simplify_open(points: &mut Vec<[i64; 2]>) {
    if points.len() < 3 {
        return;
    }
    let mut out: Vec<[i64; 2]> = Vec::with_capacity(points.len());
    for &p in points.iter() {
        while out.len() >= 2 && collinear_on(out[out.len() - 2], out[out.len() - 1], p) {
            out.pop();
        }
        out.push(p);
    }
    *points = out;
}

fn simplify_closed(points: &mut Vec<[i64; 2]>) {
    simplify_open(points);
    // Then across the seam, until the first and last corners are real corners.
    loop {
        let n = points.len();
        if n < 3 {
            return;
        }
        if collinear_on(points[n - 2], points[n - 1], points[0]) {
            points.pop();
        } else if collinear_on(points[n - 1], points[0], points[1]) {
            points.remove(0);
        } else {
            break;
        }
    }
    // Start at the smallest corner (by row, then column), so a loop has one spelling.
    if let Some(first) = (0..points.len()).min_by_key(|&i| (points[i][1], points[i][0])) {
        points.rotate_left(first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: i64, y: i64) -> [[i64; 2]; 4] {
        [[x, y], [x + 1, y], [x + 1, y + 1], [x, y + 1]]
    }

    fn trace(polys: &[(Vec<[i64; 2]>, bool)]) -> (Vec<Vec<[i64; 2]>>, Vec<RawChain>) {
        let mut set = EdgeSet::default();
        for (p, owned) in polys {
            set.push_polygon(p, *owned, false);
        }
        let mut segs = Vec::new();
        set.resolve(|_| true, &mut segs);
        let (mut loops, mut chains) = (Vec::new(), Vec::new());
        link(&segs, &mut loops, &mut chains);
        (loops, chains)
    }

    #[test]
    fn adjacent_squares_merge_into_one_rectangle() {
        let (loops, chains) =
            trace(&[(square(0, 0).to_vec(), true), (square(1, 0).to_vec(), true)]);
        assert_eq!(chains, []);
        assert_eq!(loops, vec![vec![[0, 0], [2, 0], [2, 1], [0, 1]]]);
    }

    #[test]
    fn a_ring_has_an_outer_loop_and_a_hole() {
        let mut polys = Vec::new();
        for y in 0..3 {
            for x in 0..3 {
                if (x, y) != (1, 1) {
                    polys.push((square(x, y).to_vec(), true));
                }
            }
        }
        let (loops, _) = trace(&polys);
        assert_eq!(loops.len(), 2);
        let area = |p: &Vec<[i64; 2]>| {
            let mut s = 0;
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                s += a[0] * b[1] - b[0] * a[1];
            }
            s
        };
        let mut areas: Vec<i64> = loops.iter().map(area).collect();
        areas.sort_unstable();
        // Outer loop 3x3 positive, hole 1x1 negative (twice the areas).
        assert_eq!(areas, vec![-2, 18]);
    }

    #[test]
    fn corner_touching_squares_stay_two_loops() {
        let (loops, _) = trace(&[(square(0, 0).to_vec(), true), (square(1, 1).to_vec(), true)]);
        assert_eq!(loops.len(), 2);
        assert!(loops.iter().all(|l| l.len() == 4));
    }

    #[test]
    fn partial_overlap_cancels_only_the_shared_stretch() {
        // A full 2x2 block and a 2x1 block beside it on the top half: one L-free outline with
        // a notch below the small block.
        let big = vec![[0, 0], [2, 0], [2, 2], [0, 2]];
        let small = vec![[2, 0], [4, 0], [4, 1], [2, 1]];
        let (loops, _) = trace(&[(big, true), (small, true)]);
        assert_eq!(
            loops,
            vec![vec![[0, 0], [4, 0], [4, 1], [2, 1], [2, 2], [0, 2]]]
        );
    }

    #[test]
    fn foreign_ring_splits_loops_into_chains_with_ghosts() {
        // Owned square at x=0, foreign neighbour at x=1: the owned part of the outline is an
        // open chain around three sides, with the foreign corners as ghosts.
        let (loops, chains) = trace(&[
            (square(0, 0).to_vec(), true),
            (square(1, 0).to_vec(), false),
        ]);
        assert_eq!(loops, Vec::<Vec<[i64; 2]>>::new());
        assert_eq!(chains.len(), 1);
        let c = &chains[0];
        assert_eq!(c.points, vec![[1, 1], [0, 1], [0, 0], [1, 0]]);
        assert_eq!(c.ghost_prev, Some([2, 1]));
        assert_eq!(c.ghost_next, Some([2, 0]));
    }
}

#[test]
fn joins_break_ties_by_angle_and_keep_distant_ghosts() {
    assert!(more_left([1, 0], [-1, 0], [1, 1]));
    assert!(more_left([1, 0], [0, 1], [1, 1]));
    assert!(!more_left([1, 0], [1, 0], [0, 1]));
    let mut edges = EdgeSet::default();
    edges.push_edge([0, 0], [0, 0], true, false);
    assert_eq!(edges.lines.len(), 0);
    let segments = [
        Seg {
            a: [0, 0],
            b: [1, 0],
            owned: true,
        },
        Seg {
            a: [1, 0],
            b: [2, 0],
            owned: false,
        },
        Seg {
            a: [2, 0],
            b: [3, 0],
            owned: false,
        },
        Seg {
            a: [3, 0],
            b: [4, 0],
            owned: true,
        },
    ];
    let mut chains = Vec::new();
    link(&segments, &mut Vec::new(), &mut chains);
    assert_eq!(chains.len(), 2);
    assert_eq!(chains[0].ghost_next, Some([3, 0]));
    assert_eq!(chains[1].ghost_prev, Some([1, 0]));
    let mut ring = vec![[1, 0], [2, 0], [0, 2], [0, 0]];
    simplify_closed(&mut ring);
    assert_eq!(ring, [[0, 0], [2, 0], [0, 2]]);
    let mut short = vec![[0, 1], [0, 2]];
    simplify_closed(&mut short);
    assert_eq!(short.len(), 2);
}
