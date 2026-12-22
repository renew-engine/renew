//! Measured driving behaviour of the reference car on flat ground and slopes.
//!
//! Each test drives the default car (`VehicleDesc::car`) through the rigid-body world and
//! checks a number a driver would recognise: acceleration time, stopping distance, holding on
//! a hill, cornering on a circle, staying upright at full lock. Run with `--nocapture` to see
//! the measurements.
#![allow(
    clippy::unwrap_used,
    // Measurements are reported in floating point; the simulation itself runs in fixed point.
    clippy::float_arithmetic,
    clippy::disallowed_methods,
    clippy::similar_names,
    clippy::field_reassign_with_default,
    clippy::manual_midpoint,
    clippy::print_stderr,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};
use renew_vehicle::{
    ContactMode, DifferentialKind, DriverInput, LimitedSlip, ShiftMode, ShiftRequest, Surface,
    TractionControlDesc, VehicleDesc, VehicleHandle, VehicleWorld,
};

const HZ: i32 = 64;

fn dt() -> Fixed {
    Fixed::from_ratio(1, HZ)
}

fn fx(v: f64) -> Fixed {
    Fixed::from_f64(v)
}

struct Sim {
    world: World,
    vehicles: VehicleWorld,
    car: VehicleHandle,
}

impl Sim {
    /// The reference car on a plane tilted by `slope_deg` about the X axis (nose uphill
    /// along +Z when positive).
    fn new(desc: &VehicleDesc, slope_deg: f64, allow_sleep: bool) -> Self {
        let mut config = WorldConfig::default();
        config.allow_sleep = allow_sleep;
        let mut world = World::new(config);
        let tilt = Quat::from_axis_angle(Vec3::X, Angle::from_degrees_fixed(-fx(slope_deg)));
        let ground = world.create_body(&BodyDesc::fixed().rotated(tilt));
        world
            .create_collider(ground, &ColliderDesc::plane())
            .unwrap();
        let mut vehicles = VehicleWorld::new();
        let start = tilt.rotate(Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO));
        let car = vehicles
            .spawn(&mut world, desc, Transform3::new(start, tilt))
            .unwrap();
        Self {
            world,
            vehicles,
            car,
        }
    }

    /// The car at the origin on ground that `build` makes.
    fn with_ground(desc: &VehicleDesc, build: impl FnOnce(&mut World, &mut VehicleWorld)) -> Self {
        let mut world = World::new(WorldConfig::default());
        let mut vehicles = VehicleWorld::new();
        build(&mut world, &mut vehicles);
        let start = Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO);
        let car = vehicles
            .spawn(&mut world, desc, Transform3::from_translation(start))
            .unwrap();
        Self {
            world,
            vehicles,
            car,
        }
    }

    fn step(&mut self, input: DriverInput) {
        self.vehicles.set_input(self.car, input);
        self.vehicles.update(&mut self.world, dt());
        self.world.step(dt());
    }

    fn settle(&mut self, seconds: i32, input: DriverInput) {
        for _ in 0..seconds * HZ {
            self.step(input);
        }
    }

    fn chassis(&self) -> &renew_rigid::Body {
        let v = self.vehicles.vehicle(self.car).unwrap();
        self.world.body(v.chassis()).unwrap()
    }

    fn position(&self) -> Vec3 {
        self.chassis().position()
    }

    fn velocity(&self) -> Vec3 {
        self.chassis().linear_velocity()
    }

    fn up(&self) -> Vec3 {
        self.chassis().rotation().rotate(Vec3::Y)
    }

    fn forward_speed(&self) -> f64 {
        let fwd = self.chassis().rotation().rotate(Vec3::Z);
        self.velocity().dot(fwd).to_f64()
    }

    fn telemetry(&self) -> &renew_vehicle::Telemetry {
        self.vehicles.vehicle(self.car).unwrap().telemetry()
    }
}

fn brake_held() -> DriverInput {
    DriverInput {
        brake: Fixed::ONE,
        ..DriverInput::default()
    }
}

fn full_throttle() -> DriverInput {
    DriverInput {
        throttle: Fixed::ONE,
        ..DriverInput::default()
    }
}

