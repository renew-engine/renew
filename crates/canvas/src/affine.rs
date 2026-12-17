//! The two things the recorder asks of a 2D affine that the maths crate
//! does not spell: its coefficients as the instance record wants them, and
//! the uniform scale with the same area effect.

use renew_math::Affine2;

/// Crate-private helpers on [`Affine2`].
pub(crate) trait AffineExt {
    /// `[a, b, c, d, tx, ty]`: `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`.
    fn m(&self) -> [f32; 6];
    /// `sqrt(|det|)`: exact for rotations, translations and uniform scales.
    fn mean_scale(&self) -> f32;
    /// A rigid frame from its X axis direction `(cos, sin)` and origin.
    fn frame(cos: f32, sin: f32, origin: renew_math::Vec2) -> Affine2;
}

impl AffineExt for Affine2 {
    fn m(&self) -> [f32; 6] {
        self.to_cols_array()
    }

    fn mean_scale(&self) -> f32 {
        self.determinant().abs().sqrt()
    }

    fn frame(cos: f32, sin: f32, origin: renew_math::Vec2) -> Affine2 {
        Affine2::from_cols_array(&[cos, sin, -sin, cos, origin.x, origin.y])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_math::Vec2;

    #[test]
    fn a_frame_maps_its_x_axis_along_the_given_direction() {
        let f = Affine2::frame(0.0, 1.0, Vec2::new(5.0, 5.0));
        let p = f.transform_point(Vec2::new(2.0, 0.0));
        assert!((p.x - 5.0).abs() < 1e-5 && (p.y - 7.0).abs() < 1e-5);
        assert!((f.mean_scale() - 1.0).abs() < 1e-6);
        assert_eq!(f.m()[4], 5.0);
    }
}
