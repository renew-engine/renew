//! What a shape is filled or stroked with, and the small value types the
//! draw calls take: gradients, stroke styles, corner radii, shadows.

use renew_math::{Color, Rect, Vec2};

/// The most colour stops one gradient carries.
pub const MAX_GRADIENT_STOPS: usize = 8;

/// One colour at one position along a gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    /// Position along the gradient, `0.0..=1.0`, ascending from stop to stop.
    pub offset: f32,
    /// The colour at that position (linear, straight alpha).
    pub color: Color,
}

impl GradientStop {
    /// A stop of `color` at `offset`.
    #[must_use]
    pub const fn new(offset: f32, color: Color) -> Self {
        Self { offset, color }
    }
}

/// What a gradient does outside its `0..1` range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GradientSpread {
    /// Hold the first and last colours.
    #[default]
    Pad,
    /// Start over.
    Repeat,
    /// Run back and forth.
    Reflect,
}

/// Up to [`MAX_GRADIENT_STOPS`] stops, ascending. Colours are interpolated
/// premultiplied, in linear space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStops {
    stops: [GradientStop; MAX_GRADIENT_STOPS],
    count: u8,
    srgb: bool,
}

impl GradientStops {
    /// From a list: at most eight are kept, offsets are clamped to `0..=1`
    /// and forced ascending. An empty list is transparent; one stop is a
    /// solid colour.
    #[must_use]
    pub fn new(stops: &[GradientStop]) -> Self {
        let mut out = [GradientStop::new(0.0, Color::TRANSPARENT); MAX_GRADIENT_STOPS];
        let count = stops.len().min(MAX_GRADIENT_STOPS);
        let mut floor = 0.0f32;
        for (slot, stop) in out.iter_mut().zip(stops.iter()) {
            let offset = if stop.offset.is_finite() {
                stop.offset.clamp(0.0, 1.0).max(floor)
            } else {
                floor
            };
            floor = offset;
            *slot = GradientStop::new(offset, stop.color);
        }
        Self {
            stops: out,
            // At most eight by the `min` above.
            count: count as u8,
            srgb: false,
        }
    }

    /// Blend between stops in display-encoded (sRGB) values instead of in
    /// linear light: black to white then passes through the mid grey a
    /// design tool or a style sheet shows, where linear light gives a
    /// lighter one.
    #[must_use]
    pub fn in_srgb(mut self) -> Self {
        self.srgb = true;
        self
    }

    /// Whether the stops are blended in display-encoded values.
    #[must_use]
    pub fn is_srgb(&self) -> bool {
        self.srgb
    }

    /// Two stops, at 0 and 1.
    #[must_use]
    pub fn pair(from: Color, to: Color) -> Self {
        Self::new(&[GradientStop::new(0.0, from), GradientStop::new(1.0, to)])
    }

    /// The stops, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[GradientStop] {
        &self.stops[..usize::from(self.count)]
    }
}

/// A gradient along the line from `start` to `end`, in the coordinates of
/// the transform current when it is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinearGradient {
    /// Where offset 0 sits.
    pub start: Vec2,
    /// Where offset 1 sits.
    pub end: Vec2,
    /// The colours along the way.
    pub stops: GradientStops,
    /// Behaviour beyond the two ends.
    pub spread: GradientSpread,
}

impl LinearGradient {
    /// Two colours from `start` to `end`.
    #[must_use]
    pub fn new(start: Vec2, end: Vec2, from: Color, to: Color) -> Self {
        Self {
            start,
            end,
            stops: GradientStops::pair(from, to),
            spread: GradientSpread::Pad,
        }
    }

    /// Up to eight stops from `start` to `end`.
    #[must_use]
    pub fn with_stops(start: Vec2, end: Vec2, stops: &[GradientStop]) -> Self {
        Self {
            start,
            end,
            stops: GradientStops::new(stops),
            spread: GradientSpread::Pad,
        }
    }

    /// `top` at the rectangle's top edge to `bottom` at its bottom edge.
    #[must_use]
    pub fn vertical(rect: Rect, top: Color, bottom: Color) -> Self {
        Self::new(
            Vec2::new(rect.min.x, rect.min.y),
            Vec2::new(rect.min.x, rect.max.y),
            top,
            bottom,
        )
    }