/// Throttle and brake that hold `target` m/s.
fn cruise(speed: f64, target: f64, steer: f64) -> DriverInput {
    let error = target - speed;
    DriverInput {
        throttle: fx((error * 0.6).clamp(0.0, 1.0)),
        brake: fx((-error * 0.3).clamp(0.0, 1.0)),
        steer: fx(steer),
        ..DriverInput::default()
    }
}

fn len(v: Vec3) -> f64 {
    v.length().to_f64()
}

#[test]
fn settles_at_ride_height_on_flat_ground() {
    let desc = VehicleDesc::car();
    let mut sim = Sim::new(&desc, 0.0, false);
    sim.settle(3, brake_held());
    let t = sim.telemetry();
    let loads: Vec<f64> = t.wheels.iter().map(|w| w.load.to_f64()).collect();
    let total: f64 = loads.iter().sum();
    let weight = 1400.0 * 9.81;
    eprintln!(
        "rest: loads {loads:?} N (sum {total:.0}, weight {weight:.0}), compression {:.2}, speed {:.5} m/s, height {:.3}",
        t.wheels[0].compression.to_f64(),
        len(sim.velocity()),
        sim.position().y.to_f64()
    );
    assert_eq!(t.grounded_wheels, 4);
    assert!(
        (total - weight).abs() < weight * 0.02,
        "loads {total} vs {weight}"
    );
    assert!(len(sim.velocity()) < 0.01);
    let c = t.wheels[0].compression.to_f64();
    assert!((0.15..0.6).contains(&c), "compression {c}");
}

#[test]
fn zero_to_hundred_in_a_plausible_time() {
    let desc = VehicleDesc::car();
    let mut sim = Sim::new(&desc, 0.0, false);
    sim.settle(1, brake_held());
    let start = sim.position();
    let mut ticks = 0;
    let mut gears = Vec::new();
    while sim.forward_speed() < 100.0 / 3.6 && ticks < 30 * HZ {
        sim.step(full_throttle());
        ticks += 1;
        let g = sim.telemetry().gear;
        if gears.last() != Some(&g) {
            gears.push(g);
        }
    }
    let time = f64::from(ticks) / f64::from(HZ);
    let distance = len(sim.position() - start);
    let t = sim.telemetry();
    eprintln!(
        "0-100 km/h: {time:.2} s over {distance:.1} m, gears {gears:?}, rpm {:.0}, rear slip {:.3}",
        t.rpm.to_f64(),
        t.wheels[2].slip_ratio.to_f64()
    );
    assert!((4.0..12.0).contains(&time), "0-100 in {time} s");
    assert!(gears.len() >= 3, "shifted through {gears:?}");
    // Drove straight.
    let lateral = (sim.position().x - start.x).to_f64().abs();
    assert!(lateral < 1.0, "drifted {lateral} m sideways");
}

#[test]
fn stops_from_hundred_in_a_plausible_distance() {
    for abs in [true, false] {
        let mut desc = VehicleDesc::car();
        if !abs {
            desc.abs = None;
        }
        let mut sim = Sim::new(&desc, 0.0, false);
        sim.settle(1, brake_held());
        let mut guard = 0;
        while sim.forward_speed() < 100.0 / 3.6 && guard < 30 * HZ {
            sim.step(full_throttle());
            guard += 1;
        }
        let start = sim.position();
        let v0 = sim.forward_speed();
        let mut ticks = 0;
        while sim.forward_speed() > 0.05 && ticks < 20 * HZ {
            sim.step(brake_held());
            ticks += 1;
        }
        let distance = len(sim.position() - start);
        // Scale to exactly 100 km/h (v² law) so the start speed overshoot does not count.
        let scaled = distance * (100.0 / 3.6 / v0).powi(2);
        let time = f64::from(ticks) / f64::from(HZ);
        let decel = v0 / time;
        eprintln!(
            "100-0 km/h (abs {abs}): {scaled:.1} m ({distance:.1} m from {:.1} km/h) in {time:.2} s, mean {:.2} g",
            v0 * 3.6,
            decel / 9.81
        );
        let lateral = (sim.position().x - start.x).to_f64().abs();
        assert!(lateral < 1.0, "pulled {lateral} m sideways");
        if abs {
            assert!((35.0..50.0).contains(&scaled), "stopped in {scaled} m");
        } else {
            assert!((35.0..65.0).contains(&scaled), "stopped in {scaled} m");
        }
    }
}

