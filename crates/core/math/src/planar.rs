//! 2D segment and polygon queries: intersection, area, containment —
//! for hit regions, outlines and anything drawn flat.

use crate::Vec2;

/// Where two segments `a0..a1` and `b0..b1` cross, as fractions
/// `(s, t)` along each: the point is `a0 + (a1 - a0) * s`. Touching at
/// an end counts. `None` when they miss, are parallel, or lie along the
/// same line (which has no single crossing point).
#[must_use]
pub fn segment_intersection_parameters_2d(
    a0: Vec2,
    a1: Vec2,
    b0: Vec2,
    b1: Vec2,
) -> Option<(f32, f32)> {
    let da = a1 - a0;
    let db = b1 - b0;
    let denominator = da.perp_dot(db);
    if denominator == 0.0 || !denominator.is_finite() {
        return None;
    }
    let offset = b0 - a0;
    let s = offset.perp_dot(db) / denominator;
    let t = offset.perp_dot(da) / denominator;
    ((0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t)).then_some((s, t))
}

/// The point where two segments cross (see
/// [`segment_intersection_parameters_2d`]).
#[must_use]
pub fn segment_intersection_2d(a0: Vec2, a1: Vec2, b0: Vec2, b1: Vec2) -> Option<Vec2> {
    segment_intersection_parameters_2d(a0, a1, b0, b1).map(|(s, _)| a0 + (a1 - a0) * s)
}

/// Where two infinite lines meet, each given by a point and a
/// direction. `None` for parallel lines.
#[must_use]
pub fn line_intersection_2d(
    point_a: Vec2,
    direction_a: Vec2,
    point_b: Vec2,
    direction_b: Vec2,
) -> Option<Vec2> {
    let denominator = direction_a.perp_dot(direction_b);
    if denominator == 0.0 || !denominator.is_finite() {
        return None;
    }
    let s = (point_b - point_a).perp_dot(direction_b) / denominator;
    Some(point_a + direction_a * s)
}

/// The signed area of a simple polygon given by its vertices in order
/// (the closing edge is implied). Positive when the vertices turn from
/// +X toward +Y: counter-clockwise where Y points up, clockwise on a
/// Y-down screen. Fewer than three vertices enclose nothing.
#[must_use]
pub fn polygon_signed_area(vertices: &[Vec2]) -> f32 {
    let Some(&last) = vertices.last() else {
        return 0.0;
    };
    let mut previous = last;
    let mut doubled = 0.0;
    for &vertex in vertices {
        doubled += previous.perp_dot(vertex);
        previous = vertex;
    }
    doubled * 0.5
}

/// The centroid (centre of area) of a simple polygon. A polygon with no
/// area answers the average of its vertices; no vertices answer zero.
#[must_use]
pub fn polygon_centroid(vertices: &[Vec2]) -> Vec2 {
    let Some(&last) = vertices.last() else {
        return Vec2::ZERO;
    };
    let mut previous = last;
    let mut doubled_area = 0.0;
    let mut weighted = Vec2::ZERO;
    let mut sum = Vec2::ZERO;
    for &vertex in vertices {
        let cross = previous.perp_dot(vertex);
        doubled_area += cross;
        weighted += (previous + vertex) * cross;
        sum += vertex;
        previous = vertex;
    }
    if doubled_area.abs() > 0.0 {
        weighted / (3.0 * doubled_area)
    } else {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a vertex count is far below f32's exact-integer range"
        )]
        let count = vertices.len() as f32;
        sum / count
    }
}

