//! Axis-aligned bounding box. Layout: `min` then `max` ([`Vec3`] each),
//! 24 bytes, `#[repr(C)]`.

use crate::{Mat4, Vec3};

/// An axis-aligned box, stored as its component-wise minimum and maximum
/// corners. Invariant: `min` does not exceed `max` on any axis (checked
/// by a debug assertion at construction).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb3 {
    /// The corner with the smallest coordinate on every axis.
    pub min: Vec3,
    /// The corner with the largest coordinate on every axis.
    pub max: Vec3,
}

impl Aabb3 {
    /// Caller contract: `min` does not exceed `max` on any axis (debug
    /// assertion).
    #[must_use]
    pub fn new(min: Vec3, max: Vec3) -> Self {
        debug_assert!(
            min.x <= max.x && min.y <= max.y && min.z <= max.z,
            "Aabb3 requires min <= max on every axis"
        );
        Self { min, max }
    }

    /// The tightest box around a set of points; `None` for no points
    /// (an empty set has no bounds — a normal, cause-free absence).
    ///
    /// Caller contract: coordinates are finite (debug assertion; in
    /// release, garbage in, garbage out).
    ///
    /// **A NaN coordinate is silently dropped, not order-corrupting.**
    /// `f32::min` and `f32::max` return the non-NaN operand, so a NaN
    /// point loses every comparison and the resulting box is the box of
    /// the *other* points — a plausible answer computed from an input
    /// the caller never meant. That is worse than a corrupted ordering,
    /// which at least looks wrong, and it is why the check is on the
    /// inputs rather than on the folded result.
    #[must_use]
    pub fn from_points(points: &[Vec3]) -> Option<Self> {
        debug_assert!(
            points
                .iter()
                .all(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite()),
            "from_points requires finite coordinates"
        );
        let (&first, rest) = points.split_first()?;
        let (min, max) = rest.iter().fold((first, first), |(low, high), &point| {
            (low.min(point), high.max(point))
        });
        Some(Self { min, max })
    }

    /// The corner with the smallest coordinate on every axis.
    #[must_use]
    pub const fn min(self) -> Vec3 {
        self.min
    }

    /// The corner with the largest coordinate on every axis.
    #[must_use]
    pub const fn max(self) -> Vec3 {
        self.max
    }

    /// The centre of the box.
    #[must_use]
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// The box's full size along each axis, `max - min`.
    #[must_use]
    pub fn extents(self) -> Vec3 {
        self.max - self.min
    }

    /// The smallest box containing both operands.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    /// Whether the point lies inside or on the boundary. Branchless: the
    /// six comparisons combine through `all`, never through
    /// short-circuit evaluation.
    #[must_use]
    pub fn contains(self, point: Vec3) -> bool {
        all([
            self.min.x <= point.x,
            point.x <= self.max.x,
            self.min.y <= point.y,
            point.y <= self.max.y,
            self.min.z <= point.z,
            point.z <= self.max.z,
        ])
    }

    /// Whether two boxes overlap (touching counts). The intersection of
    /// two boxes is `[max of mins, min of maxes]`; they overlap exactly
    /// when that interval is non-empty on every axis. Branchless via
    /// `all`.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        let low = self.min.max(other.min);
        let high = self.max.min(other.max);
        all([low.x <= high.x, low.y <= high.y, low.z <= high.z])
    }
}

impl Aabb3 {
    /// The box centred on `center` reaching `half_extents` along each
    /// axis in both directions. Negative half extents are taken by
    /// magnitude.
    #[must_use]
    pub fn from_center_half_extents(center: Vec3, half_extents: Vec3) -> Self {
        let half = half_extents.abs();
        Self {
            min: center - half,
            max: center + half,
        }
    }

    /// The box spanned by two opposite corners given in any order.
    #[must_use]
    pub fn from_corners(a: Vec3, b: Vec3) -> Self {
        Self {
            min: a.min(b),
            max: a.max(b),
        }
    }

