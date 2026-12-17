//! Parametric curves over `t` in `[0, 1]`, and arc-length tables that
//! turn a parameter into a distance and back.
//!
//! A [`Curve`] is the mathematical object. To ride along one — sample by
//! distance, get an orientation, sweep a shape — turn it into a
//! [`crate::path::Path`].

use renew_math::Vec3;

use crate::MAX_SAMPLES;
use crate::util::{TAU, rotate_about, unit_or};

/// A curve in space parameterised over `t` in `[0, 1]`.
pub trait Curve {
    /// The point at `t`.
    fn position(&self, t: f32) -> Vec3;
    /// The rate of change of position with `t` (not unit length).
    fn derivative(&self, t: f32) -> Vec3;

    /// The unit direction of travel at `t`. Where the derivative
    /// vanishes (a cusp, a doubled control point) the direction is taken
    /// from the points just before and after.
    fn tangent(&self, t: f32) -> Vec3 {
        unit_tangent(self, t)
    }

    /// The curve's length in metres, measured with 256 chords (see
    /// [`ArcLengthTable`] for a finer measure).
    fn length(&self) -> f32 {
        ArcLengthTable::build(self, 256).length()
    }

    /// The parameter of the point on the curve nearest to `point`: the
    /// best of 64 evenly spaced samples, refined by bisection. A curve
    /// that passes close to the point more than once gives one of the
    /// nearest passes.
    fn closest_t(&self, point: Vec3) -> f32 {
        let samples = 64;
        let distance = |t: f32| (self.position(t) - point).length_squared();
        let mut best = 0.0;
        let mut best_distance = f32::INFINITY;
        for i in 0..=samples {
            let t = i as f32 / samples as f32;
            let d = distance(t);
            if d < best_distance {
                best_distance = d;
                best = t;
            }
        }
        // Narrow the bracket around the best sample by thirds.
        let (mut low, mut high) = (
            (best - 1.0 / samples as f32).max(0.0),
            (best + 1.0 / samples as f32).min(1.0),
        );
        for _ in 0..40 {
            let (a, b) = (low + (high - low) / 3.0, high - (high - low) / 3.0);
            if distance(a) <= distance(b) {
                high = b;
            } else {
                low = a;
            }
        }
        f32::midpoint(low, high)
    }
}

/// A straight segment from `a` to `b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    /// Start.
    pub a: Vec3,
    /// End.
    pub b: Vec3,
}

impl Curve for Line {
    fn position(&self, t: f32) -> Vec3 {
        self.a.lerp(self.b, t)
    }

    fn derivative(&self, _t: f32) -> Vec3 {
        self.b - self.a
    }
}

/// Splits `t` over `segments` equal spans: the span's number and the
/// position within it.
fn span(t: f32, segments: usize) -> (usize, f32) {
    if segments == 0 {
        return (0, 0.0);
    }
    // A parameter that is NaN counts as zero.
    let scaled = crate::util::clamp(t, 0.0, 1.0) * segments as f32;
    let at = (scaled.floor() as usize).min(segments - 1);
    (at, scaled - at as f32)
}

/// Straight segments through a list of points; each segment takes an
/// equal share of `t` whatever its length.
#[derive(Clone, Debug, PartialEq)]
pub struct Polyline {
    /// The corners, in order.
    pub points: Vec<Vec3>,
    /// Whether the last point joins back to the first.
    pub closed: bool,
}

impl Polyline {
    fn segments(&self) -> usize {
        match self.points.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n - 1,
        }
    }

    fn ends(&self, at: usize) -> (Vec3, Vec3) {
        let n = self.points.len();
        (self.points[at % n], self.points[(at + 1) % n])
    }
}

impl Curve for Polyline {
    fn position(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return self.points.first().copied().unwrap_or(Vec3::ZERO);
        }
        let (at, u) = span(t, segments);
        let (a, b) = self.ends(at);
        a.lerp(b, u)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return Vec3::ZERO;
        }
        let (at, _) = span(t, segments);
        let (a, b) = self.ends(at);
        (b - a) * segments as f32
    }
}

