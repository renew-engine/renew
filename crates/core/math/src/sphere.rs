//! A sphere: bounding volume and intersection primitive.

use crate::{Aabb3, Mat4, Vec3};

/// A sphere given by its centre and radius.
///
/// `#[repr(C)]`: `center` then `radius`, 16 bytes — the `vec4` a shader
/// bounding sphere takes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sphere {
    /// The centre.
    pub center: Vec3,
    /// The radius; not negative.
    pub radius: f32,
}

impl Sphere {
    /// A sphere from its centre and radius.
    #[must_use]
    pub const fn new(center: Vec3, radius: f32) -> Self {
        Self { center, radius }
    }

    /// A sphere enclosing every point, or `None` for no points — or
    /// for a point with a NaN or infinite coordinate, which no sphere
    /// encloses (dropping it silently would answer for points the
    /// caller never gave).
    ///
    /// Ritter's two-pass construction: within a few percent of the
    /// smallest enclosing sphere, in linear time and without allocating.
    #[must_use]
    pub fn from_points(points: &[Vec3]) -> Option<Self> {
        let (&first, _) = points.split_first()?;
        if !points.iter().all(|point| point.is_finite()) {
            return None;
        }
        // The point farthest from an arbitrary start, then the point
        // farthest from that one: a near-diameter of the set.
        let farthest_from = |origin: Vec3| {
            points.iter().copied().fold(origin, |best, point| {
                if point.distance_squared(origin) > best.distance_squared(origin) {
                    point
                } else {
                    best
                }
            })
        };
        let a = farthest_from(first);
        let b = farthest_from(a);
        let mut center = (a + b) * 0.5;
        let mut radius = a.distance(b) * 0.5;
        // Grow just enough to take in every point the first guess left
        // outside.
        for &point in points {
            let distance = point.distance(center);
            if distance > radius {
                let grown = f32::midpoint(radius, distance);
                center += (point - center) * ((grown - radius) / distance);
                radius = grown;
            }
        }
        // Each growth step lands its point on the surface only to within
        // rounding, and moves the centre under the points before it. One
        // last pass makes containment exact rather than approximate: the
        // radius reaches the farthest point, plus a few ulps so the
        // squared comparison in `contains_point` agrees.
        let farthest = points
            .iter()
            .fold(radius, |reach, &point| reach.max(point.distance(center)));
        Some(Self {
            center,
            radius: farthest * (1.0 + 4.0 * f32::EPSILON),
        })
    }

    /// Whether `point` is inside or on the sphere.
    #[must_use]
    pub fn contains_point(self, point: Vec3) -> bool {
        point.distance_squared(self.center) <= self.radius * self.radius
    }

    /// Whether two spheres overlap (touching counts).
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        let reach = self.radius + other.radius;
        self.center.distance_squared(other.center) <= reach * reach
    }

    /// Whether this sphere overlaps a box (touching counts).
    #[must_use]
    pub fn intersects_aabb(self, aabb: Aabb3) -> bool {
        aabb.closest_point(self.center)
            .distance_squared(self.center)
            <= self.radius * self.radius
    }

    /// The point on or in the sphere nearest to `point`.
    #[must_use]
    pub fn closest_point(self, point: Vec3) -> Vec3 {
        self.center + (point - self.center).clamp_length_max(self.radius)
    }

    /// The smallest sphere containing both.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let offset = other.center - self.center;
        let distance = offset.length();
        if distance + other.radius <= self.radius {
            return self;
        }
        if distance + self.radius <= other.radius {
            return other;
        }
        let radius = (distance + self.radius + other.radius) * 0.5;
        Self {
            center: self.center + offset * ((radius - self.radius) / distance),
            radius,
        }
    }

    /// The tightest axis-aligned box around the sphere.
    #[must_use]
    pub fn aabb(self) -> Aabb3 {
        Aabb3::from_center_half_extents(self.center, Vec3::splat(self.radius))
    }

    /// A sphere enclosing this one after an affine `matrix`: the centre
    /// is transformed and the radius scaled by the matrix's largest
    /// stretch in any direction — its largest singular value — and
    /// rounded **up** to the next `f32`, so the result always encloses
    /// the image.
    ///
    /// The longest column is that stretch only when the columns are
    /// perpendicular; a sheared basis (a non-uniformly scaled parent
    /// over a rotated child) stretches some diagonal further. The bound
    /// is worked out in double precision from `M^T M`: for columns
    /// perpendicular to within a millionth (any rotation and scale) it
    /// is the Gershgorin bound, the longest squared column plus its
    /// rounding-sized dot products with the others; otherwise the
    /// closed-form largest eigenvalue with a margin of `1e-7` of the
    /// trace, which covers that formula's worst conditioning (two equal
    /// largest stretches). Either way the radius is at most a few `f32`
    /// ulps above the exact one; for an axis-aligned scale it is the
    /// exact product rounded up (the identity leaves it unchanged). This
    /// costs a few nanoseconds more than the longest column, and the
    /// trigonometry only for a sheared basis. Huge scales do not
    /// overflow the intermediate squares. A basis with an infinite
    /// element gives an infinite radius, one with a NaN a NaN radius.
    #[must_use]
    #[inline]
    pub fn transformed(self, matrix: &Mat4) -> Self {
        let basis = crate::Mat3::from_mat4(matrix);
        let stretch = largest_stretch(&basis);
        Self {
            center: matrix.transform_point(self.center),
            radius: round_up(f64::from(self.radius) * stretch),
        }
    }
}

