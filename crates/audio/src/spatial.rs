//! Placing a voice in space: the listener, the emitter, and the
//! arithmetic that turns the two into gains, a pan, a pitch and a filter.
//!
//! Coordinates are metres in a right-handed, +Y-up world. The listener's
//! right-hand side is `forward × up`. Everything here is evaluated on
//! the audio thread once per block per 3D voice, and the results are
//! ramped across the block by the mixer.

use crate::num::{GAIN_LIMIT, Limit, finite_or};

/// Where the ears are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Listener {
    /// Position in metres.
    pub position: [f32; 3],
    /// The direction the listener faces (need not be normalised).
    pub forward: [f32; 3],
    /// The listener's up direction (need not be normalised).
    pub up: [f32; 3],
    /// Velocity in metres per second, for Doppler.
    pub velocity: [f32; 3],
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            forward: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            velocity: [0.0; 3],
        }
    }
}

/// How level falls with distance between `min_distance` and `max_distance`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rolloff {
    /// `min / (min + factor * (d - min))`: the physical law at `factor` 1,
    /// −6 dB per doubling of distance.
    Inverse {
        /// Scales how quickly the level falls.
        factor: f32,
    },
    /// A straight line from full level at `min_distance` to silence at
    /// `max_distance`.
    Linear,
    /// `(d / min) ^ -factor`: a straight line in decibels against the
    /// logarithm of distance, `6.02 * factor` dB per doubling.
    Logarithmic {
        /// The exponent.
        factor: f32,
    },
    /// Sixteen gains read evenly from `min_distance` to `max_distance`,
    /// linearly interpolated.
    Custom([f32; 16]),
    /// No attenuation with distance.
    None,
}

/// A directional emitter: full level inside the inner cone, `outer_gain`
/// outside the outer cone, interpolated between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    /// The direction the emitter points (need not be normalised).
    pub direction: [f32; 3],
    /// Full angle of the inner cone, in radians.
    pub inner_angle: f32,
    /// Full angle of the outer cone, in radians.
    pub outer_angle: f32,
    /// Gain outside the outer cone.
    pub outer_gain: f32,
}

/// Air absorption: a low-pass that closes with distance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistanceLowpass {
    /// Distance at which the filter starts to close, in metres.
    pub start: f32,
    /// Distance at which it is fully closed, in metres.
    pub end: f32,
    /// The corner frequency when fully closed, in Hz.
    pub min_cutoff_hz: f32,
}

/// A sound source in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Emitter {
    /// Position in metres.
    pub position: [f32; 3],
    /// Velocity in metres per second, for Doppler.
    pub velocity: [f32; 3],
    /// Distance inside which the sound is at full level, in metres.
    pub min_distance: f32,
    /// Distance beyond which the level stops changing, in metres.
    pub max_distance: f32,
    /// The attenuation curve between the two.
    pub rolloff: Rolloff,
    /// Apparent width: 0 a point, 1 all around the listener.
    pub spread: f32,
    /// How much of the positioning applies: 0 plays as a plain 2D sound,
    /// 1 fully positioned.
    pub spatial_blend: f32,
    /// Directivity, if the emitter is not omnidirectional.
    pub cone: Option<Cone>,
    /// Doppler scale: 0 off, 1 physical.
    pub doppler: f32,
    /// How blocked the path to the listener is: 0 clear .. 1 fully
    /// occluded (quieter and duller).
    pub occlusion: f32,
    /// Level sent to the engine's reverb bus. The send falls with the
    /// square root of the distance gain, so far sounds are wetter.
    pub reverb_send: f32,
    /// Air absorption, if wanted.
    pub distance_lowpass: Option<DistanceLowpass>,
}

impl Emitter {
    /// An omnidirectional emitter at `position` with an inverse rolloff
    /// between 1 m and 100 m, physical Doppler and no reverb send.
    #[must_use]
    pub fn at(position: [f32; 3]) -> Self {
        Self {
            position,
            velocity: [0.0; 3],
            min_distance: 1.0,
            max_distance: 100.0,
            rolloff: Rolloff::Inverse { factor: 1.0 },
            spread: 0.0,
            spatial_blend: 1.0,
            cone: None,
            doppler: 1.0,
            occlusion: 0.0,
            reverb_send: 0.0,
            distance_lowpass: None,
        }
    }