/// A circular arc: `start` (the vector from the centre to the first
/// point, whose length is the radius) swept through `angle` radians
/// about `axis`, counter-clockwise seen from the axis's tip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arc {
    /// Centre of the circle.
    pub center: Vec3,
    /// Unit axis the arc turns about.
    pub axis: Vec3,
    /// From the centre to the arc's first point.
    pub start: Vec3,
    /// Signed sweep in radians; a full turn is a circle.
    pub angle: f32,
}

impl Arc {
    /// The arc that starts at `a`, passes through `b` and ends at `c`, or
    /// `None` when the three are collinear.
    #[must_use]
    pub fn through(a: Vec3, b: Vec3, c: Vec3) -> Option<Self> {
        let (ab, ac) = (b - a, c - a);
        let normal = ab.cross(ac);
        let area = normal.length_squared();
        if area <= 1e-20 {
            return None;
        }
        // Circumcentre relative to `a`.
        let offset = (normal.cross(ab) * ac.length_squared()
            + ac.cross(normal) * ab.length_squared())
            / (2.0 * area);
        let center = a + offset;
        let axis = normal.try_normalize()?;
        let (start, end) = (a - center, c - center);
        let mut angle = axis.dot(start.cross(end)).atan2(start.dot(end));
        if angle <= 0.0 {
            angle += TAU;
        }
        Some(Self {
            center,
            axis,
            start,
            angle,
        })
    }
}

impl Curve for Arc {
    fn position(&self, t: f32) -> Vec3 {
        self.center + rotate_about(self.start, self.axis, self.angle * t)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        self.axis
            .cross(rotate_about(self.start, self.axis, self.angle * t))
            * self.angle
    }
}

/// A quadratic Bézier curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadraticBezier {
    /// Start point.
    pub p0: Vec3,
    /// Control point.
    pub p1: Vec3,
    /// End point.
    pub p2: Vec3,
}

impl QuadraticBezier {
    /// The same curve as a cubic.
    #[must_use]
    pub fn to_cubic(&self) -> CubicBezier {
        CubicBezier {
            p0: self.p0,
            p1: self.p0 + (self.p1 - self.p0) * (2.0 / 3.0),
            p2: self.p2 + (self.p1 - self.p2) * (2.0 / 3.0),
            p3: self.p2,
        }
    }
}

impl Curve for QuadraticBezier {
    fn position(&self, t: f32) -> Vec3 {
        let u = 1.0 - t;
        self.p0 * (u * u) + self.p1 * (2.0 * u * t) + self.p2 * (t * t)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        (self.p1 - self.p0) * (2.0 * (1.0 - t)) + (self.p2 - self.p1) * (2.0 * t)
    }
}

/// A cubic Bézier curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBezier {
    /// Start point.
    pub p0: Vec3,
    /// First control point.
    pub p1: Vec3,
    /// Second control point.
    pub p2: Vec3,
    /// End point.
    pub p3: Vec3,
}

impl CubicBezier {
    /// The two cubics that together trace this one, split at `t`.
    #[must_use]
    pub fn split(&self, t: f32) -> (Self, Self) {
        let ab = self.p0.lerp(self.p1, t);
        let bc = self.p1.lerp(self.p2, t);
        let cd = self.p2.lerp(self.p3, t);
        let abc = ab.lerp(bc, t);
        let bcd = bc.lerp(cd, t);
        let mid = abc.lerp(bcd, t);
        (
            Self {
                p0: self.p0,
                p1: ab,
                p2: abc,
                p3: mid,
            },
            Self {
                p0: mid,
                p1: bcd,
                p2: cd,
                p3: self.p3,
            },
        )
    }
}

