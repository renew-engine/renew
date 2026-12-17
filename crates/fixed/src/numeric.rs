//! Scalar helpers beyond the four operators: constants, rounding,
//! interpolation, and the exponential family.
//!
//! Everything here is integer arithmetic. The transcendental functions work at
//! Q62 internally — forty-six guard bits below a [`Fixed`]'s last place — and
//! round once on the way out, so their error is the final rounding and very
//! little else. The bounds are stated on each function.

use core::iter::Sum;
use core::ops::{AddAssign, DivAssign, MulAssign, SubAssign};

use crate::scalar::{narrow, round_div, round_div_i128};
use crate::{Fixed, saturation};

/// Fractional bits of a [`Fixed`].
const FRAC_BITS: u32 = 16;
/// One, as a raw [`Fixed`] pattern.
const ONE_RAW: i64 = 1 << FRAC_BITS;
/// The fractional bits of a raw pattern.
const FRAC_MASK: i64 = ONE_RAW - 1;

/// One in Q62, the working precision of the exponential family.
const ONE_Q62: i128 = 1 << 62;
/// ln 2 in Q62.
const LN2_Q62: i128 = 3_196_577_161_300_663_915;
/// √2 in Q62, where the logarithm folds its mantissa.
const SQRT2_Q62: i128 = 6_521_908_912_666_391_106;

impl Fixed {
    /// One half.
    pub const HALF: Self = Self::from_bits(ONE_RAW / 2);
    /// Two.
    pub const TWO: Self = Self::from_bits(ONE_RAW * 2);
    /// π, rounded to the nearest representable value (3.14158630…; the true
    /// value is 0.42 of a unit above it).
    pub const PI: Self = Self::from_bits(205_887);
    /// 2π, rounded to nearest.
    pub const TAU: Self = Self::from_bits(411_775);
    /// π/2, rounded to nearest.
    pub const HALF_PI: Self = Self::from_bits(102_944);
    /// Euler's number, rounded to nearest.
    pub const E: Self = Self::from_bits(178_145);
    /// ln 2, rounded to nearest.
    pub const LN_2: Self = Self::from_bits(45_426);

    /// From thousandths: `from_milli(1500)` is 1.5, `from_milli(-250)` is
    /// −0.25. Rounds to nearest, ties away from zero.
    #[must_use]
    #[inline]
    pub const fn from_milli(thousandths: i32) -> Self {
        Self::from_bits(round_div((thousandths as i64) << FRAC_BITS, 1000))
    }

    /// Linear interpolation towards `to`, with `t` clamped to `[0, 1]`.
    /// Exact at both ends.
    #[must_use]
    #[inline]
    pub fn lerp(self, to: Self, t: Self) -> Self {
        self.lerp_unclamped(to, t.clamp(Self::ZERO, Self::ONE))
    }

    /// Linear interpolation that extrapolates when `t` is outside `[0, 1]`.
    /// Exact at `t = 0` and `t = 1` across the whole range: the difference is
    /// taken at full width, so ends far apart do not saturate it.
    #[must_use]
    #[inline]
    pub fn lerp_unclamped(self, to: Self, t: Self) -> Self {
        if t == Self::ONE {
            return to;
        }
        let span = i128::from(to.to_bits()) - i128::from(self.to_bits());
        Self::from_bits(narrow(
            i128::from(self.to_bits()) + round_shift_by(span * i128::from(t.to_bits()), FRAC_BITS),
        ))
    }

    /// Where `self` sits between `from` and `to`, as a fraction: the inverse
    /// of [`Fixed::lerp_unclamped`]. Zero when the two ends coincide.
    #[must_use]
    #[inline]
    pub fn inverse_lerp(self, from: Self, to: Self) -> Self {
        (self - from).checked_div(to - from).unwrap_or(Self::ZERO)
    }

    /// The largest whole number not above `self`, as a `Fixed`.
    #[must_use]
    #[inline]
    pub const fn floor(self) -> Self {
        Self::from_bits(self.to_bits() & !FRAC_MASK)
    }

