//! One vehicle: its state and the tick that turns driver input into forces on the chassis.

use renew_fixed::{Angle, Digest, Fine, FineMat3, FineVec3, Fixed, Mat3, Quat, Transform3, Vec3};
use renew_rigid::{
    AxisLocks, Body, BodyDesc, BodyHandle, BodyKind, ColliderHandle, MassProperties, QueryFilter,
    QueryScratch, Shape, World,
};

use crate::VehicleError;
use crate::assist::{Abs, TractionControl};
use crate::desc::{AxleDesc, ContactMode, MAX_AXLES, VehicleDesc, WheelDesc, axle_wheel_count};
use crate::drivetrain::{
    DifferentialKind, Engine, Gearbox, LimitedSlip, PendingShift, ShiftMode, rad_to_rpm, rpm_to_rad,
};
use crate::solver::{Bound, NO_BODY, Solver};
use crate::steering::{Steering, ackermann_angle};
use crate::surface::{Surface, SurfaceId, Surfaces};
use crate::suspension::anti_roll_force;
use crate::telemetry::{Telemetry, WheelTelemetry};
use crate::tyre::{TyrePeaks, TyreState};

/// Below this speed (m/s) the vehicle counts as stopped for gear selection.
const STILL_SPEED: Fixed = Fixed::from_ratio(1, 2);
/// Fraction of a bottomed-out suspension's overlap removed per step.
const STOP_CORRECTION: Fixed = Fixed::from_ratio(1, 5);
/// Fastest the hard stop pushes the body back out, m/s: it removes approach speed and
/// corrects overlap slowly, so a hard landing is not thrown back up.
const STOP_MAX_PUSH: Fixed = Fixed::from_ratio(1, 5);
/// An impulse bound that never binds, N·s.
const UNBOUNDED: Fixed = Fixed::from_int(1 << 30);
/// Wheels turning slower than this (rad/s) may sleep.
const SLEEP_SPIN: Fixed = Fixed::from_ratio(1, 2);
/// Least rolling speed (m/s) the assists divide a slip speed by.
const CONTROL_SPEED_FLOOR: Fixed = Fixed::from_int(2);
/// Below this rolling speed (m/s) the assists take the direction of travel from the gear.
const DIRECTION_SPEED: Fixed = Fixed::from_ratio(1, 2);
/// An engine within this many rpm of the gearbox input counts as matched for engagement.
const SYNC_WINDOW_RPM: Fixed = Fixed::from_int(250);
/// A friction row below this share of its bound counts as gripping.
const GRIP_SHARE: Fixed = Fixed::from_ratio(98, 100);

/// A gear change the driver asks for on one tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShiftRequest {
    /// No change.
    #[default]
    None,
    /// One gear up (in an automatic: by hand, for `GearboxDesc::manual_hold`).
    Up,
    /// One gear down (in an automatic: by hand, for `GearboxDesc::manual_hold`).
    Down,
    /// This gear: −1 reverse, 0 neutral, 1.. forward. With an automatic gearbox any forward
    /// gear selects drive. A change of direction waits until the vehicle is nearly stopped.
    Gear(i8),
    /// Park: the parking pawl locks the gearbox output once the vehicle is nearly stopped.
    /// Any gear request takes it out.
    Park,
}

/// What the driver does. Pedals are 0..=1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DriverInput {
    /// Accelerator.
    pub throttle: Fixed,
    /// Brake pedal.
    pub brake: Fixed,
    /// Steering, −1..=1; +1 is full right.
    pub steer: Fixed,
    /// Handbrake.
    pub handbrake: Fixed,
    /// Clutch pedal (1 fully pressed: disengaged); used with a manual clutch.
    pub clutch: Fixed,
    /// A gear change; taken once, on the next update.
    pub shift: ShiftRequest,
}

/// Where a wheel touches the ground this tick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Contact {
    point: Vec3,
    normal: Vec3,
    /// The body under the wheel when it is dynamic (it takes the wheel's loads).
    body: BodyHandle,
    /// The body under the wheel, whatever its kind.
    support: BodyHandle,
    collider: ColliderHandle,
    surface_id: SurfaceId,
    surface: Surface,
    length: Fixed,
    /// Solver slot of the ground body when it moves under the wheel's loads.
    slot: u8,
    /// Velocity of the ground at the contact when it is not a solver body.
    ground_velocity: Vec3,
}

/// The rows one wheel put into the solver.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WheelRows {
    normal: Option<u16>,
    stop: Option<u16>,
    longitudinal: Option<u16>,
    lateral: Option<u16>,
    brake: Option<u16>,
    forward: Vec3,
    side: Vec3,
    brake_torque: Fixed,
    /// The spring's share of the normal impulse (spring, preload, bump stop, anti-roll bar),
    /// applied as a force over the step; the rest of the normal impulse acts at once.
    spring_impulse: Fixed,
    /// Slip ratio over the step as the assists read it, signed by the direction of travel
    /// (negative: a wheel locking, positive: a wheel spinning, whichever way the vehicle
    /// moves); the rolling speed is held at no less than `CONTROL_SPEED_FLOOR`.
    control_slip: Fixed,
}

/// Memory reused across vehicles and ticks.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scratch {
    pub(crate) solver: Solver,
    /// Working memory of the wheels' shape casts.
    query: QueryScratch,
    contacts: Vec<Option<Contact>>,
    rows: Vec<WheelRows>,
    ground: Vec<BodyHandle>,
    driven: Vec<(usize, Fixed)>,
}

/// One wheel's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct WheelState {
    angular_velocity: Fixed,
    rotation: Angle,
    length: Fixed,
    steer: Fixed,
    tyre: TyreState,
    abs: Abs,
    load: Fixed,
    warm_normal: Fixed,
    warm_long: Fixed,
    warm_lat: Fixed,
    warm_brake: Fixed,
    /// The body under the wheel last tick and its pose then (a parked vehicle wakes when it
    /// moves or goes away).
    support: BodyHandle,
    support_pose: Transform3,
}

/// A vehicle: a chassis body in a rigid-body world plus its wheels and drivetrain.
#[derive(Clone, Debug)]
pub struct Vehicle {
    chassis: BodyHandle,
    desc: VehicleDesc,
    desc_digest: u64,
    peaks: Vec<TyrePeaks>,
    axle_of: Vec<Option<usize>>,
    turn_centre: Fixed,
    drive_radius: Fixed,
    input: DriverInput,
    sleep_input: DriverInput,
    asleep: bool,
    steering: Steering,
    engine: Engine,
    gearbox: Gearbox,
    tcs: TractionControl,
    clutch: Fixed,
    last_ratio: Fixed,
    engaging: bool,
    engage_elapsed: Fixed,
    clutch_ramp: Fixed,
    rest_time: Fixed,
    warm_clutch: Fixed,
    warm_axle: Vec<Fixed>,
    warm_center: Vec<Fixed>,
    warm_sync: Fixed,
    warm_park: Fixed,
    wheels: Vec<WheelState>,
    telemetry: Telemetry,
}

/// The inverse mass per world axis and the world inverse inertia of `body`, in real units
/// (the world simulates a body too heavy for its number format scaled down; loads are given
/// real), with the body's locked axes zeroed as the world zeroes them.
fn solver_inverse(body: &Body) -> (FineVec3, FineMat3) {
    let mut inv_mass = body.inverse_mass_fine();
    let mut inv_inertia = body.inverse_local_inertia_fine();
    let mass = body.mass();
    let simulated = body.mass_fine().to_fixed();
    if simulated != mass && mass > Fixed::ZERO {
        let factor = simulated.div_or(mass, Fixed::ONE);
        inv_mass = inv_mass.scale(factor);
        inv_inertia = inv_inertia.scale(factor);
    }
    let mut world = inv_inertia.similarity(&body.rotation().to_mat3());
    let locks = body.locks();
    let mut axes = FineVec3::splat(inv_mass);
    if locks.contains(AxisLocks::LIN_X) {
        axes.x = Fine::ZERO;
    }
    if locks.contains(AxisLocks::LIN_Y) {
        axes.y = Fine::ZERO;
    }
    if locks.contains(AxisLocks::LIN_Z) {
        axes.z = Fine::ZERO;
    }
    for (axis, lock) in [AxisLocks::ANG_X, AxisLocks::ANG_Y, AxisLocks::ANG_Z]
        .into_iter()
        .enumerate()
    {
        if locks.contains(lock) {
            for k in 0..3 {
                set_entry(&mut world.cols[k], axis, Fine::ZERO);
                set_entry(&mut world.cols[axis], k, Fine::ZERO);
            }
        }
    }
    (axes, world)
}

