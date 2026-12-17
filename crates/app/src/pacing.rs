//! Frame pacing: wall time in, a plan of fixed ticks out.
//!
//! The schedule itself is `renew_frame::FrameLoop` — an integer
//! accumulator that never reads a clock. This module is what stands
//! between it and the wall: a virtual clock that time scale and pause
//! act on, a catch-up limit that drops a stall instead of replaying it,
//! a guard that shrinks the per-frame allowance when the ticks themselves
//! are what is slow, and the arithmetic of the frame limiter.
//!
//! Everything here is a pure function of the timestamps it is handed, so
//! the rules are unit tests rather than behaviour observed in a window.

use core::num::{NonZeroU32, NonZeroU64};

use renew_frame::{FrameLoop, FramePlan, StepBudget, Timestamp, Timestep};
use renew_math::Alpha;

/// Consecutive overrunning frames before the allowance halves.
const OVERRUNS_BEFORE_SHRINK: u8 = 3;
/// Consecutive comfortable frames before the allowance doubles back.
const HEALTHY_BEFORE_GROW: u8 = 30;
/// The frame time the spiral guard defends, nanoseconds: 20 frames a
/// second. A frame slower than this whose ticks are most of it has its
/// allowance cut (never below what the catch-up limit itself allows).
pub(crate) const SLOW_FRAME_NANOS: u64 = 50_000_000;
/// The largest time scale the virtual clock accepts.
pub(crate) const MAX_TIME_SCALE: f32 = 16.0;

/// What one frame must do.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FramePacing {
    /// The ticks to execute.
    pub plan: FramePlan,
    /// Wall time since the previous frame, nanoseconds, clamped to the
    /// catch-up limit.
    pub real_dt: u64,
    /// Simulation-rate time this frame covers, nanoseconds: the wall
    /// delta after scale and pause. What `update` is handed.
    pub scaled_dt: u64,
    /// How far between the last two ticks the frame stands, `[0, 1)`.
    pub alpha: f32,
    /// Simulation time is standing still this frame: paused (and not
    /// frame-advancing), or scaled to nothing.
    pub frozen: bool,
    /// Ticks dropped this frame by the catch-up limit.
    #[cfg(test)]
    pub dropped: u64,
}

/// The virtual clock and the schedule it feeds.
#[derive(Debug)]
pub(crate) struct Pacer {
    frame: FrameLoop,
    /// The timestep in nanoseconds.
    dt: u64,
    /// The instant handed to the schedule: wall time after scale, pause
    /// and the catch-up limit.
    virtual_now: u64,
    /// The wall instant of the previous frame.
    last_real: u64,
    scale: f32,
    paused: bool,
    step_once: bool,
    /// The most wall time one frame may feed, nanoseconds.
    max_gap: u64,
    /// Ticks per frame the configuration allows at time scale one.
    base_steps: u32,
    /// Ticks per frame currently allowed: `base_steps`, or less while
    /// the ticks cost more than the time they simulate.
    allowance: u32,
    overruns: u8,
    healthy: u8,
    /// Ticks the last frame executed and what they cost, wall
    /// nanoseconds; judged against that frame's whole length when the
    /// next one begins.
    last_steps: u32,
    last_cost: u64,
    dropped_ticks: u64,
    /// Simulation nanoseconds the catch-up limit discarded that do not
    /// yet make a whole dropped tick.
    dropped_remainder: u64,
    alpha: f32,
}

