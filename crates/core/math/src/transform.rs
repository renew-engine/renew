//! Translation, rotation and scale as separate values — the form a
//! scene node, a bone or a camera is authored and animated in.

use crate::{Mat4, Quat, Vec3};

/// A translation, a rotation and a per-axis scale, applied in the order
/// scale, then rotate, then translate (`T * R * S`).
///
/// Conventions: an object's local **+Z is forward, +Y is up and -X is
/// its right**. A camera looks down its local -Z, so a camera's view
/// direction is `-forward()`.
///
/// # What this type cannot represent
///
/// Shear. Composing a parent that has a **non-uniform** scale with a
/// rotated child produces a sheared matrix, and no translation /
/// rotation / scale triple equals it. [`Mul`](core::ops::Mul) and
/// [`inverse`](Self::inverse) are exact whenever scales are uniform (or
/// rotations are axis-aligned with the scale) and are the closest
/// shear-free answer otherwise; hierarchies that need the exact result
/// under non-uniform scale should multiply [`to_mat4`](Self::to_mat4)
/// matrices instead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Position of the local origin in the parent's space.
    pub translation: Vec3,
    /// Orientation; must be a unit quaternion.
    pub rotation: Quat,
    /// Per-axis scale, applied in local space before the rotation.
    pub scale: Vec3,
}

