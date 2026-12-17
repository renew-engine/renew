//! Springs and smoothing: ways for a value to chase a target.
//!
//! Everything here is integrated in closed form, so the motion does not
//! depend on the frame rate and cannot overshoot or explode on a long
//! frame: one step of ten seconds lands where ten thousand steps of a
//! millisecond do, as long as the target holds still in between.
//!
//! Bad numbers follow the crate's rules: a time step that is not finite
//! or is negative counts as zero (nothing moves, nothing is poisoned); a
//! frequency that is not finite counts as zero and one above a megahertz
//! as a megahertz; a damping ratio that is not a number counts as
//! critical and a negative one as zero.

use core::f32::consts::TAU;

use renew_math::{Quat, Vec2, Vec3, delta_angle};

use crate::animatable::{Animatable, MAX_COMPONENTS, all_finite, narrow, wide};
use crate::num::{Bound, exceeds, finite_or, step};

/// The fraction of the remaining distance covered in `dt` seconds by
/// exponential smoothing with the given time constant:
/// `1 − e^(−dt / time_constant)`.
///
/// After one time constant 63% of the gap is closed, after three, 95%.
/// A time constant that is zero, negative or not a number means "no
/// smoothing" and answers one; a time step that is not finite or is
/// negative answers zero.
#[must_use]
pub fn damp_factor(time_constant: f32, dt: f32) -> f32 {
    // Written so a NaN time constant takes the "no smoothing" branch.
    if !exceeds(time_constant, 0.0) {
        return 1.0;
    }
    let dt = step(dt);
    if dt <= 0.0 {
        return 0.0;
    }
    1.0 - (-dt / time_constant).exp()
}

/// Exponential smoothing of `current` toward `target` with a time
/// constant in seconds. Rotations move along the shortest arc.
#[must_use]
pub fn exp_smooth<T: Animatable>(current: T, target: T, time_constant: f32, dt: f32) -> T {
    T::lerp(current, target, damp_factor(time_constant, dt))
}

/// The decay rate and decay factor of one `smooth_damp` step, and the
/// largest error the speed limit lets the spring see.
fn smooth_damp_terms(smooth_time: f32, max_speed: f32, dt: f32) -> (f32, f32, f32) {
    // `max` ignores a NaN operand: a smoothing time that is not a
    // number becomes the minimum.
    let smooth_time = smooth_time.max(1.0e-4);
    let omega = 2.0 / smooth_time;
    let max_change = if max_speed >= 0.0 {
        max_speed * smooth_time
    } else {
        f32::INFINITY
    };
    // Past a hundred time constants the exponential is zero and the
    // products around it would overflow: the spring has simply arrived.
    let decay = if omega * dt > 100.0 {
        0.0
    } else {
        (-omega * dt).exp()
    };
    (omega, decay, max_change)
}

/// Moves `current` toward `target` like a critically damped spring that
/// would arrive in roughly `smooth_time` seconds, its approach limited
/// to `max_speed` (pass `f32::INFINITY` for no limit; a negative limit
/// or one that is not a number also means none) and never past the
/// target. `velocity` is the caller-kept state.
///
/// The target is taken to hold still for the step. Without a speed
/// limit the result then does not depend on how the time is cut into
/// steps. **While the speed limit is biting it does**, by a few
/// percent: the limit is applied to the spring's error once per step,
/// so a longer step holds the limited speed longer — and one call
/// never travels further than `max_speed × smooth_time`, however long
/// the step.
///
/// A time step that is not finite or is negative returns `current`
/// unchanged; a velocity that is not finite is restarted from zero.
#[must_use]
pub fn smooth_damp(
    current: f32,
    target: f32,
    velocity: &mut f32,
    smooth_time: f32,
    max_speed: f32,
    dt: f32,
) -> f32 {
    let dt = step(dt);
    if dt <= 0.0 {
        return current;
    }
    if !velocity.is_finite() {
        *velocity = 0.0;
    }
    let (omega, decay, max_change) = smooth_damp_terms(smooth_time, max_speed, dt);
    let change = (current - target).bound(-max_change, max_change);
    let chased = current - change;
    let mut output = chased;
    if decay > 0.0 {
        let temp = (*velocity + omega * change) * dt;
        *velocity = (*velocity - omega * temp) * decay;
        output += (change + temp) * decay;
    } else {
        *velocity = 0.0;
    }
    // A spring with inherited velocity can swing through; a smoothed
    // value is expected to stop at the target instead — from either
    // side, and when it starts exactly on it.
    let gap = target - current;
    let passed = if gap > 0.0 {
        output > target
    } else if gap < 0.0 {
        output < target
    } else {
        true
    };
    if passed {
        output = target;
        *velocity = 0.0;
    }
    output
}

/// [`smooth_damp`] for angles in radians: chases the target the short
/// way round. The result is not wrapped.
#[must_use]
pub fn smooth_damp_angle(
    current: f32,
    target: f32,
    velocity: &mut f32,
    smooth_time: f32,
    max_speed: f32,
    dt: f32,
) -> f32 {
    let target = current + delta_angle(current, target);
    smooth_damp(current, target, velocity, smooth_time, max_speed, dt)
}

