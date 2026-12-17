//! Exact-area coverage of filled contours: the scanline rasteriser behind
//! every path fill.
//!
//! The filled region is found one pixel row at a time. A row is cut at
//! every vertex height inside it; between two cuts no edge starts or
//! ends, so the edges crossing the cut have a fixed left-to-right order,
//! the winding number between neighbours is an exact integer, and the
//! fill rule picks spans without any geometric predicate that rounding
//! could flip. Each span's two sides then add (left) or remove (right)
//! the exact area lying to their right in every pixel they touch. Edges
//! that cross each other inside a cut are handled by slicing that cut
//! thinner. Level edges contribute nothing and are skipped, so "nearly
//! level" needs no tolerance: an edge one ulp tall owns a band one ulp
//! tall and adds one ulp of area.

use renew_math::Vec2;

use crate::paint::FillRule;
use crate::path::Flat;

/// How far outside the region, in pixels, the left and right guard lines
/// sit that clipped edges are moved onto.
const GUARD: f64 = 1.0;
/// How many slices a cut containing a crossing is divided into.
const CROSSING_SLICES: u32 = 8;

#[derive(Clone, Copy, Debug)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    /// +1 when the contour ran down the page along this edge, -1 when up.
    wind: i32,
}

impl Edge {
    fn x_at(&self, y: f32) -> f32 {
        if y <= self.y0 {
            self.x0
        } else if y >= self.y1 {
            self.x1
        } else {
            self.x0 + (y - self.y0) / (self.y1 - self.y0) * (self.x1 - self.x0)
        }
    }
}

/// One edge as a cut sees it: where it is at the cut's top, middle and
/// bottom, and its winding.
#[derive(Clone, Copy, Debug)]
struct Crossing {
    mid: f32,
    top: f32,
    bottom: f32,
    wind: i32,
    /// Index of the edge in `Rasterizer::edges`.
    edge: u32,
}

/// Reusable working storage for rasterising fills.
#[derive(Debug, Default)]
pub(crate) struct Rasterizer {
    edges: Vec<Edge>,
    /// The edges that reach into the current row, in the left-to-right
    /// order the last cut found them in.
    active: Vec<u32>,
    /// Scratch for rebuilding `active` in that order.
    reorder: Vec<u32>,
    cuts: Vec<f32>,
    crossings: Vec<Crossing>,
    /// Per-cell coverage differences for the row being built.
    row: Vec<f32>,
}

impl Rasterizer {
    /// Collect the edges of `flat`'s contours (each taken as closed),
    /// moved so that `origin` is the region's top-left pixel corner and
    /// clipped to the `width` x `height` region. Points that are not
    /// finite are left out of their contour.
    fn collect(&mut self, flat: &Flat, origin: Vec2, width: f32, height: f32) {
        self.edges.clear();
        let (ox, oy) = (f64::from(origin.x), f64::from(origin.y));
        for contour in &flat.contours {
            let pts = flat.points_of(contour);
            let mut first: Option<(f64, f64)> = None;
            let mut last: Option<(f64, f64)> = None;
            for p in pts.iter().chain(pts.first()) {
                if !p.is_finite() {
                    continue;
                }
                let p = (f64::from(p.x) - ox, f64::from(p.y) - oy);
                if first.is_none() {
                    first = Some(p);
                }
                if let Some(a) = last {
                    self.clip_edge(a, p, f64::from(width), f64::from(height));
                }
                last = Some(p);
            }
            // A contour whose first point was dropped still closes on the
            // first point that was kept.
            if let (Some(a), Some(b)) = (last, first) {
                self.clip_edge(a, b, f64::from(width), f64::from(height));
            }
        }
        self.edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
    }

