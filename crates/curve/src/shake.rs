//! Shake: noise-driven trembling scaled by accumulated "trauma", plus
//! directional kicks that spring back.

use renew_math::Vec3;

use crate::noise::Noise;
use crate::num::{finite_or, step, unit};
use crate::spring::Spring;

/// Length of the time axis of the shake noise, in noise cells; matches
/// the tiling period used when sampling.
const TIME_PERIOD: f32 = 4096.0;

/// One frame of shake, to be added to whatever is shaking.
///
/// Both vectors are in the shaken object's own frame. For a camera:
/// `offset` is metres along right, up and the line of sight;
/// `rotation` is radians of pitch (positive looks up), yaw (positive
/// turns toward the right) and roll (about the line of sight, positive
/// tips the top toward the right).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShakeSample {
    /// Positional offset: right, up, forward.
    pub offset: Vec3,
    /// Rotational offset: pitch, yaw, roll, radians.
    pub rotation: Vec3,
}

/// Trauma-based shake.
///
/// Events add *trauma* (0 to 1); trauma drains at a steady rate; the
/// shake amplitude is trauma raised to a power, so small knocks barely
/// register and big ones are violent, and overlapping events add up
/// without any bookkeeping. The motion itself is smooth noise sampled
/// along time, so it is continuous at any frame rate and can be paused
/// and resumed.
///
/// Kicks are separate: an impulse along a direction (a recoil, a
/// landing) that a damped spring returns to rest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shake {
    /// Current trauma, `[0, 1]`.
    pub trauma: f32,
    /// Trauma drained per second.
    pub decay: f32,
    /// How fast the noise is traversed, in cycles per second.
    pub frequency: f32,
    /// Amplitude is `trauma ^ exponent`; 2 is the customary choice.
    pub exponent: f32,
    /// Offset at full trauma: right, up, forward, metres.
    pub max_offset: Vec3,
    /// Rotation at full trauma: pitch, yaw, roll, radians.
    pub max_rotation: Vec3,
    /// Stiffness of the kick spring, hertz.
    pub kick_frequency: f32,
    /// Damping ratio of the kick spring; below one rings.
    pub kick_damping: f32,
    noise: Noise,
    time: f32,
    kick_offset: Spring<Vec3>,
    kick_rotation: Spring<Vec3>,
}

impl Shake {
    /// A shake at rest with modest handheld-camera amplitudes: 10 cm
    /// and about 3° at full trauma, draining in a second.
    #[must_use]
    pub fn new(seed: u32) -> Self {
        Self {
            trauma: 0.0,
            decay: 1.0,
            frequency: 12.0,
            exponent: 2.0,
            max_offset: Vec3::new(0.1, 0.1, 0.05),
            max_rotation: Vec3::new(0.05, 0.05, 0.035),
            kick_frequency: 6.0,
            kick_damping: 0.6,
            noise: Noise::new(seed),
            time: 0.0,
            kick_offset: Spring::new(Vec3::ZERO, 6.0, 0.6),
            kick_rotation: Spring::new(Vec3::ZERO, 6.0, 0.6),
        }
    }

    /// Adds trauma, saturating at one. An amount that is not finite is
    /// ignored.
    pub fn add_trauma(&mut self, amount: f32) {
        self.trauma = unit(self.trauma + finite_or(amount, 0.0));
    }

    /// Raises trauma to at least `amount` — for a sustained source
    /// (an engine, an earthquake) that should hold a level rather than
    /// pile up every frame.
    pub fn hold_trauma(&mut self, amount: f32) {
        self.trauma = unit(self.trauma).max(unit(amount));
    }

    /// A positional kick: `impulse` is the initial velocity (right, up,
    /// forward, metres per second) that the kick spring then absorbs.
    /// A larger impulse travels further before returning.
    ///
    /// An impulse that is not finite is ignored.
    pub fn kick(&mut self, impulse: Vec3) {
        if impulse.is_finite() {
            self.kick_offset.impulse(impulse);
        }
    }

    /// A rotational kick: initial angular velocity in pitch, yaw, roll,
    /// radians per second — a weapon's recoil climb, a hit from one
    /// side.
    ///
    /// An impulse that is not finite is ignored.
    pub fn kick_rotation(&mut self, impulse: Vec3) {
        if impulse.is_finite() {
            self.kick_rotation.impulse(impulse);
        }
    }

