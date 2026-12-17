//! Rumble: simple effects, mixed per player and routed to their pad.

use renew_event::{GamepadId, RumbleRequest};

use crate::digest::{Digest, Fnv};
use crate::q16::{self, ONE};

/// How long each request asks the motors to run. Requests are repeated
/// while an effect plays, so this is only how long a motor outlives a
/// caller that stops ticking — short enough that a pause is not felt.
const KEEP_ALIVE_MS: u32 = 250;
/// How often a steady level is asked for again.
const RESEND_MICROS: u64 = 100_000;
/// The most effects one player can have playing; the oldest is dropped.
const MAX_PLAYING: usize = 8;

/// Something for a controller's motors to do.
///
/// Strengths are 0 to 65535. `low` is the low-frequency motor — the
/// heavy one, a thud — and `high` the high-frequency one, a buzz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RumbleEffect {
    /// A steady level for a time.
    Constant {
        /// Low-frequency motor strength.
        low: u16,
        /// High-frequency motor strength.
        high: u16,
        /// How long, in milliseconds.
        ms: u32,
    },
    /// On and off, `count` times.
    Pulse {
        /// Low-frequency motor strength while on.
        low: u16,
        /// High-frequency motor strength while on.
        high: u16,
        /// How long each pulse lasts, in milliseconds.
        on_ms: u32,
        /// How long the gap between pulses lasts, in milliseconds.
        off_ms: u32,
        /// How many pulses.
        count: u16,
    },
    /// Starts at the given strengths and dies away to nothing, quickly at
    /// first and then slowly: an impact.
    Decay {
        /// Low-frequency motor strength at the start.
        low: u16,
        /// High-frequency motor strength at the start.
        high: u16,
        /// How long the whole effect lasts, in milliseconds.
        ms: u32,
    },
}

const fn micros(ms: u32) -> u64 {
    ms as u64 * 1000
}

/// `strength * factor`, where `factor` is Q16.16 between 0 and one.
fn scaled(strength: u16, factor: i32) -> u16 {
    let product = (i64::from(strength) * i64::from(factor.clamp(0, ONE))) >> 16;
    u16::try_from(product).unwrap_or(u16::MAX)
}

impl RumbleEffect {
    /// The motor strengths `elapsed` microseconds in, or `None` once the
    /// effect is over.
    fn level(self, elapsed: u64) -> Option<(u16, u16)> {
        match self {
            Self::Constant { low, high, ms } => (elapsed < micros(ms)).then_some((low, high)),
            Self::Pulse {
                low,
                high,
                on_ms,
                off_ms,
                count,
            } => {
                let (on, off) = (micros(on_ms), micros(off_ms));
                let period = on + off;
                // The last pulse is not followed by a gap.
                let total = (period * u64::from(count)).saturating_sub(off);
                if on == 0 || elapsed >= total {
                    return None;
                }
                Some(if elapsed % period < on {
                    (low, high)
                } else {
                    (0, 0)
                })
            }
            Self::Decay { low, high, ms } => {
                let total = micros(ms);
                if elapsed >= total {
                    return None;
                }
                // What is left, squared: fast at first, then a tail.
                let left = i32::try_from((total - elapsed) * 65_536 / total).unwrap_or(ONE);
                let factor = q16::mul(left, left);
                Some((scaled(low, factor), scaled(high, factor)))
            }
        }
    }
}

/// Queue `request`, replacing any request for the same pad not yet
/// drained: only the latest state of a motor matters, so the queue holds
/// at most one request per pad however long it goes undrained.
fn push_latest(out: &mut Vec<RumbleRequest>, request: RumbleRequest) {
    out.retain(|queued| queued.pad != request.pad);
    out.push(request);
}

/// One player's rumble: what is playing and what was last asked for.
#[derive(Debug, Clone)]
pub(crate) struct RumbleState {
    playing: Vec<(RumbleEffect, u64)>,
    /// The player's intensity setting, Q16.16 from 0 to one.
    pub(crate) scale: i32,
    sent: (u16, u16),
    sent_pad: Option<GamepadId>,
    since_sent: u64,
}