    /// Add the edge `a`-`b` (region pixels, in `f64` so that a point
    /// millions of pixels away keeps its exact slope) clipped to the
    /// region. Above and below it adds nothing and is dropped; the part
    /// left of the region is replaced by a vertical edge on a guard line
    /// just left of it, which adds the same area to every pixel (all of
    /// them lie to its right) and keeps the winding; the part right of it
    /// likewise on a guard line just right of it, which adds nothing.
    fn clip_edge(&mut self, a: (f64, f64), b: (f64, f64), width: f64, height: f64) {
        if a.1 == b.1 {
            return;
        }
        let (top, bottom, wind) = if a.1 < b.1 { (a, b, 1) } else { (b, a, -1) };
        if bottom.1 <= 0.0 || top.1 >= height {
            return;
        }
        let x_at = |y: f64| top.0 + (y - top.1) / (bottom.1 - top.1) * (bottom.0 - top.0);
        let (ya, yb) = (top.1.max(0.0), bottom.1.min(height));
        let (xa, xb) = (
            if ya == top.1 { top.0 } else { x_at(ya) },
            if yb == bottom.1 { bottom.0 } else { x_at(yb) },
        );
        // Split where the edge crosses the guard lines; each piece is then
        // wholly inside, left or right, and the outside ones are held to
        // their guard line.
        let (left, right) = (-GUARD, width + GUARD);
        let mut cuts = [ya; 4];
        let mut count = 1;
        for line in [left, right] {
            if (xa - line) * (xb - line) < 0.0 {
                let y = ya + (line - xa) / (xb - xa) * (yb - ya);
                if y > ya && y < yb {
                    cuts[count] = y;
                    count += 1;
                }
            }
        }
        cuts[count] = yb;
        cuts[1..count].sort_unstable_by(f64::total_cmp);
        let x_of = |y: f64| {
            if y == ya {
                xa
            } else if y == yb {
                xb
            } else {
                xa + (y - ya) / (yb - ya) * (xb - xa)
            }
        };
        let hold = |x: f64| x.max(left).min(right) as f32;
        for piece in 0..count {
            let (y0, y1) = (cuts[piece], cuts[piece + 1]);
            let (x0, x1) = (x_of(y0), x_of(y1));
            let (y0, y1) = (y0 as f32, y1 as f32);
            if y1 > y0 {
                self.edges.push(Edge {
                    x0: hold(x0),
                    y0,
                    x1: hold(x1),
                    y1,
                    wind,
                });
            }
        }
    }

    /// Add to the row the area to the right of an edge piece running from
    /// `xa` at the top of a cut `dy` tall to `xb` at its bottom, times
    /// `sign`.
    fn add_side(&mut self, xa: f32, xb: f32, dy: f32, sign: f32) {
        let width = self.row.len().saturating_sub(1);
        if width == 0 {
            return;
        }
        let (lo, hi) = if xa <= xb { (xa, xb) } else { (xb, xa) };
        let cover = dy * sign;
        if hi <= 0.0 {
            // Entirely left of the region: everything is to its right.
            self.row[0] += cover;
            return;
        }
        if lo >= width as f32 {
            return;
        }
        // area(t): how much of the cut lies right of the edge and left of
        // the vertical line x = t. Per cell the edge then adds
        // area(i + 1) - area(i).
        let span = hi - lo;
        let area = |t: f32| -> f32 {
            if t <= lo {
                0.0
            } else if t >= hi {
                dy * (t - f32::midpoint(lo, hi))
            } else {
                dy * (t - lo) * (t - lo) / (2.0 * span)
            }
        };
        let first = lo.floor().max(0.0) as usize;
        let last = (hi.floor().max(0.0) as usize).min(width - 1);
        let mut previous = 0.0f32;
        let mut left = area(first as f32);
        for (cell, slot) in (first..=last).zip(&mut self.row[first..=last]) {
            let right = area(cell as f32 + 1.0);
            let here = right - left;
            *slot += sign * (here - previous);
            previous = here;
            left = right;
        }
        // Past the edge every cell is wholly to its right.
        self.row[last + 1] += sign * (dy - previous);
    }

