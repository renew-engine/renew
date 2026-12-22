//! Regression scenes: each test reproduces one driving fault and pins its fix. Run with
//! `--nocapture` to see the measurements.
#![allow(
    clippy::unwrap_used,
    // Measurements are reported in floating point; the simulation itself runs in fixed point.
    clippy::float_arithmetic,
    clippy::disallowed_methods,
    clippy::print_stderr,
    clippy::similar_names,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{AxisLocks, BodyDesc, BodyHandle, ColliderDesc, World, WorldConfig};
use renew_vehicle::{
    ContactMode, DriverInput, ShiftMode, ShiftRequest, TractionControlDesc, VehicleDesc,
    VehicleHandle, VehicleWorld,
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
    /// The car at `pose` on ground that `build` makes.
    fn new(
        desc: &VehicleDesc,
        allow_sleep: bool,
        pose: Transform3,
        build: impl FnOnce(&mut World),
    ) -> Self {
        let config = WorldConfig {
            allow_sleep,
            ..WorldConfig::default()
        };
        let mut world = World::new(config);
        build(&mut world);
        let mut vehicles = VehicleWorld::new();
        let car = vehicles.spawn(&mut world, desc, pose).unwrap();
        Self {
            world,
            vehicles,
            car,
        }
    }

    /// The car on a plane tilted `slope_deg` (nose uphill when positive).
    fn slope(desc: &VehicleDesc, slope_deg: f64, allow_sleep: bool) -> Self {
        let tilt = Quat::from_axis_angle(Vec3::X, Angle::from_degrees_fixed(-fx(slope_deg)));
        let start = tilt.rotate(Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO));
        Self::new(desc, allow_sleep, Transform3::new(start, tilt), |w| {
            let g = w.create_body(&BodyDesc::fixed().rotated(tilt));
            w.create_collider(g, &ColliderDesc::plane()).unwrap();
        })
    }

    fn flat(desc: &VehicleDesc) -> Self {
        Self::slope(desc, 0.0, false)
    }

    fn step(&mut self, input: DriverInput) {
        self.vehicles.set_input(self.car, input);
        self.vehicles.update(&mut self.world, dt());
        self.world.step(dt());
    }

    fn settle(&mut self, seconds: f64, input: DriverInput) {
        for _ in 0..(seconds * f64::from(HZ)) as i32 {
            self.step(input);
        }
    }

    fn chassis_handle(&self) -> BodyHandle {
        self.vehicles.vehicle(self.car).unwrap().chassis()
    }

    fn chassis(&self) -> &renew_rigid::Body {
        self.world.body(self.chassis_handle()).unwrap()
    }

    fn position(&self) -> Vec3 {
        self.chassis().position()
    }

    fn velocity(&self) -> Vec3 {
        self.chassis().linear_velocity()
    }

    fn up(&self) -> f64 {
        self.chassis().rotation().rotate(Vec3::Y).y.to_f64()
    }

    fn forward_speed(&self) -> f64 {
        let fwd = self.chassis().rotation().rotate(Vec3::Z);
        self.velocity().dot(fwd).to_f64()
    }

    fn telemetry(&self) -> &renew_vehicle::Telemetry {
        self.vehicles.vehicle(self.car).unwrap().telemetry()
    }

    fn rear_slip(&self) -> (f64, f64) {
        let t = self.telemetry();
        let a = t.wheels[2].slip_ratio.to_f64();
        let b = t.wheels[3].slip_ratio.to_f64();
        (a.min(b), a.max(b))
    }

    fn accelerate_to(&mut self, speed: f64) {
        let mut guard = 0;
        while self.forward_speed() < speed && guard < 40 * HZ {
            self.step(pedals(1.0, 0.0));
            guard += 1;
        }
    }
}

fn pedals(throttle: f64, brake: f64) -> DriverInput {
    DriverInput {
        throttle: fx(throttle),
        brake: fx(brake),
        ..DriverInput::default()
    }
}

fn shift(gear: i8) -> DriverInput {
    DriverInput {
        shift: ShiftRequest::Gear(gear),
        ..DriverInput::default()
    }
}

fn cruise(speed: f64, target: f64, steer: f64) -> DriverInput {
    let error = target - speed;
    DriverInput {
        throttle: fx((error * 0.6).clamp(0.0, 1.0)),
        brake: fx((-error * 0.3).clamp(0.0, 1.0)),
        steer: fx(steer),
        ..DriverInput::default()
    }
}

fn mean_sd(values: &[f64]) -> (f64, f64) {
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
    (mean, var.sqrt())
}

/// M1: shape-cast wheels next to a wall keep the ground.
#[test]
fn m1_wall_rub_keeps_shape_cast_wheels_grounded() {
    for (mode, gap) in [(ContactMode::Sphere, 0.05), (ContactMode::Cylinder, 0.02)] {
        let mut desc = VehicleDesc::car();
        for w in &mut desc.wheels {
            w.contact = mode;
        }
        let mut sim = Sim::new(
            &desc,
            false,
            Transform3::from_translation(Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO)),
            |w| {
                let g = w.create_body(&BodyDesc::fixed());
                w.create_collider(g, &ColliderDesc::plane()).unwrap();
                // The wall's face is `gap` metres right of the body's side (x = -0.85).
                let wall = w.create_body(&BodyDesc::fixed().at(Vec3::new(
                    fx(-(0.85 + gap + 0.1)),
                    Fixed::ONE,
                    fx(40.0),
                )));
                w.create_collider(
                    wall,
                    &ColliderDesc::cuboid(Vec3::new(fx(0.1), Fixed::ONE, fx(60.0))),
                )
                .unwrap();
            },
        );
        sim.settle(0.5, pedals(0.0, 1.0));
        let mut fewest = 4;
        let mut lowest_up: f64 = 1.0;
        for _ in 0..4 * HZ {
            let v = sim.forward_speed();
            sim.step(cruise(v, 5.0, 0.0));
            fewest = fewest.min(sim.telemetry().grounded_wheels);
            lowest_up = lowest_up.min(sim.up());
        }
        let z = sim.position().z.to_f64();
        eprintln!(
            "M1 {mode:?}, wall {gap} m from the body: fewest grounded {fewest}, worst up.y {lowest_up:.3}, travelled {z:.1} m"
        );
        assert_eq!(fewest, 4, "{mode:?} lost wheels against the wall");
        assert!(lowest_up > 0.98, "{mode:?} rolled: up.y {lowest_up}");
        assert!(z > 15.0, "{mode:?} stopped at {z}");
    }
}