macro_rules! smooth_damp_vector {
    ($(#[$doc:meta])* $name:ident, $vector:ty) => {
        $(#[$doc])*
        #[must_use]
        pub fn $name(
            current: $vector,
            target: $vector,
            velocity: &mut $vector,
            smooth_time: f32,
            max_speed: f32,
            dt: f32,
        ) -> $vector {
            let dt = step(dt);
            if dt <= 0.0 {
                return current;
            }
            if !velocity.is_finite() {
                *velocity = <$vector>::splat(0.0);
            }
            let (omega, decay, max_change) = smooth_damp_terms(smooth_time, max_speed, dt);
            let mut change = current - target;
            let distance = change.length();
            if distance > max_change && distance > 0.0 {
                change *= max_change / distance;
            }
            let chased = current - change;
            let mut output = chased;
            if decay > 0.0 {
                let temp = (*velocity + change * omega) * dt;
                *velocity = (*velocity - temp * omega) * decay;
                output += (change + temp) * decay;
            } else {
                *velocity = <$vector>::splat(0.0);
            }
            let gap = target - current;
            if gap.dot(output - target) > 0.0 || gap.length_squared() <= 0.0 {
                output = target;
                *velocity = <$vector>::splat(0.0);
            }
            output
        }
    };
}

smooth_damp_vector!(
    /// [`smooth_damp`] for a 2D point; `max_speed` limits the speed
    /// along the straight line to the target.
    smooth_damp_vec2,
    Vec2
);
smooth_damp_vector!(
    /// [`smooth_damp`] for a 3D point; `max_speed` limits the speed
    /// along the straight line to the target.
    smooth_damp_vec3,
    Vec3
);

/// How a damped spring's offset and velocity map across one time step:
/// `offset' = pp·offset + pv·velocity`, `velocity' = vp·offset +
/// vv·velocity`. Exact for any step length, and finite for any
/// parameters. Worked in `f64`: the products of a large offset and a
/// large coefficient must not overflow on the way to a finite answer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    pp: f64,
    pv: f64,
    vp: f64,
    vv: f64,
}

/// `expm1(x) / x`, which is 1 at `x = 0`: the well-conditioned form of
/// `(e^x − 1) / x` the over-damped spring is written in.
fn relative_growth(x: f64) -> f64 {
    if x.abs() < 1.0e-300 {
        1.0
    } else {
        x.exp_m1() / x
    }
}

/// A frequency in hertz as an angular frequency: not finite counts as
/// zero, more than a megahertz as a megahertz.
fn angular(frequency: f32) -> f64 {
    core::f64::consts::TAU * f64::from(finite_or(frequency, 0.0).bound(0.0, 1.0e6))
}

/// A damping ratio made safe: not-a-number is critical, below zero is
/// zero.
fn ratio(damping_ratio: f32) -> f64 {
    if damping_ratio.is_nan() {
        1.0
    } else {
        f64::from(damping_ratio.max(0.0))
    }
}

impl Step {
    /// The spring has fully settled within the step.
    const SETTLED: Self = Self {
        pp: 0.0,
        pv: 0.0,
        vp: 0.0,
        vv: 0.0,
    };

    /// Nothing changes.
    const HOLD: Self = Self {
        pp: 1.0,
        pv: 0.0,
        vp: 0.0,
        vv: 1.0,
    };

    pub(crate) fn new(frequency: f32, damping_ratio: f32, dt: f32) -> Self {
        Self::wide(
            angular(frequency),
            ratio(damping_ratio),
            f64::from(step(dt)),
        )
    }

    /// The step for angular frequency `omega`, damping ratio `zeta`
    /// and a step `dt` already made safe.
    fn wide(omega: f64, zeta: f64, dt: f64) -> Self {
        if dt <= 0.0 {
            return Self::HOLD;
        }
        if omega < 1.0e-6 {
            // No restoring force: the value coasts.
            return Self {
                pp: 1.0,
                pv: dt,
                vp: 0.0,
                vv: 1.0,
            };
        }
        if !zeta.is_finite() {
            // Infinitely damped: the velocity dies at once and the
            // value stays where it is.
            return Self {
                pp: 1.0,
                pv: 0.0,
                vp: 0.0,
                vv: 0.0,
            };
        }
        if zeta > 1.0 + 1.0e-4 {
            // Two real roots, slow and fast, with slow·fast = omega².
            // The slow one is written as a quotient: the difference
            // `zeta − root` cancels to nothing for a large ratio.
            let root = (zeta * zeta - 1.0).sqrt();
            let slow = -omega / (zeta + root);
            let fast = -omega * (zeta + root);
            let e_slow = (slow * dt).exp();
            let e_fast = (fast * dt).exp();
            // (e_slow − e_fast) / (slow − fast), from the differences
            // to one so a short step does not cancel; zero when the
            // fast root has run off to infinity.
            let quotient = ((slow * dt).exp_m1() - (fast * dt).exp_m1()) / (slow - fast);
            if !quotient.is_finite() {
                return Self::SETTLED;
            }
            Self {
                pp: e_slow - slow * quotient,
                pv: quotient,
                vp: -omega * omega * quotient,
                vv: e_fast + slow * quotient,
            }
        } else if zeta < 1.0 - 1.0e-4 {
            let decay = zeta * omega * dt;
            let damped = omega * (1.0 - zeta * zeta).sqrt();
            let phase = damped * dt;
            if decay > 700.0 {
                return Self::SETTLED;
            }
            if phase.is_nan() || phase >= 1.0e15 {
                // An undamped spring over a step too long to have a
                // phase: leave it where it is rather than invent one.
                return Self::HOLD;
            }
            let envelope = (-decay).exp();
            let (sine, cosine) = phase.sin_cos();
            let ratio = zeta * omega / damped;
            Self {
                pp: envelope * (cosine + ratio * sine),
                pv: envelope * sine / damped,
                vp: -envelope * sine * omega * omega / damped,
                vv: envelope * (cosine - ratio * sine),
            }
        } else {
            let decay = omega * dt;
            if decay > 700.0 {
                return Self::SETTLED;
            }
            let envelope = (-decay).exp();
            Self {
                pp: envelope * (1.0 + decay),
                pv: envelope * dt,
                vp: -envelope * omega * decay,
                vv: envelope * (1.0 - decay),
            }
        }
    }

    /// One component across the step.
    #[inline]
    fn advance(self, offset: f64, velocity: f64) -> (f64, f64) {
        (
            self.pp * offset + self.pv * velocity,
            self.vp * offset + self.vv * velocity,
        )
    }

    /// Every component across the step, saturated to `f32`'s range.
    pub(crate) fn apply<T: Animatable>(self, offset: T, velocity: T) -> (T, T) {
        let (offset, velocity) = (wide(offset), wide(velocity));
        let mut moved = [0.0f64; MAX_COMPONENTS];
        let mut speed = [0.0f64; MAX_COMPONENTS];
        for index in 0..MAX_COMPONENTS {
            (moved[index], speed[index]) = self.advance(offset[index], velocity[index]);
        }
        (narrow(moved), narrow(speed))
    }
}

/// How an input that moves in a straight line across one step drives a
/// second-order system `y + k1·y' + k2·y'' = x + k3·x'`: with `Δx` the
/// input's change over the step and the offset measured from the
/// input's value at the start,
/// `y' = x₁ + pp·(y − x₀) + pv·v − position_gain·Δx` and
/// `v' = vp·(y − x₀) + vv·v + velocity_gain·Δx`.
///
/// Written in `Δx` rather than in the input's velocity `Δx / dt`, so a
/// vanishing step cannot divide anything by zero: as the step shrinks
/// `position_gain` tends to 1 and `velocity_gain` to `k3 / k2`, the kick an
/// instant jump of the input gives.
#[derive(Clone, Copy, Debug)]
struct Ramp {
    step: Step,
    position_gain: f64,
    velocity_gain: f64,
}

impl Ramp {
    /// For angular frequency `omega`, damping ratio `zeta`, `lead =
    /// k3 − k1` seconds and a step `dt` already made safe and positive.
    fn new(omega: f64, zeta: f64, lead: f64, dt: f64) -> Self {
        let step = Step::wide(omega, zeta, dt);
        let fastest = if zeta > 1.0 {
            omega * (zeta + (zeta * zeta - 1.0).sqrt())
        } else {
            omega
        };
        let w2 = omega * omega;
        let (position_gain, velocity_gain) = if fastest * dt < 1.0e-3 {
            // A step far shorter than the system's fastest motion: the
            // closed forms below would divide rounding noise by `dt`.
            // Their Taylor series, to second order in the step, are
            // exact to about one part in a million here.
            let wobble = w2 * (4.0 * zeta * zeta - 1.0);
            let value = 1.0 - zeta * omega * dt - lead * w2 * dt / 2.0
                + (wobble / 6.0 + lead * zeta * w2 * omega / 3.0) * dt * dt;
            let rate =
                2.0 * zeta * omega + lead * w2 - (wobble / 2.0 + lead * zeta * w2 * omega) * dt;
            (value, rate)
        } else if zeta > 1.0 + 1.0e-4 && step.pv != 0.0 {
            // Over-damped: in terms of g(x) = expm1(x) / x for both
            // roots, which keeps the slow root's tiny contribution.
            let root = (zeta * zeta - 1.0).sqrt();
            let slow = -omega / (zeta + root);
            let fast = -omega * (zeta + root);
            let (g_slow, g_fast) = (relative_growth(slow * dt), relative_growth(fast * dt));
            let gap = fast - slow;
            let held = (fast * g_fast - slow * g_slow) / gap; // pv / dt
            let lost = w2 * (g_fast - g_slow) / gap; // (1 − pp) / dt
            let braked = -(fast * fast * g_fast - slow * slow * g_slow) / gap; // (1 − vv) / dt
            (held - lead * lost, braked + w2 * held * lead)
        } else {
            (
                (step.pv - lead * (1.0 - step.pp)) / dt,
                (1.0 - step.vv - step.vp * lead) / dt,
            )
        };
        Self {
            step,
            position_gain,
            velocity_gain,
        }
    }
}

/// A damped spring pulling `value` toward `target`.
///
/// `frequency` is the undamped natural frequency in hertz (how fast it
/// responds); `damping_ratio` is 1 for critical damping (fastest
/// arrival with no overshoot from rest), below 1 to ring, above 1 to
/// creep. Stepped in closed form: any `dt` is stable and exact, and a
/// `dt` that is not finite or is negative leaves the spring untouched.
///
/// One bad number never poisons it: a kick that is not finite is
/// ignored, a target that is not finite holds the spring where it is
/// until a real one arrives, and a value or velocity that is not finite
/// (written into the public fields) is repaired by the next `update` —
/// the value snaps to the target, the velocity to rest. Values near the
/// ends of `f32`'s range saturate there rather than overflow.
///
/// For rotations use [`SpringQuat`]; this type treats its value as a
/// point in a linear space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring<T> {
    /// Where the value is now.
    pub value: T,
    /// How fast it is moving, per second.
    pub velocity: T,
    /// Where it is being pulled.
    pub target: T,
    /// Undamped natural frequency, hertz.
    pub frequency: f32,
    /// Damping ratio: 1 is critical.
    pub damping_ratio: f32,
}

