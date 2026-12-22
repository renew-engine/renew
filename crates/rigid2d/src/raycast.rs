//! Ray casts against each kind of shape, and point containment.
//!
//! Hit fractions are formed from full-width products and rounded once, and
//! hit points are placed from the unrounded ratio rather than from the
//! rounded fraction, so a long ray keeps its hit point to the raw unit. A
//! ray that starts inside a solid shape does not hit it.

use renew_fixed::{Fixed, Transform2, Vec2, Wide};

use crate::distance::{div_round, scale_ratio};
use crate::geometry::{Geometry, Polygon};
use crate::math::{Xf, sat64};

/// A ray in a shape's local frame: from `origin` along `translation`, as far
/// as `max_fraction` of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RayCastInput {
    pub origin: Vec2,
    pub translation: Vec2,
    pub max_fraction: Fixed,
}

/// A hit: the fraction of the translation, the point and the unit surface
/// normal.
type Hit = (Fixed, Vec2, Vec2);

/// Which side of a segment a ray must start on to hit it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Both,
    Left,
    Right,
}

/// The length of `v` with 32 fractional bits.
fn length_q32(v: Vec2) -> i128 {
    let len2 = v.length_squared_wide().to_bits().unsigned_abs();
    (len2 << 32).isqrt() as i128
}

/// Whether `p` lies within `radius` of the segment `a → b`, exactly.
pub(crate) fn within_segment(p: Vec2, a: Vec2, b: Vec2, radius: Fixed) -> bool {
    let r2 = radius.wide_mul(radius);
    let e = b - a;
    let w = p - a;
    let we = w.dot_wide(e);
    let ee = e.length_squared_wide();
    if we <= Wide::ZERO {
        w.length_squared_wide() <= r2
    } else if we >= ee {
        (p - b).length_squared_wide() <= r2
    } else {
        let c = e.cross_wide(w).to_bits();
        c.saturating_mul(c) <= r2.to_bits().saturating_mul(ee.to_bits())
    }
}

/// The first hit of the ray on a circle, from outside.
fn ray_circle(center: Vec2, radius: Fixed, input: &RayCastInput) -> Option<Hit> {
    let d = input.translation;
    let length = length_q32(d);
    if length == 0 {
        return None;
    }
    let s = input.origin - center;
    // Distance along the ray to the point of closest approach, and how far
    // the centre lies from the ray's line, both in metres.
    let along = div_round((-s.dot_wide(d)).to_bits().saturating_mul(1 << 16), length);
    let off = div_round(s.cross_wide(d).to_bits().saturating_mul(1 << 16), length);
    let along = Fixed::from_bits(sat64(along));
    let off = Fixed::from_bits(sat64(off));
    let half_chord = (radius.wide_mul(radius) - off.wide_mul(off)).checked_sqrt()?;
    let t = along - half_chord;
    if t < Fixed::ZERO {
        return None;
    }
    let t_q48 = i128::from(t.to_bits()) << 32; // t < 2^63, so this fits
    if t_q48 > i128::from(input.max_fraction.to_bits()).saturating_mul(length) {
        return None;
    }
    let fraction = Fixed::from_bits(sat64(div_round(t_q48, length)));
    let point = input.origin + scale_ratio(d, i128::from(t.to_bits()) << 16, length);
    let normal = (point - center).normalize()?;
    Some((fraction, point, normal))
}

/// The hit of the ray on the segment `a → b`, from the given side.
fn ray_segment(a: Vec2, b: Vec2, side: Side, input: &RayCastInput) -> Option<Hit> {
    let d = input.translation;
    let e = b - a;
    let w = a - input.origin;
    let start_side = e.cross_wide(input.origin - a);
    match side {
        Side::Left if start_side < Wide::ZERO => return None,
        Side::Right if start_side > Wide::ZERO => return None,
        _ => {}
    }
    let den = d.cross_wide(e).to_bits();
    if den == 0 {
        return None;
    }
    let sign = den.signum();
    let den = den.abs();
    let t = w.cross_wide(e).to_bits() * sign;
    let s = w.cross_wide(d).to_bits() * sign;
    if t < 0 || s < 0 || s > den {
        return None;
    }
    if t.saturating_mul(1 << 16) > i128::from(input.max_fraction.to_bits()).saturating_mul(den) {
        return None;
    }
    let mut normal = Vec2::new(e.y, -e.x).normalize()?;
    if normal.dot_wide(d) > Wide::ZERO {
        normal = -normal;
    }
    Some((
        Fixed::from_bits(sat64(div_round(t.saturating_mul(1 << 16), den))),
        input.origin + scale_ratio(d, t, den),
        normal,
    ))
}