/// M2: full-throttle upshifts do not spin the driven tyres.
#[test]
fn m2_upshifts_do_not_spin_the_driven_tyres() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.settle(1.0, pedals(0.0, 1.0));
    let mut worst: f64 = 0.0;
    let mut ticks = 0;
    while sim.forward_speed() < 100.0 / 3.6 && ticks < 20 * HZ {
        sim.step(pedals(1.0, 0.0));
        ticks += 1;
        if sim.telemetry().gear >= 2 {
            worst = worst.max(sim.rear_slip().1);
        }
    }
    let time = f64::from(ticks) / f64::from(HZ);
    eprintln!(
        "M2 worst rear slip ratio after the first upshift {worst:.3}; 0-100 km/h in {time:.2} s"
    );
    assert!(worst < 0.15, "upshift wheelspin {worst}");
}

/// M3: rolling downhill in Drive couples the engine, and the throttle then drives.
#[test]
fn m3_rolling_downhill_in_drive() {
    let desc = VehicleDesc::car();
    let mut neutral = Sim::slope(&desc, -15.0, false);
    neutral.step(shift(0));
    neutral.settle(8.0, DriverInput::default());
    let mut sim = Sim::slope(&desc, -15.0, false);
    sim.settle(8.0, DriverInput::default());
    let t = sim.telemetry();
    let (speed, clutch, gear) = (sim.forward_speed(), t.clutch.to_f64(), t.gear);
    let mut worst_slip: f64 = 0.0;
    let mut worst_decel: f64 = 0.0;
    let mut before = sim.forward_speed();
    for _ in 0..2 * HZ {
        sim.step(pedals(0.3, 0.0));
        worst_slip = worst_slip.min(sim.rear_slip().0);
        let now = sim.forward_speed();
        worst_decel = worst_decel.min((now - before) * f64::from(HZ));
        before = now;
    }
    eprintln!(
        "M3 downhill 15 deg after 8 s: drive {speed:.1} m/s (clutch {clutch:.2}, gear {gear}), neutral {:.1} m/s; then 30% throttle: worst rear slip {worst_slip:.2}, worst accel {worst_decel:.2} m/s²",
        neutral.forward_speed()
    );
    assert!(clutch > 0.9, "clutch open while rolling: {clutch}");
    assert!(speed < neutral.forward_speed() - 1.0, "no engine braking");
    assert!(worst_slip > -0.1, "throttle locked the rear: {worst_slip}");
    assert!(worst_decel > -1.0, "throttle braked the car: {worst_decel}");
}

/// M3: selecting Drive from a coast in neutral does not lock the driven wheels.
#[test]
fn m3_neutral_to_drive_at_speed() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.accelerate_to(24.0);
    sim.step(shift(0));
    sim.settle(1.0, DriverInput::default());
    sim.step(DriverInput {
        throttle: Fixed::HALF,
        shift: ShiftRequest::Gear(1),
        ..DriverInput::default()
    });
    let mut worst_slip: f64 = 0.0;
    let mut worst_decel: f64 = 0.0;
    let mut before = sim.forward_speed();
    for _ in 0..2 * HZ {
        sim.step(pedals(0.5, 0.0));
        worst_slip = worst_slip.min(sim.rear_slip().0);
        let now = sim.forward_speed();
        worst_decel = worst_decel.min((now - before) * f64::from(HZ));
        before = now;
    }
    eprintln!(
        "M3 neutral to drive at 24 m/s: worst rear slip {worst_slip:.2}, worst accel {worst_decel:.2} m/s², gear {}",
        sim.telemetry().gear
    );
    assert!(worst_slip > -0.15, "{worst_slip}");
    assert!(worst_decel > -1.5, "{worst_decel}");
}

/// M3: a car given speed by the game (teleport, respawn) does not stay held in first gear.
#[test]
fn m3_set_moving_upshifts_without_locking() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.settle(1.0, pedals(0.0, 1.0));
    let chassis = sim.chassis_handle();
    sim.world
        .set_linear_velocity(chassis, Vec3::new(Fixed::ZERO, Fixed::ZERO, fx(40.0)));
    let mut worst_slip: f64 = 0.0;
    for tick in 0..2 * HZ {
        sim.step(pedals(0.3, 0.0));
        if tick > HZ / 4 {
            worst_slip = worst_slip.min(sim.rear_slip().0);
        }
    }
    let gear = sim.telemetry().gear;
    eprintln!(
        "M3 set to 40 m/s: gear after 2 s {gear}, worst rear slip after 0.25 s {worst_slip:.2}"
    );
    assert!(gear >= 4, "still in gear {gear}");
    assert!(worst_slip > -0.2, "{worst_slip}");
}

