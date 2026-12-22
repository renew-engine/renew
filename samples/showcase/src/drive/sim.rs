//! The simulation behind the driving scene: the generated landscape's
//! terrain and road (and the skid pad, when there is one) as static
//! colliders of a fixed-point rigid world, one car from `renew-vehicle`
//! standing on the road or the pad, and the driver that takes it down
//! the road or slides it round the pad's cone. The geometry comes in as
//! floats once, at load; from then on every number is `Fixed`.

use std::sync::Arc;

use renew_app::{AppError, ErrorContext};
use renew_fixed::{Digest, Fixed, Transform3, Vec3};
use renew_geom::ops;
use renew_geom::path::Path;
use renew_geom::sweep::{Profile, SweepOptions, sweep};
use renew_geom::terrain::Heightfield;
use renew_math::Vec2 as GeomVec2;
use renew_rigid::{
    BodyDesc, ColliderDesc, HeightField, RigidError, Shape, TriMesh, World, WorldConfig,
};
use renew_vehicle::{
    ContactMode, DifferentialKind, DriverInput, EngineDesc, GearboxDesc, ShiftMode, ShiftRequest,
    SteeringDesc, SuspensionDesc, TractionControlDesc, Vehicle, VehicleDesc, VehicleHandle,
    VehicleWorld,
};

use crate::landscape::{HALF, Pad};

/// Hundredths, the unit most of the car's numbers are written in.
const fn centi(n: i32) -> Fixed {
    Fixed::from_ratio(n, 100)
}

/// The car: a light rear-drive buggy with long-travel coil-over
/// suspension on all four corners, a locked rear axle and a strong
/// engine, so the rear tyres can be made to let go on purpose.
pub(crate) fn buggy() -> VehicleDesc {
    let mut desc = VehicleDesc::car();
    desc.chassis.colliders = vec![ColliderDesc::cuboid(Vec3::new(
        centi(60),
        centi(24),
        centi(172),
    ))];
    desc.chassis.mass = Fixed::from_int(1050);
    desc.chassis.center_of_mass = Vec3::new(Fixed::ZERO, -centi(32), centi(8));
    let corners = [
        (centi(WHEEL_X), centi(WHEEL_Z)),
        (-centi(WHEEL_X), centi(WHEEL_Z)),
        (centi(WHEEL_X), -centi(WHEEL_Z)),
        (-centi(WHEEL_X), -centi(WHEEL_Z)),
    ];
    for (index, (wheel, (x, z))) in desc.wheels.iter_mut().zip(corners).enumerate() {
        wheel.attachment = Vec3::new(x, Fixed::ZERO, z);
        wheel.radius = centi(WHEEL_RADIUS);
        wheel.width = centi(WHEEL_WIDTH);
        wheel.inertia = Fixed::from_ratio(3, 2);
        wheel.contact = ContactMode::Cylinder;
        wheel.suspension = SuspensionDesc::tuned(
            Fixed::from_int(262),
            Fixed::from_ratio(13, 10),
            Fixed::from_ratio(45, 100),
            centi(SUSPENSION_MIN),
            centi(SUSPENSION_MAX),
            Fixed::from_ratio(2, 5),
        );
        // More grip in front than behind: the tail is the end that slides.
        wheel.tyre.friction = if index < 2 { centi(112) } else { centi(96) };
    }
    let torque = |rpm: i32, nm: i32| (Fixed::from_int(rpm), Fixed::from_int(nm));
    desc.engine = EngineDesc {
        torque_curve: vec![
            torque(0, 210),
            torque(1000, 300),
            torque(2500, 390),
            torque(4500, 440),
            torque(6000, 410),
            torque(7000, 350),
        ],
        ..EngineDesc::default()
    };
    desc.clutch.max_torque = Fixed::from_int(650);
    desc.gearbox = GearboxDesc {
        ratios: vec![centi(320), centi(215), centi(160), centi(125), centi(100)],
        final_drive: centi(390),
        mode: ShiftMode::Manual,
        shift_time: Fixed::from_ratio(1, 5),
        ..GearboxDesc::default()
    };
    desc.axles[1].differential = DifferentialKind::Locked;
    desc.steering = SteeringDesc {
        max_angle: centi(60),
        high_speed_angle: centi(26),
        fade_speed: Fixed::from_int(45),
        rate: Fixed::from_int(4),
        return_rate: Fixed::from_int(5),
        ..SteeringDesc::default()
    };
    desc.traction_control = None;
    desc.allow_sleep = false;
    desc.set_brakes(Fixed::from_int(7000), centi(62), Fixed::from_int(2200));
    desc
}

