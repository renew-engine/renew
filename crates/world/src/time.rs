//! Tick-counted time: timers, cooldowns and lifetimes.
//!
//! Simulation time is a count of fixed steps, never a clock. Durations are
//! whole ticks; [`ticks_for`] converts seconds once, at setup, so the
//! per-tick work is integer counting.

use renew_ecs::Entity;
use renew_fixed::Fixed;

use crate::codec::{DecodeError, Encode, Reader, Writer};
use crate::world::World;

/// How many fixed steps of `delta` seconds cover `seconds`, rounded to the
/// nearest step and at least one for any positive duration. Zero when either
/// is not positive.
#[must_use]
pub fn ticks_for(seconds: Fixed, delta: Fixed) -> u32 {
    if seconds <= Fixed::ZERO || delta <= Fixed::ZERO {
        return 0;
    }
    let step = delta.to_bits();
    let ticks = seconds.to_bits().saturating_add(step / 2) / step;
    u32::try_from(ticks.max(1)).unwrap_or(u32::MAX)
}

/// Turns elapsed real time into a whole number of fixed steps.
///
/// The simulation never reads a clock; whoever does hands the elapsed time
/// here and runs that many steps (`schedule.run_frame(&mut world, steps)`).
/// Integer microseconds in, so the count is exact and the same on every
/// machine given the same inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedClock {
    steps_per_second: u32,
    /// Time handed in and not yet turned into a step, in units of
    /// `1 / steps_per_second` microseconds — so a step is exactly one
    /// million units at any rate, and nothing is rounded away.
    banked: u64,
    max_steps: u32,
}

/// One step, in the clock's banking unit.
const STEP_UNITS: u64 = 1_000_000;

impl FixedClock {
    /// A clock for `steps_per_second` fixed steps a second (at least one),
    /// running at most eight steps per call.
    #[must_use]
    pub const fn new(steps_per_second: u32) -> Self {
        Self {
            steps_per_second: if steps_per_second == 0 {
                1
            } else {
                steps_per_second
            },
            banked: 0,
            max_steps: 8,
        }
    }

    /// The same clock with another cap on steps per call (at least one).
    /// After a long stall the cap is what stops a frame from trying to
    /// simulate all the time that was missed.
    #[must_use]
    pub const fn with_max_steps(mut self, max_steps: u32) -> Self {
        self.max_steps = if max_steps == 0 { 1 } else { max_steps };
        self
    }

    /// The length of one step in whole microseconds, rounded down: for
    /// display. The clock itself keeps the exact length.
    #[must_use]
    pub const fn step_micros(&self) -> u64 {
        1_000_000 / self.steps_per_second as u64
    }

    /// The length of one step in seconds: what to give [`World::set_delta`].
    #[must_use]
    pub fn delta(&self) -> Fixed {
        Fixed::from_ratio(1, i32::try_from(self.steps_per_second).unwrap_or(i32::MAX))
    }

    /// Bank `elapsed_micros` of real time and return how many fixed steps to
    /// run now. Exact: over any stretch of time the steps returned are the
    /// whole steps that fit in it, at any rate. When more are owed than the
    /// cap allows, the cap is returned and the rest of the backlog is
    /// dropped: the simulation falls behind real time rather than spiralling.
    pub fn advance(&mut self, elapsed_micros: u64) -> u32 {
        let units = elapsed_micros.saturating_mul(u64::from(self.steps_per_second));
        self.banked = self.banked.saturating_add(units);
        let owed = self.banked / STEP_UNITS;
        if owed > u64::from(self.max_steps) {
            self.banked = 0;
            return self.max_steps;
        }
        self.banked -= owed * STEP_UNITS;
        u32::try_from(owed).unwrap_or(self.max_steps)
    }

    /// How far into the next step the banked time reaches, from zero to just
    /// under one: the blend factor for drawing between the last two steps.
    #[must_use]
    pub fn alpha(&self) -> Fixed {
        let bits = (self.banked.min(STEP_UNITS) << 16) / STEP_UNITS;
        Fixed::from_bits(i64::try_from(bits).unwrap_or(0))
    }
}

/// Counts fixed steps up to a duration, once or over and over.
///
/// A timer is plain data: put it in a component or a resource and call
/// [`Timer::tick`] once per fixed step from the system that owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Timer {
    duration: u32,
    elapsed: u32,
    repeating: bool,
    paused: bool,
}

impl Timer {
    /// A timer that completes once, `ticks` steps after it starts.
    #[must_use]
    pub const fn once(ticks: u32) -> Self {
        Self {
            duration: ticks,
            elapsed: 0,
            repeating: false,
            paused: false,
        }
    }

    /// A timer that completes every `ticks` steps.
    #[must_use]
    pub const fn repeating(ticks: u32) -> Self {
        Self {
            duration: ticks,
            elapsed: 0,
            repeating: true,
            paused: false,
        }
    }

