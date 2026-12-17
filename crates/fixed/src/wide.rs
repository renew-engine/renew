//! Products that have not been narrowed yet.

use crate::Fixed;

/// The fractional bits of a [`Fixed`].
const FRAC_BITS: u32 = 16;

/// A product of two [`Fixed`] values, kept at full width: Q95.32 in an `i128`.
///
/// # Why this exists
///
/// [`Fixed::saturating_mul`] narrows its `i128` product back to an `i64`,
/// which is right for arithmetic that stays in the world and wrong for
/// geometry that squares things twice. Ray-versus-sphere forms `b² − 4ac`
/// where `a` and `c` are themselves squared lengths; at ordinary game scales
/// `a·c` overflows a `Fixed` long before the ray does anything unusual, and
/// the result saturates — deterministically, and to the wrong number.
///
/// So the narrowing is deferred. A product of two full-range `Fixed` values
/// needs 126 bits and an `i128` holds 127, which means **a single `wide_mul`
/// can never overflow**, for any inputs at all. Sums of a few of them cannot
/// either at any scale a world reaches.
///
/// # Contract
///
/// - **32 fractional bits**, being the sum of its operands' sixteen. That is
///   not an implementation detail: it is why [`Wide::sqrt`] needs no shift.
/// - **Ordering is exact**, so comparing two products — which is most of what
///   geometry does with them — never rounds at all.
/// - **Narrowing is explicit**, and says whether it lost anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Wide(i128);

impl Wide {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// The raw Q95.32 pattern.
    ///
    /// There is no `from_bits` counterpart, deliberately. A `Wide` is an
    /// intermediate rather than state: it is produced by a multiply and
    /// consumed by a root, a comparison or a narrowing, and nothing
    /// serialises one. An unused constructor is a promise to keep working
    /// that nobody asked for.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> i128 {
        self.0
    }

    /// −1, 0 or 1.
    #[must_use]
    #[inline]
    pub const fn signum(self) -> i32 {
        self.0.signum() as i32
    }

    /// The square root, as a [`Fixed`].
    ///
    /// **No shift, and that is the point of 32 fractional bits.** A `Wide`
    /// holding the real value `v` has raw pattern `v · 2³²`, whose integer
    /// square root is `√v · 2¹⁶` — exactly a `Fixed`'s raw pattern. Squaring
    /// and then rooting therefore loses nothing to scaling, where the
    /// narrow path had to shift left by sixteen first and could overflow
    /// doing it.
    ///
    /// Floor-exact, by `u128::isqrt`'s own contract.
    ///
    /// # Panics
    ///
    /// If negative. See [`Wide::checked_sqrt`].
    #[must_use]
    #[inline]
    pub fn sqrt(self) -> Fixed {
        assert!(self.0 >= 0, "Wide::sqrt of a negative value");
        self.checked_sqrt().unwrap_or(Fixed::ZERO)
    }

    /// The square root, or `None` if negative — which a discriminant is,
    /// routinely, and which is a miss rather than a mistake.
    #[must_use]
    #[inline]
    pub fn checked_sqrt(self) -> Option<Fixed> {
        if self.0 < 0 {
            return None;
        }
        // A squared length below 2^64 — anything shorter than 65 536 units —
        // takes a 64-bit root: the same floor, several times cheaper.
        if let Ok(small) = u64::try_from(self.0) {
            return Some(Fixed::from_bits(small.isqrt().cast_signed()));
        }
        #[expect(clippy::cast_sign_loss, reason = "non-negative by the check above")]
        let root = (self.0 as u128).isqrt();

        // **A root below 2^64 does not fit an `i64`, and this cast was written
        // as though it did.** Squared lengths above about 2^126 have roots
        // above `i64::MAX`, and casting those produced a *negative* length — a
        // distance less than nothing, returned silently by a function named
        // `checked_`. Reachable from `Vec2::length` at coordinates beyond the
        // documented world bounds, which is where a caller has least reason to
        // expect a wrong answer and most reason to expect a saturated one.
        //
        // This crate promises that overflow saturates in every profile and is
        // counted, never wraps. So it saturates, and it is counted.
        if root > i64::MAX as u128 {
            crate::saturation::record();
            return Some(Fixed::from_bits(i64::MAX));
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "bounded by the saturation check immediately above"
        )]
        let narrowed = root as i64;
        Some(Fixed::from_bits(narrowed))
    }

    /// Back to a [`Fixed`], or `None` if it will not fit.
    #[must_use]
    #[inline]
    pub const fn checked_narrow(self) -> Option<Fixed> {
        let rounded = round_shift(self.0);
        if rounded > i64::MAX as i128 || rounded < i64::MIN as i128 {
            None
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the branches above establish the value is in range"
            )]
            let narrowed = rounded as i64;
            Some(Fixed::from_bits(narrowed))
        }
    }

    /// Back to a [`Fixed`], saturating (and counting) if it will not fit.
    /// Rounds like [`Wide::checked_narrow`].
    #[must_use]
    #[inline]
    pub fn saturating_narrow(self) -> Fixed {
        Fixed::from_bits(crate::scalar::narrow(round_shift(self.0)))
    }

    /// From a [`Fixed`], exactly: the same value at the wider scale.
    #[must_use]
    #[inline]
    pub const fn from_fixed(value: Fixed) -> Self {
        Self((value.to_bits() as i128) << FRAC_BITS)
    }

    /// Whether the value is below zero.
    #[must_use]
    #[inline]
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// The ratio of two products, as a [`Fixed`]: `self / denominator`,
    /// rounded to nearest. `None` for a zero denominator; a quotient that
    /// does not fit saturates and is counted.
    ///
    /// The way a projection parameter or a time of impact is formed without
    /// narrowing either product first — `a.dot_wide(b).ratio(b.dot_wide(b))`.
    #[must_use]
    pub fn ratio(self, denominator: Self) -> Option<Fixed> {
        if denominator.0 == 0 {
            return None;
        }
        Some(crate::raw::fixed(crate::raw::ratio_q16(
            self.0,
            denominator.0,
        )))
    }

    /// Divided by a [`Fixed`], rounded to nearest. `None` for a zero divisor;
    /// a quotient that does not fit saturates and is counted.
    #[must_use]
    pub fn div_fixed(self, divisor: Fixed) -> Option<Fixed> {
        if divisor.to_bits() == 0 {
            return None;
        }
        Some(crate::raw::fixed(crate::raw::ratio_shifted(
            self.0,
            i128::from(divisor.to_bits()),
            0,
        )))
    }
}

