//! Internal arithmetic: a fine-grained vector for the solver, rotations at
//! thirty bits, rigid poses for geometry, and the soft-constraint
//! coefficients.
//!
//! Geometry (shapes, manifolds, the broadphase, queries) works in [`Fixed`]
//! and [`Vec2`]. The solver works in [`Fine`] (Q31.32) through [`V2`], so an
//! impulse on a ten-gram body or the torque from a small lever arm is not
//! rounded away: a `Fixed` impulse has a quantum of 1.5e-5 N·s, which on a
//! 0.01 kg body is a velocity step of 1.5 mm/s, and the angular step of a
//! small box is far coarser.

use core::ops::{Add, AddAssign, Mul, Neg, Sub, SubAssign};

use renew_fixed::{Angle, Fine, Fixed, Rot2, Vec2};

/// 2π at Q60, for converting binary angles to radians.
const TAU_Q60: i128 = 7_244_019_458_077_122_842;
/// 1 / 2π at Q64: radians at Q32 times this, down 64 bits, is binary angle
/// units.
const TURNS_PER_RADIAN_Q64: i128 = 2_935_890_503_282_001_226;

/// Rounds a 128-bit value shifted right by `shift`, ties away from zero.
#[inline]
pub(crate) fn round_shift(value: i128, shift: u32) -> i128 {
    if shift == 0 {
        return value;
    }
    let half = 1i128 << (shift - 1);
    if value >= 0 {
        value.saturating_add(half) >> shift
    } else {
        -(value.saturating_neg().saturating_add(half) >> shift)
    }
}

/// Narrows to an `i64`, saturating.
#[inline]
pub(crate) fn sat64(value: i128) -> i64 {
    if value > i128::from(i64::MAX) {
        i64::MAX
    } else if value < i128::from(i64::MIN) {
        i64::MIN
    } else {
        value as i64
    }
}

/// A `Fixed` widened to a `Fine` exactly.
#[inline]
pub(crate) fn fine(value: Fixed) -> Fine {
    Fine::from_fixed(value)
}

/// `Fine` zero.
pub(crate) const FZERO: Fine = Fine::ZERO;
/// `Fine` one.
pub(crate) const FONE: Fine = Fine::ONE;

/// `a / b` in `Fine`, or zero when `b` is zero.
#[inline]
pub(crate) fn fdiv(a: Fine, b: Fine) -> Fine {
    a.checked_div(b).unwrap_or(Fine::ZERO)
}

/// `1 / a` in `Fine`, or zero when `a` is not positive.
#[inline]
pub(crate) fn finv(a: Fine) -> Fine {
    if a <= Fine::ZERO {
        Fine::ZERO
    } else {
        a.recip()
    }
}

/// Clamp for `Fine`.
#[inline]
pub(crate) fn fclamp(value: Fine, low: Fine, high: Fine) -> Fine {
    value.max(low).min(high)
}

/// Radians at Q32 (a `Fine`) as a binary angle, wrapping.
#[inline]
pub(crate) fn radians_to_angle(radians: Fine) -> Angle {
    let raw = i128::from(radians.to_bits());
    if raw.unsigned_abs() >= (1 << 63) {
        return Angle::from_radians(radians.to_fixed());
    }
    Angle::from_bits(round_shift(raw * TURNS_PER_RADIAN_Q64, 64) as u32)
}

/// A binary angle as signed radians in `(−π, π]`, at Q32.
#[inline]
pub(crate) fn angle_to_radians(angle: Angle) -> Fine {
    let scaled = i128::from(angle.signed_bits()) * TAU_Q60;
    Fine::from_bits(sat64(round_shift(scaled, 60)))
}

/// A vector of two [`Fine`] components: velocities, impulses and anchors in
/// the solver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct V2 {
    pub x: Fine,
    pub y: Fine,
}

impl V2 {
    pub const ZERO: Self = Self {
        x: Fine::ZERO,
        y: Fine::ZERO,
    };

    #[inline]
    pub const fn new(x: Fine, y: Fine) -> Self {
        Self { x, y }
    }

    /// Exact widening of a geometry vector.
    #[inline]
    pub fn from_vec2(v: Vec2) -> Self {
        Self::new(fine(v.x), fine(v.y))
    }

    /// Rounded to a geometry vector.
    #[inline]
    pub fn to_vec2(self) -> Vec2 {
        Vec2::new(self.x.to_fixed(), self.y.to_fixed())
    }

    #[inline]
    pub fn dot(self, o: Self) -> Fine {
        Fine::from_bits(sat64(round_shift(
            i128::from(self.x.to_bits()) * i128::from(o.x.to_bits())
                + i128::from(self.y.to_bits()) * i128::from(o.y.to_bits()),
            32,
        )))
    }

