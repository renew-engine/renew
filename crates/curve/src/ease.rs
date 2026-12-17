//! Easing: shaping functions from normalised time to normalised
//! progress.
//!
//! Every function maps `0 → 0` and `1 → 1` (the stepped easings follow
//! the CSS definition, where a jump may sit on an endpoint). Inputs are
//! clamped to `[0, 1]`; outputs may leave that range for the easings
//! whose point is to overshoot (back, elastic).
//!
//! Bad numbers: a `t` that is not a number reads as 0. A parameter
//! that is not finite takes its conventional value (the default
//! overshoot, amplitude one, period 0.3) or, for a Bézier control
//! value, zero. Every function returns a finite number for every
//! input.

use crate::num::{Bound, finite_or, unit};
use core::f32::consts::{FRAC_PI_2, PI, TAU};

/// Where the jumps of a stepped easing sit, after the CSS
/// `steps(n, <position>)` keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StepPosition {
    /// `jump-start`: the first jump happens at `t = 0`.
    Start,
    /// `jump-end`: the last jump happens at `t = 1`.
    #[default]
    End,
    /// `jump-both`: jumps at both ends, so neither `0` nor `1` is held.
    Both,
    /// `jump-none`: no jump at either end; both `0` and `1` are held.
    None,
}

/// A named easing, as plain data: storable in a tween, a save file or a
/// table, and applied with [`Ease::apply`].
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Ease {
    /// Progress equals time.
    #[default]
    Linear,
    /// Sine, accelerating from rest.
    SineIn,
    /// Sine, decelerating to rest.
    SineOut,
    /// Sine, accelerating then decelerating.
    SineInOut,
    /// Quadratic, accelerating from rest.
    QuadIn,
    /// Quadratic, decelerating to rest.
    QuadOut,
    /// Quadratic, accelerating then decelerating.
    QuadInOut,
    /// Cubic, accelerating from rest.
    CubicIn,
    /// Cubic, decelerating to rest.
    CubicOut,
    /// Cubic, accelerating then decelerating.
    CubicInOut,
    /// Quartic, accelerating from rest.
    QuartIn,
    /// Quartic, decelerating to rest.
    QuartOut,
    /// Quartic, accelerating then decelerating.
    QuartInOut,
    /// Quintic, accelerating from rest.
    QuintIn,
    /// Quintic, decelerating to rest.
    QuintOut,
    /// Quintic, accelerating then decelerating.
    QuintInOut,
    /// Exponential, accelerating from rest.
    ExpoIn,
    /// Exponential, decelerating to rest.
    ExpoOut,
    /// Exponential, accelerating then decelerating.
    ExpoInOut,
    /// Circular arc, accelerating from rest.
    CircIn,
    /// Circular arc, decelerating to rest.
    CircOut,
    /// Circular arc, accelerating then decelerating.
    CircInOut,
    /// Pulls back below zero before moving forward.
    BackIn,
    /// Overshoots one, then settles back.
    BackOut,
    /// Pulls back, then overshoots.
    BackInOut,
    /// A spring wound up at the start.
    ElasticIn,
    /// A spring ringing out at the end.
    ElasticOut,
    /// Elastic at both ends.
    ElasticInOut,
    /// Bounces that grow toward the end.
    BounceIn,
    /// A ball dropped onto the end value.
    BounceOut,
    /// Bounce at both ends.
    BounceInOut,
    /// Hermite smoothstep `3t² − 2t³`.
    SmoothStep,
    /// Perlin's smootherstep `6t⁵ − 15t⁴ + 10t³`.
    SmootherStep,
    /// CSS `cubic-bezier(x1, y1, x2, y2)`.
    CubicBezier(f32, f32, f32, f32),
    /// CSS `steps(count, position)`.
    Steps(u32, StepPosition),
}

impl Ease {
    /// The CSS `ease` keyword.
    pub const CSS_EASE: Self = Self::CubicBezier(0.25, 0.1, 0.25, 1.0);
    /// The CSS `ease-in` keyword.
    pub const CSS_EASE_IN: Self = Self::CubicBezier(0.42, 0.0, 1.0, 1.0);
    /// The CSS `ease-out` keyword.
    pub const CSS_EASE_OUT: Self = Self::CubicBezier(0.0, 0.0, 0.58, 1.0);
    /// The CSS `ease-in-out` keyword.
    pub const CSS_EASE_IN_OUT: Self = Self::CubicBezier(0.42, 0.0, 0.58, 1.0);