    /// A timer lasting `seconds` at a step of `delta` seconds.
    #[must_use]
    pub fn from_seconds(seconds: Fixed, delta: Fixed, repeating: bool) -> Self {
        Self {
            duration: ticks_for(seconds, delta),
            elapsed: 0,
            repeating,
            paused: false,
        }
    }

    /// Advance one fixed step. Returns `true` on the step the timer
    /// completes: once for a one-shot timer, every period for a repeating
    /// one. A duration of zero completes on the first step.
    pub fn tick(&mut self) -> bool {
        if self.paused || (!self.repeating && self.finished()) {
            return false;
        }
        self.elapsed = self.elapsed.saturating_add(1);
        if self.elapsed < self.duration.max(1) {
            return false;
        }
        if self.repeating {
            self.elapsed = 0;
        }
        true
    }

    /// Whether a one-shot timer has completed. Always `false` for a
    /// repeating timer, which starts over instead.
    #[must_use]
    pub const fn finished(&self) -> bool {
        !self.repeating && self.elapsed >= if self.duration == 0 { 1 } else { self.duration }
    }

    /// Steps counted since the timer started or last repeated.
    #[must_use]
    pub const fn elapsed(&self) -> u32 {
        self.elapsed
    }

    /// The timer's length in steps.
    #[must_use]
    pub const fn duration(&self) -> u32 {
        self.duration
    }

    /// Steps left before the timer completes.
    #[must_use]
    pub const fn remaining(&self) -> u32 {
        self.duration.saturating_sub(self.elapsed)
    }

    /// Progress from zero to one.
    #[must_use]
    pub fn fraction(&self) -> Fixed {
        if self.duration == 0 {
            return Fixed::ONE;
        }
        let elapsed = i32::try_from(self.elapsed.min(self.duration)).unwrap_or(i32::MAX);
        let duration = i32::try_from(self.duration).unwrap_or(i32::MAX);
        Fixed::from_ratio(elapsed, duration)
    }

    /// Start over from zero.
    pub const fn reset(&mut self) {
        self.elapsed = 0;
    }

    /// Change the length, keeping the steps already counted.
    pub const fn set_duration(&mut self, ticks: u32) {
        self.duration = ticks;
    }

    /// Stop or resume counting.
    pub const fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Whether the timer is paused.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }
}

impl Encode for Timer {
    fn encode(&self, out: &mut Writer) {
        out.u32(self.duration);
        out.u32(self.elapsed);
        out.bool(self.repeating);
        out.bool(self.paused);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            duration: input.u32()?,
            elapsed: input.u32()?,
            repeating: input.bool()?,
            paused: input.bool()?,
        })
    }
}

/// A gate that opens again some ticks after it was used.
///
/// Stores a deadline rather than a countdown, so it costs nothing per tick:
/// compare against [`World::tick`] when the ability is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Cooldown {
    ready_at: u64,
}

impl Cooldown {
    /// A cooldown that is ready now.
    #[must_use]
    pub const fn new() -> Self {
        Self { ready_at: 0 }
    }

    /// Whether the gate is open at tick `now`.
    #[must_use]
    pub const fn ready(&self, now: u64) -> bool {
        now >= self.ready_at
    }

    /// Close the gate for `ticks` steps starting at `now`.
    pub const fn trigger(&mut self, now: u64, ticks: u32) {
        self.ready_at = now.saturating_add(ticks as u64);
    }

    /// Use the gate if it is open: returns `true` and closes it for `ticks`
    /// steps, or returns `false` and leaves it alone.
    pub const fn try_trigger(&mut self, now: u64, ticks: u32) -> bool {
        if self.ready(now) {
            self.trigger(now, ticks);
            true
        } else {
            false
        }
    }

    /// Steps left before the gate opens; zero when it is open.
    #[must_use]
    pub const fn remaining(&self, now: u64) -> u64 {
        self.ready_at.saturating_sub(now)
    }

    /// Open the gate now.
    pub const fn reset(&mut self) {
        self.ready_at = 0;
    }
}

impl Encode for Cooldown {
    fn encode(&self, out: &mut Writer) {
        out.u64(self.ready_at);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            ready_at: input.u64()?,
        })
    }
}

/// Fixed steps an entity has left to live. [`despawn_expired`] counts it down
/// and despawns the entity, with its descendants, when it reaches zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lifetime(pub u32);

crate::component!(impl Lifetime(0) as "renew.lifetime");

/// The system behind [`Lifetime`]: count every lifetime down one step and
/// queue a despawn for each that runs out. Run it once per fixed step.
pub fn despawn_expired(world: &mut World) {
    let world = &*world;
    world
        .query::<(Entity, &mut Lifetime)>()
        .for_each(|(entity, lifetime)| {
            lifetime.0 = lifetime.0.saturating_sub(1);
            if lifetime.0 == 0 {
                world.commands().despawn(entity);
            }
        });
}
