//! 2D affine transform: the 2×3 matrix a canvas transform stack, a
//! sprite or a UI element carries.

use crate::{Mat3, Mat4, Rect, Vec2, Vec3, Vec4};

/// A 2D affine transform — rotation, scale, skew and translation.
///
/// Stored as the images of the two axes and the origin, so a point maps
/// to `x_axis * x + y_axis * y + translation`. `a * b` applies `b`
/// first, then `a`.
///
/// Layout: `[x_axis.x, x_axis.y, y_axis.x, y_axis.y, translation.x,
/// translation.y]` — the column-major 2×3 form `[a, b, c, d, tx, ty]`
/// with `x' = a x + c y + tx`, `y' = b x + d y + ty` — 24 bytes, align
/// 4 (`#[repr(C)]`).
///
/// Angles are radians and turn +X toward +Y: counter-clockwise where Y
/// points up, clockwise on a Y-down screen.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2 {
    /// Where the X axis `(1, 0)` goes.
    pub x_axis: Vec2,
    /// Where the Y axis `(0, 1)` goes.
    pub y_axis: Vec2,
    /// Where the origin goes.
    pub translation: Vec2,
}

impl Affine2 {
    /// The transform that changes nothing.
    pub const IDENTITY: Self = Self {
        x_axis: Vec2::X,
        y_axis: Vec2::Y,
        translation: Vec2::ZERO,
    };

    /// A transform from its three columns.
    #[must_use]
    pub const fn from_cols(x_axis: Vec2, y_axis: Vec2, translation: Vec2) -> Self {
        Self {
            x_axis,
            y_axis,
            translation,
        }
    }

    /// A transform from `[a, b, c, d, tx, ty]` (see the type docs).
    #[must_use]
    pub const fn from_cols_array(m: &[f32; 6]) -> Self {
        Self {
            x_axis: Vec2::new(m[0], m[1]),
            y_axis: Vec2::new(m[2], m[3]),
            translation: Vec2::new(m[4], m[5]),
        }
    }

    /// The six elements as `[a, b, c, d, tx, ty]`.
    #[must_use]
    pub const fn to_cols_array(self) -> [f32; 6] {
        [
            self.x_axis.x,
            self.x_axis.y,
            self.y_axis.x,
            self.y_axis.y,
            self.translation.x,
            self.translation.y,
        ]
    }

    /// A pure translation.
    #[must_use]
    pub const fn from_translation(translation: Vec2) -> Self {
        Self {
            translation,
            ..Self::IDENTITY
        }
    }