    /// Progress at normalised time `t` (clamped to `[0, 1]`).
    #[must_use]
    pub fn apply(self, t: f32) -> f32 {
        match self {
            Self::Linear => linear(t),
            Self::SineIn => sine_in(t),
            Self::SineOut => sine_out(t),
            Self::SineInOut => sine_in_out(t),
            Self::QuadIn => quad_in(t),
            Self::QuadOut => quad_out(t),
            Self::QuadInOut => quad_in_out(t),
            Self::CubicIn => cubic_in(t),
            Self::CubicOut => cubic_out(t),
            Self::CubicInOut => cubic_in_out(t),
            Self::QuartIn => quart_in(t),
            Self::QuartOut => quart_out(t),
            Self::QuartInOut => quart_in_out(t),
            Self::QuintIn => quint_in(t),
            Self::QuintOut => quint_out(t),
            Self::QuintInOut => quint_in_out(t),
            Self::ExpoIn => expo_in(t),
            Self::ExpoOut => expo_out(t),
            Self::ExpoInOut => expo_in_out(t),
            Self::CircIn => circ_in(t),
            Self::CircOut => circ_out(t),
            Self::CircInOut => circ_in_out(t),
            Self::BackIn => back_in(t),
            Self::BackOut => back_out(t),
            Self::BackInOut => back_in_out(t),
            Self::ElasticIn => elastic_in(t),
            Self::ElasticOut => elastic_out(t),
            Self::ElasticInOut => elastic_in_out(t),
            Self::BounceIn => bounce_in(t),
            Self::BounceOut => bounce_out(t),
            Self::BounceInOut => bounce_in_out(t),
            Self::SmoothStep => smooth_step(t),
            Self::SmootherStep => smoother_step(t),
            Self::CubicBezier(x1, y1, x2, y2) => cubic_bezier(x1, y1, x2, y2, t),
            Self::Steps(count, position) => steps(count, position, t),
        }
    }

    /// The easing as five numbers, for saving: a kind code and up to
    /// four parameters (the Bézier's control points, or the step count
    /// and jump position).
    #[must_use]
    pub fn to_data(self) -> [f32; 5] {
        let simple = |code: u8| [f32::from(code), 0.0, 0.0, 0.0, 0.0];
        match self {
            Self::CubicBezier(x1, y1, x2, y2) => [100.0, x1, y1, x2, y2],
            Self::Steps(count, position) => {
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "step counts beyond f32's exact range are not meaningful"
                )]
                let count = count as f32;
                let position = match position {
                    StepPosition::Start => 0.0,
                    StepPosition::End => 1.0,
                    StepPosition::Both => 2.0,
                    StepPosition::None => 3.0,
                };
                [101.0, count, position, 0.0, 0.0]
            }
            named => simple(
                NAMED
                    .iter()
                    .position(|candidate| *candidate == named)
                    .and_then(|index| u8::try_from(index).ok())
                    .unwrap_or(0),
            ),
        }
    }

    /// Rebuilds an easing from [`Ease::to_data`]'s output; `None` for
    /// codes this version does not write or non-finite parameters.
    #[must_use]
    pub fn from_data(data: &[f32; 5]) -> Option<Self> {
        if data.iter().any(|value| !value.is_finite()) {
            return None;
        }
        let whole = |value: f32| -> Option<u32> {
            if (0.0..=16_777_216.0).contains(&value) && value.fract() == 0.0 {
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "range and integrality were checked on the line above"
                )]
                let whole = value as u32;
                Some(whole)
            } else {
                None
            }
        };
        match whole(data[0])? {
            100 => Some(Self::CubicBezier(data[1], data[2], data[3], data[4])),
            101 => {
                let position = match whole(data[2])? {
                    0 => StepPosition::Start,
                    1 => StepPosition::End,
                    2 => StepPosition::Both,
                    3 => StepPosition::None,
                    _ => return None,
                };
                Some(Self::Steps(whole(data[1])?, position))
            }
            code => NAMED.get(code as usize).copied(),
        }
    }

    /// The same easing played backwards in time and value:
    /// `1 − apply(1 − t)`. Turns an "in" into its "out".
    #[must_use]
    pub fn apply_reversed(self, t: f32) -> f32 {
        1.0 - self.apply(1.0 - t)
    }
}

