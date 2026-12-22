//! What a vehicle is made of: chassis, wheels, axles and the drivetrain parts.

use core::hash::{Hash, Hasher};

use renew_fixed::{Digest, Fixed, Vec3};
use renew_rigid::ColliderDesc;

use crate::VehicleError;

/// Most axles a vehicle may have.
pub(crate) const MAX_AXLES: usize = 16;
/// Least spin inertia of a wheel or an engine, kg·m²: lighter parts would need a smaller
/// step than a vehicle tick to follow.
pub const MIN_SPIN_INERTIA: Fixed = Fixed::from_ratio(1, 100);
/// Least principal moment of a chassis, kg·m².
pub const MIN_CHASSIS_INERTIA: Fixed = Fixed::from_ratio(1, 100);
/// Most solver sweeps per tick a description may ask for.
pub const MAX_SOLVER_ITERATIONS: u32 = 64;
use crate::assist::{AbsDesc, AeroDesc, TractionControlDesc};
use crate::drivetrain::{ClutchDesc, DifferentialKind, EngineDesc, GearboxDesc};
use crate::steering::SteeringDesc;
use crate::suspension::SuspensionDesc;
use crate::tyre::TyreDesc;

/// How a wheel finds the ground.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContactMode {
    /// A ray along the suspension: cheapest; the wheel rides on one point.
    #[default]
    Ray,
    /// A sphere of the wheel's radius swept along the suspension: rounds over steps.
    Sphere,
    /// A cylinder of the wheel's radius and width, turned with the steering, swept along the
    /// suspension: rides up curbs and bumps the way the tyre would.
    Cylinder,
}

/// One wheel with its suspension and tyre.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WheelDesc {
    /// Where the suspension is mounted, in the chassis body's local frame (metres).
    pub attachment: Vec3,
    /// The direction the suspension extends, chassis-local (normally −Y; normalised).
    pub direction: Vec3,
    /// Tyre radius, metres.
    pub radius: Fixed,
    /// Tyre width, metres (cylinder contact).
    pub width: Fixed,
    /// Spin inertia of wheel, tyre, brake disc and hub, kg·m².
    pub inertia: Fixed,
    /// The suspension.
    pub suspension: SuspensionDesc,
    /// The tyre.
    pub tyre: TyreDesc,
    /// How the wheel finds the ground.
    pub contact: ContactMode,
    /// Contacts whose normal leans further than this from the suspension axis are ignored
    /// (radians): a wheel does not climb a wall.
    pub max_slope: Fixed,
}

impl WheelDesc {
    /// A wheel at `attachment` with the default suspension and tyre, radius 0.33 m, width
    /// 0.22 m, inertia 1.2 kg·m², ray contact, 60 degree slope limit.
    #[must_use]
    pub fn at(attachment: Vec3) -> Self {
        Self {
            attachment,
            direction: -Vec3::Y,
            radius: Fixed::from_ratio(33, 100),
            width: Fixed::from_ratio(22, 100),
            inertia: Fixed::from_ratio(6, 5),
            suspension: SuspensionDesc::default(),
            tyre: TyreDesc::default(),
            contact: ContactMode::Ray,
            max_slope: Fixed::from_ratio(1047, 1000),
        }
    }
}

/// A pair of wheels (or one) that share steering, drive, brakes and an anti-roll bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AxleDesc {
    /// Index of the left wheel.
    pub left: usize,
    /// Index of the right wheel (the same as `left` for a one-wheel axle).
    pub right: usize,
    /// Share of the steering angle: 1 steers fully, 0 not at all, negative steers the other
    /// way (rear-wheel steering).
    pub steer: Fixed,
    /// Share of the engine torque this axle receives through an open centre differential;
    /// the shares of all axles add up to one (0: not driven).
    pub drive_share: Fixed,
    /// The differential between the axle's two wheels.
    pub differential: DifferentialKind,
    /// Anti-roll bar rate, N/m of compression difference.
    pub anti_roll: Fixed,
    /// Brake torque per wheel at full pedal, N·m.
    pub brake_torque: Fixed,
    /// Handbrake torque per wheel, N·m.
    pub handbrake_torque: Fixed,
}

impl AxleDesc {
    /// An axle of two wheels, not steered, not driven, no brakes.
    #[must_use]
    pub fn new(left: usize, right: usize) -> Self {
        Self {
            left,
            right,
            steer: Fixed::ZERO,
            drive_share: Fixed::ZERO,
            differential: DifferentialKind::Open,
            anti_roll: Fixed::ZERO,
            brake_torque: Fixed::ZERO,
            handbrake_torque: Fixed::ZERO,
        }
    }

