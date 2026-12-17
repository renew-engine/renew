//! Inverse trigonometry, radians, and the high-precision kernels the
//! rotation types are built on.
//!
//! # Precision
//!
//! [`Angle::sin`] and [`Angle::cos`] read a table and are good to about one
//! unit in a [`Fixed`]'s last place. That is the right trade for a scalar
//! result and not enough for building a quaternion, whose error is then
//! multiplied by whatever it rotates. So the kernels here work at Q30 —
//! fourteen guard bits below a `Fixed` — and the callers round once.
//!
//! Everything is integer arithmetic: polynomial evaluation for sine and
//! cosine, shift-and-add rotation (CORDIC) for the arctangent. No table here
//! is read at a float-derived index and nothing consults the platform's maths
//! library, so every result is the same on every target.

use crate::numeric::round_shift_by;
use crate::scalar::{narrow, round_div_i128};
use crate::{Angle, Fixed, saturation};

/// One in Q30, the working precision of the sine and cosine kernels.
pub(crate) const ONE_Q30: i64 = 1 << 30;

/// Binary angle units in a quarter turn.
const QUARTER_BITS: u32 = 1 << 30;

/// π/2 in Q32: what a binary angle is multiplied by to become Q30 radians.
const HALF_PI_Q32: u64 = 6_746_518_852;

/// 2π in Q60.
const TAU_Q60: i128 = 7_244_019_458_077_122_842;

/// 2¹⁶ / 2π in Q48: raw [`Fixed`] radians to binary angle units.
const RADIANS_TO_BITS_Q48: i128 = 2_935_890_503_282_001_226;

/// atan(2⁻ⁱ) as a fraction of a turn, in Q64.
const ATAN_TURNS_Q64: [i64; 40] = [
    0x2000_0000_0000_0000,
    0x12e4_051d_9df3_0866,
    0x09fb_385b_5ee3_9e8e,
    0x0511_11d4_1ddd_9a1b,
    0x028b_0d43_0e58_9aed,
    0x0145_d7e1_5904_6278,
    0x00a2_f61e_5c28_262a,
    0x0051_7c55_11d4_42af,
    0x0028_be53_46d0_c337,
    0x0014_5f2e_bb30_ab38,
    0x000a_2f98_0091_ba7b,
    0x0005_17cc_14a8_0cb7,
    0x0002_8be6_0cdf_ec62,
    0x0001_45f3_06c1_72f2,
    0x0000_a2f9_836a_e911,
    0x0000_517c_c1b6_ba7c,
    0x0000_28be_60db_85fc,
    0x0000_145f_306d_c816,
    0x0000_0a2f_9836_e4ae,
    0x0000_0517_cc1b_726b,
    0x0000_028b_e60d_b938,
    0x0000_0145_f306_dc9c,
    0x0000_00a2_f983_6e4e,
    0x0000_0051_7cc1_b727,
    0x0000_0028_be60_db94,
    0x0000_0014_5f30_6dca,
    0x0000_000a_2f98_36e5,
    0x0000_0005_17cc_1b72,
    0x0000_0002_8be6_0db9,
    0x0000_0001_45f3_06dd,
    0x0000_0000_a2f9_836e,
    0x0000_0000_517c_c1b7,
    0x0000_0000_28be_60dc,
    0x0000_0000_145f_306e,
    0x0000_0000_0a2f_9837,
    0x0000_0000_0517_cc1b,
    0x0000_0000_028b_e60e,
    0x0000_0000_0145_f307,
    0x0000_0000_00a2_f983,
    0x0000_0000_0051_7cc2,
];

/// `(sin r / r, cos r)` in Q30, given `s = r²` in Q30 with `s ≤ 0.62`
/// (that is, `|r| ≤ π/4`).
///
/// Both are even functions, so they are polynomials in `r²` and need no
/// square root — which is what lets a rotation vector become a quaternion
/// without ever dividing by its own length. Eight Taylor terms each: the
/// ninth is below 2⁻⁵⁰ at the top of the range.
pub(crate) fn sinc_cos_q30(s: i64) -> (i64, i64) {
    const SINC_DIVISORS: [i64; 8] = [272, 210, 156, 110, 72, 42, 20, 6];
    const COS_DIVISORS: [i64; 8] = [240, 182, 132, 90, 56, 30, 12, 2];
    let step = |accumulated: i64, divisor: i64| {
        let product = (s * accumulated + (ONE_Q30 >> 1)) >> 30;
        ONE_Q30 - (product + divisor / 2) / divisor
    };
    let mut sinc = ONE_Q30;
    let mut cos = ONE_Q30;
    for (sinc_divisor, cos_divisor) in SINC_DIVISORS.into_iter().zip(COS_DIVISORS) {
        sinc = step(sinc, sinc_divisor);
        cos = step(cos, cos_divisor);
    }
    (sinc, cos)
}

