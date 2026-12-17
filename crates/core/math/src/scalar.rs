//! Scalar helpers: interpolation, remapping, easing steps, damping and
//! angle arithmetic. All `f32`; angles are radians.

use core::f32::consts::{PI, TAU};

/// Linear interpolation: exactly `a` at `t = 0` and exactly `b` at
/// `t = 1`, whatever their magnitudes. `t` is not clamped, so values
/// outside `[0, 1]` extrapolate.
///
/// Measured from whichever end `t` is nearer, so the rounding of
/// `b - a` (large when `|a|` dwarfs `|b|`) is scaled down by the short
/// distance to that end.
#[must_use]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    if t < 0.5 {
        a + (b - a) * t
    } else {
        b - (b - a) * (1.0 - t)
    }
}

/// `v` limited to `[low, high]` without ever panicking, for bounds that
/// come from data: the upper bound wins when the two disagree, a bound
/// that is NaN is ignored, and a `v` that is NaN becomes the lower bound
/// (the upper one if that is NaN too).
#[must_use]
pub fn clamp_total(v: f32, low: f32, high: f32) -> f32 {
    v.max(low).min(high)
}

/// The `t` for which [`lerp`]`(a, b, t) == v`. Not clamped. An empty
/// range (`a == b`) answers zero rather than dividing by zero.
#[must_use]
pub fn inverse_lerp(a: f32, b: f32, v: f32) -> f32 {
    let range = b - a;
    if range == 0.0 { 0.0 } else { (v - a) / range }
}

/// Map `v` from the range `in0..in1` to the range `out0..out1`,
/// linearly and without clamping. An empty input range answers `out0`.
#[must_use]
pub fn remap(v: f32, in0: f32, in1: f32, out0: f32, out1: f32) -> f32 {
    lerp(out0, out1, inverse_lerp(in0, in1, v))
}

/// [`remap`] with the result clamped to the output range.
#[must_use]
pub fn remap_clamped(v: f32, in0: f32, in1: f32, out0: f32, out1: f32) -> f32 {
    lerp(out0, out1, clamp01(inverse_lerp(in0, in1, v)))
}

/// Clamp to `[0, 1]`. NaN answers zero.
#[must_use]
pub fn clamp01(v: f32) -> f32 {
    // `max` then `min` rather than `clamp`: `f32::max` drops a NaN
    // operand, so NaN lands on the lower bound instead of propagating.
    #[expect(
        clippy::manual_clamp,
        reason = "`f32::clamp` propagates NaN; this form answers zero for it"
    )]
    let clamped = v.max(0.0).min(1.0);
    clamped
}

/// Hermite step: zero at or below `e0`, one at or above `e1`, and the
/// cubic `3t^2 - 2t^3` between — zero slope at both ends. With
/// `e0 > e1` the step falls instead of rising; with `e0 == e1` it is a
/// hard step at that edge.
#[must_use]
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = edge_fraction(e0, e1, x);
    t * t * (3.0 - 2.0 * t)
}

/// Perlin's quintic step `6t^5 - 15t^4 + 10t^3`: like [`smoothstep`]
/// with zero second derivative at both ends as well.
#[must_use]
pub fn smootherstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = edge_fraction(e0, e1, x);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Where `x` sits between two edges, clamped to `[0, 1]`; a hard step
/// when the edges coincide.
fn edge_fraction(e0: f32, e1: f32, x: f32) -> f32 {
    let range = e1 - e0;
    if range == 0.0 {
        if x < e0 { 0.0 } else { 1.0 }
    } else {
        clamp01((x - e0) / range)
    }
}

/// Step from `current` toward `target` by at most `max_delta`, never
/// overshooting. A negative or NaN `max_delta` does not move.
#[must_use]
pub fn move_towards(current: f32, target: f32, max_delta: f32) -> f32 {
    let max_delta = max_delta.max(0.0);
    let delta = target - current;
    if delta.abs() <= max_delta {
        target
    } else {
        current + max_delta.copysign(delta)
    }
}

/// Frame-rate independent exponential approach: the gap to `target`
/// shrinks by the factor `exp(-lambda * dt)`.
///
/// `lambda` is the decay rate per second (larger is snappier; the gap
/// halves every `ln 2 / lambda` seconds) and `dt` the elapsed seconds.
/// Splitting one step into several of the same total `dt` lands on the
/// same value, which is what a bare `lerp(current, target, k)` per
/// frame gets wrong.
///
/// A rate times time that is zero, negative or NaN (no time passed, or
/// nonsense) leaves `current` where it is — including an infinite rate
/// over zero time; an infinite one lands on `target`.
#[must_use]
pub fn damp(current: f32, target: f32, lambda: f32, dt: f32) -> f32 {
    if !(lambda > 0.0 && dt > 0.0) {
        return current;
    }
    lerp(current, target, 1.0 - (-lambda * dt).exp())
}

