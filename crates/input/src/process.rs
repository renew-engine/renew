//! Processors: what is done to a value between the device and the action.

use crate::q16::{self, ONE};

/// A value is treated as having arrived once it is within this of its
/// target, so smoothing ends exactly on the target instead of creeping
/// toward it forever.
const SETTLE: i32 = 48;

/// One step applied to a binding's or an action's value.
///
/// Processors run in the order they were added. All of them work on the
/// two components of a value at once; a one-dimensional value carries
/// nought in its second component and every processor leaves it nought.
/// Parameters are Q16.16 (see [`crate::q16`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Processor {
    /// A dead zone on each component separately: below `inner` is nought,
    /// above `outer` is one, and the span between is stretched to cover
    /// nought to one so the value still starts from nothing. An `inner`
    /// below nought counts as nought; an `outer` at or below `inner`
    /// makes a step at `inner`.
    AxialDeadZone {
        /// Where a component starts to count.
        inner: i32,
        /// Where a component counts as fully pushed.
        outer: i32,
    },
    /// A dead zone on the length of the vector, keeping its direction:
    /// the right one for a stick, which rests anywhere inside a small
    /// circle rather than on the axes. Parameters are read as for
    /// [`Processor::AxialDeadZone`].
    RadialDeadZone {
        /// The length at which the stick starts to count.
        inner: i32,
        /// The length that counts as fully pushed.
        outer: i32,
    },
    /// Multiply both components: a sensitivity.
    Scale(i32),
    /// Multiply each component by its own factor.
    ScaleXy {
        /// Factor for the first component.
        x: i32,
        /// Factor for the second component.
        y: i32,
    },
    /// Negate both components.
    Invert,
    /// Negate the first component.
    InvertX,
    /// Negate the second component.
    InvertY,
    /// A response curve: the length of the value, clamped to one, is
    /// raised to this power and its direction kept. Above one gives fine
    /// control near the centre; below one makes the centre twitchy.
    Exponent(i32),
    /// Follow the input exponentially: after one time constant the
    /// output has covered about 63% of the distance to the input. Uses
    /// the tick's duration, so the feel does not depend on the tick rate.
    /// One per processor list.
    Smooth {
        /// The time constant, in milliseconds. Nought disables it.
        time_constant_ms: u32,
    },
    /// Give any non-zero value a length of exactly one.
    Normalize,
    /// Shorten the value to at most this length, keeping its direction.
    /// With a limit of one this is what stops two keys held together
    /// moving faster than one.
    ClampMagnitude(i32),
    /// Clamp each component between `min` and `max`.
    Clamp {
        /// The lowest value a component may have.
        min: i32,
        /// The highest value a component may have.
        max: i32,
    },
}

/// Rescale `magnitude` (not negative) from `inner..outer` to `0..ONE`.
///
/// Any parameters are accepted: an `inner` below nought counts as
/// nought, so a resting control stays at rest, and an `outer` at or
/// below `inner` makes the zone a step from nought to one at `inner`.
fn rescale(magnitude: i32, inner: i32, outer: i32) -> i32 {
    let inner = inner.max(0);
    if magnitude <= inner {
        0
    } else if magnitude >= outer || outer <= inner {
        ONE
    } else {
        // Both differences are positive and fit 32 bits once widened.
        let span = i64::from(outer) - i64::from(inner);
        let along = i64::from(magnitude) - i64::from(inner);
        q16::saturate((along << 16) / span)
    }
}

/// `value` with its length replaced by `to`, given its current `length`.
fn with_length(value: [i32; 2], length: i32, to: i32) -> [i32; 2] {
    if length == 0 {
        return [0, 0];
    }
    let scale =
        |component: i32| q16::saturate(i64::from(component) * i64::from(to) / i64::from(length));
    [scale(value[0]), scale(value[1])]
}

/// One smoothing step toward `target`.
fn follow(current: i32, target: i32, alpha: i32) -> i32 {
    let gap = i64::from(target) - i64::from(current);
    if gap.abs() <= i64::from(SETTLE) {
        return target;
    }
    let step = (gap * i64::from(alpha)) >> 16;
    // A step that rounds to nothing would stall short of the target.
    let step = if step == 0 { gap.signum() } else { step };
    q16::saturate(i64::from(current) + step)
}

