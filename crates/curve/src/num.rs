//! How this crate treats numbers no sane caller would pass.
//!
//! Every public function here is total: whatever `f32` it is given, it
//! returns in bounded time without panicking. The rules are the same
//! everywhere, and are applied where a number enters:
//!
//! - A **time step** that is not finite, or is negative, counts as
//!   zero: no time passes, and state is left as it was.
//! - A **duration**, period or time constant that is not a number, or
//!   is negative, counts as zero (instant); positive infinity means
//!   "never".
//! - A **normalised position** (an easing's `t`, a gradient's `t`) that
//!   is not a number counts as zero.
//! - A **sample time or coordinate** that is not finite is replaced by
//!   a stated default (a curve's start time, zero for noise).

/// A clamp that cannot panic.
///
/// `f32::clamp` panics when its bounds are reversed or not numbers,
/// and the bounds in this crate often come from authored data. This
/// form takes the lower bound first and lets the upper bound win a
/// disagreement; a bound that is not a number is ignored, and a value
/// that is not a number becomes the lower bound.
pub(crate) trait Bound {
    /// `self` limited to `[low, high]`.
    fn bound(self, low: f32, high: f32) -> f32;
}

impl Bound for f32 {
    fn bound(self, low: f32, high: f32) -> f32 {
        self.max(low).min(high)
    }
}

/// The most events of one kind a single update reports — timer fires,
/// tween loops. A count is something callers loop over; an absurd time
/// step must not turn into billions of iterations.
pub(crate) const MAX_COUNT: u32 = 1_000_000;

/// A time step made safe: finite and positive, or zero.
#[inline]
pub(crate) fn step(dt: f32) -> f32 {
    if dt.is_finite() && dt > 0.0 { dt } else { 0.0 }
}

/// A duration made safe: positive (possibly infinite), or zero.
#[inline]
pub(crate) fn span(duration: f32) -> f32 {
    if duration > 0.0 { duration } else { 0.0 }
}

/// Whether `value` is greater than `bound`. Spelled as a function so
/// that its negation reads plainly where a number that is not a number
/// must fall on the "not greater" side.
#[inline]
pub(crate) fn exceeds(value: f32, bound: f32) -> bool {
    value > bound
}

/// `value` if it is finite, otherwise `fallback`.
#[inline]
pub(crate) fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// An `f64` result brought back to `f32`, saturating at the largest
/// finite `f32` on either side; not-a-number becomes 0. For arithmetic
/// on finite `f32`s whose exact result can lie beyond `f32`'s range —
/// a difference of two large values, a slope over a tiny interval.
#[inline]
pub(crate) fn saturate(value: f64) -> f32 {
    if value.is_nan() {
        return 0.0;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the value was limited to f32's finite range on the line above"
    )]
    let narrow = value.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32;
    narrow
}

/// `a + (b − a)·t` that cannot overflow: finite `a`, `b` and a `t` in
/// `[0, 1]` always give a finite answer between them.
#[inline]
pub(crate) fn mix(a: f32, b: f32, t: f32) -> f32 {
    let quick = a + (b - a) * t;
    if quick.is_finite() {
        quick
    } else {
        let (a, b, t) = (f64::from(a), f64::from(b), f64::from(t));
        saturate(a + (b - a) * t)
    }
}

/// A normalised position limited to `[0, 1]`; not-a-number becomes 0.
/// The maths crate's own total clamp, under the name this crate reads
/// it by.
#[inline]
pub(crate) fn unit(t: f32) -> f32 {
    renew_math::clamp01(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitisers_map_every_bad_number_to_their_stated_default() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, -0.0] {
            assert_eq!(step(bad).to_bits(), 0.0f32.to_bits(), "{bad}");
        }
        assert!((step(0.25) - 0.25).abs() < f32::EPSILON);
        assert_eq!(span(f32::NAN).to_bits(), 0.0f32.to_bits());
        assert_eq!(span(-3.0).to_bits(), 0.0f32.to_bits());
        assert!(span(f32::INFINITY).is_infinite());
        assert_eq!(unit(f32::NAN).to_bits(), 0.0f32.to_bits());
        assert!((unit(7.0) - 1.0).abs() < f32::EPSILON && unit(-7.0).abs() < f32::EPSILON);
        assert!((finite_or(f32::NAN, 2.0) - 2.0).abs() < f32::EPSILON);
        // Reversed and NaN bounds: no panic, the upper bound wins.
        assert!((5.0f32.bound(3.0, 1.0) - 1.0).abs() < f32::EPSILON);
        assert!((5.0f32.bound(f32::NAN, f32::NAN) - 5.0).abs() < f32::EPSILON);
        assert!((f32::NAN.bound(2.0, 4.0) - 2.0).abs() < f32::EPSILON);
        // Results beyond the range saturate; a blend of the extremes
        // stays between them.
        assert_eq!(saturate(1.0e300), f32::MAX);
        assert_eq!(saturate(-1.0e300), -f32::MAX);
        assert_eq!(saturate(f64::NAN).to_bits(), 0.0f32.to_bits());
        for t in [0.0, 0.25, 0.5, 1.0] {
            let blended = mix(-3.0e38, 3.0e38, t);
            assert!(
                blended.is_finite() && blended.abs() <= 3.0e38,
                "{t}: {blended}"
            );
        }
        assert!((mix(2.0, 4.0, 0.5) - 3.0).abs() < f32::EPSILON);
    }
}
