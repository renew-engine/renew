//! The scalar type.

use core::ops::{Add, Div, Mul, Neg, Sub};

use crate::saturation;

/// Fractional bits. Q47.16.
const FRAC_BITS: u32 = 16;

/// One whole unit, as a raw pattern.
const ONE_RAW: i64 = 1 << FRAC_BITS;

/// A fixed-point number: Q47.16 in an `i64`.
///
/// # Contract
///
/// - **Resolution 2⁻¹⁶ ≈ 0.0000153; range ±2⁴⁷ ≈ ±1.4 × 10¹⁴.**
/// - **Every operation saturates on overflow**, in every build profile, and
///   increments the thread's [`crate::saturations`] counter when it does.
///   Never wraps. Never differs between debug and release.
/// - **Multiplication and division round to nearest, ties away from zero.**
///   Symmetric under negation, which the obvious implementation is not — see
///   [`Fixed::saturating_mul`].
/// - **Total ordering.** `Ord`, `Eq` and `Hash` are derived from the `i64`,
///   so this sorts, deduplicates and hashes the way an integer does and
///   floats cannot.
///
/// # Why Q47.16 and not Q32.32
///
/// Because physics squares things. A squared value has to fit the type it is
/// stored in, so the range that matters is not what is representable but what
/// is **squarable** — the square root of the representable range:
///
/// | | representable | squarable |
/// |---|---|---|
/// | Q47.16 | ±1.4 × 10¹⁴ | **±1.2 × 10⁷** |
/// | Q32.32 | ±2.1 × 10⁹ | **±4.6 × 10⁴** |
///
/// Two hundred and fifty-six times the working room, for a resolution that is
/// already finer than anything a game perceives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Fixed(i64);

impl Fixed {
    /// Zero.
    pub const ZERO: Self = Self(0);
    /// One whole unit.
    pub const ONE: Self = Self(ONE_RAW);
    /// The smallest representable value.
    pub const MIN: Self = Self(i64::MIN);
    /// The largest representable value.
    pub const MAX: Self = Self(i64::MAX);
    /// The smallest step between two values: 2⁻¹⁶.
    pub const EPSILON: Self = Self(1);

    /// The raw Q47.16 pattern, for serialisation and tests.
    #[must_use]
    #[inline]
    pub const fn from_bits(raw: i64) -> Self {
        Self(raw)
    }