fn set_entry(v: &mut FineVec3, index: usize, value: Fine) {
    match index {
        0 => v.x = value,
        1 => v.y = value,
        _ => v.z = value,
    }
}

/// `v` with the components on locked linear axes zeroed.
fn mask_linear(v: Vec3, inv_mass: FineVec3) -> Vec3 {
    let keep = |c: Fixed, m: Fine| if m == Fine::ZERO { Fixed::ZERO } else { c };
    Vec3::new(
        keep(v.x, inv_mass.x),
        keep(v.y, inv_mass.y),
        keep(v.z, inv_mass.z),
    )
}

fn fine_mul(m: FineVec3, v: Vec3) -> Vec3 {
    Vec3::new(m.x.mul_fixed(v.x), m.y.mul_fixed(v.y), m.z.mul_fixed(v.z))
}

impl Vehicle {
    /// Builds the vehicle state for `chassis` (already in the world).
    pub(crate) fn new(chassis: BodyHandle, desc: &VehicleDesc) -> Result<Self, VehicleError> {
        desc.validate()?;
        Ok(Self::from_validated(chassis, desc))
    }

    /// Build derived state once the wheel and axle references have been validated.
    pub(crate) fn from_validated(chassis: BodyHandle, desc: &VehicleDesc) -> Self {
        let mut axle_of = vec![None; desc.wheels.len()];
        for (a, axle) in desc.axles.iter().enumerate() {
            for w in axle.wheels() {
                axle_of[w] = Some(a);
            }
        }
        // The vehicle turns about the line through its unsteered wheels.
        let mut sum = Fixed::ZERO;
        let mut count = 0;
        for (i, w) in desc.wheels.iter().enumerate() {
            let steered = axle_of[i].is_some_and(|a| desc.axles[a].steer != Fixed::ZERO);
            if !steered {
                sum += w.attachment.z;
                count += 1;
            }
        }
        let turn_centre = if count > 0 {
            sum.div_or_zero(Fixed::from_int(count))
        } else {
            desc.chassis.center_of_mass.z
        };
        let driven: Vec<Fixed> = desc
            .axles
            .iter()
            .filter(|a| a.drive_share > Fixed::ZERO)
            .flat_map(AxleDesc::wheels)
            .map(|w| desc.wheels[w].radius)
            .collect();
        let drive_radius = if driven.is_empty() {
            Fixed::ONE
        } else {
            driven.iter().copied().sum::<Fixed>().div_or(
                Fixed::from_int(i32::try_from(driven.len()).unwrap_or(1)),
                Fixed::ONE,
            )
        };
        let wheels = desc
            .wheels
            .iter()
            .map(|w| WheelState {
                length: w.suspension.max_length,
                ..WheelState::default()
            })
            .collect();
        let start_gear = i32::from(desc.gearbox.mode == ShiftMode::Automatic);
        Self {
            chassis,
            desc_digest: desc.digest(),
            peaks: desc.wheels.iter().map(|w| w.tyre.peaks()).collect(),
            axle_of,
            turn_centre,
            drive_radius,
            input: DriverInput::default(),
            sleep_input: DriverInput::default(),
            asleep: false,
            steering: Steering::default(),
            engine: Engine::idling(&desc.engine),
            gearbox: Gearbox::in_gear(start_gear),
            tcs: TractionControl::default(),
            clutch: Fixed::ZERO,
            last_ratio: desc.gearbox.ratio(start_gear),
            engaging: false,
            engage_elapsed: Fixed::ZERO,
            clutch_ramp: Fixed::ONE,
            rest_time: Fixed::ZERO,
            warm_clutch: Fixed::ZERO,
            warm_axle: vec![Fixed::ZERO; desc.axles.len()],
            warm_center: vec![Fixed::ZERO; desc.axles.len()],
            warm_sync: Fixed::ZERO,
            warm_park: Fixed::ZERO,
            wheels,
            telemetry: Telemetry {
                wheels: vec![WheelTelemetry::default(); desc.wheels.len()],
                ..Telemetry::default()
            },
            desc: desc.clone(),
        }
    }

    /// Creates the chassis body and its colliders at `pose`, with the description's mass,
    /// centre of mass and inertia.
    pub(crate) fn create_chassis(
        world: &mut World,
        desc: &VehicleDesc,
        pose: Transform3,
    ) -> Result<BodyHandle, VehicleError> {
        desc.validate()?;
        if desc.chassis.colliders.is_empty() && desc.chassis.inertia.is_none() {
            return Err(VehicleError::InvalidChassis);
        }
        let body = world.create_body(
            &BodyDesc::dynamic()
                .at(pose.translation)
                .rotated(pose.rotation),
        );
        for c in &desc.chassis.colliders {
            if let Err(e) = world.create_collider(body, c) {
                world.remove_body(body);
                return Err(VehicleError::Rigid(e));
            }
        }
        let mass = desc.chassis.mass;
        let inertia = desc.chassis.inertia.map_or_else(
            || {
                let (shape_mass, shape_inertia) =
                    world.body(body).map_or((Fixed::ONE, Mat3::IDENTITY), |b| {
                        (b.mass(), b.local_inertia())
                    });
                shape_inertia * mass.div_or(shape_mass, Fixed::ONE)
            },
            Mat3::from_diagonal,
        );
        world.set_mass_properties(
            body,
            Some(MassProperties {
                mass,
                local_center: desc.chassis.center_of_mass,
                inertia,
            }),
        );
        Ok(body)
    }

    /// The chassis body.
    #[must_use]
    pub fn chassis(&self) -> BodyHandle {
        self.chassis
    }

    /// The description in force.
    #[must_use]
    pub fn desc(&self) -> &VehicleDesc {
        &self.desc
    }

    /// Replaces the description at run time (assists, brakes, tyres, engine, gearbox,
    /// suspension, wheels; upgrades and damage). Validated first; on an error nothing
    /// changes. Wheel, engine, gearbox and assist state carry over where they still fit: a
    /// change in the number of wheels or axles restarts those. The chassis part is not
    /// applied here: its body, colliders and mass belong to the world
    /// (`World::set_mass_properties`, `World::create_collider`).
    ///
    /// # Errors
    /// The description's validation error.
    pub fn set_desc(&mut self, desc: &VehicleDesc) -> Result<(), VehicleError> {
        let mut next = Self::new(self.chassis, desc)?;
        next.input = self.input;
        next.sleep_input = self.sleep_input;
        next.asleep = self.asleep;
        next.steering = self.steering;
        next.engine = self.engine;
        next.tcs = self.tcs;
        next.rest_time = self.rest_time;
        next.telemetry.clone_from(&self.telemetry);
        next.telemetry
            .wheels
            .resize(desc.wheels.len(), WheelTelemetry::default());
        if self.gearbox.gear() <= desc.gearbox.top_gear() {
            next.gearbox = self.gearbox;
            next.clutch = self.clutch;
            next.last_ratio = self.last_ratio;
            next.engaging = self.engaging;
            next.engage_elapsed = self.engage_elapsed;
            next.clutch_ramp = self.clutch_ramp;
            next.warm_clutch = self.warm_clutch;
        } else {
            next.gearbox = Gearbox::in_gear(desc.gearbox.top_gear());
            next.last_ratio = Fixed::ZERO;
        }
        if desc.wheels.len() == self.wheels.len() {
            next.wheels.clone_from(&self.wheels);
            for (w, d) in next.wheels.iter_mut().zip(&desc.wheels) {
                w.length = w
                    .length
                    .clamp(d.suspension.min_length, d.suspension.max_length);
            }
        }
        if desc.axles.len() == self.desc.axles.len() {
            next.warm_axle.clone_from(&self.warm_axle);
            next.warm_center.clone_from(&self.warm_center);
        }
        *self = next;
        Ok(())
    }

