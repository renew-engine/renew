//! Rotations, as unit quaternions.
//!
//! # How precision is kept
//!
//! A quaternion's error is multiplied by whatever it rotates, so the four
//! components are the last place a rounding should be wasted. Every operation
//! here that produces a quaternion computes it at full width — exact products
//! of the inputs, with the sine and cosine kernels at Q30 — and rounds
//! **once**, in the same step that brings the result back to unit length.
//! Nothing is narrowed and then renormalised.
//!
//! That one step is also why rotations do not drift: `Mul`, `nlerp`, `slerp`
//! and `integrate` all end in it, so a quaternion that has been multiplied ten
//! thousand times is exactly as unit as one that was just built.
//!
//! # What sixteen fractional bits cost
//!
//! Components are [`Fixed`], so a rotation is resolved to about 3 × 10⁻⁵
//! radians (0.002°). Rotating a vector therefore moves it by up to that
//! fraction of its own length away from the exact answer: a tenth of a
//! millimetre on a three-metre offset. Rotate offsets, not world positions.
//!
//! **A `Quat` cannot accumulate a slow rotation.** Each step of
//! [`Quat::integrate`] or [`Quat::rotate_towards`] rounds all four components
//! to 2⁻¹⁶, and a step whose effect on a component is under half of that is
//! lost. Measured over ten minutes at sixty steps a second about a tilted
//! axis: at 0.05°/s the rotation does not move at all; at 0.1°/s it ends 22°
//! off, at 1°/s 5° off, and even at 90°/s a quarter of a degree off; at low
//! rates it also turns about the wrong axis. `rotate_towards` with a limit under
//! 2 × 10⁻⁵ rad per call never arrives. Keep integrated orientation in a
//! [`crate::FineQuat`] (components at Q62, which carries every step a `Fixed`
//! rate and step can express) and take a `Quat` from it for everything else.

use core::ops::{Mul, MulAssign, Neg};

use crate::numeric::round_shift_by;
use crate::scalar::{narrow, round_div_i128};
use crate::trig::{ONE_Q30, atan_quadrant_q64, sin_cos_q30, sinc_cos_q30};
use crate::{Angle, Fixed, Mat3, Vec3};

/// One, as a raw [`Fixed`] pattern.
const ONE: i64 = 1 << 16;
/// One at the scale of a product of two [`Fixed`] values.
const ONE_Q32: i64 = 1 << 32;
/// The largest raw component a quaternion or unit vector is used at as-is:
/// two whole units. Anything beyond is normalised first, which keeps every
/// intermediate below inside 64 bits whatever the fields hold.
const UNIT_BOUND: u64 = 1 << 17;
/// 2π in Q60.
const TAU_Q60: u128 = 7_244_019_458_077_122_842;

/// A rotation in three dimensions: a unit quaternion `x·i + y·j + z·k + w`.
///
/// # Contract
///
/// - **Unit length is the invariant.** Every constructor and every operation
///   that returns a `Quat` returns one of unit length (to the type's
///   resolution). The fields are public for serialisation; a value written
///   into them by hand should go through [`Quat::normalize`].
/// - **`a * b` applies `b` first**, then `a`.
/// - **`q` and `-q` are the same rotation** and compare unequal. Interpolation
///   takes the short way round regardless.
/// - **Right-handed, +Y up; local +Z is forward and −X is right.**
/// - Deterministic and target-independent, like everything in this crate.
///
/// # Example
///
/// ```
/// use renew_fixed::{Angle, Fixed, Quat, Vec3};
///
/// // A quarter turn to the left, then tipped a quarter turn nose-down.
/// let yaw = Quat::from_axis_angle(Vec3::Y, Angle::QUARTER);
/// let pitch = Quat::from_axis_angle(Vec3::X, Angle::QUARTER);
/// let both = yaw * pitch; // pitch is applied first
///
/// // Forward (+Z) pitches down to -Y, which the yaw leaves alone.
/// let forward = both.rotate(Vec3::Z);
/// assert!((forward - -Vec3::Y).length() <= Fixed::from_bits(2));
///
/// // Rotations stay unit length however many are multiplied together.
/// let mut spin = Quat::IDENTITY;
/// for _ in 0..1000 {
///     spin = spin * both;
/// }
/// assert!(spin.is_normalized(Fixed::from_bits(4)));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Quat {
    /// The `i` component.
    pub x: Fixed,
    /// The `j` component.
    pub y: Fixed,
    /// The `k` component.
    pub z: Fixed,
    /// The real component.
    pub w: Fixed,
}