/// `(sin r / r, cos r)` at Q62, given `s = r²` at Q62 with `s < 1`
/// (`|r| < 1`; the callers stay within `π/4`).
///
/// Both are series in `s`: `Σ (−s)ⁿ / (2n+1)!` and `Σ (−s)ⁿ / (2n)!`,
/// evaluated by Horner on coefficients stored at Q62, so each term costs one
/// widening multiply and no division. Only as many terms are taken as `s`
/// needs: the first one left out is below 2⁻⁶⁴ — a quarter of the last
/// place — so a small rotation (the usual integration step) takes four or
/// five terms and `s` near one takes eleven. The roundings of the steps and
/// of the coefficients add up to about one unit of 2⁻⁶² for `s ≤ 0.2`, and
/// under three at `s = π²/16`.
pub(crate) fn sinc_cos_q62(s: i128) -> (i128, i128) {
    /// 2⁶² / (2n + 1)!, rounded to nearest.
    const SINC: [i64; 11] = [
        4_611_686_018_427_387_904,
        768_614_336_404_564_651,
        38_430_716_820_228_233,
        915_017_067_148_291,
        12_708_570_377_060,
        115_532_457_973,
        740_592_679,
        3_526_632,
        12_966,
        38,
        0,
    ];
    /// 2⁶² / (2n)!, rounded to nearest.
    const COS: [i64; 11] = [
        4_611_686_018_427_387_904,
        2_305_843_009_213_693_952,
        192_153_584_101_141_163,
        6_405_119_470_038_039,
        114_377_133_393_536,
        1_270_857_037_706,
        9_627_704_831,
        52_899_477,
        220_414,
        720,
        2,
    ];
    debug_assert!((0..1 << 62).contains(&s), "s = r² must be in [0, 1)");
    let s = i64::try_from(s.clamp(0, (1 << 62) - 1)).unwrap_or(0);
    // s < 2^−e. The term after index `last` is s^(last+1) / (2·last + 2)!,
    // and each row is the smallest `e` for which that is below 2⁻⁶⁴.
    let e = s.leading_zeros().saturating_sub(2);
    let last = match e {
        30.. => 1,
        19.. => 2,
        13.. => 3,
        9.. => 4,
        6.. => 5,
        4 | 5 => 6,
        3 => 7,
        2 => 8,
        1 => 9,
        _ => 10,
    };
    // Every partial sum is positive and below 2⁶² + 1, and s below 2⁶², so
    // each product fits an i128 and each result an i64.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a product below 2^124 shifted down by 62"
    )]
    let times_s = |value: i64| ((i128::from(s) * i128::from(value) + (1 << 61)) >> 62) as i64;
    let (mut sinc, mut cos) = (SINC[last], COS[last]);
    for n in (0..last).rev() {
        sinc = SINC[n] - times_s(sinc);
        cos = COS[n] - times_s(cos);
    }
    (i128::from(sinc), i128::from(cos))
}

