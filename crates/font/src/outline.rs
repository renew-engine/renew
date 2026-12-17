//! Glyph outlines as plain segments.

/// A point in font units (y up) or, after scaling, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: f32,
    /// Vertical coordinate.
    pub y: f32,
}

impl Point {
    /// A point from its coordinates.
    #[inline]
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub(crate) fn mid(self, o: Self) -> Self {
        Self::new(f32::midpoint(self.x, o.x), f32::midpoint(self.y, o.y))
    }
}

/// An axis-aligned box in font units (y up).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    /// Left edge.
    pub x_min: f32,
    /// Bottom edge.
    pub y_min: f32,
    /// Right edge.
    pub x_max: f32,
    /// Top edge.
    pub y_max: f32,
}

/// One piece of a contour. Every segment starts where the previous one ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    /// A straight line from the first point to the second.
    Line(Point, Point),
    /// A quadratic Bézier: start, control, end.
    Quad(Point, Point, Point),
    /// A cubic Bézier: start, two controls, end.
    Cubic(Point, Point, Point, Point),
}

impl Segment {
    /// The point the segment starts at.
    #[inline]
    #[must_use]
    pub fn start(&self) -> Point {
        match *self {
            Self::Line(a, _) | Self::Quad(a, _, _) | Self::Cubic(a, _, _, _) => a,
        }
    }

    /// The segment's defining points and how many of them there are.
    #[inline]
    pub(crate) fn points(&self) -> ([Point; 4], usize) {
        match *self {
            Self::Line(a, b) => ([a, b, b, b], 2),
            Self::Quad(a, b, c) => ([a, b, c, c], 3),
            Self::Cubic(a, b, c, d) => ([a, b, c, d], 4),
        }
    }

    /// The point the segment ends at.
    #[inline]
    #[must_use]
    pub fn end(&self) -> Point {
        match *self {
            Self::Line(_, b) | Self::Quad(_, _, b) | Self::Cubic(_, _, _, b) => b,
        }
    }
}

/// A glyph's shape: closed contours made of lines and Bézier curves, in font
/// units with y up. Filled by the non-zero winding rule.
///
/// Reuse one `Outline` across glyphs: [`Outline::clear`] keeps the storage.
#[derive(Clone, Debug, Default)]
pub struct Outline {
    /// Every segment of every contour, contour after contour.
    pub segments: Vec<Segment>,
    /// For each closed contour, the index one past its last segment.
    pub contour_ends: Vec<u32>,
    start: Point,
    current: Point,
    open: bool,
    /// Decoder scratch: the raw points of the glyph being decoded.
    pub(crate) points: Vec<(Point, bool)>,
}

impl Outline {
    /// An empty outline.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes every segment, keeping the allocations.
    pub fn clear(&mut self) {
        self.segments.clear();
        self.contour_ends.clear();
        self.points.clear();
        self.open = false;
    }

    /// True when the outline has no segments (a space, for instance).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Starts a new contour at `p`, closing the previous one if it is open.
    pub fn move_to(&mut self, p: Point) {
        self.close();
        self.start = p;
        self.current = p;
        self.open = true;
    }

    /// Adds a straight line from the current point to `p`.
    pub fn line_to(&mut self, p: Point) {
        if p != self.current {
            self.segments.push(Segment::Line(self.current, p));
            self.current = p;
        }
    }

    /// Adds a quadratic Bézier from the current point through control `c` to `p`.
    pub fn quad_to(&mut self, c: Point, p: Point) {
        self.segments.push(Segment::Quad(self.current, c, p));
        self.current = p;
    }

    /// Adds a cubic Bézier from the current point through controls `c1`, `c2` to `p`.
    pub fn cubic_to(&mut self, c1: Point, c2: Point, p: Point) {
        self.segments.push(Segment::Cubic(self.current, c1, c2, p));
        self.current = p;
    }

    /// Closes the open contour with a straight line back to its start.
    pub fn close(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        let start = self.start;
        self.line_to(start);
        let end = self.segments.len() as u32;
        if self.contour_ends.last().copied().unwrap_or(0) != end {
            self.contour_ends.push(end);
        }
    }

    /// The box around every control point, or `None` for an empty outline
    /// and for an outline holding a coordinate that is not finite (such an
    /// outline cannot be drawn, and nothing downstream will try).
    ///
    /// Control points bound their curves, so the box is conservative: it
    /// always contains the shape and is at most slightly larger.
    #[must_use]
    pub fn bounds(&self) -> Option<Bounds> {
        let first = self.segments.first()?.start();
        let mut b = Bounds {
            x_min: first.x,
            y_min: first.y,
            x_max: first.x,
            y_max: first.y,
        };
        // Comparisons skip a value that is not a number, so finiteness is
        // tracked separately: the sum of every coordinate is finite exactly
        // when each of them is (absurdly large ones aside, which also have
        // no place in a box).
        let mut finite = true;
        for segment in &self.segments {
            let (points, count) = segment.points();
            for p in &points[..count] {
                finite &= p.x.is_finite() && p.y.is_finite();
                b.x_min = b.x_min.min(p.x);
                b.y_min = b.y_min.min(p.y);
                b.x_max = b.x_max.max(p.x);
                b.y_max = b.y_max.max(p.y);
            }
        }
        finite.then_some(b)
    }

    /// True when every coordinate is finite and no farther than `limit`
    /// from the origin on either axis.
    pub(crate) fn fits_within(&self, limit: f32) -> bool {
        self.segments.iter().all(|segment| {
            let (points, count) = segment.points();
            points[..count]
                .iter()
                .all(|p| p.x.abs() <= limit && p.y.abs() <= limit)
        })
    }

    /// Moves every segment from index `from` on by (`dx`, `dy`).
    pub(crate) fn translate_from(&mut self, from: usize, dx: f32, dy: f32) {
        let shift = |p: &mut Point| {
            p.x += dx;
            p.y += dy;
        };
        for s in self.segments.iter_mut().skip(from) {
            match s {
                Segment::Line(a, b) => {
                    shift(a);
                    shift(b);
                }
                Segment::Quad(a, b, c) => {
                    shift(a);
                    shift(b);
                    shift(c);
                }
                Segment::Cubic(a, b, c, d) => {
                    shift(a);
                    shift(b);
                    shift(c);
                    shift(d);
                }
            }
        }
    }
}