    /// The raw pattern back out.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> i64 {
        self.0
    }

    /// A whole number, exactly.
    ///
    /// `i32` rather than `i64` so the shift cannot overflow: every `i32`
    /// shifted left by 16 fits an `i64` with room to spare, which makes this
    /// total and lets it be `const`.
    #[must_use]
    #[inline]
    pub const fn from_int(value: i32) -> Self {
        Self((value as i64) << FRAC_BITS)
    }

    /// A ratio of two integers — how a value like 9.81 is written without a
    /// float ever existing: `Fixed::from_ratio(981, 100)`.
    ///
    /// Rounds to nearest, ties away from zero, like [`Fixed::saturating_mul`].
    ///
    /// # Panics
    ///
    /// If `denominator` is zero. A contract violation rather than a runtime
    /// condition: the arguments are almost always literals, so this
    /// fails at the call site that wrote it, and in a `const` context it
    /// fails at compile time.
    #[must_use]
    #[inline]
    pub const fn from_ratio(numerator: i32, denominator: i32) -> Self {
        assert!(
            denominator != 0,
            "Fixed::from_ratio needs a nonzero denominator"
        );
        let scaled = (numerator as i64) << FRAC_BITS;
        let den = denominator as i64;
        Self(round_div(scaled, den))
    }

    /// The whole part, truncated toward zero.
    #[must_use]
    #[inline]
    pub const fn trunc_int(self) -> i64 {
        self.0 / ONE_RAW
    }

    /// The whole part, rounded toward negative infinity.
    ///
    /// **The one a lattice index wants, and [`Self::trunc_int`] is not
    /// it.** Truncation rounds toward zero, so it maps both `-0.5` and
    /// `+0.5` to `0` and every lattice built on it has two cells fused
    /// into one at the origin and a seam running through the middle of
    /// the world. Every consumer that has needed this has hand-rolled a
    /// shift, which works only for the current fractional width and
    /// silently stops being a floor if that width ever changes.
    #[must_use]
    #[inline]
    pub const fn floor_int(self) -> i64 {
        self.0.div_euclid(ONE_RAW)
    }

    /// The fractional part, with the sign of the whole.
    #[must_use]
    #[inline]
    pub const fn fract(self) -> Self {
        Self(self.0 % ONE_RAW)
    }

    /// Absolute value, saturating at [`Fixed::MAX`] for [`Fixed::MIN`].
    #[must_use]
    #[inline]
    pub fn abs(self) -> Self {
        let Some(value) = self.0.checked_abs() else {
            saturation::record();
            return Self::MAX;
        };
        Self(value)
    }

    /// -1, 0 or 1, as whole units.
    #[must_use]
    #[inline]
    pub const fn signum(self) -> Self {
        Self(ONE_RAW * self.0.signum())
    }

    /// The smaller of two values.
    #[must_use]
    #[inline]
    pub const fn min(self, other: Self) -> Self {
        if self.0 < other.0 { self } else { other }
    }

    /// The larger of two values.
    #[must_use]
    #[inline]
    pub const fn max(self, other: Self) -> Self {
        if self.0 > other.0 { self } else { other }
    }

    /// Constrained to `[low, high]`.
    ///
    /// # Panics
    ///
    /// If `low > high`, which is a contract violation rather than a value to
    /// interpret — the caller has said something they cannot mean.
    #[must_use]
    #[inline]
    pub const fn clamp(self, low: Self, high: Self) -> Self {
        assert!(low.0 <= high.0, "Fixed::clamp needs low <= high");
        self.max(low).min(high)
    }

    /// Multiply, rounding to nearest with ties away from zero.
    ///
    /// **The rounding rule is load-bearing.** The obvious implementation —
    /// `(a as i128 * b as i128) >> 16` — is an arithmetic shift, which rounds
    /// toward negative infinity and is therefore *asymmetric under negation*:
    /// `(-a) * b` and `-(a * b)` differ for some inputs. That is deterministic
    /// and still wrong for physics, because a body moving left and the same
    /// body moving right would accumulate different error. Rounding to nearest
    /// with ties away from zero is symmetric, and halves the worst-case error
    /// besides.
    ///
    /// Saturates rather than wrapping, and counts when it does.
    #[must_use]
    #[inline]
    pub fn saturating_mul(self, other: Self) -> Self {
        let product = i128::from(self.0) * i128::from(other.0);
        Self(narrow(round_shift(product)))
    }

    /// Divide, rounding to nearest with ties away from zero.
    ///
    /// # Panics
    ///
    /// If `other` is zero. Division by zero is a contract violation, and
    /// returning a sentinel would put a NaN-shaped value into a type whose
    /// whole contract is that it has none.
    #[must_use]
    #[inline]
    pub fn saturating_div(self, other: Self) -> Self {
        assert!(other.0 != 0, "Fixed division by zero");
        // A numerator below 2^47 still fits 64 bits once it is shifted up
        // sixteen, and a 64-bit division is several times cheaper than a
        // 128-bit one. Same rounding rule, same bits: this path cannot
        // saturate, because its quotient is below 2^63 by construction.
        if self.0.unsigned_abs() < (1 << 47) {
            let numerator = self.0.unsigned_abs() << FRAC_BITS;
            let denominator = other.0.unsigned_abs();
            let quotient = numerator / denominator;
            let remainder = numerator % denominator;
            // Ties away from zero: round up when twice the remainder reaches
            // the divisor, written so the doubling cannot overflow.
            let magnitude = quotient + u64::from(remainder >= denominator - remainder);
            let magnitude = magnitude.cast_signed();
            return Self(if (self.0 < 0) == (other.0 < 0) {
                magnitude
            } else {
                -magnitude
            });
        }
        let numerator = i128::from(self.0) << FRAC_BITS;
        Self(narrow(round_div_i128(numerator, i128::from(other.0))))
    }

    /// The square root, floored to the representable value below the exact
    /// result.
    ///
    /// Uses `u128::isqrt`, which is exact by its own contract, on a `u128`
    /// intermediate — the shifted value needs 79 bits, so a 64-bit one would
    /// be wrong rather than merely slower. Not a hand-rolled iteration: the
    /// standard library's is boring and already correct, and this is the one
    /// kernel here with a non-trivial correctness argument.
    ///
    /// # Panics
    ///
    /// If `self` is negative. See [`Fixed::checked_sqrt`] for the form that
    /// answers instead of refusing.
    #[must_use]
    #[inline]
    pub fn sqrt(self) -> Self {
        assert!(self.0 >= 0, "Fixed::sqrt of a negative value");
        // The assertion above is the whole precondition, so the only `None`
        // this can produce is one the assertion already refused.
        self.checked_sqrt().unwrap_or(Self::ZERO)
    }

    /// The square root, or `None` for a negative value.
    #[must_use]
    #[inline]
    pub fn checked_sqrt(self) -> Option<Self> {
        if self.0 < 0 {
            return None;
        }
        // Below 2^47 the shifted value fits 64 bits, and the 64-bit root is
        // the same floor at a fraction of the cost.
        if self.0 < (1 << 47) {
            let root = (self.0.cast_unsigned() << FRAC_BITS).isqrt();
            return Some(Self(root.cast_signed()));
        }
        // Both casts are guarded by the sign check above: the widening is
        // value-preserving on a non-negative input, and the root of a value
        // below 2^63 shifted left by 16 is below 2^40, so narrowing it back
        // cannot reach the sign bit.
        #[expect(
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            reason = "guarded by the sign check above and by the root's own magnitude"
        )]
        let root = ((self.0 as u128) << FRAC_BITS).isqrt() as i64;
        Some(Self(root))
    }

    /// Add, or `None` if the result would not fit.
    #[must_use]
    #[inline]
    pub const fn checked_add(self, other: Self) -> Option<Self> {
        match self.0.checked_add(other.0) {
            Some(sum) => Some(Self(sum)),
            None => None,
        }
    }

    /// Subtract, or `None` if the result would not fit.
    #[must_use]
    #[inline]
    pub const fn checked_sub(self, other: Self) -> Option<Self> {
        match self.0.checked_sub(other.0) {
            Some(difference) => Some(Self(difference)),
            None => None,
        }
    }

    /// Divide, or `None` for a zero divisor or a result that would not fit.
    ///
    /// The form to reach for wherever a divisor comes from data rather than
    /// from a literal — a ray direction, a difference of two positions, a
    /// time of impact. [`Fixed::saturating_div`] asserts on zero because a
    /// literal zero divisor is a programming error; a *computed* zero is an
    /// ordinary value that geometry produces constantly, and asserting on it
    /// would put a panic on a path that runs every frame.
    #[must_use]
    #[inline]
    pub const fn checked_div(self, other: Self) -> Option<Self> {
        if other.0 == 0 {
            return None;
        }
        let rounded = round_div_i128((self.0 as i128) << FRAC_BITS, other.0 as i128);
        if rounded > i64::MAX as i128 || rounded < i64::MIN as i128 {
            None
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the branches above establish the value is in range"
            )]
            let narrowed = rounded as i64;
            Some(Self(narrowed))
        }
    }

    /// Multiply, or `None` if the result would not fit.
    ///
    /// `const`, and therefore not counted: a compile-time context has no
    /// thread to count on, and a caller asking this question wants the answer
    /// rather than a diagnostic.
    #[must_use]
    #[inline]
    pub const fn checked_mul(self, other: Self) -> Option<Self> {
        let rounded = round_shift(self.0 as i128 * other.0 as i128);
        if rounded > i64::MAX as i128 || rounded < i64::MIN as i128 {
            None
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the branches above establish the value is in range"
            )]
            let narrowed = rounded as i64;
            Some(Self(narrowed))
        }
    }
}