    /// Half the box's size along each axis.
    #[must_use]
    pub fn half_extents(self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    /// The box's full size along each axis (the same as
    /// [`extents`](Self::extents)).
    #[must_use]
    pub fn size(self) -> Vec3 {
        self.max - self.min
    }

    /// The box's volume.
    #[must_use]
    pub fn volume(self) -> f32 {
        let size = self.size();
        size.x * size.y * size.z
    }

    /// The total area of the six faces — the cost measure a bounding
    /// volume hierarchy minimises.
    #[must_use]
    pub fn surface_area(self) -> f32 {
        let size = self.size();
        2.0 * (size.x * size.y + size.y * size.z + size.z * size.x)
    }

    /// Grow the box, in place, just enough to contain `point`.
    pub fn expand_to_include(&mut self, point: Vec3) {
        self.min = self.min.min(point);
        self.max = self.max.max(point);
    }

    /// This box grown just enough to contain `point`.
    #[must_use]
    pub fn including(self, point: Vec3) -> Self {
        Self {
            min: self.min.min(point),
            max: self.max.max(point),
        }
    }

    /// This box pushed outward by `margin` on every side (inward for a
    /// negative margin, never past its own centre). A NaN margin leaves
    /// the box as it is.
    #[must_use]
    pub fn expanded(self, margin: f32) -> Self {
        if margin.is_nan() {
            return self;
        }
        let center = self.center();
        let half = (self.half_extents() + Vec3::splat(margin)).max(Vec3::ZERO);
        Self {
            min: center - half,
            max: center + half,
        }
    }

    /// Whether the point lies inside or on the boundary (the same as
    /// [`contains`](Self::contains)).
    #[must_use]
    pub fn contains_point(self, point: Vec3) -> bool {
        self.contains(point)
    }

    /// Whether `other` lies entirely inside this box (shared faces
    /// count).
    #[must_use]
    pub fn contains_aabb(self, other: Self) -> bool {
        self.contains(other.min) && self.contains(other.max)
    }

    /// The overlap of two boxes, or `None` when they are apart. Boxes
    /// that only touch overlap in a box of zero thickness.
    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let min = self.min.max(other.min);
        let max = self.max.min(other.max);
        all([min.x <= max.x, min.y <= max.y, min.z <= max.z]).then_some(Self { min, max })
    }

    /// The point of the box nearest to `point` (`point` itself when it
    /// is inside).
    #[must_use]
    pub fn closest_point(self, point: Vec3) -> Vec3 {
        point.max(self.min).min(self.max)
    }

    /// Squared distance from `point` to the box; zero inside.
    #[must_use]
    pub fn distance_squared_to_point(self, point: Vec3) -> f32 {
        self.closest_point(point).distance_squared(point)
    }

    /// The eight corners. Bit 0 of the index selects `max.x`, bit 1
    /// `max.y`, bit 2 `max.z`: corner 0 is `min`, corner 7 is `max`.
    #[must_use]
    pub fn corners(self) -> [Vec3; 8] {
        let (low, high) = (self.min, self.max);
        [
            Vec3::new(low.x, low.y, low.z),
            Vec3::new(high.x, low.y, low.z),
            Vec3::new(low.x, high.y, low.z),
            Vec3::new(high.x, high.y, low.z),
            Vec3::new(low.x, low.y, high.z),
            Vec3::new(high.x, low.y, high.z),
            Vec3::new(low.x, high.y, high.z),
            Vec3::new(high.x, high.y, high.z),
        ]
    }

    /// Whether the triangle `a, b, c` overlaps the box (touching
    /// counts) — the test under voxelizing a mesh or sorting triangles
    /// into a grid or a tree.
    ///
    /// The separating-axis test over the thirteen candidate axes: the
    /// box's three face normals, the triangle's normal, and the nine
    /// cross products of a box axis with a triangle edge
    /// (Akenine-Möller, "Fast 3D Triangle-Box Overlap Testing").
    #[must_use]
    pub fn intersects_triangle(self, a: Vec3, b: Vec3, c: Vec3) -> bool {
        let center = self.center();
        let half = self.half_extents();
        // The triangle with the box centre at the origin.
        let corners = [a - center, b - center, c - center];
        let edges = [
            corners[1] - corners[0],
            corners[2] - corners[1],
            corners[0] - corners[2],
        ];
        // The box's reach along an axis against the triangle's span.
        let separated_along = |axis: Vec3| {
            let reach = half.dot(axis.abs());
            let p = [
                axis.dot(corners[0]),
                axis.dot(corners[1]),
                axis.dot(corners[2]),
            ];
            p[0].min(p[1]).min(p[2]) > reach || p[0].max(p[1]).max(p[2]) < -reach
        };
        for face in [Vec3::X, Vec3::Y, Vec3::Z] {
            if separated_along(face) {
                return false;
            }
            for edge in edges {
                // A zero cross product (edge parallel to the axis) spans
                // nothing and separates nothing.
                if separated_along(face.cross(edge)) {
                    return false;
                }
            }
        }
        !separated_along(edges[0].cross(edges[1]))
    }

    /// The smallest sphere around the box: centred on it, reaching the
    /// corners.
    #[must_use]
    pub fn bounding_sphere(self) -> crate::Sphere {
        crate::Sphere::new(self.center(), self.half_extents().length())
    }

