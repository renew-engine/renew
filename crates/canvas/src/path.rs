//! Paths: lines and Bézier curves in sub-paths, and their flattening into
//! polylines at the resolution they are drawn at.

use renew_math::{Affine2, Rect, Vec2};

use crate::paint::{CornerRadii, FillRule};

/// The control-point distance that makes a cubic Bézier trace a quarter
/// circle of radius one.
const QUARTER_KAPPA: f32 = 0.552_284_8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Move,
    Line,
    Quad,
    Cubic,
    Close,
}

/// A vector outline: any number of sub-paths made of lines, quadratic and
/// cubic Béziers and circular arcs.
///
/// Build it once and keep it; [`Path::clear`] keeps its storage. A path is
/// in the coordinates of whatever transform is current when it is drawn,
/// and its curves are flattened then, at the drawn size.
#[derive(Clone, Debug, Default)]
pub struct Path {
    verbs: Vec<Verb>,
    points: Vec<Vec2>,
    start: Vec2,
    last: Vec2,
    open: bool,
}

/// One flattened sub-path: a range of points and whether it closes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Contour {
    pub start: u32,
    pub end: u32,
    pub closed: bool,
}

/// Flattened sub-paths in physical pixels.
#[derive(Clone, Debug, Default)]
pub(crate) struct Flat {
    pub points: Vec<Vec2>,
    pub contours: Vec<Contour>,
}

impl Flat {
    pub(crate) fn clear(&mut self) {
        self.points.clear();
        self.contours.clear();
    }

    /// Open a new contour at the current end of the point list.
    pub(crate) fn begin(&mut self) {
        let at = u32::try_from(self.points.len()).unwrap_or(u32::MAX);
        self.contours.push(Contour {
            start: at,
            end: at,
            closed: false,
        });
    }

    /// Close the contour opened last over the points pushed since.
    pub(crate) fn end(&mut self, closed: bool) {
        let at = u32::try_from(self.points.len()).unwrap_or(u32::MAX);
        if let Some(contour) = self.contours.last_mut() {
            contour.end = at;
            contour.closed = closed;
            if contour.end == contour.start {
                self.contours.pop();
            }
        }
    }

    /// The points of `contour`.
    pub(crate) fn points_of(&self, contour: &Contour) -> &[Vec2] {
        self.points
            .get(contour.start as usize..contour.end as usize)
            .unwrap_or(&[])
    }
}