    /// The same emitter with every number made one the mixer can use. A
    /// position holding a coordinate that is not finite is kept: an
    /// emitter that is nowhere is silent until it is given a place (it is
    /// not moved onto the listener). A velocity coordinate that is not
    /// finite is 0, a cone direction holding one is +Z, a field that is
    /// not a number
    /// takes its value from [`Emitter::at`], and fractions, distances,
    /// angles and gains are held to their ranges.
    pub(crate) fn sanitized(&self) -> Self {
        let base = Self::at([0.0; 3]);
        let unit = |value: f32, fallback: f32| finite_or(value, fallback).limit(0.0, 1.0);
        let min_distance = finite_or(self.min_distance, base.min_distance).limit(1.0e-3, 1.0e9);
        let max_distance =
            finite_or(self.max_distance, base.max_distance).limit(above(min_distance), 2.0e9);
        let factor = |value: f32| finite_or(value, 1.0).limit(0.0, 1.0e3);
        let rolloff = match self.rolloff {
            Rolloff::Inverse { factor: f } => Rolloff::Inverse { factor: factor(f) },
            Rolloff::Logarithmic { factor: f } => Rolloff::Logarithmic { factor: factor(f) },
            Rolloff::Custom(table) => Rolloff::Custom(table.map(|gain| unit(gain, 0.0))),
            other @ (Rolloff::Linear | Rolloff::None) => other,
        };
        let full = std::f32::consts::TAU;
        Self {
            position: self.position,
            velocity: self.velocity.map(|c| finite_or(c, 0.0)),
            min_distance,
            max_distance,
            rolloff,
            spread: unit(self.spread, base.spread),
            spatial_blend: unit(self.spatial_blend, base.spatial_blend),
            cone: self.cone.map(|cone| Cone {
                direction: finite_vector(cone.direction, [0.0, 0.0, 1.0]),
                inner_angle: finite_or(cone.inner_angle, full).limit(0.0, full),
                outer_angle: finite_or(cone.outer_angle, full).limit(0.0, full),
                outer_gain: finite_or(cone.outer_gain, 1.0).limit(0.0, GAIN_LIMIT),
            }),
            doppler: finite_or(self.doppler, base.doppler).limit(0.0, 1.0e3),
            occlusion: unit(self.occlusion, base.occlusion),
            reverb_send: finite_or(self.reverb_send, 0.0).limit(-GAIN_LIMIT, GAIN_LIMIT),
            distance_lowpass: self.distance_lowpass.map(|air| {
                let start = finite_or(air.start, 0.0).limit(0.0, 1.0e9);
                DistanceLowpass {
                    start,
                    end: finite_or(air.end, start + 1.0).limit(start, 2.0e9),
                    min_cutoff_hz: finite_or(air.min_cutoff_hz, OPEN_CUTOFF)
                        .limit(50.0, OPEN_CUTOFF),
                }
            }),
        }
    }
}

impl Listener {
    /// The same listener with a velocity coordinate that is not finite
    /// replaced by 0 and a direction holding one by the default facing
    /// (+Z forward, +Y up). A position that is not finite is kept: while
    /// the listener is nowhere, positioned voices are silent.
    pub(crate) fn sanitized(&self) -> Self {
        let base = Self::default();
        Self {
            position: self.position,
            forward: finite_vector(self.forward, base.forward),
            up: finite_vector(self.up, base.up),
            velocity: self.velocity.map(|c| finite_or(c, 0.0)),
        }
    }
}

/// The least maximum distance for a minimum of `min`: far enough above
/// it to be a different number at any magnitude.
fn above(min: f32) -> f32 {
    min * 1.001 + 1.0e-3
}

/// `v` when all three components are finite, else `fallback`.
fn finite_vector(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    if v.iter().all(|c| c.is_finite()) {
        v
    } else {
        fallback
    }
}

/// The gain at distance `d` for an emitter's rolloff settings.
///
/// Total: a minimum below 1 mm (or not a number) is 1 mm, a maximum not
/// above the minimum is just above it, a distance that is not a number
/// is the minimum, and a result that is not a number (a custom curve
/// holding one) is silence.
#[must_use]
pub fn distance_gain(rolloff: &Rolloff, min_distance: f32, max_distance: f32, d: f32) -> f32 {
    let min = min_distance.limit(1.0e-3, 1.0e9);
    let max = max_distance.limit(above(min), 2.0e9);
    let d = d.limit(min, max);
    let gain = match *rolloff {
        Rolloff::Inverse { factor } => min / (min + factor.max(0.0) * (d - min)),
        Rolloff::Linear => 1.0 - (d - min) / (max - min),
        Rolloff::Logarithmic { factor } => (d / min).powf(-factor.max(0.0)),
        Rolloff::Custom(table) => {
            let t = (d - min) / (max - min) * 15.0;
            let index = (t as usize).min(14);
            let frac = t - index as f32;
            table[index] + (table[index + 1] - table[index]) * frac
        }
        Rolloff::None => 1.0,
    };
    crate::num::finite_or(gain, 0.0)
}