    /// The axle's wheels: left, then right unless it is the same wheel.
    pub fn wheels(&self) -> impl Iterator<Item = usize> + use<> {
        let right = (self.right != self.left).then_some(self.right);
        core::iter::once(self.left).chain(right)
    }
}

/// The chassis body.
#[derive(Clone, Debug)]
pub struct ChassisDesc {
    /// Collision shapes of the body (their densities are ignored: `mass` decides).
    pub colliders: Vec<ColliderDesc>,
    /// Mass of the whole vehicle, kg.
    pub mass: Fixed,
    /// Centre of mass in the body's local frame, metres.
    pub center_of_mass: Vec3,
    /// Principal moments of inertia along the body axes, kg·m²; `None` takes the colliders'
    /// inertia scaled to `mass`.
    pub inertia: Option<Vec3>,
}

/// Everything that describes a vehicle. Defaults are documented starting points to tune
/// from, not a model of any particular machine.
#[derive(Clone, Debug)]
pub struct VehicleDesc {
    /// The chassis body.
    pub chassis: ChassisDesc,
    /// The wheels.
    pub wheels: Vec<WheelDesc>,
    /// The axles, each naming its wheels.
    pub axles: Vec<AxleDesc>,
    /// The engine.
    pub engine: EngineDesc,
    /// The clutch.
    pub clutch: ClutchDesc,
    /// The gearbox.
    pub gearbox: GearboxDesc,
    /// The differential between driven axles: open splits torque by `drive_share`; locked
    /// and limited slip tie the axles' speeds together.
    pub center_differential: DifferentialKind,
    /// The steering.
    pub steering: SteeringDesc,
    /// Anti-lock brakes, when fitted.
    pub abs: Option<AbsDesc>,
    /// Traction control, when fitted.
    pub traction_control: Option<TractionControlDesc>,
    /// Aerodynamics.
    pub aero: AeroDesc,
    /// Solver sweeps per tick over the wheel and drivetrain rows.
    pub solver_iterations: u32,
    /// Collision layers the wheels stand on (a query mask).
    pub query_mask: u32,
    /// Whether the vehicle may put its chassis to sleep when parked.
    pub allow_sleep: bool,
    /// Slip speed (m/s) at which skid telemetry starts.
    pub skid_start: Fixed,
    /// Slip speed (m/s) at which skid telemetry is full.
    pub skid_full: Fixed,
}

impl VehicleDesc {
    /// A four-wheeled, rear-wheel-drive car of 1400 kg: wheelbase 2.7 m, track 1.56 m,
    /// centre of mass about 0.5 m above the ground, 250 N·m engine, six-speed automatic, open
    /// differential, brakes biased 65% to the front with ABS, rear handbrake.
    ///
    /// The chassis body's origin is at the centre of its box; the wheels hang from mounts at
    /// the box's mid-height. Wheels are 0 front left, 1 front right, 2 rear left, 3 rear
    /// right; axle 0 is the front.
    #[must_use]
    pub fn car() -> Self {
        let half_track = Fixed::from_ratio(78, 100);
        let front = Fixed::from_ratio(135, 100);
        let rear = -Fixed::from_ratio(135, 100);
        let wheel = |x: Fixed, z: Fixed| WheelDesc::at(Vec3::new(x, Fixed::ZERO, z));
        let wheels = vec![
            wheel(half_track, front),
            wheel(-half_track, front),
            wheel(half_track, rear),
            wheel(-half_track, rear),
        ];
        let mut front_axle = AxleDesc::new(0, 1);
        front_axle.steer = Fixed::ONE;
        front_axle.anti_roll = Fixed::from_int(15_000);
        let mut rear_axle = AxleDesc::new(2, 3);
        rear_axle.drive_share = Fixed::ONE;
        rear_axle.anti_roll = Fixed::from_int(8_000);
        let mut desc = Self {
            chassis: ChassisDesc {
                colliders: vec![ColliderDesc::cuboid(Vec3::new(
                    Fixed::from_ratio(85, 100),
                    Fixed::from_ratio(3, 10),
                    Fixed::from_ratio(22, 10),
                ))],
                mass: Fixed::from_int(1400),
                center_of_mass: Vec3::new(Fixed::ZERO, -Fixed::from_ratio(1, 10), Fixed::ZERO),
                inertia: None,
            },
            wheels,
            axles: vec![front_axle, rear_axle],
            engine: EngineDesc::default(),
            clutch: ClutchDesc::default(),
            gearbox: GearboxDesc::default(),
            center_differential: DifferentialKind::Open,
            steering: SteeringDesc::default(),
            abs: Some(AbsDesc::default()),
            traction_control: None,
            aero: AeroDesc::default(),
            solver_iterations: 16,
            query_mask: u32::MAX,
            allow_sleep: true,
            skid_start: Fixed::from_ratio(1, 2),
            skid_full: Fixed::from_int(4),
        };
        desc.set_brakes(
            Fixed::from_int(6000),
            Fixed::from_ratio(65, 100),
            Fixed::from_int(1500),
        );
        desc
    }

