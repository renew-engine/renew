//! Timers, cooldowns, stopwatches and the time-scale stack.
//!
//! Bad numbers follow the crate's rules: a time step that is not finite
//! or is negative counts as zero and changes nothing; a duration that
//! is not a number or is negative counts as zero (fires at once) and an
//! infinite one never elapses; a scale that is not finite counts as 1.
//! No count returned to a caller exceeds one million per call.

use crate::num::{Bound, MAX_COUNT, finite_or, span, step, unit};

/// Counts up to a duration, once or over and over.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timer {
    /// Seconds until the timer fires.
    pub duration: f32,
    elapsed: f32,
    repeating: bool,
    paused: bool,
    finished: bool,
}

impl Timer {
    /// A timer that fires once after `seconds`.
    #[must_use]
    pub fn once(seconds: f32) -> Self {
        Self {
            duration: seconds,
            elapsed: 0.0,
            repeating: false,
            paused: false,
            finished: false,
        }
    }

    /// A timer that fires every `seconds`, carrying the remainder so
    /// the long-run rate is exact.
    #[must_use]
    pub fn repeating(seconds: f32) -> Self {
        Self {
            repeating: true,
            ..Self::once(seconds)
        }
    }

    /// Advances by `dt` seconds and returns how many times the timer
    /// fired: at most once for a one-shot, possibly several for a
    /// repeating timer on a long frame — but never more than one
    /// million, so the count is always safe to loop over; fires beyond
    /// that in a single call are dropped.
    pub fn tick(&mut self, dt: f32) -> u32 {
        let dt = step(dt);
        if self.paused || self.finished || dt <= 0.0 {
            return 0;
        }
        let duration = span(self.duration);
        self.elapsed = (finite_or(self.elapsed, 0.0) + dt).min(f32::MAX);
        if !self.repeating {
            if self.elapsed >= duration {
                self.elapsed = duration;
                self.finished = true;
                return 1;
            }
            return 0;
        }
        if duration <= 0.0 {
            // A zero period would fire without bound; once per tick is
            // the only finite reading.
            self.elapsed = 0.0;
            return 1;
        }
        let fired = (self.elapsed / duration).floor();
        // The remainder carries over, so the long-run rate is exact.
        self.elapsed = finite_or(self.elapsed - fired * duration, 0.0).bound(0.0, duration);
        if fired >= 1.0e6 {
            return MAX_COUNT;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a non-negative whole number below one million"
        )]
        let count = fired as u32;
        count
    }

    /// Progress toward firing, in `[0, 1]`.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        let duration = span(self.duration);
        if duration <= 0.0 {
            return 1.0;
        }
        unit(self.elapsed / duration)
    }

    /// Seconds counted since the start (or the last firing).
    #[must_use]
    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Seconds left until the timer fires.
    #[must_use]
    pub fn remaining(&self) -> f32 {
        (span(self.duration) - self.elapsed).max(0.0)
    }

    /// Whether a one-shot timer has fired. Always `false` for a
    /// repeating timer.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Starts counting from zero again.
    pub fn reset(&mut self) {
        self.elapsed = 0.0;
        self.finished = false;
    }

    /// Stops or resumes counting.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Whether the timer is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }
}

/// An ability gate: ready, used, then unavailable until it recharges —
/// with optional stored charges that refill one at a time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cooldown {
    /// Seconds to restore one charge.
    pub duration: f32,
    remaining: f32,
    charges: u32,
    max_charges: u32,
}

impl Cooldown {
    /// A single-charge cooldown, ready immediately.
    #[must_use]
    pub fn new(seconds: f32) -> Self {
        Self::with_charges(seconds, 1)
    }

    /// A cooldown holding up to `max_charges` uses (at least one), all
    /// available immediately.
    #[must_use]
    pub fn with_charges(seconds: f32, max_charges: u32) -> Self {
        let max_charges = max_charges.max(1);
        Self {
            duration: seconds,
            remaining: 0.0,
            charges: max_charges,
            max_charges,
        }
    }

