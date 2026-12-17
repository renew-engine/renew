//! Tessellated drawing: strokes with caps, joins and dashes; convex fills;
//! and the routing of every other fill to a coverage mask.
//!
//! Everything here works in physical pixels. A stroke becomes triangles
//! whose vertices carry `s`, the signed distance in pixels from the
//! stroke's centre line, and `end`, the distance to the nearest open end;
//! the fragment stage turns those into coverage, exactly even for strokes
//! thinner than a pixel. A convex polygon at least a pixel thick is a fan
//! with a one-pixel ramp along its outline. Anything else that is filled
//! — concave, with holes, self-crossing, thin, or with a corner sharper
//! than about sixty degrees — is rasterised to an exact coverage mask
//! (`raster.rs`) and kept (`mask.rs`), except a triangle or convex
//! quadrilateral, whose exact area the fragment stage takes. Stroke triangles are composited
//! once on the GPU (`cells.rs`), so a translucent stroke blends once
//! however it overlaps itself.

use renew_math::{Affine2, Color, Vec2};

use crate::affine::AffineExt;
use crate::canvas::{Canvas, ImageId, Prim, TextureRef, premultiply};
use crate::cells::Binner;
use crate::instance::KIND_GLYPH;
use crate::mask::{KeyHasher, MAX_MASK_PIXELS, MaskEntry, MaskKey};
use crate::paint::{BlendMode, Dash, FillRule, LineCap, LineJoin, Paint, Stroke};
use crate::path::{Flat, Path};
use crate::raster::Rasterizer;

/// "Far from any open end": keeps the end ramp saturated.
const FAR: f32 = 1.0e4;
/// The furthest a flattened curve may stray from the true one, in pixels.
const FLATTEN_TOLERANCE: f32 = 0.25;
/// The most dashes one stroke call lays down; a pattern finer than that
/// over what is visible is drawn solid.
const MAX_DASHES: u32 = 32_768;
/// A canvas is never taken to be larger than this, in physical pixels,
/// when deciding how much of a shape to rasterise.
const MAX_CANVAS: f32 = 16_384.0;
/// How far past the canvas's edges, in pixels, a mask keeps the shape it
/// holds.
const MASK_MARGIN: i64 = 128;

const TAG_PATH: u32 = 1;
const TAG_POINTS: u32 = 2;

/// One corner of a tessellated triangle, in physical pixels.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TriVertex {
    pub x: f32,
    pub y: f32,
    /// Signed distance from the strip's centre line, in pixels.
    pub s: f32,
    /// Distance to the nearest open end, in pixels (positive inside).
    pub end: f32,
}

/// One tessellated triangle.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tri {
    pub v: [TriVertex; 3],
}

fn vertex(p: Vec2, s: f32, end: f32) -> TriVertex {
    TriVertex {
        x: p.x,
        y: p.y,
        s,
        end,
    }
}

fn tri(out: &mut Vec<Tri>, a: TriVertex, b: TriVertex, c: TriVertex) {
    out.push(Tri { v: [a, b, c] });
}

fn sub(a: Vec2, b: Vec2) -> Vec2 {
    Vec2::new(a.x - b.x, a.y - b.y)
}

fn add_scaled(a: Vec2, b: Vec2, k: f32) -> Vec2 {
    Vec2::new(a.x + b.x * k, a.y + b.y * k)
}

fn cross(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

fn dot(a: Vec2, b: Vec2) -> f32 {
    a.x * b.x + a.y * b.y
}

/// The left normal of a direction: the direction turned a quarter turn
/// from +X towards +Y.
fn left(d: Vec2) -> Vec2 {
    Vec2::new(-d.y, d.x)
}

fn dist2(a: Vec2, b: Vec2) -> f32 {
    let d = sub(a, b);
    dot(d, d)
}

fn rotate(v: Vec2, angle: f32) -> Vec2 {
    let (s, c) = angle.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Whether the box `lo..hi` touches the rectangle `[x0, y0, x1, y1]`.
/// False for a box with a NaN in it.
fn touches(lo: Vec2, hi: Vec2, rect: [f32; 4]) -> bool {
    hi.x >= rect[0] && hi.y >= rect[1] && lo.x <= rect[2] && lo.y <= rect[3]
}

/// The points of one stroked vertex as its two neighbouring segments see
/// them: left and right, plus the end distance.
#[derive(Clone, Copy, Debug, Default)]
struct Station {
    l_in: Vec2,
    r_in: Vec2,
    e_in: f32,
    l_out: Vec2,
    r_out: Vec2,
    e_out: f32,
}

/// Reusable working storage for flattening, tessellation and rasterising.
#[derive(Debug, Default)]
pub(crate) struct Tessellator {
    pub flat: Flat,
    dashed: Flat,
    head: Vec<Vec2>,
    pub tris: Vec<Tri>,
    work: Vec<Vec2>,
    stations: Vec<Station>,
    inner: Vec<Vec2>,
    outer: Vec<Vec2>,
    pub cells: Binner,
    raster: Rasterizer,
    coverage: Vec<u8>,
}

/// The angle step that keeps a circle of radius `r` within a quarter
/// pixel of its chords.
fn arc_step(r: f32) -> f32 {
    let cosine = (1.0 - 0.25 / r.max(0.5)).max(-1.0).min(1.0);
    (2.0 * cosine.acos()).max(0.15).min(1.2)
}

/// A fan of triangles around `center`, from direction `from` turning by
/// `sweep` radians, reaching `e` pixels out.
fn fan(out: &mut Vec<Tri>, center: Vec2, from: Vec2, sweep: f32, e: f32, s: f32) {
    let wanted = (sweep.abs() / arc_step(e)).ceil();
    // NaN becomes one step; the count is held to 1..=64 before the cast.
    let steps = if wanted.is_nan() {
        1
    } else {
        wanted.max(1.0).min(64.0) as u32
    };
    let hub = vertex(center, 0.0, FAR);
    let mut last = add_scaled(center, from, e);
    for k in 1..=steps {
        let dir = rotate(from, sweep * k as f32 / steps as f32);
        let p = add_scaled(center, dir, e);
        tri(out, hub, vertex(last, s, FAR), vertex(p, s, FAR));
        last = p;
    }
}

/// Copy the finite points of `src` into `work`, dropping repeats, and
/// say whether what is left still closes.
fn clean_contour(src: &[Vec2], closed: bool, work: &mut Vec<Vec2>) -> bool {
    work.clear();
    for p in src {
        if p.is_finite() && work.last().is_none_or(|l| dist2(*l, *p) > 1e-8) {
            work.push(*p);
        }
    }
    if closed
        && work.len() > 1
        && let (Some(first), Some(last)) = (work.first(), work.last())
        && dist2(*first, *last) <= 1e-8
    {
        work.pop();
    }
    closed && work.len() >= 3
}

/// How a contour is stroked into triangles.
#[derive(Clone, Copy, Debug)]
struct StrokeShape {
    /// Half the stroke width, in pixels.
    half: f32,
    /// How far the triangles reach past the stroke's true edge: half a
    /// pixel when the fragment stage ramps coverage across it, zero when
    /// the triangles are the stroke's own outline.
    ramp: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    /// Only what touches this rectangle is emitted: x0, y0, x1, y1.
    visible: [f32; 4],
}

/// Stroke one polyline of finite points.
fn stroke_contour(
    src: &[Vec2],
    closed: bool,
    shape: &StrokeShape,
    work: &mut Vec<Vec2>,
    stations: &mut Vec<Station>,
    out: &mut Vec<Tri>,
) {
    let closed = clean_contour(src, closed, work);
    let h = shape.half;
    let e = h + shape.ramp;
    let mut cap = shape.cap;
    match work.len() {
        0 => return,
        1 => {
            let p = work[0];
            match cap {
                LineCap::Butt => return,
                LineCap::Round => {
                    fan(out, p, Vec2::new(1.0, 0.0), core::f32::consts::TAU, e, e);
                    return;
                }
                LineCap::Square => {
                    // A square is a butt-capped segment as long as it is wide.
                    work.clear();
                    work.push(Vec2::new(p.x - h, p.y));
                    work.push(Vec2::new(p.x + h, p.y));
                    cap = LineCap::Butt;
                }
            }
        }
        _ => {}
    }
    if !closed && work.len() == 2 {
        // Give each end its own segment, so each can carry its own end ramp.
        let (a, b) = (work[0], work[1]);
        work.insert(
            1,
            Vec2::new(f32::midpoint(a.x, b.x), f32::midpoint(a.y, b.y)),
        );
    }
    let n = work.len();
    let direction = |from: usize, to: usize| -> (Vec2, f32) {
        let d = sub(work[to], work[from]);
        let len = dot(d, d).sqrt().max(1e-6);
        (Vec2::new(d.x / len, d.y / len), len)
    };
    let reach = e * shape.miter_limit.max(1.5) + 1.0;
    let near = |p: Vec2| {
        touches(
            Vec2::new(p.x - reach, p.y - reach),
            Vec2::new(p.x + reach, p.y + reach),
            shape.visible,
        )
    };

    stations.clear();
    stations.resize(n, Station::default());
    let ext = (if cap == LineCap::Square { h } else { 0.0 }) + shape.ramp;
    for i in 0..n {
        let v = work[i];
        let has_prev = closed || i > 0;
        let has_next = closed || i + 1 < n;
        let seen = near(v);
        let mut st = Station {
            e_in: FAR,
            e_out: FAR,
            ..Station::default()
        };
        if has_prev && has_next {
            let (d0, len0) = direction((i + n - 1) % n, i);
            let (d1, len1) = direction(i, (i + 1) % n);
            let n0 = left(d0);
            let n1 = left(d1);
            let turn = cross(d0, d1);
            let along = dot(d0, d1);
            if turn.abs() < 1e-5 && along > 0.0 {
                st.l_in = add_scaled(v, n0, e);
                st.r_in = add_scaled(v, n0, -e);
                st.l_out = st.l_in;
                st.r_out = st.r_in;
            } else {
                // The outer side of the turn: -1 when the path turns
                // towards its left normal.
                let side = if turn >= 0.0 { -1.0 } else { 1.0 };
                let cos_half = f32::midpoint(1.0, along).max(0.0).sqrt();
                // From the vertex towards the inside of the turn, along
                // the bisector. Two formulas for the same direction, each
                // used where it is well conditioned.
                let towards_inside = if along >= 0.0 {
                    let m = Vec2::new(n0.x + n1.x, n0.y + n1.y).normalize_or_zero();
                    Vec2::new(-side * m.x, -side * m.y)
                } else {
                    sub(d1, d0).normalize_or_zero()
                };
                let a = add_scaled(v, n0, side * e);
                let b = add_scaled(v, n1, side * e);
                // The two inner edges meet at a shared corner while the
                // segments are long enough to reach it. On a turn too
                // sharp or too short for that (a reversal in the limit)
                // each segment keeps its own square end instead.
                let tan_half = (1.0 - cos_half * cos_half).max(0.0).sqrt() / cos_half.max(1e-6);
                let shares = cos_half > 1e-3 && e * tan_half <= len0.min(len1);
                let (inner_in, inner_out) = if shares {
                    let corner = add_scaled(v, towards_inside, e / cos_half);
                    (corner, corner)
                } else {
                    (add_scaled(v, n0, -side * e), add_scaled(v, n1, -side * e))
                };
                if side < 0.0 {
                    st.l_in = inner_in;
                    st.l_out = inner_out;
                    st.r_in = a;
                    st.r_out = b;
                } else {
                    st.r_in = inner_in;
                    st.r_out = inner_out;
                    st.l_in = a;
                    st.l_out = b;
                }
                if seen {
                    let s = side * e;
                    let hub = vertex(v, 0.0, FAR);
                    if shares {
                        // Each segment ends on the slant from the shared
                        // corner to its outer corner; these two carry its
                        // distance on to the vertex.
                        let corner = vertex(inner_in, -s, FAR);
                        tri(out, corner, vertex(a, s, FAR), hub);
                        tri(out, corner, hub, vertex(b, s, FAR));
                    }
                    let miter = shape.join == LineJoin::Miter
                        && cos_half > 1e-3
                        && 1.0 / cos_half <= shape.miter_limit.max(1.0);
                    if miter {
                        let tip = add_scaled(v, towards_inside, -e / cos_half);
                        tri(out, hub, vertex(a, s, FAR), vertex(tip, s, FAR));
                        tri(out, hub, vertex(tip, s, FAR), vertex(b, s, FAR));
                    } else if shape.join == LineJoin::Round {
                        let sweep = if turn.abs() < 1e-5 {
                            // A full reversal: go round the far side.
                            -side * core::f32::consts::PI
                        } else {
                            turn.atan2(along)
                        };
                        fan(out, v, Vec2::new(n0.x * side, n0.y * side), sweep, e, s);
                    } else {
                        tri(out, hub, vertex(a, s, FAR), vertex(b, s, FAR));
                    }
                }
            }
        } else if has_next {
            let (d, _) = direction(i, i + 1);
            let nrm = left(d);
            if cap == LineCap::Round {
                st.l_out = add_scaled(v, nrm, e);
                st.r_out = add_scaled(v, nrm, -e);
                if seen {
                    fan(out, v, nrm, core::f32::consts::PI, e, e);
                }
            } else {
                let base = add_scaled(v, d, -ext);
                st.l_out = add_scaled(base, nrm, e);
                st.r_out = add_scaled(base, nrm, -e);
                st.e_out = -shape.ramp;
            }
        } else if has_prev {
            let (d, _) = direction(i - 1, i);
            let nrm = left(d);
            if cap == LineCap::Round {
                st.l_in = add_scaled(v, nrm, e);
                st.r_in = add_scaled(v, nrm, -e);
                if seen {
                    fan(out, v, nrm, -core::f32::consts::PI, e, e);
                }
            } else {
                let base = add_scaled(v, d, ext);
                st.l_in = add_scaled(base, nrm, e);
                st.r_in = add_scaled(base, nrm, -e);
                st.e_in = -shape.ramp;
            }
        }
        stations[i] = st;
    }
    if !closed && cap != LineCap::Round && n >= 3 {
        let (_, first) = direction(0, 1);
        let (_, last) = direction(n - 2, n - 1);
        stations[1].e_in = first + ext - shape.ramp;
        stations[n - 2].e_out = last + ext - shape.ramp;
    }

    // The distance from the centre line is linear across a segment, so
    // two triangles carry it exactly.
    let segments = if closed { n } else { n - 1 };
    for i in 0..segments {
        let j = (i + 1) % n;
        let (p, q) = (work[i], work[j]);
        if !touches(
            Vec2::new(p.x.min(q.x) - reach, p.y.min(q.y) - reach),
            Vec2::new(p.x.max(q.x) + reach, p.y.max(q.y) + reach),
            shape.visible,
        ) {
            continue;
        }
        let a = stations[i];
        let b = stations[j];
        let ls = vertex(a.l_out, e, a.e_out);
        let rs = vertex(a.r_out, -e, a.e_out);
        let le = vertex(b.l_in, e, b.e_in);
        let re = vertex(b.r_in, -e, b.e_in);
        tri(out, ls, le, re);
        tri(out, ls, re, rs);
    }
}

/// Where a dash pattern stands: which entry, how much of it is left, and
/// whether that entry is a dash or a gap.
#[derive(Clone, Copy, Debug)]
struct DashPhase {
    index: usize,
    remaining: f32,
    on: bool,
}

/// A dash pattern in pixels.
struct DashWalk<'a> {
    pattern: &'a [f32],
    scale: f32,
    period: f32,
}

impl DashWalk<'_> {
    fn length(&self, index: usize) -> f32 {
        self.pattern[index % self.pattern.len()] * self.scale
    }

    fn start(&self, offset: f32) -> DashPhase {
        let mut phase = DashPhase {
            index: 0,
            remaining: self.length(0),
            on: true,
        };
        self.advance(&mut phase, offset.rem_euclid(self.period));
        phase
    }

    /// Move `distance` pixels along without drawing.
    fn advance(&self, phase: &mut DashPhase, distance: f32) {
        // Whole periods change nothing; what is left is under one period,
        // so at most two passes over the pattern finish it.
        let mut left = distance % self.period;
        if left.is_nan() || left < 0.0 {
            return;
        }
        for _ in 0..=self.pattern.len() * 2 + 1 {
            if left < phase.remaining {
                phase.remaining -= left;
                return;
            }
            left -= phase.remaining;
            phase.index += 1;
            phase.remaining = self.length(phase.index);
            phase.on = !phase.on;
        }
    }
}