/// The parameterless easings in the order of their saved codes.
/// Append only: a code, once written to a file, keeps its meaning.
const NAMED: [Ease; 33] = [
    Ease::Linear,
    Ease::SineIn,
    Ease::SineOut,
    Ease::SineInOut,
    Ease::QuadIn,
    Ease::QuadOut,
    Ease::QuadInOut,
    Ease::CubicIn,
    Ease::CubicOut,
    Ease::CubicInOut,
    Ease::QuartIn,
    Ease::QuartOut,
    Ease::QuartInOut,
    Ease::QuintIn,
    Ease::QuintOut,
    Ease::QuintInOut,
    Ease::ExpoIn,
    Ease::ExpoOut,
    Ease::ExpoInOut,
    Ease::CircIn,
    Ease::CircOut,
    Ease::CircInOut,
    Ease::BackIn,
    Ease::BackOut,
    Ease::BackInOut,
    Ease::ElasticIn,
    Ease::ElasticOut,
    Ease::ElasticInOut,
    Ease::BounceIn,
    Ease::BounceOut,
    Ease::BounceInOut,
    Ease::SmoothStep,
    Ease::SmootherStep,
];

/// `1 − (1 − t)ⁿ` for the polynomial "out" family.
#[inline]
fn power_out(t: f32, power: i32) -> f32 {
    1.0 - (1.0 - unit(t)).powi(power)
}

/// The symmetric in-out of the polynomial family.
#[inline]
fn power_in_out(t: f32, power: i32) -> f32 {
    let t = unit(t);
    if t < 0.5 {
        0.5 * (2.0 * t).powi(power)
    } else {
        1.0 - 0.5 * (2.0 - 2.0 * t).powi(power)
    }
}

/// Progress equals time.
#[must_use]
pub fn linear(t: f32) -> f32 {
    unit(t)
}

/// Sine ease-in: `1 − cos(tπ/2)`.
#[must_use]
pub fn sine_in(t: f32) -> f32 {
    let t = unit(t);
    if t >= 1.0 {
        return 1.0;
    }
    1.0 - (t * FRAC_PI_2).cos()
}

/// Sine ease-out: `sin(tπ/2)`.
#[must_use]
pub fn sine_out(t: f32) -> f32 {
    (unit(t) * FRAC_PI_2).sin()
}

/// Sine ease-in-out: `(1 − cos(πt)) / 2`.
#[must_use]
pub fn sine_in_out(t: f32) -> f32 {
    0.5 * (1.0 - (unit(t) * PI).cos())
}

/// Quadratic ease-in: `t²`.
#[must_use]
pub fn quad_in(t: f32) -> f32 {
    unit(t).powi(2)
}

/// Quadratic ease-out.
#[must_use]
pub fn quad_out(t: f32) -> f32 {
    power_out(t, 2)
}

/// Quadratic ease-in-out.
#[must_use]
pub fn quad_in_out(t: f32) -> f32 {
    power_in_out(t, 2)
}

/// Cubic ease-in: `t³`.
#[must_use]
pub fn cubic_in(t: f32) -> f32 {
    unit(t).powi(3)
}

/// Cubic ease-out.
#[must_use]
pub fn cubic_out(t: f32) -> f32 {
    power_out(t, 3)
}

/// Cubic ease-in-out.
#[must_use]
pub fn cubic_in_out(t: f32) -> f32 {
    power_in_out(t, 3)
}

/// Quartic ease-in: `t⁴`.
#[must_use]
pub fn quart_in(t: f32) -> f32 {
    unit(t).powi(4)
}

/// Quartic ease-out.
#[must_use]
pub fn quart_out(t: f32) -> f32 {
    power_out(t, 4)
}

/// Quartic ease-in-out.
#[must_use]
pub fn quart_in_out(t: f32) -> f32 {
    power_in_out(t, 4)
}

/// Quintic ease-in: `t⁵`.
#[must_use]
pub fn quint_in(t: f32) -> f32 {
    unit(t).powi(5)
}

/// Quintic ease-out.
#[must_use]
pub fn quint_out(t: f32) -> f32 {
    power_out(t, 5)
}

/// Quintic ease-in-out.
#[must_use]
pub fn quint_in_out(t: f32) -> f32 {
    power_in_out(t, 5)
}

/// Exponential ease-in: `2^(10t − 10)`, pinned to zero at `t = 0`.
#[must_use]
pub fn expo_in(t: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        0.0
    } else {
        (10.0 * t - 10.0).exp2()
    }
}

