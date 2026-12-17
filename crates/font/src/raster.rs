//! Outline to pixels: area-accurate anti-aliased coverage and signed distance
//! fields, both straight from the curves.
//!
//! Outlines are untrusted. Everything here works on an outline whose
//! coordinates are all finite (anything else has no pixel box and comes back
//! as an empty bitmap), and every loop is bounded by the size of the bitmap
//! or by an integer work counter, so no outline can make a call run long.

use core::ops::Range;

use crate::outline::{Outline, Point, Segment};

/// Largest bitmap side the rasteriser will produce, in pixels.
pub const MAX_BITMAP_SIDE: u32 = 4096;

// Work budgets. Each is counted in whole steps and charged before the step
// is taken, inside the innermost loop that can repeat without bound, so no
// value in an outline can talk its way past one: a budget is overrun by at
// most one bounded step (one row of a band, one probe of one pixel row).
// Glyphs at text sizes stay two to three orders of magnitude below them and
// a glyph filling the largest bitmap about one; the most expensive outlines
// known return within about a tenth of a second in a release build.
/// Coverage: pixel cells touched by edges (a glyph at the largest bitmap
/// size touches about a hundred thousand).
const MAX_COVERAGE_CELLS: u64 = 2_000_000;
/// Distance fields: flattened edges kept.
const MAX_FIELD_LINES: usize = 200_000;
/// Distance fields: texel visits (each edge visits the texels near it).
const MAX_FIELD_VISITS: u64 = 20_000_000;
/// Boundary filter: line-to-row bucket entries.
const MAX_BUCKET_ENTRIES: u32 = 1 << 20;
/// Boundary filter and repair: edge tests while probing the outline, each
/// probe charged before it is made (a probe tests every line in its pixel
/// row, so one line examined in many pieces can need billions).
const MAX_PROBE_TESTS: i64 = 5_000_000;
/// Multi-channel fields: largest side computed with three channels.
const MAX_MULTI_CHANNEL_SIDE: usize = 1024;
/// Multi-channel fields: texel blocks examined by the repair pass.
const MAX_REPAIR_BLOCKS: u32 = 100_000;
/// Scratch buffers longer than this are freed after the call that grew them.
const KEEP_SCRATCH: usize = 1 << 20;

/// Distance either side of a line at which the outline is probed, in pixels.
const PROBE: f32 = 0.02;

/// An 8-bit glyph image and where it sits relative to the pen.
#[derive(Clone, Debug, Default)]
pub struct GlyphBitmap {
    /// Width in pixels; 0 for a glyph without an outline.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Pixels from the pen position to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline **up** to the bitmap's top edge: the top row
    /// is drawn at `baseline_y - top` in y-down coordinates.
    pub top: i32,
    /// `width * height` bytes, row-major, top row first: coverage (0..=255)
    /// or encoded distance. A multi-channel distance field holds three bytes
    /// per texel instead (`width * height * 3`, RGB).
    pub data: Vec<u8>,
}

impl GlyphBitmap {
    /// An empty bitmap.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True when the bitmap has no pixels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.left = 0;
        self.top = 0;
        self.data.clear();
    }
}

/// What the edges crossing one pixel of one row leave behind.
///
/// Take an edge piece that stays inside the pixel and climbs or falls by a
/// signed height `h`. Every point to its right, at the heights it spans, is
/// on the other side of it, so the piece changes the covered area
/// - of this pixel by `h` times the mean distance from the piece to the
///   pixel's right side (a trapezoid), and
/// - of every pixel further right in the row by `h` times their full width.
///
/// `within` sums the first term and `beyond` the second; the coverage of a
/// pixel is its own `within` plus the `beyond` of every pixel to its left.
#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    within: f32,
    beyond: f32,
}

/// Turns outlines into coverage bitmaps and distance fields.
///
/// Holds only scratch buffers; keep one and reuse it so that steady-state
/// rasterisation does not allocate. A buffer that an unusually large glyph
/// grew past about a million entries is freed again at the end of that
/// call; [`Rasterizer::release_memory`] frees all of them.
#[derive(Debug, Default)]
pub struct Rasterizer {
    /// Coverage cells, `(width + 1) * height`.
    cells: Vec<Cell>,
    /// Flattened outline in bitmap pixels (y down): `[x0, y0, x1, y1]`.
    lines: Vec<[f32; 4]>,
    /// The parts of `lines` that lie on the filled shape's real edge.
    edges: Vec<[f32; 4]>,
    /// Squared distance to the nearest edge, per texel.
    distance: Vec<f32>,
    /// Winding deltas, then winding numbers, `(width + 1) * height`.
    winding: Vec<i32>,
    /// For each row, where its lines start in `row_lines`.
    row_start: Vec<u32>,
    /// Line indices bucketed by the rows they cross.
    row_lines: Vec<u32>,
    /// Multi-channel fields: the outline segment each line came from.
    line_segment: Vec<u32>,
    /// Multi-channel fields: channel mask and corner flags per line.
    line_tags: Vec<u8>,
    /// Multi-channel fields: the same per boundary edge.
    edge_tags: Vec<u8>,
    /// Multi-channel fields: nearest edge per texel and channel.
    nearest: Vec<Nearest>,
    /// Multi-channel fields: the three distances per texel, 0..1.
    field: Vec<[f32; 3]>,
    /// Multi-channel fields: the plain signed distance per texel, 0..1.
    truth: Vec<f32>,
    /// Multi-channel fields: texels to flatten in the repair pass.
    clashes: Vec<bool>,
    /// Multi-channel fields: the lines of a contour that start at a corner.
    corners: Vec<usize>,
}

/// The edge nearest to a texel in one channel.
#[derive(Clone, Copy, Debug)]
struct Nearest {
    distance_squared: f32,
    /// How far from perpendicular the texel sits to the edge's end
    /// (0 = squarely beside it); breaks ties at shared corners.
    skew: f32,
    edge: u32,
}

/// What became of an attempt at a three-channel field.
#[derive(Clone, Copy, Debug)]
enum Channels {
    /// The field is in the output bitmap.
    Made,
    /// It was not made, but the plain field may be. `boundary_ready` when
    /// the attempt left the outline's fill in `winding` and a boundary to
    /// measure to in `edges`, so that neither is worked out again.
    TryPlain { boundary_ready: bool },
    /// The plain field would be refused for the same reason.
    Refused,
}