impl Transform {
    /// No translation, no rotation, unit scale.
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// A transform that only translates.
    #[must_use]
    pub const fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            ..Self::IDENTITY
        }
    }

    /// A transform that only rotates.
    #[must_use]
    pub const fn from_rotation(rotation: Quat) -> Self {
        Self {
            rotation,
            ..Self::IDENTITY
        }
    }

    /// A transform that only scales.
    #[must_use]
    pub const fn from_scale(scale: Vec3) -> Self {
        Self {
            scale,
            ..Self::IDENTITY
        }
    }

    /// A transform from all three parts.
    #[must_use]
    pub const fn from_trs(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// A transform at `eye` whose local +Z points at `target` and whose
    /// local +Y is as close to `up` as that allows (see
    /// [`Quat::look_rotation`]).
    #[must_use]
    pub fn looking_at(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        Self {
            translation: eye,
            rotation: Quat::look_rotation(target - eye, up),
            scale: Vec3::ONE,
        }
    }

    /// A **camera's** transform at `eye` looking at `target`: local -Z
    /// points at the target (cameras look down their local -Z, unlike
    /// objects, whose forward is +Z) and local +Y is as close to `up` as
    /// that allows. Its [`view_matrix`](Self::view_matrix) equals
    /// [`Mat4::look_at`] of the same arguments.
    #[must_use]
    pub fn camera_looking_at(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        Self {
            translation: eye,
            rotation: Quat::look_rotation(eye - target, up),
            scale: Vec3::ONE,
        }
    }

    /// The view matrix of a camera placed by this transform: world space
    /// into the camera's own frame, where it sits at the origin looking
    /// down -Z. The inverse of the translation and rotation; scale is
    /// ignored, since a camera has no size.
    #[must_use]
    pub fn view_matrix(self) -> Mat4 {
        let rotation = self.rotation.conjugate();
        Mat4::from_rotation_translation(rotation, rotation.rotate(-self.translation))
    }

    /// This transform with a different translation.
    #[must_use]
    pub const fn with_translation(mut self, translation: Vec3) -> Self {
        self.translation = translation;
        self
    }

    /// This transform with a different rotation.
    #[must_use]
    pub const fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// This transform with a different scale.
    #[must_use]
    pub const fn with_scale(mut self, scale: Vec3) -> Self {
        self.scale = scale;
        self
    }

    /// The equivalent matrix, `T * R * S`.
    #[must_use]
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_trs(self.translation, self.rotation, self.scale)
    }

    /// The transform of an affine matrix, or `None` when the matrix is
    /// not affine or not finite. An axis scaled to zero comes back as a
    /// zero scale with the rest of the pose intact; see
    /// [`Mat4::decompose`], including what happens to shear.
    #[must_use]
    pub fn from_mat4(m: &Mat4) -> Option<Self> {
        let (translation, rotation, scale) = m.decompose()?;
        Some(Self {
            translation,
            rotation,
            scale,
        })
    }

    /// The transform that undoes this one.
    ///
    /// Exact when the scale is uniform. With a non-uniform scale and a
    /// rotation the true inverse is sheared (see the type docs); use
    /// [`inverse_transform_point`](Self::inverse_transform_point), which
    /// is always exact, or invert the matrix. A zero scale component has
    /// no inverse and yields non-finite components.
    #[must_use]
    pub fn inverse(self) -> Self {
        let rotation = self.rotation.conjugate();
        let scale = Vec3::ONE / self.scale;
        Self {
            translation: rotation.rotate(-self.translation) * scale,
            rotation,
            scale,
        }
    }

    /// Local point to parent space: scale, rotate, translate.
    #[must_use]
    pub fn transform_point(self, point: Vec3) -> Vec3 {
        self.rotation.rotate(point * self.scale) + self.translation
    }

    /// Local direction to parent space: scale and rotate, no
    /// translation.
    #[must_use]
    pub fn transform_vector(self, vector: Vec3) -> Vec3 {
        self.rotation.rotate(vector * self.scale)
    }

    /// Parent-space point to local space — the exact inverse of
    /// [`transform_point`](Self::transform_point) for any non-zero
    /// scale.
    #[must_use]
    pub fn inverse_transform_point(self, point: Vec3) -> Vec3 {
        self.rotation.conjugate().rotate(point - self.translation) / self.scale
    }

    /// Parent-space direction to local space — the exact inverse of
    /// [`transform_vector`](Self::transform_vector) for any non-zero
    /// scale.
    #[must_use]
    pub fn inverse_transform_vector(self, vector: Vec3) -> Vec3 {
        self.rotation.conjugate().rotate(vector) / self.scale
    }

    /// Blend two transforms: translation and scale linearly, rotation
    /// by the shorter spherical arc.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: self.rotation.slerp(other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }

    /// The unit direction of local +Z in parent space: the way an
    /// object faces. (A camera looks along `-forward()`.)
    #[must_use]
    pub fn forward(self) -> Vec3 {
        self.rotation.rotate(Vec3::Z)
    }

    /// The unit direction of local -X in parent space: the right-hand
    /// side of an object facing +Z in a right-handed, Y-up world.
    #[must_use]
    pub fn right(self) -> Vec3 {
        self.rotation.rotate(-Vec3::X)
    }

    /// The unit direction of local +Y in parent space.
    #[must_use]
    pub fn up(self) -> Vec3 {
        self.rotation.rotate(Vec3::Y)
    }

    /// Move by `offset` given in parent space.
    pub fn translate(&mut self, offset: Vec3) {
        self.translation += offset;
    }

    /// Move by `offset` given in this transform's own rotated frame
    /// (scale does not apply).
    pub fn translate_local(&mut self, offset: Vec3) {
        self.translation += self.rotation.rotate(offset);
    }

    /// Apply `rotation` in parent space, turning the orientation but
    /// not the position.
    pub fn rotate(&mut self, rotation: Quat) {
        self.rotation = (rotation * self.rotation).normalize_or_identity();
    }

    /// Apply `rotation` in this transform's own frame.
    pub fn rotate_local(&mut self, rotation: Quat) {
        self.rotation = (self.rotation * rotation).normalize_or_identity();
    }

    /// Turn so that local +Z points at `target`, with local +Y as close
    /// to `up` as that allows.
    pub fn look_at(&mut self, target: Vec3, up: Vec3) {
        self.rotation = Quat::look_rotation(target - self.translation, up);
    }
}

