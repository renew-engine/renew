//! Affine transforms: a linear map and a translation.

use core::ops::{Mul, MulAssign};

use crate::{Mat3, Quat, Transform3, Vec3};

/// An affine transform in three dimensions: `p ↦ linear · p + translation`.
///
/// Where [`Transform3`] is rigid, this carries scale and the shear that
/// non-uniform scale under rotation produces: what a chain of scaled nodes or
/// joints multiplies out to, and what a skinning matrix is.
///
/// # Contract
///
/// - **`a * b` applies `b` first.**
/// - Every element of a product is a full-width sum rounded once, as for
///   [`Mat3`].
/// - The 4×4 float forms are column-major with a bottom row of `0 0 0 1`,
///   and are for import and presentation only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Affine3 {
    /// Rotation, scale and shear, as columns.
    pub linear: Mat3,
    /// Where the origin goes.
    pub translation: Vec3,
}

impl Default for Affine3 {
    /// The identity.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine3 {
    /// The transform that changes nothing.
    pub const IDENTITY: Self = Self {
        linear: Mat3::IDENTITY,
        translation: Vec3::ZERO,
    };

    /// From a linear map and a translation.
    #[must_use]
    #[inline]
    pub const fn new(linear: Mat3, translation: Vec3) -> Self {
        Self {
            linear,
            translation,
        }
    }

    /// A pure translation.
    #[must_use]
    #[inline]
    pub const fn from_translation(translation: Vec3) -> Self {
        Self::new(Mat3::IDENTITY, translation)
    }

    /// Scale, then rotate, then translate: the node convention of scene
    /// formats. The scale is per axis, in the node's own frame.
    #[must_use]
    pub fn from_scale_rotation_translation(scale: Vec3, rotation: Quat, translation: Vec3) -> Self {
        let rotation = rotation.to_mat3();
        Self::new(
            Mat3::from_cols(
                rotation.cols[0] * scale.x,
                rotation.cols[1] * scale.y,
                rotation.cols[2] * scale.z,
            ),
            translation,
        )
    }

    /// The matrix form of a rigid pose.
    #[must_use]
    pub fn from_transform(pose: Transform3) -> Self {
        Self::new(pose.rotation.to_mat3(), pose.translation)
    }

    /// A point transformed: mapped, then translated.
    #[must_use]
    #[inline]
    pub fn apply(&self, point: Vec3) -> Vec3 {
        self.linear * point + self.translation
    }

    /// A direction transformed: mapped only.
    #[must_use]
    #[inline]
    pub fn apply_vector(&self, v: Vec3) -> Vec3 {
        self.linear * v
    }

    /// The transform that undoes this one, or `None` when the linear part
    /// has no volume (a scale of zero on some axis).
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let linear = self.linear.inverse()?;
        // −L⁻¹·t, solved exactly rather than through the rounded inverse.
        let translation = -self.linear.solve(self.translation)?;
        Some(Self::new(linear, translation))
    }

    /// The scale along each local axis: the lengths of the columns, with the
    /// x scale negative when the map mirrors.
    ///
    /// Whether it mirrors is the sign of the exact determinant, not of the
    /// rounded [`Mat3::determinant`], so a mirrored map at any small scale
    /// (whose volume rounds to zero) still decomposes as mirrored.
    #[must_use]
    pub fn scale(&self) -> Vec3 {
        let [x, y, z] = self.linear.cols;
        let mirrored = self.linear.determinant_sign() < 0;
        let along_x = x.length();
        Vec3::new(
            if mirrored { -along_x } else { along_x },
            y.length(),
            z.length(),
        )
    }

    /// The rotation with scale and shear removed: the frame whose x axis is
    /// the first column's direction and whose xy plane is the first two
    /// columns'. The identity if an axis has collapsed.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        let [mut x, y, _] = self.linear.cols;
        if self.linear.determinant_sign() < 0 {
            x = -x;
        }
        let (Some(x), Some(z)) = (x.unit(), x.cross_unit(y)) else {
            return Quat::IDENTITY;
        };
        let Some(y) = z.cross_unit(x) else {
            return Quat::IDENTITY;
        };
        Quat::from_mat3(&Mat3::from_cols(x, y, z))
    }

    /// The nearest rigid pose: position and [`Affine3::rotation`], scale
    /// dropped.
    #[must_use]
    pub fn to_transform(&self) -> Transform3 {
        Transform3::new(self.translation, self.rotation())
    }

    /// From a column-major 4×4 float matrix; the bottom row is ignored.
    /// **Import and presentation only.**
    #[must_use]
    pub fn from_cols_f32(m: &[f32; 16]) -> Self {
        let column = |start: usize| Vec3::from_f32([m[start], m[start + 1], m[start + 2]]);
        Self::new(Mat3::from_cols(column(0), column(4), column(8)), column(12))
    }

    /// As a column-major 4×4 float matrix with a bottom row of `0 0 0 1`.
    /// **Import and presentation only.**
    #[must_use]
    pub fn to_cols_f32(&self) -> [f32; 16] {
        let [x, y, z] = self.linear.cols.map(Vec3::to_f32);
        let t = self.translation.to_f32();
        [
            x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, t[0], t[1], t[2],
            1.0,
        ]
    }
}

impl Mul for Affine3 {
    type Output = Self;
    /// Composition: `a * b` applies `b` first.
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self::new(self.linear * other.linear, self.apply(other.translation))
    }
}

impl MulAssign for Affine3 {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl Mul<Vec3> for Affine3 {
    type Output = Vec3;
    /// [`Affine3::apply`].
    #[inline]
    fn mul(self, point: Vec3) -> Vec3 {
        self.apply(point)
    }
}

impl From<Transform3> for Affine3 {
    #[inline]
    fn from(pose: Transform3) -> Self {
        Self::from_transform(pose)
    }
}