/// Critically damped spring toward `target`: no overshoot, smooth start
/// and stop. Returns the new value and the new velocity; feed the
/// velocity back in on the next call.
///
/// `smooth_time` is roughly the time to reach the target (seconds; at
/// least `1e-4`), `max_speed` caps the approach speed (`f32::INFINITY`
/// for no cap; negative or NaN is zero), `dt` is the elapsed seconds (a
/// `dt` that is not positive returns the inputs unchanged).
///
/// A step that would carry the value past the target, seen from where
/// it started, lands on the target with zero velocity. Starting exactly
/// on the target there is no side to pass, so a velocity in either
/// direction carries on and is pulled back — the same rule as the
/// vector form.
#[must_use]
pub fn smooth_damp(
    current: f32,
    target: f32,
    velocity: f32,
    smooth_time: f32,
    max_speed: f32,
    dt: f32,
) -> (f32, f32) {
    let elapsed = dt > 0.0;
    if !elapsed {
        return (current, velocity);
    }
    let smooth_time = smooth_time.max(1e-4);
    let omega = 2.0 / smooth_time;
    let x = omega * dt;
    // A rational approximation of exp(-x), stable for every step size.
    let decay = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
    let max_change = max_speed.max(0.0) * smooth_time;
    let change = clamp_total(current - target, -max_change, max_change);
    let goal = current - change;
    let temp = (velocity + omega * change) * dt;
    let new_velocity = (velocity - omega * temp) * decay;
    let output = goal + (change + temp) * decay;
    // Never pass the original target: land on it and stop if it would.
    if (target - current) * (output - target) > 0.0 {
        (target, 0.0)
    } else {
        (output, new_velocity)
    }
}

/// One step of a damped spring pulling `current` toward `target`,
/// integrated exactly, so it is stable and frame-rate independent for
/// any `dt`. Returns the new value and the new velocity.
///
/// `frequency` is the undamped oscillation rate in hertz (stiffness);
/// `damping_ratio` shapes the response: below one it overshoots and
/// rings, at one it is critically damped (fastest approach with no
/// overshoot), above one it creeps in. Zero never settles.
///
/// Hostile input: a frequency that is not positive and finite, or a
/// `dt` that is not positive and finite, returns the inputs unchanged;
/// a NaN or negative damping ratio is zero, and ratios above `1e6`
/// (already indistinguishable from a creep) are treated as `1e6`. The
/// terms are arranged so that a stiff spring (whose `omega^2` alone
/// would overflow) settles instead of answering NaN; a step whose
/// arithmetic still overflows — values or rates near the `f32` limits
/// — returns the inputs unchanged too, so the answer is always finite
/// for finite input.
#[must_use]
pub fn spring(
    current: f32,
    velocity: f32,
    target: f32,
    frequency: f32,
    damping_ratio: f32,
    dt: f32,
) -> (f32, f32) {
    let omega = TAU * frequency.max(0.0);
    let zeta = clamp_total(damping_ratio, 0.0, 1e6);
    if !(omega > 0.0 && omega.is_finite() && dt > 0.0 && dt.is_finite()) {
        return (current, velocity);
    }
    let x0 = current - target;
    let (x, v) = if (zeta - 1.0).abs() < 1e-4 {
        // Critically damped: a repeated real root. With k = omega dt,
        // x = e^-k (x0 + dt (v0 + omega x0)) and
        // v = e^-k (v0 - k (v0 + omega x0)), grouped so that k e^-k
        // (at most 1/e) multiplies first and nothing overflows when
        // e^-k underflows.
        let k = omega * dt;
        let decay = (-k).exp();
        let k_decay = k * decay;
        (
            decay * (x0 + velocity * dt) + k_decay * x0,
            (decay - k_decay) * velocity - (k_decay * omega) * x0,
        )
    } else if zeta < 1.0 {
        // Under-damped: a decaying oscillation.
        let root = (1.0 - zeta * zeta).sqrt();
        let damped = omega * root;
        let decay = (-zeta * omega * dt).exp();
        let (sin, cos) = (damped * dt).sin_cos();
        let amplitude = (velocity + zeta * omega * x0) / damped;
        // (zeta omega v0 + omega^2 x0) / damped, without forming omega^2.
        let pull = (zeta * velocity + omega * x0) / root;
        (
            decay * (x0 * cos + amplitude * sin),
            decay * (velocity * cos - pull * sin),
        )
    } else {
        // Over-damped: two real decay rates, -omega (zeta -+ s) with
        // s = sqrt(zeta^2 - 1). The slow one is written as
        // -omega / (zeta + s), which is the same number without the
        // cancellation of `zeta - s` at large ratios.
        let root = ((zeta - 1.0) * (zeta + 1.0)).sqrt();
        let r1 = -omega / (zeta + root);
        let r2 = -omega * (zeta + root);
        let c1 = (velocity - r2 * x0) / (r1 - r2);
        let c2 = x0 - c1;
        let (e1, e2) = ((r1 * dt).exp(), (r2 * dt).exp());
        (c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
    };
    let value = target + x;
    if value.is_finite() && v.is_finite() {
        (value, v)
    } else {
        (current, velocity)
    }
}

/// Wrap an angle into `(-PI, PI]`.
#[must_use]
pub fn wrap_angle(radians: f32) -> f32 {
    let wrapped = radians.rem_euclid(TAU);
    if wrapped > PI { wrapped - TAU } else { wrapped }
}

/// The shortest signed turn from `from` to `to`, in `(-PI, PI]`.
#[must_use]
pub fn delta_angle(from: f32, to: f32) -> f32 {
    wrap_angle(to - from)
}

/// Interpolate between two angles along the shorter arc. The result is
/// not wrapped: it is `a` plus a fraction of the shortest turn.
#[must_use]
pub fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    a + delta_angle(a, b) * t
}