    /// Advances the recharge by `dt` seconds. Returns how many charges
    /// came back.
    pub fn tick(&mut self, dt: f32) -> u32 {
        let dt = step(dt);
        let missing = self.max_charges.saturating_sub(self.charges);
        if dt <= 0.0 || missing == 0 {
            return 0;
        }
        let duration = span(self.duration);
        if duration <= 0.0 {
            // Nothing to wait for: everything comes back at once.
            self.charges = self.max_charges;
            self.remaining = 0.0;
            return missing;
        }
        if self.remaining.is_nan() {
            self.remaining = duration;
        }
        self.remaining -= dt;
        if self.remaining > 0.0 {
            return 0;
        }
        // One charge is back, and one more for every whole recharge
        // time the step ran past it — counted, not looped.
        let past = -self.remaining;
        let extra = (past / duration).floor();
        #[allow(clippy::cast_precision_loss, reason = "compared, not computed with")]
        let restored = if extra >= (missing - 1) as f32 {
            missing
        } else {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a non-negative whole number below `missing`"
            )]
            let whole = extra as u32;
            1 + whole
        };
        self.charges += restored;
        self.remaining = if self.charges < self.max_charges {
            finite_or(duration - (past - extra * duration), duration).bound(0.0, duration)
        } else {
            0.0
        };
        restored
    }

    /// Whether at least one charge is available.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.charges > 0
    }

    /// Spends a charge if one is available and says whether it did.
    pub fn try_use(&mut self) -> bool {
        if self.charges == 0 {
            return false;
        }
        if self.charges == self.max_charges {
            self.remaining = span(self.duration);
        }
        self.charges -= 1;
        true
    }

    /// Progress of the charge currently recharging, in `[0, 1]`; one
    /// when full.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        let duration = span(self.duration);
        if self.charges >= self.max_charges || duration <= 0.0 {
            return 1.0;
        }
        unit(1.0 - self.remaining / duration)
    }

    /// Seconds until the next charge returns; zero when full.
    #[must_use]
    pub fn remaining(&self) -> f32 {
        self.remaining.max(0.0)
    }

    /// Charges available now.
    #[must_use]
    pub fn charges(&self) -> u32 {
        self.charges
    }

    /// The most charges this cooldown holds.
    #[must_use]
    pub fn max_charges(&self) -> u32 {
        self.max_charges
    }

    /// Restores every charge at once.
    pub fn reset(&mut self) {
        self.charges = self.max_charges;
        self.remaining = 0.0;
    }
}

/// Accumulates time while running.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stopwatch {
    elapsed: f32,
    lap_start: f32,
    running: bool,
}

impl Stopwatch {
    /// A stopped stopwatch at zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A running stopwatch at zero.
    #[must_use]
    pub fn started() -> Self {
        Self {
            running: true,
            ..Self::default()
        }
    }

    /// Starts or resumes.
    pub fn start(&mut self) {
        self.running = true;
    }

    /// Stops, keeping the accumulated time.
    pub fn stop(&mut self) {
        self.running = false;
    }

    /// Returns to zero without changing whether it is running.
    pub fn reset(&mut self) {
        self.elapsed = 0.0;
        self.lap_start = 0.0;
    }

    /// Adds `dt` seconds if running.
    pub fn tick(&mut self, dt: f32) {
        if self.running {
            self.elapsed = (self.elapsed + step(dt)).min(f32::MAX);
        }
    }

    /// Seconds accumulated.
    #[must_use]
    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Whether it is accumulating.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Seconds since the previous lap (or the start), and begins a new
    /// lap.
    pub fn lap(&mut self) -> f32 {
        let lap = self.elapsed - self.lap_start;
        self.lap_start = self.elapsed;
        lap
    }
}

/// Names a layer on a [`TimeScale`] stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimeScaleLayer(u32);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Layer {
    id: u32,
    current: f32,
    target: f32,
    /// Scale units per real second while blending.
    rate: f32,
    releasing: bool,
}

