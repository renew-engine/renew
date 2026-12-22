//! Client-side prediction and server reconciliation for authoritative
//! servers.
//!
//! The client applies its own inputs at once instead of waiting a round
//! trip for the server to do it, and keeps each input with the state it
//! predicted. When the server's authoritative state arrives, tagged with
//! the newest input the server has applied, the client discards the inputs
//! the server has seen, compares its prediction for that input with the
//! server's state, and on a mismatch rewinds to the server's state and
//! replays the inputs the server has not seen yet.
//!
//! The pieces:
//!
//! - [`Predictor`]: the client's input and prediction ring, and
//!   [`Predictor::reconcile`].
//! - [`InputQueue`]: the server's per-client buffer. It drops duplicates
//!   and stale inputs, holds a small jitter buffer, hands out exactly one
//!   input per server tick in sequence order, repeats the last input for a
//!   few ticks when the next has not arrived (then falls back to a neutral
//!   input), and skips ahead when the buffer grows so long that it only
//!   adds latency. Its smoothed depth is what the server reports back.
//! - [`TickPacer`]: the client's half of that feedback. It turns the depth
//!   the server reports into a small adjustment of the client's tick
//!   interval, so the client runs just far enough ahead of the server that
//!   its inputs arrive in time, without a clock synchronisation protocol.
//! - [`CorrectionSmoother`]: hides a correction's visual jump by carrying
//!   the error as an offset that decays over a few frames.
//! - [`write_input_batch`] and [`read_input_batch`]: the client's input
//!   datagram body, which repeats every input not yet acknowledged so a
//!   lost datagram costs nothing.
//!
//! Inputs and states are the caller's types. Stepping, comparison and
//! encoding of the state are supplied by the caller.

use core::fmt;

use renew_fixed::{Fixed, Vec2, Vec3};

use crate::codec::{ByteReader, ByteWriter, DecodeError, EncodeError};

/// Whether 32-bit sequence `a` is newer than `b`, allowing for wrap-around.
#[must_use]
pub const fn sequence_after(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000_0000
}

/// Why [`Predictor::predict`] refused an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredictError {
    /// Every slot holds an input the server has not acknowledged. The
    /// client is too far ahead; it should stop predicting until the server
    /// catches up (or the connection is lost).
    Full,
}

impl fmt::Display for PredictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("every prediction slot is waiting for the server")
    }
}

impl core::error::Error for PredictError {}

/// What [`Predictor::reconcile`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconciliation {
    /// The acknowledgement was older than one already applied, or named an
    /// input never predicted; nothing changed.
    Ignored,
    /// The prediction for the acknowledged input matched the server.
    Confirmed,
    /// The prediction was wrong: the state was reset to the server's and
    /// this many unacknowledged inputs were replayed on top of it.
    Corrected {
        /// Inputs replayed.
        replayed: u32,
    },
}

/// Counters a [`Predictor`] keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PredictionStats {
    /// Inputs predicted.
    pub predicted: u64,
    /// Server states whose prediction matched.
    pub confirmed: u64,
    /// Server states that forced a correction.
    pub corrected: u64,
    /// Inputs replayed by corrections, in total.
    pub replayed: u64,
    /// The most inputs one correction replayed.
    pub max_replayed: u32,
}

#[derive(Clone, Debug)]
struct Prediction<I, S> {
    sequence: u32,
    input: I,
    /// The state predicted after applying `input`.
    state: S,
}

/// The client's prediction ring. See the module documentation.
#[derive(Clone, Debug)]
pub struct Predictor<I, S> {
    ring: Vec<Option<Prediction<I, S>>>,
    /// Physical slot for `next`, independent of the wire sequence wrap.
    cursor: usize,
    /// The sequence the next input receives.
    next: u32,
    /// The oldest sequence still held.
    oldest: u32,
    /// The newest sequence the server has acknowledged.
    acked: Option<u32>,
    current: S,
    stats: PredictionStats,
}

impl<I: Clone, S: Clone> Predictor<I, S> {
    /// A predictor holding up to `capacity` unacknowledged inputs (at least
    /// one), starting from `initial` with sequence `first_sequence`.
    #[must_use]
    pub fn new(initial: S, capacity: usize, first_sequence: u32) -> Self {
        let mut ring = Vec::with_capacity(capacity.max(1));
        ring.resize_with(capacity.max(1), || None);
        Self {
            ring,
            cursor: 0,
            next: first_sequence,
            oldest: first_sequence,
            acked: None,
            current: initial,
            stats: PredictionStats::default(),
        }
    }