impl Pacer {
    /// A schedule at `tick_rate` Hz anchored at the wall instant
    /// `start` (nanoseconds).
    ///
    /// `catch_up_limit_ms` bounds the wall time one frame may feed the
    /// simulation; `max_steps` optionally caps the ticks per frame below
    /// what that allows.
    pub(crate) fn new(
        tick_rate: u32,
        catch_up_limit_ms: u32,
        max_steps: Option<u32>,
        start: u64,
    ) -> Self {
        let dt = crate::config::timestep_nanos(tick_rate);
        let max_gap = u64::from(catch_up_limit_ms.max(1)).saturating_mul(1_000_000);
        // The step form of the time limit, rounded up so the limit is
        // never tighter than it was asked to be.
        let from_gap = u32::try_from(max_gap.div_ceil(dt)).unwrap_or(u32::MAX);
        let base_steps = max_steps.map_or(from_gap, |cap| cap.min(from_gap)).max(1);
        let timestep = Timestep::from_nanos(NonZeroU64::new(dt).unwrap_or(NonZeroU64::MIN));
        Self {
            // The schedule's own budget is left wide open: the clamp
            // below decides how much is fed, and it has to, because the
            // allowance moves and the schedule's budget cannot.
            frame: FrameLoop::new(
                timestep,
                StepBudget::new(NonZeroU32::MAX),
                Timestamp::from_nanos(0),
            ),
            dt,
            virtual_now: 0,
            last_real: start,
            scale: 1.0,
            paused: false,
            step_once: false,
            max_gap,
            base_steps,
            allowance: base_steps,
            overruns: 0,
            healthy: 0,
            last_steps: 0,
            last_cost: 0,
            dropped_ticks: 0,
            dropped_remainder: 0,
            alpha: 0.0,
        }
    }

    /// Plan the frame that begins at wall instant `now` (nanoseconds).
    pub(crate) fn begin_frame(&mut self, now: u64) -> FramePacing {
        let elapsed = now.saturating_sub(self.last_real);
        // The previous frame is over: its whole length is known now.
        self.judge(elapsed);
        let real_dt = elapsed.min(self.max_gap);
        self.last_real = self.last_real.max(now);
        let stepping = self.paused && self.step_once;
        self.step_once = false;
        // Wall time past the catch-up limit is simulation time the run
        // will never have: counted, in whole ticks, as dropped. (A
        // paused run owed nothing during it.)
        let mut dropped = 0;
        if !self.paused {
            let discarded = scale_nanos(elapsed - real_dt, self.scale);
            self.dropped_remainder = self.dropped_remainder.saturating_add(discarded);
            dropped = self.dropped_remainder / self.dt;
            self.dropped_remainder %= self.dt;
        }
        let mut feed = if stepping {
            // A frame-advance is exactly one tick whatever the wall did.
            self.dt
        } else if self.paused {
            0
        } else {
            scale_nanos(real_dt, self.scale)
        };
        let scaled_dt = feed;
        // THE CATCH-UP LIMIT. Whole ticks beyond the allowance are
        // dropped here, never banked: replaying a stall in one burst is
        // what turns one slow frame into a run of them.
        let cap = u64::from(self.cap());
        let due = self.frame.remainder().get().saturating_add(feed) / self.dt;
        if due > cap {
            let over = due - cap;
            dropped = dropped.saturating_add(over);
            feed = feed.saturating_sub(over.saturating_mul(self.dt));
        }
        self.virtual_now = self.virtual_now.saturating_add(feed);
        let plan = self
            .frame
            .begin_frame(Timestamp::from_nanos(self.virtual_now));
        dropped = dropped.saturating_add(plan.dropped());
        self.dropped_ticks = self.dropped_ticks.saturating_add(dropped);
        // The factor moves only while the simulation does: sweeping it
        // against a frozen pair of states would make a paused game
        // oscillate by a tick of motion.
        if !self.paused || stepping {
            self.alpha = Alpha::new(plan.remainder().get(), plan.timestep().nanos()).get();
        }
        FramePacing {
            plan,
            real_dt,
            scaled_dt,
            alpha: self.alpha,
            frozen: (self.paused && !stepping) || self.scale <= 0.0,
            #[cfg(test)]
            dropped,
        }
    }

    /// Plan one frame of a synthetic run: exactly one tick, no wall
    /// clock, the factor at zero. A paused run plans none (or one, on a
    /// frame-advance).
    pub(crate) fn begin_fixed_frame(&mut self) -> FramePacing {
        let stepping = self.paused && self.step_once;
        self.step_once = false;
        let feed = if self.paused && !stepping { 0 } else { self.dt };
        self.virtual_now = self.virtual_now.saturating_add(feed);
        let plan = self
            .frame
            .begin_frame(Timestamp::from_nanos(self.virtual_now));
        FramePacing {
            plan,
            real_dt: self.dt,
            scaled_dt: feed,
            alpha: 0.0,
            frozen: self.paused && !stepping,
            #[cfg(test)]
            dropped: 0,
        }
    }