impl Default for Quat {
    /// No rotation.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Bring four components at any common scale to a unit quaternion, rounding
/// each to nearest. All-zero input is the identity.
///
/// The components are first scaled so the largest has thirty significant
/// bits. That leaves the sum of squares inside a `u64` and the quotient
/// inside an `i64`, and fourteen bits of headroom below the result's last
/// place — so the only error that survives is the final rounding.
#[inline]
fn unit_from(components: [i128; 4]) -> Quat {
    let largest = components
        .iter()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    if largest == 0 {
        return Quat::IDENTITY;
    }
    let bits = 128 - largest.leading_zeros();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "scaled to at most 2^30 (thirty bits, or one more from rounding up) on this line"
    )]
    // Rounded to nearest with ties away from zero, so that `-q` scales to
    // exactly the negation of `q` (a plain shift would floor).
    let scaled = components.map(|component| {
        if bits > 30 {
            round_shift_by(component, bits - 30) as i64
        } else {
            (component << (30 - bits)) as i64
        }
    });
    let sum: u64 = scaled
        .iter()
        .map(|component| component.unsigned_abs() * component.unsigned_abs())
        .sum();
    #[expect(
        clippy::cast_possible_wrap,
        reason = "the root of a sum of at most 2^62 is at most 2^31"
    )]
    let length = sum.isqrt() as i64;
    let unit = |component: i64| {
        let numerator = component << 16;
        let half = length / 2;
        let rounded = if numerator >= 0 {
            (numerator + half) / length
        } else {
            (numerator - half) / length
        };
        Fixed::from_bits(rounded)
    };
    Quat {
        x: unit(scaled[0]),
        y: unit(scaled[1]),
        z: unit(scaled[2]),
        w: unit(scaled[3]),
    }
}

/// The raw components of a vector that is meant to be unit length, bounded:
/// one whose components are beyond two units is normalised first.
fn unit_components(vector: Vec3) -> [i64; 3] {
    let raw = [vector.x.to_bits(), vector.y.to_bits(), vector.z.to_bits()];
    if raw.iter().all(|c| c.unsigned_abs() <= UNIT_BOUND) {
        return raw;
    }
    let unit = vector.normalize_or_zero();
    [unit.x.to_bits(), unit.y.to_bits(), unit.z.to_bits()]
}

/// The Hamilton product `a ⊗ b` of two component sets, exact.
///
/// The caller bounds the inputs: with one operand below 2³¹ and the other
/// below 2¹⁸ in magnitude every sum here stays under 2⁵¹.
#[inline]
fn hamilton(a: [i64; 4], b: [i64; 4]) -> [i128; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        i128::from(aw * bx + ax * bw + ay * bz - az * by),
        i128::from(aw * by - ax * bz + ay * bw + az * bx),
        i128::from(aw * bz + ax * by - ay * bx + az * bw),
        i128::from(aw * bw - ax * bx - ay * by - az * bz),
    ]
}

/// The unit quaternion `exp(h)` for a half-rotation vector `h` in Q30
/// radians — `(ĥ·sin|h|, cos|h|)` — as Q30 components.
///
/// Uses `sin|h| / |h|` and `cos|h|` as series in `|h|²`, so there is no
/// square root and no division by a length that may be zero: a vanishing
/// rotation gives the identity by the same arithmetic as any other. Long
/// vectors are halved until the series applies, and the result squared back
/// up, which is exact for rotations about a fixed axis.
fn exp_half_q30(half: [i128; 3]) -> [i64; 4] {
    // A million radians and more carries no meaning; bounding it keeps the
    // squares below inside 128 bits.
    const LIMIT: i128 = 1 << 50;
    let half = half.map(|component| component.clamp(-LIMIT, LIMIT));
    let squared = |vector: [i128; 3]| {
        (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]) >> 30
    };
    let mut halvings = 0u32;
    let mut probe = squared(half);
    while probe > i128::from(ONE_Q30 / 4) {
        probe >>= 2;
        halvings += 1;
    }
    let reduced = half.map(|component| round_shift_by(component, halvings));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "reduced until the squared length is about a quarter at Q30"
    )]
    let length_squared = squared(reduced) as i64;
    let (sinc, cos) = sinc_cos_q30(length_squared);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each reduced component is below one at Q30"
    )]
    let mut unit = [
        ((reduced[0] as i64) * sinc + (ONE_Q30 >> 1)) >> 30,
        ((reduced[1] as i64) * sinc + (ONE_Q30 >> 1)) >> 30,
        ((reduced[2] as i64) * sinc + (ONE_Q30 >> 1)) >> 30,
        cos,
    ];
    for _ in 0..halvings {
        // q² for a unit quaternion: (2w·v, w² − v·v).
        let [x, y, z, w] = unit;
        unit = [
            (2 * w * x + (ONE_Q30 >> 1)) >> 30,
            (2 * w * y + (ONE_Q30 >> 1)) >> 30,
            (2 * w * z + (ONE_Q30 >> 1)) >> 30,
            (w * w - x * x - y * y - z * z + (ONE_Q30 >> 1)) >> 30,
        ];
    }
    unit
}

/// `√(Σ v²)` for values at Q32, as a Q32 magnitude.
fn magnitude_q32(values: &[i64]) -> u128 {
    values
        .iter()
        .map(|value| {
            let magnitude = u128::from(value.unsigned_abs());
            magnitude * magnitude
        })
        .sum::<u128>()
        .isqrt()
}

impl Quat {
    /// No rotation.
    pub const IDENTITY: Self = Self {
        x: Fixed::ZERO,
        y: Fixed::ZERO,
        z: Fixed::ZERO,
        w: Fixed::ONE,
    };

    /// From components, as given. Not normalised: see [`Quat::normalize`].
    #[must_use]
    #[inline]
    pub const fn new(x: Fixed, y: Fixed, z: Fixed, w: Fixed) -> Self {
        Self { x, y, z, w }
    }

    /// The raw components, in `x, y, z, w` order.
    #[inline]
    const fn raw(self) -> [i64; 4] {
        [
            self.x.to_bits(),
            self.y.to_bits(),
            self.z.to_bits(),
            self.w.to_bits(),
        ]
    }

