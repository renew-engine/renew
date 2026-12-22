//! Smooth playback of server state on the receiving side.
//!
//! Snapshots arrive late, unevenly and sometimes out of order. An
//! [`InterpolationBuffer`] keeps the recent samples of one value by server
//! tick and plays them back on a render clock that runs a little behind
//! the newest sample, so there is almost always a sample on either side
//! of the render time to blend between. The delay adapts to measured
//! arrival jitter, and the clock converges on it by running slightly fast
//! or slow rather than jumping.

use core::fmt;

use renew_fixed::{Digest, Fixed, Quat, Vec2, Vec3};

use super::ReplicateConfigError;

/// Parts per million in real time.
const REAL_TIME_PPM: u64 = 1_000_000;

/// A value that can be blended between two samples.
pub trait Interpolate: Copy {
    /// The value a fraction `t` of the way from `self` to `to`. `t` is in
    /// `[0, 1]` between samples and above one when extrapolating past
    /// `to` along the same motion; it is never negative.
    #[must_use]
    fn interpolate(self, to: Self, t: Fixed) -> Self;

    /// Folds the value into a digest.
    fn write_digest(&self, digest: &mut Digest);
}

impl Interpolate for Fixed {
    fn interpolate(self, to: Self, t: Fixed) -> Self {
        self.lerp_unclamped(to, t)
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_fixed(*self);
    }
}

impl Interpolate for Vec2 {
    fn interpolate(self, to: Self, t: Fixed) -> Self {
        Self::new(self.x.interpolate(to.x, t), self.y.interpolate(to.y, t))
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_vec2(*self);
    }
}

impl Interpolate for Vec3 {
    fn interpolate(self, to: Self, t: Fixed) -> Self {
        Self::new(
            self.x.interpolate(to.x, t),
            self.y.interpolate(to.y, t),
            self.z.interpolate(to.z, t),
        )
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_vec3(*self);
    }
}

impl Interpolate for Quat {
    /// Normalised linear interpolation the short way round between the
    /// samples; past `to`, the same rotation continued at the same rate.
    fn interpolate(self, to: Self, t: Fixed) -> Self {
        if t <= Fixed::ONE {
            return self.nlerp(to, t);
        }
        let step = self.scaled_axis_to(to);
        let turned = Vec3::new(
            step.x.saturating_mul(t),
            step.y.saturating_mul(t),
            step.z.saturating_mul(t),
        );
        #[allow(
            clippy::arithmetic_side_effects,
            reason = "a product of two unit quaternions cannot overflow, and Quat's product never panics"
        )]
        let rotated = Self::from_scaled_axis(turned) * self;
        rotated
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_quat(*self);
    }
}

impl<T: Interpolate, const N: usize> Interpolate for [T; N] {
    fn interpolate(self, to: Self, t: Fixed) -> Self {
        let mut out = self;
        for (value, target) in out.iter_mut().zip(to) {
            *value = value.interpolate(target, t);
        }
        out
    }

    fn write_digest(&self, digest: &mut Digest) {
        for value in self {
            value.write_digest(digest);
        }
    }
}

/// How an [`InterpolationBuffer`] plays back. Times are microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterpolationConfig {
    /// The duration of one server tick: sample times are `tick * tick_us`.
    pub tick_us: u64,
    /// Samples held; the oldest is dropped past this. At least two.
    pub capacity: usize,
    /// The playout delay with no jitter: how far behind the newest sample
    /// the render clock runs. It should cover the interval between
    /// snapshots plus a margin.
    pub playout_delay_us: u64,
    /// Added to the playout delay per unit of measured jitter (the mean
    /// absolute deviation of inter-arrival times, which is about a third
    /// of the peak-to-peak jitter for uniform delays).
    pub jitter_factor: Fixed,
    /// The adapted delay never goes below this.
    pub min_delay_us: u64,
    /// The adapted delay never goes above this.
    pub max_delay_us: u64,
    /// How far past the newest sample the value is extrapolated before it
    /// holds.
    pub max_extrapolation_us: u64,
    /// The largest change in clock rate, in parts per million: 50 000 lets
    /// the clock run between 95% and 105% of real time.
    pub max_dilation_ppm: u32,
    /// The time over which a delay error is closed: an error of this many
    /// microseconds asks for a full rate change of one part in one.
    pub convergence_us: u64,
    /// A lag beyond the target by more than this jumps the clock forward
    /// instead of converging (after a stall, or at a stream's start).
    pub snap_us: u64,
}