/// M4: a hard landing does not throw the car back into the air.
#[test]
fn m4_hard_landing_does_not_bounce() {
    for height in [5.0, 15.0] {
        let mut sim = Sim::new(
            &VehicleDesc::car(),
            false,
            Transform3::from_translation(Vec3::new(Fixed::ZERO, fx(0.62 + height), Fixed::ZERO)),
            |w| {
                let g = w.create_body(&BodyDesc::fixed());
                w.create_collider(g, &ColliderDesc::plane()).unwrap();
            },
        );
        let mut impact: f64 = 0.0;
        let mut rebound: f64 = 0.0;
        let mut landed = false;
        for _ in 0..4 * HZ {
            sim.step(pedals(0.0, 1.0));
            let vy = sim.velocity().y.to_f64();
            if landed {
                rebound = rebound.max(vy);
            } else {
                impact = impact.min(vy);
                landed = sim.telemetry().grounded_wheels > 0;
            }
        }
        eprintln!(
            "M4 drop {height} m: impact {:.1} m/s, rebound {rebound:.2} m/s",
            -impact
        );
        assert!(rebound < 2.0, "bounced at {rebound} m/s from {height} m");
    }
}

/// M5: a parked car follows the platform it stands on, and notices its static ground move.
#[test]
fn m5_parked_car_follows_its_support() {
    let mut platform = BodyHandle::INVALID;
    let mut sim = Sim::new(
        &VehicleDesc::car(),
        true,
        Transform3::from_translation(Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO)),
        |w| {
            platform = w.create_body(&BodyDesc::kinematic().at(Vec3::new(
                Fixed::ZERO,
                fx(-0.25),
                Fixed::ZERO,
            )));
            w.create_collider(
                platform,
                &ColliderDesc::cuboid(Vec3::new(fx(8.0), fx(0.25), fx(8.0))),
            )
            .unwrap();
        },
    );
    let hold = DriverInput {
        handbrake: Fixed::ONE,
        ..DriverInput::default()
    };
    sim.settle(3.0, hold);
    let start = sim.position();
    for tick in 1..=2 * HZ {
        let x = 4.0 * f64::from(tick) / f64::from(2 * HZ);
        sim.world.set_kinematic_target(
            platform,
            Transform3::from_translation(Vec3::new(fx(x), fx(-0.25), Fixed::ZERO)),
        );
        sim.step(hold);
    }
    sim.settle(1.0, hold);
    let moved = (sim.position().x - start.x).to_f64();
    eprintln!(
        "M5 platform moved 4 m: car moved {moved:.2} m, grounded {}",
        sim.telemetry().grounded_wheels
    );
    assert!(moved > 3.5, "car left behind: {moved}");
    assert_eq!(sim.telemetry().grounded_wheels, 4);

    // Static ground teleported away under a parked car.
    let mut ground = BodyHandle::INVALID;
    let mut sim = Sim::new(
        &VehicleDesc::car(),
        true,
        Transform3::from_translation(Vec3::new(Fixed::ZERO, fx(0.62), Fixed::ZERO)),
        |w| {
            ground = w.create_body(&BodyDesc::fixed().at(Vec3::new(
                Fixed::ZERO,
                fx(-0.25),
                Fixed::ZERO,
            )));
            w.create_collider(
                ground,
                &ColliderDesc::cuboid(Vec3::new(fx(8.0), fx(0.25), fx(8.0))),
            )
            .unwrap();
        },
    );
    sim.settle(3.0, hold);
    let before = sim.position().y.to_f64();
    sim.world
        .set_position(ground, Vec3::new(Fixed::ZERO, fx(-1.25), Fixed::ZERO));
    sim.settle(2.0, hold);
    let after = sim.position().y.to_f64();
    eprintln!("M5 static ground lowered 1 m: car height {before:.2} -> {after:.2}");
    assert!(before - after > 0.8, "car hovering at {after}");
}

/// M6: a car at rest that is not on its wheels lets its body sleep.
#[test]
fn m6_flipped_car_sleeps() {
    let flipped = Quat::from_axis_angle(Vec3::Z, Angle::HALF);
    let mut sim = Sim::new(
        &VehicleDesc::car(),
        true,
        Transform3::new(Vec3::new(Fixed::ZERO, fx(0.4), Fixed::ZERO), flipped),
        |w| {
            let g = w.create_body(&BodyDesc::fixed());
            w.create_collider(g, &ColliderDesc::plane()).unwrap();
        },
    );
    let mut asleep_at = None;
    for tick in 0..6 * HZ {
        sim.step(DriverInput::default());
        if asleep_at.is_none() && sim.chassis().is_sleeping() {
            asleep_at = Some(tick);
        }
    }
    eprintln!("M6 upside-down car asleep after {asleep_at:?} ticks");
    assert!(asleep_at.is_some(), "flipped car never slept");
}

/// M7: roll and pitch locked on the chassis (an arcade anti-flip setup): below the grip limit
/// it corners like the free chassis, and at the limit its tyre forces stay smooth from tick to
/// tick (no solver chatter). Past the limit a chassis with no roll has no lateral load
/// transfer, so its balance is neutral rather than understeering; that is the setup, not a
/// solver fault.
#[test]
fn m7_axis_locked_chassis_corners_steadily() {
    let run = |locked: bool, steer: f64| {
        let mut sim = Sim::flat(&VehicleDesc::car());
        if locked {
            let chassis = sim.chassis_handle();
            sim.world
                .set_locks(chassis, AxisLocks::ANG_X.union(AxisLocks::ANG_Z));
        }
        sim.settle(0.5, pedals(0.0, 1.0));
        sim.accelerate_to(20.0);
        let mut yaw = Vec::new();
        let mut swing: f64 = 0.0;
        let mut last: Option<f64> = None;
        for tick in 0..4 * HZ {
            let v = sim.forward_speed();
            sim.step(cruise(v, 20.0, steer));
            let f = sim.telemetry().wheels[0].lateral_force.to_f64();
            // Past the steering onset and before a limit slide develops.
            if let Some(prev) = last
                && (HZ / 4..2 * HZ).contains(&tick)
            {
                swing = swing.max((f - prev).abs());
            }
            last = Some(f);
            if tick >= 2 * HZ {
                yaw.push(sim.chassis().angular_velocity().y.to_f64());
            }
        }
        let (mean, sd) = mean_sd(&yaw);
        (mean, sd, swing)
    };
    let free = run(false, 0.1);
    let locked = run(true, 0.1);
    let limit = run(true, 0.3);
    eprintln!(
        "M7 steer 0.1: free yaw {:.3} (sd {:.3}), locked {:.3} (sd {:.3}); locked at steer 0.3: largest tick-to-tick front-left lateral force change {:.0} N",
        free.0, free.1, locked.0, locked.1, limit.2
    );
    assert!(locked.1 < 0.02, "locked yaw sd {}", locked.1);
    assert!(
        (locked.0 - free.0).abs() < 0.05,
        "locked {} free {}",
        locked.0,
        free.0
    );
    assert!(limit.2 < 600.0, "lateral force swings by {} N", limit.2);
}

