//! Orientation state at sixty-two fractional bits.
//!
//! A [`Quat`] holds each component to 2⁻¹⁶, which is fine for handing a
//! rotation around and far too coarse for accumulating one: a step of a slow
//! turn is smaller than the components' last place and rounds away, so the
//! rotation stalls, runs at the wrong rate, or drifts off its axis.
//! [`FineQuat`] is the state form: components at Q62, every increment formed
//! exactly from the [`Fixed`] angular velocity and time step, and one rounding
//! per step at 2⁻⁶² — so every turn a `Fixed` rate and step can express moves
//! it, at its stated rate, about its stated axis.

use core::ops::{Mul, MulAssign, Neg};

use crate::numeric::round_shift_by;
use crate::scalar::narrow;
use crate::trig::{atan_quadrant_q64, sinc_cos_q62};
use crate::{Angle, Fixed, Quat, Vec3};

/// π at Q62, rounded to nearest.
const PI_Q62: u128 = 14_488_038_916_154_245_685;
/// Fractional bits of a [`Fixed`] below Q62.
const FIXED_TO_Q62: u32 = 62 - 16;

/// A unit quaternion with components at Q62: the form to keep an orientation
/// in when it is integrated step after step.
///
/// # Contract
///
/// - **Unit length is the invariant**, to 2⁻⁶¹ on each component. Every
///   operation that returns one ends in the same normalisation.
/// - **Slow turns accumulate.** [`FineQuat::integrate`] forms the half-step
///   `ω·dt/2` exactly (the product of two `Fixed` values is exact at Q32, and
///   Q62 holds it), so any non-zero `ω·dt` moves the orientation, at its rate
///   and about its axis, with a rounding of 2⁻⁶² per step. Ten minutes at
///   1024 steps a second is about 2⁻⁴² of accumulated rounding.
/// - **Interchange is through [`Quat`].** [`FineQuat::to_quat`] rounds each
///   component to nearest; [`FineQuat::from_quat`] normalises a `Quat` exactly.
///   Rotate vectors, build matrices and hand poses on with the `Quat`.
/// - `a * b` applies `b` first; `q` and `-q` are the same rotation.
/// - Integer arithmetic only, the same bits on every target.
///
/// # Example
///
/// ```
/// use renew_fixed::{Angle, Fixed, FineQuat, Vec3};
///
/// // A turn of a twentieth of a degree per second, at sixty steps a second:
/// // far below a `Quat`'s resolution per step.
/// let rate = Vec3::new(Fixed::ZERO, Fixed::from_ratio(1, 1146), Fixed::ZERO);
/// let dt = Fixed::from_ratio(1, 60);
/// let mut orientation = FineQuat::IDENTITY;
/// for _ in 0..600 {
///     orientation = orientation.integrate(rate, dt);
/// }
/// // Ten seconds turned half a degree.
/// let turned = FineQuat::IDENTITY.angle_to(orientation);
/// assert!((turned.to_degrees() - Fixed::HALF).abs() < Fixed::from_ratio(1, 100));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FineQuat {
    /// `x, y, z, w` at Q62.
    raw: [i64; 4],
}

