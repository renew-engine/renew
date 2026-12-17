//! Exact integer vector arithmetic shared by the geometry kernels.
//!
//! The kernels subtract points, form dot and cross products, and compare or
//! divide the results. Done in [`Fixed`] each of those rounds, and the
//! roundings land exactly where geometry is least forgiving: on the sign of
//! a nearly-zero determinant. So the kernels work on raw integers at full
//! width instead — differences and products are exact — and divide once at
//! the end.
//!
//! The one thing exact integers need is room. Each kernel states how many
//! bits its inputs may have for its largest intermediate to fit in 128, and
//! [`fit`] scales a set of vectors down together when they exceed it. Inputs
//! of any sane size are never scaled; inputs near the edge of the
//! representable range lose a few low bits and nothing else.

use crate::scalar::narrow;
use crate::{Fixed, Vec3};

/// A vector of raw patterns, wide enough that differences of any two
/// representable points are exact.
pub(crate) type Raw3 = [i128; 3];

/// One in Q62: the scale parameters along a segment are carried at.
pub(crate) const ONE_Q62: i128 = 1 << 62;

/// A vector's raw patterns.
#[inline]
pub(crate) fn raw(v: Vec3) -> Raw3 {
    [
        i128::from(v.x.to_bits()),
        i128::from(v.y.to_bits()),
        i128::from(v.z.to_bits()),
    ]
}

/// Raw patterns back to a vector, saturating.
#[inline]
pub(crate) fn vec(v: Raw3) -> Vec3 {
    Vec3::new(fixed(v[0]), fixed(v[1]), fixed(v[2]))
}

/// A raw pattern back to a scalar, saturating.
#[inline]
pub(crate) fn fixed(value: i128) -> Fixed {
    Fixed::from_bits(narrow(value))
}

/// `a − b`, exact.
#[inline]
pub(crate) const fn sub(a: Raw3, b: Raw3) -> Raw3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `a · b`. Exact while the caller's bit budget holds.
#[inline]
pub(crate) const fn dot(a: Raw3, b: Raw3) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `a × b`. Exact while the caller's bit budget holds.
#[inline]
pub(crate) const fn cross(a: Raw3, b: Raw3) -> Raw3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// How far a set of vectors must be shifted right, together, for every
/// component to have at most `bits` significant bits.
pub(crate) fn excess(vectors: &[Raw3], bits: u32) -> u32 {
    let largest = vectors
        .iter()
        .flatten()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    (128 - largest.leading_zeros()).saturating_sub(bits)
}

/// A vector shifted right by `shift` bits.
#[inline]
pub(crate) fn shr(v: Raw3, shift: u32) -> Raw3 {
    v.map(|component| component >> shift)
}

/// `numerator / denominator` clamped to `[0, 1]`, in Q62. A denominator that
/// is not positive gives zero.
pub(crate) fn fraction_q62(numerator: i128, denominator: i128) -> i128 {
    if denominator <= 0 || numerator <= 0 {
        return 0;
    }
    if numerator >= denominator {
        return ONE_Q62;
    }
    // Bring the denominator under 62 bits so the numerator can be raised by
    // 62 without leaving the word. The quotient keeps 61 good bits.
    let shift = (128 - denominator.leading_zeros()).saturating_sub(62);
    let (numerator, denominator) = (numerator >> shift, denominator >> shift);
    (numerator << 62) / denominator
}

/// `start + delta · fraction`, with the fraction in Q62 and one rounding per
/// component.
pub(crate) fn along(start: Raw3, delta: Raw3, fraction: i128) -> Raw3 {
    [0, 1, 2].map(|i| start[i] + crate::numeric::round_shift_by(delta[i] * fraction, 62))
}

/// A Q62 fraction as a [`Fixed`], rounded to nearest.
pub(crate) fn q62_to_fixed(fraction: i128) -> Fixed {
    fixed(crate::numeric::round_shift_by(fraction, 46))
}