    /// Advances by `dt` seconds and returns the offsets to apply this
    /// frame. A `dt` that is not finite or is negative counts as zero;
    /// a decay or frequency that is not finite counts as its default.
    pub fn update(&mut self, dt: f32) -> ShakeSample {
        let dt = step(dt);
        let decay = finite_or(self.decay, 1.0).max(0.0);
        let frequency = finite_or(self.frequency, 12.0).max(0.0);
        self.trauma = unit(unit(self.trauma) - decay * dt);
        // The noise tiles with this period, so wrapping the coordinate
        // is seamless and precision never degrades over a long session.
        self.time = finite_or((self.time + dt * frequency).rem_euclid(TIME_PERIOD), 0.0);
        for spring in [&mut self.kick_offset, &mut self.kick_rotation] {
            spring.frequency = self.kick_frequency;
            spring.damping_ratio = self.kick_damping;
            spring.update(dt);
        }
        self.sample()
    }

    /// The offsets at the current instant, without advancing.
    #[must_use]
    pub fn sample(&self) -> ShakeSample {
        let amplitude = if self.trauma > 0.0 {
            unit(self.trauma).powf(finite_or(self.exponent, 2.0).max(0.0))
        } else {
            0.0
        };
        let mut sample = ShakeSample {
            offset: self.kick_offset.value,
            rotation: self.kick_rotation.value,
        };
        if amplitude > 0.0 {
            // Six unrelated channels: one row of 2D noise each, far
            // enough apart to share no lattice points.
            let channel = |row: f32| {
                self.noise
                    .perlin2_tiled(self.time, row * 4.0 + 0.5, [4096, 32])
            };
            sample.offset += Vec3::new(
                self.max_offset.x * channel(0.0),
                self.max_offset.y * channel(1.0),
                self.max_offset.z * channel(2.0),
            ) * amplitude;
            sample.rotation += Vec3::new(
                self.max_rotation.x * channel(3.0),
                self.max_rotation.y * channel(4.0),
                self.max_rotation.z * channel(5.0),
            ) * amplitude;
        }
        sample
    }

    /// Whether there is no trauma left and the kicks have settled, so
    /// `update` would return (nearly) nothing.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.trauma <= 0.0
            && self.kick_offset.is_settled(1.0e-4)
            && self.kick_rotation.is_settled(1.0e-4)
    }

    /// Stops everything at once.
    pub fn reset(&mut self) {
        self.trauma = 0.0;
        self.time = 0.0;
        self.kick_offset.snap(Vec3::ZERO);
        self.kick_rotation.snap(Vec3::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake_stays_within_its_amplitude_and_decays_to_nothing() {
        let mut shake = Shake::new(11);
        assert_eq!(shake.update(0.016), ShakeSample::default());
        shake.add_trauma(0.8);
        let mut moved = 0.0f32;
        for _ in 0..30 {
            let sample = shake.update(1.0 / 60.0);
            assert!(sample.offset.x.abs() <= shake.max_offset.x + 1e-6);
            assert!(sample.rotation.z.abs() <= shake.max_rotation.z + 1e-6);
            moved = moved.max(sample.offset.length());
        }
        assert!(moved > 1e-3, "it should visibly shake: {moved}");
        for _ in 0..60 {
            shake.update(1.0 / 60.0);
        }
        assert!(shake.is_idle());
        assert_eq!(shake.sample(), ShakeSample::default());
    }

    /// m6: one bad time step must not break the shake for good.
    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_shake() {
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
            for x in bad {
                let mut shake = Shake::new(3);
                shake.add_trauma(0.9);
                shake.update(dt);
                shake.add_trauma(x);
                shake.hold_trauma(x);
                shake.kick(Vec3::new(x, 1.0, dt));
                shake.kick_rotation(Vec3::new(dt, x, 0.5));
                shake.update(x);
                shake.add_trauma(0.5);
                let sample = shake.update(0.016);
                assert!(
                    sample.offset.is_finite() && sample.rotation.is_finite(),
                    "dt {dt} x {x}: {sample:?}"
                );
                assert!(sample.offset.x.abs() <= shake.max_offset.x + 10.0);
                // Wild tuning is read as the defaults, not obeyed.
                shake.frequency = x;
                shake.decay = dt;
                shake.exponent = x;
                shake.kick_frequency = dt;
                shake.kick_damping = x;
                let sample = shake.update(0.016);
                assert!(sample.offset.is_finite() && sample.rotation.is_finite());
                let _ = shake.is_idle();
                shake.reset();
                assert_eq!(shake.sample(), ShakeSample::default());
            }
        }
    }

    #[test]
    fn a_kick_travels_along_its_direction_and_returns() {
        let mut shake = Shake::new(1);
        shake.kick(Vec3::new(0.0, 0.0, -2.0));
        shake.kick_rotation(Vec3::new(1.5, 0.0, 0.0));
        let early = shake.update(0.03);
        assert!(early.offset.z < -0.02, "{early:?}");
        assert!(early.offset.x.abs() < 1e-6);
        assert!(early.rotation.x > 0.01);
        for _ in 0..600 {
            shake.update(0.01);
        }
        assert!(shake.is_idle());
    }
}