    /// The scalar cross product `self × o`.
    #[inline]
    pub fn cross(self, o: Self) -> Fine {
        Fine::from_bits(sat64(round_shift(
            i128::from(self.x.to_bits()) * i128::from(o.y.to_bits())
                - i128::from(self.y.to_bits()) * i128::from(o.x.to_bits()),
            32,
        )))
    }

    /// `s × v` for a scalar `s` (an angular velocity) and a vector: `(−s·y, s·x)`.
    #[inline]
    pub fn cross_sv(s: Fine, v: Self) -> Self {
        Self::new(-(s * v.y), s * v.x)
    }

    /// Rotated a quarter turn counter-clockwise: `(−y, x)`.
    #[inline]
    pub fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }

    #[inline]
    pub fn scale(self, s: Fine) -> Self {
        Self::new(self.x * s, self.y * s)
    }

    /// Whether the vector is longer than `max` (which must not be negative),
    /// decided exactly without a root.
    #[inline]
    pub fn longer_than(self, max: Fine) -> bool {
        let x = i128::from(self.x.to_bits());
        let y = i128::from(self.y.to_bits());
        let m = i128::from(max.to_bits());
        (x * x).saturating_add(y * y) > m.saturating_mul(m)
    }

    /// The length, floored.
    pub fn length(self) -> Fine {
        let x = i128::from(self.x.to_bits());
        let y = i128::from(self.y.to_bits());
        let sq = (x * x + y * y).unsigned_abs();
        // sqrt(raw²) is raw at Q32 already.
        Fine::from_bits(i64::try_from(sq.isqrt()).unwrap_or(i64::MAX))
    }

    /// A unit vector and the length, or `None` for zero.
    pub fn normalize_and_length(self) -> Option<(Self, Fine)> {
        let length = self.length();
        if length == Fine::ZERO {
            return None;
        }
        Some((
            Self::new(fdiv(self.x, length), fdiv(self.y, length)),
            length,
        ))
    }
}

impl Add for V2 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y)
    }
}

impl Sub for V2 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }
}

impl Neg for V2 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

impl Mul<Fine> for V2 {
    type Output = Self;
    #[inline]
    fn mul(self, s: Fine) -> Self {
        self.scale(s)
    }
}

impl AddAssign for V2 {
    #[inline]
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl SubAssign for V2 {
    #[inline]
    fn sub_assign(&mut self, o: Self) {
        *self = *self - o;
    }
}

/// A rotation as cosine and sine at Q32, for the solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Rot {
    pub c: Fine,
    pub s: Fine,
}

impl Default for Rot {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Rot {
    pub const IDENTITY: Self = Self {
        c: Fine::ONE,
        s: Fine::ZERO,
    };

    /// The rotation by `angle`, with sine and cosine to thirty bits.
    pub fn from_angle(angle: Angle) -> Self {
        // `Rot2` holds its sine and cosine at Q30 and rotates with a single
        // rounding: rotating (2^14, 0) — raw 2^30 — returns exactly the
        // cosine and sine patterns.
        let probe =
            Rot2::from_angle(angle).rotate(Vec2::new(Fixed::from_bits(1 << 30), Fixed::ZERO));
        Self {
            c: Fine::from_bits(probe.x.to_bits() << 2),
            s: Fine::from_bits(probe.y.to_bits() << 2),
        }
    }

    /// `v` rotated.
    #[inline]
    pub fn rotate(self, v: V2) -> V2 {
        V2::new(self.c * v.x - self.s * v.y, self.s * v.x + self.c * v.y)
    }
}

/// A rigid pose for geometry: translation, the exact angle, and the
/// rotation prepared from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Xf {
    pub p: Vec2,
    pub angle: Angle,
    pub q: Rot2,
}

impl Default for Xf {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Xf {
    pub const IDENTITY: Self = Self {
        p: Vec2::ZERO,
        angle: Angle::ZERO,
        q: Rot2::IDENTITY,
    };

    pub fn new(p: Vec2, angle: Angle) -> Self {
        Self {
            p,
            angle,
            q: Rot2::from_angle(angle),
        }
    }

    /// From a public pose.
    pub fn from_transform(t: renew_fixed::Transform2) -> Self {
        Self::new(t.translation, t.rotation)
    }

    /// As a public pose.
    pub fn to_transform(self) -> renew_fixed::Transform2 {
        renew_fixed::Transform2::new(self.p, self.angle)
    }

    /// A local point in world space.
    #[inline]
    pub fn apply(&self, v: Vec2) -> Vec2 {
        self.q.rotate(v) + self.p
    }