    /// The tightest axis-aligned box around this box after an affine
    /// `matrix` — rotated boxes grow.
    ///
    /// Arvo's method: the new centre is the transformed centre and each
    /// new half extent is the sum of the absolute projections of the
    /// old ones, so it costs nine multiplies instead of transforming
    /// eight corners.
    ///
    /// Unbounded boxes (infinite or `f32::MAX` bounds) stay unbounded
    /// rather than turning into NaN: when the centre or half extents are
    /// not finite, each output bound is summed from the per-element
    /// products with the input bounds directly, skipping zero elements
    /// (so `0 * inf` never arises).
    #[must_use]
    pub fn transformed(self, matrix: &Mat4) -> Self {
        let center = self.center();
        let half = self.half_extents();
        let [x, y, z, w] = matrix.cols;
        if !(center.is_finite() && half.is_finite()) {
            let low = self.min.to_array();
            let high = self.max.to_array();
            let mut min = w.truncate().to_array();
            let mut max = min;
            for (column, (&lo, &hi)) in [x, y, z].iter().zip(low.iter().zip(&high)) {
                for (row, m) in column.truncate().to_array().into_iter().enumerate() {
                    if m != 0.0 {
                        let (a, b) = (m * lo, m * hi);
                        min[row] += a.min(b);
                        max[row] += a.max(b);
                    }
                }
            }
            return Self {
                min: Vec3::from_array(min),
                max: Vec3::from_array(max),
            };
        }
        let center = matrix.transform_point(center);
        let reach =
            x.truncate().abs() * half.x + y.truncate().abs() * half.y + z.truncate().abs() * half.z;
        Self {
            min: center - reach,
            max: center + reach,
        }
    }
}