    /// A pure rotation about the origin.
    #[must_use]
    pub fn from_rotation(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            x_axis: Vec2::new(cos, sin),
            y_axis: Vec2::new(-sin, cos),
            translation: Vec2::ZERO,
        }
    }

    /// A rotation about `pivot` instead of the origin.
    #[must_use]
    pub fn from_rotation_about(radians: f32, pivot: Vec2) -> Self {
        let rotation = Self::from_rotation(radians);
        Self {
            translation: pivot - rotation.transform_vector(pivot),
            ..rotation
        }
    }

    /// A pure per-axis scale about the origin.
    #[must_use]
    pub const fn from_scale(scale: Vec2) -> Self {
        Self {
            x_axis: Vec2::new(scale.x, 0.0),
            y_axis: Vec2::new(0.0, scale.y),
            translation: Vec2::ZERO,
        }
    }

    /// A shear: X leans by `x_radians` as Y grows, Y by `y_radians` as
    /// X grows (the CSS `skew` convention).
    #[must_use]
    pub fn from_skew(x_radians: f32, y_radians: f32) -> Self {
        Self {
            x_axis: Vec2::new(1.0, y_radians.tan()),
            y_axis: Vec2::new(x_radians.tan(), 1.0),
            translation: Vec2::ZERO,
        }
    }

    /// The transform that scales, then rotates, then translates.
    #[must_use]
    pub fn from_scale_rotation_translation(scale: Vec2, radians: f32, translation: Vec2) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            x_axis: Vec2::new(cos, sin) * scale.x,
            y_axis: Vec2::new(-sin, cos) * scale.y,
            translation,
        }
    }

    /// The transform taking the rectangle `from` onto the rectangle
    /// `to` (a scale and a translation). A zero-sized `from` axis maps
    /// with scale zero.
    #[must_use]
    pub fn from_rect_to_rect(from: Rect, to: Rect) -> Self {
        let size = from.size();
        let scale = Vec2::new(
            if size.x == 0.0 {
                0.0
            } else {
                to.width() / size.x
            },
            if size.y == 0.0 {
                0.0
            } else {
                to.height() / size.y
            },
        );
        Self {
            x_axis: Vec2::new(scale.x, 0.0),
            y_axis: Vec2::new(0.0, scale.y),
            translation: to.min - from.min * scale,
        }
    }

    /// This transform with a translation applied **first**, in its own
    /// frame: `self * from_translation(offset)` — the order successive
    /// calls on a canvas transform stack compose in.
    #[must_use]
    pub fn translate(self, offset: Vec2) -> Self {
        Self {
            translation: self.transform_point(offset),
            ..self
        }
    }

    /// This transform with a rotation applied first, in its own frame:
    /// `self * from_rotation(radians)`.
    #[must_use]
    pub fn rotate(self, radians: f32) -> Self {
        self * Self::from_rotation(radians)
    }

    /// This transform with a scale applied first, in its own frame:
    /// `self * from_scale(scale)`.
    #[must_use]
    pub fn scale(self, scale: Vec2) -> Self {
        Self {
            x_axis: self.x_axis * scale.x,
            y_axis: self.y_axis * scale.y,
            translation: self.translation,
        }
    }

    /// Transform a point (translation applies).
    #[must_use]
    pub fn transform_point(self, point: Vec2) -> Vec2 {
        self.x_axis * point.x + self.y_axis * point.y + self.translation
    }

    /// Transform a direction or an offset (translation does not apply).
    #[must_use]
    pub fn transform_vector(self, vector: Vec2) -> Vec2 {
        self.x_axis * vector.x + self.y_axis * vector.y
    }

    /// The axis-aligned bounds of a rectangle after this transform.
    #[must_use]
    pub fn transform_rect(self, rect: Rect) -> Rect {
        let center = self.transform_point(rect.center());
        let half = rect.size() * 0.5;
        let reach = self.x_axis.abs() * half.x + self.y_axis.abs() * half.y;
        Rect::from_min_max(center - reach, center + reach)
    }

    /// The determinant of the linear part: the signed area scale.
    /// Negative for a mirroring.
    #[must_use]
    pub fn determinant(self) -> f32 {
        self.x_axis.perp_dot(self.y_axis)
    }

    /// The transform that undoes this one, or `None` when there is no
    /// finite one: the axes are parallel (the transform flattens the
    /// plane onto a line), an element is not finite, or the inverse
    /// overflows `f32`. A `Some` is always finite.
    ///
    /// Each axis is first scaled by a power of two (exact), so scales
    /// from `1e-30` to `1e30` invert as accurately as scale one, where
    /// a plain determinant would under- or overflow; in the normal range
    /// the answer is the plain cofactor formula, bit for bit.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let sx = crate::mat3::column_scale(self.x_axis.abs().max_element())?;
        let sy = crate::mat3::column_scale(self.y_axis.abs().max_element())?;
        let (a, b) = (self.x_axis * sx, self.y_axis * sy);
        let determinant = a.perp_dot(b);
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let scale = 1.0 / determinant;
        // The inverse's rows are the cofactor rows of the scaled axes;
        // undoing the scaling multiplies row i by that axis's factor.
        let row_x = Vec2::new(b.y, -b.x) * (scale * sx);
        let row_y = Vec2::new(-a.y, a.x) * (scale * sy);
        let x_axis = Vec2::new(row_x.x, row_y.x);
        let y_axis = Vec2::new(row_x.y, row_y.y);
        let inverse = Self {
            x_axis,
            y_axis,
            translation: -(x_axis * self.translation.x + y_axis * self.translation.y),
        };
        let finite = inverse.x_axis.is_finite()
            && inverse.y_axis.is_finite()
            && inverse.translation.is_finite();
        finite.then_some(inverse)
    }

    /// The lengths of the two transformed axes: the scale along local X
    /// and local Y (skew aside).
    #[must_use]
    pub fn scale_factors(self) -> Vec2 {
        Vec2::new(self.x_axis.length(), self.y_axis.length())
    }

    /// The largest factor by which this transform stretches any
    /// direction (the larger singular value) — what a tessellation
    /// tolerance or a stroke width in pixels should be divided by.
    #[must_use]
    pub fn max_scale(self) -> f32 {
        let (a, b, c, d) = (self.x_axis.x, self.x_axis.y, self.y_axis.x, self.y_axis.y);
        let sum = a * a + b * b + c * c + d * d;
        let difference =
            ((a * a + b * b - c * c - d * d).powi(2) + 4.0 * (a * c + b * d).powi(2)).sqrt();
        f32::midpoint(sum, difference).sqrt()
    }

    /// The rotation of the transformed X axis from +X, in radians.
    #[must_use]
    pub fn rotation(self) -> f32 {
        self.x_axis.angle()
    }

    /// Whether the linear part only scales (no rotation or skew), so
    /// axis-aligned rectangles stay axis-aligned.
    #[must_use]
    pub fn is_axis_aligned(self) -> bool {
        self.x_axis.y == 0.0 && self.y_axis.x == 0.0
    }

    /// Blend two transforms element by element. Fine between nearby
    /// transforms; a large rotation does not interpolate as a rotation.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            x_axis: self.x_axis.lerp(other.x_axis, t),
            y_axis: self.y_axis.lerp(other.y_axis, t),
            translation: self.translation.lerp(other.translation, t),
        }
    }

    /// The same transform as a 3×3 homogeneous matrix (bottom row
    /// `0, 0, 1`).
    #[must_use]
    pub const fn to_mat3(self) -> Mat3 {
        Mat3::from_cols(
            Vec3::new(self.x_axis.x, self.x_axis.y, 0.0),
            Vec3::new(self.y_axis.x, self.y_axis.y, 0.0),
            Vec3::new(self.translation.x, self.translation.y, 1.0),
        )
    }

    /// The same transform as a 4×4 matrix acting on X and Y and leaving
    /// Z alone.
    #[must_use]
    pub const fn to_mat4(self) -> Mat4 {
        Mat4::from_cols(
            Vec4::new(self.x_axis.x, self.x_axis.y, 0.0, 0.0),
            Vec4::new(self.y_axis.x, self.y_axis.y, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(self.translation.x, self.translation.y, 0.0, 1.0),
        )
    }
}

