//! 3×3 matrix. Layout: **column-major** — three [`Vec3`] columns in
//! order, 36 bytes, align 4 (`#[repr(C)]`).

use crate::{Mat4, Quat, Vec3};

/// A column-major 3×3 `f32` matrix: a rotation, a scale, a normal
/// matrix, an inertia tensor — any linear map of 3D vectors.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3 {
    /// Columns, in order: the images of the X, Y and Z axes.
    pub cols: [Vec3; 3],
}

impl Mat3 {
    /// The identity map.
    pub const IDENTITY: Self = Self {
        cols: [Vec3::X, Vec3::Y, Vec3::Z],
    };

    /// Every element zero.
    pub const ZERO: Self = Self {
        cols: [Vec3::ZERO, Vec3::ZERO, Vec3::ZERO],
    };

    /// Build from three columns.
    #[must_use]
    pub const fn from_cols(x: Vec3, y: Vec3, z: Vec3) -> Self {
        Self { cols: [x, y, z] }
    }

    /// Build from nine elements in column-major order.
    #[must_use]
    pub const fn from_cols_array(a: &[f32; 9]) -> Self {
        Self::from_cols(
            Vec3::new(a[0], a[1], a[2]),
            Vec3::new(a[3], a[4], a[5]),
            Vec3::new(a[6], a[7], a[8]),
        )
    }

    /// The nine elements in column-major order.
    #[must_use]
    pub const fn to_cols_array(self) -> [f32; 9] {
        let [x, y, z] = self.cols;
        [x.x, x.y, x.z, y.x, y.y, y.z, z.x, z.y, z.z]
    }

    /// The three columns each padded to four floats — the 48-byte
    /// layout a `mat3` has in a shader uniform or storage block
    /// (std140 and std430 both align its columns to 16 bytes).
    #[must_use]
    pub const fn to_cols_array_padded(self) -> [[f32; 4]; 3] {
        let [x, y, z] = self.cols;
        [
            [x.x, x.y, x.z, 0.0],
            [y.x, y.y, y.z, 0.0],
            [z.x, z.y, z.z, 0.0],
        ]
    }

    /// A diagonal matrix: a scale along each axis.
    #[must_use]
    pub const fn from_diagonal(diagonal: Vec3) -> Self {
        Self::from_cols(
            Vec3::new(diagonal.x, 0.0, 0.0),
            Vec3::new(0.0, diagonal.y, 0.0),
            Vec3::new(0.0, 0.0, diagonal.z),
        )
    }

    /// The rotation matrix of a quaternion (which must be unit for the
    /// result to be a pure rotation).
    #[must_use]
    pub fn from_quat(rotation: Quat) -> Self {
        let (x, y, z, w) = (rotation.x, rotation.y, rotation.z, rotation.w);
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, yz, zx) = (x * y, y * z, z * x);
        let (wx, wy, wz) = (w * x, w * y, w * z);
        Self::from_cols(
            Vec3::new(1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (zx - wy)),
            Vec3::new(2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)),
            Vec3::new(2.0 * (zx + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)),
        )
    }

    /// Rotation of `angle` radians around the unit `axis`.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        Self::from_quat(Quat::from_axis_angle(axis, angle))
    }

    /// The upper-left 3×3 of a 4×4 matrix: its rotation and scale
    /// without the translation.
    #[must_use]
    pub const fn from_mat4(m: &Mat4) -> Self {
        let [x, y, z, _] = m.cols;
        Self::from_cols(
            Vec3::new(x.x, x.y, x.z),
            Vec3::new(y.x, y.y, y.z),
            Vec3::new(z.x, z.y, z.z),
        )
    }

    /// Column `i`. Caller contract: `i < 3` (debug assertion; wraps in
    /// release).
    #[must_use]
    pub const fn col(self, i: usize) -> Vec3 {
        debug_assert!(i < 3, "Mat3 column index out of range");
        self.cols[i % 3]
    }

    /// Row `i`. Caller contract: `i < 3` (debug assertion; wraps in
    /// release).
    #[must_use]
    pub fn row(self, i: usize) -> Vec3 {
        debug_assert!(i < 3, "Mat3 row index out of range");
        let [x, y, z] = self.cols;
        Vec3::new(x[i % 3], y[i % 3], z[i % 3])
    }

    /// Rows become columns.
    #[must_use]
    pub const fn transpose(self) -> Self {
        let [x, y, z] = self.cols;
        Self::from_cols(
            Vec3::new(x.x, y.x, z.x),
            Vec3::new(x.y, y.y, z.y),
            Vec3::new(x.z, y.z, z.z),
        )
    }

    /// The determinant: the signed volume scale of the map. Negative
    /// for a mirroring.
    #[must_use]
    pub fn determinant(self) -> f32 {
        let [x, y, z] = self.cols;
        x.dot(y.cross(z))
    }

    /// The inverse, or `None` when the matrix is singular to `f32`
    /// precision or not finite.
    ///
    /// "Singular" is judged without units: the determinant against the
    /// product of the column lengths (the largest it could be), so a
    /// model in millimetres and one in kilometres are treated alike,
    /// while columns that are dependent up to rounding — whose inverse
    /// would have no correct digit — are refused. Each column is first
    /// scaled by a power of two (exact), so scales from `1e-30` to
    /// `1e30` invert as accurately as scale one; in the normal range the
    /// answer is bit for bit the plain cofactor formula. A `Some` is
    /// always finite.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let [s0, s1, s2] = [
            column_scale(self.cols[0].abs().max_element())?,
            column_scale(self.cols[1].abs().max_element())?,
            column_scale(self.cols[2].abs().max_element())?,
        ];
        let [a, b, c] = [self.cols[0] * s0, self.cols[1] * s1, self.cols[2] * s2];
        let r0 = b.cross(c);
        let r1 = c.cross(a);
        let r2 = a.cross(b);
        let determinant = a.dot(r0);
        let bound = a.length() * b.length() * c.length();
        let independent = determinant.abs() > f32::EPSILON * bound;
        if !independent {
            return None;
        }
        let scale = 1.0 / determinant;
        // The cofactor rows are the inverse's rows; undoing the column
        // scaling scales row i by the same power of two.
        let inverse =
            Self::from_cols(r0 * (scale * s0), r1 * (scale * s1), r2 * (scale * s2)).transpose();
        inverse
            .cols
            .iter()
            .all(|col| col.is_finite())
            .then_some(inverse)
    }

    /// The inverse transpose: the matrix that transforms normals the
    /// way this one transforms positions. `None` when not invertible.
    #[must_use]
    pub fn normal_matrix(self) -> Option<Self> {
        Some(self.inverse()?.transpose())
    }

    /// Transform a vector.
    #[must_use]
    pub fn mul_vec3(self, v: Vec3) -> Vec3 {
        let [x, y, z] = self.cols;
        x * v.x + y * v.y + z * v.z
    }
}