/// M8: bad numbers in a description are refused instead of panicking or exploding.
#[test]
fn m8_invalid_descriptions_are_refused() {
    type Edit = Box<dyn Fn(&mut VehicleDesc)>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "negative clutch torque",
            Box::new(|d| d.clutch.max_torque = fx(-100.0)),
        ),
        (
            "negative inertia",
            Box::new(|d| d.chassis.inertia = Some(Vec3::splat(fx(-1.0)))),
        ),
        (
            "zero inertia",
            Box::new(|d| d.chassis.inertia = Some(Vec3::ZERO)),
        ),
        (
            "tiny engine inertia",
            Box::new(|d| d.engine.inertia = Fixed::EPSILON),
        ),
        (
            "tiny wheel inertia",
            Box::new(|d| d.wheels[0].inertia = Fixed::EPSILON),
        ),
        (
            "huge solver iterations",
            Box::new(|d| d.solver_iterations = u32::MAX),
        ),
        (
            "zero solver iterations",
            Box::new(|d| d.solver_iterations = 0),
        ),
    ];
    for (name, edit) in cases {
        let mut desc = VehicleDesc::car();
        edit(&mut desc);
        let mut world = World::new(WorldConfig::default());
        let mut vehicles = VehicleWorld::new();
        let result = vehicles.spawn(&mut world, &desc, Transform3::IDENTITY);
        eprintln!("M8 {name}: {result:?}");
        assert!(result.is_err(), "{name} accepted");
    }
}

/// M9: anti-lock brakes and traction control also work backwards.
#[test]
fn m9_abs_works_in_reverse() {
    let stop = |reverse: bool, abs: bool| {
        let mut desc = VehicleDesc::car();
        if !abs {
            desc.abs = None;
        }
        let mut sim = Sim::flat(&desc);
        sim.settle(0.5, pedals(0.0, 1.0));
        if reverse {
            sim.step(shift(-1));
        }
        let mut guard = 0;
        while sim.forward_speed().abs() < 12.0 && guard < 20 * HZ {
            sim.step(pedals(1.0, 0.0));
            guard += 1;
        }
        let start = sim.position();
        let v0 = sim.forward_speed().abs();
        let mut worst: f64 = 0.0;
        let mut ticks = 0;
        while sim.forward_speed().abs() > 0.05 {
            sim.step(pedals(0.0, 1.0));
            ticks += 1;
            // Front wheels, once the system has had a quarter second to act, above 3 m/s.
            if ticks > HZ / 4 && sim.forward_speed().abs() > 3.0 {
                for w in &sim.telemetry().wheels[..2] {
                    worst = worst.max(w.slip_ratio.to_f64().abs());
                }
            }
        }
        (
            (sim.position() - start).length().to_f64() * (12.0 / v0).powi(2),
            worst,
        )
    };
    let (forward, slip_f) = stop(false, true);
    let (backward, slip_b) = stop(true, true);
    let (locked, slip_l) = stop(true, false);
    eprintln!(
        "M9 12-0 m/s: forwards with ABS {forward:.1} m (worst front |slip| {slip_f:.2}), backwards with ABS {backward:.1} m (worst front |slip| {slip_b:.2}), backwards without ABS {locked:.1} m (worst front |slip| {slip_l:.2})"
    );
    // Backwards, front-biased brakes meet a load transferred to the rear, so the stop is
    // longer than forwards whatever the assist; what the assist must do is keep the front
    // wheels turning (steerable) and stop no later than without it.
    assert!(slip_b < 0.3, "front wheels locked in reverse: {slip_b}");
    assert!(
        backward <= locked * 1.02,
        "with ABS {backward} vs without {locked}"
    );

    // Traction control cuts torque for wheelspin backwards too.
    let mut desc = VehicleDesc::car();
    desc.traction_control = Some(TractionControlDesc::default());
    desc.engine
        .torque_curve
        .iter_mut()
        .for_each(|p| p.1 *= Fixed::from_int(3));
    desc.clutch.max_torque = fx(2000.0);
    let mut sim = Sim::flat(&desc);
    sim.settle(0.5, pedals(0.0, 1.0));
    sim.step(shift(-1));
    let mut seen = false;
    for _ in 0..2 * HZ {
        sim.step(pedals(1.0, 0.0));
        seen |= sim.telemetry().tcs_active;
    }
    eprintln!("M9 traction control active in reverse: {seen}");
    assert!(seen);
}