    /// The driver input in force.
    #[must_use]
    pub fn input(&self) -> &DriverInput {
        &self.input
    }

    /// Replaces the driver input (a shift request is taken on the next update).
    pub fn set_input(&mut self, input: DriverInput) {
        self.input = input;
    }

    /// What the last update measured.
    #[must_use]
    pub fn telemetry(&self) -> &Telemetry {
        &self.telemetry
    }

    /// Engine speed, rpm.
    #[must_use]
    pub fn rpm(&self) -> Fixed {
        self.engine.rpm()
    }

    /// The gear: −1 reverse, 0 neutral (or parked), 1.. forward.
    #[must_use]
    pub fn gear(&self) -> i32 {
        self.gearbox.gear()
    }

    /// Puts the gearbox straight into `gear` with no shift time (setting a car up, not
    /// driving it). False if the gear does not exist.
    pub fn set_gear(&mut self, gear: i32) -> bool {
        if gear < -1 || gear > self.desc.gearbox.top_gear() {
            return false;
        }
        self.gearbox = Gearbox::in_gear(gear);
        self.last_ratio = self.desc.gearbox.ratio(gear);
        self.engaging = false;
        self.clutch_ramp = Fixed::ONE;
        true
    }

    /// Number of wheels.
    #[must_use]
    pub fn wheel_count(&self) -> usize {
        self.wheels.len()
    }

    /// The pose of wheel `index` for drawing: at its suspension length, turned by its
    /// steering and spun by its rotation (the wheel spins about its local X axis).
    #[must_use]
    pub fn wheel_transform(&self, world: &World, index: usize) -> Option<Transform3> {
        let w = self.desc.wheels.get(index)?;
        let state = self.wheels.get(index)?;
        let pose = world.body(self.chassis)?.transform();
        let dir = w.direction.unit_or(-Vec3::Y);
        let centre = w.attachment + dir * state.length;
        let steer = Quat::from_axis_angle(-dir, Angle::from_radians(state.steer));
        let spin = Quat::from_axis_angle(Vec3::X, state.rotation);
        Some(pose * Transform3::new(centre, steer * spin))
    }

    /// Clears the moving state (wheel spin, slip, engine back to idle, gear as at start);
    /// call after teleporting the chassis to rest. For a chassis given speed, call
    /// [`Vehicle::match_speed`] instead.
    pub fn reset(&mut self) {
        for (w, d) in self.wheels.iter_mut().zip(&self.desc.wheels) {
            *w = WheelState {
                length: d.suspension.max_length,
                ..WheelState::default()
            };
        }
        self.engine = Engine::idling(&self.desc.engine);
        let gear = i32::from(self.desc.gearbox.mode == ShiftMode::Automatic);
        self.gearbox = Gearbox::in_gear(gear);
        self.last_ratio = self.desc.gearbox.ratio(gear);
        self.steering = Steering::default();
        self.tcs = TractionControl::default();
        self.clutch = Fixed::ZERO;
        self.engaging = false;
        self.engage_elapsed = Fixed::ZERO;
        self.clutch_ramp = Fixed::ONE;
        self.rest_time = Fixed::ZERO;
        self.warm_clutch = Fixed::ZERO;
        self.warm_sync = Fixed::ZERO;
        self.warm_park = Fixed::ZERO;
        self.warm_axle.iter_mut().for_each(|x| *x = Fixed::ZERO);
        self.warm_center.iter_mut().for_each(|x| *x = Fixed::ZERO);
    }

    /// Brings the wheels and drivetrain to the chassis's present motion: each wheel spins at
    /// the speed the chassis carries it over the ground, an automatic picks the gear for the
    /// road speed, the engine turns at that gear's speed (within idle and the limiter), the
    /// clutch is closed and the tyres unslipped. Call after giving the chassis a velocity
    /// (spawning at speed, a respawn, a replay seek). False for a missing chassis.
    pub fn match_speed(&mut self, world: &World) -> bool {
        let Some(body) = world.body(self.chassis) else {
            return false;
        };
        let pose = body.transform();
        let rot = pose.rotation;
        let forward_speed = body.linear_velocity().dot(rot.rotate(Vec3::Z));
        for (state, wd) in self.wheels.iter_mut().zip(&self.desc.wheels) {
            let dir_local = wd.direction.unit_or(-Vec3::Y);
            let heading = (rot
                * Quat::from_axis_angle(-dir_local, Angle::from_radians(state.steer)))
            .rotate(Vec3::Z);
            let point = pose.apply(wd.attachment + dir_local * (state.length + wd.radius));
            let rolling = body.velocity_at_point(point).dot(heading);
            *state = WheelState {
                angular_velocity: rolling.div_or_zero(wd.radius),
                rotation: state.rotation,
                length: state.length,
                steer: state.steer,
                ..WheelState::default()
            };
        }
        let gb = &self.desc.gearbox;
        let road = forward_speed.div_or_zero(self.drive_radius);
        if gb.mode == ShiftMode::Automatic && self.gearbox.gear() >= 1 {
            self.gearbox = Gearbox::in_gear(gb.drive_gear(road.abs()));
        } else {
            self.gearbox = Gearbox::in_gear(self.gearbox.gear());
        }
        let ratio = self.gearbox.ratio(gb);
        let e = &self.desc.engine;
        let idle = rpm_to_rad(e.idle_rpm);
        let top = rpm_to_rad(e.limiter_rpm);
        self.engine.angular_velocity = (self.output_speed() * ratio).abs().clamp(idle, top);
        self.engine.limiter = false;
        self.last_ratio = ratio;
        self.engaging = false;
        self.clutch_ramp = Fixed::ONE;
        self.tcs = TractionControl::default();
        self.warm_clutch = Fixed::ZERO;
        self.warm_sync = Fixed::ZERO;
        self.warm_park = Fixed::ZERO;
        true
    }

    /// Folds every field that affects the future into `d`.
    pub(crate) fn digest(&self, d: &mut Digest) {
        d.write_u64(self.desc_digest);
        d.write_u32(self.chassis.index());
        d.write_u32(self.chassis.generation());
        digest_input(d, &self.input);
        digest_input(d, &self.sleep_input);
        d.write_bool(self.asleep);
        self.steering.digest(d);
        self.engine.digest(d);
        self.gearbox.digest(d);
        self.tcs.digest(d);
        d.write_fixed(self.clutch);
        d.write_fixed(self.last_ratio);
        d.write_bool(self.engaging);
        d.write_fixed(self.engage_elapsed);
        d.write_fixed(self.clutch_ramp);
        d.write_fixed(self.rest_time);
        d.write_fixed(self.warm_clutch);
        d.write_fixed(self.warm_sync);
        d.write_fixed(self.warm_park);
        d.write_len(self.warm_axle.len());
        for &x in self.warm_axle.iter().chain(&self.warm_center) {
            d.write_fixed(x);
        }
        d.write_len(self.wheels.len());
        for w in &self.wheels {
            d.write_fixed(w.angular_velocity);
            d.write_angle(w.rotation);
            d.write_fixed(w.length);
            d.write_fixed(w.steer);
            d.write_fixed(w.tyre.longitudinal);
            d.write_fixed(w.tyre.lateral);
            w.abs.digest(d);
            d.write_fixed(w.load);
            d.write_fixed(w.warm_normal);
            d.write_fixed(w.warm_long);
            d.write_fixed(w.warm_lat);
            d.write_fixed(w.warm_brake);
            d.write_u32(w.support.index());
            d.write_u32(w.support.generation());
            d.write_transform(&w.support_pose);
        }
    }

