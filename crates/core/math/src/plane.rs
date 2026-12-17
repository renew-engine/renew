//! An oriented plane in implicit form.

use crate::{Mat4, Vec3, Vec4};

/// The plane of points `p` with `dot(normal, p) + d == 0`.
///
/// The side `normal` points into is the positive half-space. Distances
/// are true distances only when `normal` is unit; every constructor
/// here produces a unit normal, and [`normalized`](Self::normalized)
/// repairs one built by hand.
///
/// `#[repr(C)]`: `normal` then `d`, 16 bytes — the `vec4` a shader clip
/// or culling plane takes (see [`to_vec4`](Self::to_vec4)).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    /// The plane's normal; unit for distances to be in world units.
    pub normal: Vec3,
    /// The offset: minus the signed distance of the plane from the
    /// origin along `normal`.
    pub d: f32,
}

impl Plane {
    /// The ground plane of a Y-up world: `y == 0`, facing up.
    pub const XZ: Self = Self {
        normal: Vec3::Y,
        d: 0.0,
    };

    /// A plane from its raw coefficients, not normalized.
    #[must_use]
    pub const fn new(normal: Vec3, d: f32) -> Self {
        Self { normal, d }
    }

    /// The plane through `point` facing along `normal` (which need not
    /// be unit; a zero normal yields a degenerate plane with a zero
    /// normal).
    #[must_use]
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Self {
        let normal = normal.normalize();
        Self {
            normal,
            d: -normal.dot(point),
        }
    }

    /// The plane through three points, facing the side from which
    /// `a, b, c` appear counter-clockwise. Collinear points span no
    /// plane and yield a zero normal; see
    /// [`try_from_points`](Self::try_from_points).
    #[must_use]
    pub fn from_points(a: Vec3, b: Vec3, c: Vec3) -> Self {
        Self::from_point_normal(a, (b - a).cross(c - a))
    }

    /// [`from_points`](Self::from_points), or `None` when the points
    /// are collinear or not finite.
    #[must_use]
    pub fn try_from_points(a: Vec3, b: Vec3, c: Vec3) -> Option<Self> {
        let normal = (b - a).cross(c - a).try_normalize()?;
        Some(Self {
            normal,
            d: -normal.dot(a),
        })
    }

    /// A plane from the coefficients `(a, b, c, d)` of
    /// `a x + b y + c z + d == 0`, not normalized.
    #[must_use]
    pub const fn from_vec4(v: Vec4) -> Self {
        Self {
            normal: Vec3::new(v.x, v.y, v.z),
            d: v.w,
        }
    }

    /// The coefficients `(normal.x, normal.y, normal.z, d)` — the form a
    /// shader clip plane takes.
    #[must_use]
    pub const fn to_vec4(self) -> Vec4 {
        Vec4::new(self.normal.x, self.normal.y, self.normal.z, self.d)
    }

    /// The same plane with a unit normal. A zero or non-finite normal is
    /// left as it is. Normals whose squared length under- or overflows
    /// (components below about `1e-19` or above about `1e19`) normalize
    /// as accurately as any other.
    #[must_use]
    pub fn normalized(self) -> Self {
        let unit = self.normal.normalize();
        if unit == Vec3::ZERO {
            return self;
        }
        // The plain length when its square is a normal float (bit for
        // bit the usual division), otherwise measured along the unit
        // normal, which needs no square.
        let length_squared = self.normal.length_squared();
        let length = if length_squared.is_normal() {
            length_squared.sqrt()
        } else {
            unit.dot(self.normal)
        };
        Self {
            normal: unit,
            d: self.d / length,
        }
    }

    /// The same plane moved by `offset`.
    #[must_use]
    pub fn translated(self, offset: Vec3) -> Self {
        Self {
            normal: self.normal,
            d: self.d - self.normal.dot(offset),
        }
    }

    /// The same plane facing the other way.
    #[must_use]
    pub fn flipped(self) -> Self {
        Self {
            normal: -self.normal,
            d: -self.d,
        }
    }

    /// The distance from the plane to `point`, positive on the side the
    /// normal points into (in world units for a unit normal).
    #[must_use]
    pub fn signed_distance(self, point: Vec3) -> f32 {
        self.normal.dot(point) + self.d
    }

    /// The point of the plane nearest to `point` (for a unit normal).
    #[must_use]
    pub fn project_point(self, point: Vec3) -> Vec3 {
        point - self.normal * self.signed_distance(point)
    }

    /// `point` mirrored through the plane (for a unit normal).
    #[must_use]
    pub fn reflect_point(self, point: Vec3) -> Vec3 {
        point - self.normal * (2.0 * self.signed_distance(point))
    }

    /// The matrix that mirrors points through this plane (for a unit
    /// normal) — the transform a planar reflection camera uses.
    #[must_use]
    pub fn reflection_matrix(self) -> Mat4 {
        let n = self.normal;
        Mat4::from_cols(
            Vec4::new(
                1.0 - 2.0 * n.x * n.x,
                -2.0 * n.x * n.y,
                -2.0 * n.x * n.z,
                0.0,
            ),
            Vec4::new(
                -2.0 * n.y * n.x,
                1.0 - 2.0 * n.y * n.y,
                -2.0 * n.y * n.z,
                0.0,
            ),
            Vec4::new(
                -2.0 * n.z * n.x,
                -2.0 * n.z * n.y,
                1.0 - 2.0 * n.z * n.z,
                0.0,
            ),
            Vec4::new(
                -2.0 * n.x * self.d,
                -2.0 * n.y * self.d,
                -2.0 * n.z * self.d,
                1.0,
            ),
        )
    }