/// Branchless conjunction: folds through integer bits so no short-circuit
/// branch is emitted. (Short-circuit `&&` — including the one inside a
/// derived `PartialEq` — compiles to data-dependent jumps; this fold
/// compiles to `setcc`/`and` chains, verified against the disassembly.)
fn all<const N: usize>(conditions: [bool; N]) -> bool {
    conditions
        .into_iter()
        .map(u8::from)
        .fold(1u8, |accumulator, bit| accumulator & bit)
        == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_box() -> Aabb3 {
        Aabb3::new(Vec3::ZERO, Vec3::splat(1.0))
    }

    #[test]
    fn contains_includes_the_boundary() {
        let b = unit_box();
        assert!(b.contains(Vec3::splat(0.5)));
        assert!(b.contains(Vec3::ZERO));
        assert!(b.contains(Vec3::splat(1.0)));
        assert!(!b.contains(Vec3::new(1.1, 0.5, 0.5)));
        assert!(!b.contains(Vec3::new(0.5, -0.1, 0.5)));
    }

    #[test]
    fn intersects_counts_touching_boxes() {
        let b = unit_box();
        let touching = Aabb3::new(Vec3::new(1.0, 0.0, 0.0), Vec3::new(2.0, 1.0, 1.0));
        let separate = Aabb3::new(Vec3::splat(2.0), Vec3::splat(3.0));
        assert!(b.intersects(touching));
        assert!(touching.intersects(b));
        assert!(!b.intersects(separate));
    }

    #[test]
    fn union_contains_both_operands() {
        let a = unit_box();
        let b = Aabb3::new(Vec3::splat(-2.0), Vec3::splat(-1.0));
        let u = a.union(b);
        assert!(u.contains(a.min()) && u.contains(a.max()));
        assert!(u.contains(b.min()) && u.contains(b.max()));
    }

    #[test]
    fn from_points_is_tight_and_empty_is_none() {
        assert_eq!(Aabb3::from_points(&[]), None);
        let points = [
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(-2.0, 3.0, 5.0),
            Vec3::new(0.0, 0.0, -4.0),
        ];
        let b = Aabb3::from_points(&points).expect("non-empty");
        assert_eq!(b.min(), Vec3::new(-2.0, -1.0, -4.0));
        assert_eq!(b.max(), Vec3::new(1.0, 3.0, 5.0));
    }

    #[test]
    fn the_wider_surface_agrees_with_the_corners() {
        let b = Aabb3::from_center_half_extents(Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(b.min(), Vec3::new(0.0, 0.0, 0.0));
        assert_eq!(b.size(), Vec3::new(2.0, 4.0, 6.0));
        assert_eq!(b.half_extents(), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(b.corners()[0], b.min);
        assert_eq!(b.corners()[7], b.max);
        assert_eq!(
            b.closest_point(Vec3::new(9.0, 1.0, -4.0)),
            Vec3::new(2.0, 1.0, 0.0)
        );
        assert!((b.bounding_sphere().radius - 14.0_f32.sqrt()).abs() < 1e-6);
        assert!((b.volume() - 48.0).abs() < 1e-5 && (b.surface_area() - 88.0).abs() < 1e-5);
        let mut grown = b;
        grown.expand_to_include(Vec3::new(-1.0, 1.0, 9.0));
        assert_eq!(grown, b.including(Vec3::new(-1.0, 1.0, 9.0)));
        assert_eq!(grown.min().x.to_bits(), (-1.0_f32).to_bits());
        assert!(grown.contains_aabb(b) && !b.contains_aabb(grown));
        let overlap = b
            .intersection(Aabb3::new(Vec3::splat(1.0), Vec3::splat(9.0)))
            .expect("they overlap");
        assert_eq!(
            overlap,
            Aabb3::new(Vec3::splat(1.0), Vec3::new(2.0, 4.0, 6.0))
        );
        assert_eq!(
            b.intersection(Aabb3::new(Vec3::splat(7.0), Vec3::splat(9.0))),
            None
        );
    }

    #[test]
    fn triangles_overlap_only_when_no_axis_separates_them() {
        let b = Aabb3::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        let hit = |p: Vec3, q: Vec3, r: Vec3| b.intersects_triangle(p, q, r);
        // Inside, enclosing (a huge triangle through the box), and apart.
        assert!(hit(Vec3::ZERO, Vec3::X * 0.5, Vec3::Y * 0.5));
        assert!(hit(
            Vec3::new(-50.0, 0.0, -50.0),
            Vec3::new(50.0, 0.0, -50.0),
            Vec3::new(0.0, 0.0, 90.0)
        ));
        assert!(!hit(
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(4.0, 1.0, 0.0),
            Vec3::new(4.0, 0.0, 1.0)
        ));
        // The triangle's own plane separates: it floats above the box
        // though its bounds overlap the box's on every axis.
        assert!(!hit(
            Vec3::new(1.5, 2.6, 0.0),
            Vec3::new(2.6, 1.5, 0.0),
            Vec3::new(2.5, 2.5, 3.0)
        ));
        // An edge cross product separates: the triangle cuts the corner
        // region diagonally without reaching the box.
        assert!(!hit(
            Vec3::new(3.2, 0.0, -1.0),
            Vec3::new(0.0, 3.2, -1.0),
            Vec3::new(3.2, 3.2, 1.0)
        ));
        assert!(hit(
            Vec3::new(1.8, 0.0, -1.0),
            Vec3::new(0.0, 1.8, -1.0),
            Vec3::new(1.8, 1.8, 1.0)
        ));
        // Touching a face counts.
        assert!(hit(
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(2.0, 1.0, 0.0),
            Vec3::new(2.0, 0.0, 1.0)
        ));
    }

    /// A transformed box must contain every transformed corner, and be
    /// no larger than that requires.
    #[test]
    fn a_transformed_box_is_the_tight_box_of_its_corners() {
        let b = Aabb3::new(Vec3::new(-1.0, 0.0, 2.0), Vec3::new(3.0, 4.0, 5.0));
        let m = Mat4::from_trs(
            Vec3::new(1.0, -2.0, 3.0),
            crate::Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 0.9),
            Vec3::new(2.0, 0.5, 1.5),
        );
        let moved = b.transformed(&m);
        let corners = b.corners().map(|corner| m.transform_point(corner));
        let tight = Aabb3::from_points(&corners).expect("eight corners");
        assert!((moved.min() - tight.min()).length() < 1e-4);
        assert!((moved.max() - tight.max()).length() < 1e-4);
    }

    #[test]
    fn center_and_extents_agree_with_corners() {
        let b = Aabb3::new(Vec3::new(-1.0, 0.0, 2.0), Vec3::new(3.0, 4.0, 6.0));
        assert_eq!(b.center(), Vec3::new(1.0, 2.0, 4.0));
        assert_eq!(b.extents(), Vec3::new(4.0, 4.0, 4.0));
    }

    /// The case the old assertion missed, and the reason it was wrong
    /// rather than merely untested.
    ///
    /// It checked `min <= max` on the *folded* result and reported that
    /// as "requires finite coordinates". For a single all-NaN point the
    /// fold stays NaN and `NaN <= NaN` is false, so that case did fire —
    /// which is what made the assertion look like it worked. Mix one NaN
    /// with one finite point and `f32::min`/`max` discard the NaN, the
    /// folded box is finite and well-ordered, and the violation passed
    /// silently.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "finite coordinates")]
    fn a_nan_among_finite_points_is_a_contract_violation() {
        let _ = Aabb3::from_points(&[Vec3::splat(1.0), Vec3::splat(f32::NAN)]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "finite coordinates")]
    fn an_all_nan_input_is_a_contract_violation() {
        let _ = Aabb3::from_points(&[Vec3::splat(f32::NAN)]);
    }

    /// Infinity is not finite either, and the contract says finite.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "finite coordinates")]
    fn an_infinite_coordinate_is_a_contract_violation() {
        let _ = Aabb3::from_points(&[Vec3::splat(f32::INFINITY)]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "min <= max")]
    fn an_inverted_box_is_a_contract_violation() {
        let _ = Aabb3::new(Vec3::splat(1.0), Vec3::ZERO);
    }
}