    /// Gear selection and the pedals the drivetrain sees: `(throttle, brake)`.
    fn controls(&mut self, input: &DriverInput, forward_speed: Fixed, dt: Fixed) -> (Fixed, Fixed) {
        let throttle = input.throttle.clamp(Fixed::ZERO, Fixed::ONE);
        let brake = input.brake.clamp(Fixed::ZERO, Fixed::ONE);
        let still = forward_speed.abs() < STILL_SPEED;
        let gb = &self.desc.gearbox;
        let road = forward_speed.div_or_zero(self.drive_radius).abs();
        let gear = self.gearbox.gear();
        let automatic = gb.mode == ShiftMode::Automatic;
        // The forward gear an automatic engages for "drive" at this speed.
        let drive = |gearbox: &Gearbox| {
            if gearbox.gear() >= 1 {
                gearbox.gear()
            } else if Gearbox::is_against(gb, PendingShift::Gear(1), forward_speed) {
                1
            } else {
                gb.drive_gear(road)
            }
        };
        let request = match input.shift {
            ShiftRequest::None => PendingShift::None,
            ShiftRequest::Park => PendingShift::Park,
            ShiftRequest::Up | ShiftRequest::Down if automatic => {
                let step = if input.shift == ShiftRequest::Up {
                    1
                } else {
                    -1
                };
                let _ = self.gearbox.manual_step(gb, step);
                PendingShift::None
            }
            ShiftRequest::Up => PendingShift::Gear(gear + 1),
            ShiftRequest::Down => PendingShift::Gear(gear - 1),
            ShiftRequest::Gear(g) if automatic => match g.signum() {
                1 => PendingShift::Gear(drive(&self.gearbox)),
                0 => PendingShift::Gear(0),
                _ => PendingShift::Gear(-1),
            },
            ShiftRequest::Gear(g) => PendingShift::Gear(i32::from(g)),
        };
        if request != PendingShift::None {
            let _ = self.gearbox.select(gb, request, forward_speed);
        }
        let _ = self.gearbox.take_pending(gb, forward_speed);
        if automatic {
            if gb.brake_reverses {
                let gear = self.gearbox.gear();
                let holding = still
                    && brake > Fixed::ZERO
                    && throttle == Fixed::ZERO
                    && gear >= 1
                    && !self.gearbox.is_parked();
                if self.gearbox.reverse_hold(gb, holding, dt) {
                    let _ = self
                        .gearbox
                        .select(gb, PendingShift::Gear(-1), forward_speed);
                } else if gear == -1 && still && throttle > Fixed::ZERO && brake == Fixed::ZERO {
                    let target = drive(&Gearbox::in_gear(0));
                    let _ = self
                        .gearbox
                        .select(gb, PendingShift::Gear(target), forward_speed);
                }
            }
            if self.gearbox.gear() >= 1 {
                let _ = self.gearbox.automatic(gb, road, throttle);
            }
        }
        if automatic && gb.brake_reverses && self.gearbox.gear() == -1 {
            (brake, throttle)
        } else {
            (throttle, brake)
        }
    }

    /// Speed of the gearbox output shaft (rad/s), from the driven wheels' spin.
    fn output_speed(&self) -> Fixed {
        let mut speed = Fixed::ZERO;
        for axle in &self.desc.axles {
            if axle.drive_share <= Fixed::ZERO {
                continue;
            }
            let n = Fixed::from_int(i32::try_from(axle_wheel_count(axle)).unwrap_or(1));
            let sum: Fixed = axle.wheels().map(|w| self.wheels[w].angular_velocity).sum();
            speed += axle.drive_share * sum.div_or_zero(n);
        }
        speed
    }

    /// Whether every support recorded when the chassis went to sleep is still where it was.
    fn supports_unchanged(&self, world: &World) -> bool {
        self.wheels.iter().all(|w| {
            w.support == BodyHandle::INVALID
                || world
                    .body(w.support)
                    .is_some_and(|b| b.transform() == w.support_pose)
        })
    }

    /// Finds where wheel `wd` touches the ground from `mount` along `dir`.
    #[allow(clippy::too_many_arguments)]
    fn find_contact(
        world: &World,
        surfaces: &Surfaces,
        filter: &QueryFilter,
        wd: &WheelDesc,
        mount: Vec3,
        dir: Vec3,
        up: Vec3,
        rot: Quat,
        wheel_rot: Quat,
        previous: (BodyHandle, Transform3),
        dt: Fixed,
        query: &mut QueryScratch,
    ) -> Option<Contact> {
        let s = &wd.suspension;
        let min_cos = wd.max_slope.cos();
        let usable = |normal: Vec3| normal.unit_or(up).dot(-dir) >= min_cos;
        let ray = || {
            let reach = s.max_length + wd.radius;
            world.cast_ray(mount, dir, reach, filter).map(|h| {
                (
                    h.fraction * reach - wd.radius,
                    h.point,
                    h.normal,
                    h.body,
                    h.collider,
                )
            })
        };
        let hit = match wd.contact {
            ContactMode::Ray => ray(),
            ContactMode::Sphere | ContactMode::Cylinder => {
                let (shape, shape_rot) =
                    if wd.contact == ContactMode::Cylinder && wd.width > Fixed::ZERO {
                        (
                            Shape::Cylinder {
                                half_height: wd.width * Fixed::HALF,
                                radius: wd.radius,
                            },
                            wheel_rot * Quat::from_axis_angle(Vec3::Z, Angle::QUARTER),
                        )
                    } else {
                        (Shape::Sphere { radius: wd.radius }, rot)
                    };
                let start = Transform3::new(mount, shape_rot);
                let swept = world
                    .cast_shape_with(&shape, start, dir * s.max_length, filter, query)
                    .map(|h| {
                        (
                            h.fraction * s.max_length,
                            h.point,
                            h.normal,
                            h.body,
                            h.collider,
                        )
                    });
                // A sweep that starts inside something (a wall beside the tyre) reports that
                // overlap at once, with the wall's normal; so does one that meets a face too
                // steep to stand on. The ground under the wheel is still there: read it with
                // the ray down the wheel's centre line.
                match swept {
                    Some(h) if h.0 > Fixed::ZERO && usable(h.2) => Some(h),
                    _ => ray(),
                }
            }
        };
        let (length, point, normal, ground, collider) = hit?;
        if !usable(normal) {
            return None;
        }
        let normal = normal.unit_or(up);
        let (surface_id, surface) = surfaces.of(collider);
        let ground_body = world.body(ground);
        let dynamic = ground_body.is_some_and(|b| b.kind() == BodyKind::Dynamic);
        let ground_velocity = match ground_body {
            Some(b) if !dynamic => {
                let moving = b.velocity_at_point(point);
                // A kinematic body moved to targets carries its velocity only inside the
                // world step: read its motion from where it was last tick instead.
                if moving == Vec3::ZERO
                    && b.kind() == BodyKind::Kinematic
                    && previous.0 == ground
                    && dt > Fixed::ZERO
                {
                    let local = b.transform().inverse_apply(point);
                    (point - previous.1.apply(local)) * Fixed::ONE.div_or_zero(dt)
                } else {
                    moving
                }
            }
            _ => Vec3::ZERO,
        };
        Some(Contact {
            point,
            normal,
            body: if dynamic { ground } else { BodyHandle::INVALID },
            support: ground,
            collider,
            surface_id,
            surface,
            length: length.max(Fixed::ZERO),
            slot: NO_BODY,
            ground_velocity,
        })
    }