impl<T: Animatable> Spring<T> {
    /// A spring at rest at `value`, targeting it.
    #[must_use]
    pub fn new(value: T, frequency: f32, damping_ratio: f32) -> Self {
        Self {
            value,
            velocity: T::ZERO,
            target: value,
            frequency,
            damping_ratio,
        }
    }

    /// A critically damped spring at rest at `value`.
    #[must_use]
    pub fn critical(value: T, frequency: f32) -> Self {
        Self::new(value, frequency, 1.0)
    }

    /// Advances by `dt` seconds and returns the new value.
    pub fn update(&mut self, dt: f32) -> T {
        if !all_finite(self.velocity) {
            self.velocity = T::ZERO;
        }
        let target_ok = all_finite(self.target);
        if !all_finite(self.value) {
            self.value = if target_ok { self.target } else { T::REST };
            self.velocity = T::ZERO;
        }
        if step(dt) > 0.0 && target_ok {
            let step = Step::new(self.frequency, self.damping_ratio, dt);
            let (value, target, velocity) =
                (wide(self.value), wide(self.target), wide(self.velocity));
            let mut moved = [0.0f64; MAX_COMPONENTS];
            let mut speed = [0.0f64; MAX_COMPONENTS];
            for index in 0..MAX_COMPONENTS {
                let (offset, rate) = step.advance(value[index] - target[index], velocity[index]);
                moved[index] = target[index] + offset;
                speed[index] = rate;
            }
            self.value = narrow(moved);
            self.velocity = narrow(speed);
        }
        self.value
    }

    /// Sets a new target, advances by `dt` seconds and returns the new
    /// value.
    pub fn update_toward(&mut self, target: T, dt: f32) -> T {
        self.target = target;
        self.update(dt)
    }

    /// Adds `velocity` instantly: a kick the spring then absorbs. A
    /// kick that is not finite is ignored; a sum beyond `f32`'s range
    /// saturates.
    pub fn impulse(&mut self, velocity: T) {
        if all_finite(velocity) {
            let (now, kick) = (wide(self.velocity), wide(velocity));
            self.velocity = narrow(core::array::from_fn(|i| now[i] + kick[i]));
        }
    }

    /// Jumps to `value` at rest and targets it.
    pub fn snap(&mut self, value: T) {
        self.value = value;
        self.target = value;
        self.velocity = T::ZERO;
    }