impl Default for Affine2 {
    /// The identity.
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl core::ops::Mul for Affine2 {
    type Output = Self;

    /// `a * b` applies `b` first, then `a`.
    fn mul(self, other: Self) -> Self {
        Self {
            x_axis: self.transform_vector(other.x_axis),
            y_axis: self.transform_vector(other.y_axis),
            translation: self.transform_point(other.translation),
        }
    }
}

impl core::ops::MulAssign for Affine2 {
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl core::ops::Mul<Vec2> for Affine2 {
    type Output = Vec2;

    /// Transform a point (the same as [`Affine2::transform_point`]).
    fn mul(self, point: Vec2) -> Vec2 {
        self.transform_point(point)
    }
}

impl From<[f32; 6]> for Affine2 {
    fn from(m: [f32; 6]) -> Self {
        Self::from_cols_array(&m)
    }
}

impl From<Affine2> for [f32; 6] {
    fn from(affine: Affine2) -> Self {
        affine.to_cols_array()
    }
}

// Layout is API (see the type docs); hold it at compile time.
const _: () = {
    assert!(core::mem::size_of::<Affine2>() == 24 && core::mem::align_of::<Affine2>() == 4);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a - b).length() < 1e-4
    }

    #[test]
    fn composition_inverse_and_layout_agree() {
        let quarter = core::f32::consts::FRAC_PI_2;
        let m = Affine2::from_scale_rotation_translation(
            Vec2::new(2.0, 3.0),
            quarter,
            Vec2::new(10.0, 20.0),
        );
        // Scale, then a quarter turn (+X toward +Y), then translate.
        assert!(close(
            m.transform_point(Vec2::new(1.0, 1.0)),
            Vec2::new(7.0, 22.0)
        ));
        let by_parts = Affine2::from_translation(Vec2::new(10.0, 20.0))
            * Affine2::from_rotation(quarter)
            * Affine2::from_scale(Vec2::new(2.0, 3.0));
        assert!(close(
            by_parts.transform_point(Vec2::new(1.0, 1.0)),
            Vec2::new(7.0, 22.0)
        ));
        let stacked = Affine2::IDENTITY
            .translate(Vec2::new(10.0, 20.0))
            .rotate(quarter)
            .scale(Vec2::new(2.0, 3.0));
        assert!(close(
            stacked.transform_point(Vec2::new(1.0, 1.0)),
            Vec2::new(7.0, 22.0)
        ));

        let inverse = m.inverse().expect("invertible");
        let p = Vec2::new(-3.5, 0.25);
        assert!(close(inverse.transform_point(m.transform_point(p)), p));
        assert!(close((m * inverse).transform_point(p), p));
        assert!((m.determinant() - 6.0).abs() < 1e-5);
        assert!((m.max_scale() - 3.0).abs() < 1e-5);
        assert_eq!(Affine2::from_scale(Vec2::new(2.0, 0.0)).inverse(), None);
        // The normal range is the plain cofactor formula, bit for bit.
        let skew = Affine2::from_cols_array(&[1.5, 0.25, -0.75, 2.0, 3.0, -4.0]);
        let scale = 1.0 / skew.determinant();
        let plain_x = Vec2::new(skew.y_axis.y, -skew.x_axis.y) * scale;
        let plain_y = Vec2::new(-skew.y_axis.x, skew.x_axis.x) * scale;
        let inverse = skew.inverse().expect("invertible");
        assert_eq!((inverse.x_axis, inverse.y_axis), (plain_x, plain_y));

        // [a, b, c, d, tx, ty]: x' = a x + c y + tx, y' = b x + d y + ty.
        let raw = Affine2::from_cols_array(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(
            raw.transform_point(Vec2::new(1.0, 1.0)),
            Vec2::new(9.0, 12.0)
        );
        assert_eq!(raw.to_cols_array(), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert!(close(
            raw.to_mat4()
                .transform_point(Vec3::new(1.0, 1.0, 7.0))
                .truncate(),
            Vec2::new(9.0, 12.0)
        ));
        assert!(close(
            (raw.to_mat3() * Vec3::new(1.0, 1.0, 1.0)).truncate(),
            Vec2::new(9.0, 12.0)
        ));
    }

    /// A tiny scale's determinant is subnormal and its reciprocal
    /// infinite; a huge one's overflows. Both inverses are representable
    /// and must come back right — and an unrepresentable one as `None`,
    /// never as a `Some` holding infinities.
    #[test]
    fn inverses_are_scale_free_and_never_infinite() {
        for s in [1e-30_f32, 1e-20, 1e-19, 1e19, 1e20, 1e30] {
            let m = Affine2::from_scale_rotation_translation(
                Vec2::new(s, 2.0 * s),
                0.4,
                Vec2::splat(s),
            );
            let inverse = m.inverse().expect("representable");
            let p = Vec2::new(0.75, -1.25);
            let back = inverse.transform_point(m.transform_point(p));
            assert!((back - p).length() < 1e-5, "{s}: {back:?}");
        }
        assert_eq!(Affine2::from_scale(Vec2::splat(1e-40)).inverse(), None);
        assert_eq!(
            Affine2::from_scale(Vec2::new(f32::NAN, 1.0)).inverse(),
            None
        );
        // Inverse translation beyond f32: refused, not infinite.
        let far = Affine2::from_cols(Vec2::X * 1e-30, Vec2::Y * 1e-30, Vec2::splat(1e10));
        assert_eq!(far.inverse(), None);
    }

    #[test]
    fn rectangles_and_pivots_map_where_expected() {
        let about = Affine2::from_rotation_about(core::f32::consts::PI, Vec2::new(5.0, 5.0));
        assert!(close(
            about.transform_point(Vec2::new(6.0, 5.0)),
            Vec2::new(4.0, 5.0)
        ));
        let fit = Affine2::from_rect_to_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(100.0, 200.0, 20.0, 5.0),
        );
        assert!(close(
            fit.transform_point(Vec2::new(5.0, 10.0)),
            Vec2::new(110.0, 205.0)
        ));
        assert!(fit.is_axis_aligned());
        let turned = Affine2::from_rotation(core::f32::consts::FRAC_PI_4)
            .transform_rect(Rect::from_center_size(Vec2::ZERO, Vec2::splat(2.0)));
        assert!((turned.width() - 2.0 * 2.0_f32.sqrt()).abs() < 1e-5);
    }
}