impl Curve for CubicBezier {
    fn position(&self, t: f32) -> Vec3 {
        let u = 1.0 - t;
        self.p0 * (u * u * u)
            + self.p1 * (3.0 * u * u * t)
            + self.p2 * (3.0 * u * t * t)
            + self.p3 * (t * t * t)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let u = 1.0 - t;
        (self.p1 - self.p0) * (3.0 * u * u)
            + (self.p2 - self.p1) * (6.0 * u * t)
            + (self.p3 - self.p2) * (3.0 * t * t)
    }
}

/// One knot of a [`BezierSpline`]: a point the curve passes through and
/// the two handles that shape it on either side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BezierKnot {
    /// The point on the curve.
    pub position: Vec3,
    /// Offset from the point to the control point on the incoming side.
    pub handle_in: Vec3,
    /// Offset from the point to the control point on the outgoing side.
    pub handle_out: Vec3,
}

/// A chain of cubic Bézier segments through a list of knots, each with
/// its own pair of handles — the hand-authored spline of level editors.
/// Handles that mirror each other make the curve smooth through a knot;
/// handles that do not make a corner. Each segment takes an equal share
/// of `t`.
#[derive(Clone, Debug, PartialEq)]
pub struct BezierSpline {
    /// The knots, in order.
    pub knots: Vec<BezierKnot>,
    /// Whether the last knot joins back to the first.
    pub closed: bool,
}

impl BezierSpline {
    /// A smooth spline through `points`, with every knot's handles
    /// mirrored and sized from its neighbours (a sixth of the way from
    /// the previous point to the next).
    #[must_use]
    pub fn smooth(points: &[Vec3], closed: bool) -> Self {
        let n = points.len();
        let knots = (0..n)
            .map(|i| {
                let (before, after) = if closed && n > 2 {
                    (points[(i + n - 1) % n], points[(i + 1) % n])
                } else {
                    (points[i.saturating_sub(1)], points[(i + 1).min(n - 1)])
                };
                let handle = (after - before) / 6.0;
                BezierKnot {
                    position: points[i],
                    handle_in: -handle,
                    handle_out: handle,
                }
            })
            .collect();
        Self { knots, closed }
    }

    /// How many Bézier segments the spline has.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        match self.knots.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n - 1,
        }
    }

    /// Segment `at` as a cubic Bézier, or `None` past the last one.
    #[must_use]
    pub fn segment(&self, at: usize) -> Option<CubicBezier> {
        if at >= self.segment_count() {
            return None;
        }
        let (a, b) = (self.knots[at], self.knots[(at + 1) % self.knots.len()]);
        Some(CubicBezier {
            p0: a.position,
            p1: a.position + a.handle_out,
            p2: b.position + b.handle_in,
            p3: b.position,
        })
    }
}

impl Curve for BezierSpline {
    fn position(&self, t: f32) -> Vec3 {
        let (at, u) = span(t, self.segment_count());
        self.segment(at).map_or_else(
            || self.knots.first().map_or(Vec3::ZERO, |knot| knot.position),
            |segment| segment.position(u),
        )
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let segments = self.segment_count();
        let (at, u) = span(t, segments);
        self.segment(at).map_or(Vec3::ZERO, |segment| {
            segment.derivative(u) * segments as f32
        })
    }
}

/// A cubic Hermite segment: two points and the derivative at each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hermite {
    /// Start point.
    pub p0: Vec3,
    /// Derivative at the start.
    pub m0: Vec3,
    /// End point.
    pub p1: Vec3,
    /// Derivative at the end.
    pub m1: Vec3,
}

impl Curve for Hermite {
    fn position(&self, t: f32) -> Vec3 {
        let (t2, t3) = (t * t, t * t * t);
        self.p0 * (2.0 * t3 - 3.0 * t2 + 1.0)
            + self.m0 * (t3 - 2.0 * t2 + t)
            + self.p1 * (-2.0 * t3 + 3.0 * t2)
            + self.m1 * (t3 - t2)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let t2 = t * t;
        self.p0 * (6.0 * t2 - 6.0 * t)
            + self.m0 * (3.0 * t2 - 4.0 * t + 1.0)
            + self.p1 * (-6.0 * t2 + 6.0 * t)
            + self.m1 * (3.0 * t2 - 2.0 * t)
    }
}