/// `(sin, cos)` of a binary angle, in Q30. Exact at the four axes, and exactly
/// symmetric between quadrants. Error below 2⁻²⁷.
pub(crate) fn sin_cos_q30(bits: u32) -> (i64, i64) {
    let quadrant = bits >> 30;
    let within = bits & (QUARTER_BITS - 1);
    // Fold the quarter turn onto its first half, where the series converges
    // fastest; the second half is the first with sine and cosine exchanged.
    let (folded, exchanged) = if within > QUARTER_BITS / 2 {
        (QUARTER_BITS - within, true)
    } else {
        (within, false)
    };
    // `folded` ≤ 2²⁹ and the constant is below 2³³, so the product fits.
    let radians = (u64::from(folded) * HALF_PI_Q32 + (1 << 31)) >> 32;
    #[expect(
        clippy::cast_possible_wrap,
        reason = "at most π/4 in Q30, which is below 2^30"
    )]
    let radians = radians as i64;
    let squared = (radians * radians + (ONE_Q30 >> 1)) >> 30;
    let (sinc, cos) = sinc_cos_q30(squared);
    let sin = (radians * sinc + (ONE_Q30 >> 1)) >> 30;
    let (sin, cos) = if exchanged { (cos, sin) } else { (sin, cos) };
    match quadrant {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// Q30 down to a [`Fixed`], rounding to nearest with ties away from zero.
#[inline]
pub(crate) fn q30_to_fixed(value: i64) -> Fixed {
    Fixed::from_bits(narrow(round_shift_by(i128::from(value), 14)))
}

/// The angle of the point `(x, y)` with both coordinates non-negative, as a
/// fraction of a turn in Q64: a value in `[0, 2⁶²]`, zero for the origin.
///
/// Exact on both axes and on the diagonal. Elsewhere the error is below
/// 2⁻³⁸ of a turn — sixty-four times finer than an [`Angle`]'s last place —
/// for any pair of magnitudes, because the pair is scaled to a common
/// sixty-one bits first and scaling does not change an angle.
pub(crate) fn atan_quadrant_q64(y: u128, x: u128) -> u64 {
    const EIGHTH: i64 = 1 << 61;
    const QUARTER: u64 = 1 << 62;
    if y == 0 {
        return 0;
    }
    if x == 0 {
        return QUARTER;
    }
    if x == y {
        return QUARTER / 2;
    }
    // Work in the first octant: the larger coordinate along x.
    let (major, minor, reflected) = if y > x { (y, x, true) } else { (x, y, false) };
    // Bring the larger to exactly 61 significant bits. The rotation below
    // grows a vector by at most 1.65 × √2, which keeps it inside an `i64`.
    let bits = 128 - major.leading_zeros();
    let (major, minor) = if bits > 61 {
        (major >> (bits - 61), minor >> (bits - 61))
    } else {
        (major << (61 - bits), minor << (61 - bits))
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "both were just scaled to at most 61 bits"
    )]
    let (mut px, mut py) = (major as i64, minor as i64);
    let mut turns: i64 = 0;
    for (index, step) in ATAN_TURNS_Q64.into_iter().enumerate() {
        if py == 0 {
            break;
        }
        let (dx, dy) = (py >> index, px >> index);
        // Rotate towards the axis: clockwise while above it, anticlockwise
        // while below. Which way is as good as a coin toss to a branch
        // predictor, so the sign is applied as a mask instead: `(v ^ m) - m`
        // is `v` when `m` is 0 and `-v` when it is -1.
        let below = py >> 63;
        px += (dx ^ below) - below;
        py -= (dy ^ below) - below;
        turns += (step ^ below) - below;
    }
    let octant = turns.clamp(0, EIGHTH).unsigned_abs();
    if reflected { QUARTER - octant } else { octant }
}

/// A Q64 fraction of a turn rounded to binary angle units (Q32).
#[inline]
pub(crate) const fn q64_to_bits(turns: u64) -> u32 {
    // At most 2⁶² in, so the rounding add cannot carry out.
    ((turns + (1 << 31)) >> 32) as u32
}

/// The first-quadrant angle of `(|x|, |y|)` placed in the quadrant the signs
/// name. Rounded before it is reflected, so the result is exactly
/// antisymmetric in `y` and exactly mirrored in `x`.
fn place_in_quadrant(first_quadrant: u32, y_negative: bool, x_negative: bool) -> Angle {
    let mirrored = if x_negative {
        (QUARTER_BITS * 2).wrapping_sub(first_quadrant)
    } else {
        first_quadrant
    };
    Angle::from_bits(if y_negative {
        mirrored.wrapping_neg()
    } else {
        mirrored
    })
}

/// `atan2` over raw magnitudes at any common scale.
pub(crate) fn atan2_raw(y: i128, x: i128) -> Angle {
    let first = q64_to_bits(atan_quadrant_q64(y.unsigned_abs(), x.unsigned_abs()));
    // The negative x axis is a half turn whichever way it is approached, so
    // a zero y never negates.
    place_in_quadrant(first, y < 0, x < 0)
}

impl Angle {
    /// Binary angle units in a full turn: 2³².
    pub const FULL_TURN_BITS: u64 = 1 << 32;

    /// The angle as a signed count of units in `(−2³¹, 2³¹]`: the shortest
    /// way round from zero, a half turn counting as positive.
    #[must_use]
    #[inline]
    pub const fn signed_bits(self) -> i64 {
        let bits = self.to_bits() as i64;
        if bits > 1 << 31 {
            bits - (1 << 32)
        } else {
            bits
        }
    }