/// Shift a Q95.32 value down to Q47.16, rounding to nearest, ties away from
/// zero — the same rule the scalar multiply uses, so a value that travels the
/// wide path and one that does not agree.
///
/// The adds saturate: a `Wide` that has itself saturated sits at the very end
/// of the 128-bit range, where adding the rounding half would otherwise
/// overflow — a panic in a debug build and a wrap in a release one, on the
/// path that exists to report an overflow cleanly.
#[inline]
const fn round_shift(value: i128) -> i128 {
    // Half for the rounding, less one raw unit for a negative value so that
    // its ties go away from zero too; see the scalar multiply's rounding.
    let half = 1i128 << (FRAC_BITS - 1);
    value.saturating_add(half + (value >> 127)) >> FRAC_BITS
}

impl Fixed {
    /// Multiply without narrowing, so nothing can overflow.
    ///
    /// The form to reach for when the product is itself going to be squared,
    /// summed with other products, or only compared — which covers most of
    /// what collision detection does with a multiply.
    #[must_use]
    #[inline]
    pub const fn wide_mul(self, other: Self) -> Wide {
        Wide(self.to_bits() as i128 * other.to_bits() as i128)
    }
}

/// Saturate, and count it — the same contract the narrow arithmetic has.
///
/// A `Wide` sum that overflowed and clamped in silence would matter more here
/// than anywhere else: this type exists so geometry can stop worrying about
/// overflow, and a caller asserting the saturation count is zero across a
/// step would be told nothing about the path it was told to use.
///
/// Reachable rather than theoretical: three squared full-range products
/// summed is 3·2¹²⁶, which an `i128` does not hold.
#[inline]
fn counted(value: i128, saturated: bool) -> Wide {
    if saturated {
        crate::saturation::record();
    }
    Wide(value)
}

impl core::ops::Add for Wide {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        match self.0.checked_add(other.0) {
            Some(value) => counted(value, false),
            None => counted(if self.0 > 0 { i128::MAX } else { i128::MIN }, true),
        }
    }
}

impl core::ops::Sub for Wide {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        match self.0.checked_sub(other.0) {
            Some(value) => counted(value, false),
            None => counted(if self.0 > 0 { i128::MAX } else { i128::MIN }, true),
        }
    }
}

