//! Rigid transforms: a rotation and a translation, no scale.

use core::ops::{Mul, MulAssign};

use crate::{Fixed, Quat, Vec3};

/// A rigid pose: rotate, then translate.
///
/// # Contract
///
/// - **No scale.** A simulation pose is a position and an orientation;
///   keeping scale out is what makes the inverse exact in form and lets a
///   pose be composed thousands of times without shear creeping in.
/// - **`a * b` applies `b` first**: `(a * b).apply(p) == a.apply(b.apply(p))`
///   to within the rounding of one rotation.
/// - **Local +Z is forward, +Y is up, −X is right.**
///
/// # Example
///
/// ```
/// use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
///
/// // A turret two units up, turned a quarter turn to the left; its barrel
/// // tip is three units forward in the turret's own frame.
/// let turret = Transform3::new(
///     Vec3::from_ints(0, 2, 0),
///     Quat::from_axis_angle(Vec3::Y, Angle::QUARTER),
/// );
/// let tip = turret.apply(Vec3::from_ints(0, 0, 3));
/// assert!((tip - Vec3::from_ints(3, 2, 0)).length() <= Fixed::from_bits(2));
///
/// // And back into the turret's frame.
/// let local = turret.inverse_apply(tip);
/// assert!((local - Vec3::from_ints(0, 0, 3)).length() <= Fixed::from_bits(2));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Transform3 {
    /// Where the local origin is.
    pub translation: Vec3,
    /// How the local axes are turned. Unit length.
    pub rotation: Quat,
}

impl Default for Transform3 {
    /// The identity pose.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform3 {
    /// At the origin, unrotated.
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
    };

    /// From a translation and a rotation.
    #[must_use]
    #[inline]
    pub const fn new(translation: Vec3, rotation: Quat) -> Self {
        Self {
            translation,
            rotation,
        }
    }

    /// A pure translation.
    #[must_use]
    #[inline]
    pub const fn from_translation(t: Vec3) -> Self {
        Self::new(t, Quat::IDENTITY)
    }

    /// A pure rotation about the origin.
    #[must_use]
    #[inline]
    pub const fn from_rotation(rotation: Quat) -> Self {
        Self::new(Vec3::ZERO, rotation)
    }

    /// A local point in the parent's space: rotated, then translated.
    #[must_use]
    #[inline]
    pub fn apply(self, point: Vec3) -> Vec3 {
        self.rotation.rotate(point) + self.translation
    }

    /// A local direction in the parent's space: rotated only.
    #[must_use]
    #[inline]
    pub fn apply_vector(self, v: Vec3) -> Vec3 {
        self.rotation.rotate(v)
    }

    /// The pose that undoes this one.
    #[must_use]
    #[inline]
    pub fn inverse(self) -> Self {
        let rotation = self.rotation.conjugate();
        Self::new(-rotation.rotate(self.translation), rotation)
    }

    /// A parent-space point in local space. The same as
    /// `self.inverse().apply(point)` with one rotation fewer, and so one
    /// rounding fewer.
    #[must_use]
    #[inline]
    pub fn inverse_apply(self, point: Vec3) -> Vec3 {
        self.rotation.conjugate().rotate(point - self.translation)
    }

    /// A parent-space direction in local space.
    #[must_use]
    #[inline]
    pub fn inverse_apply_vector(self, v: Vec3) -> Vec3 {
        self.rotation.conjugate().rotate(v)
    }

    /// Interpolated towards `to`, `t` clamped to `[0, 1]`: the translation
    /// linearly, the rotation by [`Quat::slerp`]. Exact at both ends.
    #[must_use]
    pub fn lerp(self, to: Self, t: Fixed) -> Self {
        Self::new(
            self.translation.lerp(to.translation, t),
            self.rotation.slerp(to.rotation, t),
        )
    }

    /// The local forward axis (+Z) in the parent's space.
    #[must_use]
    #[inline]
    pub fn forward(self) -> Vec3 {
        self.rotation.rotate(Vec3::Z)
    }

    /// The local up axis (+Y) in the parent's space.
    #[must_use]
    #[inline]
    pub fn up(self) -> Vec3 {
        self.rotation.rotate(Vec3::Y)
    }

    /// The local right axis (−X) in the parent's space.
    #[must_use]
    #[inline]
    pub fn right(self) -> Vec3 {
        self.rotation.rotate(-Vec3::X)
    }

    /// At `position`, turned so local +Z points at `target` with +Y as close
    /// to `up_unit` as that allows. Unrotated when the two points coincide.
    #[must_use]
    pub fn looking_at(position: Vec3, target: Vec3, up_unit: Vec3) -> Self {
        let rotation = (target - position)
            .normalize()
            .map_or(Quat::IDENTITY, |forward| {
                Quat::look_rotation(forward, up_unit)
            });
        Self::new(position, rotation)
    }

    /// `other` expressed relative to `self`: the pose `r` with
    /// `self * r == other`.
    #[must_use]
    pub fn relative_to(self, other: Self) -> Self {
        let inverse = self.rotation.conjugate();
        Self::new(
            inverse.rotate(other.translation - self.translation),
            inverse * other.rotation,
        )
    }
}

impl Mul for Transform3 {
    type Output = Self;
    /// Composition: `a * b` applies `b` first.
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self::new(
            self.apply(other.translation),
            self.rotation * other.rotation,
        )
    }
}

impl MulAssign for Transform3 {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl Mul<Vec3> for Transform3 {
    type Output = Vec3;
    /// [`Transform3::apply`].
    #[inline]
    fn mul(self, point: Vec3) -> Vec3 {
        self.apply(point)
    }
}