/// Half the distance between the left and right wheels, centimetres.
pub(crate) const WHEEL_X: i32 = 86;
/// Distance of each axle from the chassis origin, centimetres.
pub(crate) const WHEEL_Z: i32 = 130;
/// Tyre radius, centimetres.
pub(crate) const WHEEL_RADIUS: i32 = 36;
/// Tyre width, centimetres.
pub(crate) const WHEEL_WIDTH: i32 = 30;
/// Shortest the suspension gets (full bump), centimetres from mount
/// to wheel centre.
pub(crate) const SUSPENSION_MIN: i32 = 12;
/// Longest the suspension gets (full droop), centimetres.
pub(crate) const SUSPENSION_MAX: i32 = 50;

/// The road's deck and kerbs as `landscape.rs` sweeps them: a 6.4 m
/// deck at the path's height between two kerbs 0.14 m high.
fn road_profile() -> Profile {
    let slab = |left: f32, right: f32, top: f32| {
        Profile::polygon(&[
            GeomVec2::new(left, -0.3),
            GeomVec2::new(right, -0.3),
            GeomVec2::new(right, top),
            GeomVec2::new(left, top),
        ])
    };
    slab(-3.2, 3.2, 0.0)
        .combined(&slab(3.2, 3.7, 0.14))
        .combined(&slab(-3.7, -3.2, 0.14))
}

/// The road as a static triangle mesh in fixed point.
fn road_mesh(path: &Path) -> Result<TriMesh, RigidError> {
    let mesh = sweep(&road_profile(), path, &SweepOptions::default());
    let soup = ops::collision_soup(&mesh);
    let vertices = soup.positions.iter().map(|p| Vec3::from_f32(*p)).collect();
    TriMesh::new(vertices, soup.indices.as_chunks::<3>().0)
}

/// The terrain as a fixed-point height field over the same grid.
fn terrain_field(field: &Heightfield) -> Result<HeightField, RigidError> {
    let heights = field
        .heights()
        .iter()
        .map(|h| Fixed::from_f32(*h))
        .collect();
    let cell = Fixed::from_f32(field.cell());
    HeightField::new(
        field.width(),
        field.depth(),
        Vec3::new(cell, Fixed::ONE, cell),
        heights,
    )
}

/// The road's centre line sampled about every metre, with the speed the
/// driver aims for at each point.
struct Route {
    points: Vec<Vec3>,
    speeds: Vec<Fixed>,
}

/// Cornering the driver plans for, m/s².
const PLANNED_GRIP: Fixed = Fixed::from_int(8);
/// Braking the driver plans for, m/s².
const PLANNED_BRAKING: Fixed = Fixed::from_int(7);
/// Top speed the driver aims for on a straight, m/s.
const TOP_SPEED: Fixed = Fixed::from_int(17);