    /// The smallest whole number not below `self`. Saturates at the top of
    /// the range.
    #[must_use]
    #[inline]
    pub fn ceil(self) -> Self {
        let floor = self.floor();
        if floor == self {
            self
        } else {
            floor + Self::ONE
        }
    }

    /// The nearest whole number, ties away from zero. Saturates at the ends
    /// of the range.
    #[must_use]
    #[inline]
    pub fn round(self) -> Self {
        let bits = i128::from(self.to_bits());
        let magnitude = (bits.abs() + i128::from(ONE_RAW / 2)) & !i128::from(FRAC_MASK);
        Self::from_bits(narrow(if bits < 0 { -magnitude } else { magnitude }))
    }

    /// The nearest whole number as an integer, ties away from zero.
    #[must_use]
    #[inline]
    pub const fn round_int(self) -> i64 {
        // In 128 bits, so the bottom of the range has a magnitude to round.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a 64-bit value divided by 65536 fits 64 bits"
        )]
        let rounded = round_div_i128(self.to_bits() as i128, ONE_RAW as i128) as i64;
        rounded
    }

    /// The whole part rounded toward positive infinity, as an integer.
    #[must_use]
    #[inline]
    pub const fn ceil_int(self) -> i64 {
        let floor = self.to_bits().div_euclid(ONE_RAW);
        if self.to_bits() & FRAC_MASK == 0 {
            floor
        } else {
            floor + 1
        }
    }

    /// The remainder after dividing by `modulus`, always in `[0, |modulus|)`.
    /// Exact. A zero modulus has no remainder and answers zero.
    #[must_use]
    #[inline]
    pub const fn rem_euclid(self, modulus: Self) -> Self {
        match self.to_bits().checked_rem_euclid(modulus.to_bits()) {
            Some(remainder) => Self::from_bits(remainder),
            None => Self::ZERO,
        }
    }

    /// `1 / self`, rounded to nearest. The reciprocal of zero saturates to
    /// [`Fixed::MAX`] and is counted.
    #[must_use]
    #[inline]
    pub fn recip(self) -> Self {
        if self == Self::ZERO {
            saturation::record();
            return Self::MAX;
        }
        Self::ONE.saturating_div(self)
    }

    /// `self * numerator / denominator` with a full-width intermediate, so
    /// the product cannot overflow and is rounded only once. A zero
    /// denominator saturates by the sign of the product (zero stays zero).
    #[must_use]
    #[inline]
    pub fn mul_div(self, numerator: Self, denominator: Self) -> Self {
        let product = i128::from(self.to_bits()) * i128::from(numerator.to_bits());
        if denominator == Self::ZERO {
            if product == 0 {
                return Self::ZERO;
            }
            saturation::record();
            return if product > 0 { Self::MAX } else { Self::MIN };
        }
        Self::from_bits(narrow(round_div_i128(
            product,
            i128::from(denominator.to_bits()),
        )))
    }

    /// `self / divisor`, or `fallback` when the divisor is zero or the
    /// quotient does not fit. Rounds like the `/` operator and never panics:
    /// the form for a divisor that comes from data.
    #[must_use]
    #[inline]
    pub fn div_or(self, divisor: Self, fallback: Self) -> Self {
        if divisor == Self::ZERO {
            return fallback;
        }
        // Below 2^47 the quotient always fits, and the operator's fast path
        // applies.
        if self.to_bits().unsigned_abs() < (1 << 47) {
            return self.saturating_div(divisor);
        }
        self.checked_div(divisor).unwrap_or(fallback)
    }

    /// `self / divisor`, or zero when the divisor is zero. Saturates (and
    /// counts) when the quotient does not fit.
    #[must_use]
    #[inline]
    pub fn div_or_zero(self, divisor: Self) -> Self {
        if divisor == Self::ZERO {
            Self::ZERO
        } else {
            self.saturating_div(divisor)
        }
    }

    /// The square root, floored; zero for a negative value. The form for a
    /// discriminant or a squared distance that rounding may have pushed a
    /// hair below zero.
    #[must_use]
    #[inline]
    pub fn sqrt_or_zero(self) -> Self {
        self.checked_sqrt().unwrap_or(Self::ZERO)
    }

    /// Mapped linearly from the range `from_low..from_high` to
    /// `to_low..to_high`, extrapolating outside it. A source range with no
    /// width maps everything to `to_low`.
    #[must_use]
    pub fn remap(self, from_low: Self, from_high: Self, to_low: Self, to_high: Self) -> Self {
        let span = from_high - from_low;
        if span == Self::ZERO {
            return to_low;
        }
        to_low + (self - from_low).mul_div(to_high - to_low, span)
    }

    /// Wrapped into `[low, high)`. Exact. The bounds may be given in either
    /// order (the range is always from the smaller to the larger); a range
    /// with no width answers `low`.
    #[must_use]
    #[inline]
    pub fn wrap(self, low: Self, high: Self) -> Self {
        let (low, high) = (low.min(high), low.max(high));
        low + (self - low).rem_euclid(high - low)
    }

    /// A triangle wave: `self` folded back and forth across `[0, length]`.
    /// Exact. A non-positive length answers zero.
    #[must_use]
    pub fn ping_pong(self, length: Self) -> Self {
        if length <= Self::ZERO {
            return Self::ZERO;
        }
        let folded = self.rem_euclid(length + length);
        if folded > length {
            length + length - folded
        } else {
            folded
        }
    }

    /// Exponential smoothing that does not depend on the step size: `self`
    /// moved towards `target` so that the remaining distance shrinks by
    /// `e^(−rate·dt)`. `rate` is in 1/seconds — the reciprocal of the time
    /// to close 63% of the gap. The decay factor is carried at Q62 and the
    /// result rounded once, so it is within a raw unit of the closed form at
    /// any distance, and two half-steps land where one whole step does to
    /// a raw unit or two. A negative rate or step is zero (no movement).
    #[must_use]
    pub fn damp(self, target: Self, rate: Self, dt: Self) -> Self {
        // rate·dt exactly at Q32; beyond 64 the factor is below 2⁻⁹² anyway.
        let decay = (i128::from(rate.max(Self::ZERO).to_bits())
            * i128::from(dt.max(Self::ZERO).to_bits()))
        .min(64 << 32);
        let remaining = exp_neg_q62(-(decay << 30));
        let offset = i128::from(self.to_bits()) - i128::from(target.to_bits());
        Self::from_bits(narrow(
            i128::from(target.to_bits()) + round_shift_by(offset * remaining, 62),
        ))
    }

    /// A critically damped spring towards `target`: the smooth follow used
    /// for cameras and steering. Returns the new `(value, velocity)`.
    ///
    /// `smooth_time` is roughly the time to reach the target. This is the
    /// exact solution of the spring over `dt`, not an integration step, so it
    /// is stable at any step size and never overshoots from rest. A
    /// non-positive `smooth_time` snaps to the target.
    #[must_use]
    pub fn smooth_damp(
        self,
        target: Self,
        velocity: Self,
        smooth_time: Self,
        dt: Self,
    ) -> (Self, Self) {
        if smooth_time <= Self::ZERO {
            return (target, Self::ZERO);
        }
        let dt = dt.max(Self::ZERO);
        // x(t) = (x₀ + (v₀ + ω·x₀)·t)·e^(−ω·t), with ω = 2 / smooth_time.
        let omega = Self::TWO.div_or(smooth_time, Self::MAX);
        let offset = self - target;
        let decay = (-(omega * dt)).exp();
        let drift = (velocity + omega * offset) * dt;
        (
            target + (offset + drift) * decay,
            (velocity - omega * drift) * decay,
        )
    }

    /// `Σ a·b` over the given pairs, with the products summed at full width
    /// and the total rounded once.
    ///
    /// Tighter than writing the sum with operators — which rounds every
    /// product, so three terms can be a unit and a half out where this is
    /// half a unit — and cheaper, because there is one rounding and one
    /// range check instead of one per term. The kernel a dot product, a
    /// matrix row or a constraint's Jacobian row is made of. Saturates, and
    /// counts once, if the total does not fit.
    #[inline]
    #[must_use]
    pub fn sum_of_products<const N: usize>(pairs: [(Self, Self); N]) -> Self {
        let mut total: i128 = 0;
        for (left, right) in pairs {
            total = total.saturating_add(i128::from(left.to_bits()) * i128::from(right.to_bits()));
        }
        Self::from_bits(narrow(round_shift_by(total, FRAC_BITS)))
    }

    /// Moved towards `target` by at most `max_delta`, never overshooting.
    /// A negative `max_delta` is treated as zero.
    #[must_use]
    #[inline]
    pub fn approach(self, target: Self, max_delta: Self) -> Self {
        let step = i128::from(max_delta.to_bits().max(0));
        let delta = i128::from(target.to_bits()) - i128::from(self.to_bits());
        if delta.abs() <= step {
            target
        } else if delta > 0 {
            Self::from_bits(narrow(i128::from(self.to_bits()) + step))
        } else {
            Self::from_bits(narrow(i128::from(self.to_bits()) - step))
        }
    }

    /// Hermite smoothing: 0 at or below `edge0`, 1 at or above `edge1`, and
    /// `3t² − 2t³` between. Works with the edges reversed; coincident edges
    /// make a step at that value.
    #[must_use]
    pub fn smoothstep(edge0: Self, edge1: Self, x: Self) -> Self {
        let Some(t) = (x - edge0).checked_div(edge1 - edge0) else {
            return if x < edge0 { Self::ZERO } else { Self::ONE };
        };
        let t = t.clamp(Self::ZERO, Self::ONE);
        t * t * (Self::from_int(3) - Self::TWO * t)
    }

    /// `self * self`, rounded like any product.
    #[must_use]
    #[inline]
    pub fn squared(self) -> Self {
        self.saturating_mul(self)
    }

    /// eˣ. Saturates to [`Fixed::MAX`] above about 32.58 (counted) and is
    /// zero below about −11.8.
    ///
    /// Range-reduced to `|r| ≤ ln2 / 2` and summed in Q62. The error is half
    /// a unit in the last place plus about 2⁻⁵⁸ relative: within 0.51 of a
    /// unit up to x = 26, then growing with the result to about 6.5 units
    /// at the top of the range (x above 32, results above 8 × 10¹³).
    #[must_use]
    pub fn exp(self) -> Self {
        exp_q62(i128::from(self.to_bits()) << (62 - FRAC_BITS))
    }

    /// The natural logarithm, rounded to nearest (error below 0.51 of a unit
    /// in the last place). Zero and negative values have none: they saturate
    /// to [`Fixed::MIN`] and are counted. See [`Fixed::checked_ln`].
    #[must_use]
    pub fn ln(self) -> Self {
        self.checked_ln().unwrap_or_else(|| {
            saturation::record();
            Self::MIN
        })
    }

    /// The natural logarithm, or `None` for zero and negative values.
    #[must_use]
    pub fn checked_ln(self) -> Option<Self> {
        let value = ln_q62(self.to_bits())?;
        Some(Self::from_bits(narrow(round_shift_by(
            value,
            62 - FRAC_BITS,
        ))))
    }

    /// The base-2 logarithm, rounded to nearest. Saturates like [`Fixed::ln`].
    #[must_use]
    pub fn log2(self) -> Self {
        let Some(value) = ln_q62(self.to_bits()) else {
            saturation::record();
            return Self::MIN;
        };
        // ln x / ln 2, with the quotient taken straight to Q16.
        Self::from_bits(narrow(round_div_i128(value << FRAC_BITS, LN2_Q62)))
    }

    /// `self` raised to a fractional power: `e^(exponent · ln self)`, carried
    /// at Q62 between the two so the exponent's rounding is not amplified.
    /// Within about half a unit in the last place for results below 10¹⁶
    /// raw (1.5 × 10¹¹); above that the `exp` error grows with the result,
    /// to tens of units near the top of the range. A whole exponent goes to
    /// [`Fixed::powi`], which is exact where the power is representable.
    ///
    /// - anything to the power zero is one;
    /// - zero to a positive power is zero, to a negative power saturates;
    /// - a negative base has a real power only for a whole exponent, which is
    ///   computed by [`Fixed::powi`]; with a fractional exponent it answers
    ///   zero.
    #[must_use]
    pub fn pow(self, exponent: Self) -> Self {
        if exponent == Self::ZERO {
            return Self::ONE;
        }
        if exponent.fract() == Self::ZERO
            && let Ok(whole) = i32::try_from(exponent.trunc_int())
        {
            return self.powi(whole);
        }
        if self == Self::ZERO {
            if exponent > Self::ZERO {
                return Self::ZERO;
            }
            saturation::record();
            return Self::MAX;
        }
        let Some(log) = ln_q62(self.to_bits()) else {
            return Self::ZERO;
        };
        // |log| < 2^68 and |exponent| < 2^63 raw would overflow a 128-bit
        // product, so the exponent is bounded first: beyond ±2^30 the result
        // is already saturated or zero for every base but one.
        let bounded = i128::from(exponent.to_bits()).clamp(-(1 << 46), 1 << 46);
        exp_q62(round_shift_by(log.saturating_mul(bounded), FRAC_BITS))
    }

    /// `self` raised to a whole power.
    ///
    /// **Correctly rounded** (to nearest, ties away from zero) whenever the
    /// raw base to the power `|exponent|` fits 126 bits — every square, every
    /// cube of a value below 2²⁶ units, and so on — and, for a negative
    /// exponent, `|exponent| ≤ 6`: the exact integer power is formed and
    /// rounded once, which costs a few multiplies. Otherwise by repeated
    /// squaring on a 64-bit mantissa with its own exponent, so no
    /// intermediate power underflows or overflows the sixteen fractional
    /// bits, and a negative power is the reciprocal taken at that precision
    /// before the one rounding to a `Fixed`: exact whenever the true power is
    /// representable and its mantissa fits 64 bits, and otherwise the final
    /// rounding plus about `|exponent| · 2⁻⁶³` relative — under one unit in
    /// the last place for every result below 2⁴⁷ raw with `|exponent|` up to
    /// 2¹⁶.
    ///
    /// Anything to the power zero is one (zero included). Zero to a negative
    /// power, and results beyond the range, saturate and are counted; results
    /// below half a raw unit are zero. A negative base gives a negative
    /// result for an odd exponent.
    #[must_use]
    pub fn powi(self, exponent: i32) -> Self {
        if exponent == 0 {
            return Self::ONE;
        }
        if self == Self::ZERO {
            if exponent > 0 {
                return Self::ZERO;
            }
            saturation::record();
            return Self::MAX;
        }
        match exponent {
            1 => return self,
            // One rounded product, one rounded quotient: already exact.
            2 => return self * self,
            -1 => return self.recip(),
            _ => {}
        }
        if let Some(exact) = exact_power(self.to_bits(), exponent) {
            return Self::from_bits(narrow(exact));
        }
        let negative = self < Self::ZERO && exponent & 1 == 1;
        let mut remaining = exponent.unsigned_abs();
        let mut base = Soft::from_raw(self.to_bits().unsigned_abs());
        let mut result = Soft::ONE;
        while remaining != 0 {
            if remaining & 1 == 1 {
                result = result.mul(base);
            }
            remaining >>= 1;
            if remaining != 0 {
                base = base.mul(base);
            }
        }
        if exponent < 0 {
            result = result.recip();
        }
        let Some(magnitude) = result.to_raw() else {
            saturation::record();
            return if negative { Self::MIN } else { Self::MAX };
        };
        Self::from_bits(narrow(if negative { -magnitude } else { magnitude }))
    }
}