#[test]
fn handbrake_holds_on_a_slope() {
    let desc = VehicleDesc::car();
    for slope in [10.0, 20.0] {
        let mut sim = Sim::new(&desc, slope, false);
        let hold = DriverInput {
            handbrake: Fixed::ONE,
            ..DriverInput::default()
        };
        sim.settle(2, hold);
        let start = sim.position();
        sim.settle(30, hold);
        let creep = len(sim.position() - start);
        eprintln!(
            "handbrake on {slope} deg: moved {:.3} mm in 30 s, speed {:.6} m/s, rear slip {:.4}",
            creep * 1000.0,
            len(sim.velocity()),
            sim.telemetry().wheels[2].slip_ratio.to_f64()
        );
        assert!(creep < 0.002, "crept {creep} m on {slope} deg");
    }
    // Released, the car rolls away.
    let mut sim = Sim::new(&desc, 10.0, false);
    sim.settle(2, DriverInput::default());
    assert!(
        len(sim.velocity()) > 1.0,
        "a free car should roll down a 10 degree slope"
    );
}

#[test]
fn parked_car_sleeps_and_wakes() {
    let desc = VehicleDesc::car();
    let mut sim = Sim::new(&desc, 10.0, true);
    let hold = DriverInput {
        handbrake: Fixed::ONE,
        ..DriverInput::default()
    };
    sim.settle(3, hold);
    assert!(sim.telemetry().asleep, "parked car should sleep");
    let start = sim.position();
    sim.settle(5, hold);
    assert_eq!(sim.position(), start);
    // Releasing the handbrake wakes it and it rolls.
    sim.settle(2, DriverInput::default());
    assert!(!sim.telemetry().asleep);
    assert!(len(sim.velocity()) > 1.0);
}

#[test]
fn corners_on_a_circle() {
    let desc = VehicleDesc::car();
    let wheelbase = 2.7;
    // Low speed: the path follows the steering geometry.
    {
        let mut sim = Sim::new(&desc, 0.0, false);
        sim.settle(1, brake_held());
        for _ in 0..6 * HZ {
            let s = sim.forward_speed();
            sim.step(cruise(s, 4.0, -0.3));
        }
        let yaw = sim.chassis().angular_velocity().y.to_f64();
        let v = sim.forward_speed();
        let radius = v / yaw;
        let w = &sim.telemetry().wheels;
        let delta = 0.5 * (w[0].steer_angle.to_f64() + w[1].steer_angle.to_f64());
        let rear = wheelbase / delta.tan();
        let geometric = (rear * rear + wheelbase * wheelbase / 4.0).sqrt();
        eprintln!("4 m/s, steer {delta:.3} rad: radius {radius:.2} m (geometry {geometric:.2} m)");
        assert!(radius > 0.0, "turned the wrong way");
        assert!(
            (radius / geometric - 1.0).abs() < 0.12,
            "radius {radius} vs {geometric}"
        );
    }
    // At speed: a 50 m circle at 18 m/s needs 6.5 m/s² (0.66 g). Steer to the circle with
    // a yaw-rate controller and check the car holds it, stays stable and reports the slip.
    {
        let mut sim = Sim::new(&desc, 0.0, false);
        sim.settle(1, brake_held());
        let (target_v, target_r) = (18.0, 50.0);
        let mut guard = 0;
        while sim.forward_speed() < target_v && guard < 20 * HZ {
            sim.step(full_throttle());
            guard += 1;
        }
        let mut steer = 0.0f64;
        let mut max_roll: f64 = 0.0;
        let mut samples = Vec::new();
        for tick in 0..10 * HZ {
            let v = sim.forward_speed();
            let yaw = sim.chassis().angular_velocity().y.to_f64();
            let wanted = v / target_r;
            steer = (steer - (wanted - yaw) * 0.05).clamp(-1.0, 1.0);
            sim.step(cruise(v, target_v, steer));
            max_roll = max_roll.max(sim.up().y.to_f64().acos());
            if tick > 6 * HZ {
                samples.push((v, yaw));
            }
        }
        let n = samples.len() as f64;
        let v = samples.iter().map(|s| s.0).sum::<f64>() / n;
        let yaw = samples.iter().map(|s| s.1).sum::<f64>() / n;
        let radius = v / yaw;
        let lat = v * yaw;
        let t = sim.telemetry();
        eprintln!(
            "circle: {v:.2} m/s on r {radius:.1} m, lateral {lat:.2} m/s² ({:.2} g), steer input {steer:.3}, roll {:.2} deg, slip angles front {:.2} rear {:.2} deg",
            lat / 9.81,
            max_roll.to_degrees(),
            t.wheels[1].slip_angle.to_f64().to_degrees(),
            t.wheels[3].slip_angle.to_f64().to_degrees()
        );
        assert!((radius - target_r).abs() < 3.0, "radius {radius}");
        assert!((v - target_v).abs() < 1.0, "speed {v}");
        assert!(
            max_roll.to_degrees() < 8.0,
            "rolled {} deg",
            max_roll.to_degrees()
        );
    }
}