    /// This plane carried by an affine `matrix`: the plane through the
    /// transformed points. `None` when the matrix is not invertible.
    #[must_use]
    pub fn transformed(self, matrix: &Mat4) -> Option<Self> {
        // Planes transform by the inverse transpose.
        let inverse_transpose = matrix.affine_inverse()?.transpose();
        Some(Self::from_vec4(inverse_transpose.transform(self.to_vec4())).normalized())
    }

    /// Where the segment `a..b` crosses the plane, as the fraction
    /// along it (in `[0, 1]`) and the point. `None` when both ends are
    /// on the same side or the segment lies in the plane, and — like
    /// the ray tests — for non-finite input (a NaN end, plane or
    /// crossing point). The primitive under clipping a polygon or an
    /// edge against a plane.
    #[must_use]
    pub fn intersect_segment(self, a: Vec3, b: Vec3) -> Option<(f32, Vec3)> {
        let from = self.signed_distance(a);
        let to = self.signed_distance(b);
        let span = from - to;
        if span == 0.0 || (from > 0.0 && to > 0.0) || (from < 0.0 && to < 0.0) {
            return None;
        }
        let t = from / span;
        let point = a + (b - a) * t;
        // Written so that NaN fails.
        let crosses = (0.0..=1.0).contains(&t) && point.is_finite();
        crosses.then_some((t, point))
    }

    /// The point where three planes meet, or `None` when two of them
    /// are parallel (or all three share a line), or the point is not
    /// finite. The normals need not be unit: parallelism is judged
    /// against the product of their lengths, so planes given by tiny or
    /// huge coefficients behave like their normalized forms.
    #[must_use]
    pub fn intersect_three(a: Self, b: Self, c: Self) -> Option<Vec3> {
        let [a, b, c] = [a.normalized(), b.normalized(), c.normalized()];
        let bc = b.normal.cross(c.normal);
        let determinant = a.normal.dot(bc);
        let crossing = determinant.abs() >= 1e-12;
        if !crossing {
            return None;
        }
        let point = bc * -a.d + c.normal.cross(a.normal) * -b.d + a.normal.cross(b.normal) * -c.d;
        let point = point / determinant;
        point.is_finite().then_some(point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_projection_and_reflection_agree() {
        let plane = Plane::from_point_normal(Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.0, 5.0, 0.0));
        assert!((plane.signed_distance(Vec3::new(3.0, 5.0, -1.0)) - 3.0).abs() < 1e-6);
        assert!((plane.signed_distance(Vec3::ZERO) + 2.0).abs() < 1e-6);
        // Unnormalized coefficients, tiny or huge, meet where unit ones do.
        for k in [1e-5_f32, 1e-20, 1e15] {
            let point = Plane::intersect_three(
                Plane::new(Vec3::X * k, -k),
                Plane::new(Vec3::Y * k, -2.0 * k),
                Plane::new(Vec3::Z * k, -3.0 * k),
            )
            .expect("three perpendicular planes");
            assert!(
                (point - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5,
                "{k}: {point:?}"
            );
        }
        let nan = Plane::new(Vec3::new(f32::NAN, 1.0, 0.0), 0.0);
        assert_eq!(
            Plane::intersect_three(nan, Plane::XZ, Plane::new(Vec3::Z, 0.0)),
            None
        );
        assert_eq!(
            plane.project_point(Vec3::new(3.0, 5.0, -1.0)),
            Vec3::new(3.0, 2.0, -1.0)
        );
        let mirrored = plane
            .reflection_matrix()
            .transform_point(Vec3::new(1.0, 5.0, 1.0));
        assert!((mirrored - Vec3::new(1.0, -1.0, 1.0)).length() < 1e-5);
        assert_eq!(
            plane.reflect_point(Vec3::new(1.0, 5.0, 1.0)),
            Vec3::new(1.0, -1.0, 1.0)
        );
    }

    #[test]
    fn three_points_face_their_counter_clockwise_side() {
        let plane = Plane::from_points(Vec3::ZERO, Vec3::X, Vec3::Y);
        assert!((plane.normal - Vec3::Z).length() < 1e-6);
        assert!(Plane::try_from_points(Vec3::ZERO, Vec3::X, Vec3::X * 2.0).is_none());
        let corner = Plane::intersect_three(
            Plane::from_point_normal(Vec3::new(1.0, 0.0, 0.0), Vec3::X),
            Plane::from_point_normal(Vec3::new(0.0, 2.0, 0.0), Vec3::Y),
            Plane::from_point_normal(Vec3::new(0.0, 0.0, 3.0), Vec3::Z),
        )
        .expect("three axis planes meet");
        assert!((corner - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);
        assert!(
            (plane
                .translated(Vec3::Z * 3.0)
                .signed_distance(Vec3::Z * 3.0))
            .abs()
                < 1e-6
        );
        let (t, crossing) = plane
            .intersect_segment(Vec3::new(1.0, 1.0, -1.0), Vec3::new(1.0, 1.0, 3.0))
            .expect("the ends are on opposite sides");
        assert!((t - 0.25).abs() < 1e-6 && (crossing - Vec3::new(1.0, 1.0, 0.0)).length() < 1e-6);
        assert!(plane.intersect_segment(Vec3::Z, Vec3::Z * 2.0).is_none());
        let moved = plane
            .transformed(&Mat4::from_translation(Vec3::new(0.0, 0.0, 4.0)))
            .expect("a translation is invertible");
        assert!((moved.signed_distance(Vec3::new(9.0, 9.0, 4.0))).abs() < 1e-5);
    }
}