/// `(raw / 2¹⁶)^exponent` as a raw Q16 value, rounded once to nearest with
/// ties away from zero, when the power can be formed exactly in integers:
/// `|raw|^|exponent|` below 2¹²⁶ and, for a negative exponent,
/// `|exponent| ≤ 6` (so that the dividend `2^(16·(|exponent| + 1))` fits a
/// `u128`). `None` otherwise. The result may lie beyond the `i64` range; the
/// caller saturates. `raw` is non-zero.
fn exact_power(raw: i64, exponent: i32) -> Option<i128> {
    let count = exponent.unsigned_abs();
    let magnitude = raw.unsigned_abs();
    let bits = 64 - magnitude.leading_zeros();
    if u64::from(bits) * u64::from(count) > 126 || (exponent < 0 && count > 6) {
        return None;
    }
    // |raw|^count by squaring. Every partial product is a power of |raw| no
    // higher than `count`, so below 2¹²⁶ by the test above.
    let mut power: u128 = 1;
    let mut base = u128::from(magnitude);
    let mut remaining = count;
    loop {
        if remaining & 1 == 1 {
            power *= base;
        }
        remaining >>= 1;
        if remaining == 0 {
            break;
        }
        base *= base;
    }
    let rounded = if exponent > 0 {
        // power / 2^(16·(count − 1)): a value below 2¹²⁶ shifted 128 or more
        // places down is below a quarter, which rounds to zero.
        let shift = 16 * (count - 1);
        match shift {
            0 => power,
            1..=127 => (power + (1 << (shift - 1))) >> shift,
            _ => 0,
        }
    } else {
        // 2^(16·(count + 1)) / power, at most 2¹¹² over at least one.
        let dividend = 1u128 << (16 * (count + 1));
        (dividend + power / 2) / power
    };
    let rounded = i128::try_from(rounded).ok()?;
    Some(if raw < 0 && count & 1 == 1 {
        -rounded
    } else {
        rounded
    })
}

