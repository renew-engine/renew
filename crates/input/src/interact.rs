//! Interactions: what a control has to do for its action to fire.

use crate::digest::{Digest, Fnv};
use crate::q16::ONE;

/// The pattern of presses that fires an action.
///
/// Every binding has one. An action *fires* on a single tick; whether it
/// then also counts as *held* depends on the pattern and is noted on each.
/// Durations are in milliseconds and are measured in the time the caller
/// passes to the tick, never by a clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Interaction {
    /// Fires on the tick the control goes down; held for as long as it
    /// stays down.
    #[default]
    Press,
    /// Fires on the tick the control comes up; never held.
    Release,
    /// Fires once the control has been down for this long, and is held
    /// from then until it comes up. Let go early and nothing happens.
    Hold {
        /// How long the control must stay down.
        ms: u32,
    },
    /// Fires when the control comes up, if it was down for less than
    /// this; never held. The quick-press half of a tap-or-hold pair: with
    /// the same threshold as a [`Interaction::Hold`], exactly one of the
    /// two fires for any press.
    Tap {
        /// A press this long or longer is not a tap.
        max_ms: u32,
    },
    /// Fires on the second press of two quick ones, and is held while
    /// that second press stays down.
    DoubleTap {
        /// The longest the first press may last.
        max_tap_ms: u32,
        /// The longest pause allowed between the first release and the
        /// second press.
        max_gap_ms: u32,
    },
    /// Fires on the press that turns it on and stays held until the next
    /// press turns it off: a hold made into a switch, for players who
    /// cannot or would rather not keep a button down. Turned off when
    /// its map stops listening.
    Toggle,
    /// Fires on the tick the control goes down, again after a delay,
    /// and then at a steady interval for as long as it stays down; held
    /// throughout. What a menu wants from a held direction. At most one
    /// firing per tick.
    Repeat {
        /// How long the control must stay down before it repeats.
        delay_ms: u32,
        /// The time between repeats after that.
        interval_ms: u32,
    },
}

/// Where one binding's interaction has got to.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InteractState {
    down: bool,
    /// How long the control has been down, as of the last tick it was.
    down_micros: u64,
    /// `Hold`: this press has already fired. `DoubleTap`: this press is
    /// the second one. `Toggle`: switched on.
    fired: bool,
    /// `DoubleTap`: a first tap has completed.
    tapped: bool,
    /// `DoubleTap`: how long ago the first tap ended.
    since_tap_micros: u64,
    /// `Repeat`: how long the control must have been down to fire again.
    next_repeat_micros: u64,
}

/// What one tick of an interaction produced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// The pattern completed on this tick.
    pub(crate) fired: bool,
    /// The pattern counts as held.
    pub(crate) held: bool,
    /// How far along a timed pattern is, 0 to `ONE`; `ONE` while held.
    pub(crate) progress: i32,
}

const fn micros(ms: u32) -> u64 {
    ms as u64 * 1000
}

impl InteractState {
    /// Whether the control was down on the last tick.
    pub(crate) const fn is_down(&self) -> bool {
        self.down
    }

