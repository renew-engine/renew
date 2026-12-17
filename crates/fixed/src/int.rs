//! Integer helpers for code that counts rather than measures: ticks, cells,
//! currency, anything held as a plain `i64`.
//!
//! The same guarantees as the rest of the crate — nothing here overflows on
//! the way to an answer that fits, and nothing panics.

use crate::raw::{div_ceil as wide_div_ceil, div_floor as wide_div_floor, ratio_shifted};

/// `a · b / c`, rounded to nearest with ties away from zero, with the
/// product taken in 128 bits so it cannot overflow. `None` when `c` is zero
/// or the result does not fit.
///
/// Scaling a count by a ratio — ticks to milliseconds, a price by a
/// percentage — without the product overflowing first.
#[must_use]
pub fn mul_div(a: i64, b: i64, c: i64) -> Option<i64> {
    if c == 0 {
        return None;
    }
    i64::try_from(ratio_shifted(
        i128::from(a) * i128::from(b),
        i128::from(c),
        0,
    ))
    .ok()
}

/// `a · b / c`, rounded toward negative infinity. `None` when `c` is zero or
/// the result does not fit.
#[must_use]
pub fn mul_div_floor(a: i64, b: i64, c: i64) -> Option<i64> {
    if c == 0 {
        return None;
    }
    i64::try_from(wide_div_floor(i128::from(a) * i128::from(b), i128::from(c))).ok()
}

/// `a · b / c`, rounded toward positive infinity. `None` when `c` is zero or
/// the result does not fit.
#[must_use]
pub fn mul_div_ceil(a: i64, b: i64, c: i64) -> Option<i64> {
    if c == 0 {
        return None;
    }
    i64::try_from(wide_div_ceil(i128::from(a) * i128::from(b), i128::from(c))).ok()
}

/// `a / b`, rounded to nearest with ties away from zero. `None` when `b` is
/// zero or the result does not fit (`i64::MIN / -1`).
#[must_use]
pub fn div_round(a: i64, b: i64) -> Option<i64> {
    mul_div(a, 1, b)
}

/// `a / b`, rounded toward negative infinity: the cell a coordinate falls
/// in. `None` when `b` is zero or the result does not fit.
#[must_use]
pub fn div_floor(a: i64, b: i64) -> Option<i64> {
    mul_div_floor(a, 1, b)
}

/// `a / b`, rounded toward positive infinity: how many containers of size
/// `b` hold `a` items. `None` when `b` is zero or the result does not fit.
#[must_use]
pub fn div_ceil(a: i64, b: i64) -> Option<i64> {
    mul_div_ceil(a, 1, b)
}

#[cfg(test)]
mod tests {
    use super::{div_ceil, div_floor, div_round, mul_div, mul_div_ceil, mul_div_floor};

    #[test]
    fn ratios_of_integers_round_as_named_and_do_not_overflow_on_the_way() {
        assert_eq!(mul_div(7, 3, 2), Some(11), "10.5 rounds away from zero");
        assert_eq!(mul_div(-7, 3, 2), Some(-11));
        assert_eq!(mul_div(7, 3, -2), Some(-11));
        assert_eq!(mul_div_floor(-7, 3, 2), Some(-11));
        assert_eq!(mul_div_floor(7, 3, 2), Some(10));
        assert_eq!(mul_div_ceil(7, 3, 2), Some(11));
        assert_eq!(mul_div_ceil(-7, 3, 2), Some(-10));
        // The product alone would not fit; the quotient does.
        assert_eq!(mul_div(i64::MAX, 1_000_000, 1_000_000), Some(i64::MAX));
        assert_eq!(mul_div(i64::MAX, 3, 2), None);
        assert_eq!(mul_div(1, 1, 0), None);
        assert_eq!((div_round(7, 2), div_round(-7, 2)), (Some(4), Some(-4)));
        assert_eq!((div_floor(-1, 16), div_floor(15, 16)), (Some(-1), Some(0)));
        assert_eq!(
            (div_ceil(17, 16), div_ceil(16, 16), div_ceil(-1, 16)),
            (Some(2), Some(1), Some(0))
        );
        assert_eq!(div_round(i64::MIN, -1), None);
        assert_eq!(div_floor(5, 0), None);
    }
}