/// Head radius used for the interaural time difference, in metres.
const HEAD_RADIUS: f32 = 0.0875;
/// The corner frequency of an unfiltered voice, in Hz.
pub(crate) const OPEN_CUTOFF: f32 = 20_000.0;

/// What a 3D voice needs from its geometry for one block.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spatial {
    /// Distance, cone and occlusion gain.
    pub(crate) gain: f32,
    /// The distance part of `gain` alone.
    pub(crate) distance_gain: f32,
    /// −1 hard left .. 1 hard right, already narrowed by spread.
    pub(crate) pan: f32,
    /// Doppler pitch multiplier.
    pub(crate) pitch: f32,
    /// Low-pass corner from distance and occlusion, in Hz.
    pub(crate) cutoff: f32,
    /// Seconds by which the left and right ears are delayed.
    pub(crate) delay: [f32; 2],
    /// Head-shadow corner for the left and right ears, in Hz.
    pub(crate) ear_cutoff: [f32; 2],
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalise(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = dot(v, v).sqrt();
    if len > 1.0e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        fallback
    }
}

fn log_lerp(a: f32, b: f32, t: f32) -> f32 {
    if t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        a * (b / a).powf(t)
    }
}

/// Evaluate an emitter against a listener. `ears` asks for the
/// interaural delay and head-shadow corners, which only headphone
/// rendering uses.
pub(crate) fn evaluate(
    listener: &Listener,
    emitter: &Emitter,
    speed_of_sound: f32,
    ears: bool,
) -> Spatial {
    let forward = normalise(listener.forward, [0.0, 0.0, 1.0]);
    let right = normalise(cross(forward, listener.up), [-1.0, 0.0, 0.0]);
    let offset = sub(emitter.position, listener.position);
    // An emitter or listener with a coordinate that is not finite is
    // nowhere: what it would sound like is not defined, so it is silent
    // (rather than, say, at full level on top of the listener).
    let somewhere = offset.iter().all(|c| c.is_finite());
    let distance = dot(offset, offset).sqrt();
    let to_emitter = normalise(offset, forward);

    let distance_gain = distance_gain(
        &emitter.rolloff,
        emitter.min_distance,
        emitter.max_distance,
        distance,
    )
    .limit(0.0, 1.0);

    let cone_gain = emitter.cone.map_or(1.0, |cone| {
        let axis = normalise(cone.direction, [0.0, 0.0, 1.0]);
        // Angle between where the emitter points and where the listener is.
        let cos = -dot(axis, to_emitter);
        let angle = cos.limit(-1.0, 1.0).acos() * 2.0;
        if angle <= cone.inner_angle {
            1.0
        } else if angle >= cone.outer_angle {
            cone.outer_gain
        } else {
            let t = (angle - cone.inner_angle) / (cone.outer_angle - cone.inner_angle).max(1.0e-6);
            1.0 + (cone.outer_gain - 1.0) * t
        }
    });

    let occlusion = emitter.occlusion.limit(0.0, 1.0);
    // Full occlusion is about −18 dB and a corner near 600 Hz.
    let occlusion_gain = 1.0 - 0.875 * occlusion;
    let mut cutoff = log_lerp(OPEN_CUTOFF, 600.0, occlusion);
    if let Some(air) = emitter.distance_lowpass {
        let t = (distance - air.start) / (air.end - air.start).max(1.0e-3);
        cutoff = cutoff.min(log_lerp(
            OPEN_CUTOFF,
            air.min_cutoff_hz.limit(50.0, OPEN_CUTOFF),
            t,
        ));
    }

    // Lateral position: −1 fully left .. 1 fully right. A source at the
    // listener's own position has no direction, so the pan fades in over
    // the first few centimetres instead of flipping.
    let near = (distance / 0.1).min(1.0);
    let lateral = dot(to_emitter, right) * near;
    let behind = (-dot(to_emitter, forward)).max(0.0) * near;
    let spread = emitter.spread.limit(0.0, 1.0);
    let pan = lateral * (1.0 - spread);

    // Doppler from the closing speeds along the line between the two.
    let c = speed_of_sound.max(1.0);
    let listener_towards = dot(listener.velocity, to_emitter);
    let emitter_towards = -dot(emitter.velocity, to_emitter);
    let scale = emitter.doppler.max(0.0);
    let limit = c * 0.9;
    let pitch = ((c + scale * listener_towards.limit(-limit, limit))
        / (c - scale * emitter_towards.limit(-limit, limit)))
    .limit(0.25, 4.0);

    // Interaural time difference (Woodworth) and head shadow for headphones.
    let (delay, ear_cutoff) = if ears {
        let angle = pan.limit(-1.0, 1.0).asin();
        let itd = HEAD_RADIUS / c * (angle.abs() + angle.abs().sin());
        let shadow = log_lerp(
            OPEN_CUTOFF,
            2200.0,
            angle.abs() / std::f32::consts::FRAC_PI_2,
        );
        // Sounds from behind lose a little top end to the outer ear.
        let rear = log_lerp(OPEN_CUTOFF, 9000.0, behind * (1.0 - spread));
        if angle >= 0.0 {
            ([itd, 0.0], [shadow.min(rear), rear])
        } else {
            ([0.0, itd], [rear, shadow.min(rear)])
        }
    } else {
        ([0.0; 2], [OPEN_CUTOFF; 2])
    };

    let distance_gain = if somewhere { distance_gain } else { 0.0 };
    Spatial {
        gain: distance_gain * cone_gain * occlusion_gain,
        distance_gain,
        pan,
        pitch,
        cutoff,
        delay,
        ear_cutoff,
    }
}

