//! Flipbook animation: a sequence of atlas regions shown in turn, and a
//! player that walks it frame-rate independently and reports which
//! frames it entered, so frame events (a footstep, a muzzle flash) fire
//! exactly once each however large a step is.
//!
//! A [`Flipbook`] is shared data: many players can walk one book. A
//! [`FlipbookPlayer`] is per sprite and small enough to copy. Times are
//! seconds. Building a book allocates; playing one never does.

use renew_math::Vec2;

use crate::{Region, SubRegion};

/// One frame of a flipbook: the texels it shows, for how long, and
/// where they sit relative to the untrimmed frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlipFrame {
    /// The atlas texels this frame shows.
    pub region: SubRegion,
    /// How long the frame shows, in seconds. Positive and finite.
    pub duration: f32,
    /// Where the region's top-left sits inside the untrimmed frame, in
    /// texels (y down): a packer that trims transparent borders records
    /// it so the trimmed art can be drawn where the full frame would
    /// have put it. Zero for untrimmed frames.
    pub offset: Vec2,
}

impl FlipFrame {
    /// A frame showing `region` for `duration` seconds, untrimmed.
    #[must_use]
    pub fn new(region: impl Into<SubRegion>, duration: f32) -> Self {
        Self {
            region: region.into(),
            duration,
            offset: Vec2::ZERO,
        }
    }

    /// The same frame trimmed: its region's top-left sits `offset`
    /// texels into the untrimmed frame.
    #[must_use]
    pub const fn with_offset(mut self, offset: Vec2) -> Self {
        self.offset = offset;
        self
    }
}

/// The order a flipbook plays its frames in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Playback {
    /// First to last, then hold the last frame and finish.
    Once,
    /// First to last, over and over.
    #[default]
    Loop,
    /// First to last and back, over and over, without repeating the end
    /// frames: `0, 1, 2, 1, 0, 1, ...`.
    PingPong,
    /// Last to first, then hold the first frame and finish.
    Reverse,
    /// Last to first, over and over.
    LoopReverse,
}

impl Playback {
    /// Whether this playback wraps round rather than finishing.
    #[must_use]
    pub const fn loops(self) -> bool {
        matches!(self, Self::Loop | Self::PingPong | Self::LoopReverse)
    }

    /// Whether this playback walks the frames last to first.
    const fn reversed(self) -> bool {
        matches!(self, Self::Reverse | Self::LoopReverse)
    }
}

/// An animation: frames with their durations and a playback order.
///
/// Immutable once built apart from the playback order, and cheap to
/// share: players hold only a time. Always has at least one frame, and
/// every duration is positive and finite.
#[derive(Clone, Debug, PartialEq)]
pub struct Flipbook {
    /// The frames, in authored order.
    frames: Vec<FlipFrame>,
    /// When each frame ends, in seconds from the start of a forward
    /// pass: strictly increasing.
    ends: Vec<f32>,
    /// The order the frames play in.
    playback: Playback,
}

#[allow(
    clippy::len_without_is_empty,
    reason = "a flipbook has at least one frame by construction"
)]
impl Flipbook {
    /// A flipbook of `frames`, played by `playback`. `None` for an
    /// empty list, a duration that is not positive and finite, or
    /// durations so mismatched that one vanishes into the running total
    /// (a frame that could never show).
    #[must_use]
    pub fn new(frames: &[FlipFrame], playback: Playback) -> Option<Self> {
        if frames.is_empty() {
            return None;
        }
        let mut ends = Vec::with_capacity(frames.len());
        let mut total = 0.0_f32;
        for frame in frames {
            if !(frame.duration > 0.0 && frame.duration.is_finite()) {
                return None;
            }
            let end = total + frame.duration;
            if !(end > total && end.is_finite()) {
                return None;
            }
            ends.push(end);
            total = end;
        }
        Some(Self {
            frames: frames.to_vec(),
            ends,
            playback,
        })
    }

    /// A flipbook cut from a sprite-sheet grid: `count` frames the size
    /// of `first`, laid left to right in rows of `columns`, then top to
    /// bottom, starting at `first`, each shown for `1 / fps` seconds.
    /// `None` for zero columns or frames, an `fps` that is not positive
    /// and finite, or a grid reaching past `u32` texels.
    #[must_use]
    pub fn from_grid(
        first: Region,
        columns: u32,
        count: u32,
        fps: f32,
        playback: Playback,
    ) -> Option<Self> {
        Self::from_grid_spaced(first, columns, count, [0, 0], fps, playback)
    }

