//! What a vehicle tick costs the heap once the vehicles have reached their working size:
//! nothing.
//!
//! Counted by the engine's own counting allocator, installed for this test binary only. Its
//! counters are process-wide, so the tests here take a lock and run one at a time, and each
//! measured window is retried a few times so that a stray allocation from the test harness itself
//! cannot fail it. Only `VehicleWorld::update` is measured; the rigid-body
//! world's own step is outside the window.
#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

use renew_fixed::{Fixed, Transform3, Vec3};
use renew_memory::{CountingAllocator, counters};
use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};
use renew_vehicle::{ContactMode, DriverInput, ShiftRequest, VehicleDesc, VehicleWorld};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Held by each test: the counters are shared by the whole process.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const HZ: i32 = 64;

/// Four cars with `mode` contact on a ground plane; with `slab`, one of them stands on a loose
/// box so its wheels also sweep against a box and load a moving body.
fn scene(
    mode: ContactMode,
    slab: bool,
) -> (World, VehicleWorld, Vec<renew_vehicle::VehicleHandle>) {
    let mut world = World::new(WorldConfig {
        allow_sleep: false,
        ..WorldConfig::default()
    });
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(ground, &ColliderDesc::plane())
        .unwrap();
    if slab {
        let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
            Fixed::from_int(12),
            Fixed::from_ratio(-1, 4),
            Fixed::ZERO,
        )));
        world
            .create_collider(
                body,
                &ColliderDesc::cuboid(Vec3::new(
                    Fixed::from_int(3),
                    Fixed::from_ratio(1, 4),
                    Fixed::from_int(40),
                ))
                .with_mass(Fixed::from_int(4000)),
            )
            .unwrap();
    }
    let mut desc = VehicleDesc::car();
    desc.traction_control = Some(renew_vehicle::TractionControlDesc::default());
    for w in &mut desc.wheels {
        w.contact = mode;
    }
    let mut vehicles = VehicleWorld::new();
    let cars = (0..4)
        .map(|i| {
            let at = Vec3::new(
                Fixed::from_int(i * 4),
                Fixed::from_ratio(62, 100),
                Fixed::ZERO,
            );
            vehicles
                .spawn(&mut world, &desc, Transform3::from_translation(at))
                .unwrap()
        })
        .collect();
    (world, vehicles, cars)
}

/// Inputs that work every part of the tick: throttle, braking, steering, a shift.
fn input(tick: i32, car: usize) -> DriverInput {
    let phase = (tick + i32::try_from(car).unwrap_or(0) * 17) % (4 * HZ);
    DriverInput {
        throttle: if phase < 2 * HZ {
            Fixed::ONE
        } else {
            Fixed::ZERO
        },
        brake: if phase >= 3 * HZ {
            Fixed::ONE
        } else {
            Fixed::ZERO
        },
        steer: Fixed::from_ratio((tick % 90) - 45, 60),
        handbrake: Fixed::ZERO,
        clutch: Fixed::ZERO,
        shift: if phase == 2 * HZ {
            ShiftRequest::Down
        } else {
            ShiftRequest::None
        },
    }
}

fn assert_quiet(mode: ContactMode, slab: bool) {
    let dt = Fixed::from_ratio(1, HZ);
    let (mut world, mut vehicles, cars) = scene(mode, slab);
    let drive = |vehicles: &mut VehicleWorld, tick: i32| {
        for (i, &car) in cars.iter().enumerate() {
            vehicles.set_input(car, input(tick, i));
        }
    };
    // Everything that may allocate happens out here: every buffer grows to its working size.
    for tick in 0..4 * HZ {
        drive(&mut vehicles, tick);
        vehicles.update(&mut world, dt);
        world.step(dt);
    }
    for tick in 4 * HZ..8 * HZ {
        drive(&mut vehicles, tick);
        let quiet = counters::quiet_window(5, || vehicles.update(&mut world, dt));
        assert!(
            quiet.is_ok(),
            "{mode:?} contact (box under a wheel: {slab}): a warm vehicle tick allocated: {quiet:?}"
        );
        world.step(dt);
    }
    // The windows measured real work: the cars are driving.
    let moving = cars
        .iter()
        .filter_map(|&c| vehicles.vehicle(c))
        .filter_map(|v| world.body(v.chassis()))
        .filter(|b| b.linear_velocity().length() > Fixed::ONE)
        .count();
    assert!(moving > 0);
}

#[test]
fn ray_and_cylinder_contact_allocate_nothing_once_warm() {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Ray contact over a plane and a loose box; cylinder contact over a plane.
    assert_quiet(ContactMode::Ray, true);
    assert_quiet(ContactMode::Cylinder, false);
}

#[test]
fn shape_cast_contact_allocates_nothing_once_warm() {
    // Sweeps against a plane and against a loose box, through the caller-owned query scratch.
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_quiet(ContactMode::Cylinder, true);
    assert_quiet(ContactMode::Sphere, false);
    assert_quiet(ContactMode::Sphere, true);
}