    /// The raw components of this quaternion as a rotation: untouched when
    /// they are within two units (which every unit quaternion is), and
    /// normalised first otherwise.
    #[inline]
    fn bounded(self) -> [i64; 4] {
        let raw = self.raw();
        if raw.iter().all(|c| c.unsigned_abs() <= UNIT_BOUND) {
            raw
        } else {
            self.normalize().raw()
        }
    }

    /// The components as a rotation, with `1 / |q|²` at Q32 beside them.
    ///
    /// A stored quaternion is unit only to its last place, and the textbook
    /// rotation formulas scale their result by `|q|²` — two parts in 10⁵ of
    /// whatever is being rotated, which on a long lever arm is several raw
    /// units of pure length error. Dividing that back out makes
    /// [`Quat::rotate`] and [`Quat::to_mat3`] the exact rotation along the
    /// quaternion's direction, so a rotated vector keeps its length to the
    /// final rounding. A quaternion further than 2⁻¹⁰ from unit is
    /// normalised first.
    #[inline]
    fn rotation_terms(self) -> ([i64; 4], i64) {
        let mut q = self.bounded();
        let mut norm: i64 = q.iter().map(|c| c * c).sum();
        if (norm - ONE_Q32).abs() > (1 << 22) {
            q = unit_from(q.map(i128::from)).raw();
            norm = q.iter().map(|c| c * c).sum();
        }
        // 1 / (1 + ε) = 1 − ε + ε² − …, and |ε| ≤ 2⁻¹⁰ leaves the third
        // term below 2⁻³⁰.
        let excess = norm - ONE_Q32;
        let inverse = ONE_Q32 - excess + ((excess * excess) >> 32);
        (q, inverse)
    }

    /// A rotation of `angle` about an axis, counter-clockwise looking down
    /// the axis towards the origin (the right-hand rule).
    ///
    /// The angle is taken the short way round, so the real part is never
    /// negative. The axis is expected to be unit length, but its actual
    /// length is divided out — an axis that is unit only to its last place,
    /// or not unit at all, still gives exactly the angle asked for. A zero
    /// axis gives the identity.
    #[must_use]
    pub fn from_axis_angle(unit_axis: Vec3, angle: Angle) -> Self {
        // Half the signed angle: in (−¼, ¼] of a turn, where cosine ≥ 0.
        // Halved toward zero, so that −θ gives exactly the conjugate of θ.
        let half = Angle::from_signed_bits(angle.signed_bits() / 2);
        let (sin, cos) = sin_cos_q30(half.to_bits());
        let axis = unit_components(unit_axis);
        let squared: u64 = axis
            .iter()
            .map(|component| component.unsigned_abs() * component.unsigned_abs())
            .sum();
        if squared == 0 {
            return Self::IDENTITY;
        }
        // (axis·sin, |axis|·cos) is the quaternion scaled by |axis|; the
        // length is taken at Q32 so that an exactly unit axis is exactly 1.
        let length = i128::try_from((u128::from(squared) << 32).isqrt()).unwrap_or(i128::MAX);
        let [ax, ay, az] = axis.map(i128::from);
        let sin = i128::from(sin);
        unit_from([
            (ax * sin) << 16,
            (ay * sin) << 16,
            (az * sin) << 16,
            i128::from(cos) * length,
        ])
    }

    /// From yaw about +Y, then pitch about +X, then roll about +Z, each in
    /// the body's own frame: `q = yaw(Y) * pitch(X) * roll(Z)`.
    ///
    /// With +Z forward, a positive yaw turns towards +X (to the left), a
    /// positive pitch tips the nose down, and a positive roll banks to the
    /// right (clockwise seen from behind).
    #[must_use]
    pub fn from_euler_yxz(yaw: Angle, pitch: Angle, roll: Angle) -> Self {
        Self::from_axis_angle(Vec3::Y, yaw)
            * Self::from_axis_angle(Vec3::X, pitch)
            * Self::from_axis_angle(Vec3::Z, roll)
    }