/// A Catmull-Rom spline through every point. `alpha` chooses the knot
/// spacing: `0` uniform, `0.5` centripetal (no cusps or self-crossings
/// within a segment), `1` chordal. Each span between two points takes an
/// equal share of `t`.
#[derive(Clone, Debug, PartialEq)]
pub struct CatmullRom {
    /// The points the curve passes through.
    pub points: Vec<Vec3>,
    /// Whether the curve joins back to its first point.
    pub closed: bool,
    /// Knot spacing exponent.
    pub alpha: f32,
}

impl CatmullRom {
    /// The centripetal spline through `points`.
    #[must_use]
    pub fn centripetal(points: Vec<Vec3>, closed: bool) -> Self {
        Self {
            points,
            closed,
            alpha: 0.5,
        }
    }

    fn segments(&self) -> usize {
        match self.points.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n - 1,
        }
    }

    /// Control point `i`, wrapping when closed and extrapolating one
    /// phantom point past each end when open.
    fn point(&self, i: isize) -> Vec3 {
        let n = self.points.len() as isize;
        if self.closed {
            return self.points[i.rem_euclid(n) as usize];
        }
        if i < 0 {
            self.points[0] * 2.0 - self.points[1.min(n as usize - 1)]
        } else if i >= n {
            self.points[n as usize - 1] * 2.0 - self.points[(n as usize).saturating_sub(2)]
        } else {
            self.points[i as usize]
        }
    }

    /// The Hermite form of span `at`.
    fn hermite(&self, at: usize) -> Hermite {
        let i = at as isize;
        let (p0, p1, p2, p3) = (
            self.point(i - 1),
            self.point(i),
            self.point(i + 1),
            self.point(i + 2),
        );
        let knot = |a: Vec3, b: Vec3| (b - a).length().powf(self.alpha).max(1e-6);
        let (d0, d1, d2) = (knot(p0, p1), knot(p1, p2), knot(p2, p3));
        let m1 = ((p1 - p0) / d0 - (p2 - p0) / (d0 + d1) + (p2 - p1) / d1) * d1;
        let m2 = ((p2 - p1) / d1 - (p3 - p1) / (d1 + d2) + (p3 - p2) / d2) * d1;
        Hermite {
            p0: p1,
            m0: m1,
            p1: p2,
            m1: m2,
        }
    }
}

impl Curve for CatmullRom {
    fn position(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return self.points.first().copied().unwrap_or(Vec3::ZERO);
        }
        let (at, u) = span(t, segments);
        self.hermite(at).position(u)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return Vec3::ZERO;
        }
        let (at, u) = span(t, segments);
        self.hermite(at).derivative(u) * segments as f32
    }
}

/// A uniform cubic B-spline: a smooth (curvature-continuous) curve that
/// is pulled toward its control points without passing through them. An
/// open spline is clamped so it starts at the first control point and
/// ends at the last.
#[derive(Clone, Debug, PartialEq)]
pub struct BSpline {
    /// Control points.
    pub points: Vec<Vec3>,
    /// Whether the control polygon wraps around.
    pub closed: bool,
}

impl BSpline {
    fn segments(&self) -> usize {
        match self.points.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n + 1,
        }
    }

    /// The four control points of span `at`.
    fn window(&self, at: usize) -> [Vec3; 4] {
        let n = self.points.len() as isize;
        let pick = |i: isize| -> Vec3 {
            if self.closed {
                self.points[i.rem_euclid(n) as usize]
            } else {
                self.points[i.clamp(0, n - 1) as usize]
            }
        };
        let i = at as isize;
        if self.closed {
            [pick(i - 1), pick(i), pick(i + 1), pick(i + 2)]
        } else {
            [pick(i - 2), pick(i - 1), pick(i), pick(i + 1)]
        }
    }
}

