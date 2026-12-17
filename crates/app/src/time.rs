//! What time it is, as a game sees it.

use crate::pacing::{FrameStats, MAX_TIME_SCALE};

/// The run's clocks: the simulation's exact one and the frame's
/// measured one.
///
/// Reached as `ctx.time`. The simulation clock is `tick × timestep`,
/// defined rather than measured, so it is the same on every machine; the
/// frame clock is wall time after time scale and pause.
#[derive(Debug)]
pub struct Time {
    pub(crate) tick: u64,
    pub(crate) tick_rate: u32,
    pub(crate) fixed_dt_nanos: u64,
    pub(crate) delta: f32,
    pub(crate) real_delta: f32,
    pub(crate) elapsed: f64,
    pub(crate) real_elapsed: f64,
    pub(crate) frame: u64,
    pub(crate) alpha: f32,
    pub(crate) scale: f32,
    pub(crate) paused: bool,
    pub(crate) step_requested: bool,
    pub(crate) stats: FrameStats,
    pub(crate) dropped_ticks: u64,
    pub(crate) in_fixed_update: bool,
}

impl Time {
    pub(crate) fn new(tick_rate: u32, fixed_dt_nanos: u64, time_scale: f32) -> Self {
        let mut time = Self {
            tick: 0,
            tick_rate: tick_rate.max(1),
            fixed_dt_nanos,
            delta: 0.0,
            real_delta: 0.0,
            elapsed: 0.0,
            real_elapsed: 0.0,
            frame: 0,
            alpha: 0.0,
            scale: 1.0,
            paused: false,
            step_requested: false,
            stats: FrameStats::default(),
            dropped_ticks: 0,
            in_fixed_update: false,
        };
        time.set_time_scale(time_scale);
        time
    }

    /// Inside a tick: the index of the tick being simulated, from zero.
    /// Anywhere else: how many ticks have completed.
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Simulation ticks per second. A fixed-point simulation builds its
    /// own timestep as `1 / tick_rate`.
    #[must_use]
    pub fn tick_rate(&self) -> u32 {
        self.tick_rate
    }

    /// The fixed timestep in whole nanoseconds.
    #[must_use]
    pub fn fixed_dt_nanos(&self) -> u64 {
        self.fixed_dt_nanos
    }

    /// The fixed timestep in seconds, for presentation-side arithmetic.
    #[must_use]
    pub fn fixed_dt(&self) -> f32 {
        nanos_to_seconds_f32(self.fixed_dt_nanos)
    }

    /// The simulation clock in nanoseconds: `tick × timestep`, exact.
    #[must_use]
    pub fn sim_nanos(&self) -> u64 {
        self.tick.saturating_mul(self.fixed_dt_nanos)
    }

    /// The simulation clock in seconds.
    #[must_use]
    pub fn sim_seconds(&self) -> f64 {
        nanos_to_seconds(self.sim_nanos())
    }

    /// This frame's time step in seconds after time scale and pause —
    /// what [`crate::Game::update`] was handed.
    #[must_use]
    pub fn delta(&self) -> f32 {
        self.delta
    }

    /// This frame's wall time step in seconds, unscaled and unpaused,
    /// clamped to the catch-up limit.
    #[must_use]
    pub fn real_delta(&self) -> f32 {
        self.real_delta
    }

    /// Scaled seconds since the run started: the sum of every
    /// [`Time::delta`]. A presentation animation clock.
    #[must_use]
    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    /// Wall seconds since the run started, unscaled and unpaused.
    #[must_use]
    pub fn real_elapsed(&self) -> f64 {
        self.real_elapsed
    }

    /// Frames begun so far; the first frame is 1 inside its own hooks.
    #[must_use]
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// How far between the last two ticks this frame stands, `[0, 1)`.
    #[must_use]
    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    /// The time scale: how fast ticks come due relative to the wall.
    #[must_use]
    pub fn time_scale(&self) -> f32 {
        self.scale
    }

    /// Set the time scale, clamped to `[0, 16]`. It changes how many
    /// ticks a frame owes, never a tick's own timestep, so slow motion
    /// and fast-forward simulate exactly what real time would. Ignored
    /// by headless and capture runs, which have no wall clock.
    pub fn set_time_scale(&mut self, scale: f32) {
        self.scale = if scale.is_finite() {
            scale.clamp(0.0, MAX_TIME_SCALE)
        } else {
            1.0
        };
    }

