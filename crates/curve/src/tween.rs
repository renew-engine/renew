//! Tweens: a value moving from one place to another over a set time,
//! alone, chained, or arranged on a timeline.
//!
//! Bad numbers follow the crate's rules: a time step that is not finite
//! or is negative counts as zero; a duration or delay that is not a
//! number or is negative counts as zero (instant), and an infinite one
//! never ends. No count returned to a caller exceeds one million per
//! update.

use crate::animatable::Animatable;
use crate::ease::Ease;
use crate::num::{MAX_COUNT, exceeds, finite_or, saturate, span, step, unit};

/// How many times a tween plays its cycle again after the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// This many extra cycles: `Times(0)` plays once, `Times(2)` three
    /// times.
    Times(u32),
    /// Never ends.
    Forever,
}

impl Default for Repeat {
    fn default() -> Self {
        Self::Times(0)
    }
}

impl Repeat {
    /// Total number of cycles, or `None` when endless.
    #[must_use]
    pub fn cycles(self) -> Option<u32> {
        match self {
            Self::Times(extra) => Some(extra.saturating_add(1)),
            Self::Forever => None,
        }
    }
}

/// What happened to a tween during one `update`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TweenEvents {
    /// The delay ran out and motion began.
    pub started: bool,
    /// How many times a cycle ended and another began (at most one
    /// million per update).
    pub loops: u32,
    /// The last cycle ended; the tween now rests at its final value.
    /// Reported exactly once, by the update that reached the end — for
    /// a tween of no length, the first update, together with `started`.
    pub finished: bool,
}

impl TweenEvents {
    /// Whether anything happened at all.
    #[must_use]
    pub fn any(self) -> bool {
        self.started || self.loops > 0 || self.finished
    }
}

/// The timing half of a tween, without the values: a delay, then one or
/// more eased cycles of `duration` seconds, optionally reversing every
/// other cycle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    /// Length of one cycle, seconds.
    pub duration: f32,
    /// Shape of each cycle.
    pub ease: Ease,
    /// Wait before the first cycle, seconds.
    pub delay: f32,
    /// Extra cycles after the first.
    pub repeat: Repeat,
    /// Whether every other cycle runs backwards.
    pub yoyo: bool,
}

impl Span {
    /// One linear cycle of `duration` seconds, no delay.
    #[must_use]
    pub fn new(duration: f32) -> Self {
        Self {
            duration,
            ease: Ease::Linear,
            delay: 0.0,
            repeat: Repeat::Times(0),
            yoyo: false,
        }
    }

    /// The same span with an easing.
    #[must_use]
    pub fn with_ease(mut self, ease: Ease) -> Self {
        self.ease = ease;
        self
    }

    /// The same span with a delay before it starts.
    #[must_use]
    pub fn with_delay(mut self, delay: f32) -> Self {
        self.delay = delay;
        self
    }

    /// The same span with extra cycles.
    #[must_use]
    pub fn with_repeat(mut self, repeat: Repeat) -> Self {
        self.repeat = repeat;
        self
    }

    /// The same span, reversing every other cycle when `yoyo`.
    #[must_use]
    pub fn with_yoyo(mut self, yoyo: bool) -> Self {
        self.yoyo = yoyo;
        self
    }

    /// Delay plus every cycle, or `None` when it repeats forever.
    #[must_use]
    pub fn total_duration(&self) -> Option<f32> {
        let cycles = self.repeat.cycles()?;
        Some(span(self.delay) + span(self.duration) * count_to_f32(cycles))
    }

    /// Cycles fully completed `time` seconds after the span began
    /// (delay included in `time`), capped at the total.
    #[must_use]
    pub fn cycles_completed(&self, time: f32) -> u32 {
        let active = time - span(self.delay);
        // A time that is not a number has completed nothing.
        if active.is_nan() || active < 0.0 {
            return 0;
        }
        let cap = self.repeat.cycles().unwrap_or(u32::MAX);
        let duration = span(self.duration);
        if duration <= 0.0 {
            // Instant cycles: an endless instant span never completes
            // "all" of them, a finite one completes every one at once.
            return if cap == u32::MAX { 0 } else { cap };
        }
        let cycles = (active / duration).floor();
        if cycles >= count_to_f32(cap) {
            cap
        } else {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "non-negative and below the u32 cap checked above"
            )]
            let whole = cycles as u32;
            whole
        }
    }

    /// Whether the span has played every cycle by `time`.
    #[must_use]
    pub fn is_finished_at(&self, time: f32) -> bool {
        self.repeat
            .cycles()
            .is_some_and(|total| self.cycles_completed(time) >= total)
    }

    /// Where the span rests once every cycle has played: 1, or 0 for a
    /// yoyo with an even number of cycles (it ends where it began).
    #[must_use]
    pub fn end_fraction(&self) -> f32 {
        match self.repeat.cycles() {
            Some(total) if self.yoyo && total.is_multiple_of(2) => 0.0,
            _ => 1.0,
        }
    }

    /// Un-eased position within the current cycle, `[0, 1]`, `time`
    /// seconds after the span began: 0 through the delay, running
    /// backwards on the odd cycles of a yoyo, resting at the last
    /// cycle's end. Feed it to a custom shaping function or curve when
    /// an [`Ease`] is not enough. A `time` that is not a number reads
    /// as 0.
    #[must_use]
    pub fn fraction_at(&self, time: f32) -> f32 {
        let active = time - span(self.delay);
        if !exceeds(active, 0.0) {
            return 0.0;
        }
        let duration = span(self.duration);
        if duration <= 0.0 {
            return self.end_fraction();
        }
        let raw = active / duration;
        if let Some(total) = self.repeat.cycles()
            && raw >= count_to_f32(total)
        {
            return self.end_fraction();
        }
        let cycle = raw.floor();
        // An infinite `raw` (an endless span, infinitely late) has no
        // position within its cycle.
        let fraction = finite_or(raw - cycle, 0.0);
        if self.yoyo && cycle.rem_euclid(2.0) >= 1.0 {
            1.0 - fraction
        } else {
            fraction
        }
    }

    /// Eased progress `time` seconds after the span began: `0` through
    /// the delay, then each cycle's easing (reversed on odd cycles of a
    /// yoyo), resting at the last cycle's end value.
    #[must_use]
    pub fn progress_at(&self, time: f32) -> f32 {
        self.ease.apply(self.fraction_at(time))
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "cycle counts beyond f32's exact range only round a duration that is already astronomically long"
)]
fn count_to_f32(count: u32) -> f32 {
    count as f32
}

/// The clock of one tween or sequence: an exact count of the cycles
/// played and the seconds into the current one (or into the delay,
/// before it has run out).
///
/// Keeping the count as an integer and only the part of a cycle as a
/// number of seconds means the clock's resolution is the same in the
/// last cycle of a million-fold repeat, or after a week of an endless
/// one, as in the first second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Playhead {
    /// Whole cycles completed since the delay ran out (saturating).
    cycles: u64,
    /// Seconds into the delay while not `started`, then seconds into
    /// the current cycle: always below the delay or one cycle.
    within: f64,
    started: bool,
    finished: bool,
}

/// A count of cycles from a non-negative whole number of them held in
/// an `f64` (saturating; the cast is the saturating one).
fn whole_cycles(count: f64) -> u64 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a non-negative whole number; `as` saturates beyond u64"
    )]
    let whole = count as u64;
    whole
}

/// `seconds` split into whole cycles of `duration` and the seconds left
/// over, the remainder exact (it is a floating-point remainder).
fn split_cycles(seconds: f64, duration: f64) -> (u64, f64) {
    let rest = seconds.rem_euclid(duration);
    let rest = if rest.is_finite() { rest } else { 0.0 };
    (whole_cycles(((seconds - rest) / duration).round()), rest)
}

