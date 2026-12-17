//! Authoring values and their baked forms.
//!
//! Emitter parameters are the curve crate's own types —
//! [`MinMaxCurve`] for scalars, [`MinMaxGradient`] for colours,
//! [`Curve`] and [`Gradient`] where a single shape is meant — so an
//! effect is authored with the same curves as everything else in the
//! engine. This module adds the few shorthands effect descriptions use
//! constantly, and (crate-private) the fixed lookup tables every
//! per-particle evaluation reads instead of the curves themselves.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "table indices are small non-negative integers by construction"
)]

use renew_curve::{Curve, Gradient, MinMaxCurve, MinMaxGradient};
use renew_math::Color;

/// Entries in a baked lookup table: 255 linear segments over a
/// particle's life (or a ribbon's length). A curve feature narrower than
/// about 1/255 of the range — a 4 ms flash on a one-second particle — is
/// smoothed by the table; anything broader is followed to within the
/// curve's own curvature over one segment.
pub(crate) const LUT: usize = 256;

/// A curve as a scalar parameter, unscaled: shorthand for
/// [`MinMaxCurve::Curve`].
#[must_use]
pub fn over(curve: Curve<f32>) -> MinMaxCurve {
    MinMaxCurve::Curve { curve, scale: 1.0 }
}

/// A curve that rises from zero to one over the first `attack` of
/// `0.0..=1.0`, holds, and falls back to zero over the last `release`
/// — the envelope most alpha curves are. A NaN `attack` or `release`
/// reads as zero; both are clamped into `0.0..=1.0` and the release to
/// what the attack leaves.
#[must_use]
pub fn fade_in_out(attack: f32, release: f32) -> Curve<f32> {
    let unit = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    let attack = unit(attack);
    let release = unit(release).min(1.0 - attack);
    Curve::from_points(&[(0.0, 0.0), (attack, 1.0), (1.0 - release, 1.0), (1.0, 0.0)])
}

/// The most samples [`sampled`] takes.
pub const MAX_SAMPLES: usize = 1 << 16;

/// A curve over `0.0..=1.0` through `samples` evenly spaced values of
/// `function` (at least two, at most [`MAX_SAMPLES`]), joined by
/// straight segments.
#[must_use]
pub fn sampled(samples: usize, mut function: impl FnMut(f32) -> f32) -> Curve<f32> {
    let samples = samples.clamp(2, MAX_SAMPLES);
    let points: Vec<(f32, f32)> = (0..samples)
        .map(|index| {
            let time = index as f32 / (samples - 1) as f32;
            (time, function(time))
        })
        .collect();
    Curve::from_points(&points)
}

/// One colour as a colour parameter, from linear RGBA with straight
/// alpha.
#[must_use]
pub fn color(rgba: [f32; 4]) -> MinMaxGradient {
    MinMaxGradient::Color(Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]))
}

/// A random blend of two colours per particle, as a colour parameter.
#[must_use]
pub fn color_between(low: [f32; 4], high: [f32; 4]) -> MinMaxGradient {
    MinMaxGradient::Between(
        Color::rgba(low[0], low[1], low[2], low[3]),
        Color::rgba(high[0], high[1], high[2], high[3]),
    )
}

/// A gradient from `start` at zero to `end` at one, from linear RGBA.
#[must_use]
pub fn gradient_two(start: [f32; 4], end: [f32; 4]) -> Gradient {
    Gradient::from_rgba(&[(0.0, start), (1.0, end)])
}

/// A gradient that is one colour throughout, from linear RGBA.
#[must_use]
pub fn gradient_solid(rgba: [f32; 4]) -> Gradient {
    Gradient::from_rgba(&[(0.0, rgba)])
}