impl Route {
    fn new(path: &Path) -> Self {
        let count = (path.length().ceil() as u32).max(4) + 1;
        let points: Vec<Vec3> = path
            .sample_even(count)
            .iter()
            .map(|frame| Vec3::from_f32(frame.position.to_array()))
            .collect();
        let last = points.len() - 1;
        // Curvature from the circle through points two either side.
        let mut speeds: Vec<Fixed> = (0..points.len())
            .map(|i| {
                let a = points[i.saturating_sub(2)];
                let b = points[i];
                let c = points[(i + 2).min(last)];
                let (ab, bc, ac) = (b - a, c - b, c - a);
                let cross = ab.x * bc.z - ab.z * bc.x;
                let lengths = ab.length() * bc.length() * ac.length();
                let curvature = (cross * Fixed::TWO).div_or_zero(lengths).abs();
                if curvature > Fixed::from_ratio(1, 1000) {
                    (PLANNED_GRIP / curvature).sqrt().min(TOP_SPEED)
                } else {
                    TOP_SPEED
                }
            })
            .collect();
        // Slow down in time for what comes: v² <= v_next² + 2 a d.
        for i in (0..last).rev() {
            let step = (points[i + 1] - points[i]).length();
            let reachable =
                (speeds[i + 1] * speeds[i + 1] + Fixed::TWO * PLANNED_BRAKING * step).sqrt();
            speeds[i] = speeds[i].min(reachable);
        }
        Self { points, speeds }
    }
}

/// What the driver is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    /// Standing on the brakes while the suspension settles.
    Waiting,
    /// A line lock holds the front brakes while the rear tyres spin at
    /// full throttle: a burnout on the spot.
    Burnout,
    /// Off the brakes at full throttle, the rear tyres spinning.
    Launch,
    /// Down the road at the planned speed, traction control on.
    Driving,
    /// Through a bend sideways: a flick of the handbrake to start the
    /// slide, then the throttle holds the tail out while the steering
    /// catches it.
    Drifting,
    /// Near the end of the road: braking to a stop.
    Stopping,
    /// On the skid pad: sliding round the cone, the tail held out by
    /// the throttle and the circle held by the steering.
    Circling,
}

/// When the burnout starts, seconds.
const BURNOUT_START: Fixed = Fixed::from_ratio(1, 2);
/// When the car is let go, seconds.
const LAUNCH: Fixed = Fixed::from_ratio(5, 2);
/// How long the launch runs at full throttle without traction
/// control, seconds.
const LAUNCH_TIME: Fixed = Fixed::from_ratio(7, 10);
/// The bends the car slides through: first and last route point.
const DRIFTS: [(usize, usize); 2] = [(19, 37), (69, 90)];
/// Route points at the start of a slide with the handbrake pulled.
const FLICK: usize = 4;
/// The slip angle the driver holds in a slide, radians.
const DRIFT_ANGLE: Fixed = Fixed::from_ratio(28, 100);
/// The speed the driver keeps a slide under, m/s.
const DRIFT_SPEED: Fixed = Fixed::from_ratio(23, 2);
/// The route point where the car starts braking to a stop.
const STOP_AT: usize = 108;
/// Where on the route the car starts.
const START_POINT: usize = 8;

/// The circle the car slides round on the skid pad, about the pad's
/// cone, metres: what the driver aims for. The car settles about a fifth
/// of a metre outside it, and a lap then takes 5.08 seconds.
const CIRCLE_RADIUS: Fixed = Fixed::from_ratio(897, 200);
/// The slip angle held on the pad, radians: the tail about 29 degrees
/// out.
const CIRCLE_SLIP: Fixed = Fixed::from_ratio(1, 2);
/// How fast the slip angle held grows from standing, radians a second:
/// the car sets off round the circle on its tyres and lets the tail out
/// over the first lap.
const CIRCLE_SLIP_RAMP: Fixed = Fixed::from_ratio(3, 20);
/// When the car leaves the line on the pad, seconds.
const CIRCLE_START: Fixed = Fixed::from_ratio(1, 2);
/// The gear the car circles in.
const CIRCLE_GEAR: i8 = 2;
/// Throttle with the slip angle where it is held.
const CIRCLE_THROTTLE: Fixed = Fixed::from_ratio(1, 5);
/// Throttle per radian the slip angle falls short.
const SLIP_THROTTLE: Fixed = Fixed::TWO;
/// Throttle per radian second of the shortfall's integral.
const SLIP_THROTTLE_SUM: Fixed = Fixed::from_ratio(3, 10);
/// Steering per radian a second the turning rate is short, radians.
const YAW_STEER: Fixed = Fixed::ONE;
/// Turning rate wanted per radian the slip angle falls short, 1/s.
const SLIP_YAW: Fixed = Fixed::from_ratio(5, 2);
/// Turning rate wanted per metre wide of the circle, rad/s.
const WIDE_YAW: Fixed = Fixed::from_ratio(3, 10);
/// Turning rate wanted per radian the travel points out of the circle,
/// 1/s.
const HEADING_YAW: Fixed = Fixed::from_ratio(3, 2);