    /// From a signed count of units, wrapping. The inverse of
    /// [`Angle::signed_bits`].
    #[must_use]
    #[inline]
    pub const fn from_signed_bits(bits: i64) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wrapping is the defined behaviour for angles past a turn"
        )]
        let wrapped = bits as u32;
        Self::from_bits(wrapped)
    }

    /// From radians, wrapping. Rounded to the nearest unit, which is ten
    /// thousand times finer than a [`Fixed`] radian's own last place.
    ///
    /// [`Fixed::PI`] is not exactly π (nothing representable is), so
    /// `from_radians(Fixed::PI)` lands 4 341 units short of [`Angle::HALF`].
    /// Write the half turn as [`Angle::HALF`].
    #[must_use]
    pub fn from_radians(radians: Fixed) -> Self {
        let scaled = i128::from(radians.to_bits()) * RADIANS_TO_BITS_Q48;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wrapping is the defined behaviour for angles past a turn"
        )]
        let bits = round_shift_by(scaled, 48) as u32;
        Self::from_bits(bits)
    }

    /// In radians, in `(−π, π]`, rounded to nearest.
    /// `from_radians(a.to_radians())` is within half a `Fixed` unit of `a`.
    #[must_use]
    #[inline]
    pub fn to_radians(self) -> Fixed {
        let scaled = i128::from(self.signed_bits()) * TAU_Q60;
        Fixed::from_bits(narrow(round_shift_by(scaled, 76)))
    }

    /// From degrees given as a [`Fixed`], wrapping. Whole degrees that
    /// divide a turn evenly are exact.
    #[must_use]
    pub fn from_degrees_fixed(degrees: Fixed) -> Self {
        // degrees / 360 turns: raw · 2³² / (360 · 2¹⁶) = raw · 2¹⁶ / 360.
        let scaled = round_div_i128(i128::from(degrees.to_bits()) << 16, 360);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wrapping is the defined behaviour for angles past a turn"
        )]
        let bits = scaled as u32;
        Self::from_bits(bits)
    }

    /// In degrees, in `(−180, 180]`, rounded to nearest.
    #[must_use]
    pub fn to_degrees(self) -> Fixed {
        // signed / 2³² turns · 360 at Q16: signed · 360 / 2¹⁶.
        Fixed::from_bits(narrow(round_shift_by(
            i128::from(self.signed_bits()) * 360,
            16,
        )))
    }

    /// The angle of the point `(x, y)`, counter-clockwise from +x.
    ///
    /// - **Exact on the axes and the diagonals**: `atan2(0, 1)` is
    ///   [`Angle::ZERO`], `atan2(1, 0)` is [`Angle::QUARTER`], `atan2(0, −1)`
    ///   is [`Angle::HALF`], and `atan2(1, 1)` is exactly an eighth of a turn.
    /// - `atan2(0, 0)` is [`Angle::ZERO`].
    /// - Elsewhere within one unit of the true angle (half a unit of
    ///   rounding plus 2⁻⁶ of a unit from the kernel), for any magnitudes.
    /// - Exactly antisymmetric: `atan2(−y, x) == −atan2(y, x)`.
    #[must_use]
    pub fn atan2(y: Fixed, x: Fixed) -> Self {
        atan2_raw(i128::from(y.to_bits()), i128::from(x.to_bits()))
    }

    /// The arcsine, in `[−¼, ¼]` of a turn. The argument is clamped to
    /// `[−1, 1]`. Exact at −1, 0 and 1; elsewhere within one unit of the
    /// true angle of the given `Fixed` value.
    #[must_use]
    pub fn asin(x: Fixed) -> Self {
        let (sine, cosine) = sine_and_cofunction(x);
        atan2_raw(sine, cosine)
    }

    /// The arccosine, in `[0, ½]` of a turn. The argument is clamped to
    /// `[−1, 1]`. Exact at −1, 0 and 1.
    #[must_use]
    pub fn acos(x: Fixed) -> Self {
        let (cosine, sine) = sine_and_cofunction(x);
        atan2_raw(sine, cosine)
    }

    /// The arctangent, in `(−¼, ¼)` of a turn.
    #[must_use]
    pub fn atan(x: Fixed) -> Self {
        Self::atan2(x, Fixed::ONE)
    }

    /// Sine and cosine together, rounded to nearest from the high-precision
    /// kernel: within 0.51 of a unit in the last place, where the tabulated
    /// [`Angle::sin_cos`] is within 1.04. Costs a polynomial instead of a
    /// table read.
    #[must_use]
    pub fn sin_cos_precise(self) -> (Fixed, Fixed) {
        let (sin, cos) = sin_cos_q30(self.to_bits());
        (q30_to_fixed(sin), q30_to_fixed(cos))
    }

    /// The tangent. Saturates (and is counted) at a quarter and three
    /// quarters of a turn, where it has no value.
    ///
    /// Within 0.5001 of a unit in the last place wherever `|cos| ≥ ½`. Closer
    /// to the poles it is the cotangent of the distance to the pole, carried
    /// at Q62: half a unit plus 2⁻⁵⁸ relative, right up to the last angle
    /// before a pole.
    #[must_use]
    pub fn tan(self) -> Fixed {
        // The tangent repeats every half turn; `towards` is the signed
        // distance to the pole at a quarter turn.
        let within = self.to_bits() & ((QUARTER_BITS << 1) - 1);
        let towards = i64::from(QUARTER_BITS) - i64::from(within);
        // A twelfth of a turn either side: where |cos| < ½.
        if towards.unsigned_abs() < u64::from(QUARTER_BITS) / 3 {
            if towards == 0 {
                // A quarter turn's sine is +1 and three quarters' −1.
                saturation::record();
                return if self.to_bits() < QUARTER_BITS << 1 {
                    Fixed::MAX
                } else {
                    Fixed::MIN
                };
            }
            // tan(¼ − d) = cot(d), with d at Q80 turns.
            let magnitude = cot_turns_q80(i128::from(towards.unsigned_abs()) << 48);
            return Fixed::from_bits(narrow(if towards < 0 { -magnitude } else { magnitude }));
        }
        let (sin, cos) = sin_cos_q30(self.to_bits());
        if cos == 0 {
            saturation::record();
            return if sin >= 0 { Fixed::MAX } else { Fixed::MIN };
        }
        Fixed::from_bits(narrow(round_div_i128(
            i128::from(sin) << 16,
            i128::from(cos),
        )))
    }

    /// The angle as a signed fraction of a turn in `(−0.5, 0.5]`, rounded to
    /// the scalar's resolution (so an angle a hair above −½ turn reads −0.5).
    #[must_use]
    #[inline]
    pub fn signed_turns(self) -> Fixed {
        Fixed::from_bits(narrow(round_shift_by(i128::from(self.signed_bits()), 16)))
    }

    /// Multiplied by a scalar, measured the short way round: the angle is
    /// read as a signed rotation in `(−½, ½]` of a turn, scaled, and wrapped.
    /// `QUARTER.scale(−2)` is a half turn; `THREE_QUARTERS.scale(½)` is an
    /// eighth of a turn *backwards*.
    #[must_use]
    #[inline]
    pub fn scale(self, k: Fixed) -> Self {
        let scaled = i128::from(self.signed_bits()) * i128::from(k.to_bits());
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wrapping is the defined behaviour for angles past a turn"
        )]
        let bits = round_shift_by(scaled, 16) as u32;
        Self::from_bits(bits)
    }

    /// Interpolated towards `to` the short way round, `t` clamped to
    /// `[0, 1]`. Exact at both ends. Two angles exactly opposite turn
    /// counter-clockwise.
    #[must_use]
    pub fn lerp_shortest(self, to: Self, t: Fixed) -> Self {
        let t = t.clamp(Fixed::ZERO, Fixed::ONE);
        if t == Fixed::ONE {
            return to;
        }
        self + (to - self).scale(t)
    }

    /// The unsigned size of the short way round to `other`, in `[0, ½]` turn.
    #[must_use]
    #[inline]
    pub fn distance(self, other: Self) -> Self {
        Self::from_signed_bits((other - self).signed_bits().abs())
    }

    /// Turned towards `target` the short way round by at most `max_delta`,
    /// never overshooting.
    ///
    /// The limit is read signed, like [`Fixed::approach`]'s: a negative one
    /// (anything past a half turn, such as `from_degrees(-1)`) is zero and
    /// leaves `self` where it is. A limit of a half turn always arrives.
    #[must_use]
    #[inline]
    pub fn approach(self, target: Self, max_delta: Self) -> Self {
        let delta = (target - self).signed_bits();
        let step = max_delta.signed_bits().max(0);
        if delta.abs() <= step {
            target
        } else if delta > 0 {
            self + Self::from_signed_bits(step)
        } else {
            self - Self::from_signed_bits(step)
        }
    }
}

