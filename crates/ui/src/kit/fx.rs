//! Small fixed-point helpers the kit shares: rounding, interpolation,
//! guarded division, and the base-two logarithm and power the screen
//! scaling blend needs. Everything is integer arithmetic underneath.

use renew_fixed::Fixed;

/// Raw units in one whole.
const ONE_RAW: i64 = 1 << 16;

/// A whole number of pixels.
pub(crate) const fn f(value: i32) -> Fixed {
    Fixed::from_int(value)
}

/// `numerator / denominator`, rounded to the nearest raw unit.
pub(crate) const fn ratio(numerator: i32, denominator: i32) -> Fixed {
    Fixed::from_ratio(numerator, denominator)
}

/// Linear interpolation from `a` to `b`.
pub(crate) fn lerp(a: Fixed, b: Fixed, t: Fixed) -> Fixed {
    a + (b - a) * t
}

/// The largest whole value not above `a`.
pub(crate) fn floor(a: Fixed) -> Fixed {
    Fixed::from_bits(a.to_bits().div_euclid(ONE_RAW).saturating_mul(ONE_RAW))
}

/// The nearest whole value, halves rounding up.
pub(crate) fn round(a: Fixed) -> Fixed {
    floor(a + Fixed::from_bits(ONE_RAW / 2))
}

/// Division that answers zero for a zero divisor instead of saturating.
pub(crate) fn div(a: Fixed, b: Fixed) -> Fixed {
    if b == Fixed::ZERO { Fixed::ZERO } else { a / b }
}

/// A byte moved `t` of the way from `a` to `b`.
pub(crate) fn lerp_u8(a: u8, b: u8, t: Fixed) -> u8 {
    let from = i64::from(a) * ONE_RAW;
    let to = i64::from(b) * ONE_RAW;
    let t = t.clamp(Fixed::ZERO, Fixed::ONE).to_bits();
    let mixed = from + (((to - from) * t) >> 16);
    let rounded = (mixed + ONE_RAW / 2) >> 16;
    u8::try_from(rounded.clamp(0, 255)).unwrap_or(u8::MAX)
}

/// Base-two logarithm of a positive value; zero for anything else.
///
/// The integer part comes from the position of the top bit, the
/// fraction from sixteen rounds of squaring a mantissa held in `[1, 2)`.
pub(crate) fn log2(x: Fixed) -> Fixed {
    let raw = x.to_bits();
    if raw <= 0 {
        return Fixed::ZERO;
    }
    let top = 63 - i64::from(raw.leading_zeros());
    let whole = top - 16;
    // Normalise the mantissa to Q2.30 in [1, 2).
    let mut mantissa: u64 = if top >= 30 {
        (raw >> (top - 30)).cast_unsigned()
    } else {
        (raw << (30 - top)).cast_unsigned()
    };
    let mut fraction: i64 = 0;
    for bit in (0..16).rev() {
        mantissa = (mantissa * mantissa) >> 30;
        if mantissa >= (2 << 30) {
            mantissa >>= 1;
            fraction |= 1 << bit;
        }
    }
    Fixed::from_bits(whole * ONE_RAW + fraction)
}

/// Two raised to `x`, saturating at the ends of the range.
///
/// The whole part is a shift; the fraction multiplies together the
/// precomputed roots `2^(1/2), 2^(1/4), ...` for each set bit.
pub(crate) fn exp2(x: Fixed) -> Fixed {
    let raw = x.to_bits();
    let whole = raw.div_euclid(ONE_RAW);
    let fraction = raw.rem_euclid(ONE_RAW);
    if whole >= 46 {
        return Fixed::MAX;
    }
    if whole < -17 {
        return Fixed::ZERO;
    }
    // Walk the roots 2^(1/2), 2^(1/4), ... in Q2.30, each the integer
    // square root of the one before, multiplying in those whose bit is
    // set in the fraction.
    let mut mantissa: u64 = 1 << 30;
    let mut root: u64 = 2 << 30;
    for index in 0..16 {
        root = isqrt(root << 30);
        if fraction & (1 << (15 - index)) != 0 {
            mantissa = (mantissa * root) >> 30;
        }
    }
    // Q2.30 to Q47.16, then the whole-number shift.
    let shift = 14 - whole;
    let value = if shift >= 0 {
        (mantissa >> shift.min(63)).cast_signed()
    } else {
        (mantissa.cast_signed()) << (-shift).min(32)
    };
    Fixed::from_bits(value)
}

/// Integer square root, rounded down, by bisection on the bits.
fn isqrt(value: u64) -> u64 {
    let mut result: u64 = 0;
    let mut bit: u64 = 1 << 31;
    while bit != 0 {
        let candidate = result | bit;
        if candidate * candidate <= value {
            result = candidate;
        }
        bit >>= 1;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_helpers_agree_with_arithmetic() {
        assert_eq!(floor(ratio(-1, 2)), f(-1));
        assert_eq!(round(ratio(3, 2)), f(2));
        assert_eq!(lerp_u8(0, 255, ratio(1, 2)), 128);
        assert_eq!(div(f(1), Fixed::ZERO), Fixed::ZERO);
    }

    #[test]
    fn log_and_power_are_inverse_to_a_few_raw_units() {
        for value in [f(1), f(2), f(3), ratio(3, 4), ratio(16, 9), f(40)] {
            let back = exp2(log2(value));
            let error = (back - value).abs().to_bits();
            assert!(
                error <= value.to_bits() / 4096 + 4,
                "{value:?} came back {back:?}"
            );
        }
        assert_eq!(log2(f(8)), f(3));
        assert_eq!(exp2(f(3)), f(8));
    }
}