    /// The yaw, pitch and roll that [`Quat::from_euler_yxz`] would rebuild
    /// this rotation from. Pitch is in `[−¼, ¼]` of a turn.
    ///
    /// Near the two poles (looking straight up or down) yaw and roll turn
    /// about almost the same axis, and a quaternion rounded to 2⁻¹⁶ cannot
    /// tell them apart: its rounding alone reads as a roll of about
    /// 2⁻¹⁶ / cos(pitch) radians. So a roll whose sine times cos(pitch) is
    /// below 2⁻¹⁴ — a roll the stored rotation does not resolve from zero —
    /// is reported as exactly zero and its turn folded into yaw. That moves
    /// the rebuilt rotation by at most 2⁻¹³ radians (0.007°), and it means a
    /// rotation built without roll reads back with zero roll at every
    /// pitch: yaw and pitch rebuilt without roll give it back. At the poles
    /// themselves all of the turn about the vertical is yaw. The test is
    /// relative to `|q|²`, so a quaternion that is not unit decomposes the
    /// same way as its normalised self.
    #[must_use]
    pub fn to_euler_yxz(self) -> (Angle, Angle, Angle) {
        // For R = Ry·Rx·Rz: m12 = −sin(pitch), m02/m22 = tan(yaw),
        // m10/m11 = tan(roll). The elements are taken as exact Q32 products
        // of the components, in the homogeneous form (scaled by |q|², which
        // every ratio below cancels), so nothing is rounded before the
        // arctangents.
        let [x, y, z, w] = self.bounded().map(i128::from);
        let norm = w * w + x * x + y * y + z * z;
        let m00 = w * w + x * x - y * y - z * z;
        let m11 = w * w - x * x + y * y - z * z;
        let m22 = w * w - x * x - y * y + z * z;
        let m02 = 2 * (x * z + w * y);
        let m10 = 2 * (x * y + w * z);
        let m12 = 2 * (y * z - w * x);
        let m20 = 2 * (x * z - w * y);
        // cos(pitch) as the length of (m02, m22): pitch from the arctangent
        // is well conditioned at the poles, where an arcsine of m12 is not.
        let across = (m02.unsigned_abs() * m02.unsigned_abs()
            + m22.unsigned_abs() * m22.unsigned_abs())
        .isqrt();
        let across = i128::try_from(across).unwrap_or(i128::MAX);
        let pitch = crate::trig::atan2_raw(-m12, across);
        // m10 = |q|²·cos(pitch)·sin(roll). Rounding each component to 2⁻¹⁶
        // puts up to about 2⁻¹⁵·|q|² of noise into it whatever the pitch, so
        // below 2⁻¹⁴·|q|² (with m11 > 0) the roll is not resolved from zero.
        // Folding such a roll into yaw is a rotation of |m10| / |q|² to first
        // order (√2 times that at worst), and the same within 2⁻¹⁴ of a pole
        // whatever the roll (twice that at worst): never more than 2⁻¹³.
        let unresolved = norm >> 14;
        if (m10.abs() <= unresolved && m11 >= 0) || across <= unresolved {
            // With no roll, (m00, −m20) = (cos yaw, sin yaw) at every pitch;
            // at a pole they hold the whole turn about the vertical.
            let yaw = crate::trig::atan2_raw(-m20, m00);
            return (yaw, pitch, Angle::ZERO);
        }
        let yaw = crate::trig::atan2_raw(m02, m22);
        let roll = crate::trig::atan2_raw(m10, m11);
        (yaw, pitch, roll)
    }

    /// The shortest rotation taking the direction of one vector to the
    /// direction of another. Unit vectors are expected; any lengths work.
    ///
    /// For exactly opposite vectors the half turn is about an arbitrary (but
    /// fixed) perpendicular axis. Zero input gives the identity.
    #[must_use]
    pub fn from_rotation_arc(from_unit: Vec3, to_unit: Vec3) -> Self {
        let [ax, ay, az] = unit_components(from_unit);
        let [bx, by, bz] = unit_components(to_unit);
        // q ∝ (a × b, |a||b| + a·b): the half-angle form, with no
        // trigonometry. The product of the lengths stands where a textbook
        // writes 1, so vectors that are unit only to their last place — or
        // not unit at all — still give the exact arc between them.
        let cross = [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx];
        let lengths = (u128::from((ax * ax + ay * ay + az * az).unsigned_abs())
            * u128::from((bx * bx + by * by + bz * bz).unsigned_abs()))
        .isqrt();
        let lengths = i64::try_from(lengths).unwrap_or(i64::MAX);
        if lengths == 0 {
            return Self::IDENTITY;
        }
        let real = (lengths + ax * bx + ay * by + az * bz).max(0);
        if real == 0 && cross == [0, 0, 0] {
            let (axis, _) = from_unit.normalize_or(Vec3::X).any_orthonormal_pair();
            return Self::new(axis.x, axis.y, axis.z, Fixed::ZERO);
        }
        unit_from([
            i128::from(cross[0]),
            i128::from(cross[1]),
            i128::from(cross[2]),
            i128::from(real),
        ])
    }

    /// The rotation that points local +Z along `forward_unit` and local +Y
    /// as close to `up_unit` as that allows.
    ///
    /// When `forward` and `up` are parallel there is no preferred roll and
    /// one is chosen deterministically. A zero `forward` gives the identity.
    #[must_use]
    pub fn look_rotation(forward_unit: Vec3, up_unit: Vec3) -> Self {
        // Within about 2⁻¹² radians of parallel (either way) the cross
        // product is the inputs' rounding, not a direction. Tested on the
        // angle, which does not depend on how long `up` is: a short `up` is
        // as good a direction as a unit one, and a zero one is none.
        const PARALLEL: u32 = 166_886;
        let Some(forward) = forward_unit.normalize() else {
            return Self::IDENTITY;
        };
        let tilt = up_unit.angle_between(forward).to_bits();
        let degenerate = tilt < PARALLEL || tilt > Angle::HALF.to_bits() - PARALLEL;
        // The side and up axes come from exact cross products, so the frame
        // is orthonormal to the last place before it becomes a quaternion.
        let (left, up) = match up_unit.cross_unit(forward) {
            Some(left) if !degenerate => (
                left,
                forward
                    .cross_unit(left)
                    .unwrap_or_else(|| forward.cross(left)),
            ),
            _ => forward.any_orthonormal_pair(),
        };
        Self::from_mat3(&Mat3::from_cols(left, up, forward))
    }