impl InterpolationConfig {
    /// Defaults for a server ticking every `tick_us` and sending every
    /// tick: two ticks of playout delay, four per unit of jitter, between
    /// one and thirty-two ticks of delay, six ticks of extrapolation, a 5%
    /// rate limit converging over a second, and a jump past a quarter
    /// second of error.
    #[must_use]
    pub const fn new(tick_us: u64) -> Self {
        Self {
            tick_us,
            capacity: 64,
            playout_delay_us: tick_us.saturating_mul(2),
            jitter_factor: Fixed::from_int(4),
            min_delay_us: tick_us,
            max_delay_us: tick_us.saturating_mul(32),
            max_extrapolation_us: tick_us.saturating_mul(6),
            max_dilation_ppm: 50_000,
            convergence_us: 1_000_000,
            snap_us: 250_000,
        }
    }

    fn validate(&self) -> Result<(), ReplicateConfigError> {
        let fail = |field, reason| Err(ReplicateConfigError { field, reason });
        if self.tick_us == 0 {
            return fail("tick_us", "must be positive");
        }
        if !(2..=4096).contains(&self.capacity) {
            return fail("capacity", "must lie in 2..=4096");
        }
        if self.min_delay_us > self.max_delay_us {
            return fail("min_delay_us", "must not exceed max_delay_us");
        }
        if self.jitter_factor < Fixed::ZERO {
            return fail("jitter_factor", "must not be negative");
        }
        if u64::from(self.max_dilation_ppm) >= REAL_TIME_PPM {
            return fail("max_dilation_ppm", "must be below one million");
        }
        if self.convergence_us == 0 {
            return fail("convergence_us", "must be positive");
        }
        Ok(())
    }
}

/// What a sample was made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    /// Blended between two samples either side of the render time.
    Interpolated,
    /// Continued past the newest sample, within the extrapolation limit.
    Extrapolated,
    /// Held still: before the oldest sample, past the extrapolation limit, or
    /// past the newest with only one sample to go on.
    Held,
}

/// A value read from an [`InterpolationBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample<T> {
    /// The value at the render time.
    pub value: T,
    /// How it was made.
    pub kind: SampleKind,
    /// The tick blended from.
    pub from_tick: u64,
    /// The tick blended towards.
    pub to_tick: u64,
    /// The blend fraction from `from_tick` to `to_tick`: in `[0, 1]` when
    /// interpolating, above one when extrapolating.
    pub alpha: Fixed,
}

/// What [`SampleTrack::push`] or [`InterpolationBuffer::push`] did with a
/// sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// The newest sample so far (in an [`InterpolationBuffer`], the clock
    /// and jitter estimate moved).
    Newest,
    /// Older than the newest but kept, filling a gap.
    Late,
    /// A sample for this tick is already held.
    Duplicate,
    /// Older than every sample a full buffer holds.
    TooOld,
}

impl fmt::Display for Pushed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Newest => "newest",
            Self::Late => "late",
            Self::Duplicate => "duplicate",
            Self::TooOld => "too old",
        })
    }
}

/// The playback clock of one connection: where in server time the client
/// is drawing.
///
/// One per connection, fed by every snapshot that arrives
/// ([`PlaybackClock::arrive`]), and read by every entity's
/// [`SampleTrack`], so entities that move together are drawn at the same
/// instant however often each is written.
///
/// The clock counts server time (`tick * tick_us`). It starts
/// [`PlaybackClock::target_delay_us`] behind the first snapshot and then
/// advances with the caller's local clock, scaled by a rate within
/// [`InterpolationConfig::max_dilation_ppm`] of real time. On each newer
/// snapshot the lag (snapshot time minus render time) is measured and
/// smoothed, and the rate is steered so the smoothed lag converges on the
/// target: the playout delay plus a multiple of the measured arrival
/// jitter. The clock never runs backwards; it jumps forward only past
/// [`InterpolationConfig::snap_us`] of error. All of it is integer
/// arithmetic over caller-supplied microseconds.
#[derive(Clone, Debug)]
pub struct PlaybackClock {
    config: InterpolationConfig,
    started: bool,
    now_us: u64,
    render_us: u64,
    /// Render time below one microsecond, in millionths of one.
    render_rem: u64,
    rate_ppm: u64,
    newest_tick: u64,
    /// Arrival and server time of the newest snapshot.
    last_arrival: (u64, u64),
    /// Mean absolute inter-arrival deviation, times sixteen.
    jitter_x16: u64,
    /// Smoothed lag at arrival, times sixteen.
    lag_x16: i64,
}