/// The largest singular value of a 3x3 matrix, never below the true
/// value: the square root of an upper bound on the largest eigenvalue
/// of `M^T M`, all in `f64` (a product of two `f32` values is exact
/// there, and nothing overflows).
#[inline]
fn largest_stretch(basis: &crate::Mat3) -> f64 {
    if !basis.cols.iter().all(|col| col.is_finite()) {
        let elements = basis.to_cols_array();
        return if elements.iter().any(|e| e.is_nan()) {
            f64::NAN
        } else {
            f64::INFINITY
        };
    }
    let column = |i: usize| {
        let [x, y, z] = basis.cols[i].to_array();
        [f64::from(x), f64::from(y), f64::from(z)]
    };
    let cols = [column(0), column(1), column(2)];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (g00, g11, g22) = (
        dot(cols[0], cols[0]),
        dot(cols[1], cols[1]),
        dot(cols[2], cols[2]),
    );
    let (g01, g02, g12) = (
        dot(cols[0], cols[1]),
        dot(cols[0], cols[2]),
        dot(cols[1], cols[2]),
    );
    let longest = g00.max(g11).max(g22);
    // Gershgorin: every eigenvalue lies within some row's off-diagonal
    // sum of its diagonal element.
    let gershgorin = (g00 + g01.abs() + g02.abs())
        .max(g11 + g01.abs() + g12.abs())
        .max(g22 + g02.abs() + g12.abs());
    if gershgorin <= longest * (1.0 + 1e-6) {
        // Perpendicular to rounding: the bound is already within a
        // millionth, and exact when the dot products are zero.
        return gershgorin.sqrt();
    }
    largest_eigenvalue([g00, g11, g22, g01, g02, g12])
        .min(gershgorin)
        .max(longest)
        .sqrt()
}

/// The largest eigenvalue of a symmetric positive semi-definite 3x3
/// matrix given as `[a00, a11, a22, a01, a02, a12]`, from the closed
/// form of its characteristic cubic, plus a margin of `1e-7` of the
/// trace so that it is never below the true value.
///
/// The root is `mean + 2 p cos(acos(h) / 3)`, which is ill-conditioned
/// as `h -> -1` (the two largest eigenvalues meeting): an error `e` in
/// `h` moves it by about `0.6 p sqrt(e)`. In `f64` `e` is a few `1e-16`,
/// so the shift stays below `3e-8 p`, and `p` never exceeds the trace.
fn largest_eigenvalue([a00, a11, a22, a01, a02, a12]: [f64; 6]) -> f64 {
    let trace = a00 + a11 + a22;
    let mean = trace / 3.0;
    let margin = 1e-7 * trace.abs();
    let (d0, d1, d2) = (a00 - mean, a11 - mean, a22 - mean);
    let off = a01 * a01 + a02 * a02 + a12 * a12;
    let p = ((d0 * d0 + d1 * d1 + d2 * d2 + 2.0 * off) / 6.0).sqrt();
    if p <= 0.0 {
        return mean + margin;
    }
    // The cubic in the shifted, scaled matrix B = (M - mean I) / p has
    // its roots at 2 cos(phi + 2 k pi / 3), with cos(3 phi) = det(B) / 2.
    let (b00, b11, b22) = (d0 / p, d1 / p, d2 / p);
    let (b01, b02, b12) = (a01 / p, a02 / p, a12 / p);
    let determinant = b00 * (b11 * b22 - b12 * b12) - b01 * (b01 * b22 - b12 * b02)
        + b02 * (b01 * b12 - b11 * b02);
    let half_determinant = (determinant * 0.5).clamp(-1.0, 1.0);
    let phi = half_determinant.acos() / 3.0;
    mean + 2.0 * p * phi.cos() + margin
}