/// `value` clamped into `0.0..=1.0`, with NaN read as zero.
#[inline]
pub(crate) fn saturate(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Component-wise blend of two colours.
#[inline]
pub(crate) fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

/// A parameter's colour as linear RGBA.
#[inline]
pub(crate) fn rgba_of(value: &MinMaxGradient, t: f32, random: f32) -> [f32; 4] {
    let color = value.evaluate(t, random);
    [color.r, color.g, color.b, color.a]
}

/// A particle's stable random number for one module: the particle's
/// seed mixed with the module's salt, mapped to `0.0..1.0`.
#[inline]
pub(crate) fn unit_hash(seed: u32, salt: u32) -> f32 {
    let mut x = seed ^ salt.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    (x >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// Where in a table a normalised time lands: the lower index and the
/// blend toward the next.
#[inline]
fn slot(t: f32) -> (usize, f32) {
    // NaN reads as zero (a killed particle's progress can be `inf * 0`).
    let x = saturate(t) * (LUT - 1) as f32;
    let index = (x as usize).min(LUT - 2);
    (index, x - index as f32)
}

/// A scalar parameter baked for the per-particle loop.
#[derive(Clone, Debug)]
pub(crate) struct ScalarLut {
    low: [f32; LUT],
    high: [f32; LUT],
    ranged: bool,
    /// The value when the parameter is one constant — the loop's fast
    /// path.
    pub constant: Option<f32>,
}

impl ScalarLut {
    pub fn bake(value: &MinMaxCurve) -> Self {
        let mut low = [0.0; LUT];
        let mut high = [0.0; LUT];
        for index in 0..LUT {
            let t = index as f32 / (LUT - 1) as f32;
            low[index] = value.evaluate(t, 0.0);
            high[index] = value.evaluate(t, 1.0);
        }
        let ranged = matches!(
            value,
            MinMaxCurve::Between(..) | MinMaxCurve::BetweenCurves { .. }
        );
        let constant = match value {
            MinMaxCurve::Constant(v) => Some(*v),
            _ => None,
        };
        Self {
            low,
            high,
            ranged,
            constant,
        }
    }

    /// The largest magnitude any particle can read from the table.
    pub fn max_abs(&self) -> f32 {
        self.low
            .iter()
            .chain(&self.high)
            .fold(0.0f32, |most, value| most.max(value.abs()))
    }

    /// A single curve, as a table.
    pub fn bake_curve(curve: &Curve<f32>) -> Self {
        let mut low = [0.0; LUT];
        for (index, out) in low.iter_mut().enumerate() {
            *out = curve.sample(index as f32 / (LUT - 1) as f32);
        }
        Self {
            low,
            high: low,
            ranged: false,
            constant: None,
        }
    }

    /// The value at `t` for a particle with seed `seed`; `salt` names
    /// the module so two modules do not share one draw.
    #[inline]
    pub fn eval(&self, t: f32, seed: u32, salt: u32) -> f32 {
        let (index, f) = slot(t);
        let a = self.low[index] + (self.low[index + 1] - self.low[index]) * f;
        if self.ranged {
            let b = self.high[index] + (self.high[index + 1] - self.high[index]) * f;
            a + (b - a) * unit_hash(seed, salt)
        } else {
            a
        }
    }
}

/// A colour parameter baked for the per-particle loop.
#[derive(Clone, Debug)]
pub(crate) struct ColorLut {
    low: Vec<[f32; 4]>,
    high: Vec<[f32; 4]>,
    ranged: bool,
    /// The table is indexed by the particle's random draw, not by time.
    by_random: bool,
}

impl ColorLut {
    pub fn bake(value: &MinMaxGradient) -> Self {
        if let MinMaxGradient::RandomOnGradient(gradient) = value {
            return Self {
                by_random: true,
                ..Self::bake_gradient(gradient)
            };
        }
        let sample = |random: f32| -> Vec<[f32; 4]> {
            (0..LUT)
                .map(|index| rgba_of(value, index as f32 / (LUT - 1) as f32, random))
                .collect()
        };
        Self {
            low: sample(0.0),
            high: sample(1.0),
            ranged: matches!(
                value,
                MinMaxGradient::Between(..) | MinMaxGradient::BetweenGradients(..)
            ),
            by_random: false,
        }
    }

    pub fn bake_gradient(gradient: &Gradient) -> Self {
        let table: Vec<[f32; 4]> = (0..LUT)
            .map(|index| gradient.sample_rgba(index as f32 / (LUT - 1) as f32))
            .collect();
        Self {
            high: table.clone(),
            low: table,
            ranged: false,
            by_random: false,
        }
    }

    #[inline]
    pub fn eval(&self, t: f32, seed: u32, salt: u32) -> [f32; 4] {
        let t = if self.by_random {
            unit_hash(seed, salt)
        } else {
            t
        };
        let (index, f) = slot(t);
        let a = lerp4(self.low[index], self.low[index + 1], f);
        if self.ranged {
            let b = lerp4(self.high[index], self.high[index + 1], f);
            lerp4(a, b, unit_hash(seed, salt))
        } else {
            a
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_baked_table_matches_the_curve_it_was_baked_from() {
        let curve = Curve::from_points(&[(0.0, 0.0), (0.3, 1.0), (1.0, 0.25)]);
        let lut = ScalarLut::bake(&over(curve.clone()));
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            assert!(
                (lut.eval(t, 1, 2) - curve.sample(t)).abs() < 0.02,
                "table and curve disagree at {t}"
            );
        }
    }

    #[test]
    fn a_ranged_value_stays_inside_its_range_and_is_stable_per_particle() {
        let lut = ScalarLut::bake(&MinMaxCurve::Between(2.0, 3.0));
        for seed in 0..200u32 {
            let value = lut.eval(0.4, seed, 7);
            assert!((2.0..=3.0).contains(&value), "{value} left the range");
            assert_eq!(value.to_bits(), lut.eval(0.9, seed, 7).to_bits());
        }
    }

    #[test]
    fn a_palette_gives_each_particle_one_colour_from_the_ramp() {
        let ramp = gradient_two([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
        let lut = ColorLut::bake(&MinMaxGradient::RandomOnGradient(ramp));
        let mut reds = 0;
        for seed in 0..200u32 {
            let early = lut.eval(0.1, seed, 3);
            assert_eq!(
                early,
                lut.eval(0.9, seed, 3),
                "the pick must not drift with age"
            );
            assert!(
                (early[0] + early[2] - 1.0).abs() < 1e-3,
                "off the ramp: {early:?}"
            );
            reds += u32::from(early[0] > 0.5);
        }
        assert!(
            (60..=140).contains(&reds),
            "the picks are not spread: {reds} of 200 red"
        );
    }

    #[test]
    fn hostile_numbers_make_sane_envelopes_and_tables() {
        for (attack, release) in [
            (f32::NAN, 0.1),
            (0.1, f32::NAN),
            (f32::INFINITY, f32::NEG_INFINITY),
            (-1.0, 2.0),
            (0.9, 0.9),
        ] {
            let curve = fade_in_out(attack, release);
            for step in 0..=20 {
                let v = curve.sample(step as f32 / 20.0);
                assert!(v.is_finite(), "fade_in_out({attack}, {release}) gave {v}");
            }
        }
        let lut = ScalarLut::bake(&MinMaxCurve::Constant(2.0));
        for t in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 5.0] {
            assert_eq!(lut.eval(t, 1, 2), 2.0);
        }
    }

    #[test]
    fn a_fast_envelope_survives_baking() {
        // A 0.5 % attack and release: a table of 64 entries read 0.3 at
        // the top of the hold.
        let lut = ScalarLut::bake(&over(fade_in_out(0.005, 0.005)));
        assert!((lut.eval(0.005, 0, 0) - 1.0).abs() < 0.3);
        assert!((lut.eval(0.02, 0, 0) - 1.0).abs() < 1.0e-3);
        assert!((lut.eval(0.98, 0, 0) - 1.0).abs() < 1.0e-3);
    }

    #[test]
    fn the_fade_envelope_starts_and_ends_at_zero() {
        let curve = fade_in_out(0.25, 0.25);
        assert!(curve.sample(0.0).abs() < 1e-6 && curve.sample(1.0).abs() < 1e-6);
        assert!((curve.sample(0.5) - 1.0).abs() < 1e-6);
        assert!((curve.sample(0.125) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_ranged_colour_table_blends_between_its_two_ends_by_the_random_number() {
        let lut = ColorLut::bake(&MinMaxGradient::Between(
            renew_math::Color::rgba(1.0, 0.0, 0.0, 1.0),
            renew_math::Color::rgba(0.0, 0.0, 1.0, 1.0),
        ));
        let low = lut.eval(0.5, 0, 0);
        let spread: Vec<f32> = (0..32).map(|seed| lut.eval(0.5, seed, 7)[0]).collect();
        assert!(spread.iter().all(|r| (0.0..=1.0).contains(r)));
        assert!(spread.iter().any(|r| *r > 0.7) && spread.iter().any(|r| *r < 0.3));
        assert!((0.0..=1.0).contains(&low[0]));
    }
}