impl PlaybackClock {
    /// A clock that starts on the first arrival.
    ///
    /// # Errors
    /// [`ReplicateConfigError`] when the configuration is out of range.
    pub fn new(config: InterpolationConfig) -> Result<Self, ReplicateConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            started: false,
            now_us: 0,
            render_us: 0,
            render_rem: 0,
            rate_ppm: REAL_TIME_PPM,
            newest_tick: 0,
            last_arrival: (0, 0),
            jitter_x16: 0,
            lag_x16: 0,
        })
    }

    /// The configuration in use.
    #[must_use]
    pub const fn config(&self) -> &InterpolationConfig {
        &self.config
    }

    /// Forgets the clock; the next arrival starts it afresh.
    pub fn clear(&mut self) {
        self.started = false;
        self.now_us = 0;
        self.newest_tick = 0;
        self.last_arrival = (0, 0);
        self.render_us = 0;
        self.render_rem = 0;
        self.rate_ppm = REAL_TIME_PPM;
        self.jitter_x16 = 0;
        self.lag_x16 = 0;
    }

    /// Server time at `tick`, in microseconds.
    #[must_use]
    pub const fn time_of(&self, tick: u64) -> u64 {
        tick.saturating_mul(self.config.tick_us)
    }

    /// The render clock, in server-time microseconds.
    #[must_use]
    pub const fn render_time_us(&self) -> u64 {
        self.render_us
    }

    /// The newest snapshot tick that has arrived.
    #[must_use]
    pub const fn newest_tick(&self) -> u64 {
        self.newest_tick
    }

    /// The current clock rate in parts per million of real time.
    #[must_use]
    pub const fn rate_ppm(&self) -> u64 {
        self.rate_ppm
    }

    /// The measured arrival jitter: the smoothed mean absolute deviation
    /// of inter-arrival times from the server's inter-snapshot times.
    #[must_use]
    pub const fn jitter_us(&self) -> u64 {
        self.jitter_x16 >> 4
    }

    /// The smoothed lag of the render clock behind the newest snapshot,
    /// measured as each one arrives.
    #[must_use]
    pub const fn delay_us(&self) -> i64 {
        self.lag_x16 >> 4
    }

    /// The delay the clock converges on: the playout delay plus the jitter
    /// factor times the measured jitter, within the configured bounds.
    #[must_use]
    pub fn target_delay_us(&self) -> u64 {
        let scaled = u128::from(self.jitter_us()).saturating_mul(u128::from(
            self.config.jitter_factor.to_bits().unsigned_abs(),
        )) >> 16;
        let margin = u64::try_from(scaled).unwrap_or(u64::MAX);
        self.config
            .playout_delay_us
            .saturating_add(margin)
            .clamp(self.config.min_delay_us, self.config.max_delay_us)
    }

    /// Moves the render clock to local time `now_us`. Earlier times are
    /// ignored: the clock never runs backwards.
    pub fn advance(&mut self, now_us: u64) {
        if !self.started || now_us <= self.now_us {
            self.now_us = self.now_us.max(now_us);
            return;
        }
        let elapsed = now_us.saturating_sub(self.now_us);
        let total = u128::from(elapsed)
            .saturating_mul(u128::from(self.rate_ppm))
            .saturating_add(u128::from(self.render_rem));
        let whole = total.checked_div(u128::from(REAL_TIME_PPM)).unwrap_or(0);
        let rem = total.checked_rem(u128::from(REAL_TIME_PPM)).unwrap_or(0);
        self.render_us = self
            .render_us
            .saturating_add(u64::try_from(whole).unwrap_or(u64::MAX));
        self.render_rem = u64::try_from(rem).unwrap_or(0);
        self.now_us = now_us;
    }

    /// Records a snapshot of server `tick` arriving at local time
    /// `arrival_us`; call once per snapshot, for the whole connection. The
    /// clock first advances to `arrival_us`. Returns whether the snapshot
    /// was the newest so far (only those move the clock).
    pub fn arrive(&mut self, tick: u64, arrival_us: u64) -> bool {
        let server_us = self.time_of(tick);
        if !self.started {
            self.started = true;
            self.now_us = arrival_us;
            self.newest_tick = tick;
            self.last_arrival = (arrival_us, server_us);
            let target = self.target_delay_us();
            self.render_us = server_us.saturating_sub(target);
            self.lag_x16 = to_signed(target).saturating_mul(16);
            return true;
        }
        if tick <= self.newest_tick {
            return false;
        }
        self.advance(arrival_us);
        let (last_arrival, last_server) = self.last_arrival;
        let deviation = to_signed(arrival_us)
            .saturating_sub(to_signed(last_arrival))
            .saturating_sub(to_signed(server_us).saturating_sub(to_signed(last_server)));
        self.jitter_x16 = self
            .jitter_x16
            .saturating_add(deviation.unsigned_abs())
            .saturating_sub(self.jitter_x16 >> 4);
        self.last_arrival = (arrival_us, server_us);
        self.newest_tick = tick;
        let lag = to_signed(server_us).saturating_sub(to_signed(self.render_us));
        self.lag_x16 = self
            .lag_x16
            .saturating_add(lag)
            .saturating_sub(self.lag_x16 >> 4);
        self.steer(server_us, lag);
        true
    }

    /// Re-aims the clock rate at the target delay, or jumps forward when
    /// the lag is far beyond it.
    fn steer(&mut self, server_us: u64, lag: i64) {
        let target = to_signed(self.target_delay_us());
        let snap = to_signed(self.config.snap_us);
        if lag.saturating_sub(target) > snap {
            self.render_us = server_us.saturating_sub(target.unsigned_abs());
            self.render_rem = 0;
            self.lag_x16 = target.saturating_mul(16);
        }
        let error = self.delay_us().saturating_sub(target);
        let wanted = i128::from(error)
            .saturating_mul(i128::from(REAL_TIME_PPM))
            .checked_div(i128::from(self.config.convergence_us))
            .unwrap_or(0);
        let limit = i128::from(self.config.max_dilation_ppm);
        let dilation = i64::try_from(wanted.clamp(limit.saturating_neg(), limit)).unwrap_or(0);
        self.rate_ppm = REAL_TIME_PPM.saturating_add_signed(dilation);
    }

    /// A fingerprint of the clock.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        self.write_digest(&mut digest);
        digest.finish()
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_bool(self.started);
        digest.write_u64(self.now_us);
        digest.write_u64(self.render_us);
        digest.write_u64(self.render_rem);
        digest.write_u64(self.rate_ppm);
        digest.write_u64(self.newest_tick);
        digest.write_u64(self.last_arrival.0);
        digest.write_u64(self.last_arrival.1);
        digest.write_u64(self.jitter_x16);
        digest.write_i64(self.lag_x16);
    }
}