impl Curve for BSpline {
    fn position(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return self.points.first().copied().unwrap_or(Vec3::ZERO);
        }
        let (at, u) = span(t, segments);
        let [a, b, c, d] = self.window(at);
        let (u2, u3) = (u * u, u * u * u);
        let w = 1.0 - u;
        (a * (w * w * w)
            + b * (3.0 * u3 - 6.0 * u2 + 4.0)
            + c * (-3.0 * u3 + 3.0 * u2 + 3.0 * u + 1.0)
            + d * u3)
            / 6.0
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let segments = self.segments();
        if segments == 0 {
            return Vec3::ZERO;
        }
        let (at, u) = span(t, segments);
        let [a, b, c, d] = self.window(at);
        let u2 = u * u;
        let w = 1.0 - u;
        (a * (-(w * w)) + b * (3.0 * u2 - 4.0 * u) + c * (-3.0 * u2 + 2.0 * u + 1.0) + d * u2)
            * (0.5 * segments as f32)
    }
}

/// A helix: `start` (from the axis to the first point) turned `turns`
/// times about `axis` while climbing `rise` along it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Helix {
    /// A point on the axis, level with the start.
    pub center: Vec3,
    /// Unit axis.
    pub axis: Vec3,
    /// From the axis to the first point; its length is the radius.
    pub start: Vec3,
    /// Signed number of turns, counter-clockwise seen from the axis's tip.
    pub turns: f32,
    /// Distance climbed along the axis over the whole curve.
    pub rise: f32,
}

impl Curve for Helix {
    fn position(&self, t: f32) -> Vec3 {
        self.center
            + rotate_about(self.start, self.axis, TAU * self.turns * t)
            + self.axis * (self.rise * t)
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let radial = rotate_about(self.start, self.axis, TAU * self.turns * t);
        self.axis.cross(radial) * (TAU * self.turns) + self.axis * self.rise
    }
}

/// The curve a rope, chain or cable of a given length hangs in between
/// two fixed points (a catenary), parameterised evenly by horizontal
/// distance from the first point to the second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Catenary {
    a: Vec3,
    /// Unit horizontal direction from `a` toward `b`, and the span.
    along: Vec3,
    span: f32,
    up: Vec3,
    /// The curve is `scale * cosh((x - shift) / scale) + lift` above `a`;
    /// a zero scale marks a straight line (a taut rope), `rise` its
    /// height gain.
    scale: f32,
    shift: f32,
    lift: f32,
    rise: f32,
}

impl Catenary {
    /// The curve of a rope `length` metres long hung from `a` to `b`,
    /// with `down` the direction things fall (normally `-Y`). A rope no
    /// longer than the straight distance is taut: a straight line. Ends
    /// directly above one another leave nothing to hang between; that
    /// too gives the straight line.
    #[must_use]
    pub fn new(a: Vec3, b: Vec3, length: f32, down: Vec3) -> Self {
        let up = unit_or(-down, Vec3::Y);
        let delta = b - a;
        let rise = delta.dot(up);
        let flat = delta - up * rise;
        let span = flat.length();
        let straight = Self {
            a,
            along: unit_or(flat, Vec3::X),
            span,
            up,
            scale: 0.0,
            shift: 0.0,
            lift: 0.0,
            rise,
        };
        let slack = length * length - rise * rise;
        if span <= 1e-6 || slack <= span * span * (1.0 + 1e-6) {
            return straight;
        }
        // Solve sinh(x) / x = k for x = span / (2 * scale) by Newton's
        // method, from a starting point good for both slight and deep sag.
        let k = slack.sqrt() / span;
        let mut x = if k < 3.0 {
            (6.0 * (k - 1.0)).sqrt()
        } else {
            (2.0 * k).ln() + (2.0 * k).ln().ln()
        };
        for _ in 0..24 {
            let f = x.sinh() / x - k;
            let slope = (x * x.cosh() - x.sinh()) / (x * x);
            let next = x - f / slope;
            if !next.is_finite() || next <= 0.0 {
                break;
            }
            let done = (next - x).abs() < 1e-7 * x;
            x = next;
            if done {
                break;
            }
        }
        let scale = span / (2.0 * x);
        let shift = 0.5 * span - scale * (rise / length).atanh();
        let lift = -scale * (-shift / scale).cosh();
        if !(scale.is_finite() && shift.is_finite() && lift.is_finite()) {
            return straight;
        }
        Self {
            scale,
            shift,
            lift,
            ..straight
        }
    }

