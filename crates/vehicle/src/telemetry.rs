//! What a vehicle reports each tick, for audio, effects, cameras and HUDs.

use renew_fixed::{Angle, Fixed, Vec3};
use renew_rigid::ColliderHandle;

use crate::surface::SurfaceId;

/// One wheel's state after a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WheelTelemetry {
    /// Whether the wheel touches the ground.
    pub grounded: bool,
    /// Contact point, world (meaningful when grounded).
    pub point: Vec3,
    /// Ground normal at the contact, world.
    pub normal: Vec3,
    /// The collider under the wheel ([`ColliderHandle::INVALID`] in the air).
    pub collider: ColliderHandle,
    /// The surface under the wheel.
    pub surface: SurfaceId,
    /// Suspension length, metres.
    pub length: Fixed,
    /// Compression as a fraction of the travel: 0 full droop, 1 full bump.
    pub compression: Fixed,
    /// Normal load, N.
    pub load: Fixed,
    /// Slip ratio the tyre works at (positive: wheelspin, negative: locking).
    pub slip_ratio: Fixed,
    /// Slip angle the tyre works at, radians.
    pub slip_angle: Fixed,
    /// Speed at which the contact patch slides over the ground, m/s.
    pub slip_speed: Fixed,
    /// Skid intensity 0..=1, from the slip speed (zero in the air).
    pub skid: Fixed,
    /// Spin rate, rad/s (positive rolls forward).
    pub angular_velocity: Fixed,
    /// Accumulated spin angle, for drawing the wheel.
    pub rotation: Angle,
    /// Steering angle of this wheel, radians (positive: left).
    pub steer_angle: Fixed,
    /// Longitudinal tyre force, N (positive pushes the vehicle forward).
    pub longitudinal_force: Fixed,
    /// Lateral tyre force, N (positive pushes toward the wheel's left).
    pub lateral_force: Fixed,
    /// Brake torque applied, N·m (after anti-lock).
    pub brake_torque: Fixed,
}

impl Default for WheelTelemetry {
    fn default() -> Self {
        Self {
            grounded: false,
            point: Vec3::ZERO,
            normal: Vec3::Y,
            collider: ColliderHandle::INVALID,
            surface: SurfaceId::DEFAULT,
            length: Fixed::ZERO,
            compression: Fixed::ZERO,
            load: Fixed::ZERO,
            slip_ratio: Fixed::ZERO,
            slip_angle: Fixed::ZERO,
            slip_speed: Fixed::ZERO,
            skid: Fixed::ZERO,
            angular_velocity: Fixed::ZERO,
            rotation: Angle::ZERO,
            steer_angle: Fixed::ZERO,
            longitudinal_force: Fixed::ZERO,
            lateral_force: Fixed::ZERO,
            brake_torque: Fixed::ZERO,
        }
    }
}

/// The vehicle's state after a tick.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[allow(clippy::struct_excessive_bools)]
pub struct Telemetry {
    /// Engine speed, rpm.
    pub rpm: Fixed,
    /// Gear: −1 reverse, 0 neutral, 1.. forward (the gear being shifted into while shifting).
    pub gear: i32,
    /// Whether the parking pawl is in (the gear then reads 0).
    pub parked: bool,
    /// Whether a shift is in progress.
    pub shifting: bool,
    /// Speed along the chassis forward axis, m/s (negative backwards).
    pub speed: Fixed,
    /// Throttle the engine runs (after the governor, limiter and traction control).
    pub throttle: Fixed,
    /// Engine torque, N·m.
    pub engine_torque: Fixed,
    /// Clutch engagement 0..=1.
    pub clutch: Fixed,
    /// Whether the rev limiter is cutting the fuel.
    pub limiter: bool,
    /// Whether anti-lock is holding pressure back on any wheel.
    pub abs_active: bool,
    /// Whether traction control is cutting torque.
    pub tcs_active: bool,
    /// Number of wheels on the ground.
    pub grounded_wheels: u32,
    /// Whether the chassis is asleep (parked).
    pub asleep: bool,
    /// Per wheel, in description order.
    pub wheels: Vec<WheelTelemetry>,
}