    /// From a rotation vector: a rotation of `|v|` radians about `v`. The
    /// exponential map. A zero vector is the identity, with no special case.
    #[must_use]
    pub fn from_scaled_axis(rotation_vector: Vec3) -> Self {
        // Half the vector, from Q16 to Q30.
        let half = [
            i128::from(rotation_vector.x.to_bits()) << 13,
            i128::from(rotation_vector.y.to_bits()) << 13,
            i128::from(rotation_vector.z.to_bits()) << 13,
        ];
        unit_from(exp_half_q30(half).map(i128::from))
    }

    /// The real part non-negative, the vector part's Q32 length, and half
    /// the rotation angle as a Q64 fraction of a turn (in `[0, 2⁶²]`).
    fn half_angle(self) -> ([i64; 4], u128, u64) {
        let mut q = self.bounded();
        if q[3] < 0 {
            q = q.map(|component| -component);
        }
        let length = magnitude_q32(&[q[0] << 16, q[1] << 16, q[2] << 16]);
        #[expect(clippy::cast_sign_loss, reason = "made non-negative above")]
        let real = (q[3] as u128) << 16;
        (q, length, atan_quadrant_q64(length, real))
    }

    /// As a rotation vector: the axis scaled by the angle in radians, the
    /// short way round (length at most π). The logarithm map, and the
    /// inverse of [`Quat::from_scaled_axis`].
    #[must_use]
    pub fn to_scaled_axis(self) -> Vec3 {
        let (q, length, half_turns) = self.half_angle();
        if length == 0 {
            return Vec3::ZERO;
        }
        // θ = 2 · half_turns / 2⁶⁴ · 2π, at Q48.
        let angle = (u128::from(half_turns) * TAU_Q60) >> 75;
        #[expect(
            clippy::cast_possible_wrap,
            reason = "an angle at most π at Q48 and a length at most two at Q32"
        )]
        let (angle, length) = (angle as i128, (length << 16) as i128);
        // v · θ / |v|, the division taking Q16·Q48 / Q48 straight to Q16.
        let component =
            |v: i64| Fixed::from_bits(narrow(round_div_i128(i128::from(v) * angle, length)));
        Vec3::new(component(q[0]), component(q[1]), component(q[2]))
    }

    /// The unit axis and the angle about it, the short way round: the angle
    /// is in `[0, ½]` of a turn. The identity reports `(Vec3::X, ZERO)`.
    #[must_use]
    pub fn to_axis_angle(self) -> (Vec3, Angle) {
        let (q, length, half_turns) = self.half_angle();
        if length == 0 {
            return (Vec3::X, Angle::ZERO);
        }
        let axis = Vec3::new(
            Fixed::from_bits(q[0]),
            Fixed::from_bits(q[1]),
            Fixed::from_bits(q[2]),
        )
        .normalize_or(Vec3::X);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "half the angle is at most 2^62, so the whole is at most 2^31 units"
        )]
        let bits = ((half_turns + (1 << 30)) >> 31) as u32;
        (axis, Angle::from_bits(bits))
    }

    /// The rotation a matrix describes. The matrix should be a rotation
    /// (orthonormal, determinant +1); a slightly sheared one gives the
    /// nearest sensible answer, and the zero matrix the identity.
    #[must_use]
    pub fn from_mat3(m: &Mat3) -> Self {
        let element = |row: usize, col: usize| -> i128 {
            let column = m.cols[col];
            i128::from(
                match row {
                    0 => column.x,
                    1 => column.y,
                    _ => column.z,
                }
                .to_bits(),
            )
        };
        let (m00, m11, m22) = (element(0, 0), element(1, 1), element(2, 2));
        let (m01, m02) = (element(0, 1), element(0, 2));
        let (m10, m12) = (element(1, 0), element(1, 2));
        let (m20, m21) = (element(2, 0), element(2, 1));
        let one = i128::from(ONE);
        let trace = m00 + m11 + m22;
        // Each branch is the quaternion scaled by four times its own largest
        // component, so no root is needed before the shared normalisation —
        // and picking the largest keeps that scale away from zero.
        if trace > 0 {
            unit_from([m21 - m12, m02 - m20, m10 - m01, one + trace])
        } else if m00 >= m11 && m00 >= m22 {
            unit_from([one + m00 - m11 - m22, m01 + m10, m02 + m20, m21 - m12])
        } else if m11 >= m22 {
            unit_from([m01 + m10, one + m11 - m00 - m22, m12 + m21, m02 - m20])
        } else {
            unit_from([m02 + m20, m12 + m21, one + m22 - m00 - m11, m10 - m01])
        }
    }

    /// As a rotation matrix. Each element is computed from exact products
    /// and rounded once, and the matrix is the same rotation
    /// [`Quat::rotate`] applies.
    #[must_use]
    #[inline]
    pub fn to_mat3(self) -> Mat3 {
        let ([x, y, z, w], inverse) = self.rotation_terms();
        let inverse = i128::from(inverse);
        // Twice a Q32 product, divided by |q|², down to Q16. The components
        // are at most two units, so the products and their sums stay in 64
        // bits and only the last multiply is a wide one.
        let term = |product: i64| round_shift_by(i128::from(2 * product) * inverse, 48);
        let fixed = |value: i128| Fixed::from_bits(narrow(value));
        let one = i128::from(ONE);
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, xz, yz) = (x * y, x * z, y * z);
        let (wx, wy, wz) = (w * x, w * y, w * z);
        Mat3::from_cols(
            Vec3::new(
                fixed(one - term(yy + zz)),
                fixed(term(xy + wz)),
                fixed(term(xz - wy)),
            ),
            Vec3::new(
                fixed(term(xy - wz)),
                fixed(one - term(xx + zz)),
                fixed(term(yz + wx)),
            ),
            Vec3::new(
                fixed(term(xz + wy)),
                fixed(term(yz - wx)),
                fixed(one - term(xx + yy)),
            ),
        )
    }

    /// `v` rotated by this quaternion.
    ///
    /// Computed as `v + 2(w(u × v) + u × (u × v)) / |q|²` with every product
    /// kept at full width and one rounding per component at the end, so the
    /// result is within a raw unit of the exact rotation along the
    /// quaternion's direction and keeps `v`'s length. Saturates (and counts)
    /// only if the rotated vector itself leaves the representable range.
    #[must_use]
    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let (q, inverse) = self.rotation_terms();
        let ([qx, qy, qz, qw], inverse) = (q.map(i128::from), i128::from(inverse));
        let (vx, vy, vz) = (
            i128::from(v.x.to_bits()),
            i128::from(v.y.to_bits()),
            i128::from(v.z.to_bits()),
        );
        // t = u × v at Q32; the quaternion is at most two units, so with
        // any representable v this stays below 2⁸².
        let tx = qy * vz - qz * vy;
        let ty = qz * vx - qx * vz;
        let tz = qx * vy - qy * vx;
        // w·t + u × t at Q48, below 2¹⁰¹.
        let sx = qw * tx + (qy * tz - qz * ty);
        let sy = qw * ty + (qz * tx - qx * tz);
        let sz = qw * tz + (qx * ty - qy * tx);
        // Twice that at Q32 (fifteen bits down, not sixteen), times the
        // Q32 reciprocal of |q|², rounded from Q64 to Q16.
        let finish = |v: i128, s: i128| {
            Fixed::from_bits(narrow(
                v + round_shift_by(round_shift_by(s, 15) * inverse, 48),
            ))
        };
        Vec3::new(finish(vx, sx), finish(vy, sy), finish(vz, sz))
    }

    /// `v` rotated by the inverse of this quaternion: world to local.
    #[must_use]
    #[inline]
    pub fn inverse_rotate(self, v: Vec3) -> Vec3 {
        self.conjugate().rotate(v)
    }

    /// The conjugate: the vector part negated. For a unit quaternion, the
    /// inverse rotation — and exact.
    #[must_use]
    #[inline]
    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    /// The inverse rotation. Unit quaternions only, where it is the
    /// conjugate.
    #[must_use]
    #[inline]
    pub fn inverse(self) -> Self {
        self.conjugate()
    }

    /// The four-dimensional dot product: the cosine of half the angle
    /// between two rotations.
    #[must_use]
    #[inline]
    pub fn dot(self, other: Self) -> Fixed {
        let total = self.x.wide_mul(other.x)
            + self.y.wide_mul(other.y)
            + self.z.wide_mul(other.z)
            + self.w.wide_mul(other.w);
        total.saturating_narrow()
    }

    /// The squared length: one, for a rotation.
    #[must_use]
    #[inline]
    pub fn length_squared(self) -> Fixed {
        self.dot(self)
    }

    /// Scaled to unit length, each component rounded to nearest. A
    /// quaternion with no length at all becomes the identity. Works at any
    /// magnitude, from one raw unit to the top of the range.
    #[must_use]
    #[inline]
    pub fn normalize(self) -> Self {
        unit_from(self.raw().map(i128::from))
    }

    /// Whether this is unit length to within `tolerance` on the squared
    /// length. A freshly normalised quaternion passes with a tolerance of
    /// four raw units.
    #[must_use]
    pub fn is_normalized(self, tolerance: Fixed) -> bool {
        (self.length_squared() - Fixed::ONE).abs() <= tolerance
    }

    /// The same rotation with a non-negative real part: the canonical one of
    /// the two quaternions that describe it.
    #[must_use]
    #[inline]
    pub fn canonical(self) -> Self {
        if self.w < Fixed::ZERO { -self } else { self }
    }

    /// The components as a point on the unit sphere, with `1 / |q|` at Q32
    /// beside them: what an interpolation weights each end by so that a
    /// quaternion a hair long does not pull the blend towards itself.
    #[inline]
    fn direction_terms(self) -> ([i64; 4], i128) {
        let mut q = self.bounded();
        let mut norm: i64 = q.iter().map(|c| c * c).sum();
        if (norm - ONE_Q32).abs() > (1 << 22) {
            q = unit_from(q.map(i128::from)).raw();
            norm = q.iter().map(|c| c * c).sum();
        }
        // 1 / √(1 + ε) = 1 − ε/2 + 3ε²/8 − …, with |ε| ≤ 2⁻¹⁰.
        let excess = norm - ONE_Q32;
        let inverse = ONE_Q32 - excess / 2 + ((3 * excess * excess) >> 35);
        (q, i128::from(inverse))
    }

    /// The weighted sum of two quaternions as directions, made unit. The
    /// weights are at any common scale below 2³¹.
    #[inline]
    fn blend(self, to: Self, weigh: impl FnOnce([i64; 4], [i64; 4]) -> (i64, i64)) -> Self {
        let (a, scale_a) = self.direction_terms();
        let (b, scale_b) = to.direction_terms();
        let b = shortest(a, b);
        let (weight_a, weight_b) = weigh(a, b);
        let (weight_a, weight_b) = (
            i128::from(weight_a) * scale_a,
            i128::from(weight_b) * scale_b,
        );
        unit_from([0, 1, 2, 3].map(|i| i128::from(a[i]) * weight_a + i128::from(b[i]) * weight_b))
    }

    /// Normalised linear interpolation, the short way round, `t` clamped to
    /// `[0, 1]`. Exact at both ends.
    ///
    /// Follows the same arc as [`Quat::slerp`] at a speed that varies by a
    /// few per cent mid-way; indistinguishable for the small steps between
    /// simulation ticks, and several times cheaper.
    #[must_use]
    #[inline]
    pub fn nlerp(self, to: Self, t: Fixed) -> Self {
        if t <= Fixed::ZERO {
            return self;
        }
        if t >= Fixed::ONE {
            return to;
        }
        let t = t.to_bits();
        self.blend(to, |_, _| (ONE - t, t))
    }

    /// Spherical interpolation: constant angular speed along the short arc,
    /// `t` clamped to `[0, 1]`. Exact at both ends, and within 0.6 of a raw
    /// unit per component of the exact arc between them.
    ///
    /// When the two rotations are within about three and a half degrees of
    /// each other this *is* [`Quat::nlerp`]: the two differ there by a
    /// thirtieth of the result's last place.
    #[must_use]
    pub fn slerp(self, to: Self, t: Fixed) -> Self {
        if t <= Fixed::ZERO {
            return self;
        }
        if t >= Fixed::ONE {
            return to;
        }
        let t = t.to_bits();
        self.blend(to, |a, b| {
            let cosine: i64 = (0..4).map(|i| a[i] * b[i]).sum();
            // cos θ > 1 − 2⁻¹¹: θ below 1/32 radian between the quaternions.
            if cosine >= ONE_Q32 - (1 << 21) {
                return (ONE - t, t);
            }
            // θ/2 = atan2(|a − b|, |a + b|), which is well conditioned at
            // every angle where the arccosine of the dot product is not.
            let difference = [0, 1, 2, 3].map(|i| (a[i] - b[i]) << 16);
            let total = [0, 1, 2, 3].map(|i| (a[i] + b[i]) << 16);
            let half_turns = atan_quadrant_q64(magnitude_q32(&difference), magnitude_q32(&total));
            #[expect(
                clippy::cast_possible_truncation,
                reason = "half the angle is at most 2^61, so the whole is at most 2^30 units"
            )]
            let theta = ((half_turns + (1 << 30)) >> 31) as u32;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a fraction in [0, 1] of an angle of at most a quarter turn"
            )]
            let along = ((i64::from(theta) * t + (ONE >> 1)) >> 16) as u32;
            // Not divided by sin θ: the normalisation does that.
            (sin_cos_q30(theta - along).0, sin_cos_q30(along).0)
        })
    }

    /// Advanced by a world-space angular velocity (radians per second) held
    /// for `dt` seconds: `exp(ω·dt / 2) * self`, renormalised.
    ///
    /// The exponential map rather than the first-order `q + ½·ω·q·dt`, so a
    /// constant spin turns at exactly its rate at any step size instead of
    /// running slow as the step grows. The increment is carried at Q30 and
    /// the product rounded once, so length never drifts.
    ///
    /// **Not for accumulating slow turns.** Every step rounds the components
    /// to 2⁻¹⁶, so a rotation under about 0.1°/s at sixty steps a second
    /// does not move, and slow ones run at the wrong rate about the wrong
    /// axis (see the module notes for measurements). Integrate orientation
    /// state with [`crate::FineQuat::integrate`].
    #[must_use]
    pub fn integrate(self, angular_velocity: Vec3, dt: Fixed) -> Self {
        let Some(step) = half_step(angular_velocity, dt) else {
            return self;
        };
        unit_from(hamilton(step, self.bounded()))
    }

    /// [`Quat::integrate`] for an angular velocity given in the body's own
    /// frame: `self * exp(ω·dt / 2)`. The same limit on slow turns applies;
    /// see [`crate::FineQuat::integrate_local`].
    #[must_use]
    pub fn integrate_local(self, angular_velocity: Vec3, dt: Fixed) -> Self {
        let Some(step) = half_step(angular_velocity, dt) else {
            return self;
        };
        unit_from(hamilton(self.bounded(), step))
    }

    /// The angle of the rotation that takes `self` to `other`, the short way
    /// round: in `[0, ½]` of a turn.
    #[must_use]
    pub fn angle_to(self, other: Self) -> Angle {
        let relative = hamilton(conjugated(self.bounded()), other.bounded());
        #[expect(
            clippy::cast_possible_truncation,
            reason = "products of two bounded quaternions are below 2^37"
        )]
        let [x, y, z, w] = relative.map(|component| component as i64);
        let half_turns = atan_quadrant_q64(magnitude_q32(&[x, y, z]), u128::from(w.unsigned_abs()));
        #[expect(
            clippy::cast_possible_truncation,
            reason = "half the angle is at most 2^62, so the whole is at most 2^31 units"
        )]
        let bits = ((half_turns + (1 << 30)) >> 31) as u32;
        Angle::from_bits(bits)
    }

    /// The rotation vector that takes `self` to `target`, in the world
    /// frame: `target ≈ Quat::from_scaled_axis(v) * self`, the short way
    /// round. Divided by a time step it is the angular velocity that gets
    /// there in one step — the inverse of [`Quat::integrate`].
    #[must_use]
    pub fn scaled_axis_to(self, target: Self) -> Vec3 {
        unit_from(hamilton(target.bounded(), conjugated(self.bounded()))).to_scaled_axis()
    }

    /// Turned towards `target` by at most `max_angle`, never overshooting.
    ///
    /// The limit is read **unsigned**, as a count of units from zero to a
    /// full turn: a "negative" one such as `Angle::from_degrees(-1)` is
    /// nearly a full turn and arrives at once. [`Angle::approach`] and
    /// [`crate::FineQuat::rotate_towards`] read it signed and do not move;
    /// this one keeps the reading it was published with.
    ///
    /// **Not for slow turns**: the step is a blend rounded to 2⁻¹⁶ per
    /// component, so a limit under about 2 × 10⁻⁵ radians never moves and one
    /// under 10⁻⁴ arrives late. [`crate::FineQuat::rotate_towards`] steps by
    /// exactly the limit.
    #[must_use]
    pub fn rotate_towards(self, target: Self, max_angle: Angle) -> Self {
        let angle = self.angle_to(target);
        if angle.to_bits() <= max_angle.to_bits() {
            return target;
        }
        let t =
            Fixed::from_bits((i64::from(max_angle.to_bits()) << 16) / i64::from(angle.to_bits()));
        self.slerp(target, t)
    }

    /// Split into a twist about `unit_twist_axis` and the swing that is
    /// left: `(swing, twist)` with `self == swing * twist`.
    ///
    /// The twist is the part of the rotation that spins about the axis; the
    /// swing moves the axis itself. When the rotation is a half turn that
    /// reverses the axis there is no twist to speak of and it is the
    /// identity.
    #[must_use]
    pub fn swing_twist(self, unit_twist_axis: Vec3) -> (Self, Self) {
        let q = self.bounded();
        let axis = unit_components(unit_twist_axis);
        // The vector part projected on the axis, at Q32.
        let along = q[0] * axis[0] + q[1] * axis[1] + q[2] * axis[2];
        // The projection is axis·(v·axis) / |axis|²; scaling the real part
        // by |axis|² instead keeps it exact and allows an axis of any length.
        let axis_squared = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
        let twist = unit_from([
            i128::from(axis[0]) * i128::from(along),
            i128::from(axis[1]) * i128::from(along),
            i128::from(axis[2]) * i128::from(along),
            i128::from(q[3]) * i128::from(axis_squared),
        ]);
        let swing = unit_from(hamilton(q, conjugated(twist.raw())));
        (swing, twist)
    }
}

