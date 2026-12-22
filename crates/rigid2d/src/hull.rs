//! Convex hulls of small point sets, for building polygons: near points are
//! welded, the hull is found by quickhull with exact side tests, and points
//! that lie within the weld distance of the line through their neighbours
//! are dropped.

use renew_fixed::{Fixed, Vec2, Wide};

use crate::Rigid2dError;
use crate::geometry::{MAX_POLYGON_VERTICES, Polygon};

/// Points closer than this are welded into one when a polygon is built from
/// points, and hull points closer than this to the line through their
/// neighbours are dropped: the linear slop, 0.005 m.
const WELD_DISTANCE: Fixed = Fixed::from_milli(5);

/// A list of at most [`MAX_POLYGON_VERTICES`] points.
#[derive(Clone, Copy)]
struct Points {
    items: [Vec2; MAX_POLYGON_VERTICES],
    len: usize,
}

impl Points {
    const fn new() -> Self {
        Self {
            items: [Vec2::ZERO; MAX_POLYGON_VERTICES],
            len: 0,
        }
    }

    fn push(&mut self, point: Vec2) {
        if self.len < MAX_POLYGON_VERTICES {
            self.items[self.len] = point;
            self.len += 1;
        }
    }

    fn remove(&mut self, index: usize) {
        self.items.copy_within(index + 1..self.len, index);
        self.len -= 1;
    }

    fn as_slice(&self) -> &[Vec2] {
        &self.items[..self.len]
    }
}

/// Twice the signed area of `a, b, p`, exact: positive when `p` is left of
/// the directed line `a → b`.
fn side(a: Vec2, b: Vec2, p: Vec2) -> Wide {
    (b - a).cross_wide(p - a)
}

/// Appends the hull chain strictly to the right of `a → b`, in order from
/// `a` to `b` and excluding both, chosen from `candidates`.
fn hull_right(a: Vec2, b: Vec2, candidates: &Points, out: &mut Points) {
    let mut right = Points::new();
    let mut farthest = None;
    let mut deepest = Wide::ZERO;
    for &p in candidates.as_slice() {
        let s = side(a, b, p);
        if s < Wide::ZERO {
            right.push(p);
            if s < deepest {
                deepest = s;
                farthest = Some(p);
            }
        }
    }
    let Some(c) = farthest else {
        return;
    };
    hull_right(a, c, &right, out);
    out.push(c);
    hull_right(c, b, &right, out);
}

/// The convex hull of `points`, counter-clockwise.
///
/// Points closer than `weld_distance` to an earlier point are dropped, then
/// the hull is found with exact side tests, then hull points within
/// `weld_distance` of the line through their two neighbours are removed
/// until none is. `None` when there are more than [`MAX_POLYGON_VERTICES`]
/// points or fewer than three hull points remain.
pub(crate) fn compute_hull(
    points: &[Vec2],
    weld_distance: Fixed,
) -> Option<([Vec2; MAX_POLYGON_VERTICES], usize)> {
    if points.len() < 3 || points.len() > MAX_POLYGON_VERTICES {
        return None;
    }
    let weld = weld_distance.max(Fixed::ZERO);
    let weld_sq = weld.wide_mul(weld);

    let mut unique = Points::new();
    for &p in points {
        let welded = unique.as_slice().iter().any(|&q| {
            let d = (p - q).length_squared_wide();
            d == Wide::ZERO || d < weld_sq
        });
        if !welded {
            unique.push(p);
        }
    }
    if unique.len < 3 {
        return None;
    }

    // The lowest-leftmost point is on the hull, and so is the point
    // farthest from it.
    let all = unique.as_slice();
    let mut first = all[0];
    for &p in &all[1..] {
        if p.x < first.x || (p.x == first.x && p.y < first.y) {
            first = p;
        }
    }
    let mut second = first;
    let mut far = Wide::ZERO;
    for &p in all {
        let d = (p - first).length_squared_wide();
        if d > far {
            far = d;
            second = p;
        }
    }

    let mut hull = Points::new();
    hull.push(first);
    hull_right(first, second, &unique, &mut hull);
    hull.push(second);
    hull_right(second, first, &unique, &mut hull);

    // Drop points that barely bend the outline.
    loop {
        let n = hull.len;
        if n < 3 {
            return None;
        }
        let items = hull.as_slice();
        let flat = (0..n).find(|&i| {
            let prev = items[(i + n - 1) % n];
            let next = items[(i + 1) % n];
            let s = side(prev, next, items[i]);
            let s = if s < Wide::ZERO { -s } else { s };
            s <= weld.wide_mul((next - prev).length())
        });
        match flat {
            Some(i) => hull.remove(i),
            None => break,
        }
    }
    Some((hull.items, hull.len))
}