/// Shift a 128-bit product right by the fractional bits, rounding to nearest
/// with ties away from zero.
#[inline]
pub(crate) const fn round_shift(product: i128) -> i128 {
    // Symmetric, and without a branch on the sign — which in real data is a
    // coin toss, and a mispredicted one costs more than the multiply.
    // Adding half and flooring rounds ties upward: away from zero for a
    // positive value, towards it for a negative one. Taking one more raw
    // unit off a negative value first turns its ties the other way, and
    // `product >> 127` is exactly that: -1 below zero, 0 otherwise.
    //
    // A product of two `i64`s is below 2^126 in magnitude, so nothing here
    // can overflow.
    let half = 1i128 << (FRAC_BITS - 1);
    (product + half + (product >> 127)) >> FRAC_BITS
}

/// Divide, rounding to nearest with ties away from zero.
#[inline]
pub(crate) const fn round_div(numerator: i64, denominator: i64) -> i64 {
    let (magnitude, negative) = match (numerator < 0, denominator < 0) {
        (false, false) => (numerator / denominator, false),
        (true, true) => ((-numerator) / (-denominator), false),
        (true, false) => ((-numerator) / denominator, true),
        (false, true) => (numerator / (-denominator), true),
    };
    let remainder = (numerator % denominator).abs();
    let half = denominator.abs() / 2;
    let rounded = if remainder * 2 >= denominator.abs() && half >= 0 {
        magnitude + 1
    } else {
        magnitude
    };
    if negative { -rounded } else { rounded }
}