/// The samples of one value (one entity's position, say) keyed by server
/// tick, read on a connection's [`PlaybackClock`].
///
/// Push each decoded state with the tick it is the state as of (an
/// entity's [`super::EntityRef::since`]); a repeat of a held tick is
/// ignored, so pushing every snapshot's view is safe. Prune against the
/// shared clock each frame, which keeps the sample just before the render
/// time and the newest two.
#[derive(Clone, Debug)]
pub struct SampleTrack<T> {
    capacity: usize,
    samples: Vec<(u64, T)>,
}

impl<T: Interpolate> SampleTrack<T> {
    /// An empty track holding at most `capacity` samples.
    ///
    /// # Errors
    /// [`ReplicateConfigError`] unless `capacity` lies in `2..=4096`.
    pub fn new(capacity: usize) -> Result<Self, ReplicateConfigError> {
        if !(2..=4096).contains(&capacity) {
            return Err(ReplicateConfigError {
                field: "capacity",
                reason: "must lie in 2..=4096",
            });
        }
        Ok(Self {
            capacity,
            samples: Vec::with_capacity(capacity),
        })
    }

    /// How many samples are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether no sample is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The newest sample's tick.
    #[must_use]
    pub fn newest_tick(&self) -> Option<u64> {
        self.samples.last().map(|&(tick, _)| tick)
    }