/// A positive number `mantissa · 2^exponent` with the mantissa normalised to
/// `[2⁶³, 2⁶⁴)`: the working form of [`Fixed::powi`]. Products of two
/// mantissas fit a `u128` exactly and are rounded once back to 64 bits.
#[derive(Clone, Copy)]
struct Soft {
    mantissa: u128,
    exponent: i64,
}

impl Soft {
    /// One.
    const ONE: Self = Self {
        mantissa: 1 << 63,
        exponent: -63,
    };

    /// From the magnitude of a non-zero raw pattern.
    fn from_raw(raw: u64) -> Self {
        let leading = raw.leading_zeros();
        Self {
            mantissa: u128::from(raw << leading),
            exponent: -i64::from(FRAC_BITS) - i64::from(leading),
        }
    }

    /// A 128-bit value at least 2¹²⁶ (and below 2¹²⁸) rounded to a 64-bit
    /// mantissa, with the exponent adjusted.
    fn normalised(product: u128, exponent: i64) -> Self {
        let shift = if product >> 127 == 0 { 63 } else { 64 };
        // Below 2¹²⁸ − 2⁶⁵ + 1 plus half of 2⁶⁴: cannot carry out.
        let mut mantissa = (product + (1 << (shift - 1))) >> shift;
        let mut exponent = exponent + i64::from(shift);
        if mantissa >> 64 != 0 {
            mantissa >>= 1;
            exponent += 1;
        }
        Self { mantissa, exponent }
    }