impl Default for Transform {
    /// The identity.
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl core::ops::Mul for Transform {
    type Output = Self;

    /// `parent * child`: the child's transform expressed in the
    /// parent's parent space. Exact unless the parent's scale is
    /// non-uniform and the child is rotated (see the type docs).
    fn mul(self, child: Self) -> Self {
        Self {
            translation: self.transform_point(child.translation),
            rotation: self.rotation * child.rotation,
            scale: self.scale * child.scale,
        }
    }
}

impl core::ops::Mul<Vec3> for Transform {
    type Output = Vec3;

    /// Transform a point (the same as [`Transform::transform_point`]).
    fn mul(self, point: Vec3) -> Vec3 {
        self.transform_point(point)
    }
}

impl From<Transform> for Mat4 {
    fn from(transform: Transform) -> Self {
        transform.to_mat4()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    fn sample() -> Transform {
        Transform::from_trs(
            Vec3::new(1.0, -2.0, 3.0),
            Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1),
            Vec3::splat(2.5),
        )
    }

    #[test]
    fn the_matrix_and_the_transform_move_points_identically() {
        let t = sample().with_scale(Vec3::new(2.0, 0.5, 4.0));
        let p = Vec3::new(0.3, 1.7, -2.2);
        assert!(close(t.to_mat4().transform_point(p), t.transform_point(p)));
        assert!(close(
            t.to_mat4().transform_vector(p),
            t.transform_vector(p)
        ));
        assert!(close(t.inverse_transform_point(t.transform_point(p)), p));
        let back = Transform::from_mat4(&t.to_mat4()).expect("decomposable");
        assert!(close(back.transform_point(p), t.transform_point(p)));
    }

    #[test]
    fn inverse_and_composition_agree_with_matrices_under_uniform_scale() {
        let parent = sample();
        let child = Transform::from_trs(
            Vec3::new(-4.0, 0.5, 2.0),
            Quat::from_axis_angle(Vec3::Y, -0.7),
            Vec3::splat(0.5),
        );
        let p = Vec3::new(0.3, 1.7, -2.2);
        let composed = parent * child;
        let by_matrix = (parent.to_mat4() * child.to_mat4()).transform_point(p);
        assert!(close(composed.transform_point(p), by_matrix));
        assert!(close(parent.inverse().transform_point(parent * p), p));
        assert!(close((parent.inverse() * parent).transform_point(p), p));
    }

    #[test]
    fn a_camera_transform_and_look_at_give_the_same_view() {
        let eye = Vec3::new(3.0, 4.0, 5.0);
        let target = Vec3::new(-1.0, 0.5, 2.0);
        let camera =
            Transform::camera_looking_at(eye, target, Vec3::Y).with_scale(Vec3::splat(3.0));
        let by_transform = camera.view_matrix().to_cols_array();
        let by_look_at = Mat4::look_at(eye, target, Vec3::Y).to_cols_array();
        for (a, b) in by_transform.iter().zip(by_look_at) {
            assert!((a - b).abs() < 1e-5, "{by_transform:?} vs {by_look_at:?}");
        }
        // The camera looks along -forward(), with the world's up above it.
        assert!(close(-camera.forward(), (target - eye).normalize()));
        assert!(camera.up().y > 0.0);
    }

    #[test]
    fn the_local_axes_follow_the_object_convention() {
        let facing_x = Transform::from_rotation(Quat::look_rotation(Vec3::X, Vec3::Y));
        assert!(close(facing_x.forward(), Vec3::X));
        assert!(close(facing_x.up(), Vec3::Y));
        // Facing +X in a right-handed Y-up world, the right-hand side is +Z.
        assert!(close(facing_x.right(), Vec3::Z));
        let looking = Transform::looking_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        assert!(close(looking.forward(), -Vec3::Z));
        let half = Transform::IDENTITY.lerp(Transform::from_translation(Vec3::splat(2.0)), 0.5);
        assert!(close(half.translation, Vec3::ONE));
    }
}