    /// Whether the simulation is paused.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Pause or resume. While paused no ticks run and
    /// [`Time::delta`] is zero; frames, `update` and `render` continue,
    /// so a pause menu still animates on [`Time::real_delta`].
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// While paused: run exactly one tick on the next frame.
    pub fn step_once(&mut self) {
        self.step_requested = true;
    }

    /// Smoothed frame statistics.
    #[must_use]
    pub fn stats(&self) -> &FrameStats {
        &self.stats
    }

    /// Ticks the catch-up limit has dropped since the run started: how
    /// far the simulation has fallen behind the wall, in ticks.
    #[must_use]
    pub fn dropped_ticks(&self) -> u64 {
        self.dropped_ticks
    }

    /// Whether a tick is executing right now.
    #[must_use]
    pub fn in_fixed_update(&self) -> bool {
        self.in_fixed_update
    }
}

/// Nanoseconds as `f64` seconds.
pub(crate) fn nanos_to_seconds(nanos: u64) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "presentation time; exact to 2^53 ns, about 104 days"
    )]
    let seconds = nanos as f64 / 1_000_000_000.0;
    seconds
}

/// Nanoseconds as `f32` seconds.
pub(crate) fn nanos_to_seconds_f32(nanos: u64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a frame's duration fits an f32 with room to spare"
    )]
    let seconds = nanos_to_seconds(nanos) as f32;
    seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_simulation_clock_is_tick_times_timestep() {
        let mut time = Time::new(50, 20_000_000, 1.0);
        assert_eq!(time.tick_rate(), 50);
        assert_eq!(time.fixed_dt_nanos(), 20_000_000);
        assert!((time.fixed_dt() - 0.02).abs() < 1e-9);
        time.tick = 75;
        assert_eq!(time.sim_nanos(), 1_500_000_000);
        assert!((time.sim_seconds() - 1.5).abs() < 1e-12);
        // A zero rate is read as one, never a division by nothing.
        assert_eq!(Time::new(0, 1, 1.0).tick_rate(), 1);
    }

    #[test]
    fn the_frame_clocks_report_what_the_runner_recorded() {
        let mut time = Time::new(60, 16_666_667, 1.0);
        time.delta = 0.5;
        time.real_delta = 0.25;
        time.elapsed = 3.0;
        time.real_elapsed = 4.0;
        time.frame = 9;
        time.alpha = 0.75;
        time.dropped_ticks = 2;
        time.in_fixed_update = true;
        assert!((time.delta() - 0.5).abs() < f32::EPSILON);
        assert!((time.real_delta() - 0.25).abs() < f32::EPSILON);
        assert!((time.elapsed() - 3.0).abs() < f64::EPSILON);
        assert!((time.real_elapsed() - 4.0).abs() < f64::EPSILON);
        assert_eq!(time.frame(), 9);
        assert!((time.alpha() - 0.75).abs() < f32::EPSILON);
        assert_eq!(time.dropped_ticks(), 2);
        assert!(time.in_fixed_update());
        assert_eq!(*time.stats(), FrameStats::default());
    }

    #[test]
    fn the_time_scale_is_clamped_and_a_non_number_means_real_time() {
        let mut time = Time::new(60, 16_666_667, 1.0);
        time.set_time_scale(0.5);
        assert!((time.time_scale() - 0.5).abs() < f32::EPSILON);
        time.set_time_scale(1000.0);
        assert!((time.time_scale() - MAX_TIME_SCALE).abs() < f32::EPSILON);
        time.set_time_scale(-3.0);
        assert!(time.time_scale().abs() < f32::EPSILON);
        time.set_time_scale(f32::NAN);
        assert!((time.time_scale() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn pause_and_single_step_are_requests_the_runner_reads() {
        let mut time = Time::new(60, 16_666_667, 1.0);
        assert!(!time.paused() && !time.step_requested);
        time.set_paused(true);
        time.step_once();
        assert!(time.paused() && time.step_requested);
        time.set_paused(false);
        assert!(!time.paused());
    }
}
