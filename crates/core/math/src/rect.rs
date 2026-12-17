//! A 2D axis-aligned rectangle — screen regions, UI layout, texture
//! atlases, 2D bounds.

use crate::{IVec2, UVec2, Vec2};

/// An axis-aligned rectangle stored as its minimum and maximum corners.
///
/// No axis direction is assumed: in a Y-down space (screens, UI) `min`
/// is the top-left corner, in a Y-up space the bottom-left. A rectangle
/// whose `max` is below `min` on either axis is *empty*; the queries
/// here treat it as containing nothing.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// The corner with the smaller coordinates.
    pub min: Vec2,
    /// The corner with the larger coordinates.
    pub max: Vec2,
}

impl Rect {
    /// The rectangle with both corners at the origin.
    pub const ZERO: Self = Self {
        min: Vec2::ZERO,
        max: Vec2::ZERO,
    };

    /// The unit square `[0, 1] x [0, 1]` — a full texture in UV space.
    pub const UNIT: Self = Self {
        min: Vec2::ZERO,
        max: Vec2::ONE,
    };

    /// A rectangle from its minimum corner and its size.
    #[must_use]
    pub const fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            min: Vec2::new(x, y),
            max: Vec2::new(x + width, y + height),
        }
    }

    /// A rectangle from its two corners, taken as given.
    #[must_use]
    pub const fn from_min_max(min: Vec2, max: Vec2) -> Self {
        Self { min, max }
    }

    /// A rectangle from its minimum corner and its size.
    #[must_use]
    pub fn from_min_size(min: Vec2, size: Vec2) -> Self {
        Self {
            min,
            max: min + size,
        }
    }

    /// A rectangle from its centre and its full size.
    #[must_use]
    pub fn from_center_size(center: Vec2, size: Vec2) -> Self {
        let half = size * 0.5;
        Self {
            min: center - half,
            max: center + half,
        }
    }

    /// The rectangle spanned by two opposite corners in any order.
    #[must_use]
    pub fn from_corners(a: Vec2, b: Vec2) -> Self {
        Self {
            min: a.min(b),
            max: a.max(b),
        }
    }

    /// The tightest rectangle around a set of points, or `None` for no
    /// points.
    #[must_use]
    pub fn from_points(points: &[Vec2]) -> Option<Self> {
        let (&first, rest) = points.split_first()?;
        let (min, max) = rest.iter().fold((first, first), |(low, high), &point| {
            (low.min(point), high.max(point))
        });
        Some(Self { min, max })
    }

    /// The `x` of the minimum corner.
    #[must_use]
    pub const fn x(self) -> f32 {
        self.min.x
    }

    /// The `y` of the minimum corner.
    #[must_use]
    pub const fn y(self) -> f32 {
        self.min.y
    }

    /// The extent along X.
    #[must_use]
    pub fn width(self) -> f32 {
        self.max.x - self.min.x
    }

    /// The extent along Y.
    #[must_use]
    pub fn height(self) -> f32 {
        self.max.y - self.min.y
    }

    /// The extents along both axes.
    #[must_use]
    pub fn size(self) -> Vec2 {
        self.max - self.min
    }

    /// The centre point.
    #[must_use]
    pub fn center(self) -> Vec2 {
        (self.min + self.max) * 0.5
    }

    /// Width times height; zero for an empty rectangle.
    #[must_use]
    pub fn area(self) -> f32 {
        self.width().max(0.0) * self.height().max(0.0)
    }

    /// Whether the rectangle encloses no area (zero or negative extent
    /// on either axis, or a NaN corner).
    #[must_use]
    pub fn is_empty(self) -> bool {
        !(self.max.x > self.min.x && self.max.y > self.min.y)
    }

    /// The four corners: `min`, then `(max.x, min.y)`, `max`,
    /// `(min.x, max.y)` — around the perimeter.
    #[must_use]
    pub const fn corners(self) -> [Vec2; 4] {
        [
            self.min,
            Vec2::new(self.max.x, self.min.y),
            self.max,
            Vec2::new(self.min.x, self.max.y),
        ]
    }

    /// Whether `point` lies inside. The minimum edges are inclusive and
    /// the maximum edges exclusive, so adjacent rectangles never both
    /// claim a point — the rule hit-testing a grid of widgets needs.
    #[must_use]
    pub fn contains(self, point: Vec2) -> bool {
        point.x >= self.min.x
            && point.x < self.max.x
            && point.y >= self.min.y
            && point.y < self.max.y
    }

    /// Whether `other` lies entirely inside this rectangle (shared
    /// edges count).
    #[must_use]
    pub fn contains_rect(self, other: Self) -> bool {
        other.min.x >= self.min.x
            && other.max.x <= self.max.x
            && other.min.y >= self.min.y
            && other.max.y <= self.max.y
    }

    /// Whether two rectangles share any area. Rectangles that only
    /// touch along an edge do not intersect.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        self.min.x < other.max.x
            && other.min.x < self.max.x
            && self.min.y < other.max.y
            && other.min.y < self.max.y
    }

    /// The area two rectangles share, or `None` when they share none —
    /// the scissor of a clip region nested inside another.
    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let clipped = Self {
            min: self.min.max(other.min),
            max: self.max.min(other.max),
        };
        (!clipped.is_empty()).then_some(clipped)
    }

    /// The smallest rectangle containing both.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    /// The smallest rectangle containing this one and `point`.
    #[must_use]
    pub fn including(self, point: Vec2) -> Self {
        Self {
            min: self.min.min(point),
            max: self.max.max(point),
        }
    }

    /// This rectangle shrunk by `amount` on every side (grown for a
    /// negative amount). Shrinking past the centre collapses to the
    /// centre line rather than inverting.
    #[must_use]
    pub fn inset(self, amount: f32) -> Self {
        self.inset_sides(amount, amount, amount, amount)
    }

    /// This rectangle shrunk by a separate amount on each side: `left`
    /// and `right` move the minimum and maximum X edges inward, `top`
    /// and `bottom` the minimum and maximum Y edges (the naming of a
    /// Y-down space). Negative amounts grow. An axis shrunk past its
    /// middle collapses to zero extent there.
    #[must_use]
    pub fn inset_sides(self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        let mut min = Vec2::new(self.min.x + left, self.min.y + top);
        let mut max = Vec2::new(self.max.x - right, self.max.y - bottom);
        if min.x > max.x {
            let middle = f32::midpoint(min.x, max.x);
            min.x = middle;
            max.x = middle;
        }
        if min.y > max.y {
            let middle = f32::midpoint(min.y, max.y);
            min.y = middle;
            max.y = middle;
        }
        Self { min, max }
    }

    /// This rectangle grown by `amount` on every side.
    #[must_use]
    pub fn expand(self, amount: f32) -> Self {
        self.inset(-amount)
    }

    /// This rectangle moved by `offset`.
    #[must_use]
    pub fn translate(self, offset: Vec2) -> Self {
        Self {
            min: self.min + offset,
            max: self.max + offset,
        }
    }

    /// This rectangle with both corners scaled about the origin.
    #[must_use]
    pub fn scale(self, factor: Vec2) -> Self {
        Self::from_corners(self.min * factor, self.max * factor)
    }

    /// `point` moved to the nearest position inside the rectangle
    /// (edges included).
    #[must_use]
    pub fn clamp_point(self, point: Vec2) -> Vec2 {
        point.max(self.min).min(self.max)
    }

    /// The point at normalized coordinates `uv` inside the rectangle:
    /// `(0, 0)` is `min`, `(1, 1)` is `max`.
    #[must_use]
    pub fn point_at(self, uv: Vec2) -> Vec2 {
        self.min + self.size() * uv
    }

    /// The normalized coordinates of `point` relative to the rectangle
    /// — the inverse of [`point_at`](Self::point_at). An axis with zero
    /// extent answers zero.
    #[must_use]
    pub fn normalize_point(self, point: Vec2) -> Vec2 {
        Vec2::new(
            crate::inverse_lerp(self.min.x, self.max.x, point.x),
            crate::inverse_lerp(self.min.y, self.max.y, point.y),
        )
    }

    /// Blend two rectangles corner by corner.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            min: self.min.lerp(other.min, t),
            max: self.max.lerp(other.max, t),
        }
    }

    /// The largest rectangle of the given aspect ratio (width over
    /// height) that fits inside this one, centred — letterboxing. An
    /// aspect that is not positive and finite has no such rectangle and
    /// answers this one unchanged.
    #[must_use]
    pub fn fit_aspect(self, aspect: f32) -> Self {
        if !(aspect > 0.0 && aspect.is_finite()) {
            return self;
        }
        let size = self.size();
        let fitted = if size.x > size.y * aspect {
            Vec2::new(size.y * aspect, size.y)
        } else {
            Vec2::new(size.x, size.x / aspect)
        };
        Self::from_center_size(self.center(), fitted)
    }

    /// Split at a distance from the minimum X edge into a left part of
    /// that width and the remainder. The distance is clamped to the
    /// rectangle.
    #[must_use]
    pub fn split_left(self, width: f32) -> (Self, Self) {
        let x = (self.min.x + width).max(self.min.x).min(self.max.x);
        (
            Self::from_min_max(self.min, Vec2::new(x, self.max.y)),
            Self::from_min_max(Vec2::new(x, self.min.y), self.max),
        )
    }

    /// The smallest whole-pixel rectangle covering this one, as an
    /// offset and an extent — the form a scissor rectangle or a texture
    /// region takes. The minimum corner rounds down and the maximum up;
    /// an empty rectangle has a zero extent.
    #[must_use]
    pub fn pixel_bounds(self) -> (IVec2, UVec2) {
        let low = IVec2::floor(self.min);
        let high = IVec2::floor(Vec2::new(self.max.x.ceil(), self.max.y.ceil()));
        (low, high.saturating_sub(low).as_uvec2())
    }

    /// Split at a distance from the minimum Y edge into a part of that
    /// height and the remainder. The distance is clamped to the
    /// rectangle.
    #[must_use]
    pub fn split_top(self, height: f32) -> (Self, Self) {
        let y = (self.min.y + height).max(self.min.y).min(self.max.y);
        (
            Self::from_min_max(self.min, Vec2::new(self.max.x, y)),
            Self::from_min_max(Vec2::new(self.min.x, y), self.max),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_and_measures_agree() {
        let r = Rect::from_xywh(10.0, 20.0, 30.0, 40.0);
        assert_eq!(
            r,
            Rect::from_min_max(Vec2::new(10.0, 20.0), Vec2::new(40.0, 60.0))
        );
        assert_eq!(r.size(), Vec2::new(30.0, 40.0));
        assert_eq!(r.center(), Vec2::new(25.0, 40.0));
        assert_eq!(r, Rect::from_center_size(r.center(), r.size()));
        assert_eq!(
            r.translate(Vec2::new(-10.0, -20.0)),
            Rect::from_xywh(0.0, 0.0, 30.0, 40.0)
        );
        assert_eq!(r.inset(5.0), Rect::from_xywh(15.0, 25.0, 20.0, 30.0));
        assert_eq!(
            r.inset(100.0).size(),
            Vec2::ZERO,
            "collapses, never inverts"
        );
        assert_eq!(r.point_at(Vec2::new(0.5, 0.25)), Vec2::new(25.0, 30.0));
        assert_eq!(
            r.normalize_point(Vec2::new(25.0, 30.0)),
            Vec2::new(0.5, 0.25)
        );
    }

    #[test]
    fn containment_is_half_open_and_overlap_needs_area() {
        let r = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        assert!(r.contains(Vec2::ZERO));
        assert!(r.contains(Vec2::new(9.999, 5.0)));
        assert!(
            !r.contains(Vec2::new(10.0, 5.0)),
            "the far edge belongs to the neighbour"
        );
        let neighbour = Rect::from_xywh(10.0, 0.0, 10.0, 10.0);
        assert!(!r.intersects(neighbour));
        assert_eq!(r.intersection(neighbour), None);
        let overlapping = Rect::from_xywh(5.0, 5.0, 10.0, 10.0);
        assert!(r.intersects(overlapping));
        assert_eq!(
            r.intersection(overlapping),
            Some(Rect::from_xywh(5.0, 5.0, 5.0, 5.0))
        );
        assert_eq!(r.union(neighbour), Rect::from_xywh(0.0, 0.0, 20.0, 10.0));
        assert!(r.union(neighbour).contains_rect(r));
        let (left, rest) = r.split_left(3.0);
        assert_eq!(left.width().to_bits(), 3.0_f32.to_bits());
        assert_eq!(rest, Rect::from_xywh(3.0, 0.0, 7.0, 10.0));
        assert_eq!(
            Rect::from_xywh(10.25, -3.5, 20.5, 8.0).pixel_bounds(),
            (IVec2::new(10, -4), UVec2::new(21, 9))
        );
        assert_eq!(
            Rect::from_min_max(Vec2::ONE, Vec2::ZERO).pixel_bounds().1,
            UVec2::ZERO
        );
        let wide = Rect::from_xywh(0.0, 0.0, 200.0, 50.0).fit_aspect(2.0);
        assert_eq!(wide, Rect::from_xywh(50.0, 0.0, 100.0, 50.0));
    }
}