    /// The lowest point of the curve (one of the ends when the rope does
    /// not dip below them).
    #[must_use]
    pub fn lowest(&self) -> Vec3 {
        if self.scale <= 0.0 || self.span <= 0.0 {
            return if self.rise < 0.0 {
                self.position(1.0)
            } else {
                self.a
            };
        }
        self.position((self.shift / self.span).clamp(0.0, 1.0))
    }
}

impl Curve for Catenary {
    fn position(&self, t: f32) -> Vec3 {
        let x = self.span * t;
        let height = if self.scale > 0.0 {
            self.scale * ((x - self.shift) / self.scale).cosh() + self.lift
        } else {
            self.rise * t
        };
        self.a + self.along * x + self.up * height
    }

    fn derivative(&self, t: f32) -> Vec3 {
        let slope = if self.scale > 0.0 {
            ((self.span * t - self.shift) / self.scale).sinh() * self.span
        } else {
            self.rise
        };
        self.along * self.span + self.up * slope
    }
}

/// A lookup table from parameter to distance along a curve and back.
///
/// The curve is measured as a chain of `samples` chords at equal steps of
/// `t`, so lengths are slight underestimates that converge with the
/// sample count (the error falls with its square on a smooth curve).
#[derive(Clone, Debug, PartialEq)]
pub struct ArcLengthTable {
    /// Cumulative distance at `t = i / (len - 1)`.
    lengths: Vec<f32>,
}

impl ArcLengthTable {
    /// Measures `curve` with `samples` chords (at least one, at most
    /// [`MAX_SAMPLES`]).
    #[must_use]
    pub fn build(curve: &(impl Curve + ?Sized), samples: u32) -> Self {
        let samples = samples.clamp(1, MAX_SAMPLES as u32);
        let mut lengths = Vec::with_capacity(samples as usize + 1);
        let mut previous = curve.position(0.0);
        let mut total = 0.0;
        lengths.push(0.0);
        for i in 1..=samples {
            let point = curve.position(i as f32 / samples as f32);
            // A stretch that cannot be measured (a curve that returns
            // NaN, or runs off to infinity) counts for nothing.
            let chord = (point - previous).length();
            if (total + chord).is_finite() {
                total += chord;
            }
            lengths.push(total);
            previous = point;
        }
        Self { lengths }
    }

    /// The curve's whole length.
    #[must_use]
    pub fn length(&self) -> f32 {
        self.lengths.last().copied().unwrap_or(0.0)
    }

    /// The parameter at which the curve has covered `distance`, clamped
    /// to the curve's ends.
    #[must_use]
    pub fn t_at_distance(&self, distance: f32) -> f32 {
        let spans = self.lengths.len() - 1;
        if !(distance > 0.0) || spans == 0 {
            return 0.0;
        }
        if distance >= self.length() {
            return 1.0;
        }
        let upper = self
            .lengths
            .partition_point(|&d| d < distance)
            .clamp(1, spans);
        let (low, high) = (self.lengths[upper - 1], self.lengths[upper]);
        // `low < distance <= high`, so the chord has length.
        let within = (distance - low) / (high - low).max(f32::MIN_POSITIVE);
        ((upper - 1) as f32 + within) / spans as f32
    }

    /// The distance the curve has covered at parameter `t`.
    #[must_use]
    pub fn distance_at_t(&self, t: f32) -> f32 {
        let spans = self.lengths.len() - 1;
        let (at, u) = span(t, spans);
        self.lengths[at] + (self.lengths[at + 1] - self.lengths[at]) * u
    }
}