    /// Forgets every sample.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Adds the value as of server `tick`.
    pub fn push(&mut self, tick: u64, value: T) -> Pushed {
        let at = self.samples.partition_point(|&(held, _)| held < tick);
        if self.samples.get(at).is_some_and(|&(held, _)| held == tick) {
            return Pushed::Duplicate;
        }
        let full = self.samples.len() >= self.capacity;
        if full && at == 0 {
            return Pushed::TooOld;
        }
        let mut at = at;
        if full {
            self.samples.remove(0);
            at = at.saturating_sub(1);
        }
        let newest = at == self.samples.len();
        self.samples.insert(at, (tick, value));
        if newest { Pushed::Newest } else { Pushed::Late }
    }

    /// Drops samples the clock has passed, keeping the one just before its
    /// render time and always the newest two.
    pub fn prune(&mut self, clock: &PlaybackClock) {
        let render_us = clock.render_time_us();
        let mut drop = 0usize;
        while self.samples.len().saturating_sub(drop) > 2
            && self
                .samples
                .get(drop.saturating_add(1))
                .is_some_and(|&(tick, _)| clock.time_of(tick) <= render_us)
        {
            drop = drop.saturating_add(1);
        }
        self.samples.drain(..drop);
    }

    /// The value at the clock's render time.
    #[must_use]
    pub fn sample(&self, clock: &PlaybackClock) -> Option<Sample<T>> {
        self.sample_at(clock, clock.render_time_us())
    }

    /// The value at server time `render_us`, read with the clock's tick
    /// length and extrapolation limit.
    #[must_use]
    pub fn sample_at(&self, clock: &PlaybackClock, render_us: u64) -> Option<Sample<T>> {
        let time_of = |tick: u64| clock.time_of(tick);
        let after = self
            .samples
            .partition_point(|&(tick, _)| time_of(tick) <= render_us);
        let &(first_tick, first) = self.samples.first()?;
        if after == 0 {
            return Some(held(first_tick, first));
        }
        let &(from_tick, from) = self.samples.get(after.saturating_sub(1))?;
        if let Some(&(to_tick, to)) = self.samples.get(after) {
            let alpha = fraction(
                render_us.saturating_sub(time_of(from_tick)),
                time_of(to_tick).saturating_sub(time_of(from_tick)),
            );
            return Some(Sample {
                value: from.interpolate(to, alpha),
                kind: SampleKind::Interpolated,
                from_tick,
                to_tick,
                alpha,
            });
        }
        // Past the newest sample: continue the last motion a bounded way.
        let Some(&(prev_tick, prev)) = self
            .samples
            .get(after.saturating_sub(2))
            .filter(|_| after >= 2)
        else {
            return Some(held(from_tick, from));
        };
        let span = time_of(from_tick).saturating_sub(time_of(prev_tick));
        let over = render_us.saturating_sub(time_of(from_tick));
        let limit = clock.config().max_extrapolation_us;
        let kind = if over == 0 {
            SampleKind::Interpolated
        } else if over <= limit {
            SampleKind::Extrapolated
        } else {
            SampleKind::Held
        };
        let extra = fraction(over.min(limit), span).to_bits();
        let alpha = Fixed::from_bits(Fixed::ONE.to_bits().saturating_add(extra));
        Some(Sample {
            value: prev.interpolate(from, alpha),
            kind,
            from_tick: prev_tick,
            to_tick: from_tick,
            alpha,
        })
    }

    /// A fingerprint of the samples.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        self.write_digest(&mut digest);
        digest.finish()
    }

    fn write_digest(&self, digest: &mut Digest) {
        digest.write_len(self.samples.len());
        for (tick, value) in &self.samples {
            digest.write_u64(*tick);
            value.write_digest(digest);
        }
    }
}