#[test]
fn stays_upright_at_full_lock() {
    let desc = VehicleDesc::car();
    for speed in [10.0, 20.0, 30.0] {
        let mut sim = Sim::new(&desc, 0.0, false);
        sim.settle(1, brake_held());
        let mut guard = 0;
        while sim.forward_speed() < speed && guard < 30 * HZ {
            sim.step(full_throttle());
            guard += 1;
        }
        let mut min_up: f64 = 1.0;
        let mut max_lat: f64 = 0.0;
        let mut before = sim.velocity();
        for _ in 0..4 * HZ {
            let v = sim.forward_speed();
            let left = sim.chassis().rotation().rotate(Vec3::X);
            sim.step(cruise(v, speed, 1.0));
            min_up = min_up.min(sim.up().y.to_f64());
            let after = sim.velocity();
            let lateral = (after - before).dot(left).to_f64() * f64::from(HZ);
            before = after;
            max_lat = max_lat.max(lateral.abs());
        }
        let roll = min_up.acos().to_degrees();
        eprintln!(
            "full lock from {speed} m/s: worst roll {roll:.1} deg, peak lateral {max_lat:.1} m/s², end speed {:.1} m/s",
            sim.forward_speed()
        );
        assert!(min_up > 0.9, "rolled to {roll} deg at {speed} m/s");
        assert_eq!(sim.telemetry().grounded_wheels, 4);
    }
}

#[test]
fn same_inputs_same_digest() {
    let desc = VehicleDesc::car();
    let script = |tick: i32| -> DriverInput {
        let t = tick % (8 * HZ);
        DriverInput {
            throttle: if t < 4 * HZ { Fixed::ONE } else { Fixed::ZERO },
            brake: if t >= 6 * HZ {
                Fixed::HALF
            } else {
                Fixed::ZERO
            },
            steer: Fixed::from_ratio((tick % 97) - 48, 60),
            handbrake: if t > 7 * HZ { Fixed::ONE } else { Fixed::ZERO },
            ..DriverInput::default()
        }
    };
    let run = |ticks: i32| {
        let mut sim = Sim::new(&desc, 3.0, true);
        let mut trace = Vec::new();
        for tick in 0..ticks {
            sim.step(script(tick));
            trace.push((sim.vehicles.digest(), sim.world.digest()));
        }
        (trace, sim)
    };
    let (a, sim_a) = run(10 * HZ);
    let (b, _) = run(10 * HZ);
    assert_eq!(a, b);
    // A clone carries on exactly like the original.
    let mut original = sim_a;
    let mut copy = Sim {
        world: original.world.clone(),
        vehicles: original.vehicles.clone(),
        car: original.car,
    };
    for tick in 0..2 * HZ {
        original.step(script(tick));
        copy.step(script(tick));
        assert_eq!(original.vehicles.digest(), copy.vehicles.digest());
        assert_eq!(original.world.digest(), copy.world.digest());
    }
    // And the digest notices a different input.
    copy.step(full_throttle());
    original.step(DriverInput::default());
    assert_ne!(original.vehicles.digest(), copy.vehicles.digest());
}