impl Default for RumbleState {
    fn default() -> Self {
        Self {
            playing: Vec::with_capacity(MAX_PLAYING),
            scale: ONE,
            sent: (0, 0),
            sent_pad: None,
            since_sent: 0,
        }
    }
}

impl RumbleState {
    pub(crate) fn play(&mut self, effect: RumbleEffect) {
        if self.playing.len() >= MAX_PLAYING {
            self.playing.remove(0);
        }
        self.playing.push((effect, 0));
    }

    pub(crate) fn stop(&mut self) {
        self.playing.clear();
    }

    /// Advance by one tick and queue whatever the motors of `pad` need to
    /// be told. With no pad the effects still run their course, silently.
    pub(crate) fn tick(
        &mut self,
        dt_micros: u32,
        pad: Option<GamepadId>,
        out: &mut Vec<RumbleRequest>,
    ) {
        let mut mix = (0u16, 0u16);
        self.playing.retain_mut(|(effect, elapsed)| {
            let Some((low, high)) = effect.level(*elapsed) else {
                return false;
            };
            mix = (mix.0.max(low), mix.1.max(high));
            *elapsed += u64::from(dt_micros);
            true
        });
        let mix = if pad.is_some() {
            (scaled(mix.0, self.scale), scaled(mix.1, self.scale))
        } else {
            (0, 0)
        };
        // The player picked up a different pad: quiet the one put down.
        if self.sent_pad != pad {
            if let Some(old) = self.sent_pad
                && self.sent != (0, 0)
            {
                push_latest(out, RumbleRequest::stop(old));
            }
            self.sent = (0, 0);
            self.sent_pad = pad;
        }
        self.since_sent += u64::from(dt_micros);
        let Some(pad) = pad else {
            return;
        };
        let changed = mix != self.sent;
        let stale = mix != (0, 0) && self.since_sent >= RESEND_MICROS;
        if changed || stale {
            push_latest(
                out,
                RumbleRequest {
                    pad,
                    low: mix.0,
                    high: mix.1,
                    duration_ms: if mix == (0, 0) { 0 } else { KEEP_ALIVE_MS },
                },
            );
            self.sent = mix;
            self.since_sent = 0;
        }
    }
}

impl Digest for RumbleEffect {
    fn feed(&self, hasher: &mut Fnv) {
        match *self {
            Self::Constant { low, high, ms } => {
                hasher.tag(0);
                [low, high].feed(hasher);
                ms.feed(hasher);
            }
            Self::Pulse {
                low,
                high,
                on_ms,
                off_ms,
                count,
            } => {
                hasher.tag(1);
                [low, high, count].feed(hasher);
                [on_ms, off_ms].feed(hasher);
            }
            Self::Decay { low, high, ms } => {
                hasher.tag(2);
                [low, high].feed(hasher);
                ms.feed(hasher);
            }
        }
    }
}

