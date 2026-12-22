//! Frame-advantage estimation against one remote peer.
//!
//! Every datagram carries the sender's current frame. When one arrives,
//! this side's sample is `local frame - remote frame`: how far this
//! peer's frame counter is past the last one it heard. One-way latency
//! inflates that sample by the same amount on both sides of a symmetric
//! path, so half the difference between this side's average and the
//! remote's own reported average is this peer's lead with the latency
//! cancelled out. A positive lead means this peer runs ahead and should
//! wait; the remote computes the same lead with the opposite sign.

use renew_fixed::Digest;

/// Samples averaged per remote peer.
pub const TIME_SYNC_WINDOW: usize = 32;

/// Samples needed before a lead is reported at all.
const MIN_SAMPLES: usize = 8;

/// `numerator / denominator`, rounded half up; `denominator` is positive.
fn div_round(numerator: i64, denominator: i64) -> i64 {
    numerator
        .saturating_mul(2)
        .saturating_add(denominator)
        .checked_div_euclid(denominator.saturating_mul(2))
        .unwrap_or(0)
}

/// A wide value pinned into `i32`.
fn pin_i32(value: i64) -> i32 {
    i32::try_from(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0)
}

/// `local - remote`, as a signed frame count pinned into `i32`.
fn frame_difference(local: u64, remote: u64) -> i32 {
    let local = i64::try_from(local).unwrap_or(i64::MAX);
    let remote = i64::try_from(remote).unwrap_or(i64::MAX);
    pin_i32(local.saturating_sub(remote))
}

/// The sliding window of advantage samples for one remote peer.
#[derive(Clone, Copy, Debug)]
pub(super) struct TimeSync {
    samples: [i32; TIME_SYNC_WINDOW],
    next: usize,
    count: usize,
    sum: i64,
    remote_average: i32,
    newest_remote_frame: Option<u64>,
}

impl TimeSync {
    pub(super) const fn new() -> Self {
        Self {
            samples: [0; TIME_SYNC_WINDOW],
            next: 0,
            count: 0,
            sum: 0,
            remote_average: 0,
            newest_remote_frame: None,
        }
    }

    /// Records a datagram from the remote that was at `remote_frame` and
    /// reported `remote_average` as its own smoothed advantage. A datagram
    /// older than one already seen is stale and ignored.
    pub(super) fn observe(&mut self, local_frame: u64, remote_frame: u64, remote_average: i16) {
        if self
            .newest_remote_frame
            .is_some_and(|newest| remote_frame < newest)
        {
            return;
        }
        self.newest_remote_frame = Some(remote_frame);
        self.remote_average = i32::from(remote_average);
        let sample = frame_difference(local_frame, remote_frame);
        if let Some(slot) = self.samples.get_mut(self.next) {
            self.sum = self
                .sum
                .saturating_sub(i64::from(*slot))
                .saturating_add(i64::from(sample));
            *slot = sample;
        }
        let next = self.next.saturating_add(1);
        self.next = if next >= TIME_SYNC_WINDOW { 0 } else { next };
        self.count = self.count.saturating_add(1).min(TIME_SYNC_WINDOW);
    }

    /// This side's smoothed advantage, rounded, once any sample exists.
    pub(super) fn local_average(&self) -> Option<i32> {
        let count = i64::try_from(self.count).ok().filter(|count| *count > 0)?;
        Some(pin_i32(div_round(self.sum, count)))
    }

    /// The local average pinned into the datagram's field.
    pub(super) fn reported(&self) -> i16 {
        let average = self.local_average().unwrap_or(0);
        i16::try_from(average.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
    }

    /// This peer's lead over the remote in frames, rounded, once enough
    /// samples exist.
    pub(super) fn lead(&self) -> Option<i32> {
        if self.count < MIN_SAMPLES {
            return None;
        }
        let count = i64::try_from(self.count).ok()?;
        let excess = self
            .sum
            .saturating_sub(i64::from(self.remote_average).saturating_mul(count));
        Some(pin_i32(div_round(excess, count.saturating_mul(2))))
    }

    /// Folds the window into a session digest, oldest slot first.
    pub(super) fn fold(&self, digest: &mut Digest) {
        for sample in self.samples {
            digest.write_i32(sample);
        }
        digest.write_len(self.next);
        digest.write_len(self.count);
        digest.write_i32(self.remote_average);
        match self.newest_remote_frame {
            Some(frame) => {
                digest.write_bool(true);
                digest.write_u64(frame);
            }
            None => digest.write_bool(false),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects)]

    use super::*;

    #[test]
    fn latency_cancels_and_the_lead_survives() {
        // This side is 6 frames ahead of the remote, and each datagram is
        // 2 frames old on arrival: every local sample reads 8 and the
        // remote's reads -4.
        let mut sync = TimeSync::new();
        for tick in 0..40u64 {
            sync.observe(tick + 108, tick + 100, -4);
        }
        assert_eq!(sync.local_average(), Some(8));
        assert_eq!(sync.lead(), Some(6));
        assert_eq!(sync.reported(), 8);
    }

    #[test]
    fn no_lead_before_enough_samples_and_stale_datagrams_are_ignored() {
        let mut sync = TimeSync::new();
        sync.observe(10, 9, 1);
        assert_eq!(sync.lead(), None);
        assert_eq!(sync.local_average(), Some(1));
        sync.observe(10, 3, 1);
        assert_eq!(sync.local_average(), Some(1), "an older frame is stale");
    }

    #[test]
    fn rounding_is_half_up() {
        assert_eq!(div_round(3, 2), 2);
        assert_eq!(div_round(-3, 2), -1);
        assert_eq!(div_round(5, 4), 1);
        assert_eq!(div_round(-7, 2), -3);
    }
}