    /// Forget the wall time since the last frame: for a gap the caller
    /// knows about — a finished load, a window that was suspended.
    pub(crate) fn resync(&mut self, now: u64) {
        self.last_real = self.last_real.max(now);
        // The gap is not a frame; nothing in it is the ticks' doing.
        self.last_steps = 0;
        self.last_cost = 0;
    }

    /// Tell the guard what the frame's ticks cost in wall nanoseconds.
    /// It judges them when the next frame begins and the whole length of
    /// this one is known.
    pub(crate) fn report_step_cost(&mut self, steps: u32, cost: u64) {
        self.last_steps = steps;
        self.last_cost = cost;
    }

    /// THE SPIRAL GUARD. Ticks that cost nearly the time they simulate
    /// make every frame owe more ticks than the last: the frame's other
    /// work (update, render, present) is multiplied by `1 / (1 - load)`,
    /// so the frame rate falls long before the ticks alone cost more
    /// than they cover — and a time scale above one multiplies the load.
    /// The guard therefore judges the whole frame: one slower than
    /// [`SLOW_FRAME_NANOS`] (or the catch-up limit, if shorter) that
    /// spent at least half of itself in ticks, three frames running,
    /// halves the allowance — the game slows down, the frame rate holds.
    /// The allowance doubles back once a frame could run twice its ticks
    /// and still be quicker than that, thirty frames running.
    ///
    /// A frame that is slow for any other reason (drawing, a stall, a
    /// load) is left alone: fewer ticks would not make it faster.
    fn judge(&mut self, frame: u64) {
        let steps = core::mem::take(&mut self.last_steps);
        let cost = core::mem::take(&mut self.last_cost);
        if steps == 0 {
            return;
        }
        let slow = SLOW_FRAME_NANOS.min(self.max_gap);
        if frame > slow && cost.saturating_mul(2) > frame {
            self.healthy = 0;
            self.overruns = self.overruns.saturating_add(1);
            if self.overruns >= OVERRUNS_BEFORE_SHRINK {
                self.overruns = 0;
                self.allowance = (self.allowance / 2).max(1);
            }
        } else if frame.saturating_add(cost) <= slow {
            self.overruns = 0;
            self.healthy = self.healthy.saturating_add(1);
            if self.healthy >= HEALTHY_BEFORE_GROW {
                self.healthy = 0;
                self.allowance = self.allowance.saturating_mul(2).min(self.base_steps);
            }
        } else {
            self.overruns = 0;
            self.healthy = 0;
        }
    }

    /// Ticks this frame may execute: the allowance, widened by a time
    /// scale above one (fast-forward legitimately owes more per frame).
    fn cap(&self) -> u32 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the scale is clamped to [0, 16] where it is set"
        )]
        let widen = self.scale.ceil().max(1.0) as u32;
        self.allowance.saturating_mul(widen)
    }

    #[cfg(test)]
    pub(crate) fn tick(&self) -> u64 {
        self.frame.tick()
    }

    #[cfg(test)]
    pub(crate) fn timestep_nanos(&self) -> u64 {
        self.dt
    }

    pub(crate) fn dropped_ticks(&self) -> u64 {
        self.dropped_ticks
    }

    #[cfg(test)]
    pub(crate) fn allowance(&self) -> u32 {
        self.allowance
    }

    pub(crate) fn set_scale(&mut self, scale: f32) {
        self.scale = if scale.is_finite() {
            scale.clamp(0.0, MAX_TIME_SCALE)
        } else {
            1.0
        };
    }

    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub(crate) fn request_step(&mut self) {
        self.step_once = true;
    }
}