impl Playhead {
    /// Advances by `dt` under `timing` and reports what was crossed.
    fn advance(&mut self, timing: &Span, dt: f32) -> TweenEvents {
        let mut events = TweenEvents::default();
        let dt = step(dt);
        if self.finished || dt <= 0.0 {
            return events;
        }
        let delay = f64::from(span(timing.delay));
        let duration = f64::from(span(timing.duration));
        let mut time = self.within + f64::from(dt);
        if !self.started {
            if time < delay {
                self.within = time;
                return events;
            }
            self.started = true;
            events.started = true;
            time -= delay;
        }
        let total = timing.repeat.cycles().map(u64::from);
        if duration <= 0.0 {
            // Instant cycles: a finite number of them are all over at
            // once (and are not loops anyone saw); endless ones never
            // finish.
            self.within = 0.0;
            if let Some(total) = total {
                self.cycles = total;
                self.finished = true;
                events.finished = true;
            }
            return events;
        }
        let (crossed, rest) = split_cycles(time, duration);
        let before = self.cycles;
        let after = before.saturating_add(crossed);
        let report = |count: u64| u32::try_from(count).unwrap_or(u32::MAX).min(MAX_COUNT);
        self.cycles = after;
        self.within = rest;
        if let Some(total) = total {
            let last = total.saturating_sub(1);
            events.loops = report(after.min(last) - before.min(last));
            if after >= total {
                self.cycles = total;
                self.within = 0.0;
                self.finished = true;
                events.finished = true;
            }
        } else {
            events.loops = report(crossed);
        }
        events
    }

    /// Whether the current cycle runs backwards (odd cycles of a yoyo).
    fn reversed(self, timing: &Span) -> bool {
        timing.yoyo && self.cycles % 2 == 1
    }

    /// Un-eased position within the current cycle.
    fn fraction(self, timing: &Span) -> f32 {
        if self.finished {
            return timing.end_fraction();
        }
        if !self.started {
            return 0.0;
        }
        let duration = f64::from(span(timing.duration));
        if duration <= 0.0 {
            return timing.end_fraction();
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a fraction of one cycle, limited to [0, 1] on the way out"
        )]
        let fraction = unit((self.within / duration) as f32);
        if self.reversed(timing) {
            1.0 - fraction
        } else {
            fraction
        }
    }

    /// Seconds into the current cycle as played forwards — from the
    /// cycle's end on the backwards cycles of a yoyo. `None` before the
    /// start and once finished.
    fn local(self, timing: &Span) -> Option<f64> {
        if self.finished || !self.started {
            return None;
        }
        let duration = f64::from(span(timing.duration));
        Some(if self.reversed(timing) {
            (duration - self.within).max(0.0)
        } else {
            self.within
        })
    }

    /// Seconds played so far, delay included: exact up to `f32`
    /// rounding of the answer, and saturating at the largest `f32`. An
    /// endless span counts only the last two cycles (its period), so the
    /// answer stays small.
    fn elapsed(self, timing: &Span) -> f32 {
        let delay = f64::from(span(timing.delay));
        let duration = f64::from(span(timing.duration));
        let seconds = if self.started {
            #[allow(
                clippy::cast_precision_loss,
                reason = "a report: cycle counts beyond 2^53 round"
            )]
            let cycles = match timing.repeat {
                Repeat::Forever => (self.cycles % 2) as f64,
                Repeat::Times(_) => self.cycles as f64,
            };
            // No cycles of an endless length is no time, not NaN.
            let played = if cycles > 0.0 { cycles * duration } else { 0.0 };
            delay + played + self.within
        } else {
            self.within
        };
        saturate(seconds)
    }

    /// Jumps to `time` seconds from the beginning, silently.
    fn seek(&mut self, timing: &Span, time: f32) {
        let time = f64::from(step(time));
        let delay = f64::from(span(timing.delay));
        let duration = f64::from(span(timing.duration));
        *self = Self::default();
        self.started = time > 0.0 && time >= delay;
        if !self.started {
            self.within = time;
            return;
        }
        let total = timing.repeat.cycles().map(u64::from);
        if duration <= 0.0 {
            if let Some(total) = total {
                self.cycles = total;
                self.finished = true;
            }
            return;
        }
        let (crossed, rest) = split_cycles(time - delay, duration);
        match total {
            Some(total) if crossed >= total => {
                self.cycles = total;
                self.finished = true;
            }
            _ => {
                self.cycles = crossed;
                self.within = rest;
            }
        }
    }
}

/// A value moving from `from` to `to`.
///
/// ```
/// use renew_curve::{Ease, Tween};
/// let mut tween = Tween::new(0.0f32, 10.0, 2.0).with_ease(Ease::QuadOut);
/// let events = tween.update(1.0);
/// assert!(events.started && !events.finished);
/// assert!((tween.value() - 7.5).abs() < 1e-5);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween<T> {
    /// Value at the start of a forward cycle.
    pub from: T,
    /// Value at the end of a forward cycle.
    pub to: T,
    /// Length of one cycle, seconds.
    pub duration: f32,
    /// Shape of each cycle.
    pub ease: Ease,
    /// Wait before the first cycle, seconds.
    pub delay: f32,
    /// Extra cycles after the first.
    pub repeat: Repeat,
    /// Whether every other cycle runs backwards.
    pub yoyo: bool,
    head: Playhead,
}

impl<T: Animatable> Tween<T> {
    /// A linear tween from `from` to `to` over `duration` seconds.
    #[must_use]
    pub fn new(from: T, to: T, duration: f32) -> Self {
        Self {
            from,
            to,
            duration,
            ease: Ease::Linear,
            delay: 0.0,
            repeat: Repeat::Times(0),
            yoyo: false,
            head: Playhead::default(),
        }
    }

    /// The same tween with an easing.
    #[must_use]
    pub fn with_ease(mut self, ease: Ease) -> Self {
        self.ease = ease;
        self
    }

    /// The same tween with a delay before it starts.
    #[must_use]
    pub fn with_delay(mut self, delay: f32) -> Self {
        self.delay = delay;
        self
    }

    /// The same tween with extra cycles.
    #[must_use]
    pub fn with_repeat(mut self, repeat: Repeat) -> Self {
        self.repeat = repeat;
        self
    }

    /// The same tween, reversing every other cycle when `yoyo`.
    #[must_use]
    pub fn with_yoyo(mut self, yoyo: bool) -> Self {
        self.yoyo = yoyo;
        self
    }

    /// The timing of this tween without its values.
    #[must_use]
    pub fn span(&self) -> Span {
        Span {
            duration: self.duration,
            ease: self.ease,
            delay: self.delay,
            repeat: self.repeat,
            yoyo: self.yoyo,
        }
    }

    /// Advances by `dt` seconds and reports what happened. A tween of
    /// no length starts and finishes in its first update; before that
    /// update it still reads `from`.
    pub fn update(&mut self, dt: f32) -> TweenEvents {
        let timing = self.span();
        self.head.advance(&timing, dt)
    }

    /// Eased progress: 0 at `from`, 1 at `to`; may leave `[0, 1]` for
    /// overshooting easings.
    #[must_use]
    pub fn progress(&self) -> f32 {
        self.ease.apply(self.fraction())
    }

    /// The current value.
    #[must_use]
    pub fn value(&self) -> T {
        T::lerp(self.from, self.to, self.progress())
    }