impl Polygon {
    /// The convex hull of `points` as a polygon, its corners rounded by
    /// `radius` metres (zero for a sharp polygon).
    ///
    /// The points need not be in order or convex. Points closer than the
    /// linear slop (0.005 m) are welded, and points that lie within the slop
    /// of the line through their neighbours on the hull are dropped.
    ///
    /// # Errors
    ///
    /// [`Rigid2dError::InvalidShape`] for a negative radius, and
    /// [`Rigid2dError::DegeneratePolygon`] when there are more than
    /// [`MAX_POLYGON_VERTICES`] points or the hull does not enclose an area.
    pub fn from_points(points: &[Vec2], radius: Fixed) -> Result<Self, Rigid2dError> {
        if radius < Fixed::ZERO {
            return Err(Rigid2dError::InvalidShape);
        }
        let (hull, count) =
            compute_hull(points, WELD_DISTANCE).ok_or(Rigid2dError::DegeneratePolygon)?;
        Ok(Self::from_convex_ccw(&hull[..count], radius))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ccw(points: &[Vec2]) -> bool {
        let n = points.len();
        (0..n).all(|i| side(points[i], points[(i + 1) % n], points[(i + 2) % n]) > Wide::ZERO)
    }

    #[test]
    fn hull_of_square_with_interior_and_duplicates() {
        let points = [
            Vec2::from_ints(1, 1),
            Vec2::new(Fixed::HALF, Fixed::HALF),
            Vec2::from_ints(0, 0),
            Vec2::from_ints(1, 0),
            Vec2::from_ints(1, 1),
            Vec2::new(Fixed::from_bits(10), Fixed::ZERO),
            Vec2::from_ints(0, 1),
            Vec2::new(Fixed::HALF, Fixed::ONE),
        ];
        let (hull, n) = compute_hull(&points, WELD_DISTANCE).unwrap();
        assert_eq!(n, 4);
        let hull = &hull[..n];
        assert!(ccw(hull));
        for corner in [
            Vec2::from_ints(0, 0),
            Vec2::from_ints(1, 0),
            Vec2::from_ints(1, 1),
            Vec2::from_ints(0, 1),
        ] {
            assert!(hull.contains(&corner), "missing {corner:?}");
        }
    }

    #[test]
    fn hull_rejects_degenerate_input() {
        let line = [
            Vec2::from_ints(0, 0),
            Vec2::from_ints(1, 0),
            Vec2::from_ints(3, 0),
        ];
        assert!(compute_hull(&line, WELD_DISTANCE).is_none());
        let welded = [
            Vec2::ZERO,
            Vec2::new(Fixed::from_bits(5), Fixed::ZERO),
            Vec2::from_ints(1, 0),
        ];
        assert!(compute_hull(&welded, WELD_DISTANCE).is_none());
        let many = [Vec2::ZERO; 9];
        assert!(compute_hull(&many, WELD_DISTANCE).is_none());
    }

    #[test]
    fn polygon_from_points() {
        let points = [
            Vec2::from_ints(2, 0),
            Vec2::from_ints(0, 0),
            Vec2::from_ints(0, 2),
            Vec2::from_ints(2, 2),
        ];
        let p = Polygon::from_points(&points, Fixed::ZERO).unwrap();
        assert_eq!(p.count(), 4);
        assert!(ccw(p.vertices()));
        assert_eq!(p.centroid(), Vec2::from_ints(1, 1));
        for (i, n) in p.normals().iter().enumerate() {
            let next = p.vertices()[(i + 1) % 4];
            assert_eq!(n.dot(next - p.vertices()[i]), Fixed::ZERO);
            assert!(n.dot(p.vertices()[i] - p.centroid()) > Fixed::ZERO);
        }
        assert_eq!(
            Polygon::from_points(&points, -Fixed::ONE),
            Err(Rigid2dError::InvalidShape)
        );
        assert_eq!(
            Polygon::from_points(&points[..2], Fixed::ZERO),
            Err(Rigid2dError::DegeneratePolygon)
        );
    }

    #[test]
    fn hull_keeps_eight_points_of_an_octagon() {
        let mut points = [Vec2::ZERO; 8];
        for (i, p) in points.iter_mut().enumerate() {
            let angle = renew_fixed::Angle::from_turn_ratio(i as i32 * 3 % 8, 8);
            *p = Vec2::from_angle(angle) * Fixed::from_int(2);
        }
        let (hull, n) = compute_hull(&points, WELD_DISTANCE).unwrap();
        assert_eq!(n, 8);
        assert!(ccw(&hull[..n]));
    }
}