/// Two slabs meeting under the car's centre line: grip `left` under the left wheels and
/// `right` under the right ones.
fn split_ground(world: &mut World, vehicles: &mut VehicleWorld, left: f64, right: f64) {
    let half = Vec3::new(fx(20.0), fx(0.5), fx(200.0));
    for (side, grip) in [(1.0, left), (-1.0, right)] {
        let slab = world.create_body(&BodyDesc::fixed().at(Vec3::new(
            fx(side * 20.0),
            fx(-0.5),
            fx(150.0),
        )));
        let collider = world
            .create_collider(slab, &ColliderDesc::cuboid(half))
            .unwrap();
        let surface = vehicles
            .add_surface(Surface {
                friction: fx(grip),
                ..Surface::default()
            })
            .unwrap();
        vehicles.set_collider_surface(collider, surface);
    }
}

#[test]
fn differentials_on_split_grip() {
    let kinds = [
        ("open", DifferentialKind::Open),
        (
            "limited slip",
            DifferentialKind::LimitedSlip(LimitedSlip {
                preload: fx(80.0),
                power_locking: fx(0.5),
                coast_locking: fx(0.3),
                viscous: Fixed::ZERO,
            }),
        ),
        ("locked", DifferentialKind::Locked),
    ];
    let mut distances = Vec::new();
    for (name, kind) in kinds {
        let mut desc = VehicleDesc::car();
        desc.axles[1].differential = kind;
        let mut sim = Sim::with_ground(&desc, |w, v| split_ground(w, v, 0.1, 1.0));
        sim.settle(1, brake_held());
        let start = sim.position();
        sim.settle(3, full_throttle());
        let d = len(sim.position() - start);
        let t = sim.telemetry();
        eprintln!(
            "split grip, {name} rear differential: {d:.1} m in 3 s, rear wheel speeds {:.1} / {:.1} rad/s",
            t.wheels[2].angular_velocity.to_f64(),
            t.wheels[3].angular_velocity.to_f64()
        );
        distances.push(d);
    }
    assert!(distances[1] > distances[0] * 1.3, "{distances:?}");
    assert!(distances[2] >= distances[1] * 0.95, "{distances:?}");
}

#[test]
fn surface_grip_sets_stopping_distance() {
    let mut results = Vec::new();
    for grip in [1.0, 0.3] {
        let desc = VehicleDesc::car();
        let mut sim = Sim::with_ground(&desc, |w, v| split_ground(w, v, grip, grip));
        sim.settle(1, brake_held());
        while sim.forward_speed() < 15.0 {
            sim.step(full_throttle());
        }
        let start = sim.position();
        let v0 = sim.forward_speed();
        while sim.forward_speed() > 0.05 {
            sim.step(brake_held());
        }
        let d = len(sim.position() - start) * (15.0 / v0).powi(2);
        eprintln!("15-0 m/s on friction {grip}: {d:.1} m");
        results.push(d);
    }
    let ratio = results[1] / results[0];
    assert!((2.4..4.5).contains(&ratio), "ratio {ratio}");
}

#[test]
fn cylinder_wheels_ride_up_a_curb() {
    for mode in [ContactMode::Ray, ContactMode::Cylinder] {
        let mut desc = VehicleDesc::car();
        for w in &mut desc.wheels {
            w.contact = mode;
        }
        let mut sim = Sim::with_ground(&desc, |world, _| {
            let ground = world.create_body(&BodyDesc::fixed());
            world
                .create_collider(ground, &ColliderDesc::plane())
                .unwrap();
            // A 9 cm step across the road, 8 m ahead.
            let step = world.create_body(&BodyDesc::fixed().at(Vec3::new(
                Fixed::ZERO,
                fx(-0.41),
                fx(28.0),
            )));
            world
                .create_collider(
                    step,
                    &ColliderDesc::cuboid(Vec3::new(fx(10.0), fx(0.5), fx(20.0))),
                )
                .unwrap();
        });
        sim.settle(1, brake_held());
        let mut peak: f64 = 0.0;
        let mut before = sim.velocity();
        for _ in 0..8 * HZ {
            let v = sim.forward_speed();
            sim.step(cruise(v, 3.0, 0.0));
            let after = sim.velocity();
            let z = sim.position().z.to_f64();
            if (5.0..12.0).contains(&z) {
                peak = peak.max(((after - before).y.to_f64() * f64::from(HZ)).abs());
            }
            before = after;
        }
        let z = sim.position().z.to_f64();
        let y = sim.position().y.to_f64();
        eprintln!(
            "{mode:?} wheels over a 9 cm step at 3 m/s: reached z {z:.1} m, height {y:.3} m, peak vertical accel crossing it {peak:.1} m/s²"
        );
        assert!(z > 12.0, "stuck at {z}");
        assert!(sim.up().y.to_f64() > 0.95);
    }
}