/// Whether `point` is inside a polygon given by its vertices in order,
/// by the even-odd rule: works for concave and self-crossing outlines
/// and either winding. A point exactly on an edge may be reported
/// either way.
#[must_use]
pub fn point_in_polygon(point: Vec2, vertices: &[Vec2]) -> bool {
    let Some(&last) = vertices.last() else {
        return false;
    };
    let mut inside = false;
    let mut previous = last;
    for &vertex in vertices {
        // Count the edges a ray toward +X crosses. The half-open test on
        // y assigns each vertex to exactly one of its two edges.
        if (vertex.y > point.y) != (previous.y > point.y) {
            let along = (point.y - vertex.y) / (previous.y - vertex.y);
            if point.x < vertex.x + (previous.x - vertex.x) * along {
                inside = !inside;
            }
        }
        previous = vertex;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_and_lines_cross_where_expected() {
        let crossing = segment_intersection_2d(
            Vec2::new(0.0, 0.0),
            Vec2::new(4.0, 4.0),
            Vec2::new(0.0, 4.0),
            Vec2::new(4.0, 0.0),
        );
        assert_eq!(crossing, Some(Vec2::new(2.0, 2.0)));
        let (s, t) = segment_intersection_parameters_2d(
            Vec2::ZERO,
            Vec2::new(4.0, 0.0),
            Vec2::new(1.0, -1.0),
            Vec2::new(1.0, 3.0),
        )
        .expect("they cross");
        assert!((s - 0.25).abs() < 1e-6 && (t - 0.25).abs() < 1e-6);
        // Short of each other, parallel, and collinear.
        assert!(
            segment_intersection_2d(
                Vec2::ZERO,
                Vec2::X,
                Vec2::new(2.0, -1.0),
                Vec2::new(2.0, 1.0)
            )
            .is_none()
        );
        assert!(segment_intersection_2d(Vec2::ZERO, Vec2::X, Vec2::Y, Vec2::ONE).is_none());
        assert!(
            segment_intersection_2d(Vec2::ZERO, Vec2::X, Vec2::X * 0.5, Vec2::X * 2.0).is_none()
        );
        // Touching at an end counts.
        assert_eq!(
            segment_intersection_2d(Vec2::ZERO, Vec2::X, Vec2::X, Vec2::ONE),
            Some(Vec2::X)
        );
        assert_eq!(
            line_intersection_2d(Vec2::ZERO, Vec2::X, Vec2::new(5.0, 5.0), Vec2::Y),
            Some(Vec2::new(5.0, 0.0))
        );
        assert!(line_intersection_2d(Vec2::ZERO, Vec2::X, Vec2::Y, -Vec2::X).is_none());
    }

    #[test]
    fn polygons_report_area_centroid_and_containment() {
        // An L: a 4x4 square with its upper-right 2x2 quarter removed.
        let l_shape = [
            Vec2::new(0.0, 0.0),
            Vec2::new(4.0, 0.0),
            Vec2::new(4.0, 2.0),
            Vec2::new(2.0, 2.0),
            Vec2::new(2.0, 4.0),
            Vec2::new(0.0, 4.0),
        ];
        assert!((polygon_signed_area(&l_shape) - 12.0).abs() < 1e-5);
        let mut reversed = l_shape;
        reversed.reverse();
        assert!((polygon_signed_area(&reversed) + 12.0).abs() < 1e-5);
        // Three 2x2 squares centred at (1,1), (3,1), (1,3).
        let centroid = polygon_centroid(&l_shape);
        assert!((centroid - Vec2::new(5.0 / 3.0, 5.0 / 3.0)).length() < 1e-5);
        assert!((polygon_centroid(&reversed) - centroid).length() < 1e-5);
        assert!(point_in_polygon(Vec2::new(1.0, 3.0), &l_shape));
        assert!(point_in_polygon(Vec2::new(3.0, 1.0), &reversed));
        assert!(
            !point_in_polygon(Vec2::new(3.0, 3.0), &l_shape),
            "the notch"
        );
        assert!(!point_in_polygon(Vec2::new(-1.0, 1.0), &l_shape));
        assert!(
            !point_in_polygon(Vec2::new(5.0, 2.0), &l_shape),
            "level with a vertex"
        );
        assert!(!point_in_polygon(Vec2::ONE, &[]));
        assert_eq!(
            polygon_signed_area(&[Vec2::ZERO, Vec2::X]).to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(
            polygon_centroid(&[Vec2::ZERO, Vec2::new(2.0, 0.0)]),
            Vec2::X
        );
    }
}