/// The power of two that brings a column whose largest magnitude is
/// `largest` to the range `[1, 2)` (or as near as a normal `f32` factor
/// allows), or `None` for a non-finite column. Scaling by it is exact,
/// which is what lets the inverses rescale without changing a bit of
/// any answer that did not under- or overflow.
pub(crate) fn column_scale(largest: f32) -> Option<f32> {
    if !largest.is_finite() {
        return None;
    }
    if largest == 0.0 {
        return Some(1.0);
    }
    let exponent = i32::try_from((largest.to_bits() >> 23) & 0xff).unwrap_or(0) - 127;
    let exponent = exponent.clamp(-126, 126);
    let biased = u32::try_from(127 - exponent).unwrap_or(127);
    Some(f32::from_bits(biased << 23))
}

impl Default for Mat3 {
    /// The identity.
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl core::ops::Mul for Mat3 {
    type Output = Self;

    /// `a * b` applies `b` first, then `a`.
    fn mul(self, other: Self) -> Self {
        let [x, y, z] = other.cols;
        Self::from_cols(self.mul_vec3(x), self.mul_vec3(y), self.mul_vec3(z))
    }
}

impl core::ops::Mul<Vec3> for Mat3 {
    type Output = Vec3;

    fn mul(self, v: Vec3) -> Vec3 {
        self.mul_vec3(v)
    }
}

impl core::ops::Mul<f32> for Mat3 {
    type Output = Self;

    /// Scale every element.
    fn mul(self, scalar: f32) -> Self {
        let [x, y, z] = self.cols;
        Self::from_cols(x * scalar, y * scalar, z * scalar)
    }
}

impl core::ops::Add for Mat3 {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        let [a, b, c] = self.cols;
        let [x, y, z] = other.cols;
        Self::from_cols(a + x, b + y, c + z)
    }
}

// Layout is API (see the module docs); hold it at compile time.
const _: () = {
    assert!(core::mem::size_of::<Mat3>() == 36 && core::mem::align_of::<Mat3>() == 4);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn an_inverse_undoes_its_matrix_and_a_flat_one_has_none() {
        let m = Mat3::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1)
            * Mat3::from_diagonal(Vec3::new(2.0, -0.5, 4.0));
        let inverse = m.inverse().expect("invertible");
        let v = Vec3::new(1.5, -2.5, 3.5);
        assert!(close(inverse * (m * v), v));
        assert!(close(m * (inverse * v), v));
        assert!((m.determinant() + 4.0).abs() < 1e-4);
        assert_eq!(
            Mat3::from_diagonal(Vec3::new(1.0, 0.0, 1.0)).inverse(),
            None
        );
    }

    #[test]
    fn rows_columns_and_arrays_agree() {
        let m = Mat3::from_cols_array(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
        assert_eq!(m.col(1), Vec3::new(4.0, 5.0, 6.0));
        assert_eq!(m.row(1), Vec3::new(2.0, 5.0, 8.0));
        assert_eq!(m.transpose().col(1), m.row(1));
        assert_eq!(Mat3::from_cols_array(&m.to_cols_array()), m);
        assert_eq!(m.to_cols_array_padded()[2], [7.0, 8.0, 9.0, 0.0]);
        let q = Quat::from_axis_angle(Vec3::Y, 0.4);
        assert_eq!(Mat3::from_mat4(&Mat4::from_quat(q)), Mat3::from_quat(q));
    }
}