    /// The spans of one cut, each side added to the row. `self.crossings`
    /// holds the edges over the cut, left to right.
    fn add_cut(&mut self, dy: f32, rule: FillRule) {
        let inside = |wn: i32| match rule {
            FillRule::NonZero => wn != 0,
            FillRule::EvenOdd => wn & 1 != 0,
        };
        let mut wn = 0;
        for index in 0..self.crossings.len() {
            let c = self.crossings[index];
            let was = inside(wn);
            wn += c.wind;
            let now = inside(wn);
            if now && !was {
                self.add_side(c.top, c.bottom, dy, 1.0);
            } else if was && !now {
                self.add_side(c.top, c.bottom, dy, -1.0);
            }
        }
    }

    /// Fill `self.crossings` with the active edges that span `ya..yb`,
    /// left to right, and keep that order in `self.active` for the next
    /// cut.
    ///
    /// From one cut to the next only edges that crossed, or that have
    /// just started, change places, so an insertion sort over the order
    /// the last cut left behind costs little more than a pass. It is
    /// given a budget of moves in proportion to the edge count; past
    /// that (many edges starting at once) a full sort takes over, so a
    /// cut is never worse than `n log n`.
    fn cross(&mut self, ya: f32, yb: f32) {
        self.crossings.clear();
        let ym = f32::midpoint(ya, yb);
        for index in &self.active {
            let edge = self.edges[*index as usize];
            if edge.y0 <= ya && edge.y1 >= yb {
                self.crossings.push(Crossing {
                    mid: edge.x_at(ym),
                    top: edge.x_at(ya),
                    bottom: edge.x_at(yb),
                    wind: edge.wind,
                    edge: *index,
                });
            }
        }
        let before = |a: &Crossing, b: &Crossing| {
            a.mid
                .total_cmp(&b.mid)
                .then((a.top + a.bottom).total_cmp(&(b.top + b.bottom)))
        };
        let n = self.crossings.len();
        let mut budget = 8 * n + 64;
        let mut sorted = true;
        'insertion: for i in 1..n {
            let mut j = i;
            while j > 0 && before(&self.crossings[j - 1], &self.crossings[j]).is_gt() {
                if budget == 0 {
                    sorted = false;
                    break 'insertion;
                }
                budget -= 1;
                self.crossings.swap(j - 1, j);
                j -= 1;
            }
        }
        if !sorted {
            self.crossings.sort_unstable_by(before);
        }
        // The crossing edges in their order, then the rest of the row's
        // edges (ended or not yet started) as they were.
        self.reorder.clear();
        self.reorder.extend(self.crossings.iter().map(|c| c.edge));
        for index in &self.active {
            let edge = &self.edges[*index as usize];
            if !(edge.y0 <= ya && edge.y1 >= yb) {
                self.reorder.push(*index);
            }
        }
        core::mem::swap(&mut self.active, &mut self.reorder);
    }

    /// Whether two edges swap places inside the cut whose crossings are
    /// held (left to right at its middle): their order at the top or at
    /// the bottom differs.
    fn tangled(&self) -> bool {
        self.crossings
            .windows(2)
            .any(|pair| pair[1].top < pair[0].top - 1e-4 || pair[1].bottom < pair[0].bottom - 1e-4)
    }

    /// Rasterise the fill of `flat` under `rule` into `out`: one coverage
    /// byte per pixel of the `width` x `height` region whose top-left
    /// corner is `origin`, rows first. `out` is resized to fit.
    ///
    /// Total for any input: contours are closed, points that are not
    /// finite are skipped, edges are clipped to the region exactly (a
    /// vertex any distance away keeps the slope of its edges), and the
    /// work is bounded by the region's rows times the edges crossing them.
    pub(crate) fn fill(
        &mut self,
        flat: &Flat,
        rule: FillRule,
        origin: Vec2,
        width: u32,
        height: u32,
        out: &mut Vec<u8>,
    ) {
        let (w, h) = (width as usize, height as usize);
        out.clear();
        out.resize(w * h, 0);
        if w == 0 || h == 0 || !origin.is_finite() {
            return;
        }
        self.collect(flat, origin, width as f32, height as f32);
        self.row.clear();
        self.row.resize(w + 1, 0.0);
        self.active.clear();
        let mut next = 0usize;
        for y in 0..h {
            let (top, bottom) = (y as f32, y as f32 + 1.0);
            let edges = &self.edges;
            self.active.retain(|index| edges[*index as usize].y1 > top);
            while next < self.edges.len() && self.edges[next].y0 < bottom {
                if self.edges[next].y1 > top {
                    self.active.push(next as u32);
                }
                next += 1;
            }
            if self.active.is_empty() {
                continue;
            }
            // Cut the row wherever an edge starts or ends inside it.
            self.cuts.clear();
            self.cuts.push(top);
            self.cuts.push(bottom);
            for index in &self.active {
                let edge = &self.edges[*index as usize];
                for y in [edge.y0, edge.y1] {
                    if y > top && y < bottom {
                        self.cuts.push(y);
                    }
                }
            }
            self.cuts.sort_unstable_by(f32::total_cmp);
            self.cuts.dedup();
            for cut in 0..self.cuts.len() - 1 {
                let (ya, yb) = (self.cuts[cut], self.cuts[cut + 1]);
                self.cross(ya, yb);
                if self.crossings.is_empty() {
                    continue;
                }
                if self.tangled() {
                    let step = (yb - ya) / CROSSING_SLICES as f32;
                    for slice in 0..CROSSING_SLICES {
                        let a = ya + step * slice as f32;
                        let b = if slice + 1 == CROSSING_SLICES {
                            yb
                        } else {
                            ya + step * (slice + 1) as f32
                        };
                        if b > a {
                            self.cross(a, b);
                            self.add_cut(b - a, rule);
                        }
                    }
                } else {
                    self.add_cut(yb - ya, rule);
                }
            }
            // The running sum of the differences is the coverage.
            let mut sum = 0.0f32;
            let line = &mut out[y * w..(y + 1) * w];
            for (cell, slot) in self.row.iter_mut().zip(line.iter_mut()) {
                sum += *cell;
                *cell = 0.0;
                // NaN cannot arise from finite, bounded input; `max`
                // would turn one into zero all the same.
                *slot = (sum.max(0.0).min(1.0) * 255.0 + 0.5) as u8;
            }
            if let Some(tail) = self.row.last_mut() {
                *tail = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_of(contours: &[Vec<Vec2>]) -> Flat {
        let mut flat = Flat::default();
        for contour in contours {
            flat.begin();
            flat.points.extend_from_slice(contour);
            flat.end(true);
        }
        flat
    }

    fn winding(contours: &[Vec<Vec2>], p: Vec2) -> i32 {
        let mut wn = 0;
        for pts in contours {
            for (i, a) in pts.iter().enumerate() {
                let b = pts[(i + 1) % pts.len()];
                // In f64: a vertex millions of pixels away must not cost
                // the reference its precision.
                let d = |u: f32, v: f32| f64::from(u) - f64::from(v);
                let side = d(b.x, a.x) * d(p.y, a.y) - d(b.y, a.y) * d(p.x, a.x);
                if a.y <= p.y {
                    if b.y > p.y && side > 0.0 {
                        wn += 1;
                    }
                } else if b.y <= p.y && side < 0.0 {
                    wn -= 1;
                }
            }
        }
        wn
    }

    /// Coverage by brute force: 8 x 8 samples per pixel against the
    /// winding number.
    fn reference(contours: &[Vec<Vec2>], rule: FillRule, size: u32) -> Vec<f32> {
        let n = 8;
        let mut out = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                let mut hits = 0u32;
                for sy in 0..n {
                    for sx in 0..n {
                        let p = Vec2::new(
                            x as f32 + (sx as f32 + 0.5) / n as f32,
                            y as f32 + (sy as f32 + 0.5) / n as f32,
                        );
                        let wn = winding(contours, p);
                        hits += u32::from(match rule {
                            FillRule::NonZero => wn != 0,
                            FillRule::EvenOdd => wn & 1 != 0,
                        });
                    }
                }
                out.push(hits as f32 / (n * n) as f32);
            }
        }
        out
    }

    /// Rasterise and compare with the reference: the worst pixel, and how
    /// many are off by more than a quarter.
    fn compare(contours: &[Vec<Vec2>], rule: FillRule, size: u32) -> (f32, u32) {
        let mut raster = Rasterizer::default();
        let mut got = Vec::new();
        raster.fill(&flat_of(contours), rule, Vec2::ZERO, size, size, &mut got);
        let want = reference(contours, rule, size);
        let mut worst = 0.0f32;
        let mut off = 0u32;
        for (g, w) in got.iter().zip(&want) {
            let diff = (f32::from(*g) / 255.0 - w).abs();
            worst = worst.max(diff);
            off += u32::from(diff > 0.25);
        }
        (worst, off)
    }

    fn rect(x: f32, y: f32, w: f32, h: f32, reverse: bool) -> Vec<Vec2> {
        let mut pts = vec![
            Vec2::new(x, y),
            Vec2::new(x + w, y),
            Vec2::new(x + w, y + h),
            Vec2::new(x, y + h),
        ];
        if reverse {
            pts.reverse();
        }
        pts
    }

    fn ring(cx: f32, cy: f32, radius: f32, points: usize, step: usize, phase: f32) -> Vec<Vec2> {
        (0..points)
            .map(|i| {
                let a = phase + (i * step) as f32 * core::f32::consts::TAU / points as f32;
                Vec2::new(cx + a.cos() * radius, cy + a.sin() * radius)
            })
            .collect()
    }

    fn turned(contours: &[Vec<Vec2>], radians: f32, pivot: Vec2) -> Vec<Vec<Vec2>> {
        let (s, c) = radians.sin_cos();
        contours
            .iter()
            .map(|pts| {
                pts.iter()
                    .map(|p| {
                        let d = Vec2::new(p.x - pivot.x, p.y - pivot.y);
                        Vec2::new(pivot.x + d.x * c - d.y * s, pivot.y + d.x * s + d.y * c)
                    })
                    .collect()
            })
            .collect()
    }

    const BOTH: [FillRule; 2] = [FillRule::NonZero, FillRule::EvenOdd];

    #[test]
    fn holes_that_line_up_stay_holes() {
        // Holes sharing rows, sharing columns, and a grid of them: every
        // ray from one runs along another's edges.
        let mut window = vec![rect(8.0, 8.0, 80.0, 80.0, false)];
        for (x, y) in [(16.0, 16.0), (52.0, 16.0), (16.0, 52.0), (52.0, 52.0)] {
            window.push(rect(x, y, 28.0, 28.0, true));
        }
        let side = vec![
            rect(4.0, 4.0, 88.0, 40.0, false),
            rect(10.0, 12.0, 20.0, 20.0, true),
            rect(50.0, 12.0, 20.0, 20.0, true),
        ];
        let stacked = vec![
            rect(4.0, 4.0, 40.0, 88.0, false),
            rect(12.0, 10.0, 20.0, 20.0, true),
            rect(12.0, 50.0, 20.0, 20.0, true),
        ];
        let mut grid = vec![rect(2.0, 2.0, 92.0, 92.0, false)];
        for row in 0..3 {
            for col in 0..3 {
                grid.push(ring(
                    18.0 + col as f32 * 30.0,
                    18.0 + row as f32 * 30.0,
                    10.0,
                    24,
                    1,
                    0.0,
                ));
            }
        }
        for (name, shape) in [
            ("window", &window),
            ("side", &side),
            ("stacked", &stacked),
            ("grid", &grid),
        ] {
            for rule in BOTH {
                let (worst, off) = compare(shape, rule, 96);
                assert!(
                    worst < 0.2 && off == 0,
                    "{name} {rule:?}: worst {worst}, {off} off"
                );
            }
            // The middle of the first hole is empty under both rules.
            let hole = &shape[1];
            let mid = Vec2::new(
                hole.iter().map(|p| p.x).sum::<f32>() / hole.len() as f32,
                hole.iter().map(|p| p.y).sum::<f32>() / hole.len() as f32,
            );
            let mut raster = Rasterizer::default();
            let mut got = Vec::new();
            raster.fill(
                &flat_of(shape),
                FillRule::EvenOdd,
                Vec2::ZERO,
                96,
                96,
                &mut got,
            );
            assert_eq!(got[(mid.y as usize) * 96 + mid.x as usize], 0, "{name}");
        }
    }

    #[test]
    fn edges_level_to_within_rounding_change_nothing() {
        // A frame with a hole, and two flat-topped hexagons built from
        // sines and cosines, each also turned by a float's idea of half a
        // turn: level edges come out an ulp off level.
        let frame = vec![
            rect(10.0, 14.0, 70.0, 56.0, false),
            rect(28.0, 30.0, 30.0, 22.0, true),
        ];
        let hexes = vec![
            ring(36.0, 48.0, 28.0, 6, 1, 0.0),
            ring(58.0, 48.0, 28.0, 6, 1, 0.0),
        ];
        for (name, shape) in [("frame", frame), ("hexagons", hexes)] {
            for angle in [
                0.0,
                core::f32::consts::PI,
                core::f32::consts::FRAC_PI_2,
                0.3,
            ] {
                let shape = turned(&shape, angle, Vec2::new(48.0, 48.0));
                for rule in BOTH {
                    let (worst, off) = compare(&shape, rule, 96);
                    assert!(
                        worst < 0.2 && off == 0,
                        "{name} at {angle} {rule:?}: worst {worst}, {off} off"
                    );
                }
            }
        }
    }

    #[test]
    fn stars_fill_by_their_winding() {
        for (points, step) in [(5, 2), (7, 3), (8, 3), (9, 2), (9, 4), (11, 5)] {
            // One point straight up: mirrored vertices share heights.
            let star = vec![ring(
                48.0,
                48.0,
                44.0,
                points,
                step,
                -core::f32::consts::FRAC_PI_2,
            )];
            for rule in BOTH {
                let (worst, off) = compare(&star, rule, 96);
                assert!(
                    worst < 0.3 && off == 0,
                    "star {points}/{step} {rule:?}: worst {worst}, {off} off"
                );
            }
        }
    }

    #[test]
    fn random_tangles_match_brute_force() {
        let mut state = 0x9e37_79b9u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 8) as f32 / (1u32 << 24) as f32
        };
        for case in 0..48 {
            let contours: Vec<Vec<Vec2>> = (0..=(case % 3))
                .map(|_| {
                    (0..3 + case % 9)
                        .map(|_| {
                            // Every third case on whole pixels: shared
                            // heights, level and upright edges, coincident
                            // vertices.
                            let (x, y) = (2.0 + next() * 60.0, 2.0 + next() * 60.0);
                            if case % 3 == 0 {
                                Vec2::new((x / 6.0).round() * 6.0, (y / 6.0).round() * 6.0)
                            } else {
                                Vec2::new(x, y)
                            }
                        })
                        .collect()
                })
                .collect();
            for rule in BOTH {
                let (worst, off) = compare(&contours, rule, 64);
                // Several edges through one pixel leave the 8 x 8
                // reference itself a few samples out.
                assert!(
                    worst < 0.35 && off <= 2,
                    "case {case} {rule:?}: worst {worst}, {off} off"
                );
            }
        }
    }

    #[test]
    fn many_edges_starting_together_out_of_order_are_sorted_whole() {
        // Thirty bars sharing their top, listed right to left: sixty edges
        // join the row in reverse order, more moves than the insertion
        // sort is allowed, so the cut is sorted outright.
        let bars: Vec<Vec<Vec2>> = (0..30)
            .rev()
            .map(|i| rect(2.0 + i as f32 * 3.0, 2.0, 1.5, 4.0, false))
            .collect();
        for rule in BOTH {
            let mut raster = Rasterizer::default();
            let mut got = Vec::new();
            raster.fill(&flat_of(&bars), rule, Vec2::ZERO, 96, 8, &mut got);
            // Each bar covers one pixel whole and the next by half, and
            // leaves the one after empty, on every row it spans.
            for i in 0..30 {
                let x = 2 + i * 3;
                for y in 2..6 {
                    let at = |x: usize| got[y * 96 + x];
                    assert_eq!(at(x), 255, "{rule:?} bar {i} row {y}");
                    assert!(
                        at(x + 1).abs_diff(128) <= 1,
                        "{rule:?} bar {i}: {}",
                        at(x + 1)
                    );
                    assert_eq!(at(x + 2), 0, "{rule:?} bar {i} row {y}");
                }
            }
            assert!(got[..2 * 96].iter().chain(&got[6 * 96..]).all(|v| *v == 0));
        }
    }

    #[test]
    fn thin_bars_carry_their_true_coverage() {
        // The coverage summed down a column equals the bar's height.
        for height in [2.0f32, 1.0, 0.75, 0.5, 0.25, 0.01] {
            for top in [10.0f32, 10.3, 10.5] {
                let bar = vec![rect(4.0, top, 40.0, height, false)];
                let mut raster = Rasterizer::default();
                let mut got = Vec::new();
                raster.fill(
                    &flat_of(&bar),
                    FillRule::NonZero,
                    Vec2::ZERO,
                    48,
                    24,
                    &mut got,
                );
                let column: f32 = (0..24).map(|y| f32::from(got[y * 48 + 20]) / 255.0).sum();
                assert!(
                    (column - height).abs() < 0.012,
                    "height {height} at {top}: {column}"
                );
            }
        }
    }

    #[test]
    fn a_vertex_millions_of_pixels_away_keeps_the_slope_of_its_edges() {
        // A thin wedge running out to a far vertex, plus a hole so that it
        // is not convex: its band must keep slope one half on screen, from
        // whichever side the far vertex lies.
        for far in [1.0e7f32, 3.0e8] {
            let wedges = [
                vec![
                    Vec2::new(0.0, 0.0),
                    Vec2::new(far, far * 0.5),
                    Vec2::new(0.0, 200.0),
                ],
                vec![
                    Vec2::new(256.0, 0.0),
                    Vec2::new(256.0 - far, far * 0.5),
                    Vec2::new(256.0, 200.0),
                ],
                vec![
                    Vec2::new(0.0, 256.0),
                    Vec2::new(far * 0.5, 256.0 - far),
                    Vec2::new(200.0, 256.0),
                ],
            ];
            for wedge in wedges {
                let shape = vec![wedge, rect(120.0, 120.0, 10.0, 10.0, false)];
                for rule in BOTH {
                    let (worst, off) = compare(&shape, rule, 256);
                    assert!(
                        worst < 0.2 && off == 0,
                        "far {far} {rule:?}: worst {worst}, {off} off"
                    );
                }
            }
        }
    }

    #[test]
    fn hostile_points_and_regions_are_survived() {
        let mut raster = Rasterizer::default();
        let mut got = Vec::new();
        let wild = vec![vec![
            Vec2::new(f32::NAN, 3.0),
            Vec2::new(10.0, f32::INFINITY),
            Vec2::new(-1.0e30, -1.0e30),
            Vec2::new(1.0e30, 5.0),
            Vec2::new(20.0, 1.0e30),
            Vec2::new(f32::MAX, f32::MIN),
            Vec2::new(4.0, 4.0),
        ]];
        for rule in BOTH {
            raster.fill(&flat_of(&wild), rule, Vec2::ZERO, 32, 32, &mut got);
            assert_eq!(got.len(), 32 * 32);
            raster.fill(
                &flat_of(&wild),
                rule,
                Vec2::new(f32::NAN, 0.0),
                32,
                32,
                &mut got,
            );
            assert!(got.iter().all(|c| *c == 0));
            raster.fill(
                &flat_of(&wild),
                rule,
                Vec2::new(-1.0e20, 1.0e20),
                8,
                8,
                &mut got,
            );
            raster.fill(&flat_of(&wild), rule, Vec2::ZERO, 0, 9, &mut got);
            assert_eq!(got, Vec::<u8>::new());
        }
        raster.fill(
            &Flat::default(),
            FillRule::NonZero,
            Vec2::ZERO,
            4,
            4,
            &mut got,
        );
        assert!(got.iter().all(|c| *c == 0));
    }
}