    /// Spreads `total` N·m of brake torque at full pedal over the axles, `front_bias` of it to
    /// the front axle (axle 0) and the rest to the others, evenly per wheel; the last axle
    /// gets `handbrake` N·m per wheel. With a single axle it takes everything.
    pub fn set_brakes(&mut self, total: Fixed, front_bias: Fixed, handbrake: Fixed) {
        let count = self.axles.len();
        let bias = front_bias.clamp(Fixed::ZERO, Fixed::ONE);
        let rear_wheels: usize = self.axles.iter().skip(1).map(axle_wheel_count).sum();
        let last = count.saturating_sub(1);
        for (i, axle) in self.axles.iter_mut().enumerate() {
            let wheels = axle_wheel_count(axle);
            let share = if count == 1 {
                total
            } else if i == 0 {
                total * bias
            } else {
                total * (Fixed::ONE - bias)
            };
            let per_wheel = if i == 0 || count == 1 {
                share.div_or_zero(Fixed::from_int(i32::try_from(wheels).unwrap_or(1)))
            } else {
                share.div_or_zero(Fixed::from_int(
                    i32::try_from(rear_wheels.max(1)).unwrap_or(1),
                ))
            };
            axle.brake_torque = per_wheel;
            axle.handbrake_torque = if i == last { handbrake } else { Fixed::ZERO };
        }
    }

    /// Checks indices and ranges; the vehicle refuses a description that fails.
    ///
    /// # Errors
    /// [`VehicleError::NoWheels`], [`VehicleError::InvalidWheel`],
    /// [`VehicleError::InvalidAxle`], [`VehicleError::InvalidEngine`],
    /// [`VehicleError::InvalidGearbox`], [`VehicleError::InvalidClutch`],
    /// [`VehicleError::InvalidChassis`] or [`VehicleError::InvalidSolver`].
    pub fn validate(&self) -> Result<(), VehicleError> {
        if self.wheels.is_empty() {
            return Err(VehicleError::NoWheels);
        }
        if self.wheels.len() > 64 {
            return Err(VehicleError::InvalidWheel(64));
        }
        for (i, w) in self.wheels.iter().enumerate() {
            let s = &w.suspension;
            let ok = w.radius > Fixed::ZERO
                && w.inertia >= MIN_SPIN_INERTIA
                && w.width >= Fixed::ZERO
                && s.min_length >= Fixed::ZERO
                && s.max_length > s.min_length
                && s.stiffness >= Fixed::ZERO
                && s.bump_damping >= Fixed::ZERO
                && s.rebound_damping >= Fixed::ZERO
                && w.direction.length_squared() > Fixed::ZERO
                && w.tyre.longitudinal_relaxation > Fixed::ZERO
                && w.tyre.lateral_relaxation > Fixed::ZERO;
            if !ok {
                return Err(VehicleError::InvalidWheel(i));
            }
        }
        if self.axles.len() > MAX_AXLES {
            return Err(VehicleError::InvalidAxle(MAX_AXLES));
        }
        let mut used = vec![false; self.wheels.len()];
        let mut share = Fixed::ZERO;
        for (i, a) in self.axles.iter().enumerate() {
            if a.left >= self.wheels.len() || a.right >= self.wheels.len() {
                return Err(VehicleError::InvalidAxle(i));
            }
            for w in a.wheels() {
                if used[w] {
                    return Err(VehicleError::InvalidAxle(i));
                }
                used[w] = true;
            }
            if a.drive_share < Fixed::ZERO
                || a.brake_torque < Fixed::ZERO
                || a.handbrake_torque < Fixed::ZERO
            {
                return Err(VehicleError::InvalidAxle(i));
            }
            share += a.drive_share;
        }
        if share > Fixed::ZERO && (share - Fixed::ONE).abs() > Fixed::from_ratio(1, 100) {
            return Err(VehicleError::InvalidAxle(self.axles.len()));
        }
        let e = &self.engine;
        let ascending = e.torque_curve.windows(2).all(|p| p[0].0 < p[1].0);
        if e.torque_curve.is_empty()
            || !ascending
            || e.inertia < MIN_SPIN_INERTIA
            || e.limiter_rpm <= e.idle_rpm
            || e.stall_rpm < Fixed::ZERO
            || e.stall_rpm > e.idle_rpm
        {
            return Err(VehicleError::InvalidEngine);
        }
        if self.clutch.max_torque < Fixed::ZERO || self.clutch.engage_time < Fixed::ZERO {
            return Err(VehicleError::InvalidClutch);
        }
        let g = &self.gearbox;
        if g.ratios.is_empty()
            || g.ratios.iter().any(|&r| r <= Fixed::ZERO)
            || g.final_drive <= Fixed::ZERO
            || g.reverse_ratio <= Fixed::ZERO
        {
            return Err(VehicleError::InvalidGearbox);
        }
        let inertia_ok = self
            .chassis
            .inertia
            .is_none_or(|i| i.min_component() >= MIN_CHASSIS_INERTIA);
        if self.chassis.mass <= Fixed::ZERO || !inertia_ok {
            return Err(VehicleError::InvalidChassis);
        }
        if !(1..=MAX_SOLVER_ITERATIONS).contains(&self.solver_iterations) {
            return Err(VehicleError::InvalidSolver);
        }
        Ok(())
    }
}