/// M11: reverse is not engaged while the car rolls forward at speed.
#[test]
fn m11_reverse_waits_for_a_stop() {
    for mode in [ShiftMode::Automatic, ShiftMode::Manual] {
        let mut desc = VehicleDesc::car();
        desc.gearbox.mode = mode;
        let mut sim = Sim::flat(&desc);
        sim.settle(0.5, pedals(0.0, 1.0));
        if mode == ShiftMode::Manual {
            sim.step(shift(1));
            sim.settle(0.5, DriverInput::default());
        }
        sim.accelerate_to(20.0);
        sim.step(shift(-1));
        let mut worst: f64 = 0.0;
        let mut gears = Vec::new();
        for _ in 0..2 * HZ {
            sim.step(pedals(1.0, 0.0));
            worst = worst
                .max(sim.rear_slip().1.abs())
                .max(sim.rear_slip().0.abs());
            gears.push(sim.telemetry().gear);
        }
        eprintln!(
            "M11 {mode:?}: Gear(-1) at 20 m/s gave gears {:?}..{:?}, worst rear |slip| {worst:.2}",
            gears.first(),
            gears.last()
        );
        assert!(
            gears.iter().all(|&g| g >= 0),
            "{mode:?} engaged reverse at speed"
        );
    }
}

/// m1: skid telemetry stays within 0..=1.
#[test]
fn m1_skid_stays_in_unit_range() {
    let mut desc = VehicleDesc::car();
    desc.abs = None;
    let mut sim = Sim::flat(&desc);
    sim.accelerate_to(25.0);
    let (mut low, mut high) = (f64::MAX, f64::MIN);
    for tick in 0..3 * HZ {
        let input = if tick < HZ {
            cruise(sim.forward_speed(), 25.0, 0.0)
        } else {
            pedals(0.0, 1.0)
        };
        sim.step(input);
        for w in &sim.telemetry().wheels {
            low = low.min(w.skid.to_f64());
            high = high.max(w.skid.to_f64());
        }
    }
    eprintln!("m1 skid range {low:.3}..{high:.3}");
    assert!(low >= 0.0 && high <= 1.0);
}

/// m3: the drive force at a steady cruise does not flicker from tick to tick.
#[test]
fn m3_cruise_drive_force_is_steady() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.accelerate_to(25.0);
    for _ in 0..4 * HZ {
        let v = sim.forward_speed();
        sim.step(cruise(v, 25.0, 0.0));
    }
    let throttle = sim.vehicles.vehicle(sim.car).unwrap().input().throttle;
    let mut forces = Vec::new();
    let mut slips = Vec::new();
    for tick in 0..2 * HZ {
        sim.step(DriverInput {
            throttle,
            ..DriverInput::default()
        });
        if tick >= HZ {
            let w = &sim.telemetry().wheels[2];
            forces.push(w.longitudinal_force.to_f64());
            slips.push(w.slip_ratio.to_f64());
        }
    }
    let (mean, sd) = mean_sd(&forces);
    let (slip_mean, slip_sd) = mean_sd(&slips);
    eprintln!(
        "m3 cruise rear-left drive force {mean:.0} N sd {sd:.1} N; slip {slip_mean:.4} sd {slip_sd:.4}"
    );
    assert!(sd < 25.0, "force sd {sd}");
}

/// m9: in gear with the clutch released and the brakes on, the engine keeps turning.
#[test]
fn m9_engine_does_not_drop_to_zero_in_gear() {
    let mut desc = VehicleDesc::car();
    desc.gearbox.mode = ShiftMode::Manual;
    desc.clutch.automatic = false;
    let mut sim = Sim::flat(&desc);
    sim.settle(0.5, pedals(0.0, 1.0));
    sim.step(DriverInput {
        brake: Fixed::ONE,
        shift: ShiftRequest::Gear(1),
        ..DriverInput::default()
    });
    let mut lowest = f64::MAX;
    for tick in 0..3 * HZ {
        sim.step(pedals(0.0, 1.0));
        if tick > HZ / 2 {
            lowest = lowest.min(sim.telemetry().rpm.to_f64());
        }
    }
    eprintln!("m9 lowest rpm in gear against the brakes: {lowest:.0}");
    assert!(lowest > 300.0, "engine dragged to {lowest} rpm");
}

/// m2: a game force applied before the vehicle update to a parked car meets the suspension.
#[test]
fn m2_push_before_update_meets_the_suspension() {
    let mut sim = Sim::slope(&VehicleDesc::car(), 0.0, true);
    let hold = DriverInput {
        handbrake: Fixed::ONE,
        ..DriverInput::default()
    };
    sim.settle(3.0, hold);
    assert!(sim.chassis().is_sleeping());
    let chassis = sim.chassis_handle();
    sim.world
        .apply_force(chassis, Vec3::new(fx(10.0), Fixed::ZERO, Fixed::ZERO));
    sim.step(hold);
    let vy = sim.velocity().y.to_f64();
    eprintln!("m2 push before update: vertical speed after the step {vy:.4} m/s");
    assert!(vy.abs() < 0.02, "{vy}");
}

/// M10: the description can be changed at run time, keeping the vehicle's state.
#[test]
fn m10_runtime_tuning() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.accelerate_to(20.0);
    let rpm_before = sim.telemetry().rpm.to_f64();
    // Turn anti-lock off from a menu, and make the front brakes far stronger.
    let mut desc = VehicleDesc::car();
    desc.abs = None;
    desc.set_brakes(fx(12_000.0), fx(0.8), fx(1500.0));
    let vehicle = sim.vehicles.vehicle_mut(sim.car).unwrap();
    assert!(vehicle.set_desc(&desc).is_ok());
    assert_eq!(vehicle.desc().abs, None);
    assert_eq!(vehicle.rpm().to_f64(), rpm_before);
    // A bad description is refused and changes nothing.
    let mut bad = desc.clone();
    bad.clutch.max_torque = fx(-1.0);
    assert!(vehicle.set_desc(&bad).is_err());
    assert_eq!(vehicle.desc().clutch.max_torque, desc.clutch.max_torque);
    let mut worst: f64 = 0.0;
    for _ in 0..HZ / 2 {
        sim.step(pedals(0.0, 1.0));
        worst = worst.max(-sim.telemetry().wheels[0].slip_ratio.to_f64());
    }
    eprintln!("M10 after switching ABS off at run time: front slip reached {worst:.2}");
    assert!(worst > 0.5, "front wheels did not lock without ABS");
}