/// The skid pad's circle in fixed point.
#[derive(Clone, Copy)]
struct Circle {
    /// The pad's middle, on its surface.
    centre: Vec3,
    radius: Fixed,
}

/// The driver: pure pursuit of a point ahead on the road, a speed plan,
/// and the set pieces.
#[derive(Clone, Copy)]
struct Pilot {
    /// The route point nearest the car on the last tick.
    nearest: usize,
    act: Act,
    /// Ticks before the next gear change may be asked for.
    shift_cooldown: u32,
    /// The rear brakes are off (the line lock).
    line_lock: bool,
    /// Traction control is on.
    traction_control: bool,
    /// The integral of the slip angle's shortfall on the pad, radian
    /// seconds.
    slip_sum: Fixed,
}

/// How the car moves, in its own frame.
struct Motion {
    position: Vec3,
    forward: Vec3,
    left: Vec3,
    /// Forward speed, m/s.
    speed: Fixed,
    /// Angle between the heading and the direction of travel, radians;
    /// positive when the car travels to the left of where it points.
    slip: Fixed,
    /// How fast the car turns, radians per second; positive to the left.
    yaw: Fixed,
    /// Speed to the left, m/s.
    sideways: Fixed,
}

/// The driving scene's simulation.
pub(crate) struct Sim {
    world: World,
    vehicles: VehicleWorld,
    car: VehicleHandle,
    desc: VehicleDesc,
    route: Route,
    pilot: Pilot,
    /// The circle round the skid pad's cone, when the car is on the pad.
    circle: Option<Circle>,
}

impl Sim {
    /// The world with the car on the road, or with `pad` and the car on
    /// it, ready to circle its cone.
    pub(crate) fn new(
        path: &Path,
        field: &Heightfield,
        pad: Option<Pad>,
    ) -> Result<Self, AppError> {
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        let half = Fixed::from_f32(HALF);
        world
            .create_collider(
                ground,
                &ColliderDesc::new(Shape::HeightField(Arc::new(
                    terrain_field(field).context("terrain height field")?,
                )))
                .at(Transform3::from_translation(Vec3::new(
                    -half,
                    Fixed::ZERO,
                    -half,
                ))),
            )
            .context("terrain collider")?;
        world
            .create_collider(
                ground,
                &ColliderDesc::new(Shape::Mesh(Arc::new(road_mesh(path).context("road mesh")?))),
            )
            .context("road collider")?;
        let circle = pad.map(|pad| Circle {
            centre: Vec3::from_f32(pad.centre.to_array()),
            radius: CIRCLE_RADIUS,
        });
        if let Some(pad) = pad {
            // A slab whose top is the pad's surface; square, and wider
            // than the drawn disc, which the car never leaves.
            let half = Fixed::from_f32(pad.radius);
            let depth = centi(25);
            let centre = Vec3::from_f32(pad.centre.to_array());
            world
                .create_collider(
                    ground,
                    &ColliderDesc::cuboid(Vec3::new(half, depth, half)).at(
                        Transform3::from_translation(
                            centre - Vec3::new(Fixed::ZERO, depth, Fixed::ZERO),
                        ),
                    ),
                )
                .context("skid pad collider")?;
        }
        let route = Route::new(path);
        let desc = buggy();
        let start = START_POINT.min(route.points.len() - 1);
        let ride = centi(72);
        // On the pad the car stands on the circle facing `+Z`, the cone
        // off to its left: the circle runs anticlockwise seen from above.
        let spawn = circle.map_or(route.points[start], |circle| {
            circle.centre - Vec3::new(circle.radius, Fixed::ZERO, Fixed::ZERO)
        });
        let pose = Transform3::from_translation(spawn + Vec3::new(Fixed::ZERO, ride, Fixed::ZERO));
        let mut vehicles = VehicleWorld::new();
        let car = vehicles
            .spawn(&mut world, &desc, pose)
            .context("spawning the car")?;
        let mut sim = Self {
            world,
            vehicles,
            car,
            desc,
            route,
            pilot: Pilot {
                nearest: start,
                act: Act::Waiting,
                shift_cooldown: 0,
                line_lock: false,
                traction_control: false,
                slip_sum: Fixed::ZERO,
            },
            circle,
        };
        sim.set_assists(false, true);
        Ok(sim)
    }