/// The nearer of two hits; the first on a tie.
fn nearer(best: Option<Hit>, candidate: Option<Hit>) -> Option<Hit> {
    match (best, candidate) {
        (Some(b), Some(c)) => Some(if c.0 < b.0 { c } else { b }),
        (b, c) => b.or(c),
    }
}

/// Whether `p` is inside the sharp core of a polygon of three or more
/// vertices, boundary included.
fn inside_core(polygon: &Polygon, p: Vec2) -> bool {
    let v = polygon.vertices();
    let n = v.len();
    // A rounded box can collapse to a segment or a point. Every point
    // on that infinite line then ties all half planes. Leave these ties
    // to the finite edge and corner tests in contains_local_polygon.
    let mut interior = false;
    for i in 0..n {
        let e = v[if i + 1 < n { i + 1 } else { 0 }] - v[i];
        let side = Vec2::new(e.y, -e.x).dot_wide(p - v[i]);
        if side > Wide::ZERO {
            return false;
        }
        interior |= side < Wide::ZERO;
    }
    interior
}

/// The ray against a sharp polygon, by clipping it to each edge's half
/// plane.
fn ray_sharp_polygon(polygon: &Polygon, input: &RayCastInput) -> Option<Hit> {
    let v = polygon.vertices();
    let n = v.len();
    if n < 3 {
        return if n == 2 {
            ray_segment(v[0], v[1], Side::Both, input)
        } else {
            None
        };
    }
    let d = input.translation;
    // The clipped interval as fractions `num / den`, `den > 0`.
    let (mut lower_num, mut lower_den) = (0i128, 1i128);
    let (mut upper_num, mut upper_den) = (i128::from(input.max_fraction.to_bits()), 1i128 << 16);
    let mut entry = None;
    for i in 0..n {
        let e = v[if i + 1 < n { i + 1 } else { 0 }] - v[i];
        let outward = Vec2::new(e.y, -e.x);
        let num = outward.dot_wide(v[i] - input.origin).to_bits();
        let den = outward.dot_wide(d).to_bits();
        if den == 0 {
            if num < 0 {
                return None;
            }
        } else if den < 0 {
            // Entering: the crossing num/den is later than the lower bound.
            if num.saturating_mul(lower_den) < lower_num.saturating_mul(den) {
                lower_num = -num;
                lower_den = -den;
                entry = Some(i);
            }
        } else if num.saturating_mul(upper_den) < upper_num.saturating_mul(den) {
            upper_num = num;
            upper_den = den;
        }
        if upper_num.saturating_mul(lower_den) < lower_num.saturating_mul(upper_den) {
            return None;
        }
    }
    let i = entry?;
    Some((
        Fixed::from_bits(sat64(div_round(
            lower_num.saturating_mul(1 << 16),
            lower_den,
        ))),
        input.origin + scale_ratio(d, lower_num, lower_den),
        polygon.normals[i],
    ))
}

/// The ray against a polygon grown by its radius: the nearest hit on the
/// edges pushed out by the radius and on the discs at the corners.
fn ray_rounded_polygon(polygon: &Polygon, input: &RayCastInput) -> Option<Hit> {
    let v = polygon.vertices();
    let n = v.len();
    let r = polygon.radius;
    if contains_local_polygon(polygon, input.origin) {
        return None;
    }
    let mut best = None;
    for i in 0..n {
        best = nearer(best, ray_circle(v[i], r, input));
        if n >= 2 {
            let next = v[if i + 1 < n { i + 1 } else { 0 }];
            if next != v[i] {
                let offset = polygon.normals[i] * r;
                best = nearer(
                    best,
                    ray_segment(v[i] + offset, next + offset, Side::Right, input),
                );
            }
        }
    }
    best
}