impl Default for FineQuat {
    /// No rotation.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Four components at any common scale brought to unit length at Q62, each
/// rounded to nearest (ties away from zero, so `-q` gives exactly `-unit(q)`).
/// All-zero input is the identity.
fn unit_q62(components: [i128; 4]) -> FineQuat {
    let largest = components
        .iter()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    if largest == 0 {
        return FineQuat::IDENTITY;
    }
    // Magnitudes at 62 significant bits: the sum of four squares then fits a
    // `u128`, and the quotient below an `i64`.
    let bits = 128 - largest.leading_zeros();
    let magnitudes = components.map(|component| {
        let magnitude = component.unsigned_abs();
        if bits > 62 {
            let shift = bits - 62;
            (magnitude + (1 << (shift - 1))) >> shift
        } else {
            magnitude << (62 - bits)
        }
    });
    let length = magnitudes
        .iter()
        .map(|magnitude| magnitude * magnitude)
        .sum::<u128>()
        .isqrt();
    let mut raw = [0i64; 4];
    for (slot, (magnitude, component)) in raw.iter_mut().zip(magnitudes.iter().zip(components)) {
        // At most 2⁶² (plus one from the rounding up of the largest), so it
        // fits an `i64` with room.
        let unit = ((magnitude << 62) + length / 2) / length;
        let unit = i64::try_from(unit).unwrap_or(i64::MAX);
        *slot = if component < 0 { -unit } else { unit };
    }
    FineQuat { raw }
}

/// The Hamilton product `a ⊗ b` of two Q62 component sets, exact at Q124.
/// Unit inputs keep every sum below 2¹²⁶. Each product is one widening
/// 64 × 64 multiply.
#[inline]
fn hamilton(a: [i64; 4], b: [i64; 4]) -> [i128; 4] {
    let [ax, ay, az, aw] = a.map(i128::from);
    let [bx, by, bz, bw] = b.map(i128::from);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// A Q124 value (a product of two Q62 values, or a sum of a few) rounded
/// to Q62. The callers' values are below 2¹²⁶, so the result fits an `i64`.
#[inline]
fn q124_to_q62(value: i128) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "below 2^126 in, so below 2^64 out; the callers stay near unit"
    )]
    let narrowed = round_shift_by(value, 62) as i64;
    narrowed
}

/// The unit quaternion `exp(h)` for a half-rotation vector `h` at Q62:
/// `(ĥ·sin|h|, cos|h|)`, at Q62.
///
/// `sin|h| / |h|` and `cos|h|` are series in `|h|²`, so a vanishing rotation
/// needs no division by its length. A long vector is halved until each
/// component is at most a quarter, and the result squared back up.
fn exp_half_q62(half: [i128; 3]) -> [i64; 4] {
    let largest = half
        .iter()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    let halvings = (128 - largest.leading_zeros()).saturating_sub(60);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "halved until each component is at most 2^60"
    )]
    let reduced = half.map(|component| round_shift_by(component, halvings) as i64);
    let [rx, ry, rz] = reduced.map(i128::from);
    // |h|² ≤ 3/16 at Q62, inside the series' range.
    let squared = (rx * rx + ry * ry + rz * rz) >> 62;
    let (sinc, cos) = sinc_cos_q62(squared);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "cos|h| is at most one at Q62"
    )]
    let mut unit = [
        q124_to_q62(rx * sinc),
        q124_to_q62(ry * sinc),
        q124_to_q62(rz * sinc),
        cos as i64,
    ];
    for _ in 0..halvings {
        // q² for a unit quaternion: (2w·v, w² − v·v).
        let [x, y, z, w] = unit.map(i128::from);
        let squared = [
            2 * w * x,
            2 * w * y,
            2 * w * z,
            w * w - x * x - y * y - z * z,
        ];
        // Renormalised each time, so a long chain of squarings cannot grow.
        unit = unit_q62(squared).raw;
    }
    unit
}

/// Half of `ω·dt` at Q62, exactly, or `None` when it is zero. Beyond a
/// million radians the step carries no meaning and is bounded.
fn half_step(angular_velocity: Vec3, dt: Fixed) -> Option<[i128; 3]> {
    const LIMIT: i128 = 1 << 52;
    let dt = i128::from(dt.to_bits());
    // ω·dt is exact at Q32; half of it at Q62 is twenty-nine bits up.
    let half = [angular_velocity.x, angular_velocity.y, angular_velocity.z]
        .map(|component| (i128::from(component.to_bits()) * dt).clamp(-LIMIT, LIMIT) << 29);
    if half == [0, 0, 0] { None } else { Some(half) }
}

impl FineQuat {
    /// No rotation.
    pub const IDENTITY: Self = Self {
        raw: [0, 0, 0, 1 << 62],
    };