    /// The car.
    pub(crate) fn vehicle(&self) -> Option<&Vehicle> {
        self.vehicles.vehicle(self.car)
    }

    /// The rigid world.
    pub(crate) fn world(&self) -> &World {
        &self.world
    }

    /// One tick of `dt` seconds; `time` is the simulated time at its start.
    pub(crate) fn step(&mut self, time: Fixed, dt: Fixed) {
        let input = self.drive(time, dt);
        let line_lock = self.pilot.act == Act::Burnout;
        let traction_control = matches!(self.pilot.act, Act::Driving | Act::Stopping);
        if (line_lock, traction_control) != (self.pilot.line_lock, self.pilot.traction_control) {
            self.set_assists(line_lock, traction_control);
        }
        self.vehicles.set_input(self.car, input);
        self.vehicles.update(&mut self.world, dt);
        self.world.step(dt);
    }

    /// How the car moves now.
    fn motion(&self) -> Option<Motion> {
        let vehicle = self.vehicles.vehicle(self.car)?;
        let body = self.world.body(vehicle.chassis())?;
        let pose = body.transform();
        let forward = pose.rotation.rotate(Vec3::Z);
        let left = pose.rotation.rotate(Vec3::X);
        let velocity = body.linear_velocity();
        let speed = velocity.dot(forward);
        let sideways = velocity.dot(left);
        let slip = if speed > Fixed::ONE {
            sideways.atan2(speed)
        } else {
            Fixed::ZERO
        };
        Some(Motion {
            position: pose.translation,
            forward,
            left,
            speed,
            slip,
            yaw: body.angular_velocity().y,
            sideways,
        })
    }

    /// The route point nearest `position`, searched a little way on from
    /// the last one.
    fn nearest(&self, position: Vec3) -> usize {
        let points = &self.route.points;
        let last = points.len() - 1;
        let mut nearest = self.pilot.nearest;
        let mut best = flat(points[nearest] - position).length_squared();
        for (i, point) in points
            .iter()
            .enumerate()
            .take((nearest + 24).min(last) + 1)
            .skip(nearest + 1)
        {
            let distance = flat(*point - position).length_squared();
            if distance < best {
                best = distance;
                nearest = i;
            }
        }
        nearest
    }

    /// The steering angle (radians, positive left) of pure pursuit: the
    /// arc from the car through a point on the road ahead.
    fn pursuit(&self, motion: &Motion, nearest: usize) -> Fixed {
        let points = &self.route.points;
        let last = points.len() - 1;
        let reach = (Fixed::from_int(4) + motion.speed.max(Fixed::ZERO) * centi(32))
            .clamp(Fixed::from_int(4), Fixed::from_int(11));
        let ahead = (nearest + usize::try_from(reach.ceil_int()).unwrap_or(4)).min(last);
        let to = flat(points[ahead] - motion.position);
        let sideways = to.dot(motion.left);
        let curvature = Fixed::TWO * sideways / to.length_squared().max(Fixed::ONE);
        (centi(2 * WHEEL_Z) * curvature).atan2(Fixed::ONE)
    }