#[test]
fn manual_gearbox_and_rev_limiter() {
    let mut desc = VehicleDesc::car();
    desc.gearbox.mode = ShiftMode::Manual;
    let mut sim = Sim::new(&desc, 0.0, false);
    // Neutral, full throttle: the limiter holds the engine.
    let mut peak: f64 = 0.0;
    let mut limited = false;
    for _ in 0..2 * HZ {
        sim.step(full_throttle());
        peak = peak.max(sim.telemetry().rpm.to_f64());
        limited |= sim.telemetry().limiter;
    }
    eprintln!("neutral, full throttle: peak {peak:.0} rpm, limiter seen {limited}");
    assert!(limited && peak < 7100.0, "peak {peak}");
    // First gear, then shift up by hand at 6500 rpm.
    sim.step(DriverInput {
        shift: ShiftRequest::Gear(1),
        ..DriverInput::default()
    });
    sim.settle(1, DriverInput::default());
    let mut shifts = Vec::new();
    for tick in 0..14 * HZ {
        let t = sim.telemetry();
        let shift = if t.rpm.to_f64() > 6500.0 && !t.shifting && t.gear < 6 {
            shifts.push((tick, t.gear + 1));
            ShiftRequest::Up
        } else {
            ShiftRequest::None
        };
        sim.step(DriverInput {
            throttle: Fixed::ONE,
            shift,
            ..DriverInput::default()
        });
    }
    eprintln!(
        "manual: shifts {shifts:?}, {:.1} m/s after 14 s in gear {}",
        sim.forward_speed(),
        sim.telemetry().gear
    );
    assert!(shifts.len() >= 3);
    assert!(sim.forward_speed() > 35.0);
}

#[test]
fn reverse_and_coast_to_rest() {
    let desc = VehicleDesc::car();
    let mut sim = Sim::new(&desc, 0.0, false);
    sim.settle(1, brake_held());
    sim.step(DriverInput {
        shift: ShiftRequest::Gear(-1),
        ..DriverInput::default()
    });
    sim.settle(2, full_throttle());
    let backwards = sim.forward_speed();
    // Let go: engine braking and rolling resistance slow it; braked to rest and released, it
    // stays.
    sim.settle(5, DriverInput::default());
    let coasting = sim.forward_speed();
    while sim.forward_speed() < -0.05 {
        sim.step(brake_held());
    }
    sim.settle(3, DriverInput::default());
    let rest = sim.position();
    sim.settle(5, DriverInput::default());
    let creep = len(sim.position() - rest);
    eprintln!(
        "reverse: {backwards:.1} m/s after 2 s, {coasting:.1} m/s after 5 s coasting; stopped and released, moved {:.3} mm in 5 s",
        creep * 1000.0
    );
    assert!(backwards < -3.0);
    assert!(
        coasting > backwards + 0.5,
        "coasting did not slow: {coasting}"
    );
    assert!(creep < 0.001);
}