/// Exponential ease-out: `1 − 2^(−10t)`, pinned to one at `t = 1`.
#[must_use]
pub fn expo_out(t: f32) -> f32 {
    let t = unit(t);
    if t >= 1.0 {
        1.0
    } else {
        1.0 - (-10.0 * t).exp2()
    }
}

/// Exponential ease-in-out.
#[must_use]
pub fn expo_in_out(t: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        0.0
    } else if t >= 1.0 {
        1.0
    } else if t < 0.5 {
        0.5 * (20.0 * t - 10.0).exp2()
    } else {
        1.0 - 0.5 * (10.0 - 20.0 * t).exp2()
    }
}

/// Circular ease-in: `1 − √(1 − t²)`.
#[must_use]
pub fn circ_in(t: f32) -> f32 {
    let t = unit(t);
    1.0 - (1.0 - t * t).max(0.0).sqrt()
}

/// Circular ease-out: `√(1 − (t − 1)²)`.
#[must_use]
pub fn circ_out(t: f32) -> f32 {
    let u = unit(t) - 1.0;
    (1.0 - u * u).max(0.0).sqrt()
}

/// Circular ease-in-out.
#[must_use]
pub fn circ_in_out(t: f32) -> f32 {
    let t = unit(t);
    if t < 0.5 {
        0.5 * (1.0 - (1.0 - 4.0 * t * t).max(0.0).sqrt())
    } else {
        let u = 2.0 - 2.0 * t;
        f32::midpoint((1.0 - u * u).max(0.0).sqrt(), 1.0)
    }
}

/// The conventional overshoot constant: about a 10% excursion.
pub const BACK_OVERSHOOT: f32 = 1.701_58;

/// An overshoot made safe: the conventional value when it is not
/// finite, and limited to a magnitude no curve could want.
fn sane_overshoot(overshoot: f32) -> f32 {
    finite_or(overshoot, BACK_OVERSHOOT).bound(-1.0e3, 1.0e3)
}

/// Back ease-in with the conventional overshoot.
#[must_use]
pub fn back_in(t: f32) -> f32 {
    back_in_with(t, BACK_OVERSHOOT)
}

/// Back ease-out with the conventional overshoot.
#[must_use]
pub fn back_out(t: f32) -> f32 {
    back_out_with(t, BACK_OVERSHOOT)
}

/// Back ease-in-out with the conventional overshoot.
#[must_use]
pub fn back_in_out(t: f32) -> f32 {
    back_in_out_with(t, BACK_OVERSHOOT)
}

/// Back ease-in: `(s + 1)t³ − s·t²` for overshoot `s`.
#[must_use]
pub fn back_in_with(t: f32, overshoot: f32) -> f32 {
    let overshoot = sane_overshoot(overshoot);
    let t = unit(t);
    t * t * ((overshoot + 1.0) * t - overshoot)
}

/// Back ease-out for overshoot `s`.
#[must_use]
pub fn back_out_with(t: f32, overshoot: f32) -> f32 {
    let overshoot = sane_overshoot(overshoot);
    let u = unit(t) - 1.0;
    1.0 + u * u * ((overshoot + 1.0) * u + overshoot)
}

/// Back ease-in-out for overshoot `s` (scaled by the customary 1.525
/// so both halves excurse as far as the one-sided forms).
#[must_use]
pub fn back_in_out_with(t: f32, overshoot: f32) -> f32 {
    let t = unit(t);
    let s = sane_overshoot(overshoot) * 1.525;
    if t < 0.5 {
        let u = 2.0 * t;
        0.5 * (u * u * ((s + 1.0) * u - s))
    } else {
        let u = 2.0 * t - 2.0;
        f32::midpoint(u * u * ((s + 1.0) * u + s), 2.0)
    }
}

/// Elastic ease-in: amplitude 1, period 0.3.
#[must_use]
pub fn elastic_in(t: f32) -> f32 {
    elastic_in_with(t, 1.0, 0.3)
}

/// Elastic ease-out: amplitude 1, period 0.3.
#[must_use]
pub fn elastic_out(t: f32) -> f32 {
    elastic_out_with(t, 1.0, 0.3)
}

/// Elastic ease-in-out: amplitude 1, period 0.45.
#[must_use]
pub fn elastic_in_out(t: f32) -> f32 {
    elastic_in_out_with(t, 1.0, 0.45)
}