    /// [`Flipbook::from_grid`] with `spacing` texels between neighbouring
    /// cells, `[horizontal, vertical]`: the gutter an atlas keeps
    /// between frames that turn or filter linearly.
    #[must_use]
    pub fn from_grid_spaced(
        first: Region,
        columns: u32,
        count: u32,
        spacing: [u32; 2],
        fps: f32,
        playback: Playback,
    ) -> Option<Self> {
        if columns == 0 || count == 0 || !(fps > 0.0 && fps.is_finite()) {
            return None;
        }
        let step_x = first.width.checked_add(spacing[0])?;
        let step_y = first.height.checked_add(spacing[1])?;
        // The last row and the widest column bound every cell. Check
        // before allocating, including a partial final row.
        first
            .x
            .checked_add((count.min(columns) - 1).checked_mul(step_x)?)?;
        first
            .y
            .checked_add(((count - 1) / columns).checked_mul(step_y)?)?;
        let duration = 1.0 / fps;
        let frames: Vec<_> = (0..count)
            .map(|index| {
                let region = Region {
                    x: first.x + (index % columns) * step_x,
                    y: first.y + (index / columns) * step_y,
                    ..first
                };
                FlipFrame::new(region, duration)
            })
            .collect();
        Self::new(&frames, playback)
    }

    /// The number of frames; at least one.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Frame `index` in authored order, or `None` past the end.
    #[must_use]
    pub fn frame(&self, index: usize) -> Option<&FlipFrame> {
        self.frames.get(index)
    }

    /// Every frame, in authored order.
    #[must_use]
    pub fn frames(&self) -> &[FlipFrame] {
        &self.frames
    }

    /// The order the frames play in.
    #[must_use]
    pub const fn playback(&self) -> Playback {
        self.playback
    }

    /// Change the order the frames play in. Players keep their time.
    pub fn set_playback(&mut self, playback: Playback) {
        self.playback = playback;
    }

    /// One pass through every frame, in seconds: the sum of the
    /// durations.
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.ends[self.ends.len() - 1]
    }

    /// One cycle of the playback, in seconds: [`Flipbook::duration`],
    /// except for [`Playback::PingPong`], whose cycle also walks back
    /// through the frames between the ends.
    #[must_use]
    pub fn cycle(&self) -> f32 {
        let n = self.ends.len();
        if self.playback == Playback::PingPong && n > 2 {
            self.ends[n - 1] + (self.ends[n - 2] - self.ends[0])
        } else {
            self.duration()
        }
    }

    /// The frame showing `time` seconds after the playback started at
    /// normal speed: looping playbacks wrap, the others hold their last
    /// frame. A negative or NaN time is the start. For stateless
    /// animation driven by a global clock.
    #[must_use]
    pub fn frame_at(&self, time: f32) -> usize {
        self.locate(self.normalise(time)).0
    }

    /// `time` brought onto the timeline: wrapped into one cycle for a
    /// looping playback, held inside one pass otherwise.
    fn normalise(&self, time: f32) -> f32 {
        if time.is_nan() || time <= 0.0 {
            return 0.0;
        }
        if self.playback.loops() {
            let cycle = self.cycle();
            if time.is_finite() { time % cycle } else { 0.0 }
        } else {
            time.min(self.duration())
        }
    }

    /// The length of the frame sequence one cycle walks: the frames,
    /// plus the way back for [`Playback::PingPong`].
    fn steps_per_cycle(&self) -> usize {
        let n = self.frames.len();
        if self.playback == Playback::PingPong && n > 2 {
            2 * n - 2
        } else {
            n
        }
    }

    /// The frame showing a forward-pass time `t`: the first whose end is
    /// past it.
    fn forward(&self, t: f32) -> usize {
        self.ends
            .partition_point(|&end| end <= t)
            .min(self.ends.len() - 1)
    }

    /// The frame showing when walking backwards, `v` seconds from the
    /// start of a forward pass: the first whose end is at or past it.
    fn backward(&self, v: f32) -> usize {
        self.ends
            .partition_point(|&end| end < v)
            .min(self.ends.len() - 1)
    }

    /// The frame and its step in the cycle's sequence at timeline
    /// position `u`, which lies in one cycle.
    fn locate(&self, u: f32) -> (usize, usize) {
        let n = self.frames.len();
        let pass = self.duration();
        if self.playback.reversed() {
            let frame = self.backward(pass - u);
            (frame, n - 1 - frame)
        } else if self.playback == Playback::PingPong && n > 2 && u >= pass {
            // The way back walks frames n-2 down to 1.
            let frame = self.backward(self.ends[n - 2] - (u - pass)).clamp(1, n - 2);
            (frame, 2 * n - 2 - frame)
        } else {
            let frame = self.forward(u);
            (frame, frame)
        }
    }

    /// Where on the timeline frame `index` starts.
    fn start_of(&self, index: usize) -> f32 {
        let index = index.min(self.frames.len() - 1);
        if self.playback.reversed() {
            self.duration() - self.ends[index]
        } else if index == 0 {
            0.0
        } else {
            self.ends[index - 1]
        }
    }
}

