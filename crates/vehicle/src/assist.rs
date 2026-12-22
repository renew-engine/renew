//! Driver assists: anti-lock brakes and traction control, and aerodynamics.

use renew_fixed::{Digest, Fixed, Vec3};

/// Anti-lock brakes: brake pressure is released while a wheel's slip ratio is below
/// `−slip_threshold` and reapplied otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AbsDesc {
    /// Slip ratio (as a positive number) past which a braked wheel counts as locking.
    pub slip_threshold: Fixed,
    /// Pressure fraction released per second while locking.
    pub release_rate: Fixed,
    /// Pressure fraction reapplied per second otherwise.
    pub apply_rate: Fixed,
    /// Below this speed (m/s) the system stays out of the way, so a car can stop and park.
    pub min_speed: Fixed,
    /// Least pressure fraction the system leaves.
    pub min_pressure: Fixed,
}

impl Default for AbsDesc {
    /// Threshold 0.15, release 12/s, reapply 6/s, active above 2 m/s, down to 20% pressure.
    fn default() -> Self {
        Self {
            slip_threshold: Fixed::from_ratio(15, 100),
            release_rate: Fixed::from_int(12),
            apply_rate: Fixed::from_int(6),
            min_speed: Fixed::from_int(2),
            min_pressure: Fixed::from_ratio(1, 5),
        }
    }
}

/// One wheel's anti-lock state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Abs {
    /// Brake pressure fraction 0..=1 the system lets through.
    pub pressure: Fixed,
    /// Whether it is holding pressure back.
    pub active: bool,
}

impl Default for Abs {
    fn default() -> Self {
        Self {
            pressure: Fixed::ONE,
            active: false,
        }
    }
}

impl Abs {
    /// Updates from the wheel's slip ratio, the vehicle speed (m/s) and whether the brake is
    /// applied, over `dt` seconds; returns the pressure fraction.
    pub fn update(
        &mut self,
        desc: &AbsDesc,
        slip_ratio: Fixed,
        speed: Fixed,
        braking: bool,
        dt: Fixed,
    ) -> Fixed {
        let locking = braking && speed.abs() > desc.min_speed && slip_ratio < -desc.slip_threshold;
        if locking {
            self.pressure = (self.pressure - desc.release_rate * dt).max(desc.min_pressure);
        } else {
            self.pressure = (self.pressure + desc.apply_rate * dt).min(Fixed::ONE);
        }
        self.active = braking && self.pressure < Fixed::ONE;
        self.pressure
    }

    /// Folds the state into a digest.
    pub fn digest(&self, d: &mut Digest) {
        d.write_fixed(self.pressure);
        d.write_bool(self.active);
    }
}

/// Traction control: engine torque is cut while a driven wheel's slip ratio is above
/// `slip_threshold`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TractionControlDesc {
    /// Slip ratio past which a driven wheel counts as spinning.
    pub slip_threshold: Fixed,
    /// Torque fraction cut per second while spinning.
    pub cut_rate: Fixed,
    /// Torque fraction restored per second otherwise.
    pub recover_rate: Fixed,
    /// Least torque fraction left.
    pub min_torque: Fixed,
}

impl Default for TractionControlDesc {
    /// Threshold 0.12, cut 8/s, restore 3/s, down to 10% torque.
    fn default() -> Self {
        Self {
            slip_threshold: Fixed::from_ratio(12, 100),
            cut_rate: Fixed::from_int(8),
            recover_rate: Fixed::from_int(3),
            min_torque: Fixed::from_ratio(1, 10),
        }
    }
}

/// Traction control state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TractionControl {
    /// Engine torque fraction 0..=1 the system lets through.
    pub torque: Fixed,
    /// Whether it is cutting torque.
    pub active: bool,
}

impl Default for TractionControl {
    fn default() -> Self {
        Self {
            torque: Fixed::ONE,
            active: false,
        }
    }
}

impl TractionControl {
    /// Updates from the largest slip ratio among the driven wheels over `dt` seconds;
    /// returns the torque fraction. The cut is proportional to how far the slip is past the
    /// threshold (full rate at twice the threshold), so the system settles near the
    /// threshold instead of cycling.
    pub fn update(&mut self, desc: &TractionControlDesc, max_slip: Fixed, dt: Fixed) -> Fixed {
        if max_slip > desc.slip_threshold {
            let excess = (max_slip - desc.slip_threshold)
                .div_or(desc.slip_threshold, Fixed::ONE)
                .min(Fixed::ONE);
            self.torque = (self.torque - desc.cut_rate * excess * dt).max(desc.min_torque);
        } else {
            self.torque = (self.torque + desc.recover_rate * dt).min(Fixed::ONE);
        }
        self.active = self.torque < Fixed::ONE;
        self.torque
    }

    /// Folds the state into a digest.
    pub fn digest(&self, d: &mut Digest) {
        d.write_fixed(self.torque);
        d.write_bool(self.active);
    }
}

/// Aerodynamic drag and lift.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AeroDesc {
    /// Drag coefficient times frontal area, m².
    pub drag_area: Fixed,
    /// Lift coefficient times area, m²; negative is downforce.
    pub lift_area: Fixed,
    /// Air density, kg/m³.
    pub air_density: Fixed,
    /// Where lift acts, in the body's local frame; placing it ahead of or behind the centre
    /// of mass sets the front/rear balance of downforce.
    pub centre_of_pressure: Vec3,
}

impl Default for AeroDesc {
    /// `CdA` 0.7 m², no lift, sea-level air, pressure at the body origin.
    fn default() -> Self {
        Self {
            drag_area: Fixed::from_ratio(7, 10),
            lift_area: Fixed::ZERO,
            air_density: Fixed::from_ratio(1225, 1000),
            centre_of_pressure: Vec3::ZERO,
        }
    }
}

impl AeroDesc {
    /// Drag force (N, world) on a body moving at `velocity` m/s through still air:
    /// `−½·ρ·CdA·|v|·v`.
    #[must_use]
    pub fn drag(&self, velocity: Vec3) -> Vec3 {
        let speed = velocity.length();
        velocity * -(self.air_density * self.drag_area * speed * Fixed::HALF)
    }

    /// Lift along the body's up axis (N; negative presses it down) at `forward_speed` m/s.
    #[must_use]
    pub fn lift(&self, forward_speed: Fixed) -> Fixed {
        self.air_density * self.lift_area * forward_speed * forward_speed * Fixed::HALF
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_releases_a_locking_wheel_only_at_speed() {
        let desc = AbsDesc::default();
        let dt = Fixed::from_ratio(1, 64);
        let mut a = Abs::default();
        a.update(&desc, -Fixed::HALF, Fixed::from_int(20), true, dt);
        assert!(a.pressure < Fixed::ONE && a.active);
        let mut parked = Abs::default();
        parked.update(&desc, -Fixed::ONE, Fixed::ZERO, true, dt);
        assert_eq!(parked.pressure, Fixed::ONE);
    }

    #[test]
    fn drag_opposes_motion_and_grows_with_square_of_speed() {
        let aero = AeroDesc::default();
        let d10 = aero.drag(Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(10)));
        let d20 = aero.drag(Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(20)));
        assert!(d10.z < Fixed::ZERO);
        assert!((d20.z - d10.z * Fixed::from_int(4)).abs() < Fixed::from_ratio(1, 100));
    }
}