    /// `left` at the rectangle's left edge to `right` at its right edge.
    #[must_use]
    pub fn horizontal(rect: Rect, left: Color, right: Color) -> Self {
        Self::new(
            Vec2::new(rect.min.x, rect.min.y),
            Vec2::new(rect.max.x, rect.min.y),
            left,
            right,
        )
    }

    /// The same gradient with another behaviour beyond its ends.
    #[must_use]
    pub fn spread(mut self, spread: GradientSpread) -> Self {
        self.spread = spread;
        self
    }

    /// The same gradient blended in display-encoded values
    /// ([`GradientStops::in_srgb`]).
    #[must_use]
    pub fn in_srgb(mut self) -> Self {
        self.stops = self.stops.in_srgb();
        self
    }
}

/// A gradient growing outwards from `center`: offset 0 at the centre,
/// offset 1 at `radius`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadialGradient {
    /// Where offset 0 sits.
    pub center: Vec2,
    /// The distance at which offset 1 sits.
    pub radius: f32,
    /// The colours along the way.
    pub stops: GradientStops,
    /// Behaviour beyond the radius.
    pub spread: GradientSpread,
}

impl RadialGradient {
    /// `inner` at the centre to `outer` at `radius`.
    #[must_use]
    pub fn new(center: Vec2, radius: f32, inner: Color, outer: Color) -> Self {
        Self {
            center,
            radius,
            stops: GradientStops::pair(inner, outer),
            spread: GradientSpread::Pad,
        }
    }

    /// Up to eight stops from the centre to `radius`.
    #[must_use]
    pub fn with_stops(center: Vec2, radius: f32, stops: &[GradientStop]) -> Self {
        Self {
            center,
            radius,
            stops: GradientStops::new(stops),
            spread: GradientSpread::Pad,
        }
    }

    /// The same gradient with another behaviour beyond its radius.
    #[must_use]
    pub fn spread(mut self, spread: GradientSpread) -> Self {
        self.spread = spread;
        self
    }

    /// The same gradient blended in display-encoded values
    /// ([`GradientStops::in_srgb`]).
    #[must_use]
    pub fn in_srgb(mut self) -> Self {
        self.stops = self.stops.in_srgb();
        self
    }
}

/// A gradient sweeping around `center` (a conic gradient): offset 0 at
/// angle `start`, offset 1 one full clockwise turn later. Gauges and
/// colour wheels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepGradient {
    /// The point the sweep turns around.
    pub center: Vec2,
    /// The angle of offset 0, in radians (0 = +X, positive clockwise).
    pub start: f32,
    /// The colours around the turn.
    pub stops: GradientStops,
}

impl SweepGradient {
    /// Up to eight stops around `center`, beginning at angle `start`.
    #[must_use]
    pub fn new(center: Vec2, start: f32, stops: &[GradientStop]) -> Self {
        Self {
            center,
            start,
            stops: GradientStops::new(stops),
        }
    }

    /// The same gradient blended in display-encoded values
    /// ([`GradientStops::in_srgb`]).
    #[must_use]
    pub fn in_srgb(mut self) -> Self {
        self.stops = self.stops.in_srgb();
        self
    }
}

/// What a shape is filled or stroked with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    /// One colour.
    Solid(Color),
    /// A gradient along a line.
    Linear(LinearGradient),
    /// A gradient outwards from a point.
    Radial(RadialGradient),
    /// A gradient around a point.
    Sweep(SweepGradient),
}

impl From<Color> for Paint {
    fn from(color: Color) -> Self {
        Self::Solid(color)
    }
}

impl From<LinearGradient> for Paint {
    fn from(gradient: LinearGradient) -> Self {
        Self::Linear(gradient)
    }
}

impl From<RadialGradient> for Paint {
    fn from(gradient: RadialGradient) -> Self {
        Self::Radial(gradient)
    }
}

impl From<SweepGradient> for Paint {
    fn from(gradient: SweepGradient) -> Self {
        Self::Sweep(gradient)
    }
}

impl From<&Paint> for Paint {
    fn from(paint: &Paint) -> Self {
        *paint
    }
}

/// How a draw meets what is already in the target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    /// Source-over with straight-alpha colours: the default.
    #[default]
    Alpha,
    /// Source-over where the colours handed in are already premultiplied.
    Premultiplied,
    /// The draw adds its light and covers nothing.
    Additive,
    /// The draw darkens what is under it: `dst * src`, weighted by alpha.
    Multiply,
    /// The draw lightens what is under it without clipping to white the
    /// way adding does: `src + dst * (1 - src)`.
    Screen,
}