    /// The product, rounded to nearest.
    fn mul(self, other: Self) -> Self {
        // Exponents stay within ±2⁴⁰ for any i32 power of a 64-bit value.
        Self::normalised(
            self.mantissa * other.mantissa,
            self.exponent + other.exponent,
        )
    }

    /// The reciprocal, rounded to nearest.
    fn recip(self) -> Self {
        // 2¹²⁷ / m is in (2⁶³, 2⁶⁴], rounded to nearest; a quotient that
        // rounds up to 2⁶⁴ is renormalised below.
        let quotient = ((1u128 << 127) + self.mantissa / 2) / self.mantissa;
        let mut exponent = -127 - self.exponent;
        let mut mantissa = quotient;
        if mantissa >> 64 != 0 {
            mantissa >>= 1;
            exponent += 1;
        }
        Self { mantissa, exponent }
    }

    /// The value as a raw Q47.16 magnitude, rounded to nearest, or `None`
    /// when it is beyond the range.
    fn to_raw(self) -> Option<i128> {
        let scale = self.exponent + i64::from(FRAC_BITS);
        if scale >= 0 {
            // The mantissa alone has 64 bits; any upward shift leaves the
            // range.
            return None;
        }
        let down = scale.unsigned_abs();
        if down > 64 {
            return Some(0);
        }
        #[expect(clippy::cast_possible_truncation, reason = "at most 64 on this line")]
        let down = down as u32;
        #[expect(
            clippy::cast_possible_wrap,
            reason = "a 64-bit mantissa shifted down by at least one fits an i128"
        )]
        let value = ((self.mantissa + (1 << (down - 1))) >> down) as i128;
        // A 64-bit mantissa shifted down by one can still exceed `i64::MAX`.
        (value <= i128::from(i64::MAX)).then_some(value)
    }
}

