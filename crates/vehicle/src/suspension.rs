//! Suspension: a spring with preload, separate bump and rebound damping, travel limits with a
//! progressive bump stop, and anti-roll bars.
//!
//! Lengths are measured along the suspension direction from the attachment point on the body
//! to the wheel centre: `min_length` is full bump (most compressed), `max_length` full droop.

use renew_fixed::Fixed;

/// Standard gravity used by [`SuspensionDesc::tuned`], m/s².
const STANDARD_GRAVITY: Fixed = Fixed::from_ratio(981, 100);

/// One wheel's suspension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SuspensionDesc {
    /// Length at full bump, metres. Compressing past it meets a hard stop.
    pub min_length: Fixed,
    /// Length at full droop, metres. The wheel hangs here when unloaded.
    pub max_length: Fixed,
    /// Spring rate, N/m.
    pub stiffness: Fixed,
    /// Spring force at full droop, N (a preloaded spring holds the car higher).
    pub preload: Fixed,
    /// Damping while compressing, N·s/m.
    pub bump_damping: Fixed,
    /// Damping while extending, N·s/m.
    pub rebound_damping: Fixed,
    /// The last part of the travel before full bump over which the bump stop acts, metres.
    pub bump_stop_length: Fixed,
    /// Bump stop rate: the stop adds `k·p²/l` at penetration `p` into its length `l`, so its
    /// rate rises from zero to `2k` at full bump.
    pub bump_stop_stiffness: Fixed,
}

impl Default for SuspensionDesc {
    /// [`SuspensionDesc::tuned`] for 350 kg at 1.5 Hz, damping ratio 0.35, travel 0.1..0.35 m,
    /// a third of the travel used at rest.
    fn default() -> Self {
        Self::tuned(
            Fixed::from_int(350),
            Fixed::from_ratio(3, 2),
            Fixed::from_ratio(35, 100),
            Fixed::from_ratio(1, 10),
            Fixed::from_ratio(35, 100),
            Fixed::from_ratio(1, 3),
        )
    }
}

impl SuspensionDesc {
    /// A suspension tuned by ride frequency.
    ///
    /// `sprung_mass` (kg) is the mass this corner carries, `frequency` the ride frequency in
    /// Hz, `damping_ratio` the fraction of critical damping (bump gets two thirds of it,
    /// rebound four thirds). The spring is preloaded so that, under standard gravity, the
    /// wheel sits `static_fraction` of the travel into its stroke from full droop. The bump
    /// stop covers the last fifth of the travel at five times the spring rate.
    #[must_use]
    pub fn tuned(
        sprung_mass: Fixed,
        frequency: Fixed,
        damping_ratio: Fixed,
        min_length: Fixed,
        max_length: Fixed,
        static_fraction: Fixed,
    ) -> Self {
        let omega = Fixed::TAU * frequency;
        let stiffness = sprung_mass * omega * omega;
        let critical = Fixed::TWO * (stiffness * sprung_mass).sqrt_or_zero();
        let damping = critical * damping_ratio;
        let travel = (max_length - min_length).max(Fixed::ZERO);
        let static_compression = travel * static_fraction.clamp(Fixed::ZERO, Fixed::ONE);
        let weight = sprung_mass * STANDARD_GRAVITY;
        Self {
            min_length,
            max_length,
            stiffness,
            preload: (weight - stiffness * static_compression).max(Fixed::ZERO),
            bump_damping: damping * Fixed::from_ratio(2, 3),
            rebound_damping: damping * Fixed::from_ratio(4, 3),
            bump_stop_length: travel * Fixed::from_ratio(1, 5),
            bump_stop_stiffness: stiffness * Fixed::from_int(5),
        }
    }

    /// Travel from full droop to full bump, metres.
    #[must_use]
    pub fn travel(&self) -> Fixed {
        (self.max_length - self.min_length).max(Fixed::ZERO)
    }

    /// Compression at `length`: zero at full droop, the travel at full bump.
    #[must_use]
    pub fn compression(&self, length: Fixed) -> Fixed {
        (self.max_length - length).max(Fixed::ZERO)
    }

    /// Penetration into the bump stop at `length`, metres: no more than its length, since
    /// past full bump the hard stop, not the spring, holds the wheel.
    fn bump_stop_penetration(&self, length: Fixed) -> Fixed {
        (self.min_length + self.bump_stop_length - length.max(self.min_length)).max(Fixed::ZERO)
    }

    /// Spring and bump-stop force at `length`, N (never negative). Past full bump it stays at
    /// its full-bump value: the hard stop takes the rest.
    #[must_use]
    pub fn spring_force(&self, length: Fixed) -> Fixed {
        let mut force =
            self.preload + self.stiffness * self.compression(length.max(self.min_length));
        let p = self.bump_stop_penetration(length);
        if p > Fixed::ZERO && self.bump_stop_length > Fixed::ZERO {
            force += self
                .bump_stop_stiffness
                .mul_div(p * p, self.bump_stop_length);
        }
        force.max(Fixed::ZERO)
    }

    /// Rate of the spring and bump stop together at `length`, N/m.
    #[must_use]
    pub fn spring_rate(&self, length: Fixed) -> Fixed {
        let mut rate = self.stiffness;
        let p = self.bump_stop_penetration(length);
        if p > Fixed::ZERO && self.bump_stop_length > Fixed::ZERO {
            rate += (Fixed::TWO * self.bump_stop_stiffness).mul_div(p, self.bump_stop_length);
        }
        rate.max(Fixed::ZERO)
    }

    /// Damping coefficient for a stroke at `compression_speed` m/s (positive: compressing).
    #[must_use]
    pub fn damping(&self, compression_speed: Fixed) -> Fixed {
        if compression_speed >= Fixed::ZERO {
            self.bump_damping
        } else {
            self.rebound_damping
        }
    }

    /// Damper force at `compression_speed` m/s, N (positive pushes the wheel away from the
    /// body).
    #[must_use]
    pub fn damper_force(&self, compression_speed: Fixed) -> Fixed {
        self.damping(compression_speed) * compression_speed
    }

    /// The whole strut force at `length` and `compression_speed`, never pulling (N).
    #[must_use]
    pub fn force(&self, length: Fixed, compression_speed: Fixed) -> Fixed {
        (self.spring_force(length) + self.damper_force(compression_speed)).max(Fixed::ZERO)
    }
}

/// The force an anti-roll bar of `stiffness` N/m adds to the left wheel of an axle (the
/// right wheel takes the negative), from the two compressions in metres.
#[must_use]
pub fn anti_roll_force(
    stiffness: Fixed,
    left_compression: Fixed,
    right_compression: Fixed,
) -> Fixed {
    stiffness * (left_compression - right_compression)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuned_spring_holds_its_load_at_the_static_point() {
        let s = SuspensionDesc::default();
        let rest = s.max_length - s.travel() / Fixed::from_int(3);
        let held = s.spring_force(rest);
        let weight = Fixed::from_int(350) * STANDARD_GRAVITY;
        assert!(
            (held - weight).abs() < Fixed::from_int(20),
            "{held} vs {weight}"
        );
        // The stop stiffens towards full bump.
        assert!(s.spring_rate(s.min_length) > s.stiffness * Fixed::from_int(5));
        assert_eq!(s.spring_rate(s.max_length), s.stiffness);
        // Rebound damps harder than bump.
        assert!(s.damping(-Fixed::ONE) > s.damping(Fixed::ONE));
    }
}