    /// Whether every component of the offset and the velocity is within
    /// `epsilon` of rest. A spring holding a value that is not a number
    /// is not settled.
    #[must_use]
    pub fn is_settled(&self, epsilon: f32) -> bool {
        let mut scratch = [0.0f32; 8];
        let width = T::COMPONENTS.min(scratch.len());
        self.value.sub(self.target).write(&mut scratch);
        let offset_small = scratch[..width].iter().all(|c| c.abs() <= epsilon);
        self.velocity.write(&mut scratch);
        offset_small && scratch[..width].iter().all(|c| c.abs() <= epsilon)
    }
}

/// A damped spring for rotations: `value` chases `target` along the
/// shortest arc, carrying angular momentum.
///
/// The spring acts on the rotation vector from target to value, so a
/// rotation about one axis behaves exactly like a scalar [`Spring`] on
/// the angle. Bad numbers are handled as for [`Spring`]: a kick that is
/// not finite is ignored, a target that cannot be normalised holds the
/// spring, and a broken value or velocity is repaired by the next
/// `update`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringQuat {
    /// The current rotation (unit).
    pub value: Quat,
    /// Angular velocity, world frame, radians per second.
    pub angular_velocity: Vec3,
    /// The rotation being chased (unit).
    pub target: Quat,
    /// Undamped natural frequency, hertz.
    pub frequency: f32,
    /// Damping ratio: 1 is critical.
    pub damping_ratio: f32,
}

impl SpringQuat {
    /// A rotation spring at rest at `value`, targeting it.
    #[must_use]
    pub fn new(value: Quat, frequency: f32, damping_ratio: f32) -> Self {
        Self {
            value,
            angular_velocity: Vec3::ZERO,
            target: value,
            frequency,
            damping_ratio,
        }
    }

    /// A critically damped rotation spring at rest at `value`.
    #[must_use]
    pub fn critical(value: Quat, frequency: f32) -> Self {
        Self::new(value, frequency, 1.0)
    }

    /// Advances by `dt` seconds and returns the new rotation.
    pub fn update(&mut self, dt: f32) -> Quat {
        if !self.angular_velocity.is_finite() {
            self.angular_velocity = Vec3::ZERO;
        }
        let target = self.target.try_normalize();
        if self.value.try_normalize().is_none() {
            self.value = target.unwrap_or(Quat::IDENTITY);
            self.angular_velocity = Vec3::ZERO;
        }
        if step(dt) > 0.0 && target.is_some() {
            let step = Step::new(self.frequency, self.damping_ratio, dt);
            let offset = (self.value * self.target.conjugate()).to_scaled_axis();
            let (offset, velocity) = step.apply(offset, self.angular_velocity);
            self.value = (Quat::from_scaled_axis(offset) * self.target).normalize_or_identity();
            self.angular_velocity = velocity;
        }
        self.value
    }

    /// Sets a new target, advances by `dt` seconds and returns the new
    /// rotation.
    pub fn update_toward(&mut self, target: Quat, dt: f32) -> Quat {
        self.target = target;
        self.update(dt)
    }

    /// Adds angular velocity instantly (world frame, radians/second).
    /// A kick that is not finite is ignored.
    pub fn impulse(&mut self, angular_velocity: Vec3) {
        if angular_velocity.is_finite() {
            self.angular_velocity += angular_velocity;
            if !self.angular_velocity.is_finite() {
                self.angular_velocity = Vec3::ZERO;
            }
        }
    }

    /// Jumps to `value` at rest and targets it.
    pub fn snap(&mut self, value: Quat) {
        self.value = value;
        self.target = value;
        self.angular_velocity = Vec3::ZERO;
    }
}

/// Second-order dynamics: an output that follows an input the way a
/// tuned mass-spring-damper would, described by three designer numbers.
///
/// - `frequency` (hertz): how quickly the output responds.
/// - `damping`: 0 rings forever, below 1 overshoots and settles, 1 is
///   critical, above 1 is sluggish.
/// - `response`: 0 starts smoothly from rest; 1 reacts immediately to
///   input changes; above 1 overshoots the input; negative anticipates
///   by first moving the other way.
///
/// Solves `y + k1·y' + k2·y'' = x + k3·x'` **exactly** for an input
/// that moves in a straight line across each step (from the previous
/// target to this one), using the same closed form as [`Spring`]. A
/// long frame therefore lands where many short ones would: a critically
/// damped follower never passes a target that holds still, whatever
/// the step. An input that jumps is read as a ramp across the frame it
/// jumped in, so the size of that one frame colours the first instant
/// of the response.
///
/// The update is written in terms of how far the input moved, never in
/// terms of a speed divided out of a step, so a vanishingly short step
/// is as safe as a long one. One bad number never poisons it: a target
/// or target velocity that is not finite is ignored for that update (a
/// bad velocity counts as zero), and a state broken by a `reset` or
/// `new` with a value that is not finite is rebuilt at the next finite
/// target. Values near the ends of `f32`'s range saturate there.
///
/// Treats its value as a point in a linear space (use [`SpringQuat`]
/// for rotations).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SecondOrder<T> {
    previous_input: T,
    value: T,
    velocity: T,
    frequency: f32,
    zeta: f32,
    /// `k3 − k1`, seconds: how far ahead of (positive) or behind the
    /// input a steadily moving output sits, per unit of input speed.
    lead: f32,
}

impl<T: Animatable> SecondOrder<T> {
    /// A system at rest at `initial` with the given response shape.
    #[must_use]
    pub fn new(frequency: f32, damping: f32, response: f32, initial: T) -> Self {
        let mut system = Self {
            previous_input: initial,
            value: initial,
            velocity: T::ZERO,
            frequency: 0.0,
            zeta: 1.0,
            lead: 0.0,
        };
        system.set_response(frequency, damping, response);
        system
    }

    /// Changes the response shape without disturbing the current
    /// motion. A frequency that is not finite or is below 0.0001 Hz
    /// counts as 0.0001 Hz; a damping that is not a number counts as
    /// critical; a response that is not finite counts as zero, and one
    /// beyond ±1000 as ±1000.
    pub fn set_response(&mut self, frequency: f32, damping: f32, response: f32) {
        self.frequency = finite_or(frequency, 0.0).bound(1.0e-4, 1.0e6);
        self.zeta = if damping.is_nan() {
            1.0
        } else {
            damping.bound(0.0, 1.0e6)
        };
        let omega = TAU * self.frequency;
        // k1 = 2·zeta / omega and k3 = response·zeta / omega.
        self.lead = (finite_or(response, 0.0).bound(-1.0e3, 1.0e3) - 2.0) * self.zeta / omega;
    }