/// Shift right by `bits`, rounding to nearest with ties away from zero.
#[inline]
pub(crate) const fn round_shift_by(value: i128, bits: u32) -> i128 {
    if bits == 0 {
        return value;
    }
    // Half for the rounding, less one raw unit for a negative value so that
    // its ties go away from zero too — the scalar multiply's rule, without a
    // branch on the sign.
    let half = 1i128 << (bits - 1);
    value.saturating_add(half + (value >> 127)) >> bits
}

/// eʳ for `|r| ≤ ln2 / 2` at Q62, by Horner over the Taylor series. The
/// eighteenth term is below 2⁻⁸⁰ at this range, so the truncation is far
/// under the Q62 grain. The result is in `[0.70, 1.42]`.
fn exp_reduced_q62(r: i128) -> i128 {
    let mut sum = ONE_Q62;
    let mut n: i64 = 18;
    while n >= 1 {
        // |r| < 2⁶¹ and sum < 2⁶³, so the shifted product fits an `i64` and
        // the division by a small constant stays a 64-bit one.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the product of a value below 2^61 and one below 2^63, shifted down by 62"
        )]
        let term = ((r * sum) >> 62) as i64;
        sum = ONE_Q62 + i128::from(term / n);
        n -= 1;
    }
    sum
}