/// m5: the digest tells differently tuned vehicles apart from the first tick.
#[test]
fn m5_digest_covers_the_description() {
    let a = Sim::flat(&VehicleDesc::car());
    let mut grippy = VehicleDesc::car();
    grippy.wheels[0].tyre.friction = fx(1.2);
    let b = Sim::flat(&grippy);
    assert_ne!(a.vehicles.digest(), b.vehicles.digest());
    assert_eq!(
        a.vehicles.digest(),
        Sim::flat(&VehicleDesc::car()).vehicles.digest()
    );
}

/// m7: a chassis given speed can have its wheels and drivetrain brought to match it.
#[test]
fn m7_match_speed_starts_a_vehicle_moving() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.settle(1.0, pedals(0.0, 1.0));
    let chassis = sim.chassis_handle();
    sim.world
        .set_linear_velocity(chassis, Vec3::new(Fixed::ZERO, Fixed::ZERO, fx(30.0)));
    let vehicle = sim.vehicles.vehicle_mut(sim.car).unwrap();
    assert!(vehicle.match_speed(&sim.world));
    let gear = vehicle.gear();
    let mut worst: f64 = 0.0;
    for _ in 0..HZ / 2 {
        sim.step(pedals(0.3, 0.0));
        worst = worst
            .max(sim.rear_slip().0.abs())
            .max(sim.rear_slip().1.abs());
    }
    eprintln!(
        "m7 matched at 30 m/s: gear {gear}, rpm {:.0}, worst rear |slip| {worst:.3}",
        sim.telemetry().rpm.to_f64()
    );
    assert!(gear >= 3);
    assert!(worst < 0.05, "{worst}");
}

/// m8: park holds on a slope where drive rolls away.
#[test]
fn m8_park_holds_on_a_slope() {
    let mut rolled = Vec::new();
    for park in [false, true] {
        let mut sim = Sim::slope(&VehicleDesc::car(), -5.0, false);
        sim.settle(0.5, pedals(0.0, 1.0));
        if park {
            sim.step(DriverInput {
                brake: Fixed::ONE,
                shift: ShiftRequest::Park,
                ..DriverInput::default()
            });
        }
        let start = sim.position();
        sim.settle(5.0, DriverInput::default());
        rolled.push((sim.position() - start).length().to_f64());
        if park {
            assert!(sim.telemetry().parked);
        }
    }
    eprintln!(
        "m8 5 degree slope, 5 s: drive rolled {:.2} m, park {:.3} m",
        rolled[0], rolled[1]
    );
    assert!(rolled[0] > 1.0);
    assert!(rolled[1] < 0.01, "park let it roll {}", rolled[1]);
}

/// m8: kickdown, a hand shift in an automatic, and per-gear shift speeds.
#[test]
fn m8_kickdown_and_manual_override() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.accelerate_to(20.0);
    for _ in 0..2 * HZ {
        let v = sim.forward_speed();
        sim.step(cruise(v, 20.0, 0.0).with_throttle_cap(0.25));
    }
    let cruising = sim.telemetry().gear;
    sim.settle(0.1, pedals(1.0, 0.0));
    let kicked = sim.telemetry().gear;
    eprintln!("m8 cruising at 20 m/s in gear {cruising}; full throttle kicks down to {kicked}");
    assert!(kicked < cruising, "no kickdown from {cruising}");
    // A hand shift up holds the gear the automatic would leave.
    let mut sim = Sim::flat(&VehicleDesc::car());
    sim.settle(0.5, pedals(0.0, 1.0));
    sim.settle(1.0, pedals(1.0, 0.0));
    let before = sim.telemetry().gear;
    sim.step(DriverInput {
        throttle: Fixed::ONE,
        shift: ShiftRequest::Up,
        ..DriverInput::default()
    });
    sim.settle(1.0, pedals(1.0, 0.0));
    let held = sim.telemetry().gear;
    eprintln!("m8 hand shift up from {before}: in gear {held} a second later");
    assert_eq!(held, before + 1);
    // Per-gear up-shift speed for first gear.
    let mut desc = VehicleDesc::car();
    desc.gearbox.shift_points = vec![(fx(4000.0), fx(1000.0))];
    let mut sim = Sim::flat(&desc);
    sim.settle(0.5, pedals(0.0, 1.0));
    let mut peak: f64 = 0.0;
    while sim.telemetry().gear <= 1 {
        sim.step(pedals(1.0, 0.0));
        if sim.telemetry().gear == 1 {
            peak = peak.max(sim.telemetry().rpm.to_f64());
        }
    }
    eprintln!("m8 first gear up-shift at {peak:.0} rpm with a 4000 rpm shift point");
    assert!(peak < 5000.0, "{peak}");
}

/// m8: brake-to-reverse waits for the brake to be held.
#[test]
fn m8_brake_to_reverse_waits() {
    let mut desc = VehicleDesc::car();
    desc.gearbox.brake_reverses = true;
    let mut sim = Sim::flat(&desc);
    sim.settle(0.15, pedals(0.0, 1.0));
    let early = sim.telemetry().gear;
    sim.settle(0.3, pedals(0.0, 1.0));
    let later = sim.telemetry().gear;
    eprintln!("m8 brake held 0.15 s: gear {early}; 0.45 s: gear {later}");
    assert_eq!(early, 1);
    assert_eq!(later, -1);
}