/// The unit tangent of a curve at `t`, falling back to a finite
/// difference where the derivative vanishes (a cusp or a doubled control
/// point).
pub(crate) fn unit_tangent(curve: &(impl Curve + ?Sized), t: f32) -> Vec3 {
    if let Some(tangent) = curve.derivative(t).try_normalize() {
        return tangent;
    }
    let (a, b) = ((t - 1e-3).max(0.0), (t + 1e-3).min(1.0));
    unit_or(curve.position(b) - curve.position(a), Vec3::Z)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3, tolerance: f32) -> bool {
        (a - b).length() <= tolerance
    }

    /// Checks `derivative` against a central difference of `position`.
    fn derivative_matches(curve: &dyn Curve) {
        for i in 1..20 {
            let t = i as f32 / 20.0 + 0.013;
            let h = 1e-3;
            let numeric = (curve.position(t + h) - curve.position(t - h)) / (2.0 * h);
            let exact = curve.derivative(t);
            assert!(
                close(numeric, exact, 0.02 * exact.length().max(1.0)),
                "t {t}: {numeric:?} vs {exact:?}"
            );
        }
    }

    #[test]
    fn derivatives_agree_with_finite_differences() {
        let points = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 2.0, 0.0),
            Vec3::new(3.0, 2.0, 1.0),
            Vec3::new(4.0, 0.0, 2.0),
            Vec3::new(6.0, 1.0, 0.0),
        ];
        derivative_matches(&CubicBezier {
            p0: points[0],
            p1: points[1],
            p2: points[2],
            p3: points[3],
        });
        derivative_matches(&QuadraticBezier {
            p0: points[0],
            p1: points[1],
            p2: points[2],
        });
        derivative_matches(&Hermite {
            p0: points[0],
            m0: points[1],
            p1: points[2],
            m1: points[3],
        });
        derivative_matches(&CatmullRom::centripetal(points.clone(), false));
        derivative_matches(&CatmullRom::centripetal(points.clone(), true));
        derivative_matches(&BSpline {
            points: points.clone(),
            closed: false,
        });
        derivative_matches(&BSpline {
            points: points.clone(),
            closed: true,
        });
        derivative_matches(&BezierSpline::smooth(&points, false));
        derivative_matches(&BezierSpline::smooth(&points, true));
        derivative_matches(&Helix {
            center: Vec3::ZERO,
            axis: Vec3::Y,
            start: Vec3::new(2.0, 0.0, 0.0),
            turns: 1.5,
            rise: 3.0,
        });
    }

    #[test]
    fn splines_hit_the_points_they_promise() {
        let points = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 2.0, 0.0),
            Vec3::new(3.0, 2.0, 1.0),
            Vec3::new(4.0, 0.0, 2.0),
        ];
        let spline = CatmullRom::centripetal(points.clone(), false);
        for (i, &p) in points.iter().enumerate() {
            assert!(close(spline.position(i as f32 / 3.0), p, 1e-4));
        }
        let clamped = BSpline {
            points: points.clone(),
            closed: false,
        };
        assert!(close(clamped.position(0.0), points[0], 1e-5));
        assert!(close(clamped.position(1.0), points[3], 1e-5));
        let bezier = CubicBezier {
            p0: points[0],
            p1: points[1],
            p2: points[2],
            p3: points[3],
        };
        let (left, right) = bezier.split(0.3);
        assert!(close(left.position(0.5), bezier.position(0.15), 1e-5));
        assert!(close(right.position(0.5), bezier.position(0.65), 1e-5));
        let authored = BezierSpline::smooth(&points, false);
        assert_eq!(authored.segment_count(), 3);
        for (i, &p) in points.iter().enumerate() {
            assert!(close(authored.position(i as f32 / 3.0), p, 1e-5));
        }
        // Mirrored handles: the direction is the same either side of a knot.
        let (before, after) = (
            authored.tangent(1.0 / 3.0 - 1e-4),
            authored.tangent(1.0 / 3.0 + 1e-4),
        );
        assert!(before.dot(after) > 0.9999);
        let quadratic = QuadraticBezier {
            p0: points[0],
            p1: points[1],
            p2: points[2],
        };
        assert!(close(
            quadratic.to_cubic().position(0.4),
            quadratic.position(0.4),
            1e-5
        ));
    }

    #[test]
    fn a_hanging_rope_has_its_length_and_its_ends() {
        let (a, b) = (Vec3::new(1.0, 5.0, 2.0), Vec3::new(9.0, 8.0, -4.0));
        for length in [10.5, 12.0, 20.0, 60.0] {
            let rope = Catenary::new(a, b, length, -Vec3::Y);
            assert!(close(rope.position(0.0), a, 1e-4));
            assert!(
                close(rope.position(1.0), b, 2e-3 * length),
                "{length}: {:?}",
                rope.position(1.0)
            );
            let measured = ArcLengthTable::build(&rope, 2000).length();
            assert!(
                (measured - length).abs() < 2e-3 * length,
                "{length} m rope measures {measured}"
            );
            derivative_matches(&rope);
            // It hangs below the straight line between its ends.
            let middle = rope.position(0.5);
            assert!(middle.y < a.lerp(b, 0.5).y);
            assert!(rope.lowest().y <= a.y + 1e-4);
        }
        // Too short to sag: a straight line.
        let taut = Catenary::new(a, b, 5.0, -Vec3::Y);
        assert!(close(taut.position(0.5), a.lerp(b, 0.5), 1e-5));
        // Level ends: the lowest point is in the middle.
        let level = Catenary::new(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0), 12.0, -Vec3::Y);
        assert!((level.lowest().x - 5.0).abs() < 1e-3 && level.lowest().y < -2.0);
    }

    #[test]
    fn an_arc_through_three_points_passes_through_them() {
        let (a, b, c) = (
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(-1.0, 0.0, 0.0),
        );
        let arc = Arc::through(a, b, c).unwrap();
        assert!(close(arc.center, Vec3::ZERO, 1e-5));
        assert!((arc.angle - core::f32::consts::PI).abs() < 1e-5);
        assert!(close(arc.position(0.5), b, 1e-5));
        assert!(close(arc.position(1.0), c, 1e-5));
        assert!(Arc::through(a, a * 2.0, a * 3.0).is_none());
    }

    #[test]
    fn arc_length_sampling_is_uniform() {
        // A curve whose speed varies a great deal along `t`.
        let curve = CubicBezier {
            p0: Vec3::new(0.0, 0.0, 0.0),
            p1: Vec3::new(0.0, 0.0, 0.0),
            p2: Vec3::new(10.0, 8.0, 0.0),
            p3: Vec3::new(10.0, 0.0, 5.0),
        };
        let table = ArcLengthTable::build(&curve, 512);
        let steps = 40;
        let step = table.length() / steps as f32;
        let mut previous = curve.position(0.0);
        for i in 1..=steps {
            let t = table.t_at_distance(step * i as f32);
            let point = curve.position(t);
            let chord = (point - previous).length();
            // Chords of a smooth curve at equal arc steps are equal to
            // within the curve's bending over one step.
            assert!(
                chord <= step * 1.001 && chord > step * 0.97,
                "step {i}: {chord} vs {step}"
            );
            assert!((table.distance_at_t(t) - step * i as f32).abs() < 1e-3 * table.length());
            previous = point;
        }
        // A quarter circle of radius two is pi long.
        let arc = Arc {
            center: Vec3::ZERO,
            axis: Vec3::Y,
            start: Vec3::new(2.0, 0.0, 0.0),
            angle: core::f32::consts::FRAC_PI_2,
        };
        let length = ArcLengthTable::build(&arc, 256).length();
        assert!((length - core::f32::consts::PI).abs() < 1e-4);
        assert!((arc.length() - core::f32::consts::PI).abs() < 1e-4);
        // The nearest point of the arc to a point outside it is on the
        // same ray from the centre.
        let third = arc.position(1.0 / 3.0);
        assert!((arc.closest_t(third * 1.7 + Vec3::Y) - 1.0 / 3.0).abs() < 1e-3);
    }
}