    fn index(&self, sequence: u32) -> usize {
        // A direct sequence % len would collide across the u32 wrap
        // whenever the capacity does not divide 2^32.
        let len = self.ring.len();
        let back = usize::try_from(self.next.wrapping_sub(sequence)).unwrap_or(0);
        self.cursor
            .wrapping_add(len)
            .wrapping_sub(back)
            .checked_rem(len)
            .unwrap_or(0)
    }

    /// The predicted state now.
    #[must_use]
    pub const fn state(&self) -> &S {
        &self.current
    }

    /// The sequence the next input will receive.
    #[must_use]
    pub const fn next_sequence(&self) -> u32 {
        self.next
    }

    /// The newest sequence the server has acknowledged.
    #[must_use]
    pub const fn acknowledged(&self) -> Option<u32> {
        self.acked
    }

    /// Counters so far.
    #[must_use]
    pub const fn stats(&self) -> PredictionStats {
        self.stats
    }

    /// How many inputs are waiting for the server.
    #[must_use]
    pub const fn pending(&self) -> u32 {
        self.next.wrapping_sub(self.oldest)
    }

    /// Applies `input` to the predicted state through `step` and records
    /// both. Returns the input's sequence number, which the client sends
    /// with it.
    ///
    /// # Errors
    /// [`PredictError::Full`] when the ring holds only unacknowledged
    /// inputs.
    pub fn predict(
        &mut self,
        input: I,
        mut step: impl FnMut(&mut S, &I),
    ) -> Result<u32, PredictError> {
        if usize::try_from(self.pending()).unwrap_or(usize::MAX) >= self.ring.len() {
            return Err(PredictError::Full);
        }
        step(&mut self.current, &input);
        let sequence = self.next;
        if let Some(slot) = self.ring.get_mut(self.cursor) {
            match slot {
                Some(entry) => {
                    entry.sequence = sequence;
                    entry.input = input;
                    entry.state.clone_from(&self.current);
                }
                None => {
                    *slot = Some(Prediction {
                        sequence,
                        input,
                        state: self.current.clone(),
                    });
                }
            }
        }
        self.cursor = self
            .cursor
            .wrapping_add(1)
            .checked_rem(self.ring.len())
            .unwrap_or(0);
        self.next = sequence.wrapping_add(1);
        self.stats.predicted = self.stats.predicted.saturating_add(1);
        Ok(sequence)
    }

    /// Every input the server has not acknowledged, oldest first, for
    /// sending (each datagram repeats all of them).
    pub fn unacknowledged(&self) -> impl Iterator<Item = (u32, &I)> + '_ {
        (0..self.pending()).filter_map(move |offset| {
            let sequence = self.oldest.wrapping_add(offset);
            self.ring
                .get(self.index(sequence))
                .and_then(Option::as_ref)
                .filter(|e| e.sequence == sequence)
                .map(|e| (sequence, &e.input))
        })
    }

    /// Applies the server's state after it processed input
    /// `last_processed`. `same` decides whether a prediction is close
    /// enough to count as right (exact equality for a deterministic
    /// simulation, a tolerance otherwise); `step` replays inputs.
    pub fn reconcile(
        &mut self,
        last_processed: u32,
        authoritative: &S,
        same: impl Fn(&S, &S) -> bool,
        mut step: impl FnMut(&mut S, &I),
    ) -> Reconciliation {
        // The same acknowledgement again is still news when its state
        // differs: the server's world moved without a new input (a
        // repeated input, an external push).
        let again = self.acked == Some(last_processed);
        let in_window = again
            || (sequence_after(self.next, last_processed)
                && !sequence_after(self.oldest, last_processed));
        let newer = again
            || self
                .acked
                .is_none_or(|acked| sequence_after(last_processed, acked));
        if !in_window || !newer {
            return Reconciliation::Ignored;
        }
        let index = self.index(last_processed);
        let predicted_matches = self
            .ring
            .get(index)
            .and_then(Option::as_ref)
            .filter(|e| e.sequence == last_processed)
            .is_some_and(|e| same(&e.state, authoritative));
        // The acknowledged entry now holds the server's state, which is
        // what a repeat of this acknowledgement is compared against.
        if let Some(Some(entry)) = self.ring.get_mut(index)
            && entry.sequence == last_processed
        {
            entry.state.clone_from(authoritative);
        }
        self.acked = Some(last_processed);
        self.oldest = last_processed.wrapping_add(1);
        if predicted_matches {
            self.stats.confirmed = self.stats.confirmed.saturating_add(1);
            return Reconciliation::Confirmed;
        }
        self.current.clone_from(authoritative);
        let mut replayed = 0u32;
        for offset in 0..self.pending() {
            let sequence = self.oldest.wrapping_add(offset);
            let index = self.index(sequence);
            let Some(Some(entry)) = self.ring.get_mut(index) else {
                break;
            };
            if entry.sequence != sequence {
                break;
            }
            step(&mut self.current, &entry.input);
            entry.state.clone_from(&self.current);
            replayed = replayed.saturating_add(1);
        }
        self.stats.corrected = self.stats.corrected.saturating_add(1);
        self.stats.replayed = self.stats.replayed.saturating_add(u64::from(replayed));
        self.stats.max_replayed = self.stats.max_replayed.max(replayed);
        Reconciliation::Corrected { replayed }
    }
}