/// The 128-bit form of [`round_div`].
#[inline]
pub(crate) const fn round_div_i128(numerator: i128, denominator: i128) -> i128 {
    let negative = (numerator < 0) != (denominator < 0);
    let num = if numerator < 0 { -numerator } else { numerator };
    let den = if denominator < 0 {
        -denominator
    } else {
        denominator
    };
    let quotient = num / den;
    let rounded = if (num % den) * 2 >= den {
        quotient + 1
    } else {
        quotient
    };
    if negative { -rounded } else { rounded }
}

/// Bring a 128-bit result back to an `i64`, saturating and counting.
#[inline]
pub(crate) fn narrow(value: i128) -> i64 {
    if value > i128::from(i64::MAX) {
        saturation::record();
        i64::MAX
    } else if value < i128::from(i64::MIN) {
        saturation::record();
        i64::MIN
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the branches above establish the value is in range"
        )]
        let narrowed = value as i64;
        narrowed
    }
}

impl Add for Fixed {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        let Some(sum) = self.0.checked_add(other.0) else {
            saturation::record();
            return if self.0 > 0 { Self::MAX } else { Self::MIN };
        };
        Self(sum)
    }
}

impl Sub for Fixed {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        let Some(difference) = self.0.checked_sub(other.0) else {
            saturation::record();
            return if self.0 > 0 { Self::MAX } else { Self::MIN };
        };
        Self(difference)
    }
}

impl Neg for Fixed {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        let Some(negated) = self.0.checked_neg() else {
            saturation::record();
            return Self::MAX;
        };
        Self(negated)
    }
}

impl Mul for Fixed {
    type Output = Self;
    #[inline]
    fn mul(self, other: Self) -> Self {
        self.saturating_mul(other)
    }
}

impl Div for Fixed {
    type Output = Self;
    #[inline]
    fn div(self, other: Self) -> Self {
        self.saturating_div(other)
    }
}

#[cfg(test)]
mod floor_tests {
    use super::Fixed;