/// Amplitude (at least one) and phase shift of an elastic easing.
fn elastic_terms(amplitude: f32, period: f32) -> (f32, f32, f32) {
    // Written so that a NaN takes the conventional value.
    let period = if period > 1.0e-4 && period.is_finite() {
        period.min(1.0e3)
    } else {
        0.3
    };
    let amplitude = if amplitude.is_finite() {
        amplitude.bound(1.0, 1.0e3)
    } else {
        1.0
    };
    let shift = period / TAU * (1.0 / amplitude).asin();
    (amplitude, period, shift)
}

/// Elastic ease-in with an explicit `amplitude` (values below one act
/// as one) and `period` (in units of the whole duration).
#[must_use]
pub fn elastic_in_with(t: f32, amplitude: f32, period: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (amplitude, period, shift) = elastic_terms(amplitude, period);
    let u = t - 1.0;
    -(amplitude * (10.0 * u).exp2() * ((u - shift) * TAU / period).sin())
}

/// Elastic ease-out with an explicit `amplitude` and `period`.
#[must_use]
pub fn elastic_out_with(t: f32, amplitude: f32, period: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (amplitude, period, shift) = elastic_terms(amplitude, period);
    amplitude * (-10.0 * t).exp2() * ((t - shift) * TAU / period).sin() + 1.0
}

/// Elastic ease-in-out with an explicit `amplitude` and `period`.
#[must_use]
pub fn elastic_in_out_with(t: f32, amplitude: f32, period: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (amplitude, period, shift) = elastic_terms(amplitude, period);
    let u = 2.0 * t - 1.0;
    let wave = ((u - shift) * TAU / period).sin();
    if u < 0.0 {
        -0.5 * amplitude * (10.0 * u).exp2() * wave
    } else {
        0.5 * amplitude * (-10.0 * u).exp2() * wave + 1.0
    }
}

/// Bounce ease-out: four parabolic arcs of shrinking height.
#[must_use]
pub fn bounce_out(t: f32) -> f32 {
    const N: f32 = 7.5625;
    const D: f32 = 2.75;
    let t = unit(t);
    if t < 1.0 / D {
        N * t * t
    } else if t < 2.0 / D {
        let u = t - 1.5 / D;
        N * u * u + 0.75
    } else if t < 2.5 / D {
        let u = t - 2.25 / D;
        N * u * u + 0.9375
    } else {
        let u = t - 2.625 / D;
        N * u * u + 0.984_375
    }
}

/// Bounce ease-in: [`bounce_out`] mirrored.
#[must_use]
pub fn bounce_in(t: f32) -> f32 {
    1.0 - bounce_out(1.0 - unit(t))
}

/// Bounce ease-in-out.
#[must_use]
pub fn bounce_in_out(t: f32) -> f32 {
    let t = unit(t);
    if t < 0.5 {
        0.5 * (1.0 - bounce_out(1.0 - 2.0 * t))
    } else {
        f32::midpoint(1.0, bounce_out(2.0 * t - 1.0))
    }
}

/// Hermite smoothstep on `[0, 1]`: zero slope at both ends.
#[must_use]
pub fn smooth_step(t: f32) -> f32 {
    let t = unit(t);
    t * t * (3.0 - 2.0 * t)
}