/// Number of distinct wheels on an axle.
pub(crate) fn axle_wheel_count(axle: &AxleDesc) -> usize {
    if axle.left == axle.right { 1 } else { 2 }
}

/// Feeds `std::hash::Hash` into the engine's FNV-1a digest, writing every integer
/// little-endian so the result is the same on every target.
struct DescHasher(Digest);

impl Hasher for DescHasher {
    fn finish(&self) -> u64 {
        self.0.finish()
    }
    fn write(&mut self, bytes: &[u8]) {
        self.0.write_bytes(bytes);
    }
    fn write_u8(&mut self, v: u8) {
        self.0.write_u8(v);
    }
    fn write_u16(&mut self, v: u16) {
        self.0.write_u16(v);
    }
    fn write_u32(&mut self, v: u32) {
        self.0.write_u32(v);
    }
    fn write_u64(&mut self, v: u64) {
        self.0.write_u64(v);
    }
    fn write_u128(&mut self, v: u128) {
        self.0.write_bytes(&v.to_le_bytes());
    }
    fn write_usize(&mut self, v: usize) {
        self.0.write_len(v);
    }
    fn write_i8(&mut self, v: i8) {
        self.0.write_bytes(&v.to_le_bytes());
    }
    fn write_i16(&mut self, v: i16) {
        self.0.write_bytes(&v.to_le_bytes());
    }
    fn write_i32(&mut self, v: i32) {
        self.0.write_i32(v);
    }
    fn write_i64(&mut self, v: i64) {
        self.0.write_i64(v);
    }
    fn write_i128(&mut self, v: i128) {
        self.0.write_bytes(&v.to_le_bytes());
    }
    fn write_isize(&mut self, v: isize) {
        self.0.write_i64(i64::try_from(v).unwrap_or(i64::MAX));
    }
}

impl VehicleDesc {
    /// FNV-1a over every number in the description (the chassis colliders by count only: the
    /// world's digest covers them), the same on every target. Two vehicles built from
    /// differently tuned descriptions digest differently from the first tick.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = DescHasher(Digest::new());
        self.chassis.mass.hash(&mut h);
        self.chassis.center_of_mass.hash(&mut h);
        self.chassis.inertia.hash(&mut h);
        self.chassis.colliders.len().hash(&mut h);
        self.wheels.hash(&mut h);
        self.axles.hash(&mut h);
        self.engine.hash(&mut h);
        self.clutch.hash(&mut h);
        self.gearbox.hash(&mut h);
        self.center_differential.hash(&mut h);
        self.steering.hash(&mut h);
        self.abs.hash(&mut h);
        self.traction_control.hash(&mut h);
        self.aero.hash(&mut h);
        self.solver_iterations.hash(&mut h);
        self.query_mask.hash(&mut h);
        self.allow_sleep.hash(&mut h);
        self.skid_start.hash(&mut h);
        self.skid_full.hash(&mut h);
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn integer_hashes_always_use_little_endian_bytes() {
        let mut h = DescHasher(Digest::new());
        h.write_i8(-2);
        h.write_i16(-2);
        h.write_i32(-2);
        h.write_i128(-2);
        h.write_u16(256);
        h.write_u64(256);
        h.write_u128(256);
        let mut raw = DescHasher(Digest::new());
        for width in [1, 2, 4, 16] {
            raw.write(&[254]);
            raw.write(&[255; 15][..width - 1]);
        }
        for width in [2, 8, 16] {
            raw.write(&[0, 1]);
            raw.write(&[0; 14][..width - 2]);
        }
        assert_eq!(h.finish(), raw.finish());
    }
}