/// How an [`InputQueue`] behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputQueueConfig {
    /// Inputs the queue can hold, ahead of the one being consumed.
    pub capacity: u32,
    /// Inputs the queue tries to keep buffered: enough to ride out jitter.
    pub target_depth: u32,
    /// Beyond this many buffered inputs the queue skips the oldest until
    /// it is back at the target, trading those inputs for latency.
    pub max_depth: u32,
    /// Consecutive ticks the last input is repeated when the next is late,
    /// before the queue falls back to the neutral input.
    pub repeat_limit: u32,
}

impl InputQueueConfig {
    /// A queue of 64 inputs that aims for two buffered, skips ahead past
    /// eight, and repeats the last input for up to six ticks.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            capacity: 64,
            target_depth: 2,
            max_depth: 8,
            repeat_limit: 6,
        }
    }
}

impl Default for InputQueueConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// What [`InputQueue::push`] did with an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// Buffered.
    Stored,
    /// Already buffered; the copy was dropped.
    Duplicate,
    /// Older than an input already consumed or skipped; dropped.
    Stale,
    /// So far ahead that it does not fit the queue; dropped.
    TooFarAhead,
}

/// Where the input [`InputQueue::pop`] returned came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputSource {
    /// The client's own input for the next sequence.
    Fresh(u32),
    /// The next input was late: the last one again.
    Repeated,
    /// The next input was late for too long: the neutral input.
    Neutral,
}

/// Counters an [`InputQueue`] keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputQueueStats {
    /// Inputs buffered.
    pub stored: u64,
    /// Copies dropped.
    pub duplicates: u64,
    /// Late arrivals dropped.
    pub stale: u64,
    /// Inputs beyond the capacity dropped.
    pub too_far_ahead: u64,
    /// Fresh inputs consumed.
    pub fresh: u64,
    /// Ticks that repeated the last input.
    pub repeated: u64,
    /// Ticks that used the neutral input.
    pub neutral: u64,
    /// Inputs skipped to cut latency.
    pub skipped: u64,
}

/// The server's buffer of one client's inputs. See the module
/// documentation.
#[derive(Clone, Debug)]
pub struct InputQueue<I> {
    config: InputQueueConfig,
    ring: Vec<Option<(u32, I)>>,
    /// Physical slot for the expected input, even over a sequence wrap.
    cursor: usize,
    /// The sequence the next fresh input must have, once known.
    expected: Option<u32>,
    last: I,
    neutral: I,
    missed: u32,
    /// Buffered depth, exponentially smoothed, in 1/256 inputs.
    smoothed_depth: u32,
    stats: InputQueueStats,
}

impl<I: Clone> InputQueue<I> {
    /// An empty queue; `neutral` is the input used when the client has
    /// been silent too long (no buttons held, sticks centred).
    #[must_use]
    pub fn new(config: InputQueueConfig, neutral: I) -> Self {
        let capacity = usize::try_from(config.capacity.max(1)).unwrap_or(1);
        let mut ring = Vec::with_capacity(capacity);
        ring.resize_with(capacity, || None);
        Self {
            config,
            ring,
            cursor: 0,
            expected: None,
            last: neutral.clone(),
            neutral,
            missed: 0,
            smoothed_depth: 0,
            stats: InputQueueStats::default(),
        }
    }

    fn index(&self, sequence: u32) -> usize {
        let distance = sequence.wrapping_sub(self.expected.unwrap_or(sequence));
        self.cursor
            .wrapping_add(usize::try_from(distance).unwrap_or(0))
            .checked_rem(self.ring.len())
            .unwrap_or(0)
    }

    fn capacity(&self) -> u32 {
        u32::try_from(self.ring.len()).unwrap_or(u32::MAX)
    }

    /// Counters so far.
    #[must_use]
    pub const fn stats(&self) -> InputQueueStats {
        self.stats
    }

    /// The newest sequence consumed, which the server reports back so the
    /// client can reconcile.
    #[must_use]
    pub const fn last_processed(&self) -> Option<u32> {
        match self.expected {
            Some(expected) if self.stats.fresh > 0 => Some(expected.wrapping_sub(1)),
            _ => None,
        }
    }