    /// Advance by one tick in which the control was `down`.
    pub(crate) fn step(&mut self, interaction: Interaction, down: bool, dt_micros: u32) -> Outcome {
        let pressed = down && !self.down;
        let released = !down && self.down;
        if pressed {
            self.down_micros = 0;
        } else if down {
            self.down_micros = self.down_micros.saturating_add(u64::from(dt_micros));
        }
        self.down = down;
        let held_for = self.down_micros;
        match interaction {
            Interaction::Press => Outcome {
                fired: pressed,
                held: down,
                progress: if down { ONE } else { 0 },
            },
            Interaction::Release => Outcome {
                fired: released,
                held: false,
                progress: 0,
            },
            Interaction::Hold { ms } => {
                let need = micros(ms);
                if !down || pressed {
                    self.fired = false;
                }
                let fired = down && !self.fired && held_for >= need;
                self.fired |= fired;
                let progress = if !down {
                    0
                } else if held_for >= need {
                    ONE
                } else {
                    // Below `need`, so the quotient is below one.
                    i32::try_from(u128::from(held_for) * 65_536 / u128::from(need)).unwrap_or(ONE)
                };
                Outcome {
                    fired,
                    held: down && self.fired,
                    progress,
                }
            }
            Interaction::Tap { max_ms } => Outcome {
                // Strict, where a hold's threshold is inclusive.
                fired: released && held_for < micros(max_ms),
                held: false,
                progress: 0,
            },
            Interaction::DoubleTap {
                max_tap_ms,
                max_gap_ms,
            } => {
                if self.tapped {
                    self.since_tap_micros =
                        self.since_tap_micros.saturating_add(u64::from(dt_micros));
                }
                let mut fired = false;
                if pressed {
                    fired = self.tapped && self.since_tap_micros <= micros(max_gap_ms);
                    self.fired = fired;
                    self.tapped = false;
                }
                if released {
                    self.tapped = !self.fired && held_for <= micros(max_tap_ms);
                    self.since_tap_micros = 0;
                    self.fired = false;
                }
                Outcome {
                    fired,
                    held: down && self.fired,
                    progress: if down && self.fired { ONE } else { 0 },
                }
            }
            Interaction::Toggle => {
                if pressed {
                    self.fired = !self.fired;
                }
                Outcome {
                    fired: pressed && self.fired,
                    held: self.fired,
                    progress: if self.fired { ONE } else { 0 },
                }
            }
            Interaction::Repeat {
                delay_ms,
                interval_ms,
            } => {
                let mut fired = pressed;
                if pressed {
                    self.next_repeat_micros = micros(delay_ms);
                } else if down && held_for >= self.next_repeat_micros {
                    fired = true;
                    self.next_repeat_micros = self
                        .next_repeat_micros
                        .saturating_add(micros(interval_ms).max(1));
                }
                Outcome {
                    fired,
                    held: down,
                    progress: if down { ONE } else { 0 },
                }
            }
        }
    }
}

impl Digest for Interaction {
    fn feed(&self, hasher: &mut Fnv) {
        match *self {
            Self::Press => hasher.tag(0),
            Self::Release => hasher.tag(1),
            Self::Hold { ms } => {
                hasher.tag(2);
                ms.feed(hasher);
            }
            Self::Tap { max_ms } => {
                hasher.tag(3);
                max_ms.feed(hasher);
            }
            Self::DoubleTap {
                max_tap_ms,
                max_gap_ms,
            } => {
                hasher.tag(4);
                [max_tap_ms, max_gap_ms].feed(hasher);
            }
            Self::Toggle => hasher.tag(5),
            Self::Repeat {
                delay_ms,
                interval_ms,
            } => {
                hasher.tag(6);
                [delay_ms, interval_ms].feed(hasher);
            }
        }
    }
}