    /// Advances by `dt` seconds toward `target`, taking the target to
    /// have moved in a straight line from its previous value. A `dt`
    /// that is not finite, zero or negative changes nothing.
    pub fn update(&mut self, dt: f32, target: T) -> T {
        if !all_finite(target) {
            return self.value;
        }
        self.repair(target);
        let dt = step(dt);
        if dt <= 0.0 {
            return self.value;
        }
        let start = wide(self.previous_input);
        self.previous_input = target;
        self.advance(f64::from(dt), start, wide(target))
    }

    /// Advances by `dt` seconds toward `target`, whose velocity the
    /// caller knows: the input is taken to have arrived at `target`
    /// moving steadily at `target_velocity` across the step. A target
    /// that is not finite is ignored; a velocity that is not finite
    /// counts as zero.
    pub fn update_with_velocity(&mut self, dt: f32, target: T, target_velocity: T) -> T {
        if !all_finite(target) {
            return self.value;
        }
        self.repair(target);
        self.previous_input = target;
        let dt = step(dt);
        if dt <= 0.0 {
            return self.value;
        }
        let end = wide(target);
        let dt = f64::from(dt);
        let start = if all_finite(target_velocity) {
            let velocity = wide(target_velocity);
            core::array::from_fn(|i| end[i] - velocity[i] * dt)
        } else {
            end
        };
        self.advance(dt, start, end)
    }

    /// The exact response over a step of `dt` seconds to an input
    /// moving in a straight line from `start` to `end`, per component in
    /// `f64`, saturated to `f32`'s range.
    fn advance(&mut self, dt: f64, start: [f64; MAX_COMPONENTS], end: [f64; MAX_COMPONENTS]) -> T {
        let omega = core::f64::consts::TAU * f64::from(self.frequency);
        let ramp = Ramp::new(omega, f64::from(self.zeta), f64::from(self.lead), dt);
        let (value, velocity) = (wide(self.value), wide(self.velocity));
        let mut out_value = [0.0f64; MAX_COMPONENTS];
        let mut out_velocity = [0.0f64; MAX_COMPONENTS];
        for index in 0..MAX_COMPONENTS {
            let moved = end[index] - start[index];
            let (offset, rate) = ramp
                .step
                .advance(value[index] - start[index], velocity[index]);
            out_value[index] = end[index] + offset - ramp.position_gain * moved;
            out_velocity[index] = rate + ramp.velocity_gain * moved;
        }
        self.value = narrow(out_value);
        self.velocity = narrow(out_velocity);
        self.value
    }

    /// Rebuilds a state that is not finite — only `new` or `reset`
    /// with such a value can make one — at rest on `target`.
    fn repair(&mut self, target: T) {
        if !all_finite(self.value) {
            self.value = target;
            self.velocity = T::ZERO;
        }
        if !all_finite(self.velocity) {
            self.velocity = T::ZERO;
        }
        if !all_finite(self.previous_input) {
            self.previous_input = target;
        }
    }

    /// The current output.
    #[must_use]
    pub fn value(&self) -> T {
        self.value
    }

    /// The current output velocity, per second.
    #[must_use]
    pub fn velocity(&self) -> T {
        self.velocity
    }