/// `numerator · 2^up / denominator`, rounded to nearest with ties away from
/// zero, for any magnitudes: whichever of the two has the room is shifted.
/// Saturates when the quotient does not fit; a zero denominator gives zero.
pub(crate) fn ratio_shifted(numerator: i128, denominator: i128, up: i32) -> i128 {
    let negative = (numerator < 0) != (denominator < 0);
    let (mut n, mut d) = (numerator.unsigned_abs(), denominator.unsigned_abs());
    if n == 0 || d == 0 {
        return 0;
    }
    if up > 0 {
        let wanted = up.unsigned_abs();
        let taken = wanted.min(n.leading_zeros().saturating_sub(1));
        n <<= taken;
        let rest = wanted - taken;
        d = if rest >= 128 { 0 } else { d >> rest };
    } else if up < 0 {
        let wanted = up.unsigned_abs();
        let taken = wanted.min(d.leading_zeros().saturating_sub(1));
        d <<= taken;
        let rest = wanted - taken;
        n = if rest >= 128 { 0 } else { n >> rest };
    }
    if d == 0 {
        return if negative { i128::MIN + 1 } else { i128::MAX };
    }
    let quotient = n / d;
    let remainder = n % d;
    let rounded = if remainder >= d - remainder {
        quotient + 1
    } else {
        quotient
    };
    let magnitude = i128::try_from(rounded).unwrap_or(i128::MAX);
    if negative { -magnitude } else { magnitude }
}

/// `numerator / denominator` as a raw [`Fixed`] pattern.
pub(crate) fn ratio_q16(numerator: i128, denominator: i128) -> i128 {
    ratio_shifted(numerator, denominator, 16)
}

/// The unit vector along three components at any common scale, or `None`
/// when they are all zero. Each component is rounded to nearest.
pub(crate) fn unit3(components: Raw3) -> Option<Vec3> {
    let largest = components
        .iter()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    if largest == 0 {
        return None;
    }
    // Thirty significant bits: the sum of squares fits a `u64` and there are
    // fourteen guard bits below the result's last place.
    let bits = 128 - largest.leading_zeros();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "scaled to at most 2^30 (thirty bits, or one more from rounding up) on this line"
    )]
    // Rounded symmetrically, so `unit(-v)` is exactly `-unit(v)`.
    let scaled = components.map(|component| {
        if bits > 30 {
            crate::numeric::round_shift_by(component, bits - 30) as i64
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
        Fixed::from_bits(if numerator >= 0 {
            (numerator + half) / length
        } else {
            (numerator - half) / length
        })
    };
    Some(Vec3::new(unit(scaled[0]), unit(scaled[1]), unit(scaled[2])))
}

/// Floor of `numerator / denominator`; the denominator must not be zero.
#[inline]
pub(crate) const fn div_floor(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder != 0 && ((remainder < 0) != (denominator < 0)) {
        quotient - 1
    } else {
        quotient
    }
}

/// Ceiling of `numerator / denominator`; the denominator must not be zero.
#[inline]
pub(crate) const fn div_ceil(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder != 0 && ((remainder < 0) == (denominator < 0)) {
        quotient + 1
    } else {
        quotient
    }
}

#[cfg(test)]
mod tests {
    use super::ratio_shifted;

    /// Raising by more bits than the numerator has room for and the
    /// denominator has bits to lose leaves no divisor: the quotient is beyond
    /// any range and saturates, keeping the sign.
    #[test]
    fn ratio_shifted_saturates_when_the_divisor_shifts_away() {
        assert_eq!(ratio_shifted(1, 1, 300), i128::MAX);
        assert_eq!(ratio_shifted(-1, 1, 300), i128::MIN + 1);
        assert_eq!(ratio_shifted(1, -1, 300), i128::MIN + 1);
        // Within reach it is the plain rounded ratio.
        assert_eq!(ratio_shifted(3, 2, 1), 3);
        assert_eq!(ratio_shifted(1, 3, 2), 1);
        assert_eq!(ratio_shifted(0, 5, 300), 0);
    }
}