trait Cap {
    fn with_throttle_cap(self, cap: f64) -> Self;
}

impl Cap for DriverInput {
    fn with_throttle_cap(mut self, cap: f64) -> Self {
        self.throttle = self.throttle.min(fx(cap));
        self
    }
}

#[test]
fn detached_vehicles_preserve_the_body_and_invalidate_old_handles() {
    use renew_vehicle::VehicleError;
    let desc = VehicleDesc::car();
    let mut w = World::new(WorldConfig::default());
    let mut fleet = VehicleWorld::new();
    let wall = w.create_body(&BodyDesc::fixed());
    assert_eq!(fleet.attach(&w, wall, &desc), Err(VehicleError::StaleBody));
    let car = fleet.spawn(&mut w, &desc, Transform3::IDENTITY).unwrap();
    let chassis = fleet.vehicle(car).unwrap().chassis();
    assert_eq!(fleet.len(), 1);
    assert_eq!(fleet.iter().next().unwrap().0, car);
    let digest = fleet.digest();
    assert!(fleet.remove(&mut w, car, false));
    assert_ne!(fleet.digest(), digest);
    assert!(fleet.is_empty());
    assert_eq!(fleet.iter().count(), 0);
    assert!(w.body(chassis).is_some());
    let second = fleet.attach(&w, chassis, &desc).unwrap();
    assert_eq!(car.index(), second.index());
    assert_ne!(car.generation(), second.generation());
    assert!(!fleet.remove(&mut w, car, true));
    assert!(!fleet.set_input(car, DriverInput::default()));
    assert!(fleet.remove(&mut w, second, true));
    assert!(w.body(chassis).is_none());
    assert!(fleet.is_empty());
}

#[test]
fn surface_overrides_can_be_replaced_and_cleared() {
    use renew_vehicle::{Surface, SurfaceId};
    let mut w = World::new(WorldConfig::default());
    let body = w.create_body(&BodyDesc::fixed());
    let collider = w.create_collider(body, &ColliderDesc::plane()).unwrap();
    let mut fleet = VehicleWorld::new();
    let id = fleet.add_surface(Surface::default()).unwrap();
    let ice = Surface {
        friction: fx(0.1),
        rolling_resistance: Fixed::ZERO,
    };
    assert!(fleet.set_surface(id, ice));
    assert_eq!(fleet.surface(id), Some(&ice));
    assert!(!fleet.set_surface(SurfaceId(99), ice));
    let before = fleet.digest();
    assert!(fleet.set_collider_surface(collider, id));
    assert_ne!(fleet.digest(), before);
    assert!(!fleet.set_collider_surface(collider, SurfaceId(99)));
    assert_eq!(fleet.collider_surface(collider), id);
    assert!(fleet.set_collider_surface(collider, SurfaceId::DEFAULT));
    assert_eq!(fleet.digest(), before);
}

#[test]
fn validation_identifies_the_axle_and_reports_creation_errors() {
    use renew_vehicle::VehicleError as E;
    let invalid = |mutate: fn(&mut VehicleDesc), err: E, label: &str| {
        let mut d = VehicleDesc::car();
        mutate(&mut d);
        assert_eq!(d.validate(), Err(err));
        assert!(err.to_string().contains(label));
    };
    invalid(|d| d.wheels.clear(), E::NoWheels, "no wheels");
    invalid(
        |d| d.wheels.resize(65, d.wheels[0]),
        E::InvalidWheel(64),
        "wheel 64",
    );
    invalid(
        |d| d.axles.resize(17, d.axles[0]),
        E::InvalidAxle(16),
        "axle 16",
    );
    invalid(|d| d.axles[0].left = 64, E::InvalidAxle(0), "axle 0");
    invalid(
        |d| d.axles[1].left = d.axles[0].left,
        E::InvalidAxle(1),
        "axle 1",
    );
    invalid(
        |d| d.axles[0].brake_torque = -Fixed::ONE,
        E::InvalidAxle(0),
        "axle 0",
    );
    invalid(
        |d| d.axles[1].drive_share = Fixed::TWO,
        E::InvalidAxle(2),
        "axle 2",
    );
    invalid(
        |d| d.engine.torque_curve.clear(),
        E::InvalidEngine,
        "engine",
    );
    invalid(|d| d.gearbox.ratios.clear(), E::InvalidGearbox, "gearbox");
    invalid(
        |d| d.clutch.engage_time = -Fixed::ONE,
        E::InvalidClutch,
        "clutch",
    );
    invalid(|d| d.solver_iterations = 0, E::InvalidSolver, "solver");
    invalid(
        |d| d.chassis.mass = Fixed::ZERO,
        E::InvalidChassis,
        "chassis",
    );
    assert!(E::StaleBody.to_string().contains("dynamic body"));
    let mut w = World::new(WorldConfig::default());
    let mut fleet = VehicleWorld::new();
    let mut d = VehicleDesc::car();
    d.chassis.colliders.clear();
    d.chassis.inertia = None;
    assert_eq!(
        fleet.spawn(&mut w, &d, Transform3::IDENTITY),
        Err(E::InvalidChassis)
    );
    d.chassis.colliders.push(ColliderDesc::plane());
    let err = fleet.spawn(&mut w, &d, Transform3::IDENTITY).unwrap_err();
    assert!(matches!(err, E::Rigid(_)));
    assert!(err.to_string().contains("collider"));
    assert!(fleet.is_empty());
}