/// The smallest `f32` not below `value` (NaN stays NaN; beyond the
/// `f32` range is infinite).
#[inline]
fn round_up(value: f64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the narrowed value is corrected upward below"
    )]
    let nearest = value as f32;
    if f64::from(nearest) < value {
        nearest.next_up()
    } else {
        nearest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A matrix that stretches every direction alike has its one
    /// eigenvalue on the diagonal: the closed form's angle is undefined
    /// there, so the mean is returned, with the margin above it.
    #[test]
    fn an_isotropic_matrix_has_its_diagonal_as_largest_eigenvalue() {
        let value = largest_eigenvalue([4.0, 4.0, 4.0, 0.0, 0.0, 0.0]);
        assert!(value >= 4.0);
        assert!((value - 4.0 - 1.2e-6).abs() < 1e-12, "{value}");
        assert_eq!(largest_eigenvalue([0.0; 6]), 0.0);
        // Not isotropic: the closed form, never below the true value.
        let value = largest_eigenvalue([2.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        assert!((2.0..2.0 + 1e-5).contains(&value), "{value}");
    }

    #[test]
    fn a_bounding_sphere_contains_its_points() {
        let points = [
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(-2.0, 3.0, 5.0),
            Vec3::new(0.0, 0.0, -4.0),
            Vec3::new(6.0, 1.0, 1.0),
        ];
        let sphere = Sphere::from_points(&points).expect("non-empty");
        for point in points {
            assert!(sphere.contains_point(point));
        }
        // A cloud: every point is contained, exactly.
        let mut rng = crate::JitterRng::new(42);
        let mut cloud = [Vec3::ZERO; 200];
        for point in &mut cloud {
            *point = rng.in_unit_sphere() * 50.0 + Vec3::new(1000.0, -3.0, 7.0);
        }
        let around = Sphere::from_points(&cloud).expect("non-empty");
        assert!(cloud.iter().all(|&point| around.contains_point(point)));
        assert!(
            around.radius < 50.0 * 1.2 && around.radius > 40.0,
            "{}",
            around.radius
        );
        let single = Sphere::from_points(&[Vec3::ONE]).expect("non-empty");
        assert!(single.contains_point(Vec3::ONE) && single.radius.abs() < 1e-6);
        assert_eq!(Sphere::from_points(&[]), None);
    }

    /// A non-uniformly scaled parent over a rotated child stretches a
    /// diagonal further than any column: the bound must still enclose.
    #[test]
    fn transformed_spheres_enclose_sheared_images() {
        let sheared = Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0))
            * Mat4::from_rotation_z(core::f32::consts::FRAC_PI_4);
        let bound = Sphere::new(Vec3::ZERO, 1.0).transformed(&sheared);
        assert!(
            bound.radius >= 2.0 && bound.radius < 2.0 * (1.0 + 1e-5),
            "{}",
            bound.radius
        );
        // Rigid and scaled bases stay within a few ulps of the longest
        // column; an axis-aligned scale is exact.
        let rigid = Mat4::from_trs(
            Vec3::ONE,
            crate::Quat::from_rotation_y(0.7),
            Vec3::new(3.0, 1.0, 2.0),
        );
        let longest = rigid.cols[0].truncate().length_squared().sqrt();
        let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&rigid).radius;
        assert!(
            radius >= longest && radius <= longest * (1.0 + 1e-6),
            "{radius} {longest}"
        );
        // Rounded up, never to nearest: 0.7 (as f32) times 3 lies just
        // above the f32 nearest to it.
        let scaled = Mat4::from_scale(Vec3::new(3.0, -1.0, 2.0));
        let radius = Sphere::new(Vec3::ONE, 0.7).transformed(&scaled).radius;
        let product = f64::from(0.7_f32) * 3.0;
        assert!(f64::from(radius) >= product && f64::from(radius.next_down()) < product);
        assert_eq!(
            Sphere::new(Vec3::ONE, 0.7)
                .transformed(&Mat4::IDENTITY)
                .radius,
            0.7
        );
        let mut rng = crate::JitterRng::new(9);
        for _ in 0..500 {
            let m = Mat4::from_cols(
                rng.in_unit_sphere().extend(0.0) * 3.0,
                rng.in_unit_sphere().extend(0.0) * 3.0,
                rng.in_unit_sphere().extend(0.0) * 3.0,
                crate::Vec4::W,
            );
            let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&m).radius;
            for _ in 0..20 {
                let image = m.transform_vector(rng.on_unit_sphere()).length();
                assert!(image <= radius, "{image} > {radius}");
            }
        }
    }

    /// The largest stretch of a basis, to `f64` rounding: cyclic Jacobi
    /// rotations diagonalize `M^T M` (independent of the closed form).
    fn exact_stretch(m: &Mat4) -> f64 {
        let cols: [[f64; 3]; 3] = core::array::from_fn(|i| {
            let [x, y, z] = m.cols[i].truncate().to_array();
            [f64::from(x), f64::from(y), f64::from(z)]
        });
        let mut a: [[f64; 3]; 3] = core::array::from_fn(|i| {
            core::array::from_fn(|j| (0..3).map(|k| cols[i][k] * cols[j][k]).sum())
        });
        for _ in 0..50 {
            for (p, q) in [(0, 1), (0, 2), (1, 2)] {
                if a[p][q] == 0.0 {
                    continue;
                }
                let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
                let t = theta.signum() / (theta.abs() + theta.hypot(1.0));
                let (c, s) = (1.0 / t.hypot(1.0), t / t.hypot(1.0));
                for row in &mut a {
                    let (akp, akq) = (row[p], row[q]);
                    row[p] = c * akp - s * akq;
                    row[q] = s * akp + c * akq;
                }
                for k in 0..3 {
                    let (apk, aqk) = (a[p][k], a[q][k]);
                    a[p][k] = c * apk - s * aqk;
                    a[q][k] = s * apk + c * aqk;
                }
            }
        }
        a[0][0].max(a[1][1]).max(a[2][2]).sqrt()
    }

    fn encloses(radius: f32, m: &Mat4) -> bool {
        let exact = exact_stretch(m);
        f64::from(radius) >= exact * (1.0 - 1e-12) && f64::from(radius) <= exact * (1.0 + 1e-6)
    }

    /// Two nearly equal largest stretches (a parent scaled `(s, s, t)`
    /// over a rotated child) are where the closed-form eigenvalue is
    /// ill-conditioned; near-perpendicular equal columns are where the
    /// longest column falls short. Both must still enclose, and huge
    /// scales must not overflow to an infinite radius.
    #[test]
    fn transformed_spheres_enclose_at_equal_stretches_and_huge_scales() {
        let reported = Mat4::from_cols(
            Vec3::new(0.477_042_47, 0.311_285_08, -7.876_403).extend(0.0),
            Vec3::new(-0.388_877_93, 7.986_957_6, -0.202_552_65).extend(0.0),
            Vec3::new(1.635_030_4, 1.808_807_5, 2.249_873_2).extend(0.0),
            crate::Vec4::W,
        );
        let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&reported).radius;
        assert!(
            radius >= 8.195_13 && encloses(radius, &reported),
            "{radius}"
        );

        let mut rng = crate::JitterRng::new(5);
        for _ in 0..2000 {
            let s = rng.range(0.1, 10.0);
            let scale = Vec3::new(s, s * (1.0 + rng.signed() * 1e-4), rng.range(0.1, 10.0));
            let m = Mat4::from_scale(scale) * Mat4::from_quat(rng.rotation());
            let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&m).radius;
            assert!(encloses(radius, &m), "{radius} for {m:?}");
        }
        for _ in 0..2000 {
            let base = Mat4::from_quat(rng.rotation());
            let shear = rng.range(1e-7, 3e-6);
            let mut m = base;
            m.cols[1] += m.cols[0] * shear;
            let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&m).radius;
            assert!(encloses(radius, &m), "{radius} for {m:?}");
        }
        for _ in 0..200 {
            let m = Mat4::from_scale(Vec3::new(1e10, 3e9, 5e9)) * Mat4::from_quat(rng.rotation());
            let radius = Sphere::new(Vec3::ZERO, 1.0).transformed(&m).radius;
            assert!(radius.is_finite() && encloses(radius, &m), "{radius}");
        }
        let infinite = Mat4::from_scale(Vec3::new(f32::INFINITY, 1.0, 1.0));
        assert_eq!(
            Sphere::new(Vec3::ZERO, 1.0).transformed(&infinite).radius,
            f32::INFINITY
        );
        let nan = Mat4::from_scale(Vec3::new(f32::NAN, 1.0, 1.0));
        assert!(
            Sphere::new(Vec3::ZERO, 1.0)
                .transformed(&nan)
                .radius
                .is_nan()
        );
    }

    #[test]
    fn overlap_union_and_box_tests_behave() {
        let a = Sphere::new(Vec3::ZERO, 1.0);
        let b = Sphere::new(Vec3::new(3.0, 0.0, 0.0), 1.0);
        assert!(!a.intersects(b));
        assert!(a.intersects(Sphere::new(Vec3::new(2.0, 0.0, 0.0), 1.0)));
        let both = a.union(b);
        assert!((both.radius - 2.5).abs() < 1e-5 && (both.center.x - 1.5).abs() < 1e-5);
        assert_eq!(a.union(Sphere::new(Vec3::ZERO, 0.5)), a);
        let unit_box = Aabb3::new(Vec3::splat(1.5), Vec3::splat(2.5));
        assert!(!a.intersects_aabb(unit_box));
        assert!(Sphere::new(Vec3::splat(1.0), 1.0).intersects_aabb(unit_box));
        assert_eq!(a.closest_point(Vec3::new(5.0, 0.0, 0.0)), Vec3::X);
    }
}
