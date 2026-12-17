//! Measured error bounds for the transcendental functions.
//!
//! **This file uses floating point deliberately**, for the same reason
//! `angles.rs` does: the functions under test approximate transcendentals,
//! and the only honest statement of their error is against a reference.
//! The shipped code has no float; the measurement of it does.
//!
//! Each test sweeps its function over an irregular lattice, measures the
//! worst error, and asserts the bound the documentation states. The sweeps
//! are irregular on purpose — a sample in even steps of a table entry or a
//! power of two visits the easy points and certifies a number that is not
//! true.

use renew_fixed::{Angle, Fixed};

/// Raw units per whole number in `Fixed`.
const ONE: f64 = 65536.0;

/// Binary angle units in a full turn.
const FULL_TURN: f64 = 4_294_967_296.0;

/// The error of a `Fixed` against a real value, in units in the last place.
#[expect(
    clippy::cast_precision_loss,
    reason = "raw patterns here are below 2^53"
)]
fn ulps(got: Fixed, want: f64) -> f64 {
    (got.to_bits() as f64 - want * ONE).abs()
}

/// The error of an `Angle` against a value in turns, in binary angle units,
/// the short way round.
fn angle_units(got: Angle, want_turns: f64) -> f64 {
    // Wrapped by hand: the difference is within two turns, and the float
    // modulo is one of the methods this crate's lint file refuses.
    let mut difference = f64::from(got.to_bits()) - want_turns * FULL_TURN;
    while difference < 0.0 {
        difference += FULL_TURN;
    }
    while difference >= FULL_TURN {
        difference -= FULL_TURN;
    }
    difference.min(FULL_TURN - difference)
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 sine, cosine and tangent are the reference"
)]
fn the_precise_sine_and_cosine_are_within_half_a_unit_and_a_hair() {
    let (mut worst_angle, mut worst_radians, mut worst_tan) = (0.0f64, 0.0f64, 0.0f64);
    let mut bits = 0u32;
    for _ in 0..1_500_000 {
        let angle = Angle::from_bits(bits);
        let radians = f64::from(bits) / FULL_TURN * std::f64::consts::TAU;
        let (sin, cos) = angle.sin_cos_precise();
        worst_angle = worst_angle
            .max(ulps(sin, radians.sin()))
            .max(ulps(cos, radians.cos()));
        // The tangent away from its poles, where one unit of cosine is not
        // the whole answer.
        if radians.cos().abs() > 0.5 {
            worst_tan = worst_tan.max(ulps(angle.tan(), radians.tan()));
        }
        bits = bits.wrapping_add(2_863_311);
    }
    let mut raw = -700_001i64;
    while raw < 700_000 {
        let value = Fixed::from_bits(raw);
        let radians = raw as f64 / ONE;
        let (sin, cos) = value.sin_cos();
        worst_radians = worst_radians
            .max(ulps(sin, radians.sin()))
            .max(ulps(cos, radians.cos()));
        raw += 37;
    }
    println!(
        "sin_cos_precise worst {worst_angle:.4} ulp; Fixed::sin_cos worst {worst_radians:.4} ulp; tan worst {worst_tan:.4} ulp"
    );
    assert!(
        worst_angle <= 0.501,
        "Angle::sin_cos_precise: {worst_angle}"
    );
    assert!(worst_radians <= 0.501, "Fixed::sin_cos: {worst_radians}");
    assert!(worst_tan <= 0.51, "Angle::tan: {worst_tan}");
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 asin, acos and atan2 are the reference"
)]
fn the_inverse_functions_are_within_a_unit_of_angle() {
    let (mut worst_asin, mut worst_acos) = (0.0f64, 0.0f64);
    let mut raw = -65_536i64;
    while raw <= 65_536 {
        let x = Fixed::from_bits(raw);
        let real = raw as f64 / ONE;
        worst_asin = worst_asin.max(angle_units(
            Angle::asin(x),
            real.asin() / std::f64::consts::TAU,
        ));
        worst_acos = worst_acos.max(angle_units(
            Angle::acos(x),
            real.acos() / std::f64::consts::TAU,
        ));
        raw += 1;
    }
    let mut worst_atan2 = 0.0f64;
    let (mut y, mut x) = (-3_000_017i64, 1_999_993i64);
    for _ in 0..400_000 {
        if x != 0 || y != 0 {
            let got = Angle::atan2(Fixed::from_bits(y), Fixed::from_bits(x));
            let want = (y as f64).atan2(x as f64) / std::f64::consts::TAU;
            worst_atan2 = worst_atan2.max(angle_units(got, want));
        }
        // Two incommensurate strides through a square, so the pairs cover
        // every direction at many magnitudes.
        y = (y + 1_234_577).rem_euclid(6_000_029) - 3_000_017;
        x = (x + 987_659).rem_euclid(5_000_011) - 2_500_009;
    }
    // Radians out: the angle is good to a unit, and a radian's last place is
    // ten thousand of those, so this is the final rounding and nothing else.
    let mut worst_radians = 0.0f64;
    let mut raw = -65_536i64;
    while raw <= 65_536 {
        let real = raw as f64 / ONE;
        let value = Fixed::from_bits(raw);
        worst_radians = worst_radians
            .max(ulps(value.asin(), real.asin()))
            .max(ulps(value.acos(), real.acos()))
            .max(ulps(
                value.atan2(Fixed::from_bits(40_003)),
                real.atan2(40_003.0 / ONE),
            ));
        raw += 13;
    }
    println!(
        "asin worst {worst_asin:.4} units; acos worst {worst_acos:.4} units; atan2 worst {worst_atan2:.4} units; in radians worst {worst_radians:.4} ulp"
    );
    assert!(worst_asin <= 0.75, "Angle::asin: {worst_asin}");
    assert!(worst_acos <= 0.75, "Angle::acos: {worst_acos}");
    assert!(worst_atan2 <= 0.52, "Angle::atan2: {worst_atan2}");
    assert!(
        worst_radians <= 0.501,
        "Fixed::asin, acos, atan2: {worst_radians}"
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    reason = "f64 exp, ln, log2 and powf are the reference"
)]
fn the_exponential_family_is_within_half_a_unit_and_a_hair() {
    // eˣ where the result's raw pattern is exactly representable in an f64
    // (below 2^53): x up to about 25.
    let mut worst_exp = 0.0f64;
    let mut raw = -13 * 65_536i64;
    while raw < 25 * 65_536 {
        let real = raw as f64 / ONE;
        worst_exp = worst_exp.max(ulps(Fixed::from_bits(raw).exp(), real.exp()));
        raw += 331;
    }
    // Above that, the relative error.
    let mut worst_relative = 0.0f64;
    let mut raw = 25 * 65_536i64;
    while raw < 2_135_000 {
        let real = raw as f64 / ONE;
        let got = Fixed::from_bits(raw).exp().to_bits() as f64 / ONE;
        worst_relative = worst_relative.max(((got - real.exp()) / real.exp()).abs());
        raw += 331;
    }
    // ln and log2 across the whole positive range, by a multiplicative stride.
    let (mut worst_ln, mut worst_log2) = (0.0f64, 0.0f64);
    let mut raw = 1i64;
    while raw < (1 << 52) {
        let real = raw as f64 / ONE;
        let value = Fixed::from_bits(raw);
        worst_ln = worst_ln.max(ulps(value.ln(), real.ln()));
        worst_log2 = worst_log2.max(ulps(value.log2(), real.log2()));
        raw += raw / 1000 + 1;
    }
    // Fractional powers over a square of bases and exponents whose results
    // stay comfortably representable.
    let mut worst_pow = 0.0f64;
    let mut base = 3_001i64;
    while base < 40 * 65_536 {
        let mut exponent = -3 * 65_536i64 + 17;
        while exponent < 3 * 65_536 {
            let want = (base as f64 / ONE).powf(exponent as f64 / ONE);
            let got = Fixed::from_bits(base).pow(Fixed::from_bits(exponent));
            worst_pow = worst_pow.max(ulps(got, want));
            exponent += 7_919;
        }
        base += base / 7 + 1_013;
    }
    println!(
        "exp worst {worst_exp:.4} ulp (relative {worst_relative:.3e} above 2^37); ln worst {worst_ln:.4} ulp; log2 worst {worst_log2:.4} ulp; pow worst {worst_pow:.4} ulp"
    );
    assert!(worst_exp <= 0.501, "Fixed::exp: {worst_exp}");
    assert!(
        worst_relative <= 1.0e-13,
        "Fixed::exp, relative: {worst_relative}"
    );
    assert!(worst_ln <= 0.501, "Fixed::ln: {worst_ln}");
    assert!(worst_log2 <= 0.501, "Fixed::log2: {worst_log2}");
    assert!(worst_pow <= 0.51, "Fixed::pow: {worst_pow}");
}