#[test]
fn changing_wheel_count_and_resetting_a_manual_gearbox() {
    let mut d = VehicleDesc::car();
    d.gearbox.mode = ShiftMode::Manual;
    let mut sim = Sim::flat(&d);
    let h = sim.chassis_handle();
    let car = sim.vehicles.vehicle_mut(sim.car).unwrap();
    assert_eq!(car.wheel_count(), 4);
    assert!(car.wheel_transform(&sim.world, 4).is_none());
    assert!(car.set_gear(3));
    assert!(!car.set_gear(-2));
    assert!(car.match_speed(&sim.world));
    assert_eq!(car.gear(), 3);
    d.gearbox.ratios.truncate(1);
    d.axles.truncate(1);
    d.wheels.truncate(2);
    d.axles[0].drive_share = Fixed::ZERO;
    d.set_brakes(Fixed::TWO, Fixed::ZERO, Fixed::ONE);
    assert_eq!(d.axles[0].brake_torque, Fixed::ONE);
    car.set_desc(&d).unwrap();
    assert_eq!(car.gear(), 1);
    assert_eq!(car.wheel_count(), 2);
    car.reset();
    assert_eq!(car.gear(), 0);
    let wheel = car.wheel_transform(&sim.world, 0).unwrap();
    let expected = d.wheels[0].attachment - Vec3::Y * d.wheels[0].suspension.max_length;
    assert_eq!(
        wheel.translation,
        sim.world.body(h).unwrap().transform().apply(expected)
    );
    sim.world.remove_body(h);
    assert!(!car.match_speed(&sim.world));
    assert!(car.wheel_transform(&sim.world, 0).is_none());
    let before = sim.vehicles.digest();
    sim.vehicles.update(&mut sim.world, Fixed::ZERO);
    sim.vehicles.update(&mut sim.world, dt());
    assert_eq!(sim.vehicles.digest(), before);
}

#[test]
fn pending_driver_commands_change_the_state_before_the_next_tick() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    let mut states = std::collections::BTreeSet::new();
    for shift in [
        ShiftRequest::Up,
        ShiftRequest::Down,
        ShiftRequest::Park,
        ShiftRequest::Gear(-1),
        ShiftRequest::Gear(1),
        ShiftRequest::None,
    ] {
        assert!(sim.vehicles.set_input(
            sim.car,
            DriverInput {
                shift,
                ..Default::default()
            }
        ));
        assert!(states.insert(sim.vehicles.digest()));
    }
}

#[test]
fn all_wheel_drive_and_unpowered_struts_respect_a_binary_skid_threshold() {
    use renew_vehicle::DifferentialKind;
    for (diff, threshold, expected) in [
        (DifferentialKind::Locked, -Fixed::ONE, Fixed::ONE),
        (DifferentialKind::Open, Fixed::ONE, Fixed::ZERO),
    ] {
        let mut d = VehicleDesc::car();
        d.center_differential = diff;
        d.skid_start = threshold;
        d.skid_full = threshold;
        for axle in &mut d.axles {
            axle.drive_share = Fixed::HALF;
            axle.anti_roll = Fixed::ZERO;
        }
        for wheel in &mut d.wheels {
            let s = &mut wheel.suspension;
            s.stiffness = Fixed::ZERO;
            s.bump_damping = Fixed::ZERO;
            s.rebound_damping = Fixed::ZERO;
            s.bump_stop_stiffness = Fixed::ZERO;
        }
        let mut sim = Sim::flat(&d);
        sim.step(DriverInput::default());
        let wheels = &sim.vehicles.vehicle(sim.car).unwrap().telemetry().wheels;
        assert!(wheels.iter().all(|w| w.skid == expected));
    }
}

#[test]
fn degenerate_curves_have_defined_limits() {
    use renew_vehicle::{MagicFormula, SteeringDesc, SuspensionDesc, TyreDesc};
    let s = SteeringDesc {
        fade_speed: Fixed::ZERO,
        ..Default::default()
    };
    assert_eq!(s.limit_at(fx(200.0)), s.max_angle);
    let mut curve = MagicFormula::default();
    assert_eq!(curve, MagicFormula::longitudinal_default());
    curve.c = Fixed::ONE;
    assert!(curve.peak_slip() > Fixed::ZERO);
    curve.b = Fixed::ZERO;
    assert_eq!(curve.peak_slip(), Fixed::ZERO);
    let tyre = TyreDesc {
        nominal_load: Fixed::ZERO,
        ..Default::default()
    };
    assert_eq!(tyre.load_factor(Fixed::TWO), Fixed::ONE);
    let spring = SuspensionDesc::default();
    assert_eq!(spring.damper_force(Fixed::ONE), spring.bump_damping);
    assert_eq!(spring.force(spring.max_length, -fx(100.0)), Fixed::ZERO);
}

#[test]
fn locked_axes_and_non_dynamic_chassis_ignore_acceleration() {
    let mut sim = Sim::flat(&VehicleDesc::car());
    let h = sim.chassis_handle();
    sim.world.set_locks(h, AxisLocks::ALL_LINEAR);
    sim.step(DriverInput {
        throttle: Fixed::ONE,
        ..Default::default()
    });
    assert_eq!(sim.chassis().linear_velocity(), Vec3::ZERO);
    sim.world.set_body_kind(h, renew_rigid::BodyKind::Static);
    let digest = sim.vehicles.digest();
    sim.vehicles.update(&mut sim.world, dt());
    assert_eq!(digest, sim.vehicles.digest());
}

#[test]
fn shifts_on_a_single_wheel_axle() {
    let mut d = VehicleDesc::car();
    d.axles[0].right = d.axles[0].left;
    d.gearbox.mode = ShiftMode::Manual;
    d.clutch.engage_time = Fixed::ZERO;
    let mut sim = Sim::flat(&d);
    sim.step(DriverInput {
        shift: ShiftRequest::Down,
        ..Default::default()
    });
    assert_eq!(sim.vehicles.vehicle(sim.car).unwrap().gear(), -1);
}