impl Digest for InteractState {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            down,
            down_micros,
            fired,
            tapped,
            since_tap_micros,
            next_repeat_micros,
        } = self;
        for flag in [down, fired, tapped] {
            flag.feed(hasher);
        }
        for time in [down_micros, since_tap_micros, next_repeat_micros] {
            time.feed(hasher);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten-millisecond ticks.
    const TICK: u32 = 10_000;

    /// Run a pattern of down/up ticks and collect the ticks that fired.
    fn fired_at(interaction: Interaction, pattern: &[bool]) -> Vec<usize> {
        let mut state = InteractState::default();
        pattern
            .iter()
            .enumerate()
            .filter_map(|(tick, down)| state.step(interaction, *down, TICK).fired.then_some(tick))
            .collect()
    }

    /// `down` ticks down, then `up` ticks up.
    fn press(down: usize, up: usize) -> Vec<bool> {
        let mut pattern = vec![true; down];
        pattern.extend(vec![false; up]);
        pattern
    }

    #[test]
    fn press_and_release_fire_on_their_edges() {
        let pattern = press(3, 2);
        assert_eq!(fired_at(Interaction::Press, &pattern), vec![0]);
        assert_eq!(fired_at(Interaction::Release, &pattern), vec![3]);
    }

    #[test]
    fn hold_fires_once_after_its_time_and_not_on_an_early_release() {
        let hold = Interaction::Hold { ms: 50 };
        // Down on tick 0, so 50 ms have passed on tick 5.
        assert_eq!(fired_at(hold, &press(10, 2)), vec![5]);
        assert_eq!(fired_at(hold, &press(4, 5)), Vec::<usize>::new());
        // Held only from the moment it fired, and progress climbs to it.
        let mut state = InteractState::default();
        let outcomes: Vec<Outcome> = (0..7).map(|_| state.step(hold, true, TICK)).collect();
        assert!(!outcomes[4].held && outcomes[5].held && outcomes[6].held);
        assert_eq!(outcomes[0].progress, 0);
        assert!(outcomes[2].progress > outcomes[1].progress);
        assert_eq!(outcomes[5].progress, ONE);
        assert!(!state.step(hold, false, TICK).held);
    }

    #[test]
    fn tap_fires_on_a_short_press_only() {
        let tap = Interaction::Tap { max_ms: 30 };
        // Down for ticks 0..=2 (20 ms by the last down tick), up on tick 3.
        assert_eq!(fired_at(tap, &press(3, 2)), vec![3]);
        assert_eq!(fired_at(tap, &press(8, 2)), Vec::<usize>::new());
    }

    #[test]
    fn toggle_turns_on_with_one_press_and_off_with_the_next() {
        let mut state = InteractState::default();
        let mut pattern = press(2, 3);
        pattern.extend(press(1, 2));
        let outcomes: Vec<Outcome> = pattern
            .iter()
            .map(|down| state.step(Interaction::Toggle, *down, TICK))
            .collect();
        let held: Vec<bool> = outcomes.iter().map(|outcome| outcome.held).collect();
        assert_eq!(
            held,
            vec![true, true, true, true, true, false, false, false]
        );
        let fired: Vec<bool> = outcomes.iter().map(|outcome| outcome.fired).collect();
        assert_eq!(
            fired,
            vec![true, false, false, false, false, false, false, false],
            "turning on fires; turning off does not"
        );
    }

    #[test]
    fn repeat_fires_at_once_then_after_a_delay_then_steadily() {
        let repeat = Interaction::Repeat {
            delay_ms: 30,
            interval_ms: 20,
        };
        assert_eq!(fired_at(repeat, &press(10, 3)), vec![0, 3, 5, 7, 9]);
        // Letting go and pressing again starts over.
        let mut twice = press(2, 2);
        twice.extend(press(4, 1));
        assert_eq!(fired_at(repeat, &twice), vec![0, 4, 7]);
    }

    #[test]
    fn double_tap_needs_two_quick_presses_close_together() {
        let double = Interaction::DoubleTap {
            max_tap_ms: 100,
            max_gap_ms: 200,
        };
        // Tap, 100 ms pause, press: fires on the second press.
        let mut quick = press(3, 10);
        quick.extend(press(3, 3));
        assert_eq!(fired_at(double, &quick), vec![13]);
        // The pause is too long: the second press is only a new first tap…
        let mut slow = press(3, 30);
        slow.extend(press(3, 5));
        // …so a third press soon after it does fire.
        slow.extend(press(2, 2));
        assert_eq!(fired_at(double, &slow), vec![41]);
        // A long first press is not a tap.
        let mut long = press(20, 5);
        long.extend(press(3, 3));
        assert_eq!(fired_at(double, &long), Vec::<usize>::new());
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::assert_all_distinct;

    #[test]
    fn every_interaction_and_every_setting_has_its_own_digest() {
        assert_all_distinct(&[
            Interaction::Press,
            Interaction::Release,
            Interaction::Hold { ms: 1 },
            Interaction::Hold { ms: 2 },
            Interaction::Tap { max_ms: 1 },
            Interaction::DoubleTap {
                max_tap_ms: 1,
                max_gap_ms: 2,
            },
            Interaction::DoubleTap {
                max_tap_ms: 2,
                max_gap_ms: 1,
            },
            Interaction::Toggle,
            Interaction::Repeat {
                delay_ms: 1,
                interval_ms: 2,
            },
        ]);
    }
}