    /// Decides this tick's controls, `time` into the run and `dt` long.
    fn drive(&mut self, time: Fixed, dt: Fixed) -> DriverInput {
        let Some(motion) = self.motion() else {
            return DriverInput::default();
        };
        if let Some(circle) = self.circle {
            return self.circle_drive(time, dt, &motion, circle);
        }
        let nearest = self.nearest(motion.position);
        self.pilot.nearest = nearest;
        let drift = DRIFTS
            .iter()
            .find(|(first, last)| (*first..=*last).contains(&nearest));
        self.pilot.act = if time < BURNOUT_START {
            Act::Waiting
        } else if time < LAUNCH {
            Act::Burnout
        } else if time < LAUNCH + LAUNCH_TIME {
            Act::Launch
        } else if nearest >= STOP_AT {
            Act::Stopping
        } else if drift.is_some() {
            Act::Drifting
        } else {
            Act::Driving
        };

        let mut angle = self.pursuit(&motion, nearest);
        let mut input = DriverInput::default();
        match self.pilot.act {
            Act::Waiting => input.brake = Fixed::ONE,
            Act::Burnout => {
                input.brake = Fixed::ONE;
                input.throttle = Fixed::ONE;
                angle = Fixed::ZERO;
            }
            Act::Launch => input.throttle = Fixed::ONE,
            Act::Driving => {
                let error = self.route.speeds[nearest] - motion.speed;
                if error >= Fixed::ZERO {
                    input.throttle = (error * centi(60) + centi(30)).min(Fixed::ONE);
                } else {
                    input.brake = (-error * centi(25)).min(centi(50));
                }
                // Still sideways after a slide: gently, and keep catching it.
                if motion.slip.abs() > centi(12) {
                    input.throttle = input.throttle.min(centi(35));
                    input.brake = Fixed::ZERO;
                    angle += motion.slip;
                }
            }
            Act::Drifting => {
                let first = drift.map_or(nearest, |(first, _)| *first);
                if nearest < first + FLICK && motion.slip.abs() < DRIFT_ANGLE {
                    input.handbrake = Fixed::ONE;
                } else {
                    // More throttle swings the tail further out; ease off
                    // as the slide passes the angle held.
                    let excess = motion.slip.abs() - DRIFT_ANGLE;
                    input.throttle =
                        (centi(60) - excess * Fixed::from_int(4)).clamp(centi(15), Fixed::ONE);
                    if motion.speed < Fixed::from_int(7) {
                        input.throttle = input.throttle.max(centi(85));
                    } else if motion.speed > DRIFT_SPEED {
                        input.throttle = input.throttle.min(centi(20));
                    }
                }
                // Catch the slide: point the front wheels along the travel.
                angle += motion.slip;
            }
            Act::Stopping => input.brake = centi(85),
            Act::Circling => {}
        }
        let limit = self.desc.steering.limit_at(motion.speed);
        input.steer = (-angle).div_or_zero(limit).clamp(-Fixed::ONE, Fixed::ONE);
        input.shift = self.shift(motion.speed);
        input
    }

