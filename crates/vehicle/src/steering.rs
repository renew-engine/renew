//! Steering: a rate-limited steering angle with a speed-sensitive limit, and Ackermann
//! geometry for the angle of each steered wheel.
//!
//! Angles are radians; a positive angle turns the vehicle to its left (a rotation about +Y).
//! Driver input is the usual controller convention instead: +1 is full right.

use renew_fixed::{Digest, Fixed};

/// How the steering responds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SteeringDesc {
    /// Largest road-wheel angle at low speed, radians.
    pub max_angle: Fixed,
    /// Largest angle at and above `fade_speed`, radians.
    pub high_speed_angle: Fixed,
    /// Speed at which the limit has faded to `high_speed_angle`, m/s (0: no fading).
    pub fade_speed: Fixed,
    /// How fast the angle moves toward a larger lock, rad/s.
    pub rate: Fixed,
    /// How fast it moves back toward the centre, rad/s.
    pub return_rate: Fixed,
    /// 0 keeps the steered wheels parallel, 1 is full Ackermann (the inner wheel turns
    /// about the common turning centre).
    pub ackermann: Fixed,
}

impl Default for SteeringDesc {
    /// 35 degrees of lock fading to 10 degrees by 40 m/s, 3 rad/s in and 4 rad/s back,
    /// full Ackermann.
    fn default() -> Self {
        Self {
            max_angle: Fixed::from_ratio(611, 1000),
            high_speed_angle: Fixed::from_ratio(175, 1000),
            fade_speed: Fixed::from_int(40),
            rate: Fixed::from_int(3),
            return_rate: Fixed::from_int(4),
            ackermann: Fixed::ONE,
        }
    }
}

impl SteeringDesc {
    /// The angle limit at `speed` m/s (sign ignored).
    #[must_use]
    pub fn limit_at(&self, speed: Fixed) -> Fixed {
        if self.fade_speed <= Fixed::ZERO {
            return self.max_angle;
        }
        let t = speed.abs().div_or_zero(self.fade_speed).min(Fixed::ONE);
        self.max_angle.lerp(self.high_speed_angle, t)
    }
}

/// The steering state: the reference road-wheel angle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Steering {
    /// Reference angle, radians (positive: left).
    pub angle: Fixed,
}

impl Steering {
    /// Moves the angle toward what `input` asks for (−1..=1, +1 full right) at `speed` m/s
    /// over `dt` seconds, and returns it.
    pub fn update(&mut self, desc: &SteeringDesc, input: Fixed, speed: Fixed, dt: Fixed) -> Fixed {
        let input = input.clamp(-Fixed::ONE, Fixed::ONE);
        let target = -input * desc.limit_at(speed);
        let outward = (target > self.angle && self.angle >= Fixed::ZERO)
            || (target < self.angle && self.angle <= Fixed::ZERO);
        let rate = if outward { desc.rate } else { desc.return_rate };
        self.angle = self.angle.approach(target, (rate * dt).max(Fixed::ZERO));
        self.angle
    }

    /// Folds the state into a digest.
    pub fn digest(&self, d: &mut Digest) {
        d.write_fixed(self.angle);
    }
}

/// The angle of one steered wheel under Ackermann geometry.
///
/// `reference` is the angle the axle centre would take (radians, positive left);
/// `distance` the wheel's distance ahead of the line the vehicle turns about (negative behind
/// it, as for a steered rear axle), `lateral` its offset to the left of the centre line, both
/// metres; `ackermann` blends from parallel steer (0) to full geometry (1).
#[must_use]
pub fn ackermann_angle(
    reference: Fixed,
    distance: Fixed,
    lateral: Fixed,
    ackermann: Fixed,
) -> Fixed {
    if reference == Fixed::ZERO || distance == Fixed::ZERO || ackermann == Fixed::ZERO {
        return reference;
    }
    // tan(δw) = L·t / (L − x·t): the wheel points at the same turning centre as the axle.
    let t = reference.tan();
    let sign = distance.signum();
    let numerator = distance * t * sign;
    let denominator = (distance - lateral * t) * sign;
    let mut exact = numerator.atan2(denominator);
    // Past the turning centre the geometry has no answer: hold at a quarter turn.
    let limit = Fixed::HALF_PI;
    exact = exact.clamp(-limit, limit);
    reference + (exact - reference) * ackermann.clamp(Fixed::ZERO, Fixed::ONE)
}

#[cfg(test)]
#[allow(clippy::float_arithmetic)]
mod tests {
    use super::*;

    #[test]
    fn inner_wheel_turns_more() {
        let delta = Fixed::from_ratio(3, 10);
        let inner = ackermann_angle(
            delta,
            Fixed::from_ratio(27, 10),
            Fixed::from_ratio(8, 10),
            Fixed::ONE,
        );
        let outer = ackermann_angle(
            delta,
            Fixed::from_ratio(27, 10),
            -Fixed::from_ratio(8, 10),
            Fixed::ONE,
        );
        assert!(inner > delta && outer < delta);
        // Both point at one centre: L / tan(δ) ± x agree.
        let r_inner = 2.7 / inner.to_f64().tan_approx() + 0.8;
        let r_outer = 2.7 / outer.to_f64().tan_approx() - 0.8;
        assert!((r_inner - r_outer).abs() < 0.01, "{r_inner} {r_outer}");
        assert_eq!(
            ackermann_angle(delta, Fixed::ONE, Fixed::ONE, Fixed::ZERO),
            delta
        );
    }

    trait TanApprox {
        fn tan_approx(self) -> f64;
    }
    impl TanApprox for f64 {
        fn tan_approx(self) -> f64 {
            Fixed::from_f64(self).tan().to_f64()
        }
    }

    #[test]
    fn rate_limited_and_speed_sensitive() {
        let desc = SteeringDesc::default();
        let mut s = Steering::default();
        let dt = Fixed::from_ratio(1, 64);
        s.update(&desc, Fixed::ONE, Fixed::ZERO, dt);
        assert!(s.angle < Fixed::ZERO && s.angle > -(desc.rate * dt) - Fixed::EPSILON);
        for _ in 0..200 {
            s.update(&desc, Fixed::ONE, Fixed::from_int(40), dt);
        }
        assert_eq!(s.angle, -desc.high_speed_angle);
    }
}