impl Path {
    /// An empty path.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Remove every sub-path, keeping the storage.
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        self.start = Vec2::ZERO;
        self.last = Vec2::ZERO;
        self.open = false;
    }

    /// Whether the path has no segments.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// Start a new sub-path at `p`.
    pub fn move_to(&mut self, p: Vec2) -> &mut Self {
        self.verbs.push(Verb::Move);
        self.points.push(p);
        self.start = p;
        self.last = p;
        self.open = true;
        self
    }

    fn ensure_open(&mut self) {
        if !self.open {
            let at = self.last;
            self.move_to(at);
        }
    }

    /// A straight segment to `p`.
    pub fn line_to(&mut self, p: Vec2) -> &mut Self {
        self.ensure_open();
        self.verbs.push(Verb::Line);
        self.points.push(p);
        self.last = p;
        self
    }

    /// A quadratic Bézier through `control` to `p`.
    pub fn quad_to(&mut self, control: Vec2, p: Vec2) -> &mut Self {
        self.ensure_open();
        self.verbs.push(Verb::Quad);
        self.points.push(control);
        self.points.push(p);
        self.last = p;
        self
    }

    /// A cubic Bézier through `c1` and `c2` to `p`.
    pub fn cubic_to(&mut self, c1: Vec2, c2: Vec2, p: Vec2) -> &mut Self {
        self.ensure_open();
        self.verbs.push(Verb::Cubic);
        self.points.push(c1);
        self.points.push(c2);
        self.points.push(p);
        self.last = p;
        self
    }

    /// Close the current sub-path back to its start.
    pub fn close(&mut self) -> &mut Self {
        if self.open {
            self.verbs.push(Verb::Close);
            self.last = self.start;
            self.open = false;
        }
        self
    }

    fn arc_segments(&mut self, center: Vec2, radii: Vec2, start: f32, sweep: f32) {
        if !sweep.is_finite() || sweep == 0.0 {
            return;
        }
        let sweep = sweep.clamp(-core::f32::consts::TAU, core::f32::consts::TAU);
        let pieces = (sweep.abs() / core::f32::consts::FRAC_PI_2).ceil().max(1.0);
        let step = sweep / pieces;
        let k = 4.0 / 3.0 * (step * 0.25).tan();
        let mut angle = start;
        // At most four quarter turns.
        let count = pieces as u32;
        for _ in 0..count {
            let (s0, c0) = angle.sin_cos();
            let (s1, c1) = (angle + step).sin_cos();
            let p0 = Vec2::new(center.x + radii.x * c0, center.y + radii.y * s0);
            let p3 = Vec2::new(center.x + radii.x * c1, center.y + radii.y * s1);
            let c1p = Vec2::new(p0.x - k * radii.x * s0, p0.y + k * radii.y * c0);
            let c2p = Vec2::new(p3.x + k * radii.x * s1, p3.y - k * radii.y * c1);
            self.cubic_to(c1p, c2p, p3);
            angle += step;
        }
    }

    /// A new sub-path tracing a circular arc from angle `start` sweeping
    /// `sweep` radians (positive = clockwise on screen).
    pub fn arc(&mut self, center: Vec2, radius: f32, start: f32, sweep: f32) -> &mut Self {
        let (s, c) = start.sin_cos();
        self.move_to(Vec2::new(center.x + radius * c, center.y + radius * s));
        self.arc_segments(center, Vec2::new(radius, radius), start, sweep);
        self
    }

    /// A line from the current point to the arc's start, then the arc.
    pub fn arc_to(&mut self, center: Vec2, radius: f32, start: f32, sweep: f32) -> &mut Self {
        let (s, c) = start.sin_cos();
        let first = Vec2::new(center.x + radius * c, center.y + radius * s);
        if self.open {
            self.line_to(first);
        } else {
            self.move_to(first);
        }
        self.arc_segments(center, Vec2::new(radius, radius), start, sweep);
        self
    }

    /// A closed rectangle.
    pub fn rect(&mut self, rect: Rect) -> &mut Self {
        self.move_to(Vec2::new(rect.min.x, rect.min.y));
        self.line_to(Vec2::new(rect.max.x, rect.min.y));
        self.line_to(Vec2::new(rect.max.x, rect.max.y));
        self.line_to(Vec2::new(rect.min.x, rect.max.y));
        self.close()
    }

    /// A closed rectangle with rounded corners.
    pub fn rounded_rect(&mut self, rect: Rect, radii: CornerRadii) -> &mut Self {
        let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
        let r = radii.fitted(x1 - x0, y1 - y0);
        let quarter = core::f32::consts::FRAC_PI_2;
        self.move_to(Vec2::new(x0 + r.top_left, y0));
        self.line_to(Vec2::new(x1 - r.top_right, y0));
        if r.top_right > 0.0 {
            let c = Vec2::new(x1 - r.top_right, y0 + r.top_right);
            self.arc_segments(c, Vec2::splat(r.top_right), -quarter, quarter);
        }
        self.line_to(Vec2::new(x1, y1 - r.bottom_right));
        if r.bottom_right > 0.0 {
            let c = Vec2::new(x1 - r.bottom_right, y1 - r.bottom_right);
            self.arc_segments(c, Vec2::splat(r.bottom_right), 0.0, quarter);
        }
        self.line_to(Vec2::new(x0 + r.bottom_left, y1));
        if r.bottom_left > 0.0 {
            let c = Vec2::new(x0 + r.bottom_left, y1 - r.bottom_left);
            self.arc_segments(c, Vec2::splat(r.bottom_left), quarter, quarter);
        }
        self.line_to(Vec2::new(x0, y0 + r.top_left));
        if r.top_left > 0.0 {
            let c = Vec2::new(x0 + r.top_left, y0 + r.top_left);
            self.arc_segments(c, Vec2::splat(r.top_left), 2.0 * quarter, quarter);
        }
        self.close()
    }

    /// A closed circle.
    pub fn circle(&mut self, center: Vec2, radius: f32) -> &mut Self {
        self.ellipse(center, Vec2::new(radius, radius))
    }

    /// A closed axis-aligned ellipse.
    pub fn ellipse(&mut self, center: Vec2, radii: Vec2) -> &mut Self {
        let k = Vec2::new(radii.x * QUARTER_KAPPA, radii.y * QUARTER_KAPPA);
        let (cx, cy) = (center.x, center.y);
        self.move_to(Vec2::new(cx + radii.x, cy));
        self.cubic_to(
            Vec2::new(cx + radii.x, cy + k.y),
            Vec2::new(cx + k.x, cy + radii.y),
            Vec2::new(cx, cy + radii.y),
        );
        self.cubic_to(
            Vec2::new(cx - k.x, cy + radii.y),
            Vec2::new(cx - radii.x, cy + k.y),
            Vec2::new(cx - radii.x, cy),
        );
        self.cubic_to(
            Vec2::new(cx - radii.x, cy - k.y),
            Vec2::new(cx - k.x, cy - radii.y),
            Vec2::new(cx, cy - radii.y),
        );
        self.cubic_to(
            Vec2::new(cx + k.x, cy - radii.y),
            Vec2::new(cx + radii.x, cy - k.y),
            Vec2::new(cx + radii.x, cy),
        );
        self.close()
    }

    /// A closed polygon through `points`.
    pub fn polygon(&mut self, points: &[Vec2]) -> &mut Self {
        let mut iter = points.iter();
        if let Some(first) = iter.next() {
            self.move_to(*first);
            for p in iter {
                self.line_to(*p);
            }
            self.close();
        }
        self
    }

    /// A box containing the path (its control points), or `None` when the
    /// path is empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let first = *self.points.first()?;
        let mut lo = first;
        let mut hi = first;
        for p in &self.points {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        Some(Rect::from_min_max(lo, hi))
    }

    /// Whether `point` is inside the path under `rule`, in the path's own
    /// coordinates: hit-testing for irregular buttons, map regions,
    /// selection lassos. Open sub-paths count as closed, as they do when
    /// filled. Curves are tested to within `tolerance` of their true shape.
    #[must_use]
    pub fn contains(&self, point: Vec2, rule: FillRule, tolerance: f32) -> bool {
        let mut flat = Flat::default();
        self.flatten(&Affine2::IDENTITY, tolerance, &mut flat);
        let mut winding = 0i32;
        for contour in &flat.contours {
            let pts = flat.points_of(contour);
            for (i, a) in pts.iter().enumerate() {
                let b = pts[(i + 1) % pts.len()];
                let side = (b.x - a.x) * (point.y - a.y) - (b.y - a.y) * (point.x - a.x);
                if a.y <= point.y {
                    if b.y > point.y && side > 0.0 {
                        winding += 1;
                    }
                } else if b.y <= point.y && side < 0.0 {
                    winding -= 1;
                }
            }
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        }
    }

    /// Feed everything that decides the path's shape into `hasher`.
    pub(crate) fn hash_into(&self, hasher: &mut crate::mask::KeyHasher) {
        hasher.u32(u32::try_from(self.verbs.len()).unwrap_or(u32::MAX));
        for verb in &self.verbs {
            hasher.u32(*verb as u32);
        }
        for p in &self.points {
            hasher.f32(p.x);
            hasher.f32(p.y);
        }
    }

    /// Flatten into polylines in the space `xform` maps to, never further
    /// than `tolerance` from the true curve. Appends to `out`.
    pub(crate) fn flatten(&self, xform: &Affine2, tolerance: f32, out: &mut Flat) {
        let tolerance = tolerance.max(1e-3);
        let mut points = self.points.iter();
        let mut last = Vec2::ZERO;
        let mut open = false;
        for verb in &self.verbs {
            match verb {
                Verb::Move => {
                    if open {
                        out.end(false);
                    }
                    let Some(p) = points.next() else { break };
                    last = xform.transform_point(*p);
                    out.begin();
                    out.points.push(last);
                    open = true;
                }
                Verb::Line => {
                    let Some(p) = points.next() else { break };
                    last = xform.transform_point(*p);
                    out.points.push(last);
                }
                Verb::Quad => {
                    let (Some(c), Some(p)) = (points.next(), points.next()) else {
                        break;
                    };
                    let c = xform.transform_point(*c);
                    let p = xform.transform_point(*p);
                    let dd = Vec2::new(last.x - 2.0 * c.x + p.x, last.y - 2.0 * c.y + p.y);
                    let n = segments((dd.x * dd.x + dd.y * dd.y).sqrt() / (4.0 * tolerance));
                    for i in 1..=n {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        out.points.push(Vec2::new(
                            u * u * last.x + 2.0 * u * t * c.x + t * t * p.x,
                            u * u * last.y + 2.0 * u * t * c.y + t * t * p.y,
                        ));
                    }
                    last = p;
                }
                Verb::Cubic => {
                    let (Some(c1), Some(c2), Some(p)) =
                        (points.next(), points.next(), points.next())
                    else {
                        break;
                    };
                    let c1 = xform.transform_point(*c1);
                    let c2 = xform.transform_point(*c2);
                    let p = xform.transform_point(*p);
                    let d1 = Vec2::new(last.x - 2.0 * c1.x + c2.x, last.y - 2.0 * c1.y + c2.y);
                    let d2 = Vec2::new(c1.x - 2.0 * c2.x + p.x, c1.y - 2.0 * c2.y + p.y);
                    let m = (d1.x * d1.x + d1.y * d1.y)
                        .max(d2.x * d2.x + d2.y * d2.y)
                        .sqrt();
                    let n = segments(0.75 * m / tolerance);
                    for i in 1..=n {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                        out.points.push(Vec2::new(
                            a * last.x + b * c1.x + c * c2.x + d * p.x,
                            a * last.y + b * c1.y + c * c2.y + d * p.y,
                        ));
                    }
                    last = p;
                }
                Verb::Close => {
                    if open {
                        out.end(true);
                        open = false;
                    }
                }
            }
        }
        if open {
            out.end(false);
        }
    }
}