/// Smootherstep on `[0, 1]`: zero slope and curvature at both ends.
#[must_use]
pub fn smoother_step(t: f32) -> f32 {
    let t = unit(t);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// One coordinate of a cubic Bézier through `0, a, b, 1` at parameter
/// `s`, in double precision.
#[inline]
fn bezier_axis_wide(a: f64, b: f64, s: f64) -> f64 {
    let inv = 1.0 - s;
    3.0 * inv * inv * s * a + 3.0 * inv * s * s * b + s * s * s
}

/// The parameter `s` at which a monotone Bézier axis `0, a, b, 1`
/// (`a`, `b` in `[0, 1]`) reaches `x`.
///
/// Newton's method kept inside a bracket, falling back to bisection
/// whenever a Newton step would leave it or the slope is too flat to
/// trust, and run to a precision in `s` rather than to a fixed error in
/// time: where the axis is nearly flat a small error in time is a large
/// error in `s`. The arithmetic is done in `f64` so that the stationary
/// points of the axis do not swallow the answer, but it stops as soon
/// as `s` is settled to `f32` precision (a step or bracket below
/// 2⁻²⁷ of it) — the caller works in `f32`, and further iterations
/// would only cost time. At most 64 iterations.
fn solve_bezier_axis_wide(a: f64, b: f64, x: f64) -> f64 {
    /// A step this small relative to `s` is below a quarter of `f32`'s
    /// spacing there: Newton has converged for an `f32` caller.
    const SETTLED: f64 = 1.0 / 134_217_728.0;
    /// A trusted Newton step this small relative to `s` leaves an error
    /// of the order of its square.
    const CONVERGING: f64 = 2.0e-6;
    // Written so that a NaN takes the first branch.
    if x.is_nan() || x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let (mut low, mut high) = (0.0f64, 1.0f64);
    let mut s = x;
    for _ in 0..64 {
        let error = bezier_axis_wide(a, b, s) - x;
        if error > 0.0 {
            high = s;
        } else if error < 0.0 {
            low = s;
        } else {
            break;
        }
        let inv = 1.0 - s;
        let slope = 3.0 * inv * inv * a + 6.0 * inv * s * (b - a) + 3.0 * s * s * (1.0 - b);
        let newton = s - error / slope;
        let trusted = slope > 1.0e-12 && newton > low && newton < high;
        let next = if trusted {
            newton
        } else {
            f64::midpoint(low, high)
        };
        let moved = (next - s).abs();
        s = next;
        // Newton converges quadratically: once a trusted step is this
        // short, the one it just took is already settled to `f32`.
        if moved <= SETTLED * s.abs()
            || high - low <= SETTLED
            || (trusted && moved <= CONVERGING * s.abs())
        {
            break;
        }
    }
    s
}

/// [`solve_bezier_axis_wide`] for callers working in `f32`: `a` and `b`
/// are limited to `[0, 1]` (not-a-number reads as 0).
pub(crate) fn solve_bezier_axis(a: f32, b: f32, x: f32) -> f32 {
    let s = solve_bezier_axis_wide(f64::from(unit(a)), f64::from(unit(b)), f64::from(x));
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a parameter in [0, 1] rounded to the precision the caller works in"
    )]
    let narrow = s as f32;
    narrow
}