    /// The vehicle's tick: reads the chassis, solves wheels and drivetrain, applies loads.
    #[allow(clippy::too_many_lines, clippy::many_single_char_names)]
    pub(crate) fn update(
        &mut self,
        world: &mut World,
        surfaces: &Surfaces,
        scratch: &mut Scratch,
        dt: Fixed,
    ) {
        if dt <= Fixed::ZERO {
            return;
        }
        let Some(body) = world.body(self.chassis) else {
            return;
        };
        if body.kind() != BodyKind::Dynamic {
            return;
        }
        let input = self.input;
        self.input.shift = ShiftRequest::None;
        let mut quiet_input = input;
        quiet_input.shift = ShiftRequest::None;
        if body.is_sleeping() {
            if !self.asleep {
                // The world put the body to sleep (nothing of ours was holding it).
                self.asleep = true;
                self.sleep_input = quiet_input;
            }
            if self.desc.allow_sleep && input == self.sleep_input && self.supports_unchanged(world)
            {
                self.idle_asleep(dt);
                return;
            }
            world.wake(self.chassis);
        }
        self.asleep = false;
        let Some(body) = world.body(self.chassis) else {
            return;
        };
        self.telemetry.asleep = false;
        let pose = body.transform();
        let rot = pose.rotation;
        let com = body.center_of_mass();
        let v = body.linear_velocity();
        let w = body.angular_velocity();
        let gravity = world.gravity() * body.gravity_scale();
        let (inv_mass, inv_inertia) = solver_inverse(body);
        let up = rot.rotate(Vec3::Y);
        let forward = rot.rotate(Vec3::Z);
        let forward_speed = v.dot(forward);

        // ---- driver controls, steering ----
        self.gearbox.advance(dt);
        let (throttle, brake) = self.controls(&input, forward_speed, dt);
        let handbrake = input.handbrake.clamp(Fixed::ZERO, Fixed::ONE);
        let steer_ref = self
            .steering
            .update(&self.desc.steering, input.steer, forward_speed, dt);

        // ---- clutch engagement and engine ----
        let engine_desc = &self.desc.engine;
        let clutch_desc = &self.desc.clutch;
        let automatic_clutch =
            clutch_desc.automatic || self.desc.gearbox.mode == ShiftMode::Automatic;
        let ratio = self.gearbox.ratio(&self.desc.gearbox);
        let output = self.output_speed();
        let input_rpm = rad_to_rpm((output * ratio).abs());
        let engine_rpm = self.engine.rpm();
        if ratio == Fixed::ZERO {
            self.engaging = false;
        } else if self.last_ratio == Fixed::ZERO && automatic_clutch {
            // A gear has just engaged: match the engine to it, then close the clutch.
            self.engaging = true;
            self.engage_elapsed = Fixed::ZERO;
            self.clutch_ramp = Fixed::ZERO;
        }
        self.last_ratio = ratio;
        let mut synced = true;
        if self.engaging {
            self.engage_elapsed += dt;
            let target = input_rpm.max(engine_desc.idle_rpm);
            synced = (engine_rpm - target).abs() < SYNC_WINDOW_RPM
                || self.engage_elapsed >= clutch_desc.engage_time;
            if synced {
                if self.clutch_ramp == Fixed::ZERO {
                    let carried = engine_desc.max_torque(engine_rpm) * throttle;
                    self.clutch_ramp = carried
                        .div_or_zero(clutch_desc.max_torque)
                        .clamp(Fixed::ZERO, Fixed::ONE);
                }
                let step = if clutch_desc.engage_time > Fixed::ZERO {
                    dt.div_or(clutch_desc.engage_time, Fixed::ONE)
                } else {
                    Fixed::ONE
                };
                self.clutch_ramp = (self.clutch_ramp + step).min(Fixed::ONE);
                if self.clutch_ramp >= Fixed::ONE {
                    self.engaging = false;
                }
            }
        }
        let tcs_torque = if self.desc.traction_control.is_some() {
            self.tcs.torque
        } else {
            Fixed::ONE
        };
        // The fuel is cut while a shift is in progress and until the engine is matched to the
        // new gear, as a shift controller (or a driver lifting) does.
        let shifting = self.gearbox.is_shifting() || (self.engaging && !synced);
        let pedal = if shifting {
            Fixed::ZERO
        } else {
            throttle * tcs_torque
        };
        let throttle_eff = self.engine.effective_throttle(engine_desc, pedal, dt);
        let engine_torque = engine_desc.torque(engine_rpm, throttle_eff);
        let clutch = if ratio == Fixed::ZERO {
            Fixed::ZERO
        } else {
            let pedal = Fixed::ONE - input.clutch.clamp(Fixed::ZERO, Fixed::ONE);
            let mut e = if automatic_clutch {
                clutch_desc
                    .automatic_engagement(engine_rpm.max(input_rpm), engine_desc.idle_rpm)
                    .min(pedal)
            } else {
                pedal
            };
            e *= clutch_desc.anti_stall_factor(
                engine_rpm,
                engine_desc.stall_rpm,
                engine_desc.idle_rpm,
            );
            if self.engaging {
                e = e.min(self.clutch_ramp);
            }
            e
        };
        self.clutch = clutch;
        // While the clutch is open for a shift or an engagement, the shift controller brings
        // the engine toward the speed the new gear will turn it at.
        let rev_match = if automatic_clutch
            && (self.gearbox.is_shifting() || self.engaging)
            && self.desc.gearbox.rev_match_torque > Fixed::ZERO
            && self.gearbox.gear() != 0
        {
            let target_ratio = self.desc.gearbox.ratio(self.gearbox.gear());
            let target = (output * target_ratio)
                .abs()
                .max(rpm_to_rad(engine_desc.idle_rpm));
            let share = if self.engaging {
                Fixed::ONE - self.clutch_ramp
            } else {
                Fixed::ONE
            };
            Some((target, self.desc.gearbox.rev_match_torque * share * dt))
        } else {
            None
        };

        // ---- wheel contacts ----
        let filter = QueryFilter {
            mask: self.desc.query_mask,
            ignore_body: Some(self.chassis),
            ..QueryFilter::default()
        };
        scratch.contacts.clear();
        for (i, wd) in self.desc.wheels.iter().enumerate() {
            let axle = self.axle_of[i].map(|a| &self.desc.axles[a]);
            let steer = axle.map_or(Fixed::ZERO, |a| {
                ackermann_angle(
                    steer_ref * a.steer,
                    wd.attachment.z - self.turn_centre,
                    wd.attachment.x,
                    self.desc.steering.ackermann,
                )
            });
            self.wheels[i].steer = steer;
            let dir_local = wd.direction.unit_or(-Vec3::Y);
            let mount = pose.apply(wd.attachment);
            let dir = rot.rotate(dir_local);
            let wheel_rot = rot * Quat::from_axis_angle(-dir_local, Angle::from_radians(steer));
            let previous = (self.wheels[i].support, self.wheels[i].support_pose);
            let contact = Self::find_contact(
                world,
                surfaces,
                &filter,
                wd,
                mount,
                dir,
                up,
                rot,
                wheel_rot,
                previous,
                dt,
                &mut scratch.query,
            );
            scratch.contacts.push(contact);
        }

        // ---- solver bodies and spins ----
        let solver = &mut scratch.solver;
        solver.clear();
        let aero = &self.desc.aero;
        let drag = aero.drag(v);
        let lift = up * aero.lift(forward_speed);
        let pressure_point = pose.apply(aero.centre_of_pressure);
        let ext_force = drag + lift;
        let ext_torque = (pressure_point - com).cross(lift);
        let accel = mask_linear(gravity, inv_mass) + fine_mul(inv_mass, ext_force);
        let chassis_slot = solver.add_body(
            v + accel * dt,
            w + inv_inertia.mul_vec(ext_torque) * dt,
            inv_mass,
            inv_inertia,
            com,
        );
        scratch.ground.clear();
        for contact in scratch.contacts.iter_mut().flatten() {
            if contact.body == BodyHandle::INVALID {
                continue;
            }
            if let Some(found) = scratch.ground.iter().position(|&b| b == contact.body) {
                contact.slot = u8::try_from(found + 1).unwrap_or(NO_BODY);
                continue;
            }
            let Some(gb) = world.body(contact.body) else {
                continue;
            };
            let (g_inv_mass, g_inv_inertia) = solver_inverse(gb);
            let g_gravity = mask_linear(world.gravity() * gb.gravity_scale(), g_inv_mass);
            contact.slot = solver.add_body(
                gb.linear_velocity() + g_gravity * dt,
                gb.angular_velocity(),
                g_inv_mass,
                g_inv_inertia,
                gb.center_of_mass(),
            );
            scratch.ground.push(contact.body);
        }
        for (i, wd) in self.desc.wheels.iter().enumerate() {
            solver.add_spin(self.wheels[i].angular_velocity, Fine::recip_of(wd.inertia));
        }
        let engine_inertia = self.desc.engine.inertia;
        let engine_dof = solver.add_spin(
            self.engine.angular_velocity + engine_torque.mul_div(dt, engine_inertia),
            Fine::recip_of(engine_inertia),
        );

        // ---- suspension rows ----
        scratch.rows.clear();
        scratch.rows.resize(self.wheels.len(), WheelRows::default());
        for (i, wd) in self.desc.wheels.iter().enumerate() {
            let Some(c) = scratch.contacts[i] else {
                continue;
            };
            let s = &wd.suspension;
            let mut force = s.spring_force(c.length);
            // Anti-roll bar: the compression difference across the axle.
            if let Some(a) = self.axle_of[i].map(|a| &self.desc.axles[a])
                && a.left != a.right
                && a.anti_roll != Fixed::ZERO
            {
                let other = if a.left == i { a.right } else { a.left };
                let other_comp = scratch.contacts[other].map_or(Fixed::ZERO, |o| {
                    self.desc.wheels[other].suspension.compression(o.length)
                });
                force += anti_roll_force(a.anti_roll, s.compression(c.length), other_comp);
            }
            scratch.rows[i].spring_impulse = force.max(Fixed::ZERO) * dt;
            let ground_n = c.normal.dot(c.ground_velocity);
            let r = c.point - com;
            let row_velocity = c.normal.dot(v + accel * dt + w.cross(r)) - ground_n;
            let rate = s.spring_rate(c.length);
            let damping = s.damping(-row_velocity);
            let denom = rate * dt + damping;
            let normal = solver.start_row(chassis_slot, c.slot, c.point, c.normal);
            if denom > Fixed::ZERO {
                let soft = Fine::recip_of(denom * dt);
                let target = force.div_or_zero(denom) + ground_n;
                solver.finish_row(
                    target,
                    soft,
                    Fixed::ZERO,
                    UNBOUNDED,
                    Bound::Fixed,
                    self.wheels[i].warm_normal,
                );
            } else {
                let impulse = force.max(Fixed::ZERO) * dt;
                solver.finish_row(
                    ground_n,
                    Fine::ZERO,
                    impulse,
                    impulse,
                    Bound::Fixed,
                    impulse,
                );
            }
            scratch.rows[i].normal = Some(normal);
            if c.length < s.min_length {
                let push = (STOP_CORRECTION * (s.min_length - c.length))
                    .div_or_zero(dt)
                    .min(STOP_MAX_PUSH);
                let stop = solver.start_row(chassis_slot, c.slot, c.point, c.normal);
                solver.finish_row(
                    push + ground_n,
                    Fine::ZERO,
                    Fixed::ZERO,
                    UNBOUNDED,
                    Bound::Fixed,
                    Fixed::ZERO,
                );
                scratch.rows[i].stop = Some(stop);
            }
        }

        // ---- drivetrain rows ----
        scratch.driven.clear();
        for (k, axle) in self.desc.axles.iter().enumerate() {
            if axle.drive_share > Fixed::ZERO {
                scratch.driven.push((k, axle.drive_share));
            }
        }
        let driving = engine_torque >= Fixed::ZERO && throttle_eff > Fixed::ZERO;
        let locking_share = |lsd: &LimitedSlip| {
            if driving {
                lsd.power_locking
            } else {
                lsd.coast_locking
            }
        };
        let sync_row = rev_match.map(|(target, cap)| {
            let row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
            solver.term(engine_dof, Fixed::ONE);
            solver.finish_row(target, Fine::ZERO, -cap, cap, Bound::Fixed, self.warm_sync);
            row
        });
        let mut clutch_row = u16::MAX;
        if clutch > Fixed::ZERO && !scratch.driven.is_empty() {
            clutch_row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
            solver.term(engine_dof, Fixed::ONE);
            for &(k, share) in &scratch.driven {
                let axle = &self.desc.axles[k];
                let n = Fixed::from_int(i32::try_from(axle_wheel_count(axle)).unwrap_or(1));
                for wheel in axle.wheels() {
                    let dof = u16::try_from(wheel).unwrap_or(u16::MAX);
                    solver.term(dof, -(ratio * share).div_or_zero(n));
                }
            }
            let cap = self.desc.clutch.max_torque * clutch * dt;
            solver.finish_row(
                Fixed::ZERO,
                Fine::ZERO,
                -cap,
                cap,
                Bound::Fixed,
                self.warm_clutch,
            );
        }
        let park_row = (self.gearbox.is_parked() && !scratch.driven.is_empty()).then(|| {
            // The parking pawl holds the gearbox output shaft still.
            let row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
            for &(k, share) in &scratch.driven {
                let axle = &self.desc.axles[k];
                let n = Fixed::from_int(i32::try_from(axle_wheel_count(axle)).unwrap_or(1));
                for wheel in axle.wheels() {
                    solver.term(
                        u16::try_from(wheel).unwrap_or(u16::MAX),
                        share.div_or_zero(n),
                    );
                }
            }
            solver.finish_row(
                Fixed::ZERO,
                Fine::ZERO,
                -UNBOUNDED,
                UNBOUNDED,
                Bound::Fixed,
                self.warm_park,
            );
            row
        });
        let mut axle_rows: [Option<u16>; MAX_AXLES] = [None; MAX_AXLES];
        for (k, axle) in self.desc.axles.iter().enumerate() {
            if axle.left == axle.right || k >= axle_rows.len() {
                continue;
            }
            let (l, r) = (axle.left, axle.right);
            let bound = match axle.differential {
                DifferentialKind::Open => continue,
                DifferentialKind::Locked => Bound::Fixed,
                DifferentialKind::LimitedSlip(lsd) => {
                    let difference =
                        self.wheels[l].angular_velocity - self.wheels[r].angular_velocity;
                    Bound::Follow {
                        source: clutch_row,
                        base: lsd.locking_torque(Fixed::ZERO, difference) * dt,
                        per_source: locking_share(&lsd).clamp(Fixed::ZERO, Fixed::ONE)
                            * (ratio * axle.drive_share).abs(),
                    }
                }
            };
            let row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
            solver.term(u16::try_from(l).unwrap_or(u16::MAX), Fixed::ONE);
            solver.term(u16::try_from(r).unwrap_or(u16::MAX), -Fixed::ONE);
            solver.finish_row(
                Fixed::ZERO,
                Fine::ZERO,
                -UNBOUNDED,
                UNBOUNDED,
                bound,
                self.warm_axle[k],
            );
            axle_rows[k] = Some(row);
        }
        let mut center_rows: [Option<u16>; MAX_AXLES] = [None; MAX_AXLES];
        if scratch.driven.len() >= 2 {
            let first = scratch.driven[0].0;
            for (j, &(k, _)) in scratch
                .driven
                .iter()
                .take(center_rows.len())
                .enumerate()
                .skip(1)
            {
                let carrier = |axle: usize| -> Fixed {
                    let a = &self.desc.axles[axle];
                    let n = Fixed::from_int(i32::try_from(axle_wheel_count(a)).unwrap_or(1));
                    a.wheels()
                        .map(|w| self.wheels[w].angular_velocity)
                        .sum::<Fixed>()
                        .div_or_zero(n)
                };
                let bound = match self.desc.center_differential {
                    DifferentialKind::Open => continue,
                    DifferentialKind::Locked => Bound::Fixed,
                    DifferentialKind::LimitedSlip(lsd) => Bound::Follow {
                        source: clutch_row,
                        base: lsd.locking_torque(Fixed::ZERO, carrier(first) - carrier(k)) * dt,
                        per_source: locking_share(&lsd).clamp(Fixed::ZERO, Fixed::ONE)
                            * ratio.abs(),
                    },
                };
                let row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
                for (axle, sign) in [(first, Fixed::ONE), (k, -Fixed::ONE)] {
                    let a = &self.desc.axles[axle];
                    let n = Fixed::from_int(i32::try_from(axle_wheel_count(a)).unwrap_or(1));
                    for wheel in a.wheels() {
                        solver.term(
                            u16::try_from(wheel).unwrap_or(u16::MAX),
                            sign.div_or_zero(n),
                        );
                    }
                }
                solver.finish_row(
                    Fixed::ZERO,
                    Fine::ZERO,
                    -UNBOUNDED,
                    UNBOUNDED,
                    bound,
                    self.warm_center[j],
                );
                center_rows[j] = Some(row);
            }
        }

        // ---- brake and rolling resistance rows ----
        let abs_fitted = self.desc.abs.is_some();
        for (i, wd) in self.desc.wheels.iter().enumerate() {
            let axle = self.axle_of[i].map(|a| &self.desc.axles[a]);
            let pressure = if abs_fitted {
                self.wheels[i].abs.pressure
            } else {
                Fixed::ONE
            };
            let torque = axle.map_or(Fixed::ZERO, |a| {
                brake * a.brake_torque * pressure + handbrake * a.handbrake_torque
            });
            scratch.rows[i].brake_torque = torque;
            let contact = scratch.contacts[i];
            let normal = scratch.rows[i].normal;
            if torque <= Fixed::ZERO && contact.is_none() {
                continue;
            }
            let per_normal = contact.map_or(Fixed::ZERO, |c| {
                (wd.tyre.rolling_resistance + c.surface.rolling_resistance) * wd.radius
            });
            let row = solver.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
            solver.term(u16::try_from(i).unwrap_or(u16::MAX), Fixed::ONE);
            solver.finish_row(
                Fixed::ZERO,
                Fine::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
                Bound::Resistance {
                    normal: normal.unwrap_or(u16::MAX),
                    base: torque * dt,
                    per_normal,
                },
                self.wheels[i].warm_brake,
            );
            scratch.rows[i].brake = Some(row);
        }

        // ---- tyre rows ----
        for (i, wd) in self.desc.wheels.iter().enumerate() {
            let (Some(c), Some(normal)) = (scratch.contacts[i], scratch.rows[i].normal) else {
                continue;
            };
            let dir_local = wd.direction.unit_or(-Vec3::Y);
            let wheel_rot =
                rot * Quat::from_axis_angle(-dir_local, Angle::from_radians(self.wheels[i].steer));
            let heading = wheel_rot.rotate(Vec3::Z);
            let along = heading - c.normal * heading.dot(c.normal);
            let fwd = along.unit_or(forward);
            let side = c.normal.cross(fwd).unit_or(-rot.rotate(Vec3::X));
            let state = &self.wheels[i];
            let mu = wd
                .tyre
                .friction(&self.peaks[i], &state.tyre, state.load, c.surface.friction);
            let dof = u16::try_from(i).unwrap_or(u16::MAX);
            let long = solver.start_row(chassis_slot, c.slot, c.point, fwd);
            solver.term(dof, -wd.radius);
            solver.finish_row(
                fwd.dot(c.ground_velocity),
                Fine::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
                Bound::Friction {
                    normal,
                    mu: mu.longitudinal,
                },
                state.warm_long,
            );
            let lat = solver.start_row(chassis_slot, c.slot, c.point, side);
            solver.finish_row(
                side.dot(c.ground_velocity),
                Fine::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
                Bound::Friction {
                    normal,
                    mu: mu.lateral,
                },
                state.warm_lat,
            );
            let rows = &mut scratch.rows[i];
            rows.longitudinal = Some(long);
            rows.lateral = Some(lat);
            rows.forward = fwd;
            rows.side = side;
        }

        solver.solve(self.desc.solver_iterations.max(1));

        // ---- loads back to the world ----
        let inv_dt = Fixed::ONE.div_or_zero(dt);
        let travel_sign = if self.gearbox.gear() < 0 {
            -Fixed::ONE
        } else {
            Fixed::ONE
        };
        let mut grounded = 0u32;
        let mut max_drive_slip = Fixed::ZERO;
        let mut abs_active = false;
        for i in 0..self.wheels.len() {
            let wd = &self.desc.wheels[i];
            let rows = scratch.rows[i];
            let spin = solver.spin(u16::try_from(i).unwrap_or(u16::MAX));
            let state = &mut self.wheels[i];
            state.angular_velocity = spin;
            state.rotation = state.rotation + Angle::from_radians_wide(spin.wide_mul(dt));
            state.warm_brake = rows.brake.map_or(Fixed::ZERO, |r| solver.lambda(r));
            let tele = &mut self.telemetry.wheels[i];
            let (Some(c), Some(normal_row)) = (scratch.contacts[i], rows.normal) else {
                state.length = wd.suspension.max_length;
                state.tyre = TyreState::default();
                state.load = Fixed::ZERO;
                state.warm_normal = Fixed::ZERO;
                state.warm_long = Fixed::ZERO;
                state.warm_lat = Fixed::ZERO;
                state.support = BodyHandle::INVALID;
                state.support_pose = Transform3::IDENTITY;
                *tele = WheelTelemetry {
                    length: state.length,
                    angular_velocity: spin,
                    rotation: state.rotation,
                    steer_angle: state.steer,
                    brake_torque: rows.brake_torque,
                    ..WheelTelemetry::default()
                };
                continue;
            };
            grounded += 1;
            let lambda_n = solver.lambda(normal_row);
            let lambda_stop = rows.stop.map_or(Fixed::ZERO, |r| solver.lambda(r));
            let lambda_x = rows.longitudinal.map_or(Fixed::ZERO, |r| solver.lambda(r));
            let lambda_y = rows.lateral.map_or(Fixed::ZERO, |r| solver.lambda(r));
            let n = solver.direction(normal_row);
            // The spring's share of the normal impulse acts as a force over the step like
            // any spring; the damper's surplus and the hard stop act at once, so a landing
            // that the world's own contact also stops is not stopped twice.
            let spring = lambda_n.min(rows.spring_impulse);
            let sudden = (lambda_n - spring) + lambda_stop;
            let force = (n * spring + rows.forward * lambda_x + rows.side * lambda_y) * inv_dt;
            world.apply_force_at_point(self.chassis, force, c.point);
            if sudden > Fixed::ZERO {
                world.apply_impulse_at_point(self.chassis, n * sudden, c.point);
            }
            if c.slot != NO_BODY {
                world.apply_force_at_point(c.body, -force, c.point);
                if sudden > Fixed::ZERO {
                    world.apply_impulse_at_point(c.body, n * -sudden, c.point);
                }
            }
            // Slip the contact patch actually had over the step.
            let ground = if c.slot == NO_BODY {
                c.ground_velocity
            } else {
                solver.point_velocity(c.slot, c.point)
            };
            let patch = solver.point_velocity(chassis_slot, c.point) - ground;
            let vx = rows.forward.dot(patch);
            let vy = rows.side.dot(patch);
            let slip_velocity = spin * wd.radius - vx;
            state.tyre.advance(&wd.tyre, slip_velocity, vy, vx, dt);
            state.length = c.length;
            state.load = (lambda_n + lambda_stop) * inv_dt;
            state.warm_normal = lambda_n;
            state.warm_long = lambda_x;
            state.warm_lat = lambda_y;
            state.support = c.support;
            state.support_pose = world
                .body(c.support)
                .map_or(Transform3::IDENTITY, Body::transform);
            // A patch that grips carries its force as deflection.
            let grips = |lambda: Fixed, row: Option<u16>| {
                row.is_some_and(|r| lambda.abs() < solver.bound(r) * GRIP_SHARE)
            };
            let fx = lambda_x * inv_dt;
            let fy = lambda_y * inv_dt;
            state.tyre.hold_force(
                &wd.tyre,
                &self.peaks[i],
                grips(lambda_x, rows.longitudinal).then_some(fx),
                grips(lambda_y, rows.lateral).then_some(fy),
                state.load,
                c.surface.friction,
            );
            let slip_ratio = state.tyre.slip_ratio(&wd.tyre);
            let direction = if vx.abs() > DIRECTION_SPEED {
                vx.signum()
            } else {
                travel_sign
            };
            let control_slip =
                slip_velocity.div_or_zero(vx.abs().max(CONTROL_SPEED_FLOOR)) * direction;
            scratch.rows[i].control_slip = control_slip;
            let slip_speed = (slip_velocity * slip_velocity + vy * vy).sqrt();
            let skid = if self.desc.skid_full > self.desc.skid_start {
                slip_speed
                    .inverse_lerp(self.desc.skid_start, self.desc.skid_full)
                    .clamp(Fixed::ZERO, Fixed::ONE)
            } else if slip_speed > self.desc.skid_start {
                Fixed::ONE
            } else {
                Fixed::ZERO
            };
            if let Some(a) = self.axle_of[i]
                && self.desc.axles[a].drive_share > Fixed::ZERO
            {
                max_drive_slip = max_drive_slip.max(control_slip);
            }
            *tele = WheelTelemetry {
                grounded: true,
                point: c.point,
                normal: c.normal,
                collider: c.collider,
                surface: c.surface_id,
                length: c.length,
                compression: wd
                    .suspension
                    .compression(c.length)
                    .div_or_zero(wd.suspension.travel())
                    .min(Fixed::ONE),
                load: state.load,
                slip_ratio,
                slip_angle: state.tyre.slip_angle(&wd.tyre),
                slip_speed,
                skid: if state.load > Fixed::ZERO {
                    skid
                } else {
                    Fixed::ZERO
                },
                angular_velocity: spin,
                rotation: state.rotation,
                steer_angle: state.steer,
                longitudinal_force: fx,
                lateral_force: fy,
                brake_torque: rows.brake_torque,
            };
        }
        // Aerodynamic loads only when there are any: a load wakes the body.
        if drag != Vec3::ZERO {
            world.apply_force_at_point(self.chassis, drag, com);
        }
        if lift != Vec3::ZERO {
            world.apply_force_at_point(self.chassis, lift, pressure_point);
        }

        // ---- drivetrain state ----
        self.engine.angular_velocity = solver.spin(engine_dof).max(Fixed::ZERO);
        self.warm_clutch = solver.lambda(clutch_row);
        self.warm_sync = sync_row.map_or(Fixed::ZERO, |r| solver.lambda(r));
        self.warm_park = park_row.map_or(Fixed::ZERO, |r| solver.lambda(r));
        for (k, row) in axle_rows.iter().enumerate() {
            if let Some(slot) = self.warm_axle.get_mut(k) {
                *slot = row.map_or(Fixed::ZERO, |r| solver.lambda(r));
            }
        }
        for (j, row) in center_rows.iter().enumerate() {
            if let Some(slot) = self.warm_center.get_mut(j) {
                *slot = row.map_or(Fixed::ZERO, |r| solver.lambda(r));
            }
        }
        if let Some(abs) = self.desc.abs {
            for (i, state) in self.wheels.iter_mut().enumerate() {
                let braking = scratch.rows[i].brake_torque > Fixed::ZERO && brake > Fixed::ZERO;
                let slip = scratch.rows[i].control_slip;
                state.abs.update(&abs, slip, forward_speed, braking, dt);
                abs_active |= state.abs.active;
            }
        }
        if let Some(tcs) = self.desc.traction_control {
            self.tcs.update(&tcs, max_drive_slip, dt);
        }

        // ---- telemetry ----
        let chassis_v = solver.bodies.first().map_or(v, |b| b.v.to_vec3());
        let chassis_w = solver.bodies.first().map_or(w, |b| b.w.to_vec3());
        let t = &mut self.telemetry;
        t.rpm = self.engine.rpm();
        t.gear = self.gearbox.gear();
        t.parked = self.gearbox.is_parked();
        t.shifting = self.gearbox.is_shifting();
        t.speed = chassis_v.dot(forward);
        t.throttle = throttle_eff;
        t.engine_torque = engine_torque;
        t.clutch = clutch;
        t.limiter = self.engine.limiter;
        t.abs_active = abs_active;
        t.tcs_active = self.tcs.active;
        t.grounded_wheels = grounded;

        // ---- parking: let the chassis sleep once it has rested ----
        let config = *world.config();
        let wheels_still = self
            .wheels
            .iter()
            .all(|w| w.angular_velocity.abs() < SLEEP_SPIN);
        // Only on fixed ground: a vehicle asleep on something that moves would not follow it.
        let fixed_ground = self.wheels.iter().all(|w| {
            w.support == BodyHandle::INVALID
                || world
                    .body(w.support)
                    .is_some_and(|b| b.kind() == BodyKind::Static)
        });
        let resting = self.desc.allow_sleep
            && config.allow_sleep
            && throttle == Fixed::ZERO
            && wheels_still
            && fixed_ground
            && chassis_v.length() < config.sleep_linear
            && chassis_w.length() < config.sleep_angular;
        if resting {
            self.rest_time += dt;
        } else {
            self.rest_time = Fixed::ZERO;
        }
        if resting && self.rest_time >= config.time_to_sleep {
            world.put_to_sleep(self.chassis);
            for wheel in &mut self.wheels {
                wheel.angular_velocity = Fixed::ZERO;
            }
            self.sleep_input = quiet_input;
            self.asleep = true;
            self.rest_time = Fixed::ZERO;
            self.telemetry.asleep = true;
        }
    }