/// Whether the local point lies in the polygon grown by its radius.
fn contains_local_polygon(polygon: &Polygon, p: Vec2) -> bool {
    let v = polygon.vertices();
    let n = v.len();
    if inside_core(polygon, p) {
        return true;
    }
    if polygon.radius <= Fixed::ZERO {
        return false;
    }
    (0..n).any(|i| {
        within_segment(
            p,
            v[i],
            v[if i + 1 < n { i + 1 } else { 0 }],
            polygon.radius,
        )
    })
}

impl Geometry {
    /// The ray cast in the geometry's own frame.
    pub(crate) fn ray_cast_local(&self, input: &RayCastInput) -> Option<Hit> {
        match self {
            Self::Circle(c) => ray_circle(c.center, c.radius, input),
            Self::Capsule(c) => {
                if c.center1 == c.center2 {
                    return ray_circle(c.center1, c.radius, input);
                }
                if within_segment(input.origin, c.center1, c.center2, c.radius) {
                    return None;
                }
                let e = c.center2 - c.center1;
                let offset = Vec2::new(e.y, -e.x).normalize()? * c.radius;
                let mut best = ray_circle(c.center1, c.radius, input);
                best = nearer(best, ray_circle(c.center2, c.radius, input));
                best = nearer(
                    best,
                    ray_segment(c.center1 + offset, c.center2 + offset, Side::Right, input),
                );
                nearer(
                    best,
                    ray_segment(c.center1 - offset, c.center2 - offset, Side::Left, input),
                )
            }
            Self::Polygon(p) => {
                if p.radius > Fixed::ZERO {
                    ray_rounded_polygon(p, input)
                } else {
                    ray_sharp_polygon(p, input)
                }
            }
            Self::Segment(s) => ray_segment(s.point1, s.point2, Side::Both, input),
            Self::ChainSegment(s) => {
                ray_segment(s.segment.point1, s.segment.point2, Side::Left, input)
            }
        }
    }

    /// Casts the ray from `origin` along `translation` against this geometry
    /// placed at `pose`, all in world space.
    ///
    /// Returns the fraction of `translation` travelled to the first hit (in
    /// `[0, 1]`), the hit point and the unit surface normal there, which
    /// faces the ray. A ray that starts inside a circle, capsule or polygon
    /// does not hit it. Segments are hit from either side; a chain segment
    /// only from its open side (the left of `point1 → point2`), so a ray
    /// leaving the solid passes through.
    #[must_use]
    pub fn ray_cast(
        &self,
        pose: Transform2,
        origin: Vec2,
        translation: Vec2,
    ) -> Option<(Fixed, Vec2, Vec2)> {
        let xf = Xf::from_transform(pose);
        let input = RayCastInput {
            origin: xf.inv_apply(origin),
            translation: xf.inv_rotate(translation),
            max_fraction: Fixed::ONE,
        };
        let (fraction, point, normal) = self.ray_cast_local(&input)?;
        Some((fraction, xf.apply(point), xf.rotate(normal)))
    }