/// A [`PlaybackClock`] and one [`SampleTrack`] together: playback of a
/// single value that has a stream of its own.
///
/// For entities, use one clock per connection and one track per entity
/// instead, so all of them are drawn at the same instant.
#[derive(Clone, Debug)]
pub struct InterpolationBuffer<T> {
    clock: PlaybackClock,
    track: SampleTrack<T>,
}

impl<T: Interpolate> InterpolationBuffer<T> {
    /// An empty buffer.
    ///
    /// # Errors
    /// [`ReplicateConfigError`] when the configuration is out of range.
    pub fn new(config: InterpolationConfig) -> Result<Self, ReplicateConfigError> {
        Ok(Self {
            clock: PlaybackClock::new(config)?,
            track: SampleTrack::new(config.capacity)?,
        })
    }

    /// The configuration in use.
    #[must_use]
    pub const fn config(&self) -> &InterpolationConfig {
        self.clock.config()
    }

    /// The clock.
    #[must_use]
    pub const fn clock(&self) -> &PlaybackClock {
        &self.clock
    }

    /// The samples.
    #[must_use]
    pub const fn track(&self) -> &SampleTrack<T> {
        &self.track
    }

    /// Forgets every sample and the clock; the next sample starts afresh.
    pub fn clear(&mut self) {
        self.track.clear();
        self.clock.clear();
    }

    /// How many samples are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.track.len()
    }

    /// Whether no sample is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.track.is_empty()
    }

    /// The render clock, in server-time microseconds.
    #[must_use]
    pub const fn render_time_us(&self) -> u64 {
        self.clock.render_time_us()
    }

    /// The current clock rate in parts per million of real time.
    #[must_use]
    pub const fn rate_ppm(&self) -> u64 {
        self.clock.rate_ppm()
    }

    /// The measured arrival jitter; see [`PlaybackClock::jitter_us`].
    #[must_use]
    pub const fn jitter_us(&self) -> u64 {
        self.clock.jitter_us()
    }

    /// The smoothed lag; see [`PlaybackClock::delay_us`].
    #[must_use]
    pub const fn delay_us(&self) -> i64 {
        self.clock.delay_us()
    }

    /// The delay the clock converges on; see
    /// [`PlaybackClock::target_delay_us`].
    #[must_use]
    pub fn target_delay_us(&self) -> u64 {
        self.clock.target_delay_us()
    }

    /// Moves the render clock to local time `now_us` and prunes the
    /// samples it has passed.
    pub fn advance(&mut self, now_us: u64) {
        self.clock.advance(now_us);
        self.track.prune(&self.clock);
    }

    /// Adds a sample of the value at server `tick`, which arrived at local
    /// time `arrival_us`. Only a newer sample moves the clock.
    pub fn push(&mut self, tick: u64, value: T, arrival_us: u64) -> Pushed {
        let pushed = self.track.push(tick, value);
        if matches!(pushed, Pushed::Newest | Pushed::Late) {
            self.clock.arrive(tick, arrival_us);
            self.track.prune(&self.clock);
        }
        pushed
    }

    /// The value at the render clock.
    #[must_use]
    pub fn sample(&self) -> Option<Sample<T>> {
        self.track.sample(&self.clock)
    }

    /// The value at server time `render_us`.
    #[must_use]
    pub fn sample_at(&self, render_us: u64) -> Option<Sample<T>> {
        self.track.sample_at(&self.clock, render_us)
    }

    /// A fingerprint of the samples and the clock.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        self.clock.write_digest(&mut digest);
        self.track.write_digest(&mut digest);
        digest.finish()
    }
}

/// A held sample at one tick.
fn held<T>(tick: u64, value: T) -> Sample<T> {
    Sample {
        value,
        kind: SampleKind::Held,
        from_tick: tick,
        to_tick: tick,
        alpha: Fixed::ZERO,
    }
}

/// `part / whole` as a [`Fixed`], rounded down; zero for an empty whole.
fn fraction(part: u64, whole: u64) -> Fixed {
    let scaled = u128::from(part) << 16;
    let raw = scaled.checked_div(u128::from(whole)).unwrap_or(0);
    Fixed::from_bits(i64::try_from(raw).unwrap_or(i64::MAX))
}

/// A microsecond count as a signed value, saturating.
fn to_signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