/// Channel masks and flags of a line in a multi-channel field.
const RED: u8 = 1;
const GREEN: u8 = 2;
const BLUE: u8 = 4;
const WHITE: u8 = RED | GREEN | BLUE;
/// The line starts at a corner of the shape.
const CORNER_AT_START: u8 = 8;
/// The line ends at a corner of the shape.
const CORNER_AT_END: u8 = 16;
/// A joint where the outline turns by more than this (radians, 8 degrees)
/// is a corner; anything gentler is treated as part of one smooth stretch.
const CORNER_TURN: f32 = 0.14;

/// Unit direction of a segment where it starts or where it ends.
fn tangent(segment: &Segment, at_end: bool) -> (f32, f32) {
    let (points, count) = segment.points();
    // Control points may coincide with an end: take the first that does not.
    for step in 1..count {
        let (from, to) = if at_end {
            (points[count - 1 - step], points[count - 1])
        } else {
            (points[0], points[step])
        };
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let length = dx.hypot(dy);
        if length > 0.0 {
            return (dx / length, dy / length);
        }
    }
    (0.0, 0.0)
}

/// True unless `v` is a number above zero: zero, negatives and
/// not-a-number all count as "not positive", so a test written with this
/// fails closed.
fn not_positive(v: f32) -> bool {
    v.partial_cmp(&0.0) != Some(core::cmp::Ordering::Greater)
}

fn median(v: [f32; 3]) -> f32 {
    v[0].min(v[1]).max(v[0].max(v[1]).min(v[2]))
}

/// The spread actually used: 0.5 to 64 pixels, 4 when the value given is
/// not a number.
fn sane_spread(spread: f32) -> f32 {
    if spread.is_finite() {
        spread.clamp(0.5, 64.0)
    } else {
        4.0
    }
}

/// The pixel box a scaled outline covers, padded: left, top, width, height.
///
/// `None` for an empty outline, an outline with a coordinate that is not
/// finite, a scale or offset that is not finite, a scale that is not
/// positive, or a box over [`MAX_BITMAP_SIDE`] on a side.
fn pixel_box(
    outline: &Outline,
    scale: f32,
    ox: f32,
    oy: f32,
    pad: f32,
) -> Option<(f32, f32, usize, usize)> {
    if !(scale.is_finite() && scale > 0.0 && ox.is_finite() && oy.is_finite()) {
        return None;
    }
    let b = outline.bounds()?;
    let x_lo = (b.x_min * scale + ox).floor() - pad;
    let x_hi = (b.x_max * scale + ox).ceil() + pad;
    let y_lo = (-b.y_max * scale + oy).floor() - pad;
    let y_hi = (-b.y_min * scale + oy).ceil() + pad;
    let w = (x_hi - x_lo).max(1.0);
    let h = (y_hi - y_lo).max(1.0);
    let limit = MAX_BITMAP_SIDE as f32;
    // Written so that a value that is not a number fails the test.
    if !(w <= limit && h <= limit && x_lo.abs() < 1.0e6 && y_lo.abs() < 1.0e6) {
        return None;
    }
    Some((x_lo, y_lo, w as usize, h as usize))
}

/// Width and height of the bitmap [`Rasterizer::rasterize`] would produce,
/// without producing it.
pub(crate) fn coverage_extent(outline: &Outline, scale: f32, ox: f32) -> Option<(u32, u32)> {
    pixel_box(outline, scale, ox, 0.0, 0.0).map(|(_, _, w, h)| (w as u32, h as u32))
}

/// Width and height of the bitmap the distance-field functions would produce.
pub(crate) fn field_extent(outline: &Outline, scale: f32, spread: f32) -> Option<(u32, u32)> {
    let pad = sane_spread(spread).ceil();
    pixel_box(outline, scale, 0.0, 0.0, pad).map(|(_, _, w, h)| (w as u32, h as u32))
}

/// Calls `emit` with the straight pieces of a segment, split finely enough
/// that the pieces stay within `tolerance` pixels of the true curve.
///
/// A curve cut into `n` equal steps of its parameter strays from its chords
/// by at most `|B''| / (8 n^2)`. For a quadratic `B''` is the constant
/// `2 (a - 2b + c)`, for a cubic it is at most six times the larger second
/// difference of its control points; solving for `n` gives the counts below.
#[inline]
fn flatten(
    seg: &Segment,
    map: impl Fn(Point) -> Point,
    tolerance: f32,
    mut emit: impl FnMut(Point, Point),
) {
    match *seg {
        Segment::Line(a, b) => emit(map(a), map(b)),
        Segment::Quad(a, b, c) => {
            let (a, b, c) = (map(a), map(b), map(c));
            let bend = (a.x - 2.0 * b.x + c.x).hypot(a.y - 2.0 * b.y + c.y);
            let n = ((bend / (4.0 * tolerance)).sqrt().ceil() as usize).clamp(1, 512);
            let mut prev = a;
            for i in 1..=n {
                let t = i as f32 / n as f32;
                let u = 1.0 - t;
                let p = Point::new(
                    u * u * a.x + 2.0 * u * t * b.x + t * t * c.x,
                    u * u * a.y + 2.0 * u * t * b.y + t * t * c.y,
                );
                emit(prev, p);
                prev = p;
            }
        }
        Segment::Cubic(a, b, c, d) => {
            let (a, b, c, d) = (map(a), map(b), map(c), map(d));
            let bend = (a.x - 2.0 * b.x + c.x)
                .hypot(a.y - 2.0 * b.y + c.y)
                .max((b.x - 2.0 * c.x + d.x).hypot(b.y - 2.0 * c.y + d.y));
            let n = ((0.75 * bend / tolerance).sqrt().ceil() as usize).clamp(1, 512);
            let mut prev = a;
            for i in 1..=n {
                let t = i as f32 / n as f32;
                let u = 1.0 - t;
                let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                let p = Point::new(
                    w0 * a.x + w1 * b.x + w2 * c.x + w3 * d.x,
                    w0 * a.y + w1 * b.y + w2 * c.y + w3 * d.y,
                );
                emit(prev, p);
                prev = p;
            }
        }
    }
}