    /// Inputs buffered contiguously from the next one due.
    #[must_use]
    pub fn depth(&self) -> u32 {
        let Some(expected) = self.expected else {
            return 0;
        };
        let mut depth = 0u32;
        while depth < self.capacity() {
            let sequence = expected.wrapping_add(depth);
            if !self.holds(sequence) {
                break;
            }
            depth = depth.saturating_add(1);
        }
        depth
    }

    /// The buffered depth, smoothed over recent ticks: what the server
    /// should report to the client's [`TickPacer`].
    #[must_use]
    pub fn smoothed_depth(&self) -> Fixed {
        Fixed::from_bits(i64::from(self.smoothed_depth).saturating_mul(256))
    }

    fn holds(&self, sequence: u32) -> bool {
        self.ring
            .get(self.index(sequence))
            .and_then(Option::as_ref)
            .is_some_and(|(s, _)| *s == sequence)
    }

    /// Offers the input with `sequence`.
    pub fn push(&mut self, sequence: u32, input: I) -> PushOutcome {
        let expected = *self.expected.get_or_insert(sequence);
        if sequence_after(expected, sequence) {
            self.stats.stale = self.stats.stale.saturating_add(1);
            return PushOutcome::Stale;
        }
        if sequence.wrapping_sub(expected) >= self.capacity() {
            self.stats.too_far_ahead = self.stats.too_far_ahead.saturating_add(1);
            return PushOutcome::TooFarAhead;
        }
        if self.holds(sequence) {
            self.stats.duplicates = self.stats.duplicates.saturating_add(1);
            return PushOutcome::Duplicate;
        }
        let index = self.index(sequence);
        if let Some(slot) = self.ring.get_mut(index) {
            *slot = Some((sequence, input));
        }
        self.stats.stored = self.stats.stored.saturating_add(1);
        PushOutcome::Stored
    }

    /// The input for this server tick. Call exactly once per tick.
    pub fn pop(&mut self) -> (I, InputSource) {
        let depth = self.depth();
        // depth' = depth' * 15/16 + depth / 16, in 1/256 units.
        self.smoothed_depth = self
            .smoothed_depth
            .saturating_mul(15)
            .saturating_add(depth.saturating_mul(256))
            / 16;
        let Some(mut expected) = self.expected else {
            self.stats.neutral = self.stats.neutral.saturating_add(1);
            return (self.neutral.clone(), InputSource::Neutral);
        };
        if depth > self.config.max_depth {
            let skip = depth.saturating_sub(self.config.target_depth.max(1));
            for _ in 0..skip {
                let index = self.index(expected);
                if let Some(Some((_, input))) = self.ring.get_mut(index).map(Option::take) {
                    self.last = input;
                }
                expected = expected.wrapping_add(1);
            }
            self.stats.skipped = self.stats.skipped.saturating_add(u64::from(skip));
        }
        let index = self.index(expected);
        let fresh = self.ring.get_mut(index).and_then(|slot| {
            if slot.as_ref().is_some_and(|(s, _)| *s == expected) {
                slot.take()
            } else {
                None
            }
        });
        if let Some((sequence, input)) = fresh {
            self.cursor = index
                .wrapping_add(1)
                .checked_rem(self.ring.len())
                .unwrap_or(0);
            self.expected = Some(expected.wrapping_add(1));
            self.last.clone_from(&input);
            self.missed = 0;
            self.stats.fresh = self.stats.fresh.saturating_add(1);
            return (input, InputSource::Fresh(sequence));
        }
        self.cursor = index;
        self.expected = Some(expected);
        self.missed = self.missed.saturating_add(1);
        if self.missed <= self.config.repeat_limit {
            self.stats.repeated = self.stats.repeated.saturating_add(1);
            (self.last.clone(), InputSource::Repeated)
        } else {
            self.stats.neutral = self.stats.neutral.saturating_add(1);
            (self.neutral.clone(), InputSource::Neutral)
        }
    }
}

/// Adjusts the client's tick interval from the input-buffer depth the
/// server reports, so the client's inputs arrive just ahead of when the
/// server needs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickPacer {
    target_depth: Fixed,
    max_adjust: Fixed,
    gain: Fixed,
    reported: Fixed,
}

impl TickPacer {
    /// A pacer aiming for `target_depth` buffered inputs on the server,
    /// changing the tick interval by at most `max_adjust` (a fraction, for
    /// example 0.05; its sign is ignored), proportionally to the depth error times `gain` per
    /// input of error.
    #[must_use]
    pub const fn new(target_depth: Fixed, max_adjust: Fixed, gain: Fixed) -> Self {
        Self {
            target_depth,
            max_adjust,
            gain,
            reported: target_depth,
        }
    }

    /// Records the depth the server last reported.
    pub const fn report(&mut self, depth: Fixed) {
        self.reported = depth;
    }