/// Turns real frame time into game time through a stack of scale
/// layers and a hit-stop.
///
/// Each layer is one reason for time to run differently — a pause
/// menu, a slow-motion ability, a cutscene — and the effective scale is
/// the product of them all, so they compose and can be removed in any
/// order. A hit-stop is a short freeze (or near-freeze) laid over the
/// top, which then eases back to full speed.
///
/// ```
/// use renew_curve::TimeScale;
/// let mut time = TimeScale::new();
/// let slow = time.push(0.5, 0.0);
/// assert_eq!(time.update(0.1), 0.05);
/// time.release(slow, 0.0);
/// assert_eq!(time.update(0.1), 0.1);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct TimeScale {
    layers: Vec<Layer>,
    next_id: u32,
    stop_remaining: f32,
    stop_scale: f32,
    restore_duration: f32,
    restore_elapsed: f32,
    scale: f32,
}

impl Default for TimeScale {
    fn default() -> Self {
        Self::new()
    }
}

fn smooth(t: f32) -> f32 {
    let t = unit(t);
    t * t * (3.0 - 2.0 * t)
}

impl TimeScale {
    /// Real time: no layers, no hit-stop.
    #[must_use]
    pub fn new() -> Self {
        Self {
            layers: Vec::new(),
            next_id: 0,
            stop_remaining: 0.0,
            stop_scale: 1.0,
            restore_duration: 0.0,
            restore_elapsed: 0.0,
            scale: 1.0,
        }
    }

    /// A layer's scale made safe: not finite counts as 1 (no effect),
    /// negative as 0, and nothing runs more than a thousand times fast.
    fn sane_scale(scale: f32) -> f32 {
        finite_or(scale, 1.0).bound(0.0, 1.0e3)
    }

    fn rate(from: f32, to: f32, blend_seconds: f32) -> f32 {
        if blend_seconds > 0.0 {
            ((to - from).abs() / blend_seconds).max(1.0e-6)
        } else {
            f32::INFINITY
        }
    }

    /// Adds a layer that blends from 1 to `scale` over `blend_seconds`
    /// of real time (zero for at once).
    pub fn push(&mut self, scale: f32, blend_seconds: f32) -> TimeScaleLayer {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let scale = Self::sane_scale(scale);
        self.layers.push(Layer {
            id,
            current: if blend_seconds > 0.0 { 1.0 } else { scale },
            target: scale,
            rate: Self::rate(1.0, scale, blend_seconds),
            releasing: false,
        });
        TimeScaleLayer(id)
    }

    /// Retargets a layer to `scale`, blending over `blend_seconds`.
    /// Does nothing if the layer is gone.
    pub fn set(&mut self, layer: TimeScaleLayer, scale: f32, blend_seconds: f32) {
        if let Some(found) = self.layers.iter_mut().find(|l| l.id == layer.0) {
            found.target = Self::sane_scale(scale);
            found.rate = Self::rate(found.current, found.target, blend_seconds);
            found.releasing = false;
            if blend_seconds <= 0.0 {
                found.current = found.target;
            }
        }
    }

    /// Lets a layer blend back to 1 over `blend_seconds` and then
    /// removes it.
    pub fn release(&mut self, layer: TimeScaleLayer, blend_seconds: f32) {
        if blend_seconds <= 0.0 {
            self.layers.retain(|l| l.id != layer.0);
        } else if let Some(found) = self.layers.iter_mut().find(|l| l.id == layer.0) {
            found.target = 1.0;
            found.rate = Self::rate(found.current, 1.0, blend_seconds);
            found.releasing = true;
        }
    }