/// Adds what one straight edge contributes to the coverage cells.
///
/// The edge is cut where it crosses from one pixel row to the next; each
/// piece then lies in one row and is handed to [`add_row_piece`] with the
/// height it spans there, positive for an edge running down the bitmap and
/// negative for one running up. Both ends are inside the bitmap.
fn add_edge(cells: &mut [Cell], stride: usize, rows: usize, from: Point, to: Point) -> u64 {
    // A horizontal edge spans no height: nothing lies to its right.
    if from.y == to.y {
        return 0;
    }
    let (upper, lower, direction) = if from.y < to.y {
        (from, to, 1.0f32)
    } else {
        (to, from, -1.0f32)
    };
    let x_per_y = (lower.x - upper.x) / (lower.y - upper.y);
    let first_row = upper.y as usize;
    let end_row = (lower.y.ceil() as usize).min(rows);
    let mut touched = 0u64;
    for row in first_row..end_row {
        let enters = upper.y.max(row as f32);
        let leaves = lower.y.min((row + 1) as f32);
        let height = leaves - enters;
        if not_positive(height) {
            continue;
        }
        let Some(row_cells) = cells.get_mut(row * stride..(row + 1) * stride) else {
            break;
        };
        let x_enters = upper.x + (enters - upper.y) * x_per_y;
        let x_leaves = upper.x + (leaves - upper.y) * x_per_y;
        touched += add_row_piece(row_cells, x_enters, x_leaves, direction * height);
    }
    touched
}

/// Adds a piece of an edge that lies within one pixel row: it runs between
/// the horizontal positions `x_a` and `x_b` and spans the signed `height`.
///
/// The piece is cut again at every pixel boundary it crosses. Height is
/// shared out in proportion to the horizontal run, since the piece is
/// straight, and each part is entered into its own cell as the trapezoid
/// [`Cell`] describes. Returns the number of cells touched.
fn add_row_piece(row: &mut [Cell], x_a: f32, x_b: f32, height: f32) -> u64 {
    let Some(last_cell) = row.len().checked_sub(1) else {
        return 0;
    };
    let limit = last_cell as f32;
    let left = x_a.min(x_b).clamp(0.0, limit);
    let right = x_a.max(x_b).clamp(0.0, limit);
    let first = left as usize;
    let last = (right as usize).min(last_cell);
    let run = right - left;
    if first == last || not_positive(run) {
        // The whole piece is in one pixel column.
        let cell = &mut row[first.min(last_cell)];
        let to_right_side = (first + 1) as f32 - f32::midpoint(left, right);
        cell.within += height * to_right_side;
        cell.beyond += height;
        return 1;
    }
    let height_per_x = height / run;
    for (column, cell) in row.iter_mut().enumerate().take(last + 1).skip(first) {
        let part_left = left.max(column as f32);
        let part_right = right.min((column + 1) as f32);
        let part_run = part_right - part_left;
        if not_positive(part_run) {
            continue;
        }
        let part_height = height_per_x * part_run;
        let to_right_side = (column + 1) as f32 - f32::midpoint(part_left, part_right);
        cell.within += part_height * to_right_side;
        cell.beyond += part_height;
    }
    (last - first + 1) as u64
}

/// The texels whose centres can lie within `reach` of a line: a range of
/// rows, and for each row a range of columns that hugs the line.
///
/// A point within `reach` of the segment is within `reach` of the infinite
/// line through it, which on a given row is a horizontal interval of half
/// width `reach * length / |dy|` around the line; it is also inside the
/// segment's bounding box grown by `reach`.
struct Band {
    rows: Range<usize>,
    box_left: f32,
    box_right: f32,
    x0: f32,
    y0: f32,
    x_per_y: f32,
    half_width: f32,
    width: usize,
}

impl Band {
    fn new(line: [f32; 4], reach: f32, width: usize, height: usize) -> Self {
        let [x0, y0, x1, y1] = line;
        let (dx, dy) = (x1 - x0, y1 - y0);
        let first = (y0.min(y1) - reach - 0.5).floor().max(0.0) as usize;
        let end = ((y0.max(y1) + reach + 0.5).ceil().max(0.0) as usize).min(height);
        // A line that is all but horizontal is bounded by its box alone.
        let (x_per_y, half_width) = if dy.abs() > 1.0e-3 {
            (dx / dy, reach * dx.hypot(dy) / dy.abs())
        } else {
            (0.0, f32::INFINITY)
        };
        Self {
            rows: first..end.max(first),
            box_left: x0.min(x1) - reach,
            box_right: x0.max(x1) + reach,
            x0,
            y0,
            x_per_y,
            half_width,
            width,
        }
    }

    fn columns(&self, row: usize) -> Range<usize> {
        let on_line = self.x0 + (row as f32 + 0.5 - self.y0) * self.x_per_y;
        let left = self.box_left.max(on_line - self.half_width);
        let right = self.box_right.min(on_line + self.half_width);
        let first = (left - 0.5).floor().max(0.0) as usize;
        let end = ((right + 0.5).ceil().max(0.0) as usize).min(self.width);
        first.min(end)..end
    }
}

impl Rasterizer {
    /// A rasteriser with empty scratch buffers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Frees every scratch buffer. The next call allocates what it needs.
    pub fn release_memory(&mut self) {
        *self = Self::default();
    }

    /// Frees the scratch buffers that the last call grew unusually large.
    fn trim(&mut self) {
        fn trim_one<T>(buffer: &mut Vec<T>) {
            if buffer.capacity() > KEEP_SCRATCH {
                *buffer = Vec::new();
            }
        }
        trim_one(&mut self.cells);
        trim_one(&mut self.lines);
        trim_one(&mut self.edges);
        trim_one(&mut self.distance);
        trim_one(&mut self.winding);
        trim_one(&mut self.row_start);
        trim_one(&mut self.row_lines);
        trim_one(&mut self.line_segment);
        trim_one(&mut self.line_tags);
        trim_one(&mut self.edge_tags);
        trim_one(&mut self.nearest);
        trim_one(&mut self.field);
        trim_one(&mut self.truth);
        trim_one(&mut self.clashes);
        trim_one(&mut self.corners);
    }

    /// Rasterises an outline to anti-aliased coverage.
    ///
    /// Each pixel receives the area of it that the shape covers, computed
    /// from the edges themselves, under the non-zero winding rule; either
    /// contour direction gives the same picture. The area is exact for a
    /// shape whose contours do not overlap. Where two overlapping contours
    /// both cut through the same pixel their areas are added and capped at
    /// full coverage, so such a pixel can come out darker than the union of
    /// the two (pixels wholly inside either contour are exact).
    ///
    /// `scale` is pixels per font unit ([`crate::Face::scale`]);
    /// (`offset_x`, `offset_y`) shifts the pen by a fraction of a pixel
    /// (y down) for sub-pixel positioning.
    ///
    /// `out` is left empty — never an error, never a panic — for an empty
    /// outline, an outline with a coordinate that is not finite, a scale or
    /// offset that is not finite, a scale that is not positive, a bitmap
    /// that would be over [`MAX_BITMAP_SIDE`] on a side, and an outline with
    /// more edge than any glyph has (the work budget).
    pub fn rasterize(
        &mut self,
        outline: &Outline,
        scale: f32,
        offset_x: f32,
        offset_y: f32,
        out: &mut GlyphBitmap,
    ) {
        out.reset();
        self.cover(outline, scale, offset_x, offset_y, out);
        self.trim();
    }