/// A quarter turn at Q80 turns (2⁻⁸⁰ of a turn per unit).
const QUARTER_Q80: i128 = 1 << 78;

/// An angle of at most an eighth of a turn, given at Q80 turns, in radians
/// at Q126. 2π is carried as its Q46 value plus sixteen more bits, so the
/// result is good to 2⁻⁶⁵ relative, and the products stay below 2¹²⁶.
fn turns_q80_to_radians_q126(turns: i128) -> i128 {
    /// 2π · 2⁴⁶, truncated.
    const TAU_Q46: i128 = 442_139_859_501_777;
    /// The next sixteen bits of 2π · 2⁴⁶, rounded.
    const TAU_Q46_LOW: i128 = 33_898;
    turns * TAU_Q46 + round_shift_by(turns * TAU_Q46_LOW, 16)
}

/// `(sin r / r, cos r)` at Q62 for `r` in radians at Q126, `|r| ≤ π/4`.
fn sinc_cos_of_q126(radians: i128) -> (i128, i128) {
    let radians = round_shift_by(radians, 64);
    sinc_cos_q62(round_shift_by(radians * radians, 62))
}

/// `cot d · 2¹⁶`, rounded, for `d` a positive distance of at most an eighth
/// of a turn given at Q80 turns: the raw magnitude of a tangent next to its
/// pole. Not narrowed (a tiny distance gives a value beyond the range).
///
/// `cot d = (cos d / sinc d) / d`, with the ratio at Q62 and `d` divided at
/// its full Q126 width, so a result of any size is good to about 2⁻⁵⁸
/// relative before the final rounding.
fn cot_turns_q80(distance: i128) -> i128 {
    let radians = turns_q80_to_radians_q126(distance);
    let (sinc, cos) = sinc_cos_of_q126(radians);
    let ratio = round_div_i128(cos << 62, sinc);
    // ratio·2¹⁶ / d = ratio·2⁶⁴ / (d at Q126 / 2¹⁶). A distance of one unit
    // is still 2³² there, so the divisor is never zero.
    round_div_i128(ratio << 64, round_shift_by(radians, 16))
}