impl Processor {
    /// Apply this processor to `value`. `dt_micros` is the tick's
    /// duration and `memory` is where a smoothing processor keeps its
    /// previous output.
    pub(crate) fn apply(self, value: [i32; 2], dt_micros: u32, memory: &mut [i32; 2]) -> [i32; 2] {
        match self {
            Self::AxialDeadZone { inner, outer } => value.map(|component| {
                let scaled = rescale(component.saturating_abs(), inner, outer);
                if component < 0 { -scaled } else { scaled }
            }),
            Self::RadialDeadZone { inner, outer } => {
                let length = q16::length(value[0], value[1]);
                with_length(value, length, rescale(length, inner, outer))
            }
            Self::Scale(factor) => value.map(|component| q16::mul(component, factor)),
            Self::ScaleXy { x, y } => [q16::mul(value[0], x), q16::mul(value[1], y)],
            Self::Invert => value.map(i32::saturating_neg),
            Self::InvertX => [value[0].saturating_neg(), value[1]],
            Self::InvertY => [value[0], value[1].saturating_neg()],
            Self::Exponent(exponent) => {
                let length = q16::length(value[0], value[1]);
                with_length(value, length, q16::pow(length.min(ONE), exponent))
            }
            Self::Smooth { time_constant_ms } => {
                if time_constant_ms == 0 {
                    *memory = value;
                    return value;
                }
                // dt / tau in Q16.16, then the fraction of the gap to close.
                let ratio = (i64::from(dt_micros) << 16) / (i64::from(time_constant_ms) * 1000);
                let alpha = ONE - q16::exp_neg(q16::saturate(ratio));
                let next = [
                    follow(memory[0], value[0], alpha),
                    follow(memory[1], value[1], alpha),
                ];
                *memory = next;
                next
            }
            Self::Normalize => {
                let length = q16::length(value[0], value[1]);
                with_length(value, length, ONE)
            }
            Self::ClampMagnitude(limit) => {
                let length = q16::length(value[0], value[1]);
                if length > limit {
                    with_length(value, length, limit.max(0))
                } else {
                    value
                }
            }
            Self::Clamp { min, max } => {
                if min > max {
                    return value;
                }
                // The second component of a one-dimensional value stays
                // nought only if nought is inside the range; that is the
                // caller's range to choose.
                value.map(|component| component.clamp(min, max))
            }
        }
    }
}

/// Run a list of processors over `value`.
pub(crate) fn run(
    processors: &[Processor],
    mut value: [i32; 2],
    dt_micros: u32,
    memory: &mut [i32; 2],
) -> [i32; 2] {
    for processor in processors {
        value = processor.apply(value, dt_micros, memory);
    }
    value
}