/// The part of the segment `a`-`b` inside `rect`, as two parameters in
/// `0..=1`, or `None` when it misses.
fn clip_segment(a: Vec2, b: Vec2, rect: [f32; 4]) -> Option<(f32, f32)> {
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    let d = sub(b, a);
    for (delta, start, low, high) in [(d.x, a.x, rect[0], rect[2]), (d.y, a.y, rect[1], rect[3])] {
        if delta.abs() < 1e-12 {
            if start < low || start > high {
                return None;
            }
        } else {
            let (mut near, mut far) = ((low - start) / delta, (high - start) / delta);
            if near > far {
                core::mem::swap(&mut near, &mut far);
            }
            t0 = t0.max(near);
            t1 = t1.min(far);
        }
    }
    // False for NaN as well.
    (t0 <= t1).then_some((t0, t1))
}

/// Where the dashes of one contour are written: straight into the output,
/// or — for the first dash of a closed contour — held back so that the
/// last dash can run into it through the start point.
struct DashOut<'a> {
    out: &'a mut Flat,
    head: &'a mut Vec<Vec2>,
    heading: bool,
    open: bool,
}

impl DashOut<'_> {
    fn drawing(&self) -> bool {
        self.heading || self.open
    }

    fn start(&mut self, p: Vec2) {
        self.out.begin();
        self.out.points.push(p);
        self.open = true;
    }

    fn push(&mut self, p: Vec2) {
        if self.heading {
            self.head.push(p);
        } else if self.open {
            self.out.points.push(p);
        }
    }

    fn close(&mut self) {
        if self.heading {
            self.heading = false;
        } else if self.open {
            self.out.end(false);
            self.open = false;
        }
    }
}

/// Cut every contour of `src` into the dashes of a pattern scaled to
/// pixels, keeping only what touches `visible`. Returns false when the
/// stroke should be drawn solid instead: no usable pattern, or more
/// dashes on screen than [`MAX_DASHES`].
///
/// Bounded for any input: points that are not finite are dropped, parts
/// of a contour outside `visible` are stepped over by arithmetic, and the
/// number of dashes laid down is counted.
fn dash_contours(
    src: &Flat,
    dash: &Dash,
    scale: f32,
    visible: [f32; 4],
    work: &mut Vec<Vec2>,
    head: &mut Vec<Vec2>,
    out: &mut Flat,
) -> bool {
    out.clear();
    let pattern = dash.pattern();
    let period = dash.period() * scale;
    // Written so that a NaN fails it.
    if pattern.is_empty() || !(period > 1e-3 && period.is_finite()) {
        return false;
    }
    let walk = DashWalk {
        pattern,
        scale,
        period,
    };
    let offset = if dash.offset.is_finite() {
        dash.offset * scale
    } else {
        0.0
    };
    let mut budget = MAX_DASHES;
    for contour in &src.contours {
        let closed = clean_contour(src.points_of(contour), contour.closed, work);
        if work.is_empty() {
            continue;
        }
        let count = if closed { work.len() } else { work.len() - 1 };
        let mut phase = walk.start(offset);
        let wraps = closed && phase.on;
        head.clear();
        let mut pen = DashOut {
            out: &mut *out,
            head: &mut *head,
            heading: wraps,
            open: false,
        };
        if wraps {
            pen.head.push(work[0]);
        }
        for i in 0..count {
            let a = work[i];
            let b = work[(i + 1) % work.len()];
            let len = dist2(a, b).sqrt();
            if !(len > 1e-6 && len.is_finite()) {
                continue;
            }
            let at = |d: f32| add_scaled(a, sub(b, a), d / len);
            let Some((t0, t1)) = clip_segment(a, b, visible) else {
                // Off screen: a dash in progress stops and the pattern
                // moves on by arithmetic.
                pen.close();
                walk.advance(&mut phase, len);
                continue;
            };
            let (from, to) = (t0 * len, t1 * len);
            if from > 0.0 {
                pen.close();
                walk.advance(&mut phase, from);
            }
            if phase.on && !pen.drawing() {
                pen.start(at(from));
            }
            let mut pos = from;
            while to - pos > phase.remaining {
                if budget == 0 {
                    return false;
                }
                budget -= 1;
                pos += phase.remaining;
                let p = at(pos);
                if phase.on {
                    pen.push(p);
                    pen.close();
                } else {
                    pen.start(p);
                }
                phase.on = !phase.on;
                phase.index += 1;
                phase.remaining = walk.length(phase.index);
            }
            phase.remaining -= to - pos;
            if phase.on {
                pen.push(at(to));
            }
            if to < len {
                pen.close();
                walk.advance(&mut phase, len - to);
            }
        }
        let (heading, open) = (pen.heading, pen.open);
        if wraps && heading {
            // The first dash never ended: the whole outline is one dash.
            if phase.on && head.len() > 3 {
                out.begin();
                out.points.extend_from_slice(&head[..head.len() - 1]);
                out.end(true);
            } else if head.len() > 1 {
                out.begin();
                out.points.extend_from_slice(head);
                out.end(false);
            }
            continue;
        }
        // A dash still running when the outline closes runs on into the
        // held-back first dash through the start point.
        let joins = wraps
            && open
            && phase.on
            && head.len() > 1
            && out
                .points
                .last()
                .is_some_and(|last| dist2(*last, head[0]) < 1e-6);
        if joins {
            out.points.extend(head.iter().skip(1));
            out.end(false);
        } else {
            if open {
                out.end(false);
            }
            if wraps && head.len() > 1 {
                out.begin();
                out.points.extend_from_slice(head);
                out.end(false);
            }
        }
    }
    true
}