/// The tangent of an angle given at Q80 turns (any value; the tangent
/// repeats every half turn), rounded to a [`Fixed`]. Saturates (and is
/// counted) at a pole and where the value is beyond the range.
fn tan_turns_q80(turns: i128) -> Fixed {
    const HALF: i128 = QUARTER_Q80 << 1;
    let within = turns.rem_euclid(HALF);
    // Signed distance from the nearest zero of the tangent, in [−¼, ¼).
    let centred = if within >= QUARTER_Q80 {
        within - HALF
    } else {
        within
    };
    let magnitude = if centred.abs() <= QUARTER_Q80 >> 1 {
        // tan r = r·sinc r / cos r, |r| ≤ π/4: one rounded quotient.
        let radians = turns_q80_to_radians_q126(centred.abs());
        let (sinc, cos) = sinc_cos_of_q126(radians);
        round_div_i128(round_shift_by(radians, 64) * sinc, cos << 46)
    } else {
        // tan(±¼ ∓ d) = ±cot d, d the distance to the pole.
        let distance = QUARTER_Q80 - centred.abs();
        if distance == 0 {
            // The quarter turn's sine is +1, the three quarters' −1.
            saturation::record();
            return if turns.rem_euclid(HALF << 1) < HALF {
                Fixed::MAX
            } else {
                Fixed::MIN
            };
        }
        cot_turns_q80(distance)
    };
    Fixed::from_bits(narrow(if centred < 0 { -magnitude } else { magnitude }))
}

/// For `x` clamped to `[−1, 1]`: `(x, √(1 − x²))` at a common Q48 scale,
/// the pair an arcsine or arccosine hands to the arctangent.
///
/// The root is taken of `(1 − x)(1 + x)`, an exact integer product, shifted
/// up sixty-four bits first — so it carries forty-eight fractional bits, and
/// an argument one step from ±1 still has a cofunction good to 2⁻⁴⁰ relative.
fn sine_and_cofunction(x: Fixed) -> (i128, i128) {
    const ONE: i128 = 1 << 16;
    let raw = i128::from(x.to_bits()).clamp(-ONE, ONE);
    #[expect(
        clippy::cast_sign_loss,
        reason = "both factors are non-negative after the clamp"
    )]
    let product = ((ONE - raw) * (ONE + raw)) as u128;
    #[expect(
        clippy::cast_possible_wrap,
        reason = "the root of a value below 2^98 is below 2^49"
    )]
    let cofunction = (product << 64).isqrt() as i128;
    (raw << 32, cofunction)
}