/// The shape of a stroke's open ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineCap {
    /// Cut square exactly at the end point.
    #[default]
    Butt,
    /// A half disc around the end point.
    Round,
    /// Cut square half a stroke width past the end point.
    Square,
}

/// The shape of a stroke's corners.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineJoin {
    /// A sharp corner, falling back to a bevel past the miter limit.
    #[default]
    Miter,
    /// A circular corner.
    Round,
    /// A corner cut flat.
    Bevel,
}

/// Where a stroke sits relative to a closed analytic shape's outline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StrokeAlign {
    /// Half inside, half outside.
    #[default]
    Center,
    /// Entirely inside the outline (a border).
    Inside,
    /// Entirely outside the outline.
    Outside,
}

/// A dash pattern: alternating on and off lengths, in the units of the
/// transform current when the stroke is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dash {
    pattern: [f32; 8],
    count: u8,
    /// How far into the pattern the stroke starts.
    pub offset: f32,
}

impl Dash {
    /// The longest a single dash or gap can be: longer ones are held to
    /// this, which keeps a period finite.
    pub const MAX_LENGTH: f32 = 1.0e9;

    /// From alternating on/off lengths (at most eight; an odd count
    /// repeats to make the pattern even, as in SVG). Lengths that are
    /// negative or not finite are taken as zero, and none counts for more
    /// than [`Dash::MAX_LENGTH`]; an offset that is not finite is zero. A
    /// pattern whose period comes to nothing strokes solid.
    #[must_use]
    pub fn new(pattern: &[f32], offset: f32) -> Self {
        let mut out = [0.0f32; 8];
        let count = pattern.len().min(8);
        for (slot, value) in out.iter_mut().zip(pattern.iter()) {
            *slot = if value.is_finite() {
                value.clamp(0.0, Self::MAX_LENGTH)
            } else {
                0.0
            };
        }
        Self {
            pattern: out,
            // At most eight by the `min` above.
            count: count as u8,
            offset: if offset.is_finite() { offset } else { 0.0 },
        }
    }

    /// `dash` on, `gap` off, repeated.
    #[must_use]
    pub fn simple(dash: f32, gap: f32) -> Self {
        Self::new(&[dash, gap], 0.0)
    }

    /// The on/off lengths.
    #[must_use]
    pub fn pattern(&self) -> &[f32] {
        &self.pattern[..usize::from(self.count)]
    }

    /// The length of one full period (an odd pattern counts twice).
    #[must_use]
    pub fn period(&self) -> f32 {
        let sum: f32 = self.pattern().iter().sum();
        if self.count % 2 == 1 { sum * 2.0 } else { sum }
    }
}

/// How an outline is stroked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    /// Stroke width, in the units of the current transform.
    pub width: f32,
    /// The shape of open ends.
    pub cap: LineCap,
    /// The shape of corners.
    pub join: LineJoin,
    /// A miter longer than this many half-widths becomes a bevel.
    pub miter_limit: f32,
    /// Where the stroke sits on closed analytic shapes.
    pub align: StrokeAlign,
    /// A dash pattern, or a solid line.
    pub dash: Option<Dash>,
}

impl Stroke {
    /// A solid stroke of `width`: butt caps, miter joins (limit 4),
    /// centred on the outline.
    #[must_use]
    pub const fn new(width: f32) -> Self {
        Self {
            width,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            align: StrokeAlign::Center,
            dash: None,
        }
    }

    /// With another end shape.
    #[must_use]
    pub const fn cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    /// With another corner shape.
    #[must_use]
    pub const fn join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    /// With another miter limit.
    #[must_use]
    pub const fn miter_limit(mut self, limit: f32) -> Self {
        self.miter_limit = limit;
        self
    }

    /// With another alignment on closed analytic shapes.
    #[must_use]
    pub const fn align(mut self, align: StrokeAlign) -> Self {
        self.align = align;
        self
    }

    /// Dashed: `dash` on, `gap` off.
    #[must_use]
    pub fn dashed(mut self, dash: f32, gap: f32) -> Self {
        self.dash = Some(Dash::simple(dash, gap));
        self
    }