    /// **Floor and truncation differ below zero, and that is the whole
    /// point of the pair.** `trunc_int` maps both `-0.5` and `+0.5` to
    /// zero, so a lattice built on it fuses the two cells either side of
    /// the origin; `floor_int` maps `-0.5` to `-1`.
    ///
    /// Probed by delegating `floor_int` to `trunc_int`: every negative
    /// fractional case below names the value it got.
    #[test]
    fn floor_rounds_toward_negative_infinity() {
        let cases = [
            (Fixed::from_ratio(1, 2), 0, 0),
            (Fixed::from_ratio(-1, 2), -1, 0),
            (Fixed::from_ratio(3, 2), 1, 1),
            (Fixed::from_ratio(-3, 2), -2, -1),
            (Fixed::from_int(2), 2, 2),
            (Fixed::from_int(-2), -2, -2),
            (Fixed::ZERO, 0, 0),
            (Fixed::EPSILON, 0, 0),
            (Fixed::ZERO - Fixed::EPSILON, -1, 0),
        ];
        for (value, floor, trunc) in cases {
            assert_eq!(value.floor_int(), floor, "floor of {value:?}");
            assert_eq!(value.trunc_int(), trunc, "truncation of {value:?}");
        }
    }

    /// The defining property, over a spread that crosses zero: the floor
    /// is the greatest whole number not above the value, so the value
    /// minus its floor lies in `[0, 1)`.
    ///
    /// Probed the same way: the negative half of the range reports a
    /// remainder of `-1 .. 0`.
    #[test]
    fn a_value_stands_no_less_than_its_floor_and_less_than_one_above_it() {
        let step = Fixed::from_ratio(1, 7);
        let mut value = Fixed::from_int(-4);
        for _ in 0..60 {
            let floor = i32::try_from(value.floor_int()).expect("the range is small");
            let over = value - Fixed::from_int(floor);
            assert!(
                over >= Fixed::ZERO && over < Fixed::ONE,
                "{value:?} stands {over:?} above its floor of {floor}"
            );
            value += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Fixed, round_div};
    use crate::saturations;

    #[test]
    fn absolute_value_saturates_at_the_bottom_of_the_range() {
        assert_eq!(Fixed::from_int(-3).abs(), Fixed::from_int(3));
        assert_eq!(Fixed::from_int(3).abs(), Fixed::from_int(3));
        assert_eq!(Fixed::ZERO.abs(), Fixed::ZERO);
        // MIN has no positive counterpart, which is the one input where
        // this cannot answer exactly.
        let before = saturations();
        assert_eq!(Fixed::MIN.abs(), Fixed::MAX);
        assert_eq!(saturations().0, before.0 + 1, "the clamp must be counted");
    }

    #[test]
    fn signum_reports_whole_units() {
        assert_eq!(Fixed::from_int(-9).signum(), Fixed::from_int(-1));
        assert_eq!(Fixed::ZERO.signum(), Fixed::ZERO);
        assert_eq!(Fixed::from_ratio(1, 1000).signum(), Fixed::ONE);
    }

    #[test]
    fn min_max_and_clamp_agree_with_the_ordering() {
        let low = Fixed::from_int(-2);
        let high = Fixed::from_int(5);
        assert_eq!(low.min(high), low);
        assert_eq!(low.max(high), high);
        assert_eq!(Fixed::from_int(9).clamp(low, high), high);
        assert_eq!(Fixed::from_int(-9).clamp(low, high), low);
        assert_eq!(Fixed::from_int(1).clamp(low, high), Fixed::from_int(1));
    }

    #[test]
    #[should_panic(expected = "Fixed::clamp needs low <= high")]
    fn clamp_refuses_an_inverted_range() {
        let _ = Fixed::ZERO.clamp(Fixed::ONE, Fixed::ZERO);
    }

    #[test]
    #[should_panic(expected = "Fixed::from_ratio needs a nonzero denominator")]
    fn a_ratio_over_zero_is_refused() {
        let _ = Fixed::from_ratio(1, 0);
    }

    #[test]
    #[should_panic(expected = "Fixed division by zero")]
    fn division_by_zero_is_refused() {
        let _ = Fixed::ONE.saturating_div(Fixed::ZERO);
    }

    #[test]
    #[should_panic(expected = "Fixed::sqrt of a negative value")]
    fn the_square_root_of_a_negative_is_refused() {
        let _ = Fixed::from_int(-1).sqrt();
    }

    /// The checked forms answer instead of clamping, which is what a caller
    /// wanting to handle overflow rather than be told about it asks for.
    #[test]
    fn the_checked_forms_report_rather_than_saturate() {
        assert_eq!(Fixed::ONE.checked_add(Fixed::ONE), Some(Fixed::from_int(2)));
        assert_eq!(Fixed::MAX.checked_add(Fixed::ONE), None);
        assert_eq!(Fixed::ONE.checked_sub(Fixed::ONE), Some(Fixed::ZERO));
        assert_eq!(Fixed::MIN.checked_sub(Fixed::ONE), None);
        assert_eq!(
            Fixed::from_int(3).checked_mul(Fixed::from_int(4)),
            Some(Fixed::from_int(12))
        );
        assert_eq!(Fixed::MAX.checked_mul(Fixed::MAX), None);

        // And they do not touch the counter: a caller asking the question
        // wants the answer, not a diagnostic about having asked.
        let before = saturations();
        let _ = Fixed::MAX.checked_add(Fixed::ONE);
        let _ = Fixed::MAX.checked_mul(Fixed::MAX);
        assert_eq!(saturations(), before);
    }

    /// The divisor a ray direction or a position difference produces is
    /// often zero, and that is data rather than a mistake — so there is a
    /// form that answers instead of asserting.
    #[test]
    fn checked_division_answers_where_the_asserting_form_refuses() {
        assert_eq!(
            Fixed::from_int(6).checked_div(Fixed::from_int(3)),
            Some(Fixed::from_int(2))
        );
        assert_eq!(Fixed::ONE.checked_div(Fixed::ZERO), None);
        assert_eq!(Fixed::ZERO.checked_div(Fixed::ZERO), None);
        // A quotient too large to represent is reported, not clamped.
        assert_eq!(Fixed::MAX.checked_div(Fixed::EPSILON), None);
        // Rounds the same way the asserting form does, so swapping between
        // them never changes a value.
        assert_eq!(
            Fixed::from_int(7).checked_div(Fixed::from_int(2)),
            Some(Fixed::from_int(7).saturating_div(Fixed::from_int(2)))
        );
        // And touches no counter: asking is not saturating.
        let before = saturations();
        let _ = Fixed::MAX.checked_div(Fixed::EPSILON);
        let _ = Fixed::ONE.checked_div(Fixed::ZERO);
        assert_eq!(saturations(), before);
    }

    #[test]
    fn subtraction_and_negation_saturate_at_both_ends() {
        assert_eq!(Fixed::from_int(5) - Fixed::from_int(3), Fixed::from_int(2));
        assert_eq!(-Fixed::from_int(3), Fixed::from_int(-3));
        let before = saturations();
        assert_eq!(Fixed::MAX - Fixed::MIN, Fixed::MAX);
        assert_eq!(-Fixed::MIN, Fixed::MAX);
        assert_eq!(saturations().0, before.0 + 2);
    }

    /// The whole and fractional parts of a negative value both carry the
    /// sign, which is the convention `i64` division already has and the one
    /// a reader will assume.
    #[test]
    fn the_parts_of_a_negative_value_carry_its_sign() {
        let value = Fixed::from_ratio(-7, 2);
        assert_eq!(value.trunc_int(), -3);
        assert_eq!(value.fract(), Fixed::from_ratio(-1, 2));
    }

    /// Ratios round to nearest with ties away from zero, symmetrically, so
    /// a negative constant is the negation of its positive twin.
    #[test]
    fn ratios_round_symmetrically() {
        assert_eq!(Fixed::from_ratio(-981, 100), -Fixed::from_ratio(981, 100));
        assert_eq!(Fixed::from_ratio(981, -100), -Fixed::from_ratio(981, 100));
        assert_eq!(Fixed::from_ratio(1, 2), Fixed::from_bits(1 << 15));
    }

    /// The rounding helper on its own, over the sign quadrants and the tie,
    /// because every constructor and both of the rounded operators go
    /// through one of these.
    #[test]
    fn the_rounding_helper_is_symmetric_and_rounds_ties_away_from_zero() {
        assert_eq!(round_div(7, 2), 4);
        assert_eq!(round_div(-7, 2), -4);
        assert_eq!(round_div(7, -2), -4);
        assert_eq!(round_div(-7, -2), 4);
        assert_eq!(round_div(5, 2), 3, "a tie rounds away from zero");
        assert_eq!(round_div(-5, 2), -3, "and symmetrically");
        assert_eq!(round_div(4, 2), 2, "an exact quotient is untouched");
    }

    /// The operators are the ergonomic surface and the named forms are the
    /// documented ones; nothing but this asserts they are the same
    /// arithmetic. A `Mul` that reached for the shift while
    /// `saturating_mul` rounded would pass every other test in this file.
    #[test]
    fn the_operators_delegate_to_the_named_forms() {
        let a = Fixed::from_ratio(7, 3);
        let b = Fixed::from_ratio(-11, 5);
        assert_eq!(a * b, a.saturating_mul(b));
        assert_eq!(a / b, a.saturating_div(b));
        assert_eq!(a + b, Fixed::from_bits(a.to_bits() + b.to_bits()));
        assert_eq!(a - b, Fixed::from_bits(a.to_bits() - b.to_bits()));
        // And the operators saturate, since they are the same code path.
        assert_eq!(Fixed::MAX * Fixed::MAX, Fixed::MAX);
    }

    /// Division and the square root each have a 64-bit path for ordinary
    /// magnitudes and a 128-bit one for the rest. They must be the same
    /// function: a value that crosses the threshold between two steps of a
    /// simulation may not change how it rounds.
    #[test]
    fn the_narrow_and_wide_paths_agree_across_their_threshold() {
        let edge = 1i64 << 47;
        let numerators = [
            0,
            1,
            -1,
            65_535,
            -65_537,
            123_456_789,
            edge - 1,
            edge,
            edge + 1,
            -(edge - 1),
            -edge,
            i64::MAX,
            i64::MIN + 1,
        ];
        let denominators = [
            1,
            -1,
            2,
            3,
            -7,
            65_536,
            65_537,
            -98_765,
            edge,
            i64::MAX,
            i64::MIN,
        ];
        for a in numerators {
            for b in denominators {
                let reference =
                    super::narrow(super::round_div_i128(i128::from(a) << 16, i128::from(b)));
                assert_eq!(
                    Fixed::from_bits(a)
                        .saturating_div(Fixed::from_bits(b))
                        .to_bits(),
                    reference,
                    "{a} / {b}"
                );
            }
        }
        for raw in [
            0,
            1,
            2,
            65_535,
            65_536,
            1 << 40,
            edge - 1,
            edge,
            edge + 1,
            i64::MAX,
        ] {
            let reference = (u128::from(raw.cast_unsigned()) << 16).isqrt();
            assert_eq!(
                u128::from(Fixed::from_bits(raw).sqrt().to_bits().cast_unsigned()),
                reference,
                "sqrt of {raw}"
            );
        }
    }

    /// The product's rounding is written without a branch on the sign. It
    /// must be the same function as the plain statement of the rule: round
    /// the magnitude half up, then restore the sign.
    #[test]
    fn the_branchless_rounding_is_the_symmetric_rule() {
        let plain = |product: i128| {
            let half = 1i128 << 15;
            if product >= 0 {
                (product + half) >> 16
            } else {
                -((-product + half) >> 16)
            }
        };
        let mut product = -400_000i128;
        while product <= 400_000 {
            assert_eq!(super::round_shift(product), plain(product), "{product}");
            product += 1;
        }
        for big in [
            1i128 << 80,
            (1 << 126) - 1,
            (1 << 100) + 32_768,
            (1 << 100) + 32_767,
        ] {
            assert_eq!(super::round_shift(big), plain(big));
            assert_eq!(super::round_shift(-big), plain(-big));
        }
    }

    /// Division saturates like everything else rather than wrapping.
    #[test]
    fn division_saturates_when_the_quotient_does_not_fit() {
        let before = saturations();
        assert_eq!(Fixed::MAX.saturating_div(Fixed::EPSILON), Fixed::MAX);
        assert_eq!(saturations().0, before.0 + 1);
    }
}