impl Fixed {
    /// The sine of an angle in radians, rounded to nearest. For an angle
    /// that is already an [`Angle`], use that type's own sine: it skips the
    /// conversion and wraps exactly.
    #[must_use]
    pub fn sin(self) -> Self {
        self.sin_cos().0
    }

    /// The cosine of an angle in radians, rounded to nearest.
    #[must_use]
    pub fn cos(self) -> Self {
        self.sin_cos().1
    }

    /// Sine and cosine of an angle in radians, each within 0.51 of a unit in
    /// the last place of the true value for the given `Fixed`.
    #[must_use]
    pub fn sin_cos(self) -> (Self, Self) {
        Angle::from_radians(self).sin_cos_precise()
    }

    /// The tangent of an angle in radians: within half a unit in the last
    /// place plus 2⁻⁵⁸ relative of the true tangent of the given `Fixed`, at
    /// every angle, the last ones before a pole included. Saturates (and is
    /// counted) where the tangent is beyond the range.
    ///
    /// The angle is reduced to a fraction of a turn at Q80 — not through an
    /// [`Angle`], whose 2⁻³² turn would put up to 7 × 10⁻¹⁰ radians of error
    /// into the distance to a pole — and the tangent, or next to a pole the
    /// cotangent of the distance to it, is taken at Q62.
    #[must_use]
    pub fn tan(self) -> Self {
        /// 2⁶⁴ / 2π, truncated: raw radians times this are Q80 turns.
        const RADIANS_TO_TURNS_HIGH: i128 = 2_935_890_503_282_001_226;
        /// The fraction 2⁶⁴ / 2π leaves after the truncation, at Q62.
        const RADIANS_TO_TURNS_LOW: i128 = 2_288_520_740_914_548_188;
        let raw = i128::from(self.to_bits());
        // Below 2¹²⁵ in magnitude, and good to a unit at Q80 whatever the
        // argument.
        let turns = raw * RADIANS_TO_TURNS_HIGH + round_shift_by(raw * RADIANS_TO_TURNS_LOW, 62);
        tan_turns_q80(turns)
    }

    /// The arctangent of `self / x`, in radians in `(−π, π]`.
    #[must_use]
    pub fn atan2(self, x: Self) -> Self {
        Angle::atan2(self, x).to_radians()
    }

    /// The arcsine in radians, argument clamped to `[−1, 1]`.
    #[must_use]
    pub fn asin(self) -> Self {
        Angle::asin(self).to_radians()
    }

    /// The arccosine in radians, argument clamped to `[−1, 1]`.
    #[must_use]
    pub fn acos(self) -> Self {
        Angle::acos(self).to_radians()
    }
}

#[cfg(test)]
mod tests {
    use super::{QUARTER_Q80, tan_turns_q80};
    use crate::{Fixed, saturations};

    /// Exactly at a pole the tangent has no value: it saturates towards the
    /// side the sine is on (+ at a quarter turn, − at three quarters, and the
    /// same a whole turn later) and is counted.
    #[test]
    fn tangent_at_a_pole_saturates_and_is_counted() {
        let before = saturations().0;
        assert_eq!(tan_turns_q80(QUARTER_Q80), Fixed::MAX);
        assert_eq!(tan_turns_q80(3 * QUARTER_Q80), Fixed::MIN);
        assert_eq!(tan_turns_q80(5 * QUARTER_Q80), Fixed::MAX);
        assert_eq!(tan_turns_q80(-QUARTER_Q80), Fixed::MIN);
        assert_eq!(saturations().0 - before, 4);
        // An eighth of a turn either side is ±1, exactly, and not counted.
        assert_eq!(tan_turns_q80(QUARTER_Q80 / 2), Fixed::ONE);
        assert_eq!(tan_turns_q80(-QUARTER_Q80 / 2), -Fixed::ONE);
        assert_eq!(saturations().0 - before, 4);
    }
}