#[test]
fn all_wheel_drive_and_traction_control_on_low_grip() {
    let grip = 0.4;
    let run = |desc: &VehicleDesc| {
        let mut sim = Sim::with_ground(desc, |w, v| split_ground(w, v, grip, grip));
        sim.settle(1, brake_held());
        let mut ticks = 0;
        let mut slip: f64 = 0.0;
        while sim.forward_speed() < 60.0 / 3.6 && ticks < 30 * HZ {
            sim.step(full_throttle());
            ticks += 1;
            slip = slip.max(sim.telemetry().wheels[2].slip_ratio.to_f64());
        }
        (f64::from(ticks) / f64::from(HZ), slip)
    };
    let rwd = VehicleDesc::car();
    let mut tcs = VehicleDesc::car();
    tcs.traction_control = Some(TractionControlDesc::default());
    let mut awd = VehicleDesc::car();
    awd.axles[0].drive_share = fx(0.4);
    awd.axles[1].drive_share = fx(0.6);
    awd.center_differential = DifferentialKind::LimitedSlip(LimitedSlip {
        preload: fx(50.0),
        power_locking: fx(0.4),
        coast_locking: fx(0.2),
        viscous: fx(5.0),
    });
    let (t_rwd, s_rwd) = run(&rwd);
    let (t_tcs, s_tcs) = run(&tcs);
    let (t_awd, s_awd) = run(&awd);
    eprintln!(
        "0-60 km/h on friction {grip}: rear drive {t_rwd:.2} s (peak rear slip {s_rwd:.2}), with traction control {t_tcs:.2} s (slip {s_tcs:.2}), all-wheel drive 40/60 {t_awd:.2} s (slip {s_awd:.2})"
    );
    assert!(t_awd < t_rwd * 0.85, "awd {t_awd} rwd {t_rwd}");
    assert!(s_tcs < s_rwd, "traction control slip {s_tcs} vs {s_rwd}");
}

#[test]
fn drag_limits_top_speed_and_downforce_adds_load() {
    let mut desc = VehicleDesc::car();
    desc.aero.lift_area = fx(-1.0);
    let mut sim = Sim::new(&desc, 0.0, false);
    sim.settle(1, brake_held());
    sim.settle(60, full_throttle());
    let top = sim.forward_speed();
    let load: f64 = sim.telemetry().wheels.iter().map(|w| w.load.to_f64()).sum();
    let downforce = 0.5 * 1.225 * 1.0 * top * top;
    eprintln!(
        "top speed {:.0} km/h in gear {}, wheel loads {load:.0} N against weight {:.0} N + downforce {downforce:.0} N",
        top * 3.6,
        sim.telemetry().gear,
        1400.0 * 9.81
    );
    assert!(
        (150.0..330.0).contains(&(top * 3.6)),
        "top speed {}",
        top * 3.6
    );
    assert!((load - (1400.0 * 9.81 + downforce)).abs() < 0.05 * load);
}

#[test]
fn wheels_push_back_on_a_moving_floor() {
    // A 3-tonne slab on frictionless ice: driving off along it pushes it the other way and
    // the horizontal momentum of car and slab stays near zero.
    let desc = VehicleDesc::car();
    let mut slab = renew_rigid::BodyHandle::INVALID;
    let mut sim = Sim::with_ground(&desc, |world, _| {
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(ground, &ColliderDesc::plane().with_friction(Fixed::ZERO))
            .unwrap();
        slab = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
            Fixed::ZERO,
            fx(-0.25),
            Fixed::ZERO,
        )));
        world
            .create_collider(
                slab,
                &ColliderDesc::cuboid(Vec3::new(fx(4.0), fx(0.25), fx(30.0)))
                    .with_mass(fx(3000.0))
                    .with_friction(Fixed::ZERO),
            )
            .unwrap();
    });
    // Lift the car onto the slab's top face (y = 0 at the slab top).
    sim.settle(1, brake_held());
    let momentum = |sim: &Sim| {
        let car = sim.chassis();
        let s = sim.world.body(slab).unwrap();
        (car.linear_velocity() * car.mass() + s.linear_velocity() * s.mass())
            .z
            .to_f64()
    };
    let before = momentum(&sim);
    sim.settle(2, full_throttle());
    let after = momentum(&sim);
    let car_v = sim.forward_speed();
    let slab_v = sim.world.body(slab).unwrap().linear_velocity().z.to_f64();
    eprintln!(
        "moving floor: car {car_v:.2} m/s, slab {slab_v:.2} m/s, horizontal momentum {before:.1} -> {after:.1} kg·m/s"
    );
    assert!(car_v > 3.0 && slab_v < -1.0);
    assert!((after - before).abs() < 0.05 * 1400.0 * car_v);
}