    fn cover(
        &mut self,
        outline: &Outline,
        scale: f32,
        offset_x: f32,
        offset_y: f32,
        out: &mut GlyphBitmap,
    ) {
        let Some((x_lo, y_lo, w, h)) = pixel_box(outline, scale, offset_x, offset_y, 0.0) else {
            return;
        };
        // One spare cell per row takes edges lying exactly on the right side.
        let stride = w + 1;
        self.cells.clear();
        self.cells.resize(stride * h, Cell::default());
        let (tx, ty) = (offset_x - x_lo, offset_y - y_lo);
        let (wf, hf) = (w as f32, h as f32);
        let map = |p: Point| {
            Point::new(
                (p.x * scale + tx).clamp(0.0, wf),
                (ty - p.y * scale).clamp(0.0, hf),
            )
        };
        let cells = &mut self.cells;
        let mut touched = 0u64;
        for seg in &outline.segments {
            flatten(seg, map, 0.05, |a, b| {
                if touched <= MAX_COVERAGE_CELLS {
                    touched += add_edge(cells, stride, h, a, b) + 1;
                }
            });
            if touched > MAX_COVERAGE_CELLS {
                return;
            }
        }
        out.width = w as u32;
        out.height = h as u32;
        out.left = x_lo as i32;
        out.top = -(y_lo as i32);
        out.data.reserve(w * h);
        for row in self.cells.chunks_exact(stride) {
            // What the edges in the pixels already passed add to this one.
            let mut from_the_left = 0.0f32;
            out.data.extend(row[..w].iter().map(|cell| {
                let covered = from_the_left + cell.within;
                from_the_left += cell.beyond;
                (covered.abs().min(1.0) * 255.0 + 0.5) as u8
            }));
        }
    }

    /// Computes a signed distance field straight from an outline.
    ///
    /// Each texel stores the distance from its centre to the nearest edge of
    /// the filled shape: `128` is on the edge, larger is inside, and the
    /// 0..=255 range spans `2 * spread` pixels (`value = 0.5 + distance /
    /// (2 * spread)`). The bitmap is padded by `ceil(spread)` texels on every
    /// side. `scale` is texels per font unit. Edges that lie inside the shape
    /// (overlapping or touching contours, stacked components) are discarded
    /// first, so that only the real boundary counts.
    ///
    /// `spread` is clamped to 0.5..=64 and replaced by 4 when it is not a
    /// number. `out` is left empty in the cases listed for
    /// [`Rasterizer::rasterize`]; the work budget here is twenty million
    /// texel visits, which a glyph with very many edges and a very wide
    /// spread can reach (store such a field with a smaller spread).
    pub fn distance_field(
        &mut self,
        outline: &Outline,
        scale: f32,
        spread: f32,
        out: &mut GlyphBitmap,
    ) {
        out.reset();
        if !self.plain_field(outline, scale, spread, false, out) {
            out.reset();
        }
        self.trim();
    }

    /// Flattens the outline into `lines` (and, when asked, records the
    /// segment each line came from). False when there are too many.
    fn flatten_for_field(&mut self, outline: &Outline, scale: f32, x_lo: f32, y_lo: f32) -> bool {
        let map = |p: Point| Point::new(p.x * scale - x_lo, -p.y * scale - y_lo);
        self.lines.clear();
        self.line_segment.clear();
        let (lines, line_segment) = (&mut self.lines, &mut self.line_segment);
        for (index, seg) in outline.segments.iter().enumerate() {
            flatten(seg, map, 0.02, |a, b| {
                if a != b && lines.len() <= MAX_FIELD_LINES {
                    lines.push([a.x, a.y, b.x, b.y]);
                    line_segment.push(index as u32);
                }
            });
            if lines.len() > MAX_FIELD_LINES {
                return false;
            }
        }
        true
    }