impl Digest for RumbleState {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            playing,
            scale,
            sent,
            sent_pad,
            since_sent,
        } = self;
        playing.feed(hasher);
        scale.feed(hasher);
        sent.feed(hasher);
        sent_pad.feed(hasher);
        since_sent.feed(hasher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_have_the_shapes_they_claim() {
        let constant = RumbleEffect::Constant {
            low: 100,
            high: 200,
            ms: 50,
        };
        assert_eq!(constant.level(0), Some((100, 200)));
        assert_eq!(constant.level(49_999), Some((100, 200)));
        assert_eq!(constant.level(50_000), None);

        let pulse = RumbleEffect::Pulse {
            low: 500,
            high: 0,
            on_ms: 10,
            off_ms: 20,
            count: 2,
        };
        assert_eq!(pulse.level(5_000), Some((500, 0)));
        assert_eq!(pulse.level(15_000), Some((0, 0)));
        assert_eq!(pulse.level(35_000), Some((500, 0)));
        // Two pulses and one gap: 40 ms.
        assert_eq!(pulse.level(40_000), None);

        let decay = RumbleEffect::Decay {
            low: 40_000,
            high: 0,
            ms: 100,
        };
        assert_eq!(decay.level(0), Some((40_000, 0)));
        // Half way through, a quarter of the strength is left.
        assert_eq!(decay.level(50_000), Some((10_000, 0)));
        assert_eq!(decay.level(100_000), None);
    }

    #[test]
    fn a_player_s_effects_are_mixed_sent_on_change_and_stopped() {
        let pad = GamepadId(1);
        let mut state = RumbleState::default();
        let mut out = Vec::new();
        state.play(RumbleEffect::Constant {
            low: 1000,
            high: 0,
            ms: 30,
        });
        state.play(RumbleEffect::Constant {
            low: 400,
            high: 900,
            ms: 10,
        });
        let mut step = |state: &mut RumbleState, pad: Option<GamepadId>| {
            state.tick(10_000, pad, &mut out);
            core::mem::take(&mut out)
        };
        let sent = step(&mut state, Some(pad));
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].pad, sent[0].low, sent[0].high), (pad, 1000, 900));
        assert!(sent[0].duration_ms > 0);
        // The short effect ends: the mix changes and is sent again.
        let sent = step(&mut state, Some(pad));
        assert_eq!((sent[0].low, sent[0].high), (1000, 0));
        // Nothing changes: nothing is sent.
        assert_eq!(step(&mut state, Some(pad)).len(), 0);
        // Everything is over: one stop, then silence.
        assert_eq!(step(&mut state, Some(pad)), [RumbleRequest::stop(pad)]);
        assert_eq!(step(&mut state, Some(pad)).len(), 0);
        // Half intensity halves what is asked for.
        state.scale = ONE / 2;
        state.play(RumbleEffect::Constant {
            low: 1000,
            high: 1000,
            ms: 30,
        });
        let sent = step(&mut state, Some(pad));
        assert_eq!((sent[0].low, sent[0].high), (500, 500));
        // The pad is put down mid-effect: it is told to stop.
        assert_eq!(step(&mut state, None), [RumbleRequest::stop(pad)]);
    }

    #[test]
    fn undrained_requests_never_pile_up() {
        let pad = GamepadId(0);
        let mut state = RumbleState::default();
        let mut out = Vec::new();
        for _ in 0..10_000 {
            state.play(RumbleEffect::Pulse {
                low: 1000,
                high: 1000,
                on_ms: 10,
                off_ms: 10,
                count: 1000,
            });
            state.tick(10_000, Some(pad), &mut out);
        }
        assert!(out.len() <= 1, "{}", out.len());
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::assert_all_distinct;

    #[test]
    fn stopping_ends_every_playing_effect() {
        let mut state = RumbleState::default();
        state.play(RumbleEffect::Constant {
            low: 1,
            high: 1,
            ms: 1000,
        });
        state.play(RumbleEffect::Decay {
            low: 1,
            high: 1,
            ms: 1000,
        });
        assert_eq!(state.playing.len(), 2);
        state.stop();
        assert_eq!(state.playing.len(), 0);
    }

    #[test]
    fn every_effect_and_every_setting_has_its_own_digest() {
        assert_all_distinct(&[
            RumbleEffect::Constant {
                low: 1,
                high: 2,
                ms: 3,
            },
            RumbleEffect::Constant {
                low: 2,
                high: 1,
                ms: 3,
            },
            RumbleEffect::Decay {
                low: 1,
                high: 2,
                ms: 3,
            },
            RumbleEffect::Pulse {
                low: 1,
                high: 2,
                on_ms: 3,
                off_ms: 4,
                count: 5,
            },
            RumbleEffect::Pulse {
                low: 1,
                high: 2,
                on_ms: 3,
                off_ms: 4,
                count: 6,
            },
        ]);
    }
}