/// How many chords a curve needs, from the square of that number.
fn segments(squared: f32) -> u32 {
    if squared.is_nan() {
        return 1;
    }
    // Clamped to 1..=256 before the cast.
    squared.sqrt().ceil().clamp(1.0, 256.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_circle_flattens_onto_its_radius_within_tolerance() {
        let mut path = Path::new();
        path.circle(Vec2::new(10.0, 20.0), 50.0);
        let mut flat = Flat::default();
        path.flatten(&Affine2::IDENTITY, 0.25, &mut flat);
        assert_eq!(flat.contours.len(), 1);
        assert!(flat.contours[0].closed);
        assert!(flat.points.len() > 16);
        for p in &flat.points {
            let r = ((p.x - 10.0).powi(2) + (p.y - 20.0).powi(2)).sqrt();
            assert!((r - 50.0).abs() < 0.3, "radius {r}");
        }
    }

    #[test]
    fn flattening_refines_with_scale() {
        let mut path = Path::new();
        path.move_to(Vec2::ZERO)
            .quad_to(Vec2::new(10.0, 20.0), Vec2::new(20.0, 0.0));
        let mut small = Flat::default();
        let mut large = Flat::default();
        path.flatten(&Affine2::IDENTITY, 0.25, &mut small);
        path.flatten(
            &Affine2::from_scale(Vec2::new(16.0, 16.0)),
            0.25,
            &mut large,
        );
        assert!(large.points.len() > small.points.len());
        assert!(!small.contours[0].closed);
    }

    #[test]
    fn contains_follows_the_fill_rule() {
        let mut ring = Path::new();
        ring.circle(Vec2::new(50.0, 50.0), 40.0);
        ring.circle(Vec2::new(50.0, 50.0), 20.0);
        let (middle, band, outside) = (
            Vec2::new(50.0, 50.0),
            Vec2::new(80.0, 50.0),
            Vec2::new(95.0, 95.0),
        );
        assert!(ring.contains(band, FillRule::EvenOdd, 0.25));
        assert!(!ring.contains(middle, FillRule::EvenOdd, 0.25));
        // Both circles wind the same way, so non-zero fills the middle too.
        assert!(ring.contains(middle, FillRule::NonZero, 0.25));
        assert!(!ring.contains(outside, FillRule::NonZero, 0.25));
        assert!(!Path::new().contains(middle, FillRule::NonZero, 0.25));
    }

    #[test]
    fn subpaths_become_separate_contours() {
        let mut path = Path::new();
        path.rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        path.rect(Rect::from_xywh(2.0, 2.0, 4.0, 4.0));
        let mut flat = Flat::default();
        path.flatten(&Affine2::IDENTITY, 0.25, &mut flat);
        assert_eq!(flat.contours.len(), 2);
        assert_eq!(flat.points_of(&flat.contours[1]).len(), 4);
        assert!(path.bounds().is_some());
    }

    #[test]
    fn a_segment_with_no_sub_path_open_starts_one_where_the_pen_is() {
        // From the origin, on a fresh path.
        let mut path = Path::new();
        path.line_to(Vec2::new(10.0, 0.0))
            .line_to(Vec2::new(10.0, 10.0));
        assert_eq!(path.bounds().unwrap().min, Vec2::ZERO);
        assert!(path.contains(Vec2::new(7.0, 3.0), FillRule::NonZero, 0.25));
        // After a close, from the closed sub-path's start.
        let mut path = Path::new();
        path.rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0));
        path.line_to(Vec2::new(25.0, 5.0))
            .line_to(Vec2::new(25.0, 15.0));
        let mut flat = Flat::default();
        path.flatten(&Affine2::IDENTITY, 0.25, &mut flat);
        assert_eq!(flat.contours.len(), 2);
        assert_eq!(flat.points_of(&flat.contours[1])[0], Vec2::new(5.0, 5.0));
        // An arc with nothing open before it starts at the arc itself.
        let mut arc = Path::new();
        arc.arc_to(
            Vec2::new(50.0, 50.0),
            10.0,
            0.0,
            core::f32::consts::FRAC_PI_2,
        );
        let bounds = arc.bounds().unwrap();
        assert!((bounds.min.x - 50.0).abs() < 1e-3 && (bounds.max.x - 60.0).abs() < 1e-3);
        assert!((bounds.min.y - 50.0).abs() < 1e-3 && (bounds.max.y - 60.0).abs() < 1e-3);
    }

    #[test]
    fn closing_nothing_and_an_empty_polygon_add_nothing() {
        let mut path = Path::new();
        path.close().polygon(&[]);
        assert!(path.is_empty());
        assert!(path.bounds().is_none());
        path.rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0)).close();
        let mut flat = Flat::default();
        path.flatten(&Affine2::IDENTITY, 0.25, &mut flat);
        assert_eq!(flat.contours.len(), 1);
        assert_eq!(flat.points.len(), 4);
    }

    #[test]
    fn ending_a_contour_that_was_never_begun_changes_nothing() {
        let mut flat = Flat::default();
        flat.end(true);
        assert!(flat.contours.is_empty());
        // One begun and ended with no points is dropped.
        flat.begin();
        flat.end(true);
        assert!(flat.contours.is_empty());
    }
}