    /// Decides this tick's controls on the skid pad: stand for half a
    /// second, then set off round the cone and slide round it for good.
    /// The throttle holds the slip angle; the steering brings the turning
    /// rate to the one the circle wants, plus a share of the slip angle's
    /// shortfall, which is what keeps the slide from spinning or dying.
    fn circle_drive(
        &mut self,
        time: Fixed,
        dt: Fixed,
        motion: &Motion,
        circle: Circle,
    ) -> DriverInput {
        let mut input = DriverInput::default();
        if time < CIRCLE_START {
            self.pilot.act = Act::Waiting;
            input.brake = Fixed::ONE;
            input.shift = self.circle_gear();
            return input;
        }
        self.pilot.act = Act::Circling;
        let held_slip = CIRCLE_SLIP.min((time - CIRCLE_START) * CIRCLE_SLIP_RAMP);
        let rel = flat(motion.position - circle.centre);
        let (outward, distance) = rel.normalize_and_length().unwrap_or((
            Vec3::new(-Fixed::ONE, Fixed::ZERO, Fixed::ZERO),
            circle.radius,
        ));
        // Anticlockwise from above: the way round is up × outward.
        let tangent = Vec3::new(outward.z, Fixed::ZERO, -outward.x);
        let velocity = motion.forward * motion.speed + motion.left * motion.sideways;
        let speed = velocity.length();
        // How far the travel points out of the circle, radians.
        let heading_error = velocity
            .dot(outward)
            .atan2(velocity.dot(tangent).max(centi(10)));
        // The slip with its sign: negative with the tail out to the right.
        let slip = motion.sideways.atan2(motion.speed.max(centi(50)));
        let shortfall = held_slip + slip;
        // The turning rate wanted: the circle's, more when wide of it or
        // heading out of it, and more while the tail is not yet as far
        // out as held, which steadies the slide.
        let wanted_yaw = speed.div_or_zero(circle.radius)
            + (distance - circle.radius) * WIDE_YAW
            + heading_error * HEADING_YAW
            + shortfall * SLIP_YAW;
        // The front wheels along the front axle's travel, turned further
        // in or out to bring the turning rate to the one wanted.
        let reach_front = centi(WHEEL_Z - 8);
        let front = (motion.sideways + reach_front * motion.yaw).atan2(motion.speed.max(centi(50)));
        let angle = front + (wanted_yaw - motion.yaw) * YAW_STEER;
        let limit = self.desc.steering.limit_at(motion.speed);
        input.steer = (-angle).div_or_zero(limit).clamp(-Fixed::ONE, Fixed::ONE);
        // More throttle spins the rear tyres faster and swings the tail
        // further out: a PI loop holds the slip angle.
        self.pilot.slip_sum = (self.pilot.slip_sum + shortfall * dt).clamp(-Fixed::TWO, Fixed::TWO);
        input.throttle =
            (CIRCLE_THROTTLE + shortfall * SLIP_THROTTLE + self.pilot.slip_sum * SLIP_THROTTLE_SUM)
                .clamp(Fixed::ZERO, Fixed::ONE);
        input.shift = self.circle_gear();
        input
    }

    /// The shift that puts the car in the gear it circles in.
    fn circle_gear(&mut self) -> ShiftRequest {
        let gear = self.vehicles.vehicle(self.car).map_or(0, Vehicle::gear);
        if self.pilot.shift_cooldown > 0 {
            self.pilot.shift_cooldown -= 1;
            ShiftRequest::None
        } else if gear == i32::from(CIRCLE_GEAR) {
            ShiftRequest::None
        } else {
            self.pilot.shift_cooldown = 25;
            ShiftRequest::Gear(CIRCLE_GEAR)
        }
    }

    /// Gear changes by road speed, so a spinning tyre does not shift: up
    /// when the road would turn the engine near the limiter, down when it
    /// would bog. None in a slide or a burnout.
    fn shift(&mut self, speed: Fixed) -> ShiftRequest {
        let Some(vehicle) = self.vehicles.vehicle(self.car) else {
            return ShiftRequest::None;
        };
        let gear = vehicle.gear();
        if self.pilot.shift_cooldown > 0 {
            self.pilot.shift_cooldown -= 1;
            return ShiftRequest::None;
        }
        // Engine rpm the road speed makes in this gear.
        let wheel = speed.abs().div_or_zero(centi(WHEEL_RADIUS));
        let road_rpm =
            wheel * self.desc.gearbox.ratio(gear) * Fixed::from_ratio(60, 1) / Fixed::TAU;
        let steady = matches!(self.pilot.act, Act::Driving | Act::Stopping);
        let request = if gear < 1 {
            ShiftRequest::Gear(1)
        } else if steady && road_rpm > Fixed::from_int(6300) && gear < 5 {
            ShiftRequest::Up
        } else if steady && road_rpm < Fixed::from_int(2500) && gear > 1 {
            ShiftRequest::Down
        } else {
            ShiftRequest::None
        };
        if request != ShiftRequest::None {
            self.pilot.shift_cooldown = 25;
        }
        request
    }