/// Triangulate a convex outline at least a pixel thick, with no corner
/// sharper than sixty degrees, as a fan with a one-pixel coverage ramp
/// straddling its edges. False (and nothing emitted) when `points` are
/// not such an outline.
fn convex_fill(
    points: &mut [Vec2],
    inner: &mut Vec<Vec2>,
    outer: &mut Vec<Vec2>,
    out: &mut Vec<Tri>,
) -> bool {
    let n = points.len();
    if n < 3 {
        return false;
    }
    let mut area = 0.0;
    for i in 0..n {
        area += cross(points[i], points[(i + 1) % n]);
    }
    if !(area.abs() > 1e-6) {
        return false;
    }
    if area < 0.0 {
        points.reverse();
    }
    // Convex: every turn is to the left and together they make one turn.
    let mut total = 0.0f32;
    for i in 0..n {
        let d0 = sub(points[i], points[(i + n - 1) % n]);
        let d1 = sub(points[(i + 1) % n], points[i]);
        let turn = cross(d0, d1);
        if turn < -1e-4 * (dot(d0, d0) * dot(d1, d1)).sqrt() {
            return false;
        }
        total += turn.atan2(dot(d0, d1));
    }
    if (total - core::f32::consts::TAU).abs() > 0.05 {
        return false;
    }
    inner.clear();
    outer.clear();
    for i in 0..n {
        let p = points[i];
        let d0 = sub(p, points[(i + n - 1) % n]).normalize_or_zero();
        let d1 = sub(points[(i + 1) % n], p).normalize_or_zero();
        let (n0, n1) = (left(d0), left(d1));
        // A ramp along each edge is right away from the corners and a
        // fair account of a blunt one; the tip of a corner sharper than
        // sixty degrees it would draw several times too heavy, so such an
        // outline is rasterised instead.
        let spread = 1.0 + dot(n0, n1);
        if !(spread >= 0.49) {
            return false;
        }
        let k = 0.5 / spread;
        let m = Vec2::new((n0.x + n1.x) * k, (n0.y + n1.y) * k);
        inner.push(Vec2::new(p.x + m.x, p.y + m.y));
        outer.push(Vec2::new(p.x - m.x, p.y - m.y));
    }
    // Thick enough: moved in by half a pixel, every edge still runs the
    // way it did.
    for i in 0..n {
        let j = (i + 1) % n;
        if dot(sub(inner[j], inner[i]), sub(points[j], points[i])) <= 0.0 {
            return false;
        }
    }
    for i in 1..n - 1 {
        tri(
            out,
            vertex(inner[0], 0.0, FAR),
            vertex(inner[i], 0.0, FAR),
            vertex(inner[i + 1], 0.0, FAR),
        );
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let a = vertex(inner[i], 0.0, FAR);
        let b = vertex(inner[j], 0.0, FAR);
        let c = vertex(outer[j], 1.0, FAR);
        let d = vertex(outer[i], 1.0, FAR);
        tri(out, a, b, c);
        tri(out, a, c, d);
    }
    true
}

/// Whether `points` (three or four, finite) turn the same way at every
/// corner with some area: a convex polygon the fragment stage can cover
/// exactly.
fn strictly_convex(points: &[Vec2]) -> bool {
    let n = points.len();
    let mut sign = 0.0f32;
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        let c = points[(i + 2) % n];
        let turn = cross(sub(b, a), sub(c, b));
        if !(turn != 0.0 && turn.is_finite()) {
            return false;
        }
        if sign != 0.0 && turn.signum() != sign {
            return false;
        }
        sign = turn.signum();
    }
    true
}

/// One vertex of a caller-supplied triangle mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshVertex {
    /// Position in the current transform.
    pub position: Vec2,
    /// Texture coordinate, used when the mesh is drawn with an image.
    pub uv: Vec2,
    /// Colour at this vertex (linear, straight alpha), interpolated
    /// across the triangle.
    pub color: Color,
}

impl MeshVertex {
    /// A vertex at `position` of `color`, with a zero texture coordinate.
    #[must_use]
    pub const fn new(position: Vec2, color: Color) -> Self {
        Self {
            position,
            uv: Vec2::ZERO,
            color,
        }
    }
}

/// Whether drawing `paint` twice over itself would look the same as
/// drawing it once: fully opaque, composited source-over.
fn covers_fully(paint: &Paint, opacity: f32, blend: BlendMode) -> bool {
    if !matches!(blend, BlendMode::Alpha | BlendMode::Premultiplied) || opacity < 0.999 {
        return false;
    }
    let solid = |c: &Color| c.a >= 0.999;
    match paint {
        Paint::Solid(c) => solid(c),
        Paint::Linear(g) => g.stops.as_slice().iter().all(|s| solid(&s.color)),
        Paint::Radial(g) => g.stops.as_slice().iter().all(|s| solid(&s.color)),
        Paint::Sweep(g) => g.stops.as_slice().iter().all(|s| solid(&s.color)),
    }
}

/// The bounding box of the finite points of `flat`.
fn finite_bounds(flat: &Flat) -> Option<(Vec2, Vec2)> {
    let mut bounds: Option<(Vec2, Vec2)> = None;
    for p in &flat.points {
        if p.is_finite() {
            bounds = Some(match bounds {
                Some((lo, hi)) => (lo.min(*p), hi.max(*p)),
                None => (*p, *p),
            });
        }
    }
    bounds
}

impl Canvas {
    /// The clip rectangle grown by `reach`, in physical pixels.
    fn visible_rect(&self, reach: f32) -> [f32; 4] {
        let c = self.clip_px();
        [c[0] - reach, c[1] - reach, c[2] + reach, c[3] + reach]
    }

    /// Start a mask key for something drawn under the current transform:
    /// the transform's linear part and the fraction of a pixel it is
    /// translated by, in quarter pixels. Returns the key, the whole-pixel
    /// part of the translation, and the shift (under an eighth of a pixel
    /// each way) that moves the exact translation onto the quarter the
    /// mask is made at; `None` when the transform is not finite.
    ///
    /// Quarter pixels: a shape moving smoothly is rasterised at most
    /// sixteen times, and is drawn within an eighth of a pixel of where
    /// it is.
    pub(crate) fn mask_key(&self, mut hasher: KeyHasher) -> Option<(MaskKey, [i32; 2], Vec2)> {
        let m = self.device_transform().m();
        if m.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let quarter = |v: f32| (v * 4.0).round() * 0.25;
        let (qx, qy) = (quarter(m[4]), quarter(m[5]));
        let whole = [qx.floor(), qy.floor()];
        if whole[0].abs() > 1.0e9 || whole[1].abs() > 1.0e9 {
            return None;
        }
        for value in &m[..4] {
            hasher.f32(*value);
        }
        hasher.f32(qx - whole[0]);
        hasher.f32(qy - whole[1]);
        Some((
            hasher.finish(),
            [whole[0] as i32, whole[1] as i32],
            Vec2::new(qx - m[4], qy - m[5]),
        ))
    }

    /// The canvas in whole physical pixels, as far as masks are concerned.
    fn mask_limit(&self) -> [i64; 2] {
        let size = self.physical_size();
        [
            size.x.max(0.0).min(MAX_CANVAS).ceil() as i64,
            size.y.max(0.0).min(MAX_CANVAS).ceil() as i64,
        ]
    }

    /// Draw a cached mask, if `key` has one that holds every pixel of the
    /// shape that lands on the canvas at this translation. True when the
    /// draw is done (also when none of it lands on the canvas).
    fn draw_cached_mask(&mut self, key: MaskKey, whole: [i32; 2], paint: &Paint) -> bool {
        let Some(entry) = self.masks.find(key) else {
            return false;
        };
        let limit = self.mask_limit();
        let (wx, wy) = (i64::from(whole[0]), i64::from(whole[1]));
        let full = entry.full.map(i64::from);
        let need = [
            full[0].max(-wx),
            full[1].max(-wy),
            full[2].min(limit[0] - wx),
            full[3].min(limit[1] - wy),
        ];
        if need[2] <= need[0] || need[3] <= need[1] {
            self.count_culled();
            return true;
        }
        let have = [
            i64::from(entry.origin[0]),
            i64::from(entry.origin[1]),
            i64::from(entry.origin[0]) + i64::from(entry.size[0]),
            i64::from(entry.origin[1]) + i64::from(entry.size[1]),
        ];
        if need[0] < have[0] || need[1] < have[1] || need[2] > have[2] || need[3] > have[3] {
            return false;
        }
        self.draw_mask(&entry, whole, paint);
        true
    }

    fn draw_mask(&mut self, entry: &MaskEntry, whole: [i32; 2], paint: &Paint) {
        let x0 = (whole[0] + entry.origin[0]) as f32;
        let y0 = (whole[1] + entry.origin[1]) as f32;
        // Texels per pixel: one, unless the mask was too large to keep at
        // full size.
        let sx = entry.texels[0] as f32 / entry.size[0].max(1) as f32;
        let sy = entry.texels[1] as f32 / entry.size[1].max(1) as f32;
        for index in 0..self.masks.tile_count(entry) {
            let Some(tile) = self.masks.tile(entry, index) else {
                continue;
            };
            let left = x0 + tile.offset[0] as f32 / sx;
            let top = y0 + tile.offset[1] as f32 / sy;
            let mut prim = Prim::new(
                KIND_GLYPH,
                [
                    left,
                    top,
                    left + tile.rect[2] as f32 / sx,
                    top + tile.rect[3] as f32 / sy,
                ],
            );
            prim.texture = TextureRef::PathMask(tile.page);
            prim.uv = [
                tile.rect[0] as f32,
                tile.rect[1] as f32,
                (tile.rect[0] + tile.rect[2]) as f32,
                (tile.rect[1] + tile.rect[3]) as f32,
            ];
            self.push_device(&prim, paint);
        }
    }