    /// The factor to multiply the nominal tick interval by: below one when
    /// the server is short of inputs (the client should run faster), above
    /// one when it holds too many.
    #[must_use]
    pub fn interval_scale(&self) -> Fixed {
        // A limit given negative is read as its magnitude.
        let limit = Fixed::from_bits(self.max_adjust.to_bits().saturating_abs());
        let error = Fixed::from_bits(
            self.reported
                .to_bits()
                .saturating_sub(self.target_depth.to_bits()),
        );
        let adjust = error.saturating_mul(self.gain).clamp(neg(limit), limit);
        Fixed::from_bits(Fixed::ONE.to_bits().saturating_add(adjust.to_bits()))
    }

    /// The tick interval to use, in microseconds, for a nominal interval.
    #[must_use]
    pub fn interval_us(&self, nominal_us: u64) -> u64 {
        let scale = i128::from(self.interval_scale().to_bits());
        let scaled = i128::from(nominal_us).saturating_mul(scale) >> 16;
        u64::try_from(scaled.max(0)).unwrap_or(u64::MAX)
    }
}

fn neg(value: Fixed) -> Fixed {
    Fixed::from_bits(value.to_bits().saturating_neg())
}

/// A value a [`CorrectionSmoother`] can carry as an error offset.
pub trait Offset: Copy {
    /// No offset.
    const ZERO: Self;
    /// `self - other`, saturating.
    #[must_use]
    fn minus(self, other: Self) -> Self;
    /// `self + other`, saturating.
    #[must_use]
    fn plus(self, other: Self) -> Self;
    /// `self * factor`.
    #[must_use]
    fn scaled(self, factor: Fixed) -> Self;
    /// Whether every component is within `epsilon` of zero.
    fn negligible(self, epsilon: Fixed) -> bool;
}

fn add_bits(a: Fixed, b: Fixed) -> Fixed {
    Fixed::from_bits(a.to_bits().saturating_add(b.to_bits()))
}

fn sub_bits(a: Fixed, b: Fixed) -> Fixed {
    Fixed::from_bits(a.to_bits().saturating_sub(b.to_bits()))
}

fn small(value: Fixed, epsilon: Fixed) -> bool {
    value.to_bits().unsigned_abs() <= epsilon.to_bits().unsigned_abs()
}

impl Offset for Fixed {
    const ZERO: Self = Self::ZERO;
    fn minus(self, other: Self) -> Self {
        sub_bits(self, other)
    }
    fn plus(self, other: Self) -> Self {
        add_bits(self, other)
    }
    fn scaled(self, factor: Fixed) -> Self {
        self.saturating_mul(factor)
    }
    fn negligible(self, epsilon: Fixed) -> bool {
        small(self, epsilon)
    }
}

impl Offset for Vec2 {
    const ZERO: Self = Self::ZERO;
    fn minus(self, other: Self) -> Self {
        Self::new(sub_bits(self.x, other.x), sub_bits(self.y, other.y))
    }
    fn plus(self, other: Self) -> Self {
        Self::new(add_bits(self.x, other.x), add_bits(self.y, other.y))
    }
    fn scaled(self, factor: Fixed) -> Self {
        Self::new(self.x.saturating_mul(factor), self.y.saturating_mul(factor))
    }
    fn negligible(self, epsilon: Fixed) -> bool {
        small(self.x, epsilon) && small(self.y, epsilon)
    }
}

impl Offset for Vec3 {
    const ZERO: Self = Self::ZERO;
    fn minus(self, other: Self) -> Self {
        Self::new(
            sub_bits(self.x, other.x),
            sub_bits(self.y, other.y),
            sub_bits(self.z, other.z),
        )
    }
    fn plus(self, other: Self) -> Self {
        Self::new(
            add_bits(self.x, other.x),
            add_bits(self.y, other.y),
            add_bits(self.z, other.z),
        )
    }
    fn scaled(self, factor: Fixed) -> Self {
        Self::new(
            self.x.saturating_mul(factor),
            self.y.saturating_mul(factor),
            self.z.saturating_mul(factor),
        )
    }
    fn negligible(self, epsilon: Fixed) -> bool {
        small(self.x, epsilon) && small(self.y, epsilon) && small(self.z, epsilon)
    }
}

/// Hides a correction's jump: the difference between where the object
/// was drawn and where the correction put it is carried as an offset that
/// shrinks by a fixed fraction each frame, so the drawn position glides
/// onto the corrected one. A correction larger than `snap_distance` is not
/// smoothed (a teleport should look like one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorrectionSmoother<T> {
    offset: T,
    keep_per_frame: Fixed,
    snap_distance: Fixed,
}