    /// Retunes the car for the act: the line lock takes the rear brakes
    /// off; traction control is fitted or taken out.
    fn set_assists(&mut self, line_lock: bool, traction_control: bool) {
        let mut desc = self.desc.clone();
        if line_lock {
            desc.axles[1].brake_torque = Fixed::ZERO;
        }
        desc.traction_control = traction_control.then(TractionControlDesc::default);
        if let Some(vehicle) = self.vehicles.vehicle_mut(self.car) {
            // Both changes keep the description valid: it passed at spawn.
            let _ = vehicle.set_desc(&desc);
        }
        self.pilot.line_lock = line_lock;
        self.pilot.traction_control = traction_control;
    }

    /// Digest of everything that decides the future.
    pub(crate) fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        digest.write_digest(self.world.digest());
        digest.write_digest(self.vehicles.digest());
        digest.write_len(self.pilot.nearest);
        digest.write_u8(self.pilot.act as u8);
        digest.write_u32(self.pilot.shift_cooldown);
        digest.write_bool(self.pilot.line_lock);
        digest.write_bool(self.pilot.traction_control);
        digest.write_fixed(self.pilot.slip_sum);
        digest.finish()
    }
}

/// `v` without its height.
fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, Fixed::ZERO, v.z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::landscape::{road_path, terrain};

    #[test]
    fn the_pilot_shifts_on_road_speed_and_holds_a_gear_during_a_slide() -> Result<(), AppError> {
        let path = road_path();
        let field = terrain(&path, None);
        let mut sim = Sim::new(&path, &field, None)?;
        assert!(
            sim.vehicles
                .vehicle_mut(sim.car)
                .context("car")?
                .set_gear(2)
        );
        sim.pilot.act = Act::Drifting;
        assert_eq!(sim.shift(Fixed::from_int(60)), ShiftRequest::None);
        sim.pilot.act = Act::Driving;
        assert_eq!(sim.shift(Fixed::from_int(60)), ShiftRequest::Up);
        assert_eq!(sim.shift(Fixed::ZERO), ShiftRequest::None);
        sim.pilot.shift_cooldown = 0;
        assert_eq!(sim.shift(Fixed::ZERO), ShiftRequest::Down);
        assert!(sim.vehicles.remove(&mut sim.world, sim.car, true));
        sim.set_assists(false, false);
        assert_eq!(sim.shift(Fixed::ONE), ShiftRequest::None);
        let input = sim.drive(Fixed::from_int(10), Fixed::from_ratio(1, 64));
        assert_eq!(input.throttle, Fixed::ZERO);
        assert_eq!(input.steer, Fixed::ZERO);
        Ok(())
    }

    #[test]
    fn a_slow_car_past_the_handbrake_flick_gets_throttle_to_recover() -> Result<(), AppError> {
        let path = road_path();
        let mut sim = Sim::new(&path, &terrain(&path, None), None)?;
        sim.pilot.nearest = DRIFTS[0].0 + FLICK;
        let input = sim.drive(Fixed::from_int(10), Fixed::from_ratio(1, 64));
        assert_eq!(sim.pilot.act, Act::Drifting);
        assert!(input.throttle >= centi(85));
        assert_eq!(input.handbrake, Fixed::ZERO);
        Ok(())
    }
}