/// Derivative with respect to `s` of one coordinate of a cubic Bézier
/// through `0, a, b, 1`.
#[inline]
pub(crate) fn bezier_axis_slope(a: f32, b: f32, s: f32) -> f32 {
    let inv = 1.0 - s;
    3.0 * inv * inv * a + 6.0 * inv * s * (b - a) + 3.0 * s * s * (1.0 - b)
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` evaluated at time `t`.
///
/// `x1` and `x2` are clamped to `[0, 1]` as the CSS grammar requires,
/// which keeps the curve a function of time; `y1` and `y2` are free, so
/// the result may overshoot. A control value that is not finite reads
/// as zero.
#[must_use]
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = unit(t);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let s = solve_bezier_axis_wide(f64::from(unit(x1)), f64::from(unit(x2)), f64::from(t));
    let value = bezier_axis_wide(
        f64::from(finite_or(y1, 0.0)),
        f64::from(finite_or(y2, 0.0)),
        s,
    );
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the result is rounded to the precision the caller works in"
    )]
    let narrow = value as f32;
    narrow
}

/// CSS `steps(count, position)` evaluated at time `t`.
///
/// A `count` of zero acts as one. With [`StepPosition::Start`] the
/// output at `t = 0` is already `1 / count`, as in CSS; with
/// [`StepPosition::None`] at least two steps are needed to move at all.
#[must_use]
pub fn steps(count: u32, position: StepPosition, t: f32) -> f32 {
    let t = unit(t);
    let count = count.max(1);
    #[allow(
        clippy::cast_precision_loss,
        reason = "step counts are small; the conversion is exact"
    )]
    let n = count as f32;
    let mut step = (t * n).floor();
    if matches!(position, StepPosition::Start | StepPosition::Both) {
        step += 1.0;
    }
    let jumps = match position {
        StepPosition::Start | StepPosition::End => n,
        StepPosition::Both => n + 1.0,
        StepPosition::None => (n - 1.0).max(1.0),
    };
    (step.bound(0.0, jumps)) / jumps
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Ease; 35] = [
        Ease::Linear,
        Ease::SineIn,
        Ease::SineOut,
        Ease::SineInOut,
        Ease::QuadIn,
        Ease::QuadOut,
        Ease::QuadInOut,
        Ease::CubicIn,
        Ease::CubicOut,
        Ease::CubicInOut,
        Ease::QuartIn,
        Ease::QuartOut,
        Ease::QuartInOut,
        Ease::QuintIn,
        Ease::QuintOut,
        Ease::QuintInOut,
        Ease::ExpoIn,
        Ease::ExpoOut,
        Ease::ExpoInOut,
        Ease::CircIn,
        Ease::CircOut,
        Ease::CircInOut,
        Ease::BackIn,
        Ease::BackOut,
        Ease::BackInOut,
        Ease::ElasticIn,
        Ease::ElasticOut,
        Ease::ElasticInOut,
        Ease::BounceIn,
        Ease::BounceOut,
        Ease::BounceInOut,
        Ease::SmoothStep,
        Ease::SmootherStep,
        Ease::CSS_EASE,
        Ease::CSS_EASE_IN_OUT,
    ];

    #[test]
    fn every_easing_starts_at_zero_and_ends_at_one() {
        for ease in ALL {
            assert!(ease.apply(0.0).abs() < 1e-5, "{ease:?} at 0");
            assert!((ease.apply(1.0) - 1.0).abs() < 1e-5, "{ease:?} at 1");
            assert!(ease.apply(-3.0).abs() < 1e-5, "{ease:?} clamps below");
            assert!(
                (ease.apply(7.0) - 1.0).abs() < 1e-5,
                "{ease:?} clamps above"
            );
            assert!(ease.apply(0.37).is_finite(), "{ease:?} mid");
        }
    }

    #[test]
    fn every_easing_round_trips_through_plain_data() {
        for ease in ALL.into_iter().chain([
            Ease::Steps(5, StepPosition::Both),
            Ease::Steps(1, StepPosition::None),
        ]) {
            assert_eq!(Ease::from_data(&ease.to_data()), Some(ease), "{ease:?}");
        }
        assert_eq!(Ease::from_data(&[77.0, 0.0, 0.0, 0.0, 0.0]), None);
        assert_eq!(Ease::from_data(&[101.0, 4.0, 9.0, 0.0, 0.0]), None);
        assert_eq!(Ease::from_data(&[f32::NAN, 0.0, 0.0, 0.0, 0.0]), None);
    }

    #[test]
    fn symmetric_easings_pass_through_the_centre() {
        for ease in [
            Ease::SineInOut,
            Ease::QuadInOut,
            Ease::CubicInOut,
            Ease::QuartInOut,
            Ease::QuintInOut,
            Ease::ExpoInOut,
            Ease::CircInOut,
            Ease::BackInOut,
            Ease::BounceInOut,
            Ease::SmoothStep,
            Ease::SmootherStep,
        ] {
            assert!((ease.apply(0.5) - 0.5).abs() < 1e-4, "{ease:?}");
        }
    }

    #[test]
    fn the_bezier_matches_known_css_values() {
        // A Bézier whose control points lie on the diagonal is linear.
        for t in [0.1, 0.35, 0.8] {
            let linear = cubic_bezier(0.25, 0.25, 0.75, 0.75, t);
            assert!((linear - t).abs() < 1e-4, "{t}: {linear}");
        }
        // CSS `ease` at its midpoint, from the reference implementation.
        let ease = Ease::CSS_EASE.apply(0.5);
        assert!((ease - 0.802_403).abs() < 1e-3, "{ease}");
    }

    /// m9: the solver is accurate where the time axis is flat, not
    /// only where it is steep.
    #[test]
    fn the_bezier_solver_matches_a_double_precision_reference() {
        fn reference(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
            let axis = |a: f64, b: f64, s: f64| {
                let inv = 1.0 - s;
                3.0 * inv * inv * s * a + 3.0 * inv * s * s * b + s * s * s
            };
            let (mut low, mut high) = (0.0f64, 1.0f64);
            for _ in 0..200 {
                let middle = f64::midpoint(low, high);
                if axis(x1, x2, middle) < t {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            axis(y1, y2, f64::midpoint(low, high))
        }
        // The last number is the tolerance. (1, 0, 0, 1) has a vertical
        // tangent at its centre: there the answer moves by 1e-5 for a
        // change in time below what even `f64` can hold, so the
        // reference itself is only good to that.
        let curves = [
            (0.25f32, 0.1f32, 0.25f32, 1.0f32, 2.0e-6),
            (0.42, 0.0, 0.58, 1.0, 2.0e-6),
            (0.0, 5.0, 0.0, -5.0, 2.0e-6),
            (1.0, 5.0, 1.0, -5.0, 2.0e-6),
            (1.0, 0.0, 0.0, 1.0, 2.0e-5),
            (0.0, 1.0, 0.0, 1.0, 2.0e-6),
            (0.0, 0.0, 1.0, 1.0, 2.0e-6),
        ];
        let times = [
            1.0e-7f32, 1.0e-6, 1.0e-4, 0.01, 0.2, 0.499_999, 0.5, 0.500_001, 0.8, 0.999_999,
        ];
        for (x1, y1, x2, y2, tolerance) in curves {
            for t in times {
                let got = f64::from(cubic_bezier(x1, y1, x2, y2, t));
                let want = reference(
                    f64::from(x1),
                    f64::from(y1),
                    f64::from(x2),
                    f64::from(y2),
                    f64::from(t),
                );
                assert!(
                    (got - want).abs() < tolerance * want.abs().max(1.0),
                    "cubic-bezier({x1}, {y1}, {x2}, {y2}) at {t}: {got} against {want}"
                );
            }
        }
    }

    #[test]
    fn hostile_numbers_never_panic_and_every_result_is_finite() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            0.5,
            1.0e30,
        ];
        for t in bad {
            for ease in ALL {
                let value = ease.apply(t);
                assert!(value.is_finite(), "{ease:?} at {t}: {value}");
                assert!(ease.apply_reversed(t).is_finite());
            }
            assert!(
                Ease::Linear.apply(f32::NAN).abs() < f32::EPSILON,
                "NaN reads as 0"
            );
            for p in bad {
                for q in bad {
                    let values = [
                        cubic_bezier(p, q, q, p, t),
                        back_in_with(t, p),
                        back_out_with(t, p),
                        back_in_out_with(t, p),
                        elastic_in_with(t, p, q),
                        elastic_out_with(t, p, q),
                        elastic_in_out_with(t, p, q),
                        Ease::CubicBezier(p, q, p, q).apply(t),
                    ];
                    assert!(
                        values.iter().all(|v| v.is_finite()),
                        "{t} {p} {q}: {values:?}"
                    );
                    let _ = Ease::from_data(&[p, q, t, p, q]);
                }
                for position in [
                    StepPosition::Start,
                    StepPosition::End,
                    StepPosition::Both,
                    StepPosition::None,
                ] {
                    for count in [0, 1, 7, u32::MAX] {
                        let value = steps(count, position, t);
                        assert!(
                            (0.0..=1.0).contains(&value),
                            "steps({count}) at {t}: {value}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn steps_follow_the_css_jump_positions() {
        assert!((steps(4, StepPosition::End, 0.0)).abs() < 1e-6);
        assert!((steps(4, StepPosition::End, 0.26) - 0.25).abs() < 1e-6);
        assert!((steps(4, StepPosition::End, 1.0) - 1.0).abs() < 1e-6);
        assert!((steps(4, StepPosition::Start, 0.0) - 0.25).abs() < 1e-6);
        assert!((steps(4, StepPosition::Start, 0.99) - 1.0).abs() < 1e-6);
        assert!((steps(3, StepPosition::None, 0.0)).abs() < 1e-6);
        assert!((steps(3, StepPosition::None, 0.5) - 0.5).abs() < 1e-6);
        assert!((steps(3, StepPosition::None, 1.0) - 1.0).abs() < 1e-6);
        assert!((steps(2, StepPosition::Both, 0.0) - 1.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn back_and_elastic_overshoot_as_designed() {
        assert!(back_in(0.3) < 0.0);
        assert!(back_out(0.7) > 1.0);
        assert!((0..100u8).any(|i| elastic_out(f32::from(i) / 100.0) > 1.0));
    }

    #[test]
    fn every_step_position_survives_saving() {
        for position in [
            StepPosition::Start,
            StepPosition::End,
            StepPosition::Both,
            StepPosition::None,
        ] {
            let ease = Ease::Steps(4, position);
            assert_eq!(Ease::from_data(&ease.to_data()), Some(ease), "{position:?}");
        }
    }

    #[test]
    fn the_bounce_touches_down_at_the_foot_of_each_arc() {
        let d = 2.75;
        for (centre, floor) in [(1.5 / d, 0.75), (2.25 / d, 0.9375), (2.625 / d, 0.984_375)] {
            assert!((bounce_out(centre) - floor).abs() < 1e-5, "{centre}");
        }
        assert_eq!(bounce_out(0.0), 0.0);
        assert!((bounce_out(1.0) - 1.0).abs() < 1e-6);
        assert!(bounce_out(2.2 / d) < 1.0);
    }
}