/// `nanos × scale`, rounded to the nearest nanosecond.
fn scale_nanos(nanos: u64, scale: f32) -> u64 {
    // The common case stays exact integer arithmetic end to end.
    if (scale - 1.0).abs() < f32::EPSILON {
        return nanos;
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a frame's nanoseconds times a scale in [0, 16] is small, finite and not negative"
    )]
    let scaled = (nanos as f64 * f64::from(scale)).round() as u64;
    scaled
}

/// The frame limiter's arithmetic: how long to wait at the end of a
/// frame so that frames are `interval` apart.
#[cfg(any(test, feature = "window"))]
#[derive(Debug, Default)]
pub(crate) struct Limiter {
    /// The instant the previous frame was due to end.
    due: u64,
}

#[cfg(any(test, feature = "window"))]
impl Limiter {
    /// Nanoseconds to wait at wall instant `now` for frames `interval`
    /// nanoseconds apart.
    ///
    /// Deadlines advance by the interval, not from `now`, so a frame
    /// that overslept by a fraction is repaid by the next one and the
    /// average rate is exact. A frame more than an interval late
    /// re-anchors instead: lateness that large is a stall, and repaying
    /// it would be a burst of unlimited frames.
    pub(crate) fn delay(&mut self, now: u64, interval: u64) -> u64 {
        let target = self.due.saturating_add(interval);
        if now >= target {
            self.due = if now - target > interval { now } else { target };
            0
        } else {
            self.due = target;
            target - now
        }
    }
}

/// The interval between frames at `fps`, in nanoseconds; `None` for no
/// limit (or a limit of zero).
#[cfg(any(test, feature = "window"))]
pub(crate) fn frame_interval(fps: Option<u32>) -> Option<u64> {
    let fps = fps.filter(|fps| *fps > 0)?;
    Some(1_000_000_000 / u64::from(fps))
}

/// Smoothed frame statistics, for an overlay or a log line.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStats {
    /// Frames per second, from the smoothed frame time.
    pub fps: f32,
    /// Frame time in milliseconds, exponentially smoothed.
    pub frame_ms: f32,
    /// The shortest frame of the last 120, milliseconds.
    pub frame_ms_min: f32,
    /// The longest frame of the last 120, milliseconds.
    pub frame_ms_max: f32,
    /// Time the last frame spent in its update stages (ticks included),
    /// milliseconds.
    pub update_ms: f32,
    /// Time the last drawn frame spent in its render stages, milliseconds.
    pub render_ms: f32,
    /// Ticks the last frame executed.
    pub ticks_last_frame: u32,
}

/// How many frame times the minimum and maximum look back over.
const WINDOW: usize = 120;

/// Accumulates [`FrameStats`] without allocating.
#[derive(Debug)]
pub(crate) struct StatsTracker {
    ring: [f32; WINDOW],
    len: usize,
    head: usize,
    stats: FrameStats,
}

impl StatsTracker {
    pub(crate) fn new() -> Self {
        Self {
            ring: [0.0; WINDOW],
            len: 0,
            head: 0,
            stats: FrameStats::default(),
        }
    }