    /// Freezes time at `scale` (usually 0) for `duration` real seconds,
    /// then eases back to full speed over `restore_seconds`. A hit-stop
    /// requested during another keeps the longer hold and the lower
    /// scale. `scale` is limited to `[0, 1]` (not-a-number reads as 0);
    /// an infinite `duration` holds until the stack is replaced.
    pub fn hit_stop(&mut self, duration: f32, scale: f32, restore_seconds: f32) {
        let scale = unit(scale);
        let restoring = self.stop_remaining <= 0.0 && self.restore_elapsed < self.restore_duration;
        if self.stop_remaining > 0.0 || restoring {
            self.stop_scale = self.stop_scale.min(scale);
        } else {
            self.stop_scale = scale;
        }
        self.stop_remaining = self.stop_remaining.max(span(duration));
        // An endless restore would be a hold; a day is as long as one
        // can sensibly last.
        self.restore_duration = span(restore_seconds).min(86_400.0);
        self.restore_elapsed = 0.0;
    }

    /// Whether a hit-stop is holding or still easing out.
    #[must_use]
    pub fn in_hit_stop(&self) -> bool {
        self.stop_remaining > 0.0 || self.restore_elapsed < self.restore_duration
    }

    fn stop_factor(&self) -> f32 {
        if self.stop_remaining > 0.0 {
            self.stop_scale
        } else if self.restore_elapsed < self.restore_duration {
            let t = smooth(self.restore_elapsed / self.restore_duration);
            self.stop_scale + (1.0 - self.stop_scale) * t
        } else {
            1.0
        }
    }

    /// Advances by `real_dt` seconds of real time and returns the game
    /// time that passed: the integral of the scale over the frame, so a
    /// hit-stop or a blend costs the same game time whatever the frame
    /// rate. (Exact while one thing changes at a time; a layer blending
    /// during a hit-stop's restore combines by frame averages.)
    pub fn update(&mut self, real_dt: f32) -> f32 {
        let real_dt = step(real_dt);
        // Layers: each one's blend is a straight line that may reach
        // its target part-way through the frame; its average over the
        // frame is exact. Several things changing in the same frame
        // combine by their averages.
        let mut product_mid = 1.0f32;
        let mut product_end = 1.0f32;
        for layer in &mut self.layers {
            let start = layer.current;
            let gap = (layer.target - start).abs();
            let step = layer.rate * real_dt;
            let average = if !layer.rate.is_finite() || gap <= step {
                // Arrives within the frame: a ramp, then the target.
                let ramp = if layer.rate.is_finite() && step > 0.0 {
                    gap / step
                } else {
                    0.0
                };
                layer.current = layer.target;
                f32::midpoint(start, layer.target) * ramp + layer.target * (1.0 - ramp)
            } else {
                layer.current = start + step.copysign(layer.target - start);
                f32::midpoint(start, layer.current)
            };
            product_mid *= average;
            product_end *= layer.current;
        }
        self.layers
            .retain(|l| !(l.releasing && (l.current - 1.0).abs() < 1.0e-6));

        // Hit-stop: split the frame into the part still held, the part
        // easing out and the part at full speed.
        let held = real_dt.min(self.stop_remaining.max(0.0));
        let mut after_hold = real_dt - held;
        let mut weighted = held * self.stop_scale;
        if self.stop_remaining > 0.0 {
            self.stop_remaining -= real_dt;
        }
        if self.stop_remaining <= 0.0 && self.restore_elapsed < self.restore_duration {
            let easing = after_hold.min(self.restore_duration - self.restore_elapsed);
            // The restore follows a smoothstep, whose integral is
            // u³ − u⁴/2 in the normalised time u: exact for any split
            // of the restore into frames.
            let integral = |elapsed: f32| {
                let u = unit(elapsed / self.restore_duration);
                u * u * u * (1.0 - 0.5 * u)
            };
            let before = integral(self.restore_elapsed);
            self.restore_elapsed += easing;
            let eased = (integral(self.restore_elapsed) - before) * self.restore_duration;
            weighted += self.stop_scale * easing + (1.0 - self.stop_scale) * eased;
            after_hold -= easing;
        }
        if self.stop_remaining <= 0.0 {
            weighted += after_hold;
        }
        let stop_average = if real_dt > 0.0 {
            weighted / real_dt
        } else {
            self.stop_factor()
        };
        // Layers multiply; a stack of fast ones is capped so that the
        // product, and the game time below, stay finite.
        self.scale = product_end.min(1.0e6) * self.stop_factor();
        (real_dt * stop_average * product_mid.min(1.0e6)).min(f32::MAX)
    }

