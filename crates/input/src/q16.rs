//! Q16.16 fixed-point helpers: the number format of every action value.
//!
//! A value is an `i32` in which [`ONE`] (65536) means 1.0. The format is
//! the low 32 bits of the engine's simulation scalar, so a value read
//! here widens into one without conversion, and it is produced with
//! integer operations only — which is what lets two machines agree on a
//! processed stick to the last bit.
//!
//! Floats cross this module in exactly two places, [`from_f32`] /
//! [`from_f64`] on the way in and [`to_f32`] on the way out, and both
//! work on the bit pattern rather than by arithmetic: the conversion is
//! then a pure function of the bits, the same on every target.

/// 1.0.
pub const ONE: i32 = 1 << 16;
/// 0.5.
pub const HALF: i32 = 1 << 15;

/// ln 2, rounded to the nearest count.
const LN2: i64 = 45_426;
/// 1.0 at the thirty fractional bits the exponential series is carried at.
const UNIT: i64 = 1 << 30;

/// Clamp a wide intermediate into an `i32`.
#[must_use]
pub const fn saturate(wide: i64) -> i32 {
    if wide > i32::MAX as i64 {
        i32::MAX
    } else if wide < i32::MIN as i64 {
        i32::MIN
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the two branches above bound the value to the i32 range"
        )]
        let narrow = wide as i32;
        narrow
    }
}

/// A whole number as Q16.16, saturating.
#[must_use]
pub const fn from_int(whole: i32) -> i32 {
    saturate((whole as i64) << 16)
}

/// Thousandths as Q16.16, rounded to nearest: `milli(1500)` is 1.5.
#[must_use]
pub const fn milli(thousandths: i32) -> i32 {
    let scaled = (thousandths as i64) * (ONE as i64);
    let half = if scaled < 0 { -500 } else { 500 };
    saturate((scaled + half) / 1000)
}

/// `a * b`, saturating.
#[must_use]
pub const fn mul(a: i32, b: i32) -> i32 {
    saturate(((a as i64) * (b as i64)) >> 16)
}

/// `a / b`, saturating. Division by nought saturates toward the sign of
/// `a`, and nought over nought is nought.
#[must_use]
pub const fn div(a: i32, b: i32) -> i32 {
    if b == 0 {
        return if a > 0 {
            i32::MAX
        } else if a < 0 {
            i32::MIN
        } else {
            0
        };
    }
    saturate(((a as i64) << 16) / (b as i64))
}

/// The length of the vector `(x, y)`, saturating.
#[must_use]
pub fn length(x: i32, y: i32) -> i32 {
    let (x, y) = (i64::from(x), i64::from(y));
    // Each square is below 2^62, so the sum fits an unsigned 64-bit
    // value, and its root is already in Q16.16.
    let squares = (x * x).unsigned_abs() + (y * y).unsigned_abs();
    i32::try_from(squares.isqrt()).unwrap_or(i32::MAX)
}

/// A finite `f64` as Q16.16, rounded to nearest and saturating. A NaN is
/// nought: a device that reports one has reported nothing usable.
#[must_use]
pub const fn from_f64(value: f64) -> i32 {
    let bits = value.to_bits();
    let negative = bits >> 63 != 0;
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let magnitude: u64 = if exponent == 0x7ff {
        if fraction != 0 {
            return 0;
        }
        u64::MAX
    } else if exponent == 0 {
        // Nought, or a subnormal far below one count.
        0
    } else {
        // The value is `mantissa * 2^(exponent - 1075)`; in counts it is
        // that times 2^16.
        let mantissa = fraction | (1u64 << 52);
        let shift = exponent - 1059;
        if shift > 10 {
            u64::MAX
        } else if shift >= 0 {
            mantissa << shift
        } else if shift < -54 {
            0
        } else {
            let right = shift.unsigned_abs();
            (mantissa + (1u64 << (right - 1))) >> right
        }
    };
    if magnitude > i32::MAX as u64 {
        if negative { i32::MIN } else { i32::MAX }
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "bounded to the positive i32 range just above"
        )]
        let counts = magnitude as i32;
        if negative { -counts } else { counts }
    }
}

/// A finite `f32` as Q16.16, rounded to nearest and saturating.
#[must_use]
pub const fn from_f32(value: f32) -> i32 {
    from_f64(value as f64)
}

/// A Q16.16 value as the nearest `f32`, for presentation.
#[must_use]
pub const fn to_f32(value: i32) -> f32 {
    if value == 0 {
        return 0.0;
    }
    // Convert the count, then divide by 2^16 by lowering the exponent
    // field: exact, and not an arithmetic operation. A non-zero count has
    // magnitude of at least one, so the field is at least 127 and cannot
    // underflow.
    #[expect(
        clippy::cast_precision_loss,
        reason = "rounding to the nearest f32 is the purpose of this function"
    )]
    let counts = value as f32;
    f32::from_bits(counts.to_bits() - (16 << 23))
}

/// `e^-x` for `x >= 0`. Anything negative is treated as nought.
#[must_use]
pub fn exp_neg(x: i32) -> i32 {
    if x <= 0 {
        return ONE;
    }
    if x >= 12 * ONE {
        // Below half a count.
        return 0;
    }
    // e^-x = 2^-k * e^-r with r in [0, ln 2).
    let x = i64::from(x);
    let halvings = x / LN2;
    let rest = x - halvings * LN2;
    // The series in Horner form, carried at 30 fractional bits so the
    // rounding of ten steps stays below one final count.
    let rest = rest << 14;
    let mut sum = UNIT;
    for term in (1..=10).rev() {
        sum = UNIT - ((rest * sum) >> 30) / term;
    }
    let rounded = (sum + (1 << 13)) >> 14;
    saturate(rounded >> halvings)
}