impl<T: Offset> CorrectionSmoother<T> {
    /// A smoother that keeps `keep_per_frame` of the offset each frame
    /// (for example 0.85 at 60 frames per second hides most of an error
    /// within 100 ms) and snaps corrections beyond `snap_distance` in any
    /// component.
    #[must_use]
    pub const fn new(keep_per_frame: Fixed, snap_distance: Fixed) -> Self {
        Self {
            offset: T::ZERO,
            keep_per_frame,
            snap_distance,
        }
    }

    /// Records a correction that moved the simulated value from `before`
    /// to `after`.
    pub fn corrected(&mut self, before: T, after: T) {
        let jump = before.minus(after);
        let total = self.offset.plus(jump);
        self.offset = if total.negligible(self.snap_distance) {
            total
        } else {
            T::ZERO
        };
    }

    /// Decays the offset by one frame.
    pub fn advance_frame(&mut self) {
        self.offset = self.offset.scaled(self.keep_per_frame);
        if self.offset.negligible(Fixed::EPSILON) {
            self.offset = T::ZERO;
        }
    }

    /// The offset to add to the simulated value when drawing.
    #[must_use]
    pub const fn offset(&self) -> T {
        self.offset
    }

    /// Where to draw an object whose simulated value is `simulated`.
    #[must_use]
    pub fn display(&self, simulated: T) -> T {
        simulated.plus(self.offset)
    }
}

/// The most inputs one batch may carry.
pub const MAX_BATCH_INPUTS: u8 = 64;

/// The widest input a batch may carry, in bytes.
pub const MAX_BATCH_INPUT_BYTES: u8 = 64;

/// Bytes before the inputs in a batch.
pub const INPUT_BATCH_HEADER_BYTES: usize = 8;

/// A run of consecutive fixed-width inputs, read from untrusted bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputBatch<'a> {
    first: u32,
    width: usize,
    bytes: &'a [u8],
}

impl<'a> InputBatch<'a> {
    /// The sequence of the first (oldest) input.
    #[must_use]
    pub const fn first_sequence(&self) -> u32 {
        self.first
    }

    /// How many inputs the batch carries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len().checked_div(self.width).unwrap_or(0)
    }

    /// Whether the batch is empty (never true for a batch that was read).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Each input with its sequence, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &'a [u8])> + 'a {
        let first = self.first;
        self.bytes
            .chunks_exact(self.width.max(1))
            .zip(0u32..)
            .map(move |(input, offset)| (first.wrapping_add(offset), input))
    }
}

/// Writes a batch: the oldest input's sequence `u32`, the count `u8`, the
/// width `u8`, two zero bytes, then `inputs` (count times width bytes,
/// oldest first).
///
/// # Errors
/// [`EncodeError`] when the batch breaks the ceilings or does not fit;
/// a writer never produces what [`read_input_batch`] would refuse.
pub fn write_input_batch(
    out: &mut [u8],
    first_sequence: u32,
    width: u8,
    inputs: &[u8],
) -> Result<usize, EncodeError> {
    let count = inputs.len().checked_div(usize::from(width)).unwrap_or(0);
    let exact = count.saturating_mul(usize::from(width)) == inputs.len();
    let count = u8::try_from(count).ok().filter(|c| {
        exact && (1..=MAX_BATCH_INPUTS).contains(c) && (1..=MAX_BATCH_INPUT_BYTES).contains(&width)
    });
    let Some(count) = count else {
        return Err(EncodeError {
            needed: inputs.len(),
            available: usize::from(MAX_BATCH_INPUTS).saturating_mul(usize::from(width)),
        });
    };
    let mut w = ByteWriter::new(out);
    w.put_u32(first_sequence)?;
    w.put_u8(count)?;
    w.put_u8(width)?;
    w.put_zeros(2)?;
    w.put_bytes(inputs)?;
    Ok(w.position())
}