    /// The plain field into `out`; false when a budget stopped it.
    ///
    /// With `boundary_ready`, `winding` and `edges` already hold the fill
    /// and the boundary lines of this outline at this scale and spread (a
    /// multi-channel attempt worked them out), and are used as they are.
    fn plain_field(
        &mut self,
        outline: &Outline,
        scale: f32,
        spread: f32,
        boundary_ready: bool,
        out: &mut GlyphBitmap,
    ) -> bool {
        let spread = sane_spread(spread);
        let pad = spread.ceil();
        let Some((x_lo, y_lo, w, h)) = pixel_box(outline, scale, 0.0, 0.0, pad) else {
            return false;
        };
        let mut visits = 0u64;
        let filtered = if boundary_ready {
            true
        } else {
            if !self.flatten_for_field(outline, scale, x_lo, y_lo) {
                return false;
            }
            let Some(overlap) = self.fill_winding(w, h, &mut visits) else {
                return false;
            };
            // Two contours can overlap or touch without any texel centre
            // noticing, so more than one contour is reason enough to look.
            // When the filter runs out of budget, the lines it could not
            // examine are kept as they are.
            let filtered = overlap || outline.contour_ends.len() > 1;
            if filtered {
                self.keep_boundary(h, false);
            }
            filtered
        };
        let edges = if filtered { &self.edges } else { &self.lines };

        // Squared distance from every texel centre to the nearest edge,
        // visiting only the texels within `spread` of each edge.
        let far = spread * spread;
        self.distance.clear();
        self.distance.resize(w * h, far);
        for &line in edges {
            let [x0, y0, x1, y1] = line;
            let (dx, dy) = (x1 - x0, y1 - y0);
            let length_squared = dx * dx + dy * dy;
            if not_positive(length_squared) {
                continue;
            }
            let inv = 1.0 / length_squared;
            let band = Band::new(line, spread, w, h);
            for r in band.rows.clone() {
                let columns = band.columns(r);
                visits += columns.len() as u64 + 1;
                if visits > MAX_FIELD_VISITS {
                    return false;
                }
                let py = r as f32 + 0.5 - y0;
                let Some(row) = self.distance.get_mut(r * w..(r + 1) * w) else {
                    break;
                };
                for (c, cell) in row
                    .iter_mut()
                    .enumerate()
                    .take(columns.end)
                    .skip(columns.start)
                {
                    let px = c as f32 + 0.5 - x0;
                    let t = ((px * dx + py * dy) * inv).clamp(0.0, 1.0);
                    let (ex, ey) = (px - t * dx, py - t * dy);
                    let d2 = ex * ex + ey * ey;
                    if d2 < *cell {
                        *cell = d2;
                    }
                }
            }
        }

        out.width = w as u32;
        out.height = h as u32;
        out.left = x_lo as i32;
        out.top = -(y_lo as i32);
        out.data.reserve(w * h);
        let k = 0.5 / spread;
        let wstride = w + 1;
        for (dist, wind) in self
            .distance
            .chunks_exact(w)
            .zip(self.winding.chunks_exact(wstride))
        {
            out.data.extend(dist.iter().zip(wind).map(|(&d2, &wn)| {
                let d = d2.sqrt();
                let signed = if wn != 0 { d } else { -d };
                ((0.5 + signed * k).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            }));
        }
        true
    }

    /// Fills `winding` with the winding number at every texel centre and
    /// says whether any texel is covered more than once (overlapping
    /// contours): each crossing of a row's centre line adds its direction to
    /// every texel to the right of the crossing. `None` when the work
    /// budget ran out.
    fn fill_winding(&mut self, w: usize, h: usize, visits: &mut u64) -> Option<bool> {
        let wstride = w + 1;
        self.winding.clear();
        self.winding.resize(wstride * h, 0);
        for &[x0, y0, x1, y1] in &self.lines {
            if y0 == y1 {
                continue;
            }
            let dir = if y1 > y0 { 1 } else { -1 };
            let (ya, yb) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
            let first = ((ya - 0.5).ceil().max(0.0)) as usize;
            let last = ((yb - 0.5).ceil().max(0.0) as usize).min(h);
            *visits += last.saturating_sub(first) as u64 + 1;
            if *visits > MAX_FIELD_VISITS {
                return None;
            }
            let slope = (x1 - x0) / (y1 - y0);
            for r in first..last {
                let xc = x0 + (r as f32 + 0.5 - y0) * slope;
                let idx = ((xc - 0.5).ceil().max(0.0) as usize).min(w);
                if let Some(cell) = self.winding.get_mut(r * wstride + idx) {
                    *cell += dir;
                }
            }
        }
        let mut overlap = false;
        for row in self.winding.chunks_exact_mut(wstride) {
            let mut sum = 0i32;
            for cell in row {
                sum = sum.saturating_add(*cell);
                *cell = sum;
                overlap |= !(-1..=1).contains(&sum);
            }
        }
        Some(overlap)
    }

    /// Fills `edges` with the parts of `lines` that separate inside from
    /// outside, dropping the parts buried inside overlapping contours.
    ///
    /// Each line is probed just to its left and right every half pixel;
    /// where two neighbouring probes disagree, the place where the answer
    /// changes is found by halving the gap between them, and the line is
    /// cut there.
    ///
    /// With `oriented`, every edge is also turned so that the inside is on
    /// its positive side (`dx * py - dy * px > 0`), `edge_tags` receives the
    /// tags of the line it came from, and an end made by cutting a line
    /// counts as a corner. Returns false when the outline is too tangled to
    /// examine within budget: the budget is charged before every probe, and
    /// a line it runs out on, and every line after it, goes into `edges`
    /// whole and unexamined. `edges` is then still a set of lines whose
    /// nearest distance is a usable plain field, but must not be read as
    /// oriented, and `edge_tags` no longer matches it.
    fn keep_boundary(&mut self, h: usize, oriented: bool) -> bool {
        // Bucket the lines by the rows they cross so that a winding query
        // only looks at the few lines on its own row.
        self.row_start.clear();
        self.row_start.resize(h + 2, 0);
        self.edges.clear();
        self.edge_tags.clear();
        let rows_of = |l: &[f32; 4]| {
            let first = (l[1].min(l[3]).floor().max(0.0) as usize).min(h);
            let last = (l[1].max(l[3]).floor().max(0.0) as usize).min(h.saturating_sub(1));
            first..=last
        };
        let mut entries = 0u32;
        for l in &self.lines {
            let rows = rows_of(l);
            entries = entries.saturating_add(rows.clone().count() as u32);
            if entries > MAX_BUCKET_ENTRIES {
                self.edges.extend_from_slice(&self.lines);
                return false;
            }
            for r in rows {
                self.row_start[r + 2] += 1;
            }
        }
        for r in 2..h + 2 {
            self.row_start[r] += self.row_start[r - 1];
        }
        self.row_lines.clear();
        self.row_lines.resize(entries as usize, 0);
        for (i, l) in self.lines.iter().enumerate() {
            for r in rows_of(l) {
                let slot = &mut self.row_start[r + 1];
                if let Some(entry) = self.row_lines.get_mut(*slot as usize) {
                    *entry = i as u32;
                }
                *slot += 1;
            }
        }

        let lines = &self.lines;
        let row_start = &self.row_start;
        let row_lines = &self.row_lines;
        // Charged before every probe, not once per line: one long line over
        // a row crowded with short ones can need billions of edge tests.
        let budget = core::cell::Cell::new(MAX_PROBE_TESTS);
        // The winding number at a point; `None` once the budget is spent,
        // so no probe starts after that. A probe costs one step plus one
        // per line in its row (at most every line of the outline).
        let winding_at = |px: f32, py: f32| -> Option<i32> {
            if budget.get() <= 0 {
                return None;
            }
            if !(py >= 0.0 && py < h as f32) {
                budget.set(budget.get() - 1);
                return Some(0);
            }
            let r = py as usize;
            let row = row_lines
                .get(row_start[r] as usize..row_start[r + 1] as usize)
                .unwrap_or(&[]);
            budget.set(budget.get() - row.len() as i64 - 1);
            let mut wn = 0;
            for &i in row {
                let [x0, y0, x1, y1] = lines[i as usize];
                if (y0 <= py) != (y1 <= py) {
                    let xc = x0 + (py - y0) / (y1 - y0) * (x1 - x0);
                    if xc < px {
                        wn += if y1 > y0 { 1 } else { -1 };
                    }
                }
            }
            Some(wn)
        };

        let mut complete = true;
        for (index, &[x0, y0, x1, y1]) in lines.iter().enumerate() {
            let (dx, dy) = (x1 - x0, y1 - y0);
            let len = dx.hypot(dy);
            if not_positive(len) {
                continue;
            }
            if budget.get() <= 0 {
                self.edges.push([x0, y0, x1, y1]);
                complete = false;
                continue;
            }
            let tags = if oriented {
                self.line_tags.get(index).copied().unwrap_or(WHITE)
            } else {
                WHITE
            };
            // Where this line's pieces start, should it have to be taken
            // back and kept whole.
            let kept = (self.edges.len(), self.edge_tags.len());
            let edges = &mut self.edges;
            let edge_tags = &mut self.edge_tags;
            // A stretch of the line from `ta` to `tb` whose left side
            // (`left`) or right side is the inside.
            let mut emit = |ta: f32, tb: f32, left: bool| {
                let a = if ta <= 0.0 {
                    [x0, y0]
                } else {
                    [x0 + dx * ta, y0 + dy * ta]
                };
                let b = if tb >= 1.0 {
                    [x1, y1]
                } else {
                    [x0 + dx * tb, y0 + dy * tb]
                };
                if !oriented {
                    edges.push([a[0], a[1], b[0], b[1]]);
                    return;
                }
                let starts_at_corner = ta > 0.0 || tags & CORNER_AT_START != 0;
                let ends_at_corner = tb < 1.0 || tags & CORNER_AT_END != 0;
                let flag = |on: bool, bit: u8| if on { bit } else { 0 };
                if left {
                    edges.push([a[0], a[1], b[0], b[1]]);
                    edge_tags.push(
                        (tags & WHITE)
                            | flag(starts_at_corner, CORNER_AT_START)
                            | flag(ends_at_corner, CORNER_AT_END),
                    );
                } else {
                    // Turn the edge round, and its end flags with it.
                    edges.push([b[0], b[1], a[0], a[1]]);
                    edge_tags.push(
                        (tags & WHITE)
                            | flag(ends_at_corner, CORNER_AT_START)
                            | flag(starts_at_corner, CORNER_AT_END),
                    );
                }
            };
            // What the line is at parameter `t`: not part of the boundary
            // (`Some(None)`), or boundary with the inside on its left or
            // right; `None` when the budget ran out first.
            let (nx, ny) = (-dy / len * PROBE, dx / len * PROBE);
            let side_at = |t: f32| -> Option<Option<bool>> {
                let (mx, my) = (x0 + dx * t, y0 + dy * t);
                let left = winding_at(mx + nx, my + ny)? != 0;
                let right = winding_at(mx - nx, my - ny)? != 0;
                Some((left != right).then_some(left))
            };
            let pieces = ((len * 2.0).ceil() as usize).clamp(1, 4096);
            let examined = 'line: {
                let mut run: Option<(f32, bool)> = None;
                let mut previous: Option<(f32, Option<bool>)> = None;
                for i in 0..pieces {
                    let t = (i as f32 + 0.5) / pieces as f32;
                    let Some(side) = side_at(t) else {
                        break 'line false;
                    };
                    let changed_at = match previous {
                        None => Some(0.0),
                        Some((_, before)) if before == side => None,
                        Some((earlier, before)) => {
                            // Narrow down where the answer changes.
                            let (mut lo, mut hi) = (earlier, t);
                            for _ in 0..5 {
                                let mid = f32::midpoint(lo, hi);
                                let Some(here) = side_at(mid) else {
                                    break 'line false;
                                };
                                if here == before {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            Some(f32::midpoint(lo, hi))
                        }
                    };
                    if let Some(cut) = changed_at {
                        if let Some((start, inside_left)) = run.take() {
                            emit(start, cut, inside_left);
                        }
                        if let Some(inside_left) = side {
                            run = Some((cut, inside_left));
                        }
                    }
                    previous = Some((t, side));
                }
                if let Some((start, inside_left)) = run {
                    emit(start, 1.0, inside_left);
                }
                true
            };
            if !examined {
                // The budget ran out part way along: the pieces found so far
                // are taken back and the line is kept whole, unexamined,
                // like every line after it.
                self.edges.truncate(kept.0);
                self.edge_tags.truncate(kept.1);
                self.edges.push([x0, y0, x1, y1]);
                complete = false;
            }
        }
        complete
    }
}

impl Rasterizer {
    /// Computes a multi-channel signed distance field straight from an
    /// outline: three distances per texel, arranged so that the **median**
    /// of the three reproduces sharp corners where a single distance rounds
    /// them off under magnification.
    ///
    /// `out.data` holds `width * height * 3` bytes, RGB per texel; size,
    /// padding, encoding and the handling of bad arguments are those of
    /// [`Rasterizer::distance_field`]. Draw with `d = median(r, g, b)` in
    /// place of the single texel value.
    ///
    /// Each smooth stretch of the outline between two corners is given two
    /// of the three channels, neighbours sharing one, and each channel
    /// measures to the nearest edge that carries it, continued as a straight
    /// line past the corner it ends at. A repair pass then flattens the few
    /// texels where interpolating two channels would invent an edge.
    ///
    /// A field over 1024 texels on a side, or an outline too tangled to
    /// sort out within the work budget, gets the plain distance in all three
    /// channels instead, which is a valid field with rounded corners.
    pub fn multi_channel_distance_field(
        &mut self,
        outline: &Outline,
        scale: f32,
        spread: f32,
        out: &mut GlyphBitmap,
    ) {
        out.reset();
        match self.channel_field(outline, scale, spread, out) {
            Channels::Made => {}
            // Three channels were too much but one may not be. The boundary
            // filter is not run a second time once it has been: had it run
            // out of budget, it would only do so again.
            Channels::TryPlain { boundary_ready } => {
                out.reset();
                if self.plain_field(outline, scale, spread, boundary_ready, out) {
                    let grey = core::mem::take(&mut out.data);
                    out.data.reserve(grey.len() * 3);
                    out.data.extend(grey.iter().flat_map(|&v| [v, v, v]));
                } else {
                    out.reset();
                }
            }
            // Nothing to draw, or more outline than even the plain field
            // would accept.
            Channels::Refused => out.reset(),
        }
        self.trim();
    }

    /// The three-channel field into `out`, and what to do when it could not
    /// be made.
    fn channel_field(
        &mut self,
        outline: &Outline,
        scale: f32,
        spread: f32,
        out: &mut GlyphBitmap,
    ) -> Channels {
        let spread = sane_spread(spread);
        let pad = spread.ceil();
        let Some((x_lo, y_lo, w, h)) = pixel_box(outline, scale, 0.0, 0.0, pad) else {
            return Channels::Refused;
        };
        if w > MAX_MULTI_CHANNEL_SIDE || h > MAX_MULTI_CHANNEL_SIDE {
            return Channels::TryPlain {
                boundary_ready: false,
            };
        }
        if !self.flatten_for_field(outline, scale, x_lo, y_lo) {
            return Channels::Refused;
        }
        self.colour_lines(outline);
        let mut visits = 0u64;
        if self.fill_winding(w, h, &mut visits).is_none() {
            return Channels::Refused;
        }
        // From here on `winding` holds the fill and `edges` a boundary to
        // measure to: all that the plain field needs.
        let ready = Channels::TryPlain {
            boundary_ready: true,
        };
        if !self.keep_boundary(h, true) {
            return ready;
        }

        // Nearest edge per texel and channel, visiting only the texels
        // within `spread` of each edge.
        let none = Nearest {
            distance_squared: spread * spread,
            skew: 0.0,
            edge: u32::MAX,
        };
        self.nearest.clear();
        self.nearest.resize(w * h * 3, none);
        for (index, (&line, &tags)) in self.edges.iter().zip(&self.edge_tags).enumerate() {
            let [x0, y0, x1, y1] = line;
            let (dx, dy) = (x1 - x0, y1 - y0);
            let length = dx.hypot(dy);
            if not_positive(length) {
                continue;
            }
            let inv = 1.0 / (length * length);
            let band = Band::new(line, spread, w, h);
            for r in band.rows.clone() {
                let columns = band.columns(r);
                // Three channels a texel: three times the plain field's cost.
                visits += 3 * columns.len() as u64 + 1;
                if visits > MAX_FIELD_VISITS {
                    return ready;
                }
                let py = r as f32 + 0.5 - y0;
                for c in columns {
                    let px = c as f32 + 0.5 - x0;
                    let along = (px * dx + py * dy) * inv;
                    let t = along.clamp(0.0, 1.0);
                    let (ex, ey) = (px - t * dx, py - t * dy);
                    let d2 = ex * ex + ey * ey;
                    // Beside the edge the skew is 0; past an end it grows as
                    // the texel swings in line with the edge.
                    let skew = if along == t || not_positive(d2) {
                        0.0
                    } else {
                        ((ex * dx + ey * dy) / (length * d2.sqrt())).abs()
                    };
                    let Some(cell) = self.nearest.get_mut((r * w + c) * 3..(r * w + c) * 3 + 3)
                    else {
                        continue;
                    };
                    for (channel, best) in cell.iter_mut().enumerate() {
                        if tags & (1 << channel) != 0
                            && (d2 < best.distance_squared
                                || (d2 == best.distance_squared && skew < best.skew))
                        {
                            *best = Nearest {
                                distance_squared: d2,
                                skew,
                                edge: index as u32,
                            };
                        }
                    }
                }
            }
        }

        // Signed distance per channel. Edges are stored with the inside on
        // their positive side; past a corner the distance is taken to the
        // edge's straight continuation, which is what keeps corners sharp.
        let k = 0.5 / spread;
        let wstride = w + 1;
        self.field.clear();
        self.field.reserve(w * h);
        self.truth.clear();
        self.truth.reserve(w * h);
        for r in 0..h {
            for c in 0..w {
                let filled = self.winding.get(r * wstride + c).is_some_and(|&n| n != 0);
                let cell = [0, 1, 2].map(|channel| self.nearest[(r * w + c) * 3 + channel]);
                let mut texel = [0.0f32; 3];
                for (value, best) in texel.iter_mut().zip(cell) {
                    let far = if filled { spread } else { -spread };
                    let signed = match self.edges.get(best.edge as usize) {
                        None => far,
                        Some(&[x0, y0, x1, y1]) => {
                            let tags = self.edge_tags.get(best.edge as usize).copied();
                            let tags = tags.unwrap_or(WHITE);
                            let (dx, dy) = (x1 - x0, y1 - y0);
                            let length = dx.hypot(dy);
                            let (px, py) = (c as f32 + 0.5 - x0, r as f32 + 0.5 - y0);
                            let along = (px * dx + py * dy) / (length * length);
                            let across = (dx * py - dy * px) / length;
                            let past_corner = (along < 0.0 && tags & CORNER_AT_START != 0)
                                || (along > 1.0 && tags & CORNER_AT_END != 0);
                            if !across.is_finite() {
                                far
                            } else if (0.0..=1.0).contains(&along) || past_corner {
                                across
                            } else {
                                // Past a smooth joint: the true distance,
                                // on the side the fill says.
                                let d = best.distance_squared.sqrt();
                                if filled { d } else { -d }
                            }
                        }
                    };
                    *value = (0.5 + signed * k).clamp(0.0, 1.0);
                }
                // The plain distance: every edge carries two channels, so
                // the nearest edge of all is the nearest of some channel.
                let d = cell
                    .iter()
                    .fold(f32::INFINITY, |d, n| d.min(n.distance_squared))
                    .sqrt()
                    .min(spread);
                let signed = if filled { d } else { -d };
                let truth = (0.5 + signed * k).clamp(0.0, 1.0);
                // The channels may differ from the plain distance only near
                // the edge, where corners are drawn: fully within one texel
                // of it, not at all beyond two. Farther out every channel
                // is the plain distance, so outlines, glows and shadows
                // taken from other levels of the field stay clean.
                let weight = (2.0 - d).clamp(0.0, 1.0);
                self.field.push(texel.map(|v| truth + (v - truth) * weight));
                self.truth.push(truth);
            }
        }
        self.repair_field(w, h, spread);

        out.width = w as u32;
        out.height = h as u32;
        out.left = x_lo as i32;
        out.top = -(y_lo as i32);
        out.data.reserve(w * h * 3);
        for texel in &self.field {
            out.data.extend(texel.map(|v| (v * 255.0 + 0.5) as u8));
        }
        Channels::Made
    }

    /// Gives every flattened line its channels and corner flags: one colour
    /// per smooth stretch of each contour, changing at every corner.
    fn colour_lines(&mut self, outline: &Outline) {
        const CYCLE: [u8; 3] = [RED | BLUE, RED | GREEN, GREEN | BLUE];
        self.line_tags.clear();
        self.line_tags.resize(self.lines.len(), WHITE);
        let mut first_line = 0usize;
        for &end_segment in &outline.contour_ends {
            // The contour's lines are a contiguous run.
            let mut end_line = first_line;
            while self
                .line_segment
                .get(end_line)
                .is_some_and(|&s| s < end_segment)
            {
                end_line += 1;
            }
            let count = end_line - first_line;
            let range = first_line..end_line;
            first_line = end_line;
            if count == 0 {
                continue;
            }
            // A corner sits before line `k` when it starts a new segment
            // whose direction breaks from the one that ended before it.
            self.corners.clear();
            for k in range.clone() {
                let previous = if k == range.start {
                    range.end - 1
                } else {
                    k - 1
                };
                let (seg, before) = (self.line_segment[k], self.line_segment[previous]);
                if seg == before && count > 1 {
                    continue;
                }
                let (Some(a), Some(b)) = (
                    outline.segments.get(before as usize),
                    outline.segments.get(seg as usize),
                ) else {
                    continue;
                };
                // The angle between the direction the outline arrives with
                // and the one it leaves with.
                let (ax, ay) = tangent(a, true);
                let (bx, by) = tangent(b, false);
                let turn = (ax * by - ay * bx).abs().atan2(ax * bx + ay * by);
                if turn > CORNER_TURN {
                    self.corners.push(k);
                }
            }
            let cyclic = |k: usize| range.start + (k - range.start) % count;
            match self.corners.len() {
                0 => {}
                1 => {
                    // One corner (a teardrop): three stretches by length in
                    // lines, so that the corner still has two colours.
                    for j in 0..count {
                        let colour = [RED | BLUE, WHITE, RED | GREEN][(j * 3 / count).min(2)];
                        self.line_tags[cyclic(self.corners[0] + j)] = colour;
                    }
                }
                n => {
                    for run in 0..n {
                        // The last stretch must differ from the first, which
                        // it meets again at the contour's start.
                        let colour = if run == n - 1 && n % 3 == 1 {
                            CYCLE[1]
                        } else {
                            CYCLE[run % 3]
                        };
                        let (start, stop) = (self.corners[run], self.corners[(run + 1) % n]);
                        let length = (stop + count - start - 1) % count + 1;
                        for j in 0..length {
                            self.line_tags[cyclic(start + j)] = colour;
                        }
                    }
                }
            }
            for &k in &self.corners {
                self.line_tags[k] |= CORNER_AT_START;
                let previous = if k == range.start {
                    range.end - 1
                } else {
                    k - 1
                };
                self.line_tags[previous] |= CORNER_AT_END;
            }
        }
    }

    /// The winding number at a point, from the row buckets that
    /// `keep_boundary` built; `None`, without looking, once `budget` is
    /// spent. Each call costs one step plus one per line in the point's row.
    fn winding_at(&self, px: f32, py: f32, h: usize, budget: &mut i64) -> Option<i32> {
        if *budget <= 0 {
            return None;
        }
        *budget -= 1;
        if !(py >= 0.0 && py < h as f32) {
            return Some(0);
        }
        let r = py as usize;
        let (Some(&from), Some(&to)) = (self.row_start.get(r), self.row_start.get(r + 1)) else {
            return Some(0);
        };
        let row = self
            .row_lines
            .get(from as usize..to as usize)
            .unwrap_or(&[]);
        *budget -= row.len() as i64;
        let mut wn = 0;
        for &i in row {
            let Some(&[x0, y0, x1, y1]) = self.lines.get(i as usize) else {
                continue;
            };
            if (y0 <= py) != (y1 <= py) {
                let xc = x0 + (py - y0) / (y1 - y0) * (x1 - x0);
                if xc < px {
                    wn += if y1 > y0 { 1 } else { -1 };
                }
            }
        }
        Some(wn)
    }

    /// Gives every texel of the multi-channel field the plain distance in
    /// all three channels: a valid field with rounded corners.
    fn field_to_truth(&mut self) {
        for (texel, &truth) in self.field.iter_mut().zip(&self.truth) {
            *texel = [truth; 3];
        }
    }

    /// Checks the field against the outline where a renderer will sample
    /// it: at sixty-four points inside every block of four neighbouring
    /// texels that the edge could pass through. Where the interpolated
    /// median puts a point on the wrong side although the point is clearly
    /// away from the real edge, the four texels fall back to the plain
    /// distance in all three channels: a rounded corner there instead of a
    /// speck. If the check itself runs out of budget, every texel falls
    /// back.
    fn repair_field(&mut self, w: usize, h: usize, spread: f32) {
        const STEPS: [f32; 8] = [
            0.0625, 0.1875, 0.3125, 0.4375, 0.5625, 0.6875, 0.8125, 0.9375,
        ];
        // How far (as a field value) a point must be from the real edge
        // before a wrong side counts: a quarter of a texel.
        let slack = 0.25 * (0.5 / spread);
        let mut blocks = 0u32;
        let mut probes = MAX_PROBE_TESTS;
        for _ in 0..3 {
            self.clashes.clear();
            self.clashes.resize(w * h, false);
            for y in 0..h.saturating_sub(1) {
                for x in 0..w.saturating_sub(1) {
                    let i = y * w + x;
                    let corners = [i, i + 1, i + w, i + w + 1];
                    let texels = corners.map(|j| self.field[j]);
                    // Nothing to check where every channel of every texel
                    // is on the same side: no interpolation can cross.
                    let above = texels.iter().flatten().filter(|&&v| v > 0.5).count();
                    if above == 0 || above == 12 {
                        continue;
                    }
                    blocks += 1;
                    if blocks > MAX_REPAIR_BLOCKS {
                        self.field_to_truth();
                        return;
                    }
                    let truths = corners.map(|j| self.truth[j]);
                    'block: for v in STEPS {
                        for u in STEPS {
                            let weights =
                                [(1.0 - u) * (1.0 - v), u * (1.0 - v), (1.0 - u) * v, u * v];
                            let mut mixed = [0.0f32; 3];
                            let mut truth = 0.0f32;
                            for k in 0..4 {
                                truth += truths[k] * weights[k];
                                for (m, t) in mixed.iter_mut().zip(texels[k]) {
                                    *m += t * weights[k];
                                }
                            }
                            // Only where the three channels and the plain
                            // distance disagree is there anything to settle,
                            // and the outline itself settles it.
                            let drawn = median(mixed) > 0.5;
                            if (truth - 0.5).abs() <= slack || drawn == (truth > 0.5) {
                                continue;
                            }
                            let (px, py) = (x as f32 + 0.5 + u, y as f32 + 0.5 + v);
                            // The budget is charged probe by probe: a block
                            // makes up to 64, each costing its row's lines.
                            let Some(winding) = self.winding_at(px, py, h, &mut probes) else {
                                self.field_to_truth();
                                return;
                            };
                            let inside = winding != 0;
                            if drawn != inside {
                                for j in corners {
                                    self.clashes[j] = true;
                                }
                                break 'block;
                            }
                        }
                    }
                }
            }
            let mut any = false;
            for ((texel, &clash), &truth) in
                self.field.iter_mut().zip(&self.clashes).zip(&self.truth)
            {
                if clash && *texel != [truth; 3] {
                    *texel = [truth; 3];
                    any = true;
                }
            }
            if !any {
                break;
            }
        }
    }
}