    /// Rasterise the contours in `flat` (physical pixels) into a mask,
    /// keep it under `key`, and draw it. `reach` is how far the drawn
    /// shape extends beyond the contours' points.
    #[expect(
        clippy::too_many_arguments,
        reason = "one private funnel for every masked draw"
    )]
    fn rasterize_mask(
        &mut self,
        raster: &mut Rasterizer,
        coverage: &mut Vec<u8>,
        flat: &mut Flat,
        rule: FillRule,
        key: MaskKey,
        whole: [i32; 2],
        paint: &Paint,
    ) {
        let Some((lo, hi)) = finite_bounds(flat) else {
            return;
        };
        if !self.visible(lo, hi) {
            self.count_culled();
            return;
        }
        // The pixels the shape touches, cut to the canvas grown by a
        // margin, so that a shape overhanging an edge keeps its mask while
        // it moves by whole pixels within the margin.
        let limit = self.mask_limit();
        let to_i64 = |v: f32| v.max(-1.0e12).min(1.0e12) as i64;
        let (wx, wy) = (i64::from(whole[0]), i64::from(whole[1]));
        let shape = [
            to_i64(lo.x.floor()),
            to_i64(lo.y.floor()),
            to_i64(hi.x.ceil()),
            to_i64(hi.y.ceil()),
        ];
        let x0 = shape[0].max(-MASK_MARGIN);
        let y0 = shape[1].max(-MASK_MARGIN);
        let x1 = shape[2].min(limit[0] + MASK_MARGIN);
        let y1 = shape[3].min(limit[1] + MASK_MARGIN);
        if !(x1 > x0 && y1 > y0) {
            return;
        }
        // The whole shape, relative to the translation, held where an i32
        // keeps it.
        let held = |v: i64| v.max(-(1 << 30)).min(1 << 30) as i32;
        let full = [
            held(shape[0] - wx),
            held(shape[1] - wy),
            held(shape[2] - wx),
            held(shape[3] - wy),
        ];
        let (width, height) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let (x0, y0) = (x0 as f32, y0 as f32);
        // A mask too large to keep is rasterised smaller and stretched;
        // so is one the atlas has no room for at full size this frame
        // (every page holds masks already drawn in it), at a half, a
        // quarter, then an eighth of the resolution, good for this frame
        // only: drawn softer rather than left out.
        let pixels = u64::from(width) * u64::from(height);
        let mut shrink = if pixels > MAX_MASK_PIXELS {
            (MAX_MASK_PIXELS as f32 / pixels as f32).sqrt()
        } else {
            1.0
        };
        let mut degraded = false;
        // What the points are scaled by now: one while in pixels.
        let mut current = 1.0f32;
        for _ in 0..4 {
            let (tw, th) = if shrink < 1.0 {
                (
                    ((width as f32 * shrink).ceil() as u32).max(1),
                    ((height as f32 * shrink).ceil() as u32).max(1),
                )
            } else {
                (width, height)
            };
            let origin = if shrink < 1.0 {
                // Into the reduced mask's own texels.
                if current == 1.0 {
                    for p in &mut flat.points {
                        *p = Vec2::new((p.x - x0) * shrink, (p.y - y0) * shrink);
                    }
                } else {
                    let k = shrink / current;
                    for p in &mut flat.points {
                        *p = Vec2::new(p.x * k, p.y * k);
                    }
                }
                current = shrink;
                Vec2::ZERO
            } else {
                Vec2::new(x0, y0)
            };
            raster.fill(flat, rule, origin, tw, th, coverage);
            self.count_mask();
            let entry = self.masks.insert(
                key,
                [x0 as i32 - whole[0], y0 as i32 - whole[1]],
                [width, height],
                [tw, th],
                full,
                degraded,
                coverage,
            );
            if let Some(entry) = entry {
                if degraded {
                    self.count_degraded_fill();
                }
                self.draw_mask(&entry, whole, paint);
                return;
            }
            degraded = true;
            shrink *= 0.5;
        }
        self.count_dropped_fill();
    }

    /// Fill what `flatten` puts into the tessellator, found again later
    /// under `hasher`'s key.
    fn fill_keyed(
        &mut self,
        mut hasher: KeyHasher,
        rule: FillRule,
        paint: &Paint,
        flatten: impl FnOnce(&Affine2, &mut Flat),
    ) {
        if self.current_opacity() <= 0.0 {
            return;
        }
        hasher.u32(match rule {
            FillRule::NonZero => 0,
            FillRule::EvenOdd => 1,
        });
        let Some((key, whole, shift)) = self.mask_key(hasher) else {
            return;
        };
        if self.draw_cached_mask(key, whole, paint) {
            return;
        }
        let mut tess = core::mem::take(&mut self.tess);
        tess.flat.clear();
        flatten(&self.device_transform(), &mut tess.flat);
        // One convex contour at least a pixel thick needs no mask: a fan
        // with a ramp along its outline is exact.
        let mut done = false;
        if tess.flat.contours.len() == 1 && clean_contour(&tess.flat.points, true, &mut tess.work) {
            tess.tris.clear();
            if convex_fill(
                &mut tess.work,
                &mut tess.inner,
                &mut tess.outer,
                &mut tess.tris,
            ) {
                done = true;
                if let Some((lo, hi)) = finite_bounds(&tess.flat) {
                    if self.visible(
                        Vec2::new(lo.x - 1.0, lo.y - 1.0),
                        Vec2::new(hi.x + 1.0, hi.y + 1.0),
                    ) {
                        self.push_device_triangles(&tess.tris, 0.5, paint);
                    } else {
                        self.count_culled();
                    }
                }
            }
        }
        // A triangle (whose corners are always too sharp for the fan's
        // ramp) or a convex quadrilateral the fan refused: exact area in
        // the fragment stage, no mask.
        if !done
            && tess.flat.contours.len() == 1
            && (3..=4).contains(&tess.work.len())
            && strictly_convex(&tess.work)
        {
            done = true;
            self.push_convex(&tess.work, paint);
        }
        if !done {
            let Tessellator {
                raster,
                coverage,
                flat,
                ..
            } = &mut tess;
            // Made at the quarter pixel the key names.
            for p in &mut flat.points {
                *p = Vec2::new(p.x + shift.x, p.y + shift.y);
            }
            self.rasterize_mask(raster, coverage, flat, rule, key, whole, paint);
        }
        self.tess = tess;
    }

    fn stroke_flat(&mut self, mut tess: Tessellator, stroke: &Stroke, paint: &Paint) {
        let scale = self.device_transform().mean_scale();
        let half = stroke.width * scale * 0.5;
        // Written so that NaN fails it.
        if !(half > 0.0 && half.is_finite()) || self.current_opacity() <= 0.0 {
            self.tess = tess;
            return;
        }
        let miter = if stroke.miter_limit.is_finite() {
            stroke.miter_limit
        } else {
            4.0
        };
        let reach = half * miter.max(1.5) + 2.0;
        let Some((lo, hi)) = finite_bounds(&tess.flat) else {
            self.tess = tess;
            return;
        };
        if !self.visible(
            Vec2::new(lo.x - reach, lo.y - reach),
            Vec2::new(hi.x + reach, hi.y + reach),
        ) {
            self.count_culled();
            self.tess = tess;
            return;
        }
        let visible = self.visible_rect(reach);
        let shape = StrokeShape {
            half,
            ramp: 0.5,
            cap: stroke.cap,
            join: stroke.join,
            miter_limit: miter,
            visible,
        };
        tess.tris.clear();
        let dashed = stroke.dash.as_ref().is_some_and(|dash| {
            dash_contours(
                &tess.flat,
                dash,
                scale,
                visible,
                &mut tess.work,
                &mut tess.head,
                &mut tess.dashed,
            )
        });
        let source = if dashed { &tess.dashed } else { &tess.flat };
        for contour in &source.contours {
            stroke_contour(
                source.points_of(contour),
                contour.closed && !dashed,
                &shape,
                &mut tess.work,
                &mut tess.stations,
                &mut tess.tris,
            );
        }
        // Composited once on the GPU, however the stroke overlaps itself;
        // a stroke too dense for that is drawn as plain triangles, which
        // only shows where it is translucent.
        let Tessellator { tris, cells, .. } = &mut tess;
        if !self.push_stroke_cells(tris, half, paint, cells) {
            if !covers_fully(paint, self.current_opacity(), self.current_blend()) {
                self.count_dense_stroke();
            }
            self.push_device_triangles(tris, half, paint);
        }
        self.tess = tess;
    }

    fn flatten_points(&mut self, points: &[Vec2], closed: bool) -> Tessellator {
        let mut tess = core::mem::take(&mut self.tess);
        let xform = self.device_transform();
        tess.flat.clear();
        tess.flat.begin();
        tess.flat
            .points
            .extend(points.iter().map(|p| xform.transform_point(*p)));
        tess.flat.end(closed);
        tess
    }

    pub(crate) fn stroke_points(
        &mut self,
        points: &[Vec2],
        closed: bool,
        stroke: &Stroke,
        paint: &Paint,
    ) {
        let tess = self.flatten_points(points, closed);
        self.stroke_flat(tess, stroke, paint);
    }

    /// Stroke a polyline through `points`, optionally closing it, with
    /// caps, joins and dashes.
    ///
    /// Points that are not finite are left out. A stroke whose paint is
    /// not opaque is composited once, however it overlaps itself.
    pub fn polyline(
        &mut self,
        points: &[Vec2],
        closed: bool,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.stroke_points(points, closed, &stroke.into(), &paint.into());
    }

    /// Stroke a path's outline.
    pub fn stroke_path(&mut self, path: &Path, stroke: impl Into<Stroke>, paint: impl Into<Paint>) {
        let mut tess = core::mem::take(&mut self.tess);
        tess.flat.clear();
        path.flatten(&self.device_transform(), FLATTEN_TOLERANCE, &mut tess.flat);
        self.stroke_flat(tess, &stroke.into(), &paint.into());
    }

    /// Stroke one cubic Bézier from `from` through the controls `c1` and
    /// `c2` to `to`: links between nodes, flight paths, swooshes.
    pub fn stroke_bezier(
        &mut self,
        from: Vec2,
        c1: Vec2,
        c2: Vec2,
        to: Vec2,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        let mut path = core::mem::take(&mut self.scratch_path);
        path.clear();
        path.move_to(from).cubic_to(c1, c2, to);
        self.stroke_path(&path, stroke, paint);
        self.scratch_path = path;
    }

    /// An arrow from `from` to `to`: a stroked shaft and a filled head
    /// `head` long and three quarters as wide, its tip exactly at `to`.
    pub fn arrow(
        &mut self,
        from: Vec2,
        to: Vec2,
        stroke: impl Into<Stroke>,
        head: f32,
        paint: impl Into<Paint>,
    ) {
        let stroke = stroke.into();
        let paint = paint.into();
        let d = sub(to, from);
        let len = dot(d, d).sqrt();
        if !(len > 1e-6 && len.is_finite()) {
            return;
        }
        let dir = Vec2::new(d.x / len, d.y / len);
        let head = if head.is_nan() {
            0.0
        } else {
            head.max(0.0).min(len)
        };
        let neck = add_scaled(to, dir, -head);
        // The shaft stops inside the head so its cap never pokes through.
        self.line(from, add_scaled(to, dir, -head * 0.5), stroke, paint);
        let side = left(dir);
        self.fill_triangle(
            to,
            add_scaled(neck, side, head * 0.375),
            add_scaled(neck, side, -head * 0.375),
            paint,
        );
    }

    /// Fill a path under `rule`. Contours may nest as holes, overlap,
    /// touch, and cross themselves or each other; open sub-paths are
    /// closed. Points that are not finite are left out of their contour.
    ///
    /// The fill is exact area coverage, rasterised once and kept: drawing
    /// the same path again under the same transform (or one moved by
    /// whole pixels) costs one instance.
    pub fn fill_path(&mut self, path: &Path, rule: FillRule, paint: impl Into<Paint>) {
        let mut hasher = KeyHasher::new(TAG_PATH);
        path.hash_into(&mut hasher);
        self.fill_keyed(hasher, rule, &paint.into(), |xform, flat| {
            path.flatten(xform, FLATTEN_TOLERANCE, flat);
        });
    }

    /// Fill a triangle.
    pub fn fill_triangle(&mut self, a: Vec2, b: Vec2, c: Vec2, paint: impl Into<Paint>) {
        self.fill_convex_polygon(&[a, b, c], paint);
    }

    /// Stroke a triangle's outline.
    pub fn stroke_triangle(
        &mut self,
        a: Vec2,
        b: Vec2,
        c: Vec2,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.stroke_points(&[a, b, c], true, &stroke.into(), &paint.into());
    }

    /// Fill a polygon given in either winding. A convex one at least a
    /// pixel thick with no corner sharper than about sixty degrees is
    /// drawn as triangles with a coverage ramp; a triangle or another
    /// convex quadrilateral is one instance covered by exact area in the
    /// fragment stage; any other (concave, self-crossing, or sharp or thin
    /// with five corners or more) is filled under the non-zero rule like
    /// a path, through a cached coverage mask.
    pub fn fill_convex_polygon(&mut self, points: &[Vec2], paint: impl Into<Paint>) {
        let mut hasher = KeyHasher::new(TAG_POINTS);
        for p in points {
            hasher.f32(p.x);
            hasher.f32(p.y);
        }
        self.fill_keyed(hasher, FillRule::NonZero, &paint.into(), |xform, flat| {
            flat.begin();
            flat.points
                .extend(points.iter().map(|p| xform.transform_point(*p)));
            flat.end(true);
        });
    }

    /// Stroke a closed polygon's outline.
    pub fn stroke_polygon(
        &mut self,
        points: &[Vec2],
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.stroke_points(points, true, &stroke.into(), &paint.into());
    }

    /// Draw vertex-coloured triangles, optionally textured by `image`.
    ///
    /// `indices` are taken in threes; a triple naming a vertex that does
    /// not exist is skipped. Mesh edges are not anti-aliased. A mesh
    /// wholly outside the clip records nothing.
    pub fn mesh(&mut self, vertices: &[MeshVertex], indices: &[u32], image: Option<ImageId>) {
        if vertices.is_empty() || indices.len() < 3 || self.current_opacity() <= 0.0 {
            return;
        }
        let xform = self.device_transform();
        let mut bounds: Option<(Vec2, Vec2)> = None;
        for v in vertices {
            let p = xform.transform_point(v.position);
            if p.is_finite() {
                bounds = Some(match bounds {
                    Some((lo, hi)) => (lo.min(p), hi.max(p)),
                    None => (p, p),
                });
            }
        }
        let Some((lo, hi)) = bounds else {
            return;
        };
        if !self.visible(lo, hi) {
            self.count_culled();
            return;
        }
        let texture = image.map_or(TextureRef::None, TextureRef::Image);
        let resolved = self.resolve(&Paint::Solid(Color::WHITE), &Affine2::IDENTITY, texture);
        let blend = self.current_blend();
        let opacity = self.current_opacity();
        let textured = image.map(|id| id.premultiplied);
        let (triples, _) = indices.as_chunks::<3>();
        for [ia, ib, ic] in triples {
            let (Some(a), Some(b), Some(c)) = (
                vertices.get(*ia as usize),
                vertices.get(*ib as usize),
                vertices.get(*ic as usize),
            ) else {
                continue;
            };
            self.push_mesh_triangle(
                &resolved,
                [a.position, b.position, c.position],
                [a.uv, b.uv, c.uv],
                [
                    premultiply(a.color, blend, opacity),
                    premultiply(b.color, blend, opacity),
                    premultiply(c.color, blend, opacity),
                ],
                textured,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERYWHERE: [f32; 4] = [-1.0e9, -1.0e9, 1.0e9, 1.0e9];

    fn shape(half: f32, cap: LineCap, join: LineJoin) -> StrokeShape {
        StrokeShape {
            half,
            ramp: 0.5,
            cap,
            join,
            miter_limit: 4.0,
            visible: EVERYWHERE,
        }
    }

    fn stroke(points: &[Vec2], closed: bool, shape: &StrokeShape) -> Vec<Tri> {
        let (mut work, mut stations, mut tris) = (Vec::new(), Vec::new(), Vec::new());
        stroke_contour(points, closed, shape, &mut work, &mut stations, &mut tris);
        tris
    }

    fn extent(tris: &[Tri]) -> (Vec2, Vec2) {
        let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
        for v in tris.iter().flat_map(|t| t.v.iter()) {
            lo = lo.min(Vec2::new(v.x, v.y));
            hi = hi.max(Vec2::new(v.x, v.y));
        }
        (lo, hi)
    }

    #[test]
    fn a_stroke_covers_its_length_times_its_width() {
        let tris = stroke(
            &[Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)],
            false,
            &shape(2.0, LineCap::Butt, LineJoin::Miter),
        );
        // Two half segments of two triangles each, reaching half a pixel
        // past the half width and past each end.
        assert_eq!(tris.len(), 4);
        let (lo, hi) = extent(&tris);
        assert!((lo.x + 0.5).abs() < 1e-4 && (hi.x - 100.5).abs() < 1e-4);
        assert!((lo.y + 2.5).abs() < 1e-4 && (hi.y - 2.5).abs() < 1e-4);
    }

    /// What the triangles draw at `p`: the heaviest coverage of any
    /// triangle over it, by the fragment stage's own formula.
    fn drawn(tris: &[Tri], half: f32, p: Vec2) -> f32 {
        let mut most = 0.0f32;
        for t in tris {
            let [a, b, c] = t.v;
            let (pa, pb, pc) = (
                Vec2::new(a.x, a.y),
                Vec2::new(b.x, b.y),
                Vec2::new(c.x, c.y),
            );
            let area = cross(sub(pb, pa), sub(pc, pa));
            let u = cross(sub(pb, p), sub(pc, p)) / area;
            let v = cross(sub(pc, p), sub(pa, p)) / area;
            let w = 1.0 - u - v;
            // A triangle with no area covers nothing (its weights are not
            // finite, and fail the test below as well).
            if !(area.abs() >= 1e-9 && u >= -1e-4 && v >= -1e-4 && w >= -1e-4) {
                continue;
            }
            let dist = a.s * u + b.s * v + c.s * w;
            let end = a.end * u + b.end * v + c.end * w;
            let across =
                (half - dist + 0.5).clamp(0.0, 1.0) + (half + dist + 0.5).clamp(0.0, 1.0) - 1.0;
            most = most.max(across * (end + 0.5).clamp(0.0, 1.0));
        }
        most
    }

    fn distance_to(points: &[Vec2], closed: bool, p: Vec2) -> f32 {
        let n = points.len();
        let count = if closed { n } else { n - 1 };
        let mut best = f32::INFINITY;
        for i in 0..count {
            let (a, b) = (points[i], points[(i + 1) % n]);
            let ab = sub(b, a);
            let t = (dot(sub(p, a), ab) / dot(ab, ab).max(1e-12)).clamp(0.0, 1.0);
            best = best.min(dist2(p, add_scaled(a, ab, t)).sqrt());
        }
        best
    }

    #[test]
    fn a_round_stroke_covers_all_within_half_its_width_and_nothing_beyond() {
        let circle = |radius: f32, count: usize| -> Vec<Vec2> {
            (0..count)
                .map(|i| {
                    let a = i as f32 / count as f32 * core::f32::consts::TAU;
                    Vec2::new(125.0 + a.cos() * radius, 125.0 + a.sin() * radius)
                })
                .collect()
        };
        let mut hook = vec![Vec2::new(117.0, 230.0)];
        hook.extend((0..=60).map(|i| {
            let a = core::f32::consts::PI * (1.0 + i as f32 / 60.0);
            Vec2::new(125.0 + a.cos() * 8.0, 150.0 + a.sin() * 8.0)
        }));
        hook.push(Vec2::new(133.0, 230.0));
        let wiggle: Vec<Vec2> = (0..60)
            .map(|i| {
                Vec2::new(
                    30.0 + i as f32 * 3.0,
                    if i % 2 == 0 { 122.0 } else { 128.0 },
                )
            })
            .collect();
        let zigzag = vec![
            Vec2::new(20.0, 200.0),
            Vec2::new(60.0, 40.0),
            Vec2::new(100.0, 200.0),
            Vec2::new(140.0, 40.0),
            Vec2::new(180.0, 200.0),
        ];
        let cases: Vec<(&str, Vec<Vec2>, bool, f32)> = vec![
            ("zigzag", zigzag.clone(), false, 10.0),
            ("thin zigzag", zigzag, false, 3.0),
            (
                "acute",
                vec![
                    Vec2::new(20.0, 100.0),
                    Vec2::new(220.0, 110.0),
                    Vec2::new(20.0, 120.0),
                ],
                false,
                16.0,
            ),
            (
                "reversal",
                vec![
                    Vec2::new(40.0, 125.0),
                    Vec2::new(200.0, 125.0),
                    Vec2::new(60.0, 125.0),
                ],
                false,
                12.0,
            ),
            (
                "triangle",
                vec![
                    Vec2::new(125.0, 30.0),
                    Vec2::new(220.0, 200.0),
                    Vec2::new(30.0, 200.0),
                ],
                true,
                14.0,
            ),
            ("wide hook", hook.clone(), false, 40.0),
            ("hook", hook, false, 24.0),
            ("wiggle", wiggle, false, 20.0),
            ("fat circle", circle(20.0, 48), true, 30.0),
            ("circle", circle(60.0, 96), true, 8.0),
        ];
        for (name, points, closed, width) in &cases {
            let half = width * 0.5;
            let tris = stroke(
                points,
                *closed,
                &shape(half, LineCap::Round, LineJoin::Round),
            );
            let (mut holes, mut spills) = (0, 0);
            for y in 0..125 {
                for x in 0..125 {
                    let p = Vec2::new(x as f32 * 2.0 + 0.37, y as f32 * 2.0 + 0.61);
                    let d = distance_to(points, *closed, p);
                    let got = drawn(&tris, half, p);
                    holes += u32::from(d < half - 1.0 && got < 0.99);
                    spills += u32::from(d > half + 1.0 && got > 0.01);
                }
            }
            assert_eq!((holes, spills), (0, 0), "{name}: holes, spills");
        }
    }

    #[test]
    fn a_polyline_that_doubles_back_grows_no_needle() {
        // Out to x = 100 and back to x = 40: nothing may reach past the
        // turn by more than the half width and its ramp.
        for join in [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round] {
            let tris = stroke(
                &[
                    Vec2::new(20.0, 40.0),
                    Vec2::new(100.0, 40.0),
                    Vec2::new(40.0, 40.0),
                ],
                false,
                &shape(3.0, LineCap::Butt, join),
            );
            let (lo, hi) = extent(&tris);
            assert!(hi.x <= 103.6, "{join:?}: reaches x = {}", hi.x);
            assert!(lo.x >= 19.4 && lo.y >= 36.4 && hi.y <= 43.6, "{join:?}");
        }
        // A near reversal, a hair off the line, likewise.
        let tris = stroke(
            &[
                Vec2::new(20.0, 40.0),
                Vec2::new(100.0, 40.0),
                Vec2::new(40.0, 40.001),
            ],
            false,
            &shape(3.0, LineCap::Butt, LineJoin::Bevel),
        );
        assert!(extent(&tris).1.x <= 103.6);
    }

    #[test]
    fn segments_outside_the_visible_rectangle_are_not_tessellated() {
        let points: Vec<Vec2> = (0..1000)
            .map(|i| Vec2::new(i as f32 * 10.0, 50.0))
            .collect();
        let mut clipped = shape(2.0, LineCap::Butt, LineJoin::Miter);
        clipped.visible = [0.0, 0.0, 200.0, 100.0];
        let some = stroke(&points, false, &clipped);
        let all = stroke(&points, false, &shape(2.0, LineCap::Butt, LineJoin::Miter));
        assert!(
            some.len() < 60 && all.len() > 1900,
            "{} of {}",
            some.len(),
            all.len()
        );
    }

    fn dashes(points: &[Vec2], closed: bool, dash: &Dash, visible: [f32; 4]) -> Option<Flat> {
        let mut src = Flat::default();
        src.begin();
        src.points.extend_from_slice(points);
        src.end(closed);
        let (mut work, mut head, mut out) = (Vec::new(), Vec::new(), Flat::default());
        dash_contours(&src, dash, 1.0, visible, &mut work, &mut head, &mut out).then_some(out)
    }

    #[test]
    fn dashes_cut_a_line_into_its_on_runs() {
        let line = [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)];
        let out = dashes(&line, false, &Dash::simple(10.0, 10.0), EVERYWHERE).unwrap();
        assert_eq!(out.contours.len(), 5);
        let pts = out.points_of(&out.contours[0]);
        assert!((pts[0].x - 0.0).abs() < 1e-4 && (pts[1].x - 10.0).abs() < 1e-4);
        assert!(dashes(&line, false, &Dash::new(&[0.0, 0.0], 0.0), EVERYWHERE).is_none());
    }

    #[test]
    fn a_closed_dashed_outline_joins_its_last_dash_to_its_first() {
        // A 40 px square, 30 on / 10 off, starting at a corner: the dash
        // that ends the outline runs through the start corner.
        let square = [
            Vec2::new(0.0, 0.0),
            Vec2::new(40.0, 0.0),
            Vec2::new(40.0, 40.0),
            Vec2::new(0.0, 40.0),
        ];
        let out = dashes(&square, true, &Dash::new(&[30.0, 10.0], 15.0), EVERYWHERE).unwrap();
        // 160 px of outline in 40 px periods: four dashes, none of them
        // starting or ending at the corner.
        assert_eq!(out.contours.len(), 4);
        let corner = Vec2::new(0.0, 0.0);
        for contour in &out.contours {
            let pts = out.points_of(contour);
            let (first, last) = (pts[0], pts[pts.len() - 1]);
            assert!(dist2(first, corner) > 1.0 && dist2(last, corner) > 1.0);
        }
        // One of them passes through it.
        assert!(
            out.contours
                .iter()
                .any(|c| out.points_of(c).iter().any(|p| dist2(*p, corner) < 1e-6))
        );
    }

    #[test]
    fn hostile_dashing_returns_in_bounded_time() {
        // The reviewer's case: a huge segment and a NaN.
        let wild = [
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0e9, 0.0),
            Vec2::new(f32::NAN, 0.0),
        ];
        let view = [0.0, -10.0, 640.0, 480.0];
        let out = dashes(&wild, false, &Dash::simple(4.0, 4.0), view).unwrap();
        // Only the 640 visible pixels are dashed.
        assert!(out.contours.len() <= 82, "{}", out.contours.len());
        for extreme in [f32::INFINITY, f32::MAX, 1.0e30, -1.0e30] {
            let line = [
                Vec2::new(0.0, 0.0),
                Vec2::new(extreme, 3.0),
                Vec2::new(50.0, extreme),
            ];
            let _ = dashes(&line, true, &Dash::simple(4.0, 4.0), view);
            let _ = dashes(&line, false, &Dash::new(&[1.0e-4, 1.0e-4], f32::NAN), view);
            let _ = dashes(
                &line,
                false,
                &Dash::new(&[f32::MAX, 1.0], 1.0e30),
                EVERYWHERE,
            );
        }
        // A pattern finer than the dash budget over what is visible is
        // refused (the caller draws it solid) rather than walked.
        let line = [Vec2::new(0.0, 0.0), Vec2::new(1.0e6, 0.0)];
        assert!(dashes(&line, false, &Dash::simple(0.004, 0.004), EVERYWHERE).is_none());
    }

    /// Winding number of `p` against closed contours.
    fn winding(flat: &Flat, p: Vec2) -> i32 {
        let mut wn = 0;
        for contour in &flat.contours {
            let pts = flat.points_of(contour);
            for (i, a) in pts.iter().enumerate() {
                let b = pts[(i + 1) % pts.len()];
                let side = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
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

    /// Fill `path` through the canvas under its current transform, then
    /// compare the mask it kept with an 8 x 8 supersampled reference of
    /// the same flattened outline. Returns the pixels off by more than
    /// half a pixel's coverage, and the worst difference.
    fn fill_against_reference(canvas: &mut Canvas, path: &Path, rule: FillRule) -> (u32, f32) {
        canvas.fill_path(path, rule, Color::WHITE);
        let mut hasher = KeyHasher::new(TAG_PATH);
        path.hash_into(&mut hasher);
        hasher.u32(match rule {
            FillRule::NonZero => 0,
            FillRule::EvenOdd => 1,
        });
        let (key, whole, shift) = canvas.mask_key(hasher).unwrap();
        let entry = canvas.masks.find(key).expect("the fill was masked");
        assert_eq!(entry.size, entry.texels, "rasterised at full size");
        let size = canvas.physical_size();
        let (w, h) = (size.x as usize, size.y as usize);
        let mut got = vec![0.0f32; w * h];
        for tile in canvas.masks.tiles(&entry) {
            let [tx, ty, tw, th] = tile.rect;
            for row in 0..th {
                for col in 0..tw {
                    let x = whole[0] + entry.origin[0] + (tile.offset[0] + col).cast_signed();
                    let y = whole[1] + entry.origin[1] + (tile.offset[1] + row).cast_signed();
                    let texel = ((ty + row) * canvas.masks.width() + tx + col) as usize;
                    if (0..size.x as i32).contains(&x) && (0..size.y as i32).contains(&y) {
                        got[y as usize * w + x as usize] =
                            f32::from(canvas.masks.pixels(tile.page as usize)[texel]) / 255.0;
                    }
                }
            }
        }
        let mut flat = Flat::default();
        path.flatten(&canvas.device_transform(), FLATTEN_TOLERANCE, &mut flat);
        // The mask is made at the quarter pixel its key names.
        for p in &mut flat.points {
            *p = Vec2::new(p.x + shift.x, p.y + shift.y);
        }
        let (mut off, mut worst) = (0u32, 0.0f32);
        for y in 0..h {
            for x in 0..w {
                let mut hits = 0u32;
                for sy in 0..8 {
                    for sx in 0..8 {
                        let p = Vec2::new(
                            x as f32 + (sx as f32 + 0.5) / 8.0,
                            y as f32 + (sy as f32 + 0.5) / 8.0,
                        );
                        let wn = winding(&flat, p);
                        hits += u32::from(match rule {
                            FillRule::NonZero => wn != 0,
                            FillRule::EvenOdd => wn & 1 != 0,
                        });
                    }
                }
                let diff = (got[y * w + x] - hits as f32 / 64.0).abs();
                worst = worst.max(diff);
                off += u32::from(diff > 0.5);
            }
        }
        (off, worst)
    }

    fn star(center: Vec2, radius: f32, points: usize, step: usize) -> Vec<Vec2> {
        (0..points)
            .map(|i| {
                let a = -core::f32::consts::FRAC_PI_2
                    + (i * step) as f32 * core::f32::consts::TAU / points as f32;
                Vec2::new(center.x + a.cos() * radius, center.y + a.sin() * radius)
            })
            .collect()
    }

    #[test]
    fn path_fills_match_a_supersampled_reference_through_the_canvas() {
        use crate::paint::CornerRadii;
        use renew_math::Rect;
        let both = [FillRule::NonZero, FillRule::EvenOdd];
        let mut canvas = Canvas::new();
        let centre = Vec2::new(60.0, 60.0);
        // The review's failing inputs, through the public path API.
        let mut frame = Path::new();
        frame.rect(Rect::from_xywh(10.0, 20.0, 100.0, 76.0));
        frame.polygon(&[
            Vec2::new(40.0, 40.0),
            Vec2::new(40.0, 70.0),
            Vec2::new(80.0, 70.0),
            Vec2::new(80.0, 40.0),
        ]);
        let mut window = Path::new();
        window.rounded_rect(
            Rect::from_xywh(8.0, 8.0, 104.0, 104.0),
            CornerRadii::all(8.0),
        );
        for (x, y) in [(16.0, 16.0), (62.0, 16.0), (16.0, 62.0), (62.0, 62.0)] {
            window.rounded_rect(Rect::from_xywh(x, y, 42.0, 42.0), CornerRadii::all(5.0));
        }
        let mut grid = Path::new();
        grid.rect(Rect::from_xywh(4.0, 4.0, 112.0, 112.0));
        for row in 0..3 {
            for col in 0..3 {
                grid.circle(
                    Vec2::new(24.0 + col as f32 * 36.0, 24.0 + row as f32 * 36.0),
                    12.0,
                );
            }
        }
        let mut hexagons = Path::new();
        for cx in [44.0f32, 76.0] {
            let pts: Vec<Vec2> = (0..6)
                .map(|i| {
                    let a = i as f32 * core::f32::consts::TAU / 6.0;
                    Vec2::new(cx + a.cos() * 34.0, 60.0 + a.sin() * 34.0)
                })
                .collect();
            hexagons.polygon(&pts);
        }
        let mut stars = Path::new();
        stars.polygon(&star(centre, 54.0, 7, 3));
        let mut stars9 = Path::new();
        stars9.polygon(&star(centre, 54.0, 9, 4));
        let cases = [
            ("frame", &frame),
            ("window", &window),
            ("grid", &grid),
            ("hexagons", &hexagons),
            ("star 7/3", &stars),
            ("star 9/4", &stars9),
        ];
        for turn in [
            0.0,
            core::f32::consts::PI,
            core::f32::consts::FRAC_PI_2,
            0.3,
        ] {
            for (name, path) in cases {
                for rule in both {
                    canvas.begin_frame(Vec2::new(120.0, 120.0), 1.0);
                    canvas.rotate_about(turn, centre);
                    let (off, worst) = fill_against_reference(&mut canvas, path, rule);
                    assert!(
                        off == 0 && worst < 0.3,
                        "{name} at {turn} {rule:?}: {off} off, worst {worst}"
                    );
                }
            }
        }
        // Random tangles of several contours under random transforms,
        // a third of them on a coarse grid (shared heights, level edges).
        let mut state = 0x2545_f491u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 8) as f32 / (1u32 << 24) as f32
        };
        for case in 0..36 {
            let mut path = Path::new();
            for _ in 0..2 + case % 3 {
                let pts: Vec<Vec2> = (0..3 + case % 7)
                    .map(|_| {
                        let p = Vec2::new(10.0 + next() * 100.0, 10.0 + next() * 100.0);
                        if case % 3 == 0 {
                            Vec2::new((p.x / 10.0).round() * 10.0, (p.y / 10.0).round() * 10.0)
                        } else {
                            p
                        }
                    })
                    .collect();
                path.polygon(&pts);
            }
            let turn = [
                0.0,
                core::f32::consts::PI,
                core::f32::consts::FRAC_PI_2,
                next() * 6.0,
            ][case % 4];
            for rule in both {
                canvas.begin_frame(Vec2::new(120.0, 120.0), 1.0);
                canvas.rotate_about(turn, centre);
                let (off, worst) = fill_against_reference(&mut canvas, &path, rule);
                // Several edges through one pixel leave the 8 x 8 reference
                // itself a sample or two out; nothing is off by half.
                assert!(
                    off == 0 && worst < 0.4,
                    "case {case} {rule:?}: {off} off, worst {worst}"
                );
            }
        }
    }

    #[test]
    fn a_path_fill_is_rasterised_once_and_found_again() {
        use renew_math::Rect;
        // A rectangle with 64 x 64 holes: 4 097 contours.
        let mut path = Path::new();
        path.rect(Rect::from_xywh(0.0, 0.0, 640.0, 640.0));
        for row in 0..64 {
            for col in 0..64 {
                path.rect(Rect::from_xywh(
                    2.0 + col as f32 * 10.0,
                    2.0 + row as f32 * 10.0,
                    6.0,
                    6.0,
                ));
            }
        }
        let mut canvas = Canvas::new();
        for frame in 0..3 {
            canvas.begin_frame(Vec2::new(700.0, 700.0), 1.0);
            // Whole-pixel moves reuse the mask; nothing is rasterised again.
            canvas.translate(Vec2::new(frame as f32 * 7.0, 3.0));
            canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
            let stats = canvas.stats();
            assert_eq!(stats.masks, u32::from(frame == 0), "frame {frame}");
            assert_eq!(stats.dropped_fills, 0);
            // One instance per stored tile, whatever the contour count.
            assert!(stats.primitives <= 4, "{stats:?}");
        }
    }

    #[test]
    fn fills_beyond_the_mask_budget_are_drawn_softer_never_left_out() {
        use renew_math::Rect;
        // Six distinct fills each covering a 4096 x 4096 canvas and more
        // (17.6 M mask pixels apiece): half again what the atlas's four
        // pages hold in one frame.
        let mut canvas = Canvas::new();
        for frame in 0..2 {
            canvas.begin_frame(Vec2::new(4096.0, 4096.0), 1.0);
            for n in 0..6 {
                let mut path = Path::new();
                path.rect(Rect::from_xywh(-50.0, -50.0, 4200.0, 4200.0));
                path.rect(Rect::from_xywh(100.0 + n as f32 * 10.0, 100.0, 50.0, 50.0));
                let before = canvas.stats().primitives;
                canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
                assert!(
                    canvas.stats().primitives > before,
                    "frame {frame}: fill {n} was left out"
                );
            }
            let stats = canvas.stats();
            assert_eq!(stats.dropped_fills, 0, "frame {frame}: {stats:?}");
            if frame == 0 {
                assert!(stats.degraded_fills > 0, "{stats:?}");
            } else {
                // Nothing changed and no room was made: the softer masks
                // are drawn again rather than rasterised every frame.
                assert_eq!(stats.masks, 0, "{stats:?}");
            }
        }
    }

    #[test]
    fn a_long_polyline_is_a_slim_stream_not_an_instance_per_triangle() {
        // 100 000 points across a 1080p canvas: once 564 528 instances of
        // 184 bytes (101 MB a frame).
        let points: Vec<Vec2> = (0..100_000)
            .map(|i| {
                let t = i as f32 / 100_000.0;
                Vec2::new(10.0 + t * 1900.0, 540.0 + (t * 400.0).sin() * 300.0)
            })
            .collect();
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(1920.0, 1080.0), 1.0);
        canvas.polyline(&points, false, 2.0, Color::rgba(1.0, 1.0, 1.0, 0.6));
        let stats = canvas.stats();
        let bytes = canvas.instance_bytes().len() + canvas.cell_bytes().len();
        assert_eq!((stats.masks, stats.dense_strokes), (0, 0), "{stats:?}");
        assert!(stats.primitives < 40_000, "{stats:?}");
        assert!(bytes < 48 << 20, "{bytes} bytes");
    }

    #[test]
    fn sub_pixel_motion_and_overhang_reuse_masks() {
        use renew_math::Rect;
        let mut path = Path::new();
        path.rect(Rect::from_xywh(0.0, 0.0, 120.0, 120.0));
        path.rect(Rect::from_xywh(30.0, 30.0, 40.0, 40.0));
        let mut canvas = Canvas::new();
        // Smooth panning by 0.37 px a frame: at most sixteen phases are
        // ever rasterised, however long it pans.
        let mut rasterised = 0;
        for frame in 0..200 {
            canvas.begin_frame(Vec2::new(400.0, 300.0), 1.0);
            canvas.translate(Vec2::new(frame as f32 * 0.37 % 7.0, 50.0));
            canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
            rasterised += canvas.stats().masks;
        }
        assert!(rasterised <= 16, "{rasterised}");
        // A shape hanging over the left edge, moving by whole pixels: one
        // mask serves every position within the margin.
        let mut canvas = Canvas::new();
        let mut rasterised = 0;
        for frame in 0..40 {
            canvas.begin_frame(Vec2::new(400.0, 300.0), 1.0);
            canvas.translate(Vec2::new(-60.0 + frame as f32, 100.0));
            canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
            rasterised += canvas.stats().masks;
            assert_eq!(canvas.stats().dropped_fills, 0);
        }
        assert_eq!(rasterised, 1);
    }

    #[test]
    fn only_thick_convex_outlines_take_the_triangle_path() {
        let (mut inner, mut outer, mut tris) = (Vec::new(), Vec::new(), Vec::new());
        let mut square = vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(0.0, 50.0),
            Vec2::new(50.0, 50.0),
            Vec2::new(50.0, 0.0),
        ];
        assert!(convex_fill(&mut square, &mut inner, &mut outer, &mut tris));
        // A fan of two and a ramp of eight.
        assert_eq!(tris.len(), 10);
        let mut refused = |mut points: Vec<Vec2>| {
            let mut tris = Vec::new();
            let ok = convex_fill(&mut points, &mut inner, &mut outer, &mut tris);
            assert!(tris.is_empty() || ok);
            ok
        };
        // Thinner than a pixel; concave; a pentagram; a line.
        assert!(!refused(vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(60.0, 0.0),
            Vec2::new(60.0, 0.6),
            Vec2::new(0.0, 0.6)
        ]));
        assert!(!refused(vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(60.0, 0.0),
            Vec2::new(20.0, 20.0),
            Vec2::new(0.0, 60.0)
        ]));
        let star: Vec<Vec2> = (0..5)
            .map(|i| {
                let a = i as f32 * 2.0 * core::f32::consts::TAU / 5.0;
                Vec2::new(50.0 + a.cos() * 40.0, 50.0 + a.sin() * 40.0)
            })
            .collect();
        assert!(!refused(star));
        assert!(!refused(vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(60.0, 0.0),
            Vec2::new(30.0, 0.0)
        ]));
        // A sliver: thick in the middle, but its tips are sharper than a
        // ramp along each edge can account for.
        assert!(!refused(vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(120.0, 4.0),
            Vec2::new(60.0, 14.0)
        ]));
        // An even triangle is blunt enough.
        assert!(refused(vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(60.0, 0.0),
            Vec2::new(30.0, 51.96)
        ]));
        // Fewer than three points are no outline.
        assert!(!refused(vec![Vec2::new(0.0, 0.0), Vec2::new(60.0, 0.0)]));
    }

    #[test]
    fn a_fan_whose_sweep_is_not_a_number_is_one_step() {
        let mut out = Vec::new();
        fan(
            &mut out,
            Vec2::ZERO,
            Vec2::new(1.0, 0.0),
            f32::NAN,
            4.0,
            4.0,
        );
        assert_eq!(out.len(), 1);
        fan(
            &mut out,
            Vec2::ZERO,
            Vec2::new(1.0, 0.0),
            core::f32::consts::PI,
            4.0,
            4.0,
        );
        assert!(out.len() > 3);
    }

    #[test]
    fn a_dash_offset_that_is_not_finite_in_pixels_counts_as_none() {
        let mut src = Flat::default();
        src.begin();
        src.points
            .extend_from_slice(&[Vec2::new(0.0, 0.0), Vec2::new(200.0, 0.0)]);
        src.end(false);
        let run = |offset: f32| {
            let (mut work, mut head, mut out) = (Vec::new(), Vec::new(), Flat::default());
            // The field is public: set it past what `Dash::new` would allow.
            let mut dash = Dash::new(&[10.0, 5.0], 0.0);
            dash.offset = offset;
            assert!(dash_contours(
                &src, &dash, 4.0, EVERYWHERE, &mut work, &mut head, &mut out
            ));
            out.points
        };
        let plain = run(0.0);
        // 200 px of 60 px periods (40 on, 20 off): four dashes.
        assert_eq!(plain.len(), 8);
        assert_ne!(run(3.0), plain);
        // Not a number or infinite (set on the field directly); and
        // finite, but past f32 once scaled to pixels.
        assert_eq!(run(f32::NAN), plain);
        assert_eq!(run(f32::INFINITY), plain);
        assert_eq!(run(f32::MAX), plain);
    }

    #[test]
    fn only_opaque_source_over_paint_covers_fully() {
        use crate::paint::{GradientStop, LinearGradient, SweepGradient};
        let (a, b) = (Vec2::ZERO, Vec2::new(10.0, 0.0));
        let clear = Color::rgba(1.0, 1.0, 1.0, 0.5);
        let stops = [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ];
        let translucent = [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, clear),
        ];
        let opaque: [Paint; 4] = [
            Color::WHITE.into(),
            LinearGradient::new(a, b, Color::WHITE, Color::BLACK).into(),
            crate::paint::RadialGradient::new(a, 5.0, Color::WHITE, Color::BLACK).into(),
            SweepGradient::new(a, 0.0, &stops).into(),
        ];
        let seen_through: [Paint; 4] = [
            clear.into(),
            LinearGradient::new(a, b, Color::WHITE, clear).into(),
            crate::paint::RadialGradient::new(a, 5.0, clear, Color::BLACK).into(),
            SweepGradient::new(a, 0.0, &translucent).into(),
        ];
        for paint in &opaque {
            assert!(covers_fully(paint, 1.0, BlendMode::Alpha), "{paint:?}");
            assert!(covers_fully(paint, 1.0, BlendMode::Premultiplied));
            assert!(!covers_fully(paint, 0.5, BlendMode::Alpha));
            for blend in [BlendMode::Additive, BlendMode::Multiply, BlendMode::Screen] {
                assert!(!covers_fully(paint, 1.0, blend), "{blend:?}");
            }
        }
        for paint in &seen_through {
            assert!(!covers_fully(paint, 1.0, BlendMode::Alpha), "{paint:?}");
        }
    }

    #[test]
    fn a_stroke_too_dense_to_composite_is_counted_only_where_it_shows() {
        // 1 500 segments scribbled inside a few pixels: far more triangles
        // over one cell than a pixel can afford to look at.
        let scribble: Vec<Vec2> = (0..1500)
            .map(|i| Vec2::new(10.0 + (i % 2) as f32 * 4.0, 10.0 + (i % 3) as f32 * 1.5))
            .collect();
        let mut canvas = Canvas::new();
        for (color, dense) in [(Color::WHITE, 0), (Color::rgba(1.0, 1.0, 1.0, 0.5), 1)] {
            canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
            canvas.polyline(&scribble, false, 2.0, color);
            let stats = canvas.stats();
            // Drawn as plain triangles either way: overlap only shows
            // through a translucent paint.
            assert!(stats.primitives > 0, "{stats:?}");
            assert_eq!(canvas.cell_bytes(), []);
            assert_eq!(stats.dense_strokes, dense, "{color:?}");
        }
    }

    #[test]
    fn an_arrow_head_that_is_not_a_number_is_no_head() {
        let draw = |head: f32| {
            let mut canvas = Canvas::new();
            canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
            canvas.arrow(
                Vec2::new(4.0, 30.0),
                Vec2::new(60.0, 30.0),
                2.0,
                head,
                Color::WHITE,
            );
            canvas.instance_bytes().to_vec()
        };
        assert_eq!(draw(f32::NAN), draw(0.0));
        assert_ne!(draw(8.0), draw(0.0));
    }

    /// A 40 px square with a hole: filled through a mask.
    fn holed(x: f32, y: f32, size: f32) -> Path {
        use renew_math::Rect;
        let mut path = Path::new();
        path.rect(Rect::from_xywh(x, y, size, size));
        path.rect(Rect::from_xywh(
            x + size * 0.25,
            y + size * 0.25,
            size * 0.5,
            size * 0.5,
        ));
        path
    }

    #[test]
    fn fills_under_a_transform_with_no_finite_place_record_nothing() {
        let path = holed(10.0, 10.0, 40.0);
        let mut canvas = Canvas::new();
        // Infinite, not a number, and a translation past a billion pixels.
        let transforms = [
            Affine2::from_scale(Vec2::new(f32::INFINITY, 1.0)),
            Affine2::from_translation(Vec2::new(f32::NAN, 0.0)),
            Affine2::from_translation(Vec2::new(0.0, 2.0e9)),
        ];
        for transform in transforms {
            canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
            canvas.concat(transform);
            canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
            canvas.fill_convex_polygon(
                &[Vec2::ZERO, Vec2::new(9.0, 0.0), Vec2::new(0.0, 9.0)],
                Color::WHITE,
            );
            let stats = canvas.stats();
            assert_eq!((stats.primitives, stats.masks), (0, 0), "{transform:?}");
        }
        // Nor does a fill at zero opacity.
        canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        canvas.set_opacity(0.0);
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        assert_eq!((canvas.stats().primitives, canvas.stats().masks), (0, 0));
    }

    #[test]
    fn a_kept_mask_moved_off_the_canvas_is_culled_without_rasterising() {
        let path = holed(10.0, 10.0, 40.0);
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        assert_eq!(canvas.stats().masks, 1);
        canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        canvas.translate(Vec2::new(-5000.0, 0.0));
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        let stats = canvas.stats();
        assert_eq!((stats.masks, stats.primitives, stats.culled), (0, 0, 1));
    }

    #[test]
    fn a_kept_mask_missing_the_part_now_on_screen_is_made_again() {
        // Far wider than the canvas: the mask keeps only the canvas and
        // its margin.
        let path = holed(-1000.0, 10.0, 3000.0);
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(200.0, 200.0), 1.0);
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        assert_eq!(canvas.stats().masks, 1);
        // Moved by whole pixels, well past the margin: what is now on the
        // canvas was never rasterised.
        canvas.begin_frame(Vec2::new(200.0, 200.0), 1.0);
        canvas.translate(Vec2::new(-400.0, 0.0));
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        let stats = canvas.stats();
        assert_eq!(stats.masks, 1, "{stats:?}");
        assert!(stats.primitives > 0);
        // Moved back within the margin of the new mask: found again.
        canvas.begin_frame(Vec2::new(200.0, 200.0), 1.0);
        canvas.translate(Vec2::new(-390.0, 0.0));
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        assert_eq!(canvas.stats().masks, 0);
    }

    #[test]
    fn a_convex_fill_outside_the_clip_is_culled() {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        let square = [
            Vec2::new(100.0, 100.0),
            Vec2::new(140.0, 100.0),
            Vec2::new(140.0, 140.0),
            Vec2::new(100.0, 140.0),
            Vec2::new(98.0, 120.0),
        ];
        canvas.fill_convex_polygon(&square, Color::WHITE);
        let stats = canvas.stats();
        assert_eq!((stats.primitives, stats.masks, stats.culled), (0, 0, 1));
    }

    #[test]
    fn a_fill_with_no_room_left_at_any_resolution_is_counted_as_dropped() {
        let mut canvas = Canvas::new();
        // Larger than one mask may be kept whole at full resolution.
        canvas.begin_frame(Vec2::new(8192.0, 8192.0), 1.0);
        // Every page filled with masks drawn this frame.
        let block = vec![1u8; 1023 * 1023];
        let mut n = 0u32;
        for degraded in [false, true] {
            loop {
                let mut hasher = KeyHasher::new(99);
                hasher.u32(n);
                n += 1;
                let stored = canvas.masks.insert(
                    hasher.finish(),
                    [0, 0],
                    [1023, 1023],
                    [1023, 1023],
                    [0, 0, 1023, 1023],
                    degraded,
                    &block,
                );
                if stored.is_none() {
                    break;
                }
            }
        }
        let path = holed(-100.0, -100.0, 9000.0);
        canvas.fill_path(&path, FillRule::EvenOdd, Color::WHITE);
        let stats = canvas.stats();
        // Tried at its largest size, then a half, a quarter and an eighth
        // of that: never drawn, and said so.
        assert_eq!(stats.masks, 4, "{stats:?}");
        assert_eq!((stats.dropped_fills, stats.degraded_fills), (1, 0));
        assert_eq!(stats.primitives, 0);
    }
}