/// Turn from `current` toward `target` along the shorter arc by at most
/// `max_delta` radians, never overshooting. A negative or NaN
/// `max_delta` does not move.
#[must_use]
pub fn move_towards_angle(current: f32, target: f32, max_delta: f32) -> f32 {
    let max_delta = max_delta.max(0.0);
    let delta = delta_angle(current, target);
    if delta.abs() <= max_delta {
        target
    } else {
        current + max_delta.copysign(delta)
    }
}

/// Whether two values differ by at most `epsilon`. False when either is
/// NaN.
#[must_use]
pub fn approx_eq(a: f32, b: f32, epsilon: f32) -> bool {
    (a - b).abs() <= epsilon
}

/// `v` wrapped into `[0, length)`, like a sawtooth — strictly below
/// `length`, so `(repeat(u, 1.0) * n) as usize` is a valid index. A
/// `length` that is not positive and finite, or a `v` that is not
/// finite, answers zero.
#[must_use]
pub fn repeat(v: f32, length: f32) -> f32 {
    if !(length > 0.0 && length.is_finite() && v.is_finite()) {
        return 0.0;
    }
    let wrapped = v.rem_euclid(length);
    // A tiny negative `v` wraps to `length - tiny`, which can round to
    // `length` itself: that is the start of the next period.
    if wrapped >= length { 0.0 } else { wrapped }
}

/// `v` bounced back and forth across `[0, length]`, like a triangle
/// wave. A `length` that is not positive and finite, or a `v` that is
/// not finite, answers zero.
#[must_use]
pub fn ping_pong(v: f32, length: f32) -> f32 {
    if !(length > 0.0 && length.is_finite() && v.is_finite()) {
        return 0.0;
    }
    let t = v.rem_euclid(2.0 * length);
    (length - (t - length).abs()).max(0.0)
}