    /// Jumps to `value` at rest.
    pub fn reset(&mut self, value: T) {
        self.previous_input = value;
        self.value = value;
        self.velocity = T::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Time steps from a millisecond to ten seconds.
    const STEPS: [f32; 9] = [0.001, 0.004, 0.016, 0.05, 0.1, 0.25, 1.0, 3.0, 10.0];
    /// The fine step the long ones are compared against.
    const SLICE: f32 = 0.001;

    #[test]
    fn a_critically_damped_spring_converges_without_overshoot() {
        let mut spring = Spring::critical(0.0f32, 3.0);
        spring.target = 1.0;
        let mut previous = 0.0;
        for _ in 0..600 {
            let value = spring.update(1.0 / 120.0);
            assert!(value <= 1.0 + 1e-6, "overshoot: {value}");
            assert!(value >= previous - 1e-6, "went backwards: {value}");
            previous = value;
        }
        assert!((previous - 1.0).abs() < 1e-4, "did not arrive: {previous}");
        assert!(spring.is_settled(1e-3));
    }

    #[test]
    fn an_underdamped_spring_overshoots_and_an_overdamped_one_does_not() {
        let mut ringing = Spring::new(0.0f32, 2.0, 0.3);
        let mut creeping = Spring::new(0.0f32, 2.0, 2.5);
        ringing.target = 1.0;
        creeping.target = 1.0;
        let (mut peak, mut creep_peak) = (0.0f32, 0.0f32);
        for _ in 0..2000 {
            peak = peak.max(ringing.update(0.005));
            creep_peak = creep_peak.max(creeping.update(0.005));
        }
        assert!(peak > 1.2, "{peak}");
        assert!(creep_peak <= 1.0 + 1e-5, "{creep_peak}");
        assert!((ringing.value - 1.0).abs() < 1e-3);
        assert!((creeping.value - 1.0).abs() < 1e-3);
    }

    /// Every integrator here, one step of each length against the same
    /// time in millisecond steps.
    #[test]
    fn one_long_step_lands_where_many_short_ones_do_from_a_millisecond_to_ten_seconds() {
        for dt in STEPS {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small positive whole number of slices"
            )]
            let pieces = (dt / SLICE).round() as u32;
            for damping in [0.0, 0.4, 1.0, 1.8, 50.0] {
                let mut coarse = Spring::new(Vec3::ZERO, 1.5, damping);
                coarse.target = Vec3::new(1.0, -2.0, 0.5);
                coarse.impulse(Vec3::new(0.0, 4.0, 0.0));
                let mut fine = coarse;
                coarse.update(dt);
                for _ in 0..pieces {
                    fine.update(SLICE);
                }
                let gap = (coarse.value - fine.value).length();
                assert!(gap < 4e-3, "spring dt {dt} damping {damping}: {gap}");
                assert!(coarse.value.is_finite());

                let mut coarse = SecondOrder::new(1.5, damping, 0.0, 0.0f32);
                // Mid-move, so the long step starts with velocity.
                for _ in 0..6 {
                    coarse.update(1.0 / 60.0, 1.0);
                }
                let mut fine = coarse;
                coarse.update(dt, 1.0);
                for _ in 0..pieces {
                    fine.update(SLICE, 1.0);
                }
                let gap = (coarse.value() - fine.value()).abs();
                assert!(gap < 4e-3, "second order dt {dt} damping {damping}: {gap}");
            }
            let (mut coarse, mut coarse_velocity) = (0.0f32, 3.0f32);
            let (mut fine, mut fine_velocity) = (coarse, coarse_velocity);
            coarse = smooth_damp(coarse, 5.0, &mut coarse_velocity, 0.3, f32::INFINITY, dt);
            for _ in 0..pieces {
                fine = smooth_damp(fine, 5.0, &mut fine_velocity, 0.3, f32::INFINITY, SLICE);
            }
            assert!(
                (coarse - fine).abs() < 4e-3,
                "smooth damp dt {dt}: {coarse} {fine}"
            );
            // With a speed limit the step matters by a few percent, but
            // one long step still never passes the target.
            let mut limited_velocity = 3.0f32;
            let limited = smooth_damp(0.0, 5.0, &mut limited_velocity, 0.3, 4.0, dt);
            assert!(
                (0.0..=5.0).contains(&limited) && limited_velocity.is_finite(),
                "limited smooth damp dt {dt}: {limited}"
            );
            let mut eased = 0.0f32;
            eased = exp_smooth(eased, 5.0, 0.3, dt);
            assert!((0.0..=5.0).contains(&eased));
            let mut rotation = SpringQuat::new(Quat::IDENTITY, 2.0, 0.7);
            rotation.target = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 2.0);
            let mut fine = rotation;
            rotation.update(dt);
            for _ in 0..pieces {
                fine.update(SLICE);
            }
            assert!(
                rotation.value.dot(fine.value).abs() > 0.9999,
                "rotation dt {dt}"
            );
        }
    }

    /// M3: a hitch while a critically damped follower is mid-move must
    /// not throw it past its target.
    #[test]
    fn a_critically_damped_follower_never_passes_its_target_after_a_long_frame() {
        for hitch in STEPS {
            for (damping, response) in [(1.0, 0.0), (2.0, 0.0), (1.0, 1.0)] {
                let mut follower = SecondOrder::new(2.0, damping, response, 0.0f32);
                let mut highest = 0.0f32;
                for _ in 0..6 {
                    highest = highest.max(follower.update(1.0 / 60.0, 1.0));
                }
                highest = highest.max(follower.update(hitch, 1.0));
                for _ in 0..600 {
                    highest = highest.max(follower.update(1.0 / 60.0, 1.0));
                }
                assert!(
                    highest <= 1.0 + 2e-3,
                    "hitch {hitch} damping {damping} response {response}: reached {highest}"
                );
                assert!((follower.value() - 1.0).abs() < 2e-3);
            }
        }
        // Told that the target stands still, the response at a fixed
        // time does not depend on the frame rate at all.
        let at_quarter_second = |fps: u16| {
            let mut follower = SecondOrder::new(2.0, 0.5, 0.0, 0.0f32);
            let mut value = 0.0;
            for _ in 0..(fps / 4) {
                value = follower.update_with_velocity(1.0 / f32::from(fps), 1.0, 0.0);
            }
            value
        };
        assert!((at_quarter_second(40) - at_quarter_second(2000)).abs() < 2e-3);
    }

    #[test]
    fn second_order_dynamics_follow_a_moving_input_with_the_designed_lead() {
        // response 2 with critical damping: k3 = k1, so a steadily
        // moving input is tracked with no lag at all.
        let mut exact = SecondOrder::new(2.0, 1.0, 2.0, 0.0f32);
        let mut lagging = SecondOrder::new(2.0, 1.0, 0.0, 0.0f32);
        let mut input = 0.0;
        for _ in 0..600 {
            input += 3.0 / 60.0;
            exact.update(1.0 / 60.0, input);
            lagging.update(1.0 / 60.0, input);
        }
        assert!(
            (exact.value() - input).abs() < 1e-3,
            "{}",
            exact.value() - input
        );
        // response 0: behind by k1 = 2·zeta/omega seconds of travel.
        let behind = 3.0 * 2.0 / (TAU * 2.0);
        assert!((input - lagging.value() - behind).abs() < 1e-3);
        assert!((lagging.velocity() - 3.0).abs() < 1e-3);
    }

    /// m4: the stop at the target is the same from either side, and
    /// when the value starts exactly on it.
    #[test]
    fn smooth_damp_arrives_respects_the_speed_limit_and_stops_at_the_target() {
        let (mut value, mut velocity) = (0.0f32, 0.0f32);
        let mut fastest = 0.0f32;
        for _ in 0..1000 {
            let next = smooth_damp(value, 10.0, &mut velocity, 0.2, 5.0, 0.01);
            fastest = fastest.max((next - value) / 0.01);
            assert!(next <= 10.0 + 1e-5);
            value = next;
        }
        assert!((value - 10.0).abs() < 1e-3, "{value}");
        assert!(fastest <= 5.0 + 1e-2, "{fastest}");
        for carried in [3.0f32, -3.0] {
            let mut velocity = carried;
            let held = smooth_damp(10.0, 10.0, &mut velocity, 0.2, f32::INFINITY, 0.05);
            assert!(
                (held - 10.0).abs() < 1e-6 && velocity.abs() < 1e-6,
                "{carried}: {held}"
            );
            let mut velocity = Vec3::new(carried, 0.0, 0.0);
            let at = Vec3::new(1.0, 2.0, 3.0);
            let held = smooth_damp_vec3(at, at, &mut velocity, 0.2, f32::INFINITY, 0.05);
            assert!((held - at).length() < 1e-6 && velocity.length() < 1e-6);
        }
        let mut angular = 0.0;
        let turned = smooth_damp_angle(0.1, TAU - 0.1, &mut angular, 0.1, f32::INFINITY, 0.02);
        assert!(turned < 0.1, "should turn the short way: {turned}");
    }

    /// m5: the slow root of a heavily over-damped spring.
    #[test]
    fn a_heavily_over_damped_spring_still_creeps_at_the_right_rate() {
        for ratio in [200.0f32, 1000.0, 1.0e4] {
            let mut spring = Spring::new(0.0f32, 1.0, ratio);
            spring.target = 1.0;
            spring.update(0.96);
            // The slow root is −omega / (2·zeta) to first order.
            let expected = 1.0 - (-(TAU / (2.0 * ratio)) * 0.96).exp();
            assert!(
                (spring.value - expected).abs() <= 0.01 * expected,
                "ratio {ratio}: {} against {expected}",
                spring.value
            );
            assert!(spring.velocity > 0.0);
        }
        // Beyond what `f32` can resolve the spring simply stays put.
        for ratio in [1.0e6f32, 1.0e12, 1.0e30, f32::MAX] {
            let mut spring = Spring::new(0.0f32, 1.0, ratio);
            spring.target = 1.0;
            let value = spring.update(0.96);
            assert!((0.0..1.0e-3).contains(&value), "ratio {ratio}: {value}");
        }
    }

    #[test]
    fn rotation_springs_settle_on_the_target() {
        let target = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 2.0);
        let mut spring = SpringQuat::critical(Quat::IDENTITY, 2.0);
        spring.target = target;
        for _ in 0..400 {
            spring.update(0.01);
        }
        assert!(
            spring.value.dot(target).abs() > 0.9999,
            "{:?}",
            spring.value
        );
    }

    /// N3: one bad number — a vanishing step, a target or velocity that
    /// is not finite, a kick that is not a number, values at the ends of
    /// the range — leaves every integrator finite and back on its
    /// target soon after, without a wild swing on the way.
    #[test]
    fn one_bad_number_never_poisons_an_integrator() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            -f32::MAX,
            1.0e-45,
            f32::MIN_POSITIVE,
            1.0e-38,
            1.0e-30,
            1.0e-20,
            1.0e-7,
        ];
        let settles = |follower: &mut SecondOrder<f32>, what: &str, frames: u32| {
            for _ in 0..frames {
                let value = follower.update(1.0 / 60.0, 1.0);
                assert!(value.is_finite(), "{what}: {value}");
            }
            assert!(
                (follower.value() - 1.0).abs() < 1e-3 && follower.velocity().abs() < 1e-2,
                "{what}: {} {}",
                follower.value(),
                follower.velocity()
            );
        };
        for x in bad {
            // As a time step, from rest toward a target one unit away:
            // a jump read over a vanishing step is a step input, and a
            // critically damped follower never passes a step.
            for response in [0.0, 1.0, 2.0] {
                let mut follower = SecondOrder::new(2.0, 1.0, response, 0.0f32);
                let mut extreme = follower.update(x, 1.0).abs();
                for _ in 0..600 {
                    extreme = extreme.max(follower.update(1.0 / 60.0, 1.0).abs());
                }
                let bound = if response == 0.0 { 1.0 + 1e-3 } else { 1.5 };
                assert!(extreme <= bound, "dt {x} response {response}: {extreme}");
                assert!((follower.value() - 1.0).abs() < 1e-3);
            }
            // As a target, a target velocity, a reset value.
            let mut follower = SecondOrder::new(2.0, 1.0, 0.0, 0.0f32);
            follower.update(0.016, x);
            settles(&mut follower, "target", 600);
            // A finite but enormous input velocity or reset value is a
            // real (absurd) state, which a lightly damped system takes
            // longer to shake off; one that is not finite is ignored.
            let frames = if x.is_finite() { 6000 } else { 600 };
            let mut follower = SecondOrder::new(2.0, 0.5, 1.0, 0.0f32);
            follower.update_with_velocity(0.016, 1.0, x);
            settles(&mut follower, "target velocity", frames);
            follower.reset(x);
            settles(&mut follower, "reset", frames);
            let mut follower = SecondOrder::new(2.0, 1.0, 0.0, x);
            settles(&mut follower, "initial value", 600);

            // A scalar spring: kicked, retargeted, or written directly.
            for poke in 0..4 {
                let mut spring = Spring::new(0.0f32, 2.0, 0.7);
                match poke {
                    0 => spring.impulse(x),
                    1 => spring.target = x,
                    2 => spring.value = x,
                    _ => spring.velocity = x,
                }
                spring.update(0.016);
                spring.target = 1.0;
                for _ in 0..frames {
                    assert!(spring.update(1.0 / 60.0).is_finite(), "poke {poke} {x}");
                }
                assert!(spring.is_settled(1e-2) && (spring.value - 1.0).abs() < 1e-2);
            }
            // The ends of the range: the offset itself overflows `f32`.
            let mut wide_spring = Spring::new(f32::MAX, 2.0, 1.0);
            wide_spring.target = -f32::MAX;
            for _ in 0..600 {
                assert!(wide_spring.update(1.0 / 60.0).is_finite());
            }
            // A rotation spring kicked by a vector that is not finite.
            let mut rotation = SpringQuat::critical(Quat::IDENTITY, 2.0);
            rotation.impulse(Vec3::new(x, 0.0, x));
            rotation.target = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 1.0);
            for _ in 0..600 {
                rotation.update(1.0 / 60.0);
            }
            assert!(rotation.angular_velocity.is_finite(), "{x}");
            assert!(rotation.value.dot(rotation.target).abs() > 0.9999, "{x}");
        }
    }

    /// m6 and the class: no input poisons the state, and a finite
    /// spring stays finite whatever the step and the parameters.
    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_state() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN_POSITIVE,
            0.0,
            -1.0,
            1.0e30,
        ];
        for dt in bad {
            for parameter in bad {
                let mut spring = Spring::new(0.25f32, parameter, dt);
                spring.target = 1.0;
                spring.update(dt);
                spring.update(parameter);
                spring.frequency = 2.0;
                spring.damping_ratio = 1.0;
                let mut bounded = Spring::new(0.25f32, 2.0, parameter);
                bounded.target = 1.0;
                assert!(
                    bounded.update(dt).is_finite(),
                    "dt {dt} damping {parameter}"
                );
                assert!(bounded.velocity.is_finite());
                assert!(bounded.update(0.016).is_finite());

                let mut rotation = SpringQuat::new(Quat::IDENTITY, 2.0, parameter);
                rotation.target = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), 1.0);
                rotation.update(dt);
                assert!(rotation.update(0.016).dot(Quat::IDENTITY).is_finite());

                let mut follower = SecondOrder::new(parameter, dt, parameter, 0.0f32);
                follower.update(dt, 1.0);
                follower.set_response(2.0, parameter, 0.0);
                assert!(follower.update(dt, 1.0).is_finite(), "dt {dt} {parameter}");
                assert!(follower.update(0.016, 1.0).is_finite());

                let mut velocity = 0.0f32;
                let moved = smooth_damp(0.0, 1.0, &mut velocity, parameter, parameter, dt);
                assert!(
                    moved.is_finite() && velocity.is_finite(),
                    "dt {dt} {parameter}"
                );
                let mut velocity = parameter;
                assert!(smooth_damp(0.0, 1.0, &mut velocity, 0.2, 5.0, 0.016).is_finite());
                let mut velocity = Vec2::ZERO;
                let moved =
                    smooth_damp_vec2(Vec2::ZERO, Vec2::ONE, &mut velocity, dt, parameter, dt);
                assert!(moved.is_finite());
                let factor = damp_factor(parameter, dt);
                assert!((0.0..=1.0).contains(&factor), "{parameter} {dt}: {factor}");
                assert!(exp_smooth(0.0f32, 1.0, parameter, dt).is_finite());
            }
        }
    }

    #[test]
    fn a_long_vector_smooth_damp_step_arrives_and_stops() {
        let mut velocity = Vec2::new(3.0, 4.0);
        let out = smooth_damp_vec2(
            Vec2::new(0.0, 0.0),
            Vec2::new(5.0, 5.0),
            &mut velocity,
            0.1,
            f32::INFINITY,
            10.0,
        );
        assert!((out.x - 5.0).abs() < 1e-4 && (out.y - 5.0).abs() < 1e-4);
        assert_eq!(velocity, Vec2::new(0.0, 0.0));
    }

    #[test]
    fn step_corner_cases_are_total() {
        // No time passes: nothing changes.
        let hold = Step::new(2.0, 1.0, 0.0);
        assert_eq!(hold.advance(3.0, 4.0), (3.0, 4.0));
        // An infinite frequency over-damped settles at once instead of
        // producing a number that is not a number.
        let settled = Step::wide(f64::INFINITY, 2.0, 1.0);
        assert_eq!(settled.advance(3.0, 4.0), (0.0, 0.0));
        // The growth ratio is one at zero and `expm1(x) / x` elsewhere.
        assert_eq!(relative_growth(0.0), 1.0);
        assert!((relative_growth(1.0) - (1.0f64.exp() - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn springs_set_a_target_and_move_toward_it_in_one_call() {
        let mut spring = Spring::critical(0.0f32, 2.0);
        let first = spring.update_toward(10.0, 0.1);
        assert_eq!(spring.target, 10.0);
        assert!(first > 0.0 && first < 10.0);
        let mut quat = SpringQuat::critical(Quat::IDENTITY, 2.0);
        let goal = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 1.0);
        let moved = quat.update_toward(goal, 0.1);
        assert_eq!(quat.target, goal);
        assert!(moved.dot(goal) > Quat::IDENTITY.dot(goal));
    }

    #[test]
    fn a_rotation_spring_repairs_broken_state_and_ignores_bad_kicks() {
        let goal = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), 0.5);
        let mut spring = SpringQuat::critical(Quat::IDENTITY, 2.0);
        spring.angular_velocity = Vec3::new(f32::NAN, 0.0, 0.0);
        spring.target = goal;
        spring.update(0.016);
        assert!(spring.angular_velocity.is_finite());
        // A value that cannot be normalised restarts at the target.
        spring.value = Quat::new(0.0, 0.0, 0.0, 0.0);
        spring.angular_velocity = Vec3::new(1.0, 1.0, 1.0);
        let out = spring.update(0.0);
        assert!(out.dot(goal) > 0.9999);
        assert_eq!(spring.angular_velocity, Vec3::ZERO);
        // And with no usable target it restarts at identity.
        spring.value = Quat::new(0.0, 0.0, 0.0, 0.0);
        spring.target = Quat::new(0.0, 0.0, 0.0, 0.0);
        assert!(spring.update(0.016).dot(Quat::IDENTITY) > 0.9999);
        // Kicks add up, bad ones are dropped, an overflow resets.
        spring.impulse(Vec3::new(1.0, 0.0, 0.0));
        spring.impulse(Vec3::new(f32::NAN, 0.0, 0.0));
        assert_eq!(spring.angular_velocity, Vec3::new(1.0, 0.0, 0.0));
        spring.impulse(Vec3::new(f32::MAX, 0.0, 0.0));
        spring.impulse(Vec3::new(f32::MAX, 0.0, 0.0));
        assert_eq!(spring.angular_velocity, Vec3::ZERO);
        spring.angular_velocity = Vec3::new(2.0, 0.0, 0.0);
        spring.snap(goal);
        assert_eq!(spring.value, goal);
        assert_eq!(spring.target, goal);
        assert_eq!(spring.angular_velocity, Vec3::ZERO);
    }

    #[test]
    fn a_second_order_system_ignores_bad_targets_and_repairs_itself() {
        let mut system = SecondOrder::new(2.0, 0.7, 0.0, 1.0f32);
        // A target that is not finite changes nothing.
        assert_eq!(system.update_with_velocity(0.016, f32::NAN, 0.0), 1.0);
        // No time passes, nothing moves, but the input is remembered.
        assert_eq!(system.update_with_velocity(0.0, 5.0, 1.0), 1.0);
        // A velocity that is not finite counts as zero: same as a still input.
        let mut a = SecondOrder::new(2.0, 0.7, 0.0, 1.0f32);
        let mut b = a;
        let with_bad = a.update_with_velocity(0.016, 3.0, f32::NAN);
        let with_zero = b.update_with_velocity(0.016, 3.0, 0.0);
        assert_eq!(with_bad, with_zero);
        // A broken velocity is zeroed before the step.
        let mut broken = SecondOrder::new(2.0, 0.7, 0.0, 1.0f32);
        broken.velocity = f32::INFINITY;
        let out = broken.update(0.016, 1.0);
        assert_eq!(out, 1.0);
        assert!(broken.velocity().is_finite());
    }
}