/// Reads a batch written by [`write_input_batch`], refusing anything that
/// is not exactly one.
///
/// # Errors
/// [`DecodeError`] naming the field and offset.
pub fn read_input_batch(bytes: &[u8]) -> Result<InputBatch<'_>, DecodeError> {
    let mut r = ByteReader::new(bytes);
    let first = r.u32("first sequence")?;
    let count = r.u8_in("input count", 1, MAX_BATCH_INPUTS)?;
    let width = r.u8_in("input width", 1, MAX_BATCH_INPUT_BYTES)?;
    r.zeros(2, "reserved")?;
    let len = usize::from(count).saturating_mul(usize::from(width));
    let inputs = r.bytes(len, "inputs")?;
    r.finish("input batch")?;
    Ok(InputBatch {
        first,
        width: usize::from(width),
        bytes: inputs,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    use super::*;

    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "the shape `Predictor` calls a step function with"
    )]
    fn step(state: &mut i64, input: &i8) {
        *state += i64::from(*input);
    }

    #[test]
    fn a_wrong_prediction_is_replayed_from_the_server_state() {
        let mut p: Predictor<i8, i64> = Predictor::new(0, 8, 100);
        for _ in 0..5 {
            p.predict(1, step).unwrap();
        }
        assert_eq!(*p.state(), 5);
        // The server applied 100 and 101 but something pushed the player
        // back by 10.
        let r = p.reconcile(101, &-8, |a, b| a == b, step);
        assert_eq!(r, Reconciliation::Corrected { replayed: 3 });
        assert_eq!(*p.state(), -5);
        assert_eq!(p.pending(), 3);
        // A matching state confirms; an old one is ignored.
        assert_eq!(
            p.reconcile(102, &-7, |a, b| a == b, step),
            Reconciliation::Confirmed
        );
        assert_eq!(
            p.reconcile(101, &0, |a, b| a == b, step),
            Reconciliation::Ignored
        );
        // The same acknowledgement with a moved state corrects again.
        assert_eq!(
            p.reconcile(102, &-7, |a, b| a == b, step),
            Reconciliation::Confirmed
        );
        assert_eq!(
            p.reconcile(102, &-17, |a, b| a == b, step),
            Reconciliation::Corrected { replayed: 2 }
        );
        assert_eq!(*p.state(), -15);
        let pending: Vec<u32> = p.unacknowledged().map(|(s, _)| s).collect();
        assert_eq!(pending, vec![103, 104]);
    }

    #[test]
    fn odd_prediction_capacity_keeps_every_input_across_wrap() {
        let mut p: Predictor<i8, i64> = Predictor::new(0, 3, u32::MAX - 1);
        for value in 1..=3 {
            p.predict(value, step).unwrap();
        }
        assert_eq!(p.next_sequence(), 1);
        assert_eq!(p.acknowledged(), None);
        assert_eq!(
            p.unacknowledged().map(|(_, v)| *v).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        let err = p.predict(4, step).unwrap_err();
        assert!(err.to_string().contains("waiting for the server"));
        assert_eq!(
            p.reconcile(u32::MAX - 1, &10, i64::eq, step),
            Reconciliation::Corrected { replayed: 2 }
        );
        assert_eq!(*p.state(), 15);
        assert_eq!(p.acknowledged(), Some(u32::MAX - 1));
        assert_eq!(p.predict(4, step), Ok(1));
        // A repeated ack for the slot now holding input 4 must not erase it.
        assert_eq!(
            p.reconcile(u32::MAX - 1, &11, i64::eq, step),
            Reconciliation::Corrected { replayed: 3 }
        );
        assert_eq!(*p.state(), 20);
    }

    #[test]
    fn odd_queue_capacity_keeps_every_input_across_wrap() {
        let mut q = InputQueue::new(
            InputQueueConfig {
                capacity: 3,
                ..Default::default()
            },
            0,
        );
        for (sequence, value) in [(u32::MAX - 1, 1), (0, 3), (u32::MAX, 2)] {
            assert_eq!(q.push(sequence, value), PushOutcome::Stored);
        }
        assert_eq!(q.depth(), 3);
        assert_eq!(q.pop(), (1, InputSource::Fresh(u32::MAX - 1)));
        assert_eq!(q.push(1, 4), PushOutcome::Stored);
        assert_eq!(q.pop(), (2, InputSource::Fresh(u32::MAX)));
        assert_eq!(q.pop(), (3, InputSource::Fresh(0)));
        assert_eq!(q.pop(), (4, InputSource::Fresh(1)));
    }

    #[test]
    fn a_full_ring_refuses_further_predictions() {
        let mut p: Predictor<i8, i64> = Predictor::new(0, 2, u32::MAX);
        p.predict(1, step).unwrap();
        p.predict(1, step).unwrap();
        assert_eq!(p.predict(1, step), Err(PredictError::Full));
        assert_eq!(
            p.reconcile(u32::MAX, &1, |a, b| a == b, step),
            Reconciliation::Confirmed
        );
        assert_eq!(p.predict(1, step), Ok(1));
    }

    #[test]
    fn the_queue_repeats_then_goes_neutral_then_skips_ahead() {
        let config = InputQueueConfig {
            capacity: 16,
            target_depth: 2,
            max_depth: 4,
            repeat_limit: 2,
        };
        let mut q = InputQueue::new(config, 0u8);
        assert_eq!(q.push(10, 7), PushOutcome::Stored);
        assert_eq!(q.push(10, 7), PushOutcome::Duplicate);
        assert_eq!(q.pop(), (7, InputSource::Fresh(10)));
        assert_eq!(q.last_processed(), Some(10));
        assert_eq!(q.pop(), (7, InputSource::Repeated));
        assert_eq!(q.pop(), (7, InputSource::Repeated));
        assert_eq!(q.pop(), (0, InputSource::Neutral));
        assert_eq!(q.push(9, 1), PushOutcome::Stale);
        assert_eq!(q.push(11 + 16, 1), PushOutcome::TooFarAhead);
        for s in 11..18 {
            q.push(s, u8::try_from(s).unwrap());
        }
        assert_eq!(q.depth(), 7);
        // Seven buffered is past the limit of four: skip to the target.
        assert_eq!(q.pop(), (16, InputSource::Fresh(16)));
        assert_eq!(q.depth(), 1);
        assert_eq!(q.stats().skipped, 5);
    }

    #[test]
    fn the_pacer_speeds_up_a_starved_server_and_slows_a_flooded_one() {
        let half = Fixed::from_ratio(1, 2);
        let mut pacer = TickPacer::new(
            Fixed::from_int(2),
            Fixed::from_ratio(1, 16),
            Fixed::from_ratio(1, 64),
        );
        pacer.report(Fixed::ZERO);
        assert_eq!(
            pacer.interval_scale(),
            Fixed::ONE - Fixed::from_ratio(1, 32)
        );
        pacer.report(Fixed::from_int(40));
        assert_eq!(
            pacer.interval_scale(),
            Fixed::ONE + Fixed::from_ratio(1, 16)
        );
        pacer.report(Fixed::from_int(2) + half);
        assert!(pacer.interval_us(16_667) > 16_667);
    }

    #[test]
    fn corrections_blend_each_axis_until_subpixel_error_is_gone() {
        let half = Fixed::from_ratio(1, 2);
        let limit = Fixed::from_int(2);
        let mut flat = CorrectionSmoother::new(half, limit);
        let pos = Vec2::new(limit, Fixed::ZERO);
        let end = Vec2::new(Fixed::ZERO, limit);
        flat.corrected(pos, end);
        assert_eq!(flat.display(end), pos);
        flat.advance_frame();
        assert_eq!(flat.display(end), Vec2::new(Fixed::ONE, Fixed::ONE));
        let mut spatial = CorrectionSmoother::new(half, limit);
        let a = Vec3::new(limit, Fixed::ZERO, limit);
        let b = Vec3::new(Fixed::ZERO, limit, Fixed::ZERO);
        spatial.corrected(a, b);
        assert_eq!(spatial.display(b), a);
        spatial.advance_frame();
        assert_eq!(
            spatial.display(b),
            Vec3::new(Fixed::ONE, Fixed::ONE, Fixed::ONE)
        );
        for _ in 0..20 {
            spatial.advance_frame();
            flat.advance_frame();
        }
        assert_eq!(spatial.display(b), b);
        assert_eq!(flat.display(end), end);
    }

    #[test]
    fn the_smoother_glides_and_snaps() {
        let mut s: CorrectionSmoother<Fixed> =
            CorrectionSmoother::new(Fixed::from_ratio(1, 2), Fixed::from_int(3));
        s.corrected(Fixed::from_int(10), Fixed::from_int(8));
        assert_eq!(s.offset(), Fixed::from_int(2));
        s.advance_frame();
        assert_eq!(s.display(Fixed::from_int(8)), Fixed::from_int(9));
        s.corrected(Fixed::from_int(0), Fixed::from_int(50));
        assert_eq!(s.offset(), Fixed::ZERO, "a teleport snaps");
    }

    #[test]
    fn batches_round_trip_and_refuse_every_other_spelling() {
        let mut out = [0u8; 64];
        let len = write_input_batch(&mut out, 7, 2, &[1, 2, 3, 4, 5, 6]).unwrap();
        let batch = read_input_batch(&out[..len]).unwrap();
        assert_eq!(batch.first_sequence(), 7);
        assert!(!batch.is_empty());
        assert_eq!(batch.len(), 3);
        let items: Vec<(u32, Vec<u8>)> = batch.iter().map(|(s, b)| (s, b.to_vec())).collect();
        assert_eq!(
            items,
            vec![(7, vec![1, 2]), (8, vec![3, 4]), (9, vec![5, 6])]
        );
        for cut in 0..len {
            assert!(read_input_batch(&out[..cut]).is_err());
        }
        let mut long = out;
        assert!(read_input_batch(&long[..=len]).is_err(), "a trailing byte");
        long[6] = 1;
        assert_eq!(
            read_input_batch(&long[..len]).unwrap_err().field,
            "reserved"
        );
        assert!(write_input_batch(&mut out, 7, 2, &[1, 2, 3]).is_err());
        assert!(write_input_batch(&mut out, 7, 1, &[]).is_err());
    }
}