/// Equal-power gains for a pan position in `[-1, 1]`: the two squares
/// always sum to one.
#[must_use]
pub fn equal_power_pan(pan: f32) -> (f32, f32) {
    // The ends are exact, so a hard-panned voice leaves nothing at all
    // on the other side.
    if pan >= 1.0 {
        return (0.0, 1.0);
    }
    if pan <= -1.0 {
        return (1.0, 0.0);
    }
    // A pan that is not a number is the centre.
    let pan = crate::num::finite_or(pan, 0.0);
    let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
    (angle.cos(), angle.sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolloff_curves_follow_their_formulas() {
        let inverse = Rolloff::Inverse { factor: 1.0 };
        assert!((distance_gain(&inverse, 1.0, 100.0, 2.0) - 0.5).abs() < 1e-6);
        assert!((distance_gain(&inverse, 1.0, 100.0, 10.0) - 0.1).abs() < 1e-6);
        assert!((distance_gain(&inverse, 1.0, 100.0, 0.2) - 1.0).abs() < 1e-6);
        assert!((distance_gain(&Rolloff::Linear, 1.0, 11.0, 6.0) - 0.5).abs() < 1e-6);
        assert!(distance_gain(&Rolloff::Linear, 1.0, 11.0, 50.0).abs() < 1e-6);
        let log = Rolloff::Logarithmic { factor: 2.0 };
        assert!((distance_gain(&log, 1.0, 100.0, 2.0) - 0.25).abs() < 1e-6);
        let mut table = [0.0; 16];
        table[0] = 1.0;
        table[1] = 0.5;
        let custom = Rolloff::Custom(table);
        assert!((distance_gain(&custom, 0.0, 15.0, 0.5) - 0.75).abs() < 1e-3);
    }

    #[test]
    fn a_source_on_the_right_pans_right_and_reaches_the_left_ear_late() {
        let listener = Listener::default();
        // Facing +Z with +Y up, the right-hand side is −X.
        let spatial = evaluate(&listener, &Emitter::at([-3.0, 0.0, 0.0]), 343.0, true);
        assert!(spatial.pan > 0.99);
        assert!(spatial.delay[0] > 0.0006 && spatial.delay[0] < 0.0007);
        assert_eq!(spatial.delay[1], 0.0);
        assert!(spatial.ear_cutoff[0] < 3000.0 && spatial.ear_cutoff[1] > 15_000.0);
        let ahead = evaluate(&listener, &Emitter::at([0.0, 0.0, 5.0]), 343.0, false);
        assert!(ahead.pan.abs() < 1e-6 && (ahead.gain - 0.2).abs() < 1e-6);
        let (l, r) = equal_power_pan(0.3);
        assert!((l * l + r * r - 1.0).abs() < 1e-6);
    }

    #[test]
    fn doppler_cones_and_occlusion() {
        let listener = Listener::default();
        let mut emitter = Emitter::at([0.0, 0.0, 50.0]);
        emitter.velocity = [0.0, 0.0, -34.3];
        let approaching = evaluate(&listener, &emitter, 343.0, false);
        assert!((approaching.pitch - 343.0 / (343.0 - 34.3)).abs() < 1e-4);
        emitter.velocity = [0.0, 0.0, 34.3];
        assert!(
            (evaluate(&listener, &emitter, 343.0, false).pitch - 343.0 / (343.0 + 34.3)).abs()
                < 1e-4
        );

        let mut emitter = Emitter::at([0.0, 0.0, 1.0]);
        emitter.cone = Some(Cone {
            direction: [0.0, 0.0, 1.0],
            inner_angle: 1.0,
            outer_angle: 2.0,
            outer_gain: 0.25,
        });
        // Pointing away from the listener: outside the outer cone.
        assert!((evaluate(&listener, &emitter, 343.0, false).gain - 0.25).abs() < 1e-6);
        emitter.cone = None;
        emitter.occlusion = 1.0;
        let blocked = evaluate(&listener, &emitter, 343.0, false);
        assert!((blocked.gain - 0.125).abs() < 1e-6 && blocked.cutoff < 700.0);
    }

    #[test]
    fn hostile_geometry_gives_finite_answers() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
            -3.0e38,
        ];
        let mut table = [f32::NAN; 16];
        table[3] = f32::INFINITY;
        for a in bad {
            for b in bad {
                for rolloff in [
                    Rolloff::Inverse { factor: a },
                    Rolloff::Linear,
                    Rolloff::Logarithmic { factor: b },
                    Rolloff::Custom(table),
                    Rolloff::None,
                ] {
                    for d in bad {
                        assert!(
                            distance_gain(&rolloff, a, b, d).is_finite(),
                            "{rolloff:?} {a} {b} {d}"
                        );
                    }
                }
                let (l, r) = equal_power_pan(a);
                assert!(l.is_finite() && r.is_finite());
                // Evaluating a wholly hostile emitter and listener must
                // return, whatever it returns: the mixer checks the rest.
                let mut emitter = Emitter::at([a, b, a]);
                emitter.velocity = [b, a, b];
                emitter.min_distance = a;
                emitter.max_distance = b;
                emitter.spread = a;
                emitter.occlusion = b;
                emitter.doppler = a;
                emitter.cone = Some(Cone {
                    direction: [a, b, a],
                    inner_angle: a,
                    outer_angle: b,
                    outer_gain: a,
                });
                emitter.distance_lowpass = Some(DistanceLowpass {
                    start: a,
                    end: b,
                    min_cutoff_hz: a,
                });
                let listener = Listener {
                    position: [b, a, b],
                    forward: [a, a, a],
                    up: [b, b, b],
                    velocity: [a, b, a],
                };
                let _ = evaluate(&listener, &emitter, b, true);
                let _ = evaluate(&listener, &emitter, 343.0, false);
                // Sanitised, every number is one the mixer can use.
                let sane = emitter.sanitized();
                let numbers = [
                    sane.min_distance,
                    sane.max_distance,
                    sane.spread,
                    sane.spatial_blend,
                    sane.doppler,
                    sane.occlusion,
                    sane.reverb_send,
                ];
                assert!(numbers.iter().chain(&sane.velocity).all(|n| n.is_finite()));
                assert!(sane.min_distance < sane.max_distance);
                let heard = listener.sanitized();
                assert!(heard.forward.iter().chain(&heard.up).all(|n| n.is_finite()));
            }
        }
    }

    #[test]
    fn an_emitter_that_is_nowhere_is_silent_not_on_top_of_the_listener() {
        let listener = Listener::default();
        for position in [
            [f32::NAN, 0.0, 1.0],
            [0.0, f32::INFINITY, 0.0],
            [f32::NEG_INFINITY; 3],
        ] {
            // Still, so that nothing but the position is wrong.
            let emitter = Emitter::at(position).sanitized();
            let spatial = evaluate(&listener, &emitter, 343.0, true);
            assert_eq!(spatial.gain, 0.0, "{position:?}");
        }
        // A listener that is nowhere hears nothing positioned either.
        let lost = Listener {
            position: [f32::NAN; 3],
            ..Listener::default()
        };
        let spatial = evaluate(
            &lost.sanitized(),
            &Emitter::at([0.0, 0.0, 2.0]),
            343.0,
            false,
        );
        assert_eq!(spatial.gain, 0.0);
        // Far but somewhere is the far end of the rolloff, not silence.
        let far = evaluate(&listener, &Emitter::at([1.0e30, 0.0, 0.0]), 343.0, false);
        assert!(far.gain > 0.0 && far.gain <= 0.011, "{}", far.gain);
    }
}