    /// Dashed with a full pattern.
    #[must_use]
    pub const fn dash(mut self, dash: Dash) -> Self {
        self.dash = Some(dash);
        self
    }

    /// Round caps and round joins.
    #[must_use]
    pub const fn round(mut self) -> Self {
        self.cap = LineCap::Round;
        self.join = LineJoin::Round;
        self
    }
}

impl From<f32> for Stroke {
    fn from(width: f32) -> Self {
        Self::new(width)
    }
}

impl From<&Stroke> for Stroke {
    fn from(stroke: &Stroke) -> Self {
        *stroke
    }
}

/// One radius per corner of a rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii {
    /// Top-left corner.
    pub top_left: f32,
    /// Top-right corner.
    pub top_right: f32,
    /// Bottom-right corner.
    pub bottom_right: f32,
    /// Bottom-left corner.
    pub bottom_left: f32,
}

impl CornerRadii {
    /// Square corners.
    pub const ZERO: Self = Self::all(0.0);

    /// The same radius on every corner.
    #[must_use]
    pub const fn all(radius: f32) -> Self {
        Self::new(radius, radius, radius, radius)
    }

    /// Per corner, clockwise from the top-left.
    #[must_use]
    pub const fn new(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> Self {
        Self {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    /// Rounded top corners, square bottom ones.
    #[must_use]
    pub const fn top(radius: f32) -> Self {
        Self::new(radius, radius, 0.0, 0.0)
    }

    /// Rounded bottom corners, square top ones.
    #[must_use]
    pub const fn bottom(radius: f32) -> Self {
        Self::new(0.0, 0.0, radius, radius)
    }

    /// Rounded left corners, square right ones.
    #[must_use]
    pub const fn left(radius: f32) -> Self {
        Self::new(radius, 0.0, 0.0, radius)
    }

    /// Rounded right corners, square left ones.
    #[must_use]
    pub const fn right(radius: f32) -> Self {
        Self::new(0.0, radius, radius, 0.0)
    }

    /// `[top_left, top_right, bottom_right, bottom_left]`.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }

    /// Every radius grown by `amount` (shrunk when negative), never below
    /// zero; a square corner stays square.
    #[must_use]
    pub fn grown(self, amount: f32) -> Self {
        let grow = |r: f32| if r > 0.0 { (r + amount).max(0.0) } else { 0.0 };
        Self::new(
            grow(self.top_left),
            grow(self.top_right),
            grow(self.bottom_right),
            grow(self.bottom_left),
        )
    }

    /// The radii scaled down together until neighbouring corners fit the
    /// box of `width` x `height` (the CSS rule). A radius that is negative
    /// or not a number is taken as zero, an infinite one as very large; a
    /// side that is not a number limits nothing.
    #[must_use]
    pub fn fitted(self, width: f32, height: f32) -> Self {
        let sane = |r: f32| if r > 0.0 { r.min(1.0e18) } else { 0.0 };
        let tl = sane(self.top_left);
        let tr = sane(self.top_right);
        let br = sane(self.bottom_right);
        let bl = sane(self.bottom_left);
        let mut k = 1.0f32;
        let mut limit = |sum: f32, side: f32| {
            if sum > side && sum > 0.0 {
                k = k.min(side.max(0.0) / sum);
            }
        };
        limit(tl + tr, width);
        limit(bl + br, width);
        limit(tl + bl, height);
        limit(tr + br, height);
        Self::new(tl * k, tr * k, br * k, bl * k)
    }
}

impl From<f32> for CornerRadii {
    fn from(radius: f32) -> Self {
        Self::all(radius)
    }
}

/// A soft shadow cast by (or inside) a rounded rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// How far the shadow is displaced from its caster.
    pub offset: Vec2,
    /// Blur radius: twice the gaussian's standard deviation, the measure
    /// CSS `box-shadow` uses. Zero is a hard edge.
    pub blur: f32,
    /// Grows (or, negative, shrinks) the shadow before blurring.
    pub spread: f32,
    /// The shadow's colour; its alpha is the shadow's strength.
    pub color: Color,
    /// Drop shadows only: leave the caster's own area unshadowed, so a
    /// translucent panel does not darken itself.
    pub knockout: bool,
}

impl Shadow {
    /// A shadow displaced by `offset`, blurred by `blur`, of `color`.
    #[must_use]
    pub const fn new(offset: Vec2, blur: f32, color: Color) -> Self {
        Self {
            offset,
            blur,
            spread: 0.0,
            color,
            knockout: false,
        }
    }

    /// With a spread.
    #[must_use]
    pub const fn spread(mut self, spread: f32) -> Self {
        self.spread = spread;
        self
    }

    /// Leaving the caster's own area unshadowed.
    #[must_use]
    pub const fn knockout(mut self, knockout: bool) -> Self {
        self.knockout = knockout;
        self
    }
}

/// A hand-drawn wobble applied to the edges of analytic shapes: the
/// outline is displaced by smooth noise, so plates and strokes look inked
/// rather than ruled. Animate `seed` to make the line boil.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wobble {
    /// The largest displacement, in the units of the current transform.
    pub amplitude: f32,
    /// The distance over which the displacement changes character.
    pub wavelength: f32,
    /// Selects the noise; shapes sharing a seed wobble alike.
    pub seed: f32,
}

impl Wobble {
    /// A wobble of `amplitude` varying over `wavelength`.
    #[must_use]
    pub const fn new(amplitude: f32, wavelength: f32, seed: f32) -> Self {
        Self {
            amplitude,
            wavelength,
            seed,
        }
    }
}

/// Which parts of a path are inside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FillRule {
    /// A point is inside when the contours wind around it a non-zero
    /// number of times.
    #[default]
    NonZero,
    /// A point is inside when it is enclosed by an odd number of contours.
    EvenOdd,
}