/// `base ^ exponent` for a base between nought and one and a positive
/// exponent. The base is clamped to that range first; whole exponents up
/// to eight are exact repeated products.
#[must_use]
pub fn pow(base: i32, exponent: i32) -> i32 {
    let base = base.clamp(0, ONE);
    if exponent <= 0 || base == ONE {
        return ONE;
    }
    if base == 0 {
        return 0;
    }
    if exponent & (ONE - 1) == 0 && exponent <= 8 * ONE {
        let mut result = ONE;
        for _ in 0..(exponent >> 16) {
            result = mul(result, base);
        }
        return result;
    }
    // base = m * 2^-shift with m in [1, 2), so log2(base) = log2(m) - shift.
    let shift = i64::from(base.leading_zeros()) - 15;
    let mut mantissa = i64::from(base) << shift;
    let mut log2_mantissa: i64 = 0;
    for bit in (0..16).rev() {
        mantissa = (mantissa * mantissa) >> 16;
        if mantissa >= 2 * i64::from(ONE) {
            mantissa >>= 1;
            log2_mantissa |= 1 << bit;
        }
    }
    // -ln(base), which is not negative because base <= 1.
    let minus_ln = ((shift * i64::from(ONE) - log2_mantissa) * LN2) >> 16;
    exp_neg(saturate((minus_ln * i64::from(exponent)) >> 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_convert_by_their_bits() {
        assert_eq!(from_f32(1.0), ONE);
        assert_eq!(from_f32(-1.0), -ONE);
        assert_eq!(from_f32(0.5), HALF);
        assert_eq!(from_f64(1.5), ONE + HALF);
        assert_eq!(from_f64(-0.25), -(ONE / 4));
        assert_eq!(from_f64(0.0), 0);
        assert_eq!(from_f64(f64::NAN), 0);
        assert_eq!(from_f64(f64::INFINITY), i32::MAX);
        assert_eq!(from_f64(-1.0e30), i32::MIN);
        assert_eq!(from_f64(1.0e-30), 0);
        // One count is 2^-16; half a count rounds up.
        assert_eq!(from_f64(1.525_878_906_25e-5), 1);
        assert_eq!(from_f64(7.629_394_531_25e-6), 1);
        assert_eq!(from_f64(3.814_697_265_625e-6), 0);
        assert_eq!(to_f32(ONE).to_bits(), 1.0f32.to_bits());
        assert_eq!(to_f32(-HALF).to_bits(), (-0.5f32).to_bits());
        assert_eq!(to_f32(0).to_bits(), 0.0f32.to_bits());
        assert_eq!(to_f32(1).to_bits(), 0x3780_0000);
    }

    #[test]
    fn arithmetic_rounds_and_saturates() {
        assert_eq!(milli(1500), ONE + HALF);
        assert_eq!(milli(-250), -(ONE / 4));
        assert_eq!(mul(HALF, HALF), ONE / 4);
        assert_eq!(div(ONE, 4 * ONE), ONE / 4);
        assert_eq!(div(ONE, 0), i32::MAX);
        assert_eq!(mul(i32::MAX, i32::MAX), i32::MAX);
        assert_eq!(length(3 * ONE, 4 * ONE), 5 * ONE);
        assert_eq!(length(0, -ONE), ONE);
    }

    #[test]
    fn exponentials_are_close_to_the_real_ones() {
        // e^-1 = 0.367879 -> 24109.3 counts; e^-0.5 = 0.606531 -> 39749.6.
        assert!((exp_neg(ONE) - 24_109).abs() <= 2, "{}", exp_neg(ONE));
        assert!((exp_neg(HALF) - 39_750).abs() <= 2, "{}", exp_neg(HALF));
        assert_eq!(exp_neg(0), ONE);
        assert_eq!(exp_neg(20 * ONE), 0);
        // Whole exponents are exact products.
        assert_eq!(pow(HALF, 2 * ONE), ONE / 4);
        assert_eq!(pow(HALF, 3 * ONE), ONE / 8);
        // 0.5^1.5 = 0.353553 -> 23170.5; 0.25^0.5 = 0.5.
        assert!(
            (pow(HALF, ONE + HALF) - 23_170).abs() <= 8,
            "{}",
            pow(HALF, ONE + HALF)
        );
        assert!(
            (pow(ONE / 4, HALF) - HALF).abs() <= 8,
            "{}",
            pow(ONE / 4, HALF)
        );
        assert_eq!(pow(0, HALF), 0);
        assert_eq!(pow(ONE, 3 * ONE + 7), ONE);
    }

    #[test]
    fn division_by_nought_saturates_toward_the_numerator_s_sign() {
        assert_eq!(div(-ONE, 0), i32::MIN);
        assert_eq!(div(0, 0), 0);
    }

    #[test]
    fn floats_far_beyond_the_range_saturate_whatever_their_exponent() {
        // 2^36 is the smallest magnitude whose count needs no right shift.
        assert_eq!(from_f64(1.0e11), i32::MAX);
        assert_eq!(from_f64(-1.0e11), i32::MIN);
        assert_eq!(from_f64(f64::NEG_INFINITY), i32::MIN);
        assert_eq!(from_f64(32_768.0), i32::MAX);
        assert_eq!(from_f64(-32_768.0), i32::MIN);
    }

    #[test]
    fn a_fractional_power_of_a_base_over_the_square_root_of_a_half_is_close() {
        // 0.75^1.5 = 0.649519 -> 42566.4 counts.
        let got = pow(3 * ONE / 4, ONE + HALF);
        assert!((got - 42_566).abs() <= 8, "{got}");
    }
}
