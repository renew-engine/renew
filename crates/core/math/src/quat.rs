//! Rotation quaternion. Layout: `[x, y, z, w]` (`w` is the scalar part),
//! 16 bytes, `#[repr(C)]`.

use crate::{Mat3, Mat4, Vec3};

/// A rotation quaternion. Only unit quaternions represent rotations;
/// constructors that promise a unit result say so.
///
/// `Default` is [`Quat::IDENTITY`] — never the all-zero quaternion, which
/// is not a rotation.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    /// The X component of the vector part.
    pub x: f32,
    /// The Y component of the vector part.
    pub y: f32,
    /// The Z component of the vector part.
    pub z: f32,
    /// The scalar part: the cosine of half the rotation angle.
    pub w: f32,
}

impl Quat {
    /// The no-rotation quaternion.
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// A quaternion from its components; not normalized.
    #[must_use]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    /// Rotation of `angle` radians around `axis`.
    ///
    /// Caller contract: `axis` is a unit vector (debug assertion). The
    /// result is a unit quaternion.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        debug_assert!(
            (axis.length_squared() - 1.0).abs() < 1e-4,
            "from_axis_angle requires a unit axis"
        );
        let half = angle * 0.5;
        let (sin, cos) = half.sin_cos();
        Self {
            x: axis.x * sin,
            y: axis.y * sin,
            z: axis.z * sin,
            w: cos,
        }
    }

    /// The squared four-component length; one for a rotation.
    #[must_use]
    pub fn length_squared(self) -> f32 {
        self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w
    }

    /// The four-component length; one for a rotation.
    #[must_use]
    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    /// Unit quaternion in this quaternion's direction.
    ///
    /// Caller contract: the squared length is positive (debug assertion);
    /// in release, violating inputs yield non-finite components.
    #[must_use]
    pub fn normalize(self) -> Self {
        debug_assert!(
            self.length_squared() > 0.0,
            "normalize requires a positive squared length"
        );
        let inverse_length = 1.0 / self.length();
        Self {
            x: self.x * inverse_length,
            y: self.y * inverse_length,
            z: self.z * inverse_length,
            w: self.w * inverse_length,
        }
    }

    /// The reverse rotation (conjugate; equals the inverse for unit
    /// quaternions).
    #[must_use]
    pub fn conjugate(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
            z: -self.z,
            w: self.w,
        }
    }

    /// The vector (imaginary) part.
    #[must_use]
    const fn vector_part(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// Rotate a vector by this quaternion (which must be unit for the
    /// result to be a pure rotation).
    #[must_use]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        // v' = v + 2w(u x v) + 2(u x (u x v)) with u the vector part —
        // branchless and cheaper than the double quaternion product.
        let u = self.vector_part();
        let uv = u.cross(v);
        let uuv = u.cross(uv);
        v + (uv * self.w + uuv) * 2.0
    }
}

impl Quat {
    /// Build from `[x, y, z, w]`.
    #[must_use]
    pub const fn from_array(a: [f32; 4]) -> Self {
        Self::new(a[0], a[1], a[2], a[3])
    }