    /// Un-eased position within the current cycle, `[0, 1]`.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        self.head.fraction(&self.span())
    }

    /// The current value shaped by `shape` instead of the tween's
    /// [`Ease`] — a keyframed curve, say: `tween.value_with(|t|
    /// curve.sample(t))`.
    #[must_use]
    pub fn value_with(&self, shape: impl FnOnce(f32) -> f32) -> T {
        T::lerp(self.from, self.to, shape(self.fraction()))
    }

    /// Whether the last cycle has ended — true from the update that
    /// reported `finished` on.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.head.finished
    }

    /// Seconds played so far, delay included. An endless tween wraps
    /// this every two cycles, and a finished one stops at its total
    /// length. (The tween's own clock is a whole number of cycles plus
    /// the seconds into the current one, so its resolution never
    /// degrades; this is only a report of it.)
    #[must_use]
    pub fn elapsed(&self) -> f32 {
        self.head.elapsed(&self.span())
    }

    /// Rewinds to the beginning (the delay runs again).
    pub fn reset(&mut self) {
        self.head = Playhead::default();
    }

    /// Jumps to `time` seconds from the beginning without reporting
    /// events.
    pub fn seek(&mut self, time: f32) {
        let timing = self.span();
        self.head.seek(&timing, time);
    }

    /// Delay plus every cycle, or `None` when it repeats forever.
    #[must_use]
    pub fn total_duration(&self) -> Option<f32> {
        self.span().total_duration()
    }

    /// Retargets from the current value: the tween restarts at where it
    /// is now and heads for `to` over `duration` seconds. The value is
    /// continuous across the change; the speed is not — it restarts
    /// from the beginning of the easing. Use a spring where the motion
    /// itself must carry over.
    pub fn retarget(&mut self, to: T, duration: f32) {
        self.from = self.value();
        self.to = to;
        self.duration = duration;
        self.delay = 0.0;
        self.reset();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Segment<T> {
    to: T,
    duration: f32,
    ease: Ease,
}

/// A typed chain of moves: the value travels through each segment in
/// turn, pausing where asked.
///
/// Build the chain, then play it. `then` and `wait` on a sequence that
/// has already run change the length of the cycle it is in — the value
/// may jump, and a finished sequence stays finished at its new end.
///
/// ```
/// use renew_curve::{Ease, Sequence};
/// let mut path = Sequence::new(0.0f32)
///     .then(1.0, 0.5, Ease::Linear)
///     .wait(0.5)
///     .then(3.0, 1.0, Ease::Linear);
/// path.update(1.5);
/// assert!((path.value() - 2.0).abs() < 1e-5);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Sequence<T> {
    start: T,
    segments: Vec<Segment<T>>,
    total: f32,
    repeat: Repeat,
    yoyo: bool,
    head: Playhead,
}

impl<T: Animatable> Sequence<T> {
    /// A sequence resting at `start`.
    #[must_use]
    pub fn new(start: T) -> Self {
        Self {
            start,
            segments: Vec::new(),
            total: 0.0,
            repeat: Repeat::Times(0),
            yoyo: false,
            head: Playhead::default(),
        }
    }

    fn last_value(&self) -> T {
        self.segments
            .last()
            .map_or(self.start, |segment| segment.to)
    }

    /// Adds a move from wherever the sequence ends to `to`. A duration
    /// that is not a number or is negative counts as zero.
    #[must_use]
    pub fn then(mut self, to: T, duration: f32, ease: Ease) -> Self {
        let duration = span(duration);
        self.segments.push(Segment { to, duration, ease });
        self.total += duration;
        self
    }

    /// Adds a pause holding the current end value.
    #[must_use]
    pub fn wait(self, duration: f32) -> Self {
        let hold = self.last_value();
        self.then(hold, duration, Ease::Linear)
    }

    /// The same sequence with extra cycles of the whole chain.
    #[must_use]
    pub fn with_repeat(mut self, repeat: Repeat) -> Self {
        self.repeat = repeat;
        self
    }

    /// The same sequence, playing the chain backwards every other
    /// cycle when `yoyo`.
    #[must_use]
    pub fn with_yoyo(mut self, yoyo: bool) -> Self {
        self.yoyo = yoyo;
        self
    }

    fn span(&self) -> Span {
        Span {
            duration: self.total,
            ease: Ease::Linear,
            delay: 0.0,
            repeat: self.repeat,
            yoyo: self.yoyo,
        }
    }

    /// Advances by `dt` seconds and reports what happened to the chain
    /// as a whole. A chain of no length starts and finishes in its
    /// first update.
    pub fn update(&mut self, dt: f32) -> TweenEvents {
        let timing = self.span();
        self.head.advance(&timing, dt)
    }

    /// The current value: the start until the first update, then
    /// wherever the chain has got to.
    #[must_use]
    pub fn value(&self) -> T {
        let timing = self.span();
        let mut local = match self.head.local(&timing) {
            Some(seconds) => seconds,
            None if self.head.finished && timing.end_fraction() > 0.5 => f64::INFINITY,
            None => return self.start,
        };
        // Walked by the seconds into the pass, not by a fraction of its
        // length: a chain that ends in an endless hold has an infinite
        // length, and plays the moves before the hold all the same.
        let mut from = self.start;
        for segment in &self.segments {
            let duration = f64::from(segment.duration);
            if local < duration {
                #[allow(clippy::cast_possible_truncation, reason = "a fraction of one segment")]
                let u = (local / duration) as f32;
                return T::lerp(from, segment.to, segment.ease.apply(u));
            }
            local -= duration;
            from = segment.to;
        }
        from
    }

    /// Length of one pass through the chain, seconds.
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.total
    }

    /// Whether the last cycle has ended — true from the update that
    /// reported `finished` on.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.head.finished
    }

    /// Rewinds to the beginning.
    pub fn reset(&mut self) {
        self.head = Playhead::default();
    }

    /// Jumps to `time` seconds from the beginning without reporting
    /// events.
    pub fn seek(&mut self, time: f32) {
        let timing = self.span();
        self.head.seek(&timing, time);
    }
}

/// Names a clip on a [`Timeline`]: its index in insertion order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClipId(pub u32);

/// Where a clip stands relative to the timeline's playhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipState {
    /// The playhead has not reached the clip (or is inside its delay).
    Pending,
    /// The clip is playing.
    Active,
    /// The clip has played every cycle.
    Done,
}

/// Something the playhead crossed during [`Timeline::update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineEvent {
    /// A clip's delay ran out and it began to move.
    ClipStarted(ClipId),
    /// A clip played its last cycle.
    ClipFinished(ClipId),
    /// A marker with this caller-chosen id was reached.
    Marker(u32),
    /// The label with this index (as returned when it was added) was
    /// reached.
    Label(usize),
    /// The timeline wrapped round; the payload counts wraps so far.
    Looped(u32),
    /// The timeline reached its end for the last time.
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Clip {
    start: f32,
    span: Span,
}

impl Clip {
    /// When the clip's delay runs out.
    fn begins(&self) -> f32 {
        self.start + span(self.span.delay)
    }

    /// When the clip stops occupying the timeline. An endless clip
    /// reserves its delay and one cycle.
    fn end(&self) -> f32 {
        self.start
            + self
                .span
                .total_duration()
                .unwrap_or(span(self.span.delay) + span(self.span.duration))
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Label {
    time: f32,
    name: String,
}

/// What a cue reports when the playhead reaches it. The order of the
/// variants is the order of cues that share an instant: clips that
/// were already running finish, then labels and markers, then clips
/// start — and a clip of no length finishes after its own start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CueKind {
    Finish,
    Label,
    Marker,
    Start,
    InstantFinish,
}

/// One entry of the timeline's cue list, sorted by time before playing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cue {
    time: f32,
    kind: CueKind,
    /// Clip index, label index or marker id, by kind.
    payload: u32,
    /// Reported during the current pass.
    fired: bool,
}

impl Cue {
    /// The order cues are reported in: by time, then kind, then
    /// payload.
    fn order(&self, other: &Cue) -> core::cmp::Ordering {
        self.time
            .total_cmp(&other.time)
            .then(self.kind.cmp(&other.kind))
            .then(self.payload.cmp(&other.payload))
    }