/// Distances in from the four sides of a rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    /// From the left edge.
    pub left: f32,
    /// From the top edge.
    pub top: f32,
    /// From the right edge.
    pub right: f32,
    /// From the bottom edge.
    pub bottom: f32,
}

impl Insets {
    /// The same inset on every side.
    #[must_use]
    pub const fn all(value: f32) -> Self {
        Self::new(value, value, value, value)
    }

    /// Per side.
    #[must_use]
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radii_shrink_together_to_fit_their_box() {
        let fitted = CornerRadii::all(30.0).fitted(40.0, 100.0);
        assert!((fitted.top_left - 20.0).abs() < 1e-5);
        assert!((fitted.bottom_right - 20.0).abs() < 1e-5);
        let kept = CornerRadii::new(10.0, 5.0, 0.0, -3.0).fitted(100.0, 100.0);
        assert_eq!(kept.to_array(), [10.0, 5.0, 0.0, 0.0]);
    }

    #[test]
    fn stops_are_clamped_ascending_and_capped_at_eight() {
        let c = Color::WHITE;
        let stops = GradientStops::new(&[
            GradientStop::new(0.5, c),
            GradientStop::new(0.2, c),
            GradientStop::new(7.0, c),
        ]);
        let offsets: Vec<f32> = stops.as_slice().iter().map(|s| s.offset).collect();
        assert_eq!(offsets, vec![0.5, 0.5, 1.0]);
        let many = [GradientStop::new(0.0, c); 12];
        assert_eq!(GradientStops::new(&many).as_slice().len(), 8);
    }

    #[test]
    fn an_odd_dash_pattern_has_a_doubled_period() {
        assert!((Dash::new(&[3.0], 0.0).period() - 6.0).abs() < 1e-6);
        assert!((Dash::simple(4.0, 2.0).period() - 6.0).abs() < 1e-6);
    }

    #[test]
    fn a_radial_gradient_in_srgb_changes_only_how_it_blends() {
        let plain = RadialGradient::new(Vec2::new(4.0, 5.0), 9.0, Color::WHITE, Color::BLACK);
        let encoded = plain.in_srgb();
        assert!(!plain.stops.is_srgb());
        assert!(encoded.stops.is_srgb());
        assert_eq!(encoded.stops.as_slice(), plain.stops.as_slice());
        assert_eq!(
            (encoded.center, encoded.radius, encoded.spread),
            (plain.center, plain.radius, plain.spread)
        );
    }

    #[test]
    fn a_borrowed_paint_or_stroke_converts_to_a_copy() {
        let paint = Paint::Solid(Color::rgba(0.1, 0.2, 0.3, 0.4));
        assert_eq!(Paint::from(&paint), paint);
        let stroke = Stroke::new(3.0).dashed(2.0, 1.0);
        assert_eq!(Stroke::from(&stroke), stroke);
    }
}