    /// The components as `[x, y, z, w]`.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.z, self.w]
    }

    /// Four-component dot product: the cosine of half the angle between
    /// two unit rotations (negative when they sit on opposite
    /// hemispheres of the double cover).
    #[must_use]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z + self.w * o.w
    }

    /// Whether the length is one to within `1e-4` (squared).
    #[must_use]
    pub fn is_normalized(self) -> bool {
        (self.length_squared() - 1.0).abs() <= 2e-4
    }

    /// Unit quaternion in this quaternion's direction, or `None` when
    /// the length is zero or not finite.
    #[must_use]
    pub fn try_normalize(self) -> Option<Self> {
        let length = self.length();
        if length > 0.0 && length.is_finite() {
            let inverse = 1.0 / length;
            Some(Self::new(
                self.x * inverse,
                self.y * inverse,
                self.z * inverse,
                self.w * inverse,
            ))
        } else {
            None
        }
    }

    /// Unit quaternion in this quaternion's direction, or
    /// [`IDENTITY`](Self::IDENTITY) when it has none.
    #[must_use]
    pub fn normalize_or_identity(self) -> Self {
        self.try_normalize().unwrap_or(Self::IDENTITY)
    }

    /// The multiplicative inverse: the conjugate divided by the squared
    /// length. For a unit quaternion this is
    /// [`conjugate`](Self::conjugate).
    ///
    /// Lengths whose square under- or overflows `f32` (below about
    /// `1e-19`, above about `1.8e19`) are inverted in double precision,
    /// so the answer is right whenever it is representable; in the
    /// normal range it is the single-precision formula, bit for bit. A
    /// quaternion with no representable finite inverse — zero, shorter
    /// than about `3e-39`, or with a non-finite component — answers
    /// the identity; the result never has an infinite or NaN component.
    #[must_use]
    pub fn inverse(self) -> Self {
        let length_squared = self.length_squared();
        let scale = 1.0 / length_squared;
        if length_squared.is_normal() && scale.is_normal() {
            return Self::new(
                -self.x * scale,
                -self.y * scale,
                -self.z * scale,
                self.w * scale,
            );
        }
        // A product of two f32 values is exact in f64, and f64 holds
        // the square of any f32 and its reciprocal.
        let [x, y, z, w] = self.to_array().map(f64::from);
        let scale = 1.0 / (x * x + y * y + z * z + w * w);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the narrowed result is checked for finiteness before it is returned"
        )]
        let inverse = Self::new(
            (-x * scale) as f32,
            (-y * scale) as f32,
            (-z * scale) as f32,
            (w * scale) as f32,
        );
        let finite = inverse.to_array().iter().all(|c| c.is_finite());
        if finite { inverse } else { Self::IDENTITY }
    }

    /// Rotation of `radians` about +X (turns +Y toward +Z).
    #[must_use]
    pub fn from_rotation_x(radians: f32) -> Self {
        let (sin, cos) = (radians * 0.5).sin_cos();
        Self::new(sin, 0.0, 0.0, cos)
    }

    /// Rotation of `radians` about +Y (turns +Z toward +X).
    #[must_use]
    pub fn from_rotation_y(radians: f32) -> Self {
        let (sin, cos) = (radians * 0.5).sin_cos();
        Self::new(0.0, sin, 0.0, cos)
    }

    /// Rotation of `radians` about +Z (turns +X toward +Y).
    #[must_use]
    pub fn from_rotation_z(radians: f32) -> Self {
        let (sin, cos) = (radians * 0.5).sin_cos();
        Self::new(0.0, 0.0, sin, cos)
    }

    /// Rotation from yaw, pitch and roll (radians): roll about +Z is
    /// applied first, then pitch about +X, then yaw about +Y —
    /// `Ry(yaw) * Rx(pitch) * Rz(roll)`.
    ///
    /// Each is a right-handed turn about its axis. For an object whose
    /// forward is +Z: positive yaw turns it toward +X, positive pitch
    /// tips its nose toward -Y (down), positive roll tips its +X side
    /// toward +Y.
    #[must_use]
    pub fn from_euler_yxz(yaw: f32, pitch: f32, roll: f32) -> Self {
        let (sy, cy) = (yaw * 0.5).sin_cos();
        let (sp, cp) = (pitch * 0.5).sin_cos();
        let (sr, cr) = (roll * 0.5).sin_cos();
        Self::new(
            cy * sp * cr + sy * cp * sr,
            sy * cp * cr - cy * sp * sr,
            cy * cp * sr - sy * sp * cr,
            cy * cp * cr + sy * sp * sr,
        )
    }

    /// The `(yaw, pitch, roll)` that [`from_euler_yxz`](Self::from_euler_yxz)
    /// would turn back into this unit rotation: yaw and roll in
    /// `(-PI, PI]`, pitch in `[-PI/2, PI/2]`.
    ///
    /// Looking straight up or down (pitch at a pole) leaves yaw and roll
    /// indistinguishable; the whole turn is then reported as yaw and
    /// roll is zero.
    #[must_use]
    pub fn to_euler_yxz(self) -> (f32, f32, f32) {
        let (x, y, z, w) = (self.x, self.y, self.z, self.w);
        // Elements of the rotation matrix, named row then column.
        let m12 = 2.0 * (y * z - w * x);
        let m02 = 2.0 * (x * z + w * y);
        let m22 = 1.0 - 2.0 * (x * x + y * y);
        // The pitch from both its sine and its cosine: `asin` alone
        // loses half the digits near the poles.
        let cos_pitch = (m02 * m02 + m22 * m22).sqrt();
        let pitch = (-m12).atan2(cos_pitch);
        // At a pole yaw and roll turn about the same axis: report the
        // whole turn as yaw. (Within 1e-6 rad of it, folding costs less
        // than 1e-6 rad.)
        if cos_pitch < 1e-6 {
            let m20 = 2.0 * (x * z - w * y);
            let m00 = 1.0 - 2.0 * (y * y + z * z);
            return ((-m20).atan2(m00), pitch, 0.0);
        }
        // Near a pole yaw is ill-conditioned (rounding over
        // `cos_pitch`), and a roll read from its own matrix elements
        // would be too, independently. Taking roll as what is left once
        // yaw and pitch are undone makes it absorb yaw's error instead,
        // so the angles always rebuild this rotation to a few ulps.
        let yaw = m02.atan2(m22);
        let residual = Self::from_euler_yxz(yaw, pitch, 0.0).conjugate() * self;
        (
            yaw,
            pitch,
            crate::wrap_angle(2.0 * residual.z.atan2(residual.w)),
        )
    }

    /// The shortest rotation taking the direction of `from` onto the
    /// direction of `to`; neither needs to be unit, and any finite
    /// non-zero lengths work (both are normalized first, since the arc
    /// depends on the directions only). Opposite vectors have no unique
    /// shortest arc, and a half turn about some perpendicular axis is
    /// returned. A zero or non-finite vector answers the identity.
    #[must_use]
    pub fn from_rotation_arc(from: Vec3, to: Vec3) -> Self {
        let (Some(from), Some(to)) = (from.try_normalize(), to.try_normalize()) else {
            return Self::IDENTITY;
        };
        // (from x to, 1 + from . to) is the half-angle quaternion scaled
        // by 2 cos(half): normalizing gives the arc without any
        // trigonometry. Its squared length is at most 4.
        let w = 1.0 + from.dot(to);
        if w < 1e-6 {
            // Opposite: the cross product vanishes with the scalar part.
            let axis = from.any_orthonormal_vector();
            return Self::new(axis.x, axis.y, axis.z, 0.0);
        }
        let axis = from.cross(to);
        Self::new(axis.x, axis.y, axis.z, w).normalize_or_identity()
    }

    /// The rotation that points an object's local **+Z** along
    /// `forward` and keeps its local +Y as close to `up` as that allows
    /// (its local +X then lies along `up x forward`).
    ///
    /// Neither argument needs to be unit. A zero `forward` answers the
    /// identity; an `up` that is zero or parallel to `forward` is
    /// replaced by an arbitrary perpendicular, so the result is always a
    /// unit rotation with the right forward.
    #[must_use]
    pub fn look_rotation(forward: Vec3, up: Vec3) -> Self {
        let Some(z) = forward.try_normalize() else {
            return Self::IDENTITY;
        };
        let x = match up.cross(z).try_normalize() {
            // Reject a sliver: `up` within ~0.06 degrees of `forward`.
            Some(x) if up.cross(z).length_squared() > 1e-6 * up.length_squared() => x,
            _ => z.any_orthonormal_vector(),
        };
        let y = z.cross(x);
        Self::from_mat3(&Mat3::from_cols(x, y, z))
    }

    /// The rotation of an orthonormal, right-handed 3×3 matrix. A matrix
    /// carrying scale or mirroring is not a rotation; take it apart with
    /// [`Mat4::decompose`] first.
    #[must_use]
    pub fn from_mat3(m: &Mat3) -> Self {
        let [x, y, z] = m.cols;
        // Shepperd's method: divide by the largest of the four
        // candidates so the square root never sees a cancellation.
        let trace = x.x + y.y + z.z;
        let q = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self::new((y.z - z.y) / s, (z.x - x.z) / s, (x.y - y.x) / s, 0.25 * s)
        } else if x.x > y.y && x.x > z.z {
            let s = (1.0 + x.x - y.y - z.z).sqrt() * 2.0;
            Self::new(0.25 * s, (y.x + x.y) / s, (z.x + x.z) / s, (y.z - z.y) / s)
        } else if y.y > z.z {
            let s = (1.0 + y.y - x.x - z.z).sqrt() * 2.0;
            Self::new((y.x + x.y) / s, 0.25 * s, (z.y + y.z) / s, (z.x - x.z) / s)
        } else {
            let s = (1.0 + z.z - x.x - y.y).sqrt() * 2.0;
            Self::new((z.x + x.z) / s, (z.y + y.z) / s, 0.25 * s, (x.y - y.x) / s)
        };
        q.normalize_or_identity()
    }

    /// The rotation of a 4×4 matrix whose upper-left 3×3 is orthonormal
    /// (see [`from_mat3`](Self::from_mat3)).
    #[must_use]
    pub fn from_mat4(m: &Mat4) -> Self {
        Self::from_mat3(&Mat3::from_mat4(m))
    }

    /// The rotation whose axis is the direction of `v` and whose angle
    /// in radians is its length — the "rotation vector" form an angular
    /// velocity times a time step takes.
    #[must_use]
    pub fn from_scaled_axis(v: Vec3) -> Self {
        let angle = v.length();
        let half = angle * 0.5;
        // sin(half) / angle, by series where the division would lose
        // its digits.
        let scale = if angle < 1e-4 {
            0.5 - angle * angle / 48.0
        } else {
            half.sin() / angle
        };
        Self::new(v.x * scale, v.y * scale, v.z * scale, half.cos())
    }

    /// The rotation vector of this unit rotation: axis times angle
    /// (radians), along the shorter way round, so its length is in
    /// `[0, PI]`.
    #[must_use]
    pub fn to_scaled_axis(self) -> Vec3 {
        let (axis, angle) = self.to_axis_angle();
        axis * angle
    }

    /// The unit axis and the angle in `[0, PI]` radians of this unit
    /// rotation, along the shorter way round. The identity has no axis;
    /// +X is reported with a zero angle.
    #[must_use]
    pub fn to_axis_angle(self) -> (Vec3, f32) {
        // q and -q are the same rotation; the one with w >= 0 is the
        // short way.
        let q = if self.w < 0.0 { -self } else { self };
        let v = Vec3::new(q.x, q.y, q.z);
        let sin_half = v.length();
        if sin_half < 1e-7 {
            return (Vec3::X, 0.0);
        }
        (v / sin_half, 2.0 * sin_half.atan2(q.w))
    }

    /// The angle in `[0, PI]` radians of the rotation that takes `self`
    /// to `o` (both unit).
    #[must_use]
    pub fn angle_between(self, o: Self) -> f32 {
        (self.conjugate() * o).to_axis_angle().1
    }

    /// Spherical interpolation along the shorter arc: constant angular
    /// speed, unit result for unit inputs. `t` is not clamped.
    #[must_use]
    pub fn slerp(self, to: Self, t: f32) -> Self {
        let mut cos = self.dot(to);
        let mut end = to;
        if cos < 0.0 {
            cos = -cos;
            end = -to;
        }
        // Close together the arc is a chord to within rounding, and
        // dividing by sin(theta) would amplify noise.
        if cos > 0.9995 {
            return self.lerp_unchecked(end, t).normalize_or_identity();
        }
        let theta = cos.min(1.0).acos();
        let sin = theta.sin();
        let a = ((1.0 - t) * theta).sin() / sin;
        let b = (t * theta).sin() / sin;
        Self::new(
            self.x * a + end.x * b,
            self.y * a + end.y * b,
            self.z * a + end.z * b,
            self.w * a + end.w * b,
        )
    }

    /// Normalized linear interpolation along the shorter arc: cheaper
    /// than [`slerp`](Self::slerp) and commutative under blending, at
    /// the cost of a slightly uneven angular speed.
    #[must_use]
    pub fn nlerp(self, to: Self, t: f32) -> Self {
        let end = if self.dot(to) < 0.0 { -to } else { to };
        self.lerp_unchecked(end, t).normalize_or_identity()
    }

    /// Split this unit rotation into a twist about the unit `axis` and
    /// the swing that tilts the axis, returned as `(swing, twist)` with
    /// `self == swing * twist`. The pieces a joint limit, a look
    /// constraint or a turret (yaw apart from pitch) works on. When the
    /// rotation is a half turn that flips the axis the twist is not
    /// defined and is reported as the identity.
    #[must_use]
    pub fn swing_twist(self, axis: Vec3) -> (Self, Self) {
        let along = axis * self.vector_part().dot(axis);
        let twist = Self::new(along.x, along.y, along.z, self.w)
            .try_normalize()
            .unwrap_or(Self::IDENTITY);
        (self * twist.conjugate(), twist)
    }

    /// Turn from `self` toward `to` by at most `max_radians`, never
    /// overshooting.
    #[must_use]
    pub fn rotate_towards(self, to: Self, max_radians: f32) -> Self {
        let angle = self.angle_between(to);
        if angle <= max_radians || angle <= 0.0 {
            to
        } else {
            self.slerp(to, max_radians / angle)
        }
    }

    /// Frame-rate independent exponential approach to `target` along
    /// the shorter arc: `lambda` is the decay rate per second, `dt` the
    /// elapsed seconds (see [`crate::damp`]).
    #[must_use]
    pub fn damp(self, target: Self, lambda: f32, dt: f32) -> Self {
        self.slerp(target, 1.0 - (-lambda * dt).exp())
    }

    /// Component-wise lerp with no hemisphere check and no
    /// normalization.
    fn lerp_unchecked(self, to: Self, t: f32) -> Self {
        Self::new(
            self.x + (to.x - self.x) * t,
            self.y + (to.y - self.y) * t,
            self.z + (to.z - self.z) * t,
            self.w + (to.w - self.w) * t,
        )
    }
}