    fn event(&self) -> TimelineEvent {
        match self.kind {
            CueKind::Finish | CueKind::InstantFinish => {
                TimelineEvent::ClipFinished(ClipId(self.payload))
            }
            CueKind::Label => TimelineEvent::Label(self.payload as usize),
            CueKind::Marker => TimelineEvent::Marker(self.payload),
            CueKind::Start => TimelineEvent::ClipStarted(ClipId(self.payload)),
        }
    }
}

/// The most copies one [`Timeline::append_staggered`] call makes.
const MAX_STAGGER: u32 = 65_536;

/// The most passes one [`Timeline::update`] plays: a very short
/// repeating timeline given a very long frame drops the excess instead
/// of spinning.
const MAX_PASSES: u32 = 1024;

/// Clips arranged in time: sequences, parallel groups, arbitrary
/// placement, with labels to place things by name and markers that
/// fire events.
///
/// The timeline owns timing only. Each clip yields an eased progress
/// (or, through [`Timeline::sample`], a value between two the caller
/// supplies), so one timeline can drive positions, colours, volumes
/// and anything else without knowing about them.
///
/// Every cue — a clip starting or finishing, a label, a marker — is
/// reported exactly once per pass, in the order it happens. Seeking
/// re-arms the cues at and after the new playhead, so a clip that
/// starts exactly where the playhead lands still reports its start.
/// Adding something that reaches past the end of a finished timeline
/// wakes it: the next update plays what was added (and reports
/// `Finished` again at the new end). A label, marker or clip of no
/// length placed exactly at the end of a finished timeline does not
/// wake it; it is reported when play next passes that point.
///
/// ```
/// use renew_curve::{Ease, Span, Timeline, TimelineEvent};
/// let mut timeline = Timeline::new();
/// let fade = timeline.append(Span::new(1.0));
/// let slide = timeline.join(Span::new(2.0).with_ease(Ease::CubicOut)); // with the fade
/// let pop = timeline.append(Span::new(0.5));                           // after both
/// let mut finished = false;
/// timeline.update(2.25, |event| finished |= event == TimelineEvent::ClipFinished(slide));
/// assert!(finished);
/// assert_eq!(timeline.progress(fade), 1.0);
/// assert_eq!(timeline.progress(pop), 0.5);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Timeline {
    clips: Vec<Clip>,
    labels: Vec<Label>,
    /// Every cue; sorted by [`Cue::order`] unless `unsorted`.
    cues: Vec<Cue>,
    /// Cues were added out of order since the last sort. Sorting once
    /// before playing keeps building a timeline linear in its size.
    unsorted: bool,
    end: f32,
    previous_start: f32,
    time: f32,
    /// Playback rate: 1 is real time, 0 pauses. Negative values and
    /// values that are not finite act as zero.
    pub speed: f32,
    /// Extra passes over the whole timeline.
    pub repeat: Repeat,
    loops: u32,
    finished: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    /// An empty timeline at time zero.
    #[must_use]
    pub fn new() -> Self {
        Self {
            clips: Vec::new(),
            labels: Vec::new(),
            cues: Vec::new(),
            unsorted: false,
            end: 0.0,
            previous_start: 0.0,
            time: 0.0,
            speed: 1.0,
            repeat: Repeat::Times(0),
            loops: 0,
            finished: false,
        }
    }

    /// A place on the timeline made safe: not-a-number and negative
    /// times read as zero.
    fn place(at: f32) -> f32 {
        span(at)
    }

    /// Files a cue. One whose time the playhead has already passed
    /// counts as reported for this pass; one at or after the playhead
    /// will be reported, and one strictly ahead of it wakes a finished
    /// timeline.
    fn add_cue(&mut self, time: f32, kind: CueKind, payload: u32) {
        let cue = Cue {
            time,
            kind,
            payload,
            fired: time < self.time,
        };
        if self.cues.last().is_some_and(|last| cue.order(last).is_lt()) {
            self.unsorted = true;
        }
        self.cues.push(cue);
        if time > self.time {
            self.finished = false;
        }
    }

    /// Puts the cue list in playing order after out-of-order additions.
    fn sort_cues(&mut self) {
        if self.unsorted {
            self.cues.sort_unstable_by(Cue::order);
            self.unsorted = false;
        }
    }

    /// Stretches the timeline to reach `time`.
    fn reach(&mut self, time: f32) {
        if time > self.end {
            self.end = time;
            self.finished = false;
        }
    }

    fn push(&mut self, start: f32, span: Span) -> ClipId {
        let start = Self::place(start);
        let clip = Clip { start, span };
        let index = u32::try_from(self.clips.len()).unwrap_or(u32::MAX);
        self.clips.push(clip);
        self.previous_start = start;
        let begins = clip.begins();
        self.add_cue(begins, CueKind::Start, index);
        if let Some(total) = span.total_duration() {
            let ends = start + total;
            let kind = if ends > begins {
                CueKind::Finish
            } else {
                CueKind::InstantFinish
            };
            self.add_cue(ends, kind, index);
        }
        self.reach(clip.end());
        ClipId(index)
    }

    /// Adds a clip after everything added so far — a sequence step.
    pub fn append(&mut self, span: Span) -> ClipId {
        self.push(self.end, span)
    }

    /// Adds a clip starting together with the previously added clip —
    /// a parallel group member. On an empty timeline it starts at zero.
    pub fn join(&mut self, span: Span) -> ClipId {
        self.push(self.previous_start, span)
    }

    /// Adds a clip starting at an absolute time.
    pub fn insert(&mut self, at: f32, span: Span) -> ClipId {
        self.push(at, span)
    }

    /// Adds `count` copies of `each` after everything added so far,
    /// each starting `stagger` seconds after the one before — a row of
    /// items animating in one after another. Returns the first clip's
    /// id; the rest follow it consecutively. The next `append` starts
    /// after the last copy ends. At most 65 536 copies are made per
    /// call, whatever `count` says.
    pub fn append_staggered(&mut self, count: u32, each: Span, stagger: f32) -> ClipId {
        let start = self.end;
        let stagger = span(stagger);
        let first = clip_id(self.clips.len());
        for index in 0..count.min(MAX_STAGGER) {
            self.push(start + stagger * count_to_f32(index), each);
        }
        first
    }

    /// Extends the timeline by an empty interval.
    pub fn append_interval(&mut self, seconds: f32) {
        let end = self.end + span(seconds);
        self.reach(end);
        self.previous_start = self.end;
    }

    /// Adds a marker at the current end; reaching it fires
    /// [`TimelineEvent::Marker`] with `id`.
    pub fn append_marker(&mut self, id: u32) {
        self.add_cue(self.end, CueKind::Marker, id);
    }

    /// Adds a marker at an absolute time.
    pub fn insert_marker(&mut self, at: f32, id: u32) {
        let at = Self::place(at);
        self.add_cue(at, CueKind::Marker, id);
        self.reach(at);
    }

    /// Names the current end of the timeline. Returns the label's
    /// index, which [`TimelineEvent::Label`] reports.
    pub fn add_label(&mut self, name: &str) -> usize {
        self.insert_label(self.end, name)
    }

    /// Names an absolute time. A name used twice refers to its first
    /// use when looked up.
    pub fn insert_label(&mut self, at: f32, name: &str) -> usize {
        let at = Self::place(at);
        let index = self.labels.len();
        self.labels.push(Label {
            time: at,
            name: name.to_owned(),
        });
        self.add_cue(at, CueKind::Label, u32::try_from(index).unwrap_or(u32::MAX));
        self.reach(at);
        index
    }

    /// The time a label names.
    #[must_use]
    pub fn label_time(&self, name: &str) -> Option<f32> {
        self.labels
            .iter()
            .find(|label| label.name == name)
            .map(|label| label.time)
    }

    /// Adds a clip `offset` seconds after a label; `None` when the
    /// label does not exist.
    pub fn insert_at_label(&mut self, label: &str, offset: f32, span: Span) -> Option<ClipId> {
        let time = self.label_time(label)?;
        Some(self.push(time + offset, span))
    }

    /// Appends a whole other timeline after everything added so far —
    /// a nested sequence. Its clips keep their order; the returned
    /// number is added to one of its [`ClipId`]s to name the same clip
    /// here.
    pub fn append_timeline(&mut self, other: &Timeline) -> u32 {
        let offset = u32::try_from(self.clips.len()).unwrap_or(u32::MAX);
        let base = self.end;
        for clip in &other.clips {
            self.push(base + clip.start, clip.span);
        }
        for cue in &other.cues {
            if cue.kind == CueKind::Marker {
                self.add_cue(base + cue.time, CueKind::Marker, cue.payload);
            }
        }
        for label in &other.labels {
            self.insert_label(base + label.time, &label.name);
        }
        self.reach(base + other.end);
        self.previous_start = base;
        offset
    }

    /// Advances by `dt` seconds (scaled by [`Timeline::speed`]) and
    /// reports everything the playhead reached, in the order it
    /// happened. Cues at the same instant come as finishes of clips
    /// that were running, then labels, markers and clip starts, so a
    /// sequence reads "A finished, B started"; a clip of no length
    /// reports its start, then its finish.
    ///
    /// The work is proportional to the number of cues reported, not to
    /// the size of the timeline. At most 1024 passes of a repeating
    /// timeline are played in one call.
    pub fn update(&mut self, dt: f32, mut on_event: impl FnMut(TimelineEvent)) {
        if self.finished {
            return;
        }
        self.sort_cues();
        let mut remaining = step(dt) * step(self.speed);
        for _ in 0..MAX_PASSES {
            let from = self.time;
            let to = (from + remaining).min(self.end);
            let mut index = self.cues.partition_point(|cue| cue.time < from);
            while let Some(cue) = self.cues.get_mut(index) {
                if cue.time > to {
                    break;
                }
                if !cue.fired {
                    cue.fired = true;
                    on_event(cue.event());
                }
                index += 1;
            }
            remaining -= to - from;
            self.time = to;
            if to < self.end {
                break;
            }
            let more = match self.repeat {
                Repeat::Forever => true,
                Repeat::Times(extra) => self.loops < extra,
            };
            if !more {
                self.finished = true;
                on_event(TimelineEvent::Finished);
                break;
            }
            if self.end <= 0.0 {
                // Nothing to loop over.
                break;
            }
            self.loops = self.loops.saturating_add(1);
            self.rearm(0.0);
            on_event(TimelineEvent::Looped(self.loops));
            if !exceeds(remaining, 0.0) {
                break;
            }
        }
    }

    /// Advances by `dt` seconds, discarding events.
    pub fn advance(&mut self, dt: f32) {
        self.update(dt, |_| {});
    }

    /// Puts the playhead at `time`: cues before it count as reported,
    /// cues at or after it are waiting.
    fn rearm(&mut self, time: f32) {
        self.time = time;
        for cue in &mut self.cues {
            cue.fired = cue.time < time;
        }
    }

    /// Moves the playhead to `time` without firing events. Cues at
    /// exactly `time` — a clip that starts there — are reported by the
    /// next update.
    pub fn seek(&mut self, time: f32) {
        self.rearm(Self::place(time).min(self.end));
        self.finished = false;
    }

    /// Moves the playhead to a label; `false` when it does not exist.
    pub fn seek_label(&mut self, name: &str) -> bool {
        match self.label_time(name) {
            Some(time) => {
                self.seek(time);
                true
            }
            None => false,
        }
    }

    /// Rewinds to the start and forgets completed loops.
    pub fn restart(&mut self) {
        self.seek(0.0);
        self.loops = 0;
    }

    fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.get(id.0 as usize)
    }

    /// Eased progress of a clip at the playhead: 0 before it starts,
    /// its final value after it ends. An unknown clip reads as 0.
    #[must_use]
    pub fn progress(&self, clip: ClipId) -> f32 {
        self.clip(clip)
            .map_or(0.0, |c| c.span.progress_at(self.time - c.start))
    }

    /// Whether a clip is waiting, playing or done. An unknown clip is
    /// `Pending`.
    #[must_use]
    pub fn state(&self, clip: ClipId) -> ClipState {
        let Some(c) = self.clip(clip) else {
            return ClipState::Pending;
        };
        let local = self.time - c.start;
        if local < span(c.span.delay) {
            ClipState::Pending
        } else if c.span.is_finished_at(local) {
            ClipState::Done
        } else {
            ClipState::Active
        }
    }

    /// The value a clip gives between `from` and `to` at the playhead.
    #[must_use]
    pub fn sample<T: Animatable>(&self, clip: ClipId, from: T, to: T) -> T {
        T::lerp(from, to, self.progress(clip))
    }

    /// The playhead, seconds from the start of the current pass.
    #[must_use]
    pub fn time(&self) -> f32 {
        self.time
    }

    /// Length of one pass, seconds.
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.end
    }

    /// How many clips have been added.
    #[must_use]
    pub fn clip_count(&self) -> usize {
        self.clips.len()
    }

    /// Whether the last pass has ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