    /// A world point in local space.
    #[inline]
    pub fn inv_apply(&self, v: Vec2) -> Vec2 {
        self.q.inverse_rotate(v - self.p)
    }

    /// A local direction in world space.
    #[inline]
    pub fn rotate(&self, v: Vec2) -> Vec2 {
        self.q.rotate(v)
    }

    /// A world direction in local space.
    #[inline]
    pub fn inv_rotate(&self, v: Vec2) -> Vec2 {
        self.q.inverse_rotate(v)
    }

    /// `self⁻¹ * b`: `b` expressed in this pose's frame.
    pub fn inv_mul(&self, b: &Self) -> Self {
        Self::new(self.inv_apply(b.p), b.angle - self.angle)
    }
}

/// The coefficients of a soft constraint for one substep of the soft step:
/// the fraction of the position error fed back per second, and how much of
/// the rigid response and of the accumulated impulse survive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Softness {
    pub bias_rate: Fine,
    pub mass_scale: Fine,
    pub impulse_scale: Fine,
}

impl Softness {
    /// A rigid constraint: no feedback, full response.
    pub const RIGID: Self = Self {
        bias_rate: Fine::ZERO,
        mass_scale: Fine::ONE,
        impulse_scale: Fine::ZERO,
    };

    /// The soft constraint of a spring of `hertz` and `damping_ratio` over a
    /// substep `h`. Zero hertz is rigid.
    pub fn new(hertz: Fixed, damping_ratio: Fixed, h: Fixed) -> Self {
        if hertz <= Fixed::ZERO {
            return Self::RIGID;
        }
        let tau = Fine::from_bits(sat64(round_shift(TAU_Q60, 28)));
        let omega = tau * fine(hertz);
        let zeta = fine(damping_ratio.max(Fixed::ZERO));
        let h = fine(h);
        let two = Fine::from_fixed(Fixed::TWO);
        let a1 = two * zeta + h * omega;
        let a2 = h * omega * a1;
        let a3 = fdiv(FONE, FONE + a2);
        Self {
            bias_rate: fdiv(omega, a1),
            mass_scale: a2 * a3,
            impulse_scale: a3,
        }
    }
}

/// 2π as a `Fine`.
pub(crate) fn tau() -> Fine {
    Fine::from_bits(sat64(round_shift(TAU_Q60, 28)))
}

/// Two distinct elements of a slice, mutably.
#[inline]
pub(crate) fn pair_mut<T>(items: &mut [T], a: usize, b: usize) -> (&mut T, &mut T) {
    debug_assert!(a != b, "pair_mut needs two distinct indices, got {a} twice");
    if a < b {
        let (low, high) = items.split_at_mut(b);
        (&mut low[a], &mut high[0])
    } else {
        let (low, high) = items.split_at_mut(a);
        (&mut high[0], &mut low[b])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rot_matches_angle() {
        let q = Rot::from_angle(Angle::QUARTER);
        assert_eq!(q.c, Fine::ZERO);
        assert_eq!(q.s, Fine::ONE);
        let v = q.rotate(V2::new(FONE, FZERO));
        assert_eq!(v, V2::new(FZERO, FONE));
    }

    #[test]
    fn radians_round_trip() {
        let r = Fine::from_ratio(1, 3);
        let a = radians_to_angle(r);
        let back = angle_to_radians(a);
        assert!((back - r).abs() < Fine::from_bits(4));
        assert_eq!(radians_to_angle(-r), -a);
    }

    #[test]
    fn softness_is_in_range() {
        let s = Softness::new(
            Fixed::from_int(30),
            Fixed::from_int(10),
            Fixed::from_ratio(1, 240),
        );
        assert!(s.mass_scale > FZERO && s.mass_scale < FONE);
        assert!(s.impulse_scale > FZERO && s.impulse_scale < FONE);
        assert!((s.mass_scale + s.impulse_scale - FONE).abs() <= Fine::from_bits(2));
    }

    #[test]
    fn rounding_saturation_and_solver_defaults() {
        assert_eq!(round_shift(-7, 0), -7);
        assert_eq!(sat64(i128::MIN), i64::MIN);
        assert_eq!(
            radians_to_angle(Fine::MIN),
            Angle::from_radians(Fine::MIN.to_fixed())
        );
        assert_eq!(Rot::default(), Rot::IDENTITY);
        assert_eq!(Xf::default(), Xf::IDENTITY);
        let v = V2::from_vec2(Vec2::Y);
        assert_eq!((-v).to_vec2(), -Vec2::Y);
        let none = Softness::new(Fixed::ZERO, Fixed::ONE, Fixed::HALF);
        assert_eq!(none.mass_scale, FONE);
        assert_eq!(none.impulse_scale, FZERO);
    }
}