    /// The scale in force at the end of the last update.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// How many layers are on the stack (releasing ones included).
    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_fire_once_or_repeatedly_with_the_remainder_carried() {
        let mut once = Timer::once(1.0);
        assert_eq!(once.tick(0.6), 0);
        assert!((once.fraction() - 0.6).abs() < 1e-6);
        assert_eq!(once.tick(0.6), 1);
        assert!(once.finished());
        assert_eq!(once.tick(5.0), 0);
        let mut every = Timer::repeating(0.25);
        assert_eq!(every.tick(0.6), 2);
        assert!((every.elapsed() - 0.1).abs() < 1e-6);
        assert_eq!(every.tick(0.15), 1);
    }

    /// m6: a bad time step must not break a timer for good, and a
    /// count must be safe to loop over.
    #[test]
    fn hostile_numbers_never_panic_and_never_poison_timers() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        for dt in bad {
            let mut every = Timer::repeating(0.1);
            assert!(every.tick(dt) <= 1_000_000, "dt {dt}");
            assert!(every.elapsed().is_finite() && (0.0..=1.0).contains(&every.fraction()));
            assert_eq!(
                every.tick(0.25) + every.tick(0.25),
                5,
                "still firing after dt {dt}"
            );
            let mut once = Timer::once(1.0);
            once.tick(dt);
            once.tick(2.0);
            assert!(once.finished() && once.remaining().abs() < f32::EPSILON);

            let mut dash = Cooldown::with_charges(1.0, 3);
            assert!(dash.try_use() && dash.try_use() && dash.try_use());
            dash.tick(dt);
            dash.tick(5.0);
            assert!(
                dash.ready() && dash.charges() == 3,
                "cooldown after dt {dt}"
            );
            assert!((dash.fraction() - 1.0).abs() < f32::EPSILON);

            let mut watch = Stopwatch::started();
            watch.tick(dt);
            watch.tick(0.5);
            assert!(watch.elapsed().is_finite() && watch.lap().is_finite());

            let mut scale = TimeScale::new();
            let layer = scale.push(0.5, 0.2);
            scale.hit_stop(0.1, 0.0, 0.2);
            assert!(scale.update(dt).is_finite(), "dt {dt}");
            let game = scale.update(0.1);
            assert!(
                (0.0..=0.1).contains(&game) && scale.scale().is_finite(),
                "{game}"
            );
            scale.release(layer, 0.1);
            for x in bad {
                let mut timer = Timer::repeating(x);
                assert!(timer.tick(dt) <= 1_000_000);
                let _ = (timer.fraction(), timer.remaining());
                let mut timer = Timer::once(x);
                timer.tick(dt);
                assert!((0.0..=1.0).contains(&timer.fraction()));
                let mut cooldown = Cooldown::with_charges(x, u32::MAX);
                cooldown.try_use();
                cooldown.try_use();
                assert!(cooldown.tick(dt) <= 2);
                assert!((0.0..=1.0).contains(&cooldown.fraction()), "{x} {dt}");
                let mut wild = TimeScale::new();
                let layer = wild.push(x, dt);
                wild.hit_stop(dt, x, dt);
                assert!(wild.update(dt).is_finite());
                wild.set(layer, dt, x);
                assert!(wild.update(x).is_finite());
                wild.release(layer, x);
                wild.hit_stop(x, dt, x);
                let game = wild.update(0.016);
                assert!(
                    game.is_finite() && game >= 0.0 && wild.scale().is_finite(),
                    "{x} {dt}: {game}"
                );
            }
        }
        // A cooldown recharges by counting, not by looping.
        let mut many = Cooldown::with_charges(1.0e-6, u32::MAX);
        many.try_use();
        many.try_use();
        assert_eq!(many.tick(1.0e6), 2);
    }

    #[test]
    fn cooldowns_spend_and_restore_charges() {
        let mut dash = Cooldown::with_charges(2.0, 2);
        assert!(dash.try_use() && dash.try_use());
        assert!(!dash.ready() && !dash.try_use());
        dash.tick(1.0);
        assert!((dash.fraction() - 0.5).abs() < 1e-6);
        assert_eq!(dash.tick(1.5), 1);
        assert_eq!(dash.charges(), 1);
        assert_eq!(dash.tick(10.0), 1);
        assert_eq!(dash.charges(), 2);
        assert!((dash.fraction() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_stopwatch_only_counts_while_running() {
        let mut watch = Stopwatch::new();
        watch.tick(1.0);
        watch.start();
        watch.tick(1.5);
        assert!((watch.lap() - 1.5).abs() < 1e-6);
        watch.tick(0.5);
        watch.stop();
        watch.tick(9.0);
        assert!((watch.lap() - 0.5).abs() < 1e-6);
        assert!((watch.elapsed() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn time_scale_layers_multiply_and_blend() {
        let mut time = TimeScale::new();
        let slow = time.push(0.5, 0.0);
        let pause = time.push(0.0, 0.0);
        assert!(time.update(0.1).abs() < 1e-7);
        time.release(pause, 0.0);
        assert!((time.update(0.1) - 0.05).abs() < 1e-6);
        // Blend back to 1 over a second: the average scale over that
        // second is 0.75.
        time.release(slow, 1.0);
        let mut game = 0.0;
        for _ in 0..10 {
            game += time.update(0.1);
        }
        assert!((game - 0.75).abs() < 1e-3, "{game}");
        // The same blend in frames that do not divide it evenly, and
        // in one frame longer than the blend: 0.375 lost either way.
        for step in [0.3f32, 0.7, 2.5] {
            let mut uneven = TimeScale::new();
            let layer = uneven.push(0.25, 0.0);
            uneven.release(layer, 1.0);
            let (mut game, mut real) = (0.0, 0.0);
            while real < 2.4 {
                game += uneven.update(step);
                real += step;
            }
            assert!(
                (real - game - 0.375).abs() < 1e-3,
                "step {step}: {}",
                real - game
            );
        }
        assert_eq!(time.layer_count(), 0);
        assert!((time.scale() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_hit_stop_costs_the_same_game_time_at_any_frame_rate() {
        let run = |step: f32, frames: u32| {
            let mut time = TimeScale::new();
            time.hit_stop(0.1, 0.0, 0.2);
            let mut game = 0.0;
            for _ in 0..frames {
                game += time.update(step);
            }
            (game, time.scale())
        };
        // Half a second of real time: 0.1 frozen, 0.2 at an average of
        // one half, 0.2 at full speed.
        let (coarse, scale) = run(0.05, 10);
        let (fine, _) = run(0.001, 500);
        assert!((fine - 0.3).abs() < 1e-3, "{fine}");
        assert!((coarse - fine).abs() < 1e-3, "{coarse} vs {fine}");
        // Frames that straddle the phases unevenly land on the same
        // total: the split of the frame is integrated, not sampled.
        let (uneven, _) = run(0.07, 8);
        let tail = 0.07 * 8.0 - 0.5;
        assert!((uneven - tail - 0.3).abs() < 1e-3, "{uneven}");
        assert!((scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_timer_can_be_paused_and_restarted() {
        let mut timer = Timer::once(1.0);
        timer.set_paused(true);
        assert!(timer.is_paused());
        assert_eq!(timer.tick(2.0), 0, "paused time does not count");
        timer.set_paused(false);
        assert!(!timer.is_paused());
        assert_eq!(timer.tick(1.5), 1);
        assert!(timer.finished());
        timer.reset();
        assert!(!timer.finished());
        assert_eq!(timer.elapsed(), 0.0);
        assert_eq!(timer.tick(0.5), 0);
        assert!((timer.remaining() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_cooldown_reports_its_state_through_use_and_recharge() {
        let mut cooldown = Cooldown::with_charges(2.0, 2);
        assert_eq!((cooldown.charges(), cooldown.max_charges()), (2, 2));
        assert_eq!(cooldown.remaining(), 0.0);
        assert!(cooldown.try_use());
        assert!(cooldown.try_use());
        assert!(!cooldown.try_use());
        assert!(!cooldown.ready());
        assert_eq!(cooldown.charges(), 0);
        assert_eq!(cooldown.tick(1.0), 0);
        assert!((cooldown.remaining() - 1.0).abs() < 1e-6);
        assert!((cooldown.fraction() - 0.5).abs() < 1e-6);
        cooldown.reset();
        assert_eq!(cooldown.charges(), 2);
        assert_eq!(cooldown.remaining(), 0.0);
        assert_eq!(cooldown.fraction(), 1.0);
    }

    #[test]
    fn a_cooldown_without_a_duration_refills_at_once() {
        let mut cooldown = Cooldown::with_charges(0.0, 3);
        cooldown.try_use();
        cooldown.try_use();
        assert_eq!(cooldown.tick(0.016), 2);
        assert_eq!(cooldown.charges(), 3);
        assert_eq!(cooldown.fraction(), 1.0);
    }

    #[test]
    fn a_cooldown_whose_countdown_is_lost_starts_it_afresh() {
        let mut cooldown = Cooldown::new(2.0);
        cooldown.try_use();
        cooldown.remaining = f32::NAN;
        assert_eq!(cooldown.tick(0.5), 0);
        assert!((cooldown.remaining() - 1.5).abs() < 1e-6);
    }

    #[test]
    fn a_stopwatch_resets_without_stopping_and_says_whether_it_runs() {
        let mut watch = Stopwatch::started();
        assert!(watch.is_running());
        watch.tick(2.0);
        watch.reset();
        assert_eq!(watch.elapsed(), 0.0);
        assert!(watch.is_running());
        watch.stop();
        assert!(!watch.is_running());
        watch.tick(1.0);
        assert_eq!(watch.elapsed(), 0.0);
    }

    #[test]
    fn layers_can_be_retargeted_and_released() {
        let mut time = TimeScale::default();
        let slow = time.push(0.5, 0.0);
        time.update(0.0);
        assert_eq!(time.scale(), 0.5);
        // Retargeting without a blend jumps at once.
        time.set(slow, 0.25, 0.0);
        time.update(0.0);
        assert_eq!(time.scale(), 0.25);
        // Releasing with a blend returns to normal and removes the layer.
        time.release(slow, 1.0);
        for _ in 0..4 {
            time.update(0.5);
        }
        assert_eq!(time.layer_count(), 0);
        assert_eq!(time.scale(), 1.0);
        // Releasing a layer that is gone, with or without a blend, is harmless.
        time.release(slow, 1.0);
        time.release(slow, 0.0);
        let again = time.push(0.5, 0.0);
        time.release(again, 0.0);
        assert_eq!(time.layer_count(), 0);
    }

    #[test]
    fn a_hit_stop_is_reported_while_it_holds_and_eases_out() {
        let mut time = TimeScale::new();
        assert!(!time.in_hit_stop());
        time.hit_stop(0.1, 0.0, 0.2);
        assert!(time.in_hit_stop());
        time.update(0.1);
        assert!(time.in_hit_stop(), "still easing out");
        time.update(0.3);
        assert!(!time.in_hit_stop());
    }

    #[test]
    fn retargeting_a_layer_that_is_gone_does_nothing() {
        let mut time = TimeScale::new();
        let layer = time.push(0.5, 0.0);
        time.release(layer, 0.0);
        time.set(layer, 2.0, 0.0);
        assert_eq!(time.layer_count(), 0);
        assert_eq!(time.update(1.0), 1.0);
    }
}