fn clip_id(index: usize) -> ClipId {
    ClipId(u32::try_from(index).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn a_tween_waits_plays_repeats_and_finishes() {
        let mut tween = Tween::new(0.0f32, 10.0, 1.0)
            .with_delay(0.5)
            .with_repeat(Repeat::Times(1))
            .with_yoyo(true);
        assert_eq!(tween.total_duration(), Some(2.5));
        let events = tween.update(0.25);
        assert!(!events.any());
        assert!(close(tween.value(), 0.0));
        let events = tween.update(0.75);
        assert!(events.started && events.loops == 0 && !events.finished);
        assert!(close(tween.value(), 5.0));
        let events = tween.update(1.0);
        assert_eq!(events.loops, 1);
        assert!(close(tween.value(), 5.0), "yoyo leg: {}", tween.value());
        let events = tween.update(5.0);
        assert!(events.finished && events.loops == 0);
        assert!(tween.is_finished());
        assert!(close(tween.value(), 0.0), "a yoyo ends where it began");
        assert!(!tween.update(1.0).any(), "nothing more happens");
    }

    #[test]
    fn a_tween_can_be_shaped_by_any_function_and_clips_can_be_staggered() {
        let mut tween = Tween::new(0.0f32, 10.0, 2.0).with_ease(Ease::QuadIn);
        tween.update(1.0);
        assert!(close(tween.fraction(), 0.5));
        assert!(close(tween.value(), 2.5));
        assert!(close(tween.value_with(|t| t * t * t), 1.25));

        let mut timeline = Timeline::new();
        let first = timeline.append_staggered(4, Span::new(1.0), 0.25);
        assert!(close(timeline.duration(), 1.75));
        timeline.advance(0.5);
        assert!(close(timeline.progress(first), 0.5));
        assert!(close(timeline.progress(ClipId(first.0 + 1)), 0.25));
        assert_eq!(timeline.state(ClipId(first.0 + 3)), ClipState::Pending);
        let after = timeline.append(Span::new(1.0));
        timeline.seek(2.0);
        assert!(close(timeline.progress(after), 0.25));
    }

    #[test]
    fn a_forever_tween_counts_every_loop_it_crosses() {
        let mut tween = Tween::new(0.0f32, 1.0, 0.5).with_repeat(Repeat::Forever);
        let events = tween.update(1.75);
        assert_eq!(events.loops, 3);
        assert!(!events.finished && !tween.is_finished());
        assert!(close(tween.value(), 0.5));
    }

    #[test]
    fn a_sequence_walks_its_segments() {
        let mut path = Sequence::new(0.0f32)
            .then(2.0, 1.0, Ease::Linear)
            .wait(1.0)
            .then(-2.0, 2.0, Ease::Linear);
        assert!(close(path.duration(), 4.0));
        path.update(0.5);
        assert!(close(path.value(), 1.0));
        path.update(1.0);
        assert!(close(path.value(), 2.0));
        path.update(1.5);
        assert!(close(path.value(), 0.0));
        assert!(path.update(5.0).finished);
        assert!(close(path.value(), -2.0));
    }

    #[test]
    fn a_timeline_orders_sequence_parallel_and_labelled_clips() {
        let mut timeline = Timeline::new();
        let a = timeline.append(Span::new(1.0));
        let b = timeline.join(Span::new(2.0));
        timeline.add_label("after");
        timeline.append_marker(7);
        let c = timeline.append(Span::new(1.0).with_delay(0.5));
        let d = timeline
            .insert_at_label("after", 0.25, Span::new(0.5))
            .unwrap();
        assert!(close(timeline.duration(), 3.5));
        assert_eq!(timeline.label_time("after"), Some(2.0));

        let mut events = Vec::new();
        timeline.update(0.5, |event| events.push(event));
        assert_eq!(
            events,
            vec![TimelineEvent::ClipStarted(a), TimelineEvent::ClipStarted(b)]
        );
        {
            // One long update reports everything in the order it
            // happened.
            let mut replay = timeline.clone();
            replay.seek(0.0);
            let mut all = Vec::new();
            replay.update(10.0, |event| all.push(event));
            assert_eq!(
                all,
                vec![
                    TimelineEvent::ClipStarted(a),
                    TimelineEvent::ClipStarted(b),
                    TimelineEvent::ClipFinished(a),
                    TimelineEvent::ClipFinished(b),
                    TimelineEvent::Label(0),
                    TimelineEvent::Marker(7),
                    TimelineEvent::ClipStarted(d),
                    TimelineEvent::ClipStarted(c),
                    TimelineEvent::ClipFinished(d),
                    TimelineEvent::ClipFinished(c),
                    TimelineEvent::Finished,
                ]
            );
        }
        assert!(close(timeline.progress(a), 0.5));
        assert!(close(timeline.progress(b), 0.25));
        assert_eq!(timeline.state(c), ClipState::Pending);

        events.clear();
        timeline.update(2.0, |event| events.push(event));
        assert!(events.contains(&TimelineEvent::Label(0)));
        assert!(events.contains(&TimelineEvent::Marker(7)));
        assert!(events.contains(&TimelineEvent::ClipFinished(a)));
        assert!(events.contains(&TimelineEvent::ClipFinished(b)));
        assert!(events.contains(&TimelineEvent::ClipStarted(c)));
        assert!(events.contains(&TimelineEvent::ClipStarted(d)));
        assert_eq!(timeline.state(a), ClipState::Done);
        assert_eq!(timeline.state(d), ClipState::Active);
        assert!(close(timeline.sample(d, 10.0f32, 20.0), 15.0));

        events.clear();
        timeline.update(10.0, |event| events.push(event));
        assert_eq!(events.last(), Some(&TimelineEvent::Finished));
        assert!(timeline.is_finished());
        assert!(timeline.seek_label("after"));
        assert!(close(timeline.time(), 2.0));
    }

    #[test]
    fn a_nested_timeline_keeps_its_clips_labels_and_markers() {
        let mut inner = Timeline::new();
        let first = inner.append(Span::new(1.0));
        inner.add_label("mid");
        inner.append_marker(3);
        let second = inner.append(Span::new(2.0));
        let mut outer = Timeline::new();
        outer.append(Span::new(0.5));
        let offset = outer.append_timeline(&inner);
        let after = outer.append(Span::new(1.0));
        assert!(close(outer.duration(), 4.5));
        assert_eq!(outer.label_time("mid"), Some(1.5));
        assert_eq!(outer.clip_count(), 4);
        let mut marker_at = None;
        for step in 0..45u8 {
            outer.update(0.1, |event| {
                if event == TimelineEvent::Marker(3) {
                    marker_at = Some(step);
                }
            });
        }
        assert!(matches!(marker_at, Some(14 | 15)), "{marker_at:?}");
        outer.seek(1.0);
        assert!(close(outer.progress(ClipId(offset + first.0)), 0.5));
        assert_eq!(outer.state(ClipId(offset + second.0)), ClipState::Pending);
        outer.seek(4.0);
        assert!(close(outer.progress(after), 0.5));
        outer.restart();
        assert!(close(outer.time(), 0.0) && !outer.is_finished());
    }

    #[test]
    fn a_repeating_timeline_loops_and_refires() {
        let mut timeline = Timeline::new();
        let clip = timeline.append(Span::new(1.0));
        timeline.repeat = Repeat::Times(1);
        let mut starts = 0;
        let mut loops = 0;
        let mut finished = 0;
        for _ in 0..30 {
            timeline.update(0.1, |event| match event {
                TimelineEvent::ClipStarted(id) if id == clip => starts += 1,
                TimelineEvent::Looped(_) => loops += 1,
                TimelineEvent::Finished => finished += 1,
                _ => {}
            });
        }
        assert_eq!((starts, loops, finished), (2, 1, 1));
    }

    /// M1: a tween of no length reports that it finished.
    #[test]
    fn an_instant_tween_reports_started_and_finished_in_its_first_update() {
        let mut tween = Tween::new(0.0f32, 1.0, 0.0);
        assert!(!tween.is_finished() && close(tween.value(), 0.0));
        let first = tween.update(0.016);
        assert!(first.started && first.finished && first.loops == 0);
        assert!(tween.is_finished() && close(tween.value(), 1.0));
        for _ in 0..9 {
            assert!(!tween.update(0.016).any(), "reported exactly once");
        }
        // The same for a chain of no length, and for an empty one.
        for mut chain in [
            Sequence::new(2.0f32).then(5.0, 0.0, Ease::Linear).wait(0.0),
            Sequence::new(2.0f32),
        ] {
            let end = if chain.duration() > 0.0 || chain.segments.is_empty() {
                2.0
            } else {
                5.0
            };
            assert!(close(chain.value(), 2.0) && !chain.is_finished());
            let first = chain.update(0.016);
            assert!(first.started && first.finished);
            assert!(close(chain.value(), end) && !chain.update(0.016).any());
        }
        // A zero duration from data (not a number) behaves the same,
        // and a delay still delays.
        let mut delayed = Tween::new(0.0f32, 1.0, f32::NAN).with_delay(0.1);
        assert!(!delayed.update(0.05).any());
        let event = delayed.update(0.06);
        assert!(event.started && event.finished && close(delayed.value(), 1.0));
        // Repeats of nothing are still nothing: one finish, no loops.
        let mut repeated = Tween::new(0.0f32, 1.0, 0.0)
            .with_repeat(Repeat::Times(3))
            .with_yoyo(true);
        assert!(repeated.update(1.0).finished && close(repeated.value(), 0.0));
    }

    /// M2: an endless tween keeps its pace however long it has run.
    #[test]
    fn an_endless_tween_runs_at_the_same_pace_after_days() {
        for yoyo in [false, true] {
            let mut fresh = Tween::new(0.0f32, 1.0, 1.0)
                .with_repeat(Repeat::Forever)
                .with_yoyo(yoyo);
            let mut old = fresh;
            // Three days in, by seeking and by living through it in
            // big steps.
            old.seek(72.0 * 3600.0 + 0.25);
            fresh.seek(0.25);
            let mut lived = fresh;
            let mut loops = 0u64;
            for _ in 0..(72 * 60) {
                loops += u64::from(lived.update(60.0).loops);
            }
            assert_eq!(loops, 72 * 3600);
            assert!(
                old.elapsed() < 2.5 && lived.elapsed() < 2.5,
                "{}",
                old.elapsed()
            );
            for _ in 0..144 {
                let before = old.value();
                let events = (
                    fresh.update(1.0 / 144.0),
                    old.update(1.0 / 144.0),
                    lived.update(1.0 / 144.0),
                );
                assert_eq!(events.0, events.1);
                assert!(
                    close(fresh.value(), old.value()),
                    "{} {}",
                    fresh.value(),
                    old.value()
                );
                assert!((fresh.value() - lived.value()).abs() < 2e-3);
                assert!((old.value() - before).abs() > 1e-4, "it must keep moving");
            }
        }
        // A finished tween stops counting altogether.
        let mut done = Tween::new(0.0f32, 1.0, 1.0);
        for _ in 0..1000 {
            done.update(1.0e6);
        }
        assert!(close(done.elapsed(), 1.0));
    }

    /// M2 / N5: a long *finite* repeat keeps its pace to the last
    /// cycle — sought there, or lived through in long steps.
    #[test]
    fn a_long_finite_repeat_keeps_its_pace_to_the_last_cycle() {
        for (repeat, hours) in [
            (Repeat::Times(1_000_000), 24u16),
            (Repeat::Times(u32::MAX), 72),
        ] {
            for yoyo in [false, true] {
                let mut fresh = Tween::new(0.0f32, 1.0, 1.0)
                    .with_repeat(repeat)
                    .with_yoyo(yoyo);
                let mut old = fresh;
                old.seek(f32::from(hours) * 3600.0 + 0.25);
                fresh.seek(0.25);
                // Three hours lived through in one-second steps.
                let mut lived = fresh;
                let mut loops = 0u32;
                for _ in 0..(3 * 3600) {
                    loops += lived.update(1.0).loops;
                }
                assert_eq!(loops, 3 * 3600, "{repeat:?}");
                for _ in 0..144 {
                    let before = (fresh.value(), old.value(), lived.value());
                    fresh.update(1.0 / 144.0);
                    old.update(1.0 / 144.0);
                    lived.update(1.0 / 144.0);
                    let pace = fresh.value() - before.0;
                    assert!(pace.abs() > 1e-4 || fresh.update(0.0) == TweenEvents::default());
                    for (who, now, then) in [
                        ("sought", old.value(), before.1),
                        ("lived", lived.value(), before.2),
                    ] {
                        assert!(
                            ((now - then) - pace).abs() < 1e-4,
                            "{repeat:?} yoyo {yoyo} {who}: moved {} against {pace}",
                            now - then
                        );
                    }
                }
                assert!(!old.is_finished() && !lived.is_finished());
            }
        }
        // The last cycle still ends, and reports it once.
        let mut short = Tween::new(0.0f32, 1.0, 0.5).with_repeat(Repeat::Times(2));
        let mut finished = 0;
        let mut loops = 0;
        for _ in 0..200 {
            let events = short.update(0.01);
            loops += events.loops;
            finished += u32::from(events.finished);
        }
        assert_eq!((loops, finished), (2, 1));
        assert!(close(short.value(), 1.0) && close(short.elapsed(), 1.5));
    }

    /// N2: a chain that ends by holding forever still plays the moves
    /// before the hold.
    #[test]
    fn a_sequence_ending_in_an_endless_hold_plays_up_to_it() {
        let mut once = Sequence::new(0.0f32)
            .then(10.0, 1.0, Ease::Linear)
            .wait(f32::INFINITY);
        once.update(0.5);
        assert!(close(once.value(), 5.0), "{}", once.value());
        once.update(5.0);
        assert!(close(once.value(), 10.0), "{}", once.value());
        assert!(!once.is_finished());
        // An endless step in the middle holds there for good.
        let mut stuck = Sequence::new(0.0f32)
            .then(2.0, 1.0, Ease::Linear)
            .wait(f32::INFINITY)
            .then(7.0, 1.0, Ease::Linear);
        stuck.update(1.0e6);
        assert!(close(stuck.value(), 2.0), "{}", stuck.value());
        // And one at the start never leaves the start.
        let mut first = Sequence::new(3.0f32)
            .wait(f32::INFINITY)
            .then(7.0, 1.0, Ease::Linear);
        first.update(50.0);
        assert!(close(first.value(), 3.0));
    }

    /// N8: a label or marker added at the end of a finished timeline
    /// does not make it report `Finished` again; a cue added ahead of
    /// the playhead still wakes it, and overlapping clips still report
    /// in time order however they were added.
    #[test]
    fn late_cues_wake_a_finished_timeline_only_when_there_is_more_to_play() {
        let mut timeline = Timeline::new();
        timeline.append(Span::new(1.0));
        let mut finished = 0;
        timeline.update(2.0, |event| {
            finished += u32::from(event == TimelineEvent::Finished);
        });
        timeline.add_label("end");
        timeline.append_marker(9);
        let mut events = Vec::new();
        timeline.update(1.0, |event| events.push(event));
        assert!(!events.contains(&TimelineEvent::Finished), "{events:?}");
        assert_eq!(finished, 1);
        assert!(timeline.is_finished());
        // Something ahead of the playhead does wake it, and the label
        // and marker at the old end are reported on the way.
        timeline.insert_marker(1.5, 4);
        events.clear();
        timeline.update(1.0, |event| events.push(event));
        assert_eq!(
            events,
            vec![
                TimelineEvent::Label(0),
                TimelineEvent::Marker(9),
                TimelineEvent::Marker(4),
                TimelineEvent::Finished
            ]
        );
        // Overlapping clips added out of time order still report in
        // time order.
        let mut overlapping = Timeline::new();
        for index in 0..2000u16 {
            overlapping.insert(f32::from(1999 - index) * 0.001, Span::new(1.0));
        }
        let mut last = -1.0f32;
        let mut count = 0;
        let times: Vec<f32> = (0..2000u16).map(|i| f32::from(1999 - i) * 0.001).collect();
        overlapping.update(10.0, |event| {
            count += 1;
            if let TimelineEvent::ClipStarted(ClipId(index)) = event {
                let at = times[index as usize];
                assert!(at >= last, "{at} after {last}");
                last = at;
            }
        });
        assert_eq!(count, 4001);
    }

    /// m2: seeking, instant clips, long skips and late additions.
    #[test]
    fn timeline_cues_fire_once_each_in_order_whatever_the_playhead_does() {
        let collect = |timeline: &mut Timeline, dt: f32| {
            let mut events = Vec::new();
            timeline.update(dt, |event| events.push(event));
            events
        };
        // A clip that starts exactly where a seek lands still starts.
        let mut timeline = Timeline::new();
        let intro = timeline.append(Span::new(1.0));
        timeline.add_label("mid");
        let main = timeline.append(Span::new(1.0));
        assert!(timeline.seek_label("mid"));
        assert_eq!(
            collect(&mut timeline, 0.25),
            vec![
                TimelineEvent::ClipFinished(intro),
                TimelineEvent::Label(0),
                TimelineEvent::ClipStarted(main)
            ]
        );
        assert!(collect(&mut timeline, 0.25).is_empty(), "and only once");
        // A clip of no length starts, then finishes.
        let mut timeline = Timeline::new();
        timeline.append(Span::new(1.0));
        let instant = timeline.append(Span::new(0.0));
        let events = collect(&mut timeline, 5.0);
        let started = events
            .iter()
            .position(|e| *e == TimelineEvent::ClipStarted(instant));
        let finished = events
            .iter()
            .position(|e| *e == TimelineEvent::ClipFinished(instant));
        assert!(started.is_some() && started < finished, "{events:?}");
        // Adding to a finished timeline wakes it.
        assert!(timeline.is_finished());
        let late = timeline.append(Span::new(1.0));
        assert!(!timeline.is_finished());
        assert_eq!(
            collect(&mut timeline, 0.5),
            vec![TimelineEvent::ClipStarted(late)]
        );
        assert_eq!(
            collect(&mut timeline, 5.0),
            vec![TimelineEvent::ClipFinished(late), TimelineEvent::Finished]
        );
        // Skipping a long timeline in one update: every cue once, in
        // time order, and quickly.
        let mut long = Timeline::new();
        for _ in 0..20_000 {
            long.append(Span::new(0.01));
        }
        let mut count = 0u32;
        let mut last_clip = 0u32;
        long.update(1.0e6, |event| {
            count += 1;
            if let TimelineEvent::ClipStarted(ClipId(index)) = event {
                assert!(index >= last_clip, "starts in order");
                last_clip = index;
            }
        });
        assert_eq!(count, 40_001);
    }

    /// m14: a count from configuration is capped, not trusted.
    #[test]
    fn a_stagger_count_is_capped() {
        let mut timeline = Timeline::new();
        timeline.append_staggered(u32::MAX, Span::new(1.0), 0.0);
        assert_eq!(timeline.clip_count(), 65_536);
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_a_tween() {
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
            // A bad time step leaves a healthy tween exactly as it was.
            let mut healthy = Tween::new(0.0f32, 10.0, 2.0)
                .with_yoyo(true)
                .with_repeat(Repeat::Forever);
            healthy.update(0.5);
            let before = healthy.value();
            if !(dt.is_finite() && dt > 0.0) {
                assert!(!healthy.update(dt).any());
                assert!(close(healthy.value(), before), "dt {dt}");
            }
            healthy.update(dt);
            assert!(healthy.update(0.25).loops <= 1_000_000 && healthy.value().is_finite());
            let mut chain = Sequence::new(0.0f32)
                .then(1.0, 1.0, Ease::BackOut)
                .wait(0.5);
            chain.update(dt);
            chain.update(0.1);
            assert!(chain.value().is_finite());
            for x in bad {
                let mut tween = Tween::new(0.0f32, 1.0, dt)
                    .with_delay(x)
                    .with_repeat(Repeat::Times(u32::MAX))
                    .with_yoyo(true);
                let events = tween.update(dt);
                assert!(events.loops <= 1_000_000);
                tween.update(x);
                tween.seek(x);
                tween.retarget(2.0, x);
                assert!(
                    tween.value().is_finite() && tween.progress().is_finite(),
                    "{dt} {x}"
                );
                let mut forever = Tween::new(0.0f32, 1.0, x).with_repeat(Repeat::Forever);
                assert!(forever.update(dt).loops <= 1_000_000);
                assert!(forever.value_with(|t| t).is_finite() && forever.elapsed().is_finite());
                let mut chain = Sequence::new(0.0f32)
                    .then(1.0, dt, Ease::BackOut)
                    .wait(x)
                    .with_repeat(Repeat::Forever)
                    .with_yoyo(true);
                chain.update(dt);
                chain.seek(x);
                chain.update(0.1);
                assert!(chain.value().is_finite(), "{dt} {x}");

                let mut timeline = Timeline::new();
                let clip = timeline.append(Span::new(x).with_delay(dt));
                timeline.join(Span::new(dt).with_repeat(Repeat::Forever));
                timeline.insert(x, Span::new(1.0));
                timeline.insert_marker(dt, 1);
                timeline.insert_label(x, "label");
                timeline.append_interval(dt);
                timeline.append_staggered(3, Span::new(dt), x);
                let _ = timeline.insert_at_label("label", dt, Span::new(x));
                timeline.repeat = Repeat::Forever;
                timeline.speed = x;
                let mut events = 0u32;
                timeline.update(dt, |_| events += 1);
                timeline.speed = 1.0;
                timeline.update(1.0, |_| events += 1);
                timeline.seek(x);
                timeline.update(dt, |_| events += 1);
                assert!(events < 100_000);
                assert!(timeline.progress(clip).is_finite());
                let _ = (timeline.state(clip), timeline.sample(clip, 0.0f32, 1.0));
                let span = Span::new(x).with_delay(dt).with_repeat(Repeat::Times(7));
                let _ = (
                    span.total_duration(),
                    span.cycles_completed(x),
                    span.is_finished_at(dt),
                );
                assert!((0.0..=1.0).contains(&span.fraction_at(x)), "{x} {dt}");
            }
        }
    }

    #[test]
    fn span_builders_set_their_field_and_yoyo_runs_odd_cycles_backwards() {
        let span = Span::new(2.0)
            .with_ease(Ease::QuadIn)
            .with_repeat(Repeat::Times(1))
            .with_yoyo(true);
        assert_eq!(span.ease, Ease::QuadIn);
        assert!(span.yoyo);
        assert_eq!(Repeat::default(), Repeat::Times(0));
        // First cycle forwards, second back: at 3 s it is a quarter
        // of the way back from the end.
        assert!((span.fraction_at(0.5) - 0.25).abs() < 1e-6);
        assert!((span.fraction_at(3.0) - 0.5).abs() < 1e-6);
        assert!((span.fraction_at(3.5) - 0.25).abs() < 1e-6);
        // Two cycles of a yoyo end where they began.
        assert_eq!(span.fraction_at(10.0), 0.0);
    }

    #[test]
    fn a_span_of_no_length_rests_at_its_end_once_its_delay_is_over() {
        let span = Span::new(0.0).with_delay(1.0);
        assert_eq!(span.fraction_at(0.5), 0.0);
        assert_eq!(span.fraction_at(1.5), 1.0);
    }

    #[test]
    fn seeking_a_tween_lands_without_events_even_past_the_end_or_with_no_length() {
        let mut tween = Tween::new(0.0f32, 10.0, 2.0);
        tween.seek(1.0);
        assert!((tween.value() - 5.0).abs() < 1e-5);
        tween.seek(5.0);
        assert!(tween.is_finished());
        assert!((tween.value() - 10.0).abs() < 1e-5);
        let mut instant = Tween::new(0.0f32, 10.0, 0.0);
        instant.seek(1.0);
        assert!(instant.is_finished());
        assert!((instant.value() - 10.0).abs() < 1e-5);
        let mut endless = Tween::new(0.0f32, 10.0, 0.0).with_repeat(Repeat::Forever);
        endless.seek(1.0);
        assert!(!endless.is_finished());
    }

    #[test]
    fn a_sequence_rewinds_and_seeks() {
        let mut sequence = Sequence::new(0.0f32).then(10.0, 1.0, Ease::Linear);
        sequence.update(2.0);
        assert!(sequence.is_finished());
        sequence.reset();
        assert!(!sequence.is_finished());
        assert!((sequence.value() - 0.0).abs() < 1e-6);
        sequence.seek(0.5);
        assert!((sequence.value() - 5.0).abs() < 1e-5);
    }

    #[test]
    fn a_timeline_with_nothing_in_it_finishes_or_idles_without_spinning() {
        let mut timeline = Timeline::default();
        let mut events = Vec::new();
        timeline.update(1.0, |e| events.push(e));
        assert!(timeline.is_finished());
        assert!(matches!(events.as_slice(), [TimelineEvent::Finished]));
        let mut endless = Timeline::new();
        endless.repeat = Repeat::Forever;
        endless.update(1.0, |_| panic!("an empty loop reports nothing"));
        assert!(!endless.is_finished());
    }

    #[test]
    fn unknown_labels_and_clips_are_reported_as_such() {
        let mut timeline = Timeline::new();
        timeline.append(Span::new(1.0));
        assert!(!timeline.seek_label("nowhere"));
        let stranger = ClipId(99);
        assert_eq!(timeline.state(stranger), ClipState::Pending);
        assert_eq!(timeline.progress(stranger), 0.0);
    }
}