    /// While parked asleep the engine idles on its own with the clutch open.
    fn idle_asleep(&mut self, dt: Fixed) {
        let desc = &self.desc.engine;
        let throttle = self.engine.effective_throttle(desc, Fixed::ZERO, dt);
        let torque = desc.torque(self.engine.rpm(), throttle);
        self.engine.angular_velocity =
            (self.engine.angular_velocity + torque.mul_div(dt, desc.inertia)).max(Fixed::ZERO);
        self.clutch = Fixed::ZERO;
        let t = &mut self.telemetry;
        t.asleep = true;
        t.rpm = self.engine.rpm();
        t.throttle = throttle;
        t.engine_torque = torque;
        t.clutch = Fixed::ZERO;
        t.speed = Fixed::ZERO;
        for w in &mut t.wheels {
            w.angular_velocity = Fixed::ZERO;
            w.skid = Fixed::ZERO;
            w.slip_speed = Fixed::ZERO;
        }
    }
}

fn digest_input(d: &mut Digest, input: &DriverInput) {
    d.write_fixed(input.throttle);
    d.write_fixed(input.brake);
    d.write_fixed(input.steer);
    d.write_fixed(input.handbrake);
    d.write_fixed(input.clutch);
    match input.shift {
        ShiftRequest::None => d.write_u8(0),
        ShiftRequest::Up => d.write_u8(1),
        ShiftRequest::Down => d.write_u8(2),
        ShiftRequest::Gear(g) => {
            d.write_u8(3);
            d.write_i32(i32::from(g));
        }
        ShiftRequest::Park => d.write_u8(4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_rigid::{BodyDesc, ColliderDesc, WorldConfig};

    #[test]
    fn oversized_bodies_use_real_mass_for_wheel_forces() {
        let mut world = World::new(WorldConfig::default());
        let h = world.create_body(&BodyDesc::dynamic());
        let side = Fixed::from_int(30);
        world
            .create_collider(
                h,
                &ColliderDesc::cuboid(Vec3::new(side, side, side))
                    .with_mass(Fixed::from_int(10_000_000)),
            )
            .unwrap();
        let body = world.body(h).unwrap();
        assert_ne!(body.mass(), body.mass_fine().to_fixed());
        let (mass, _) = solver_inverse(body);
        assert!(mass.x < body.inverse_mass_fine());
        assert_eq!(mass.x, mass.y);
        assert_eq!(mass.y, mass.z);
    }

    #[test]
    fn selecting_drive_preserves_forward_gear_and_obeys_reverse_lockout() {
        let mut d = VehicleDesc::car();
        d.gearbox.brake_reverses = true;
        let mut car = Vehicle::new(BodyHandle::INVALID, &d).unwrap();
        let drive = DriverInput {
            shift: ShiftRequest::Gear(1),
            ..Default::default()
        };
        let dt = Fixed::from_ratio(1, 64);
        car.controls(&drive, Fixed::ZERO, dt);
        assert_eq!(car.gear(), 1);
        assert!(car.set_gear(-1));
        car.controls(&drive, -Fixed::from_int(20), dt);
        assert_eq!(car.gear(), -1);
        assert_eq!(car.gearbox.pending(), PendingShift::Gear(1));
        assert!(car.set_gear(-1));
        car.controls(
            &DriverInput {
                throttle: Fixed::ONE,
                ..Default::default()
            },
            Fixed::ZERO,
            dt,
        );
        assert_eq!(car.gear(), 1);
    }
}