impl crate::digest::Digest for Processor {
    fn feed(&self, hasher: &mut crate::digest::Fnv) {
        match *self {
            Self::AxialDeadZone { inner, outer } => {
                hasher.tag(0);
                [inner, outer].feed(hasher);
            }
            Self::RadialDeadZone { inner, outer } => {
                hasher.tag(1);
                [inner, outer].feed(hasher);
            }
            Self::Scale(factor) => {
                hasher.tag(2);
                factor.feed(hasher);
            }
            Self::ScaleXy { x, y } => {
                hasher.tag(3);
                [x, y].feed(hasher);
            }
            Self::Invert => hasher.tag(4),
            Self::InvertX => hasher.tag(5),
            Self::InvertY => hasher.tag(6),
            Self::Exponent(exponent) => {
                hasher.tag(7);
                exponent.feed(hasher);
            }
            Self::Smooth { time_constant_ms } => {
                hasher.tag(8);
                time_constant_ms.feed(hasher);
            }
            Self::Normalize => hasher.tag(9),
            Self::ClampMagnitude(limit) => {
                hasher.tag(10);
                limit.feed(hasher);
            }
            Self::Clamp { min, max } => {
                hasher.tag(11);
                [min, max].feed(hasher);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::q16::{HALF, milli};

    fn once(processor: Processor, value: [i32; 2]) -> [i32; 2] {
        processor.apply(value, 16_667, &mut [0, 0])
    }

    #[test]
    fn axial_dead_zone_rescales_each_component() {
        let zone = Processor::AxialDeadZone {
            inner: milli(200),
            outer: milli(900),
        };
        assert_eq!(once(zone, [milli(150), 0]), [0, 0]);
        assert_eq!(once(zone, [milli(950), -ONE]), [ONE, -ONE]);
        // Half way between the edges is half.
        let [x, _] = once(zone, [milli(550), 0]);
        assert!((x - HALF).abs() <= 2, "{x}");
        let [x, _] = once(zone, [-milli(550), 0]);
        assert!((x + HALF).abs() <= 2, "{x}");
    }

    #[test]
    fn radial_dead_zone_keeps_direction_and_rescales_length() {
        let zone = Processor::RadialDeadZone {
            inner: milli(200),
            outer: ONE,
        };
        // Inside the circle on a diagonal: nothing, though each component
        // alone is not small.
        assert_eq!(once(zone, [milli(140), milli(140)]), [0, 0]);
        // (0.6, 0.8) has length 1: untouched.
        let out = once(zone, [milli(600), milli(800)]);
        assert!(
            (out[0] - milli(600)).abs() <= 2 && (out[1] - milli(800)).abs() <= 2,
            "{out:?}"
        );
        // Length 0.6 becomes (0.6 - 0.2) / 0.8 = 0.5 along the same line.
        let out = once(zone, [0, -milli(600)]);
        assert_eq!(out[0], 0);
        assert!((out[1] + HALF).abs() <= 2, "{out:?}");
    }

    #[test]
    fn shaping_processors_do_what_they_say() {
        assert_eq!(once(Processor::Scale(2 * ONE), [HALF, -HALF]), [ONE, -ONE]);
        assert_eq!(once(Processor::InvertY, [HALF, HALF]), [HALF, -HALF]);
        assert_eq!(
            once(Processor::Exponent(2 * ONE), [-HALF, 0]),
            [-(ONE / 4), 0]
        );
        // Two keys at once: (1, 1) is clamped back to length one.
        let out = once(Processor::ClampMagnitude(ONE), [ONE, ONE]);
        assert!((q16::length(out[0], out[1]) - ONE).abs() <= 2, "{out:?}");
        assert!((out[0] - out[1]).abs() <= 1);
        let out = once(Processor::Normalize, [milli(100), 0]);
        assert_eq!(out, [ONE, 0]);
        assert_eq!(once(Processor::Normalize, [0, 0]), [0, 0]);
    }

    #[test]
    fn smoothing_follows_with_its_time_constant_whatever_the_tick() {
        let smooth = Processor::Smooth {
            time_constant_ms: 100,
        };
        // One time constant of ticks covers 1 - 1/e = 63.2% of the way.
        let mut coarse = [0, 0];
        for _ in 0..10 {
            smooth.apply([ONE, 0], 10_000, &mut coarse);
        }
        let mut fine = [0, 0];
        for _ in 0..100 {
            smooth.apply([ONE, 0], 1_000, &mut fine);
        }
        let expected = milli(632);
        assert!((coarse[0] - expected).abs() < 200, "{}", coarse[0]);
        assert!((fine[0] - expected).abs() < 200, "{}", fine[0]);
        // And it arrives, exactly, rather than approaching forever.
        for _ in 0..200 {
            smooth.apply([ONE, 0], 10_000, &mut coarse);
        }
        assert_eq!(coarse[0], ONE);
    }

    #[test]
    fn hostile_dead_zone_parameters_neither_panic_nor_move_a_resting_control() {
        let zones = [
            (-ONE, ONE),
            (-1, i32::MAX),
            (i32::MIN, ONE),
            (i32::MIN, i32::MAX),
            (ONE, -ONE),
            (i32::MAX, i32::MIN),
        ];
        for (inner, outer) in zones {
            for zone in [
                Processor::AxialDeadZone { inner, outer },
                Processor::RadialDeadZone { inner, outer },
            ] {
                assert_eq!(once(zone, [0, 0]), [0, 0], "{zone:?}");
                for value in [i32::MIN, -ONE, ONE, i32::MAX] {
                    let out = once(zone, [value, value]);
                    assert!(
                        out.iter().all(|c| c.saturating_abs() <= ONE),
                        "{zone:?} {out:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::assert_all_distinct;
    use crate::q16::{HALF, milli};

    fn once(processor: Processor, value: [i32; 2]) -> [i32; 2] {
        processor.apply(value, 16_667, &mut [0, 0])
    }

    #[test]
    fn the_inversions_flip_the_components_they_name() {
        assert_eq!(once(Processor::Invert, [HALF, ONE]), [-HALF, -ONE]);
        assert_eq!(once(Processor::InvertX, [HALF, ONE]), [-HALF, ONE]);
        assert_eq!(once(Processor::InvertY, [HALF, ONE]), [HALF, -ONE]);
        // The most negative count flips to the most positive, not a wrap.
        assert_eq!(once(Processor::InvertX, [i32::MIN, 0]), [i32::MAX, 0]);
    }

    #[test]
    fn smoothing_with_no_time_constant_passes_the_value_straight_through() {
        let mut memory = [0, 0];
        let out = Processor::Smooth {
            time_constant_ms: 0,
        }
        .apply([ONE, -HALF], 16_667, &mut memory);
        assert_eq!(out, [ONE, -HALF]);
        assert_eq!(memory, [ONE, -HALF]);
    }

    #[test]
    fn clamp_limits_each_component_and_an_inverted_range_changes_nothing() {
        let clamp = Processor::Clamp {
            min: -HALF,
            max: milli(250),
        };
        assert_eq!(once(clamp, [ONE, -ONE]), [milli(250), -HALF]);
        assert_eq!(once(clamp, [milli(100), 0]), [milli(100), 0]);
        let inverted = Processor::Clamp {
            min: HALF,
            max: -HALF,
        };
        assert_eq!(once(inverted, [ONE, -ONE]), [ONE, -ONE]);
    }

    #[test]
    fn every_processor_and_every_setting_has_its_own_digest() {
        assert_all_distinct(&[
            Processor::AxialDeadZone { inner: 1, outer: 2 },
            Processor::AxialDeadZone { inner: 2, outer: 1 },
            Processor::RadialDeadZone { inner: 1, outer: 2 },
            Processor::Scale(2),
            Processor::ScaleXy { x: 1, y: 2 },
            Processor::ScaleXy { x: 2, y: 1 },
            Processor::Invert,
            Processor::InvertX,
            Processor::InvertY,
            Processor::Exponent(2),
            Processor::Smooth {
                time_constant_ms: 2,
            },
            Processor::Normalize,
            Processor::ClampMagnitude(2),
            Processor::Clamp { min: 1, max: 2 },
            Processor::Clamp { min: 2, max: 1 },
        ]);
    }
}