    /// Whether the world point `point` lies inside this geometry placed at
    /// `pose`, boundary included. Segments and chain segments contain no
    /// points.
    #[must_use]
    pub fn contains_point(&self, pose: Transform2, point: Vec2) -> bool {
        let p = Xf::from_transform(pose).inv_apply(point);
        match self {
            Self::Circle(c) => (p - c.center).length_squared_wide() <= c.radius.wide_mul(c.radius),
            Self::Capsule(c) => within_segment(p, c.center1, c.center2, c.radius),
            Self::Polygon(poly) => contains_local_polygon(poly, p),
            Self::Segment(_) | Self::ChainSegment(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Capsule, ChainSegment, Circle, Segment};
    use renew_fixed::Angle;

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::from_ints(x, y)
    }

    fn close(actual: Fixed, expected: Fixed, tolerance_raw: i64) {
        assert!(
            (actual - expected).abs() <= Fixed::from_bits(tolerance_raw),
            "{actual:?} is not within {tolerance_raw} raw of {expected:?}"
        );
    }

    const HERE: Transform2 = Transform2::IDENTITY;

    #[test]
    fn ray_hits_circle() {
        let g = Geometry::Circle(Circle::new(Fixed::ONE).at(v(5, 0)));
        let (f, p, n) = g.ray_cast(HERE, v(0, 0), v(10, 0)).unwrap();
        assert_eq!(f, Fixed::from_ratio(2, 5));
        assert_eq!(p, v(4, 0));
        assert_eq!(n, -Vec2::X);
        // Too short, pointing away, and starting inside all miss.
        assert!(g.ray_cast(HERE, v(0, 0), v(3, 0)).is_none());
        assert!(g.ray_cast(HERE, v(0, 0), v(-10, 0)).is_none());
        assert!(g.ray_cast(HERE, v(5, 0), v(10, 0)).is_none());
        assert!(g.contains_point(HERE, v(5, 1)));
        assert!(!g.contains_point(HERE, v(6, 1)));
    }

    #[test]
    fn long_ray_keeps_its_hit_point() {
        let g = Geometry::Circle(Circle::new(Fixed::ONE).at(v(0, 0)));
        let (_, p, _) = g.ray_cast(HERE, v(-1000, 0), v(3000, 0)).unwrap();
        assert_eq!(p, v(-1, 0));
    }

    #[test]
    fn ray_hits_capsule_side_and_cap() {
        let g = Geometry::Capsule(Capsule::horizontal(Fixed::TWO, Fixed::HALF));
        let (f, p, n) = g.ray_cast(HERE, v(1, 5), v(0, -10)).unwrap();
        assert_eq!(f, Fixed::from_ratio(9, 20));
        assert_eq!(p, Vec2::new(Fixed::ONE, Fixed::HALF));
        assert_eq!(n, Vec2::Y);
        let (f, p, n) = g.ray_cast(HERE, v(10, 0), v(-10, 0)).unwrap();
        assert_eq!(f, Fixed::from_ratio(3, 4));
        assert_eq!(p, Vec2::new(Fixed::from_ratio(5, 2), Fixed::ZERO));
        assert_eq!(n, Vec2::X);
        assert!(g.ray_cast(HERE, v(0, 0), v(0, 10)).is_none());
        assert!(g.contains_point(HERE, Vec2::new(Fixed::from_ratio(5, 2), Fixed::ZERO)));
    }

    #[test]
    fn ray_hits_turned_box() {
        let g = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        let pose = Transform2::new(v(4, 0), Angle::QUARTER);
        let (f, p, n) = g.ray_cast(pose, v(0, 0), v(8, 0)).unwrap();
        assert_eq!(f, Fixed::from_ratio(3, 8));
        assert_eq!(p, v(3, 0));
        assert_eq!(n, -Vec2::X);
        assert!(g.ray_cast(pose, v(4, 0), v(8, 0)).is_none());
        let half_up = Vec2::new(Fixed::ZERO, Fixed::HALF);
        assert_eq!(
            g.ray_cast(pose, half_up, v(8, 0)).unwrap().0,
            Fixed::from_ratio(3, 8)
        );
        assert!(g.ray_cast(pose, v(0, 2), v(8, 0)).is_none());
        assert!(g.contains_point(pose, v(5, 1)));
        assert!(!g.contains_point(pose, v(6, 1)));
    }

    #[test]
    fn ray_hits_rounded_box_face_and_corner() {
        let g = Geometry::Polygon(Polygon::new_rounded_box(
            Fixed::ONE,
            Fixed::ONE,
            Fixed::HALF,
        ));
        let (f, p, n) = g.ray_cast(HERE, v(-5, 0), v(10, 0)).unwrap();
        assert_eq!(f, Fixed::from_ratio(7, 20));
        assert_eq!(p, Vec2::new(-Fixed::from_ratio(3, 2), Fixed::ZERO));
        assert_eq!(n, -Vec2::X);
        // Diagonally onto the corner disc: hits at the corner plus r/√2.
        let (_, p, n) = g.ray_cast(HERE, v(5, 5), v(-10, -10)).unwrap();
        close(
            p.x,
            Fixed::ONE + Fixed::from_milli(354) - Fixed::from_bits(30),
            2,
        );
        close(n.x, n.y, 1);
        // Through the gap a sharp box would leave at its corner.
        assert!(g.contains_point(
            HERE,
            Vec2::new(Fixed::from_ratio(5, 4), Fixed::from_ratio(5, 4))
        ));
        assert!(!g.contains_point(
            HERE,
            Vec2::new(Fixed::from_ratio(7, 5), Fixed::from_ratio(7, 5))
        ));
        assert!(g.ray_cast(HERE, v(0, 0), v(10, 0)).is_none());
    }

    #[test]
    fn ray_hits_segment_from_both_sides() {
        let g = Geometry::Segment(Segment::new(v(-1, 2), v(1, 2)));
        let (f, _, n) = g.ray_cast(HERE, v(0, 0), v(0, 4)).unwrap();
        assert_eq!(f, Fixed::HALF);
        assert_eq!(n, -Vec2::Y);
        let (f, _, n) = g.ray_cast(HERE, v(0, 4), v(0, -4)).unwrap();
        assert_eq!(f, Fixed::HALF);
        assert_eq!(n, Vec2::Y);
        assert!(g.ray_cast(HERE, v(2, 0), v(0, 4)).is_none());
        assert!(!g.contains_point(HERE, v(0, 2)));
    }

    #[test]
    fn chain_segment_is_one_sided() {
        // Left to right: the ground is below, the open side above.
        let g = Geometry::ChainSegment(ChainSegment {
            ghost1: v(-2, 0),
            segment: Segment::new(v(-1, 0), v(1, 0)),
            ghost2: v(2, 0),
            chain: u32::MAX,
        });
        let (f, p, n) = g.ray_cast(HERE, v(0, 2), v(0, -4)).unwrap();
        assert_eq!(f, Fixed::HALF);
        assert_eq!(p, v(0, 0));
        assert_eq!(n, Vec2::Y);
        assert!(g.ray_cast(HERE, v(0, -2), v(0, 4)).is_none());
    }

    #[test]
    fn rays_parallel_to_segments_and_through_degenerate_capsules() {
        let a = v(1, -1);
        let b = v(1, 1);
        let line = Geometry::Segment(crate::Segment::new(a, b));
        assert!(line.ray_cast(HERE, v(0, 0), Vec2::Y).is_none());
        assert!(line.ray_cast(HERE, v(-2, 0), Vec2::X).is_none());
        let p = Geometry::Polygon(Polygon::from_convex_ccw(&[a, b], Fixed::ZERO));
        assert_eq!(
            p.ray_cast(HERE, v(0, 0), v(2, 0)),
            line.ray_cast(HERE, v(0, 0), v(2, 0))
        );
        let c = Geometry::Capsule(Capsule::new(a, a, Fixed::HALF));
        let circle = Geometry::Circle(Circle::new(Fixed::HALF).at(a));
        assert_eq!(
            c.ray_cast(HERE, v(0, -1), v(2, 0)),
            circle.ray_cast(HERE, v(0, -1), v(2, 0))
        );
        assert!(circle.ray_cast(HERE, v(0, 0), Vec2::ZERO).is_none());
        let point = Geometry::Polygon(Polygon::from_convex_ccw(&[a], Fixed::ZERO));
        assert!(point.ray_cast(HERE, v(0, -1), v(2, 0)).is_none());
        let square = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        assert!(square.ray_cast(HERE, v(-2, 0), v(1, 4)).is_none());
    }

    #[test]
    fn collapsed_rounded_boxes_have_a_ray_castable_boundary() {
        let bar = Geometry::Polygon(Polygon::new_rounded_box(
            Fixed::ONE,
            Fixed::ZERO,
            Fixed::HALF,
        ));
        assert!(bar.contains_point(HERE, Vec2::X));
        assert!(!bar.contains_point(HERE, v(-2, 0)));
        let (_, point, normal) = bar.ray_cast(HERE, v(-2, 0), v(4, 0)).unwrap();
        assert_eq!(point, -Vec2::X * Fixed::from_ratio(3, 2));
        assert_eq!(normal, -Vec2::X);
        for polygon in [
            Polygon::new_rounded_box(Fixed::ZERO, Fixed::ZERO, Fixed::HALF),
            Polygon::from_convex_ccw(&[Vec2::ZERO], Fixed::HALF),
        ] {
            let g = Geometry::Polygon(polygon);
            let (_, p, n) = g.ray_cast(HERE, v(-2, 0), v(4, 0)).unwrap();
            assert_eq!(p, -Vec2::X * Fixed::HALF);
            assert_eq!(n, -Vec2::X);
        }
    }
}