impl Default for Quat {
    /// The identity rotation.
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl core::ops::Neg for Quat {
    type Output = Self;

    /// The same rotation on the other hemisphere of the double cover.
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, -self.w)
    }
}

impl core::ops::Mul<Vec3> for Quat {
    type Output = Vec3;

    /// Rotate a vector (the same as [`Quat::rotate`]).
    fn mul(self, v: Vec3) -> Vec3 {
        self.rotate(v)
    }
}

impl core::ops::MulAssign for Quat {
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl core::ops::Mul for Quat {
    type Output = Self;

    /// Hamilton product: `a * b` applies `b` first, then `a`.
    fn mul(self, other: Self) -> Self {
        Self {
            x: self.w * other.x + self.x * other.w + self.y * other.z - self.z * other.y,
            y: self.w * other.y - self.x * other.z + self.y * other.w + self.z * other.x,
            z: self.w * other.z + self.x * other.y - self.y * other.x + self.z * other.w,
            w: self.w * other.w - self.x * other.x - self.y * other.y - self.z * other.z,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAU: f32 = core::f32::consts::TAU;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn identity_rotates_nothing_bit_exactly() {
        let v = Vec3::new(0.25, -3.5, 8.0);
        let rotated = Quat::IDENTITY.rotate(v);
        assert_eq!(rotated.x.to_bits(), v.x.to_bits());
        assert_eq!(rotated.y.to_bits(), v.y.to_bits());
        assert_eq!(rotated.z.to_bits(), v.z.to_bits());
    }

    #[test]
    fn quarter_turns_land_on_axes() {
        let quarter = Quat::from_axis_angle(Vec3::Z, TAU / 4.0);
        assert!(close(quarter.rotate(Vec3::X), Vec3::Y));
        assert!(close(quarter.rotate(Vec3::Y), -Vec3::X));

        let half = Quat::from_axis_angle(Vec3::Y, TAU / 2.0);
        assert!(close(half.rotate(Vec3::X), -Vec3::X));
    }

    #[test]
    fn composition_matches_sequential_rotation() {
        let first = Quat::from_axis_angle(Vec3::X, 0.7);
        let second = Quat::from_axis_angle(Vec3::Z, -1.3);
        let composed = second * first;
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert!(close(composed.rotate(v), second.rotate(first.rotate(v))));
    }

    #[test]
    fn conjugate_reverses_a_rotation() {
        let q = Quat::from_axis_angle(Vec3::new(0.0, 0.6, 0.8), 0.9);
        let v = Vec3::new(-2.0, 1.0, 0.5);
        assert!(close(q.conjugate().rotate(q.rotate(v)), v));
    }

    #[test]
    fn normalize_yields_unit_length() {
        let q = Quat::new(1.0, 2.0, 3.0, 4.0).normalize();
        assert!((q.length() - 1.0).abs() < 1e-6);
    }

    fn same_rotation(a: Quat, b: Quat) -> bool {
        a.dot(b).abs() > 1.0 - 1e-5
    }

    #[test]
    fn euler_angles_round_trip_and_follow_the_stated_order() {
        let q = Quat::from_euler_yxz(0.7, -0.4, 2.1);
        let composed =
            Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.4) * Quat::from_rotation_z(2.1);
        assert!(same_rotation(q, composed));
        for (yaw, pitch, roll) in [
            (0.7, -0.4, 2.1),
            (-3.0, 1.2, -0.3),
            (0.0, 0.0, 0.0),
            (2.5, -1.5, 3.0),
        ] {
            let (y, p, r) = Quat::from_euler_yxz(yaw, pitch, roll).to_euler_yxz();
            assert!(
                (y - yaw).abs() < 1e-4 && (p - pitch).abs() < 1e-4 && (r - roll).abs() < 1e-4,
                "({yaw}, {pitch}, {roll}) came back ({y}, {p}, {r})"
            );
        }
        // At the pole the angles are not unique, but the rotation is.
        let up = Quat::from_euler_yxz(0.9, -core::f32::consts::FRAC_PI_2, 0.4);
        let (y, p, r) = up.to_euler_yxz();
        assert!(same_rotation(Quat::from_euler_yxz(y, p, r), up));
        // Positive yaw turns forward (+Z) toward +X; positive pitch
        // tips it down.
        assert!(close(
            Quat::from_euler_yxz(TAU / 4.0, 0.0, 0.0) * Vec3::Z,
            Vec3::X
        ));
        assert!(close(
            Quat::from_euler_yxz(0.0, TAU / 4.0, 0.0) * Vec3::Z,
            -Vec3::Y
        ));
    }

    #[test]
    fn axis_angle_matrix_and_array_forms_round_trip() {
        let axis = Vec3::new(0.6, 0.0, 0.8);
        let q = Quat::from_axis_angle(axis, 0.9);
        let (back_axis, back_angle) = q.to_axis_angle();
        assert!(close(back_axis, axis) && (back_angle - 0.9).abs() < 1e-5);
        // The long way round is reported as the short way about the
        // opposite axis.
        let (long_axis, long_angle) = Quat::from_axis_angle(axis, 5.0).to_axis_angle();
        assert!(close(long_axis, -axis) && (long_angle - (TAU - 5.0)).abs() < 1e-5);
        assert!(same_rotation(Quat::from_scaled_axis(axis * 0.9), q));
        assert!(close(q.to_scaled_axis(), axis * 0.9));
        assert!(same_rotation(
            Quat::from_scaled_axis(Vec3::ZERO),
            Quat::IDENTITY
        ));
        assert!(same_rotation(Quat::from_mat3(&Mat3::from_quat(q)), q));
        assert!(same_rotation(Quat::from_mat4(&Mat4::from_quat(q)), q));
        // Every branch of the matrix conversion: half turns have a
        // zero or negative trace.
        for half_turn in [Vec3::X, Vec3::Y, Vec3::Z, Vec3::new(0.0, 0.6, 0.8)] {
            let h = Quat::from_axis_angle(half_turn, TAU / 2.0);
            assert!(same_rotation(Quat::from_mat3(&Mat3::from_quat(h)), h));
        }
        assert_eq!(Quat::from_array(q.to_array()), q);
        assert!(same_rotation(q.inverse() * q, Quat::IDENTITY));
        // The inverse of a non-unit quaternion still undoes it.
        let scaled = Quat::new(q.x * 3.0, q.y * 3.0, q.z * 3.0, q.w * 3.0);
        let product = scaled.inverse() * scaled;
        assert!((product.w - 1.0).abs() < 1e-5 && product.x.abs() < 1e-5);
        assert_eq!(Quat::default(), Quat::IDENTITY);
    }

    /// The squared length of a tiny or huge quaternion under- or
    /// overflows; the inverse must still be right where it is
    /// representable, and never carry an infinity or a NaN.
    #[test]
    fn inverses_hold_at_the_extremes() {
        for s in [1e-30_f32, 1e-20, 1e-19, 1e19, 1e20, 1e30, 1e38] {
            let q = Quat::new(s, 0.0, 0.0, s);
            let inverse = q.inverse();
            let expected = 0.5 / s;
            assert!(
                ((inverse.w - expected) / expected).abs() < 1e-6
                    && ((inverse.x + expected) / expected).abs() < 1e-6,
                "{s}: {inverse:?}"
            );
        }
        for hostile in [
            Quat::new(0.0, 0.0, 0.0, 0.0),
            Quat::new(1e-40, 0.0, 0.0, 0.0),
            Quat::new(f32::NAN, 0.0, 0.0, 1.0),
            Quat::new(f32::INFINITY, 0.0, 0.0, 1.0),
        ] {
            assert_eq!(hostile.inverse(), Quat::IDENTITY, "{hostile:?}");
        }
        // The normal range is the plain formula, bit for bit.
        let q = Quat::new(0.3, -1.2, 2.5, 0.7);
        let scale = 1.0 / q.length_squared();
        assert_eq!(
            q.inverse(),
            Quat::new(-q.x * scale, -q.y * scale, -q.z * scale, q.w * scale)
        );
    }

    #[test]
    fn interpolation_takes_the_short_arc_at_constant_speed() {
        let a = Quat::from_rotation_y(0.2);
        let b = Quat::from_rotation_y(1.4);
        assert!(same_rotation(a.slerp(b, 0.25), Quat::from_rotation_y(0.5)));
        assert!(same_rotation(a.slerp(b, 0.0), a) && same_rotation(a.slerp(b, 1.0), b));
        // The other hemisphere names the same rotation: still the short way.
        assert!(same_rotation(a.slerp(-b, 0.25), Quat::from_rotation_y(0.5)));
        assert!(same_rotation(a.nlerp(-b, 0.5), Quat::from_rotation_y(0.8)));
        assert!((a.slerp(b, 0.3).length() - 1.0).abs() < 1e-5);
        assert!((a.angle_between(b) - 1.2).abs() < 1e-5);
        assert!((a.angle_between(-b) - 1.2).abs() < 1e-5);
        assert!(same_rotation(
            a.rotate_towards(b, 0.3),
            Quat::from_rotation_y(0.5)
        ));
        assert!(same_rotation(a.rotate_towards(b, 9.0), b));
        // Nearly identical ends do not divide by a vanishing sine.
        let near = Quat::from_rotation_y(0.2 + 1e-5);
        assert!(same_rotation(a.slerp(near, 0.5), a));
    }

    #[test]
    fn swing_and_twist_recompose_and_separate_the_axes() {
        let yaw = Quat::from_rotation_y(0.8);
        let pitch = Quat::from_rotation_x(-0.5);
        let q = pitch * yaw;
        let (swing, twist) = q.swing_twist(Vec3::Y);
        assert!(same_rotation(swing * twist, q));
        // The twist is purely about the axis and the swing has none of it.
        assert!(same_rotation(twist, yaw));
        assert!(same_rotation(swing, pitch));
        assert!(close(twist * Vec3::Y, Vec3::Y));
        let flipped = Quat::from_rotation_x(TAU / 2.0).swing_twist(Vec3::Y);
        assert!(same_rotation(flipped.1, Quat::IDENTITY));
        assert!(same_rotation(flipped.0, Quat::from_rotation_x(TAU / 2.0)));
        let damped = Quat::IDENTITY.damp(yaw, 5.0, 0.1);
        assert!(same_rotation(
            damped,
            Quat::from_rotation_y(0.8 * (1.0 - (-0.5_f32).exp()))
        ));
    }

    /// Arcs between very long or very short vectors are the arcs
    /// between their directions (they used to be the identity), and
    /// Euler angles near a pole round-trip to a thousandth of a degree
    /// (they used to fold up to 0.088 degrees into the pole).
    #[test]
    fn arcs_and_euler_angles_hold_at_the_extremes() {
        for length in [1e-30_f32, 1e-12, 1.0, 3e9, 4e9, 4.2e9, 5e9, 1e10, 1e30] {
            let arc = Quat::from_rotation_arc(Vec3::X * length, Vec3::Y * length);
            assert!(
                (arc.rotate(Vec3::X) - Vec3::Y).length() < 1e-6,
                "{length}: {arc:?}"
            );
        }
        // Mixed lengths: one squared length subnormal, or the product of
        // the two near overflow.
        let to_long_y = Quat::from_rotation_arc(Vec3::X, Vec3::new(0.0, 1.5e19, 0.0));
        assert!((to_long_y.rotate(Vec3::X) - Vec3::Y).length() < 1e-6);
        for (short, long) in [
            (1e-21_f32, 1e10_f32),
            (1e-23, 1e5),
            (1e-18, 1e18),
            (1e-30, 1e30),
        ] {
            let half_turn = Quat::from_rotation_arc(Vec3::X * short, -Vec3::X * long);
            assert!(
                (half_turn.rotate(Vec3::X) + Vec3::X).length() < 1e-5,
                "{short} {long}: {half_turn:?}"
            );
            let quarter = Quat::from_rotation_arc(Vec3::new(short, short, 0.0), Vec3::Z * long);
            let along = Vec3::new(1.0, 1.0, 0.0).normalize();
            assert!(
                (quarter.rotate(along) - Vec3::Z).length() < 1e-5,
                "{quarter:?}"
            );
        }
        assert_eq!(
            Quat::from_rotation_arc(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::Y),
            Quat::IDENTITY
        );
        let mut worst = 0.0_f32;
        for step in 0..2000_u16 {
            let offset = f32::from(step) * 1e-6;
            let pole = core::f32::consts::FRAC_PI_2;
            for pitch in [pole - offset, -pole + offset] {
                let q = Quat::from_euler_yxz(0.7, pitch, -1.2);
                let (yaw, back, roll) = q.to_euler_yxz();
                let again = Quat::from_euler_yxz(yaw, back, roll);
                // Measured on rotated axes (a chord is the angle to
                // first order), not through an arccosine near one.
                for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                    worst = worst.max((again.rotate(axis) - q.rotate(axis)).length());
                }
            }
        }
        assert!(worst.to_degrees() < 1e-3, "{} degrees", worst.to_degrees());
    }

    #[test]
    fn arcs_and_look_rotations_point_where_asked() {
        let from = Vec3::new(0.6, 0.0, 0.8);
        let to = Vec3::new(0.0, 1.0, 0.0);
        assert!(close(Quat::from_rotation_arc(from, to) * from, to));
        assert!(close(Quat::from_rotation_arc(from, from) * from, from));
        let flip = Quat::from_rotation_arc(from, -from);
        assert!(close(flip * from, -from) && (flip.length() - 1.0).abs() < 1e-5);
        // Lengths do not matter, and a missing direction is no rotation.
        let scaled = Quat::from_rotation_arc(from * 7.0, to * 0.25);
        assert!(same_rotation(scaled, Quat::from_rotation_arc(from, to)));
        assert!(same_rotation(
            Quat::from_rotation_arc(from * 3.0, from * -2.0),
            flip
        ));
        assert!(same_rotation(
            Quat::from_rotation_arc(Vec3::ZERO, to),
            Quat::IDENTITY
        ));

        // Local +Z goes to `forward`, local +Y stays as near `up` as it can.
        let forward = Vec3::new(1.0, -1.0, 2.0);
        let look = Quat::look_rotation(forward, Vec3::Y);
        assert!(close(look * Vec3::Z, forward.normalize()));
        assert!((look * Vec3::Y).y > 0.0);
        assert!(
            (look * Vec3::X).y.abs() < 1e-5,
            "no roll: local X stays level"
        );
        assert!(same_rotation(
            Quat::look_rotation(Vec3::Z, Vec3::Y),
            Quat::IDENTITY
        ));
        // Looking along +X, the right-hand side of the object (-X local) is +Z.
        assert!(close(
            Quat::look_rotation(Vec3::X, Vec3::Y) * -Vec3::X,
            Vec3::Z
        ));
        // Degenerate: straight up, and no direction at all.
        let straight_up = Quat::look_rotation(Vec3::Y, Vec3::Y);
        assert!(close(straight_up * Vec3::Z, Vec3::Y));
        assert!(same_rotation(
            Quat::look_rotation(Vec3::ZERO, Vec3::Y),
            Quat::IDENTITY
        ));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "unit axis")]
    fn a_non_unit_axis_is_a_contract_violation() {
        let _ = Quat::from_axis_angle(Vec3::splat(3.0), 1.0);
    }

    /// The other half of this type's contract, and it was the untested
    /// half: `normalize` documents a positive squared length and asserts
    /// it, `Vec3` carries exactly this test for exactly this assertion,
    /// and the quaternion did not. Weakening the comparison from `>` to
    /// `>=` — which lets the zero quaternion through the check written to
    /// reject it — passed the whole suite before this existed.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "positive squared length")]
    fn normalizing_zero_is_a_contract_violation() {
        let _ = Quat::new(0.0, 0.0, 0.0, 0.0).normalize();
    }
}