    /// Note one frame's wall time and tick count.
    pub(crate) fn frame(&mut self, nanos: u64, ticks: u32) {
        let ms = millis(nanos);
        if let Some(slot) = self.ring.get_mut(self.head) {
            *slot = ms;
        }
        self.head = (self.head + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
        let window = self.ring.get(..self.len).unwrap_or(&[]);
        let (mut low, mut high) = (f32::MAX, 0.0_f32);
        for sample in window {
            low = low.min(*sample);
            high = high.max(*sample);
        }
        self.stats.frame_ms_min = if window.is_empty() { 0.0 } else { low };
        self.stats.frame_ms_max = high;
        self.stats.frame_ms = if self.len <= 1 {
            ms
        } else {
            self.stats.frame_ms + (ms - self.stats.frame_ms) * 0.1
        };
        self.stats.fps = if self.stats.frame_ms > 0.0 {
            1000.0 / self.stats.frame_ms
        } else {
            0.0
        };
        self.stats.ticks_last_frame = ticks;
    }

    pub(crate) fn update_cost(&mut self, nanos: u64) {
        self.stats.update_ms = millis(nanos);
    }

    #[cfg(feature = "gpu")]
    pub(crate) fn render_cost(&mut self, nanos: u64) {
        self.stats.render_ms = millis(nanos);
    }

    pub(crate) fn stats(&self) -> FrameStats {
        self.stats
    }
}

/// Nanoseconds as `f32` milliseconds.
fn millis(nanos: u64) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a duration for display; microsecond precision is plenty"
    )]
    let ms = (nanos as f64 / 1_000_000.0) as f32;
    ms
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT60: u64 = 16_666_667;
    const DT120: u64 = 8_333_333;

    #[test]
    fn a_steady_display_runs_one_tick_per_frame_at_sixty_and_two_at_one_twenty() {
        let mut sixty = Pacer::new(60, 250, None, 0);
        let mut fast = Pacer::new(120, 250, None, 0);
        let (mut a, mut b) = (0, 0);
        for frame in 1..=600u64 {
            let now = frame * DT60;
            a += sixty.begin_frame(now).plan.step_count();
            b += fast.begin_frame(now).plan.step_count();
        }
        assert_eq!(a, 600);
        // 600 frames of 16 666 667 ns hold 1200 ticks of 8 333 333 ns.
        assert_eq!(b, 1200);
        assert_eq!(fast.timestep_nanos(), DT120);
        assert_eq!(sixty.dropped_ticks() + fast.dropped_ticks(), 0);
    }

    #[test]
    fn a_stall_is_dropped_at_the_catch_up_limit_and_counted() {
        let mut pacer = Pacer::new(120, 250, None, 0);
        // A three second hitch: 250 ms is 30 ticks at 120 Hz, and that
        // is all the frame may run.
        let frame = pacer.begin_frame(3_000_000_000);
        assert_eq!(frame.plan.step_count(), 30);
        assert_eq!(frame.real_dt, 250_000_000);
        // The other 2.75 s are simulation time the run will never have:
        // 2.75 s / 8 333 333 ns is 330 whole ticks, counted.
        assert_eq!(pacer.dropped_ticks(), 330);
        // The next frame is an ordinary one: nothing was banked.
        let next = pacer.begin_frame(3_000_000_000 + DT60);
        assert_eq!(next.plan.step_count(), 2);
    }

    #[test]
    fn a_hard_step_cap_drops_whole_ticks_and_reports_them() {
        let mut pacer = Pacer::new(60, 250, Some(3), 0);
        let frame = pacer.begin_frame(10 * DT60);
        assert_eq!(frame.plan.step_count(), 3);
        assert_eq!(frame.dropped, 7);
        assert_eq!(pacer.dropped_ticks(), 7);
        assert_eq!(pacer.tick(), 3);
    }

    #[test]
    fn pause_freezes_ticks_and_alpha_and_a_frame_advance_runs_exactly_one() {
        let mut pacer = Pacer::new(60, 250, None, 0);
        let running = pacer.begin_frame(DT60 + DT60 / 2);
        assert_eq!(running.plan.step_count(), 1);
        let alpha = running.alpha;
        assert!(alpha > 0.4 && alpha < 0.6);

        pacer.set_paused(true);
        let frozen = pacer.begin_frame(10 * DT60);
        assert_eq!(frozen.plan.step_count(), 0);
        assert_eq!(frozen.scaled_dt, 0);
        assert!(frozen.frozen && !running.frozen);
        assert!((frozen.alpha - alpha).abs() < f32::EPSILON);

        pacer.request_step();
        let stepped = pacer.begin_frame(11 * DT60);
        assert_eq!(stepped.plan.step_count(), 1);
        assert!(!stepped.frozen, "a frame-advance is not a frozen frame");
        let after = pacer.begin_frame(12 * DT60);
        assert_eq!(after.plan.step_count(), 0, "one request, one tick");

        pacer.set_paused(false);
        // The pause is not repaid: the frame after it is an ordinary one.
        let resumed = pacer.begin_frame(13 * DT60);
        assert!(resumed.plan.step_count() <= 2);
    }

    #[test]
    fn time_scale_changes_how_fast_ticks_come_due() {
        let mut slow = Pacer::new(60, 250, None, 0);
        slow.set_scale(0.5);
        let mut fast = Pacer::new(60, 250, None, 0);
        fast.set_scale(4.0);
        let (mut s, mut f) = (0, 0);
        for frame in 1..=120u64 {
            s += slow.begin_frame(frame * DT60).plan.step_count();
            f += fast.begin_frame(frame * DT60).plan.step_count();
        }
        assert_eq!(s, 60);
        assert_eq!(f, 480);
        fast.set_scale(f32::NAN);
        assert_eq!(fast.begin_frame(121 * DT60).plan.step_count(), 1);
    }

    /// Drive a pacer the way a window does: each frame costs `other`
    /// nanoseconds plus `tick` per tick it runs, and with `vsync` it
    /// ends on the next display interval. Returns frames per second and
    /// the simulation's speed against the wall over the last half.
    fn simulate(
        pacer: &mut Pacer,
        other: u64,
        tick: u64,
        vsync: Option<u64>,
        frames: u32,
    ) -> (f64, f64) {
        let mut now = 0_u64;
        let (mut half_start, mut half_ticks) = (0, 0);
        for frame in 0..frames {
            if frame == frames / 2 {
                half_start = now;
                half_ticks = 0;
            }
            let plan = pacer.begin_frame(now);
            let steps = plan.plan.step_count();
            let cost = u64::from(steps) * tick;
            pacer.report_step_cost(steps, cost);
            half_ticks += u64::from(steps);
            now += other + cost;
            if let Some(interval) = vsync {
                now = now.div_ceil(interval) * interval;
            }
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a few seconds of nanoseconds are far below 2^52"
        )]
        let (wall, simulated) = (
            (now - half_start) as f64,
            (half_ticks * pacer.timestep_nanos()) as f64,
        );
        let fps = f64::from(frames - frames / 2) * 1e9 / wall;
        (fps, simulated / wall)
    }

    #[test]
    fn ticks_that_cost_nearly_what_they_simulate_do_not_collapse_the_frame_rate() {
        // Fast-forward at 16x with ticks costing 1.03 ms of their 1.04 ms
        // of wall time, and 3 ms of other work a frame: unguarded, the
        // loop settles at 240 ticks a frame and 4 frames a second.
        let mut fast = Pacer::new(60, 250, None, 0);
        fast.set_scale(16.0);
        let (fps, _) = simulate(&mut fast, 3_000_000, 1_030_000, None, 2000);
        assert!(fps > 20.0, "16x fast-forward: {fps:.1} fps");
        assert!(fast.allowance() < 15);

        // At scale one, ticks of 16 ms in a 16.7 ms timestep: unguarded,
        // 12 frames a second.
        let mut heavy = Pacer::new(60, 250, None, 0);
        let (fps, speed) = simulate(&mut heavy, 3_000_000, 16_000_000, None, 2000);
        assert!(fps > 20.0, "heavy ticks: {fps:.1} fps");
        assert!(
            speed > 0.8,
            "the game slows down only as far as it must: {speed:.2}"
        );

        // Ticks that simply cannot keep up are capped too, and the frame
        // rate holds.
        let mut over = Pacer::new(60, 250, None, 0);
        let (fps, _) = simulate(&mut over, 1_000_000, 20_000_000, None, 2000);
        assert!(fps > 20.0, "overrunning ticks: {fps:.1} fps");
    }

    #[test]
    fn a_heavy_simulation_at_a_healthy_frame_rate_is_left_alone() {
        // 240 Hz ticks costing 3.9 ms of their 4.17 ms on a 60 Hz display:
        // four ticks a frame, sixty frames a second, at full speed. The
        // guard must not trade that for slow motion.
        let mut pacer = Pacer::new(240, 250, None, 0);
        let (fps, speed) = simulate(&mut pacer, 500_000, 3_900_000, Some(DT60), 2000);
        assert!(fps > 50.0, "{fps:.1} fps");
        assert!(speed > 0.97, "{speed:.3}");
        assert_eq!(pacer.allowance(), 60);
    }

    #[test]
    fn a_frame_slow_for_other_reasons_keeps_its_allowance_and_a_cut_one_recovers() {
        let mut pacer = Pacer::new(60, 250, None, 0);
        assert_eq!(pacer.allowance(), 15);
        // Drawing takes 80 ms; the ticks are cheap. Fewer ticks would not
        // make these frames any faster.
        simulate(&mut pacer, 80_000_000, 100_000, None, 200);
        assert_eq!(pacer.allowance(), 15);
        // Ticks that are most of a slow frame cut it, three frames running.
        let mut pacer = Pacer::new(60, 250, None, 0);
        let mut now = 0;
        pacer.begin_frame(now);
        for _ in 0..3 {
            pacer.report_step_cost(4, 70_000_000);
            now += 100_000_000;
            pacer.begin_frame(now);
        }
        assert_eq!(pacer.allowance(), 7);
        // Thirty frames with room for twice their ticks double it back,
        // up to the configured limit.
        for _ in 0..(30 * 2) {
            pacer.report_step_cost(1, 1_000_000);
            now += DT60;
            pacer.begin_frame(now);
        }
        assert_eq!(pacer.allowance(), 15);
    }

    #[test]
    fn a_synthetic_frame_is_exactly_one_tick() {
        let mut pacer = Pacer::new(120, 250, None, 123_456);
        for tick in 0..1000u64 {
            let frame = pacer.begin_fixed_frame();
            assert_eq!(frame.plan.step_count(), 1);
            assert_eq!(frame.plan.first_tick(), tick);
            assert_eq!(frame.scaled_dt, DT120);
        }
        pacer.set_paused(true);
        assert_eq!(pacer.begin_fixed_frame().plan.step_count(), 0);
        pacer.request_step();
        assert_eq!(pacer.begin_fixed_frame().plan.step_count(), 1);
    }

    #[test]
    fn the_limiter_spaces_frames_and_does_not_repay_a_stall() {
        let interval = frame_interval(Some(100)).unwrap();
        assert_eq!(interval, 10_000_000);
        assert_eq!(frame_interval(Some(0)), None);
        assert_eq!(frame_interval(None), None);

        let mut limiter = Limiter::default();
        // First frame anchors.
        assert_eq!(limiter.delay(50_000_000, interval), 0);
        // A frame that took 4 ms waits the other 6.
        assert_eq!(limiter.delay(54_000_000, interval), 6_000_000);
        // Oversleeping by 1 ms is repaid: the next 4 ms frame waits 5.
        assert_eq!(limiter.delay(65_000_000, interval), 5_000_000);
        // A 300 ms stall re-anchors; the frame after it waits normally.
        assert_eq!(limiter.delay(370_000_000, interval), 0);
        assert_eq!(limiter.delay(372_000_000, interval), 8_000_000);
    }

    #[test]
    fn statistics_smooth_and_window() {
        let mut tracker = StatsTracker::new();
        tracker.frame(10_000_000, 1);
        assert!((tracker.stats().fps - 100.0).abs() < 0.01);
        tracker.frame(20_000_000, 2);
        let stats = tracker.stats();
        assert!((stats.frame_ms_min - 10.0).abs() < 0.001);
        assert!((stats.frame_ms_max - 20.0).abs() < 0.001);
        assert!(stats.frame_ms > 10.0 && stats.frame_ms < 20.0);
        assert_eq!(stats.ticks_last_frame, 2);
    }

    #[test]
    fn a_frame_that_took_no_measurable_time_has_no_rate_rather_than_an_infinite_one() {
        let mut tracker = StatsTracker::new();
        tracker.frame(0, 1);
        let stats = tracker.stats();
        assert_eq!(stats.fps.to_bits(), 0.0_f32.to_bits());
        assert!(stats.frame_ms.abs() < f32::EPSILON);
    }
}