/// `b`, or `−b` if that is the one on `a`'s side of the sphere.
#[inline]
fn shortest(a: [i64; 4], b: [i64; 4]) -> [i64; 4] {
    let dot: i64 = (0..4).map(|i| a[i] * b[i]).sum();
    if dot < 0 { b.map(|c| -c) } else { b }
}

/// The conjugate of a raw component set.
#[inline]
const fn conjugated(q: [i64; 4]) -> [i64; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// `exp(ω·dt / 2)` at Q30, or `None` when the step is exactly zero.
fn half_step(angular_velocity: Vec3, dt: Fixed) -> Option<[i64; 4]> {
    let dt = i128::from(dt.to_bits());
    // ω·dt is Q32; half of it at Q30 is three bits down.
    let half = [
        round_shift_by(i128::from(angular_velocity.x.to_bits()) * dt, 3),
        round_shift_by(i128::from(angular_velocity.y.to_bits()) * dt, 3),
        round_shift_by(i128::from(angular_velocity.z.to_bits()) * dt, 3),
    ];
    if half == [0, 0, 0] {
        return None;
    }
    Some(exp_half_q30(half))
}

impl Mul for Quat {
    type Output = Self;
    /// Composition: `a * b` applies `b` first. The product is exact and the
    /// result is renormalised in the same rounding, so chains of products
    /// stay unit. Multiplying by the identity returns the other operand
    /// bit-for-bit, and by its negation (the same rotation) the other
    /// operand negated, so `(-a) * b == -(a * b)` holds for every pair.
    #[inline]
    fn mul(self, other: Self) -> Self {
        /// The identity's other quaternion, `(0, 0, 0, −1)`.
        const NEGATED_IDENTITY: Quat = Quat::new(
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::from_bits(-ONE),
        );
        if other == Self::IDENTITY {
            return self;
        }
        if self == Self::IDENTITY {
            return other;
        }
        if other == NEGATED_IDENTITY {
            return -self;
        }
        if self == NEGATED_IDENTITY {
            return -other;
        }
        unit_from(hamilton(self.bounded(), other.bounded()))
    }
}

impl MulAssign for Quat {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl Mul<Vec3> for Quat {
    type Output = Vec3;
    /// [`Quat::rotate`].
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        self.rotate(v)
    }
}

impl Neg for Quat {
    type Output = Self;
    /// The other quaternion for the same rotation.
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, -self.w)
    }
}