/// Zero below `edge`, one at or above it.
#[must_use]
pub fn step(edge: f32, x: f32) -> f32 {
    if x < edge { 0.0 } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lerp_inverse_lerp_and_remap_agree() {
        assert!(approx_eq(lerp(2.0, 6.0, 0.25), 3.0, 1e-6));
        assert!(approx_eq(inverse_lerp(2.0, 6.0, 3.0), 0.25, 1e-6));
        assert!(approx_eq(remap(5.0, 0.0, 10.0, 100.0, 200.0), 150.0, 1e-4));
        assert!(approx_eq(
            remap_clamped(50.0, 0.0, 10.0, 1.0, 2.0),
            2.0,
            1e-6
        ));
        assert!(approx_eq(inverse_lerp(3.0, 3.0, 7.0), 0.0, 0.0));
    }

    #[test]
    fn steps_have_flat_ends_and_a_midpoint_of_one_half() {
        for f in [smoothstep, smootherstep] {
            assert!(approx_eq(f(1.0, 3.0, 0.0), 0.0, 0.0));
            assert!(approx_eq(f(1.0, 3.0, 9.0), 1.0, 0.0));
            assert!(approx_eq(f(1.0, 3.0, 2.0), 0.5, 1e-6));
            // Coincident edges are a hard step, not a NaN.
            assert!(approx_eq(f(2.0, 2.0, 2.0), 1.0, 0.0));
            assert!(approx_eq(f(2.0, 2.0, 1.9), 0.0, 0.0));
        }
    }

    #[test]
    fn damp_is_independent_of_how_the_time_is_split() {
        let whole = damp(0.0, 10.0, 4.0, 0.5);
        let mut split = 0.0;
        for _ in 0..50 {
            split = damp(split, 10.0, 4.0, 0.01);
        }
        assert!(approx_eq(whole, split, 1e-3), "{whole} vs {split}");
        assert!(approx_eq(move_towards(1.0, 5.0, 10.0), 5.0, 0.0));
        assert!(approx_eq(move_towards(1.0, -5.0, 2.0), -1.0, 1e-6));
    }

    /// The edge cases the helpers used to get wrong: an end of `lerp`
    /// lost to cancellation, NaN from an infinite rate over no time, a
    /// lopsided overshoot rule, a negative step that overshot, a slow
    /// spring root lost to cancellation, and a sawtooth that reached its
    /// excluded bound.
    #[test]
    fn scalar_helpers_hold_their_contracts_at_the_edges() {
        assert_eq!(lerp(1e8, 1.0, 1.0), 1.0);
        assert_eq!(lerp(1e8, 1.0, 0.0), 1e8);
        assert_eq!(lerp(3.0, 3.0, 0.7), 3.0);
        assert!((lerp(1e8, 1.0, 1.0 - 1.0 / 16_777_216.0) - 6.96).abs() < 0.05);
        assert_eq!(damp(1e8, 1.0, 50.0, 10.0), 1.0);
        assert_eq!(damp(4.0, 1.0, f32::INFINITY, 0.0), 4.0);
        assert_eq!(damp(4.0, 1.0, f32::INFINITY, 0.1), 1.0);
        assert_eq!(damp(4.0, 1.0, f32::NAN, 0.1), 4.0);
        // Starting on the target, a velocity either way carries on.
        let (up, up_velocity) = smooth_damp(5.0, 5.0, 1.61, 0.3, f32::INFINITY, 1.0 / 60.0);
        let (down, down_velocity) = smooth_damp(5.0, 5.0, -1.61, 0.3, f32::INFINITY, 1.0 / 60.0);
        assert!(up > 5.0 && down < 5.0, "{up} {down}");
        assert!((up - 5.0 + (down - 5.0)).abs() < 1e-6);
        assert!((up_velocity + down_velocity).abs() < 1e-6);
        assert_eq!(smooth_damp(1.0, 5.0, 0.0, 0.3, 10.0, f32::NAN), (1.0, 0.0));
        assert_eq!(move_towards(0.0, 1.0, -5.0), 0.0);
        assert_eq!(move_towards(0.0, 1.0, f32::NAN), 0.0);
        assert_eq!(move_towards_angle(0.0, 1.0, -5.0), 0.0);
        // A strongly over-damped spring still creeps, at the rate the
        // slow root -omega / (zeta + sqrt(zeta^2 - 1)) says.
        for zeta in [500.0_f32, 5000.0] {
            let (x, _) = spring(0.0, 0.0, 1.0, 1.0, zeta, 1.0);
            let omega = f64::from(TAU);
            let zeta = f64::from(zeta);
            let slow = -omega / (zeta + (zeta * zeta - 1.0).sqrt());
            let expected = 1.0 - (slow * 1.0).exp();
            assert!(
                (f64::from(x) - expected).abs() < 1e-3 * expected,
                "{zeta}: {x} vs {expected}"
            );
        }
        assert_eq!(spring(2.0, 1.0, 5.0, 1.0, 0.5, f32::INFINITY), (2.0, 1.0));
        assert_eq!(spring(2.0, 1.0, 5.0, f32::NAN, 0.5, 0.1), (2.0, 1.0));
        assert!(spring(2.0, 1.0, 5.0, 1.0, f32::INFINITY, 0.1).0.is_finite());
        // A stiff spring (omega^2 overflows) settles on its target in
        // every regime; one whose numbers overflow anyway stays put.
        for zeta in [0.0, 0.5, 1.0, 3.0] {
            let (x, v) = spring(0.0, 0.0, 1.0, 1e19, zeta, 1.0);
            assert!(x.is_finite() && v.is_finite(), "{zeta}: {x} {v}");
            if zeta > 0.0 {
                assert_eq!((x, v), (1.0, 0.0), "{zeta}");
            }
        }
        assert_eq!(spring(-3e38, 0.0, 3e38, 1.0, 0.5, 0.1), (-3e38, 0.0));
        assert!(repeat(-1e-9, 1.0) < 1.0);
        assert_eq!(repeat(-1e-9, 1.0), 0.0);
        assert_eq!(repeat(5.0, 0.0), 0.0);
        assert_eq!(repeat(f32::NAN, 2.0), 0.0);
        assert_eq!(ping_pong(3.0, -1.0), 0.0);
        assert_eq!(clamp_total(5.0, 0.0, 1.0), 1.0);
        assert_eq!(clamp_total(0.5, 1.0, 0.0), 0.0, "the upper bound wins");
        assert_eq!(clamp_total(f32::NAN, 2.0, 3.0), 2.0);
        assert_eq!(clamp_total(9.0, f32::NAN, 3.0), 3.0);
        assert_eq!(clamp_total(-9.0, -1.0, f32::NAN), -1.0);
    }

    #[test]
    fn smooth_damp_settles_without_overshoot() {
        let (mut value, mut velocity) = (0.0, 0.0);
        let mut highest = 0.0_f32;
        for _ in 0..600 {
            (value, velocity) = smooth_damp(value, 5.0, velocity, 0.3, f32::INFINITY, 1.0 / 60.0);
            highest = highest.max(value);
        }
        assert!(approx_eq(value, 5.0, 1e-3), "{value}");
        assert!(highest <= 5.0 + 1e-4, "overshot to {highest}");
    }

    /// Splitting a step must not change where a spring ends up, each
    /// damping regime must behave as named, and the three closed forms
    /// must agree where they meet.
    #[test]
    fn springs_are_exact_in_every_damping_regime() {
        for zeta in [0.3, 1.0, 2.5] {
            let whole = spring(0.0, 0.0, 1.0, 2.0, zeta, 0.4);
            let (mut x, mut v) = (0.0, 0.0);
            for _ in 0..40 {
                (x, v) = spring(x, v, 1.0, 2.0, zeta, 0.01);
            }
            assert!(
                approx_eq(whole.0, x, 1e-3) && approx_eq(whole.1, v, 2e-2),
                "{zeta}"
            );
        }
        let mut peak = 0.0_f32;
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..600 {
            (x, v) = spring(x, v, 1.0, 2.0, 0.3, 1.0 / 120.0);
            peak = peak.max(x);
        }
        assert!(peak > 1.2, "under-damped overshoots: {peak}");
        assert!(approx_eq(x, 1.0, 1e-3) && approx_eq(v, 0.0, 1e-2));
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..600 {
            (x, v) = spring(x, v, 1.0, 2.0, 1.0, 1.0 / 120.0);
            assert!(x <= 1.0 + 1e-5, "critically damped never overshoots");
        }
        assert!(approx_eq(x, 1.0, 1e-3));
        let just_under = spring(0.0, 3.0, 1.0, 2.0, 0.9998, 0.1);
        let just_over = spring(0.0, 3.0, 1.0, 2.0, 1.0002, 0.1);
        let critical = spring(0.0, 3.0, 1.0, 2.0, 1.0, 0.1);
        assert!(approx_eq(just_under.0, critical.0, 1e-3));
        assert!(approx_eq(just_over.0, critical.0, 1e-3));
        assert_eq!(spring(2.0, 1.0, 5.0, 0.0, 1.0, 0.1), (2.0, 1.0));
    }

    #[test]
    fn angles_wrap_and_take_the_short_way_round() {
        assert!(approx_eq(wrap_angle(3.0 * PI), PI, 1e-5));
        assert!(approx_eq(wrap_angle(-0.5 * PI), -0.5 * PI, 1e-6));
        let from = 170.0_f32.to_radians();
        let to = -170.0_f32.to_radians();
        assert!(approx_eq(
            delta_angle(from, to),
            20.0_f32.to_radians(),
            1e-5
        ));
        assert!(approx_eq(wrap_angle(lerp_angle(from, to, 0.5)), PI, 1e-5));
        assert!(approx_eq(ping_pong(2.5, 2.0), 1.5, 1e-6));
        assert!(approx_eq(repeat(-0.5, 2.0), 1.5, 1e-6));
    }
}