    /// The components at Q62, in `x, y, z, w` order: the serialised form.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> [i64; 4] {
        self.raw
    }

    /// From components at Q62 (`x, y, z, w`), normalised: a stored value
    /// reads back bit for bit, and anything else becomes the nearest unit
    /// quaternion (all zeros the identity).
    #[must_use]
    pub fn from_bits(raw: [i64; 4]) -> Self {
        let candidate = Self { raw };
        let norm = raw.iter().fold(0i128, |total, &c| {
            total.saturating_add(i128::from(c) * i128::from(c))
        });
        // A normalised value is within a few units of 2¹²⁴; keep it as is.
        if (norm - (1i128 << 124)).abs() <= 1i128 << 66 {
            candidate
        } else {
            unit_q62(raw.map(i128::from))
        }
    }

    /// The same rotation, made exactly unit at Q62.
    #[must_use]
    pub fn from_quat(rotation: Quat) -> Self {
        unit_q62([rotation.x, rotation.y, rotation.z, rotation.w].map(|c| i128::from(c.to_bits())))
    }

    /// As a [`Quat`], each component rounded to nearest: the form to rotate
    /// vectors with and to hand on.
    #[must_use]
    pub fn to_quat(self) -> Quat {
        let component =
            |c: i64| Fixed::from_bits(narrow(round_shift_by(i128::from(c), FIXED_TO_Q62)));
        let [x, y, z, w] = self.raw;
        Quat::new(component(x), component(y), component(z), component(w))
    }

    /// From a rotation vector: `|v|` radians about `v` (the exponential
    /// map). Formed at Q62 from the exact half vector.
    #[must_use]
    pub fn from_scaled_axis(rotation_vector: Vec3) -> Self {
        let half = [rotation_vector.x, rotation_vector.y, rotation_vector.z]
            .map(|c| i128::from(c.to_bits()) << (FIXED_TO_Q62 - 1));
        unit_q62(exp_half_q62(half).map(i128::from))
    }

    /// The components widened for arithmetic.
    #[inline]
    fn wide(self) -> [i128; 4] {
        self.raw.map(i128::from)
    }

    /// The conjugate: the inverse rotation, exactly.
    #[must_use]
    #[inline]
    pub const fn conjugate(self) -> Self {
        let [x, y, z, w] = self.raw;
        Self {
            raw: [-x, -y, -z, w],
        }
    }

    /// The inverse rotation (the conjugate).
    #[must_use]
    #[inline]
    pub const fn inverse(self) -> Self {
        self.conjugate()
    }

    /// The same rotation with a non-negative real part.
    #[must_use]
    #[inline]
    pub fn canonical(self) -> Self {
        if self.raw[3] < 0 { -self } else { self }
    }

    /// `v` rotated, through [`FineQuat::to_quat`]: the vector is a `Fixed`
    /// one, so the result is resolved as finely as [`Quat::rotate`] can.
    #[must_use]
    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        self.to_quat().rotate(v)
    }

    /// Advanced by a world-space angular velocity (radians per second) held
    /// for `dt` seconds: `exp(ω·dt / 2) * self`.
    ///
    /// The half step is formed exactly and the exponential is taken at Q62,
    /// so a constant spin turns at exactly its rate at any step size, and a
    /// step as small as one raw unit of `ω` times one raw unit of `dt`
    /// (2⁻³² radians) still moves the orientation. A zero step returns
    /// `self` unchanged.
    #[must_use]
    pub fn integrate(self, angular_velocity: Vec3, dt: Fixed) -> Self {
        let Some(half) = half_step(angular_velocity, dt) else {
            return self;
        };
        unit_q62(hamilton(exp_half_q62(half), self.raw))
    }

    /// [`FineQuat::integrate`] for an angular velocity in the body's own
    /// frame: `self * exp(ω·dt / 2)`.
    #[must_use]
    pub fn integrate_local(self, angular_velocity: Vec3, dt: Fixed) -> Self {
        let Some(half) = half_step(angular_velocity, dt) else {
            return self;
        };
        unit_q62(hamilton(self.raw, exp_half_q62(half)))
    }

    /// The rotation taking `self` to `target` in the world frame, at Q62
    /// with a non-negative real part: `target = relative * self`.
    fn relative_to(self, target: Self) -> [i128; 4] {
        let relative = unit_q62(hamilton(target.raw, self.conjugate().raw));
        relative.canonical().wide()
    }

    /// The vector part's length and the real part of a canonical unit
    /// quaternion, and half its angle as a Q64 fraction of a turn.
    fn half_angle(relative: [i128; 4]) -> (u128, u64) {
        let [x, y, z, w] = relative.map(i128::unsigned_abs);
        let length = (x * x + y * y + z * z).isqrt();
        (length, atan_quadrant_q64(length, w))
    }

    /// The angle of the rotation taking `self` to `other`, the short way
    /// round: in `[0, ½]` of a turn, rounded to the nearest unit.
    #[must_use]
    pub fn angle_to(self, other: Self) -> Angle {
        let (_, half_turns) = Self::half_angle(self.relative_to(other));
        #[expect(
            clippy::cast_possible_truncation,
            reason = "half the angle is at most 2^62, so the whole is at most 2^31 units"
        )]
        let bits = ((half_turns + (1 << 30)) >> 31) as u32;
        Angle::from_bits(bits)
    }

    /// Turned towards `target` by exactly `max_angle` about the axis that
    /// takes it there (in the world frame), or to `target` itself when it is
    /// at most that far. Never overshoots.
    ///
    /// The step is a rotation of `max_angle` built at Q62, not a fraction of
    /// a blend, so a limit of one [`Angle`] unit per call still advances and
    /// the number of calls to arrive is the angle over the limit, rounded up.
    ///
    /// The limit is read signed, like [`Angle::approach`]'s: a negative one
    /// (anything past a half turn, such as `from_degrees(-1)`) is zero and
    /// leaves `self` where it is; a half turn always arrives.
    /// ([`Quat::rotate_towards`] reads it unsigned.)
    #[must_use]
    pub fn rotate_towards(self, target: Self, max_angle: Angle) -> Self {
        // In [0, 2³¹]: at most a half turn.
        let limit = max_angle.signed_bits().max(0).unsigned_abs();
        let relative = self.relative_to(target);
        let (length, half_turns) = Self::half_angle(relative);
        // Both as Q64 fractions of a turn: the whole angle against the limit.
        if u128::from(half_turns) * 2 <= u128::from(limit) << 32 || length == 0 {
            return target;
        }
        if limit == 0 {
            return self;
        }
        // Half the limit in radians at Q62: bits · 2π / 2³² / 2. The limit is
        // below a half turn here, so this is below π/2.
        let half = (u128::from(limit) * PI_Q62 + (1 << 31)) >> 32;
        #[expect(
            clippy::cast_possible_wrap,
            reason = "below π/2 at Q62, which is below 2^63"
        )]
        let half = half as i128;
        let length = i128::try_from(length).unwrap_or(i128::MAX);
        // The half vector: the unit axis (v / |v|) times that angle.
        let along = |component: i128| {
            let numerator = component * half;
            let rounded =
                (numerator.unsigned_abs() + length.unsigned_abs() / 2) / length.unsigned_abs();
            let rounded = i128::try_from(rounded).unwrap_or(i128::MAX);
            if numerator < 0 { -rounded } else { rounded }
        };
        let step = exp_half_q62([along(relative[0]), along(relative[1]), along(relative[2])]);
        unit_q62(hamilton(step, self.raw))
    }
}

impl Mul for FineQuat {
    type Output = Self;
    /// Composition: `a * b` applies `b` first, exact and renormalised once.
    #[inline]
    fn mul(self, other: Self) -> Self {
        unit_q62(hamilton(self.raw, other.raw))
    }
}

impl MulAssign for FineQuat {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl Neg for FineQuat {
    type Output = Self;
    /// The other quaternion for the same rotation.
    #[inline]
    fn neg(self) -> Self {
        Self {
            raw: self.raw.map(|c| -c),
        }
    }
}

impl From<Quat> for FineQuat {
    #[inline]
    fn from(rotation: Quat) -> Self {
        Self::from_quat(rotation)
    }
}

impl From<FineQuat> for Quat {
    #[inline]
    fn from(rotation: FineQuat) -> Self {
        rotation.to_quat()
    }
}