/// eˣ at Q62 for a non-positive exponent in Q62, rounded to nearest: a
/// factor in `[0, 1]` to scale by without narrowing it to a `Fixed` first.
pub(crate) fn exp_neg_q62(exponent: i128) -> i128 {
    if exponent >= 0 {
        return ONE_Q62;
    }
    // Below ln 2⁻⁶³ nothing survives at Q62.
    if exponent <= -44 * ONE_Q62 {
        return 0;
    }
    let k = (exponent + LN2_Q62 / 2).div_euclid(LN2_Q62);
    let sum = exp_reduced_q62(exponent - k * LN2_Q62);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "k is in [-64, 0] for an exponent in (-44, 0)"
    )]
    let down = (-k) as u32;
    round_shift_by(sum, down)
}

/// eˣ for an exponent in Q62, rounded to a [`Fixed`] and saturating.
pub(crate) fn exp_q62(exponent: i128) -> Fixed {
    // Above ln 2⁴⁷ ≈ 32.58 nothing fits; below ln 2⁻¹⁷ ≈ −11.78 everything
    // rounds to zero. The cut-offs sit just outside both.
    if exponent >= 33 * ONE_Q62 {
        saturation::record();
        return Fixed::MAX;
    }
    if exponent <= -13 * ONE_Q62 {
        return Fixed::ZERO;
    }
    // x = k·ln2 + r with |r| ≤ ln2 / 2, so eˣ = 2ᵏ · eʳ.
    let k = (exponent + LN2_Q62 / 2).div_euclid(LN2_Q62);
    let sum = exp_reduced_q62(exponent - k * LN2_Q62);
    // `sum` is in [0.70, 1.42] at Q62; the answer is sum · 2ᵏ at Q16.
    let shift = 62 - i128::from(FRAC_BITS) - k;
    let value = if shift > 0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "k is in [-19, 48], so the shift is in [1, 65]"
        )]
        let bits = shift as u32;
        round_shift_by(sum, bits)
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "k is at most 48, so the shift is in [0, 2]"
        )]
        let bits = (-shift) as u32;
        sum << bits
    };
    Fixed::from_bits(narrow(value))
}