/// What one [`FlipbookPlayer::advance`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Advance {
    /// The frame showing before the advance.
    pub from: usize,
    /// The frame showing after it.
    pub to: usize,
    /// How many whole cycles wrapped during it (a ping-pong cycle is
    /// there and back). Zero for playbacks that finish.
    pub loops: u32,
    /// Whether this advance reached the end of a playback that finishes.
    /// True exactly once per play-through.
    pub finished: bool,
    /// Whether `from` counts as entered: the first advance after a
    /// start or restart.
    start: bool,
    /// The step in the cycle's sequence the advance started at.
    from_step: usize,
    /// How many frame changes the advance walked through.
    steps: u64,
    /// The length of the cycle's sequence.
    cycle_steps: usize,
    /// The book's frame count.
    frames: usize,
    /// The book's playback at the time.
    playback: Playback,
}

impl Advance {
    /// Whether this advance entered `frame`: walked onto it from
    /// another frame (or started on it). Exact however large the step:
    /// a step crossing several frames enters each of them, and one
    /// crossing a whole cycle enters every frame. Frame events hang off
    /// this.
    #[must_use]
    pub fn entered(&self, frame: usize) -> bool {
        if frame >= self.frames {
            return false;
        }
        if self.start && frame == self.from {
            return true;
        }
        if self.steps == 0 {
            return false;
        }
        let cycle = self.cycle_steps;
        if self.steps >= cycle as u64 {
            return true;
        }
        // A sequence position is entered when it lies 1..=steps ahead.
        let reached = |position: usize| {
            let ahead = (position + cycle - self.from_step) % cycle;
            ahead != 0 && ahead as u64 <= self.steps
        };
        let last = self.frames - 1;
        match self.playback {
            Playback::Once | Playback::Loop => reached(frame),
            Playback::Reverse | Playback::LoopReverse => reached(last - frame),
            Playback::PingPong => {
                reached(frame) || (frame > 0 && frame < last && reached(2 * last - frame))
            }
        }
    }

    /// Whether any frame was entered, even if the same frame shows
    /// after whole cycles.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.start || self.steps > 0
    }
}

/// Plays a [`Flipbook`]: a time on its timeline, a speed, and whether it
/// is running. Holds no reference to the book, so one book serves any
/// number of players and a player can be pointed at another book (call
/// [`FlipbookPlayer::restart`] when switching animations).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlipbookPlayer {
    /// Seconds along the playback timeline, inside one cycle.
    time: f32,
    /// Playback rate multiplier, non-negative.
    speed: f32,
    /// Whether advances move the time.
    playing: bool,
    /// Whether a playback that finishes has reached its end.
    finished: bool,
    /// Whether the next advance reports the current frame as entered.
    fresh: bool,
}

