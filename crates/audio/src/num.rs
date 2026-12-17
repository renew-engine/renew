//! Arithmetic that cannot fail.
//!
//! Everything on the audio thread has to be total: a value that is not a
//! number, an infinity, or a pair of bounds the wrong way round must
//! produce *some* sane result rather than a panic, because a release
//! build aborts on one. `f32::clamp` panics on reversed or NaN bounds, so
//! nothing in this crate's signal path calls it; it calls [`Limit::limit`]
//! instead, and scrubs sample data with [`scrub`] wherever it enters a
//! stage that keeps state.

/// Samples from a file, a decoder or a generator are held to this
/// magnitude (+18 dBFS): far beyond anything meaningful, far below
/// anything that can overflow a mix.
pub(crate) const SAMPLE_LIMIT: f32 = 8.0;

/// A bus's signal is held to this magnitude (+60 dBFS) wherever it enters
/// a stage with memory, so no chain of gains can reach infinity.
pub(crate) const BUS_LIMIT: f32 = 1024.0;

/// The gain range of any single fader or send (±36 dB, either polarity).
pub(crate) const GAIN_LIMIT: f32 = 64.0;

/// A clamp that cannot panic.
pub(crate) trait Limit: Sized {
    /// `self` held to `lo..=hi`. A NaN `self` becomes `lo`; reversed
    /// bounds give `hi`; a NaN bound is ignored. Never panics.
    fn limit(self, lo: Self, hi: Self) -> Self;
}

impl Limit for f32 {
    #[inline]
    fn limit(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }
}

impl Limit for f64 {
    #[inline]
    fn limit(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }
}

/// `value` if it is a finite number, else `fallback`.
#[inline]
pub(crate) fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// A sample rate fit to design filters for: 1 kHz..768 kHz, and 48 kHz
/// for anything that is not a number.
#[inline]
pub(crate) fn rate(sample_rate: f32) -> f32 {
    if sample_rate.is_nan() {
        48_000.0
    } else {
        sample_rate.limit(1_000.0, 768_000.0)
    }
}

/// Magnitudes below this (-600 dBFS) are made exactly zero wherever a
/// sample is scrubbed. They are inaudible by hundreds of decibels, and
/// the smallest of them are subnormal floats, on which arithmetic can
/// cost many times a normal operation in every stage downstream (and in
/// whatever the device driver does after us). No flush-to-zero mode is
/// set on the audio thread — that would need `unsafe` and would change
/// the arithmetic of the caller's own code — so the crate flushes here.
pub(crate) const FLUSH_BELOW: f32 = 1.0e-30;

/// One sample made safe: NaN becomes silence, anything beyond `limit`
/// (infinities included) is held to it, and anything smaller than
/// [`FLUSH_BELOW`] (subnormals included) becomes exactly zero.
#[inline]
pub(crate) fn scrub(sample: f32, limit: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= limit {
        if magnitude < FLUSH_BELOW { 0.0 } else { sample }
    } else if sample.is_nan() {
        0.0
    } else {
        limit.copysign(sample)
    }
}

/// [`scrub`] over a buffer.
#[inline]
pub(crate) fn scrub_block(buffer: &mut [f32], limit: f32) {
    for sample in buffer {
        *sample = scrub(*sample, limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_numbers_come_out_sane_and_nothing_panics() {
        assert_eq!(f32::NAN.limit(1.0, 2.0), 1.0);
        assert_eq!(5.0_f32.limit(2.0, 1.0), 1.0);
        assert_eq!(5.0_f32.limit(f32::NAN, f32::NAN), 5.0);
        assert_eq!(f32::INFINITY.limit(-1.0, 1.0), 1.0);
        assert_eq!(f64::NEG_INFINITY.limit(-1.0, 1.0), -1.0);
        assert_eq!(scrub(f32::NAN, 8.0), 0.0);
        assert_eq!(scrub(f32::NEG_INFINITY, 8.0), -8.0);
        assert_eq!(scrub(3.0e38, 8.0), 8.0);
        assert_eq!(scrub(-0.5, 8.0), -0.5);
        // Too small to hear, and subnormal or near it: exactly zero.
        assert_eq!(scrub(1.0e-40, 8.0), 0.0);
        assert_eq!(scrub(-f32::MIN_POSITIVE, 8.0), 0.0);
        assert_eq!(scrub(2.0e-30, 8.0), 2.0e-30);
        assert_eq!(rate(f32::NAN), 48_000.0);
        assert_eq!(rate(0.0), 1_000.0);
        assert_eq!(rate(f32::INFINITY), 768_000.0);
        assert_eq!(finite_or(f32::INFINITY, 3.0), 3.0);
    }
}