impl core::ops::Neg for Wide {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        match self.0.checked_neg() {
            Some(value) => counted(value, false),
            None => counted(i128::MAX, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Wide;
    use crate::Fixed;

    #[test]
    fn a_product_of_two_extremes_does_not_overflow() {
        // The case the narrow multiply saturates on, and this one cannot.
        let wide = Fixed::MAX.wide_mul(Fixed::MAX);
        assert!(wide.to_bits() > 0, "the product stayed positive");
        assert_eq!(wide.checked_narrow(), None, "and it does not fit a Fixed");
        // Which is the whole point: it is representable here and reportable
        // there, rather than clamped in silence.
        assert_eq!(Fixed::MIN.wide_mul(Fixed::MAX).signum(), -1);
    }

    #[test]
    fn squaring_then_rooting_returns_the_value() {
        for units in [1i32, 2, 7, 100, 4096, 1_000_000] {
            let value = Fixed::from_int(units);
            let root = value.wide_mul(value).sqrt();
            assert_eq!(root, value, "sqrt of {units} squared should be {units}");
        }
    }

    /// The scaling property the type exists for: no shift between squaring
    /// and rooting, so nothing overflows on the way.
    #[test]
    fn rooting_works_at_magnitudes_the_narrow_path_cannot_reach() {
        // A value whose square does not fit a Fixed at all.
        let big = Fixed::from_int(100_000_000);
        assert_eq!(
            big.wide_mul(big).checked_narrow(),
            None,
            "square does not fit"
        );
        // And yet its root comes back exactly.
        assert_eq!(big.wide_mul(big).sqrt(), big);
    }

    #[test]
    fn narrowing_rounds_the_way_the_scalar_multiply_does() {
        // A value that travels the wide path and one that does not must
        // agree, or the two multiplies are different arithmetic.
        for (a, b) in [(3, 7), (-3, 7), (3, -7), (-3, -7), (1, 3), (-1, 3)] {
            let x = Fixed::from_ratio(a, 4);
            let y = Fixed::from_ratio(b, 8);
            assert_eq!(
                x.wide_mul(y).checked_narrow(),
                Some(x.saturating_mul(y)),
                "wide and narrow multiply disagreed on {a}/4 * {b}/8"
            );
        }
    }

    /// The counter must see a wide saturation, or a caller's assertion about
    /// a step's saturation count is blind to the path this type provides.
    #[test]
    fn a_wide_overflow_is_counted_like_a_narrow_one() {
        let huge = Fixed::MAX.wide_mul(Fixed::MAX);
        let before = crate::saturations();
        let _ = huge + huge + huge;
        assert!(
            crate::saturations().0 > before.0,
            "a wide sum that overflowed reported nothing"
        );
        // And an ordinary sum reports nothing, so the counter means something.
        let small = Fixed::ONE.wide_mul(Fixed::ONE);
        let quiet = crate::saturations();
        let _ = small + small - small;
        assert_eq!(crate::saturations(), quiet);

        // Subtraction and negation too, since each has its own arm and a
        // counter fitted to one of three operations reports a third of the
        // truth.
        let very_negative = Fixed::MIN.wide_mul(Fixed::MAX);
        let floored = very_negative + very_negative + very_negative;
        let before_sub = crate::saturations();
        let _ = floored - huge;
        assert!(
            crate::saturations().0 > before_sub.0,
            "a wide subtraction that overflowed reported nothing"
        );
        let before_neg = crate::saturations();
        let _ = -floored;
        assert!(
            crate::saturations().0 > before_neg.0,
            "negating the bottom of the range reported nothing"
        );
    }

    #[test]
    fn a_negative_value_has_no_root_and_says_so() {
        let negative = Fixed::from_int(-1).wide_mul(Fixed::from_int(1));
        assert_eq!(negative.checked_sqrt(), None);
        assert_eq!(negative.signum(), -1);
        assert_eq!(Wide::ZERO.signum(), 0);
        assert_eq!(Wide::ZERO.sqrt(), Fixed::ZERO);
    }

    #[test]
    #[should_panic(expected = "Wide::sqrt of a negative value")]
    fn the_asserting_root_refuses_a_negative() {
        let _ = Fixed::from_int(-1).wide_mul(Fixed::ONE).sqrt();
    }

    /// Sums and differences, which is what a discriminant is.
    #[test]
    fn wide_values_add_subtract_and_order() {
        let two = Fixed::from_int(2);
        let three = Fixed::from_int(3);
        let six = two.wide_mul(three);
        let four = two.wide_mul(two);
        assert!(six > four);
        assert_eq!((six - four).checked_narrow(), Some(Fixed::from_int(2)));
        assert_eq!((four + four).checked_narrow(), Some(Fixed::from_int(8)));
        assert_eq!((-six).signum(), -1);
        // Ordering is exact, which is what makes comparing products safe.
        assert_eq!(six.max(four), six);
    }
}