impl Default for FlipbookPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl FlipbookPlayer {
    /// A player at the start, playing at normal speed. Its first advance
    /// reports the first frame as entered.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            time: 0.0,
            speed: 1.0,
            playing: true,
            finished: false,
            fresh: true,
        }
    }

    /// Resume playing. A finished player starts again from the
    /// beginning.
    pub fn play(&mut self) {
        if self.finished {
            self.restart();
        } else {
            self.playing = true;
        }
    }

    /// Stop advancing, keeping the current frame.
    pub fn pause(&mut self) {
        self.playing = false;
    }

    /// Whether advances move the animation on. False when paused and
    /// once a playback that finishes has finished.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// Whether a playback that finishes has reached its end.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// Back to the start and playing; the next advance reports the
    /// first frame as entered.
    pub fn restart(&mut self) {
        self.time = 0.0;
        self.playing = true;
        self.finished = false;
        self.fresh = true;
    }

    /// Set the playback rate: `1.0` is authored speed, `2.0` double,
    /// `0.0` frozen. A negative or non-finite speed is taken as zero;
    /// play backwards with a reversed [`Playback`].
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = if speed.is_finite() {
            speed.max(0.0)
        } else {
            0.0
        };
    }

    /// The playback rate multiplier.
    #[must_use]
    pub const fn speed(&self) -> f32 {
        self.speed
    }

    /// Seconds along the playback timeline, inside one cycle.
    #[must_use]
    pub const fn time(&self) -> f32 {
        self.time
    }

    /// Jump to `time` seconds along `book`'s playback timeline: looping
    /// playbacks wrap, the others hold their end. Seeking enters
    /// nothing, not even the frame sought: the next advance reports only
    /// frames it walks onto. A
    /// finished player seeking stays stopped until [`FlipbookPlayer::play`].
    pub fn seek(&mut self, book: &Flipbook, time: f32) {
        self.time = book.normalise(time);
        self.finished = false;
        self.fresh = false;
    }

    /// Jump to the start of frame `index` of `book` (clamped to the last
    /// frame), on the forward pass for [`Playback::PingPong`]. Enters
    /// nothing, like [`FlipbookPlayer::seek`].
    pub fn seek_frame(&mut self, book: &Flipbook, index: usize) {
        self.time = book.start_of(index);
        self.finished = false;
        self.fresh = false;
    }

    /// Advance by `dt` seconds of game time (scaled by the speed) and
    /// report what happened. A paused or finished player does not move
    /// and reports nothing entered. A negative or NaN `dt` does not
    /// move.
    pub fn advance(&mut self, book: &Flipbook, dt: f32) -> Advance {
        let (from, from_step) = book.locate(book.normalise(self.time));
        let mut report = Advance {
            from,
            to: from,
            loops: 0,
            finished: false,
            start: false,
            from_step,
            steps: 0,
            cycle_steps: book.steps_per_cycle(),
            frames: book.len(),
            playback: book.playback(),
        };
        if !self.playing {
            return report;
        }
        report.start = core::mem::take(&mut self.fresh);
        // NaN (an infinite `dt` at zero speed) and negative steps stay
        // put; an infinite step finishes or enters every frame.
        let step = dt * self.speed;
        let step = if step > 0.0 { step } else { 0.0 };
        let total = book.normalise(self.time) + step;
        let mut loops = 0.0;
        if book.playback().loops() {
            let cycle = book.cycle();
            let wrapped = if total.is_finite() {
                total % cycle
            } else {
                0.0
            };
            loops = ((total - wrapped) / cycle).round();
            self.time = wrapped;
        } else if total >= book.duration() {
            self.time = book.duration();
            self.finished = true;
            self.playing = false;
            report.finished = true;
        } else {
            self.time = total;
        }
        let (to, to_step) = book.locate(self.time);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a whole, non-negative loop count; past u32 it saturates, and any count past one cycle already enters every frame"
        )]
        let (loops, cycles) = (loops as u32, loops as u64);
        let walked = u128::from(cycles) * report.cycle_steps as u128 + to_step as u128;
        report.to = to;
        report.loops = loops;
        report.steps = u64::try_from(walked.saturating_sub(from_step as u128)).unwrap_or(u64::MAX);
        report
    }

    /// The frame of `book` showing now.
    #[must_use]
    pub fn frame(&self, book: &Flipbook) -> usize {
        book.frame_at(self.time)
    }

    /// The atlas texels of the frame showing now.
    #[must_use]
    pub fn region(&self, book: &Flipbook) -> SubRegion {
        book.frames[self.frame(book)].region
    }

    /// The trim offset of the frame showing now, in texels (see
    /// [`FlipFrame::offset`]).
    #[must_use]
    pub fn offset(&self, book: &Flipbook) -> Vec2 {
        book.frames[self.frame(book)].offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(count: u32, playback: Playback) -> Flipbook {
        let first = Region {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        };
        Flipbook::from_grid(first, 4, count, 10.0, playback).unwrap()
    }

    /// The frames shown after each of `steps` advances of a tenth of a
    /// second, each sampled half a frame in.
    fn walk(book: &Flipbook, steps: usize) -> Vec<usize> {
        let mut player = FlipbookPlayer::new();
        player.advance(book, 0.05);
        (0..steps)
            .map(|_| {
                let frame = player.frame(book);
                player.advance(book, 0.1);
                frame
            })
            .collect()
    }

    #[test]
    fn modes_play_their_sequences() {
        assert_eq!(walk(&book(3, Playback::Loop), 7), [0, 1, 2, 0, 1, 2, 0]);
        assert_eq!(
            walk(&book(4, Playback::PingPong), 9),
            [0, 1, 2, 3, 2, 1, 0, 1, 2]
        );
        assert_eq!(walk(&book(3, Playback::LoopReverse), 5), [2, 1, 0, 2, 1]);
        assert_eq!(walk(&book(3, Playback::Once), 5), [0, 1, 2, 2, 2]);
        assert_eq!(walk(&book(3, Playback::Reverse), 5), [2, 1, 0, 0, 0]);
    }

    #[test]
    fn grid_lays_frames_in_rows() {
        let first = Region {
            x: 8,
            y: 4,
            width: 16,
            height: 32,
        };
        let book = Flipbook::from_grid_spaced(first, 3, 5, [2, 1], 12.0, Playback::Loop).unwrap();
        assert_eq!(
            book.frame(4).unwrap().region,
            SubRegion::from(Region {
                x: 26,
                y: 37,
                ..first
            })
        );
        assert!((book.duration() - 5.0 / 12.0).abs() < 1e-6);
        assert!(Flipbook::from_grid(first, 0, 5, 12.0, Playback::Loop).is_none());
        assert!(Flipbook::new(&[FlipFrame::new(first, 0.0)], Playback::Loop).is_none());
        assert!(Flipbook::new(&[], Playback::Loop).is_none());
    }

    #[test]
    fn a_large_step_enters_every_frame_it_crosses() {
        let book = book(6, Playback::Loop);
        let mut player = FlipbookPlayer::new();
        let first = player.advance(&book, 0.05);
        assert!(first.entered(0) && !first.entered(1));
        player.seek_frame(&book, 4);
        // From frame 4 across the wrap to frame 1: enters 5, 0, 1.
        let step = player.advance(&book, 0.35);
        assert_eq!((step.from, step.to, step.loops), (4, 1, 1));
        let entered: Vec<usize> = (0..6).filter(|&f| step.entered(f)).collect();
        assert_eq!(entered, [0, 1, 5]);
        // A step longer than a cycle enters everything, the start too.
        let big = player.advance(&book, 1.0);
        assert!((0..6).all(|f| big.entered(f)) && big.loops == 1);
    }

    #[test]
    fn ping_pong_enters_middle_frames_on_the_way_back() {
        let book = book(4, Playback::PingPong);
        let mut player = FlipbookPlayer::new();
        player.seek(&book, 0.35);
        // Frame 3 to frame 1 on the way back: enters 2 then 1.
        let step = player.advance(&book, 0.2);
        assert_eq!((step.from, step.to), (3, 1));
        assert!(step.entered(2) && step.entered(1) && !step.entered(0) && !step.entered(3));
    }

    #[test]
    fn once_finishes_exactly_once_and_holds() {
        let book = book(3, Playback::Reverse);
        let mut player = FlipbookPlayer::new();
        let end = player.advance(&book, 10.0);
        assert!(end.finished && end.entered(0) && end.entered(1) && end.to == 0);
        assert!(player.is_finished() && !player.is_playing());
        let after = player.advance(&book, 1.0);
        assert!(!after.finished && !after.changed());
        player.play();
        assert!(!player.is_finished() && player.frame(&book) == 2);
    }
}