/// ln of a raw Q47.16 pattern, in Q62; `None` unless the value is positive.
pub(crate) fn ln_q62(raw: i64) -> Option<i128> {
    if raw <= 0 {
        return None;
    }
    // raw = m · 2^(lz' ) with the mantissa m in [1, 2) at Q62.
    let leading = raw.leading_zeros();
    let mut mantissa = i128::from(raw) << (leading - 1);
    let mut exponent = 47 - i128::from(leading);
    // Fold to [1/√2, √2) so the series argument stays small.
    if mantissa > SQRT2_Q62 {
        mantissa >>= 1;
        exponent += 1;
    }
    // ln m = 2·atanh(z), z = (m − 1) / (m + 1), |z| ≤ 0.1716.
    let z = ((mantissa - ONE_Q62) << 62) / (mantissa + ONE_Q62);
    let z2 = (z * z) >> 62;
    // Σ z²ʲ / (2j + 1) by Horner; the fourteenth term is below 2⁻⁷⁵.
    let mut sum: i128 = 0;
    let mut j: i64 = 13;
    while j >= 0 {
        sum = i128::from((1i64 << 62) / (2 * j + 1)) + ((z2 * sum) >> 62);
        j -= 1;
    }
    let ln_mantissa = (2 * z * sum) >> 62;
    Some(exponent * LN2_Q62 + ln_mantissa)
}

impl AddAssign for Fixed {
    #[inline]
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl SubAssign for Fixed {
    #[inline]
    fn sub_assign(&mut self, other: Self) {
        *self = *self - other;
    }
}

impl MulAssign for Fixed {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl DivAssign for Fixed {
    #[inline]
    fn div_assign(&mut self, other: Self) {
        *self = *self / other;
    }
}

impl Sum for Fixed {
    /// Saturating, in iteration order.
    #[inline]
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |total, value| total + value)
    }
}

impl<'a> Sum<&'a Self> for Fixed {
    #[inline]
    fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |total, value| total + *value)
    }
}

#[cfg(test)]
mod tests {
    use super::{Soft, exact_power};

    /// The first power is the value itself, rounded nowhere, in either sign.
    #[test]
    fn exact_power_of_one_is_the_value() {
        assert_eq!(exact_power(3 << 16, 1), Some(3 << 16));
        assert_eq!(exact_power(-12_345, 1), Some(-12_345));
        // And the shift arithmetic beside it: 1.5² and 1.5³ exactly.
        assert_eq!(exact_power(3 << 15, 2), Some(9 << 14));
        assert_eq!(exact_power(-(3 << 15), 3), Some(-(27 << 13)));
    }

    /// A product just under 2¹²⁷ rounds up to 2⁶⁴, one bit too many for the
    /// mantissa: it must come back as 2⁶³ at the next exponent, the same
    /// value, so the mantissa stays in `[2⁶³, 2⁶⁴)`.
    #[test]
    fn a_product_rounding_up_a_binade_is_renormalised() {
        // (1 + 2⁻⁶³) · (1 − 2⁻⁶³) = 1 − 2⁻¹²⁶, which is one to the 64 bits
        // kept.
        let a = Soft {
            mantissa: (1 << 63) + 1,
            exponent: -63,
        };
        let b = Soft {
            mantissa: (1 << 64) - 2,
            exponent: -64,
        };
        let product = a.mul(b);
        assert_eq!(product.mantissa, 1 << 63);
        assert_eq!(product.exponent, -63);
        // One, as a raw Q16 pattern.
        assert_eq!(product.to_raw(), Some(1 << 16));
    }
}
