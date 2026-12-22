//! Regression tests for the world: stepping, broadphase, events, digest, mass and hostile input.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::field_reassign_with_default,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use renew_fixed::{Fixed, Mat3, Quat, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, BodyKind, ColliderDesc, ColliderHandle, ContactPhase, JointDesc,
    JointKind, MassProperties, QueryFilter, Shape, TriMesh, World, WorldConfig,
};
use std::sync::Arc;

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

fn ground(world: &mut World) -> BodyHandle {
    let g = world.create_body(&BodyDesc::fixed());
    world.create_collider(g, &ColliderDesc::plane()).unwrap();
    g
}

fn settle(world: &mut World, steps: u32) {
    for _ in 0..steps {
        world.step(dt());
    }
}

/// A flat floor of `cells` × `cells` one-metre squares centred on the origin, facing up.
fn grid_mesh(cells: i32) -> Shape {
    let mut vertices = Vec::new();
    for z in 0..=cells {
        for x in 0..=cells {
            vertices.push(Vec3::from_ints(x - cells / 2, 0, z - cells / 2));
        }
    }
    let row = (cells + 1) as u32;
    let mut indices = Vec::new();
    for z in 0..cells as u32 {
        for x in 0..cells as u32 {
            let i = z * row + x;
            indices.push([i, i + row, i + row + 1]);
            indices.push([i, i + row + 1, i + 1]);
        }
    }
    Shape::Mesh(Arc::new(TriMesh::new(vertices, &indices).unwrap()))
}

/// Drops 40 balls, one per world, straight down at `speed` from slightly different heights
/// and places, without continuous collision. Returns how many ended below the floor.
fn balls_lost(floor: &ColliderDesc, radius: Fixed, speed: Fixed) -> u32 {
    let mut lost = 0;
    for trial in 0..40 {
        let mut world = World::new(WorldConfig::default());
        let g = world.create_body(&BodyDesc::fixed());
        world.create_collider(g, floor).unwrap();
        let start = Vec3::new(
            f(13, 100) + f(17, 1000) * Fixed::from_int(trial),
            Fixed::ONE + radius + f(37, 10_000) * Fixed::from_int(trial),
            f(21, 100) + f(29, 1000) * Fixed::from_int(trial),
        );
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(start)
                .with_velocity(Vec3::new(Fixed::ZERO, -speed, Fixed::ZERO), Vec3::ZERO),
        );
        world
            .create_collider(ball, &ColliderDesc::sphere(radius))
            .unwrap();
        settle(&mut world, 90);
        let y = world.body(ball).unwrap().position().y;
        if y < f(-3, 10) {
            lost += 1;
        }
        assert!(
            y < Fixed::from_int(2),
            "trial {trial} flew off to {}",
            y.to_f32()
        );
    }
    lost
}

#[test]
fn fast_balls_are_caught_by_planes_boxes_and_meshes_without_ccd() {
    let plane = ColliderDesc::plane();
    let slab = ColliderDesc::cuboid(Vec3::new(
        Fixed::from_int(10),
        Fixed::HALF,
        Fixed::from_int(10),
    ))
    .at(Transform3::from_translation(Vec3::new(
        Fixed::ZERO,
        -Fixed::HALF,
        Fixed::ZERO,
    )));
    let mesh = ColliderDesc::new(grid_mesh(8));
    let cases = [(f(5, 100), 10), (f(5, 100), 20), (f(2, 100), 8)];
    for (radius, speed) in cases {
        let speed = Fixed::from_int(speed);
        for (name, floor) in [("plane", &plane), ("box", &slab), ("mesh", &mesh)] {
            assert_eq!(
                balls_lost(floor, radius, speed),
                0,
                "balls of radius {} at {} m/s fell through the {name} floor",
                radius.to_f32(),
                speed.to_f32()
            );
        }
    }
}

#[test]
fn spawning_and_removing_moving_colliders_never_rebuilds_the_static_tree() {
    let mut world = World::new(WorldConfig::default());
    let mut first = None;
    for i in 0..20_000 {
        let at = Vec3::from_ints((i % 200) * 3, 0, (i / 200) * 3);
        let body = world.create_body(&BodyDesc::fixed().at(at));
        let collider = world
            .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(Fixed::ONE)))
            .unwrap();
        first.get_or_insert(collider);
    }
    assert!(world.diagnostics().static_tree_stale);
    world.step(dt());
    assert_eq!(world.diagnostics().static_tree_rebuilds, 1);
    let down = Vec3::new(Fixed::ZERO, -Fixed::ONE, Fixed::ZERO);
    let mut balls = Vec::new();
    for i in 0..30 {
        let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(i * 3, 4, 3)));
        world
            .create_collider(ball, &ColliderDesc::sphere(f(3, 10)))
            .unwrap();
        balls.push(ball);
        // Between the spawn and the step, queries still go through the tree.
        assert!(!world.diagnostics().static_tree_stale);
        let hit = world
            .cast_ray(
                Vec3::from_ints(0, 10, 0),
                down,
                Fixed::from_int(20),
                &QueryFilter::default(),
            )
            .unwrap();
        assert_eq!(Some(hit.collider), first);
        world.step(dt());
    }
    for ball in balls.drain(..10) {
        assert!(world.remove_body(ball));
        assert!(!world.diagnostics().static_tree_stale);
        world.step(dt());
    }
    assert_eq!(
        world.diagnostics().static_tree_rebuilds,
        1,
        "moving colliders must not rebuild the static tree"
    );
    // The balls still land on the boxes they were spawned over.
    settle(&mut world, 60);
    let y = world.body(balls[5]).unwrap().position().y;
    assert!(y > Fixed::ONE && y < f(14, 10), "ball at {}", y.to_f32());
    // A static edit does rebuild, once, at the next step.
    let extra = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(-50, 0, 0)));
    world
        .create_collider(extra, &ColliderDesc::cuboid(Vec3::splat(Fixed::ONE)))
        .unwrap();
    assert!(world.diagnostics().static_tree_stale);
    // Stale or not, queries see every collider.
    let hit = world.cast_ray(
        Vec3::from_ints(-50, 10, 0),
        down,
        Fixed::from_int(20),
        &QueryFilter::default(),
    );
    assert_eq!(hit.map(|h| h.body), Some(extra));
    world.step(dt());
    world.step(dt());
    assert_eq!(world.diagnostics().static_tree_rebuilds, 2);
}

#[test]
fn sleeping_bodies_cost_the_broadphase_nothing_and_keep_their_pairs() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let half = Vec3::splat(Fixed::HALF);
    let mut tops = Vec::new();
    // A row of two-box stacks along Z.
    for i in 0..120 {
        let z = Fixed::from_int(i) * f(3, 2);
        for level in 0..2 {
            let y = Fixed::HALF + Fixed::from_int(level);
            let b = world.create_body(&BodyDesc::dynamic().at(Vec3::new(Fixed::ZERO, y, z)));
            world
                .create_collider(b, &ColliderDesc::cuboid(half))
                .unwrap();
            if level == 1 {
                tops.push(b);
            }
        }
    }
    settle(&mut world, 150);
    assert!(
        world
            .bodies()
            .all(|(_, b)| b.kind() != BodyKind::Dynamic || b.is_sleeping()),
        "the stacks should be asleep"
    );
    let touching = |w: &World| w.contact_pairs().filter(|p| p.is_touching()).count();
    assert_eq!(touching(&world), 240);
    let before = world.diagnostics();
    for _ in 0..20 {
        world.step(dt());
        assert_eq!(world.contact_events(), []);
    }
    let after = world.diagnostics();
    assert_eq!(after.broadphase_tests, before.broadphase_tests);
    assert_eq!(after.narrowphase_tests, before.narrowphase_tests);
    assert_eq!(touching(&world), 240, "sleeping pairs must persist");
    // Waking one stack costs that stack only, and it is still held up by what it rests on.
    world.wake(tops[7]);
    world.step(dt());
    let woken = world.diagnostics();
    assert!(woken.narrowphase_tests - after.narrowphase_tests <= 4);
    settle(&mut world, 30);
    let y = world.body(tops[7]).unwrap().position().y;
    assert!((y - f(3, 2)).abs() < f(3, 100), "top box at {}", y.to_f32());
    assert_eq!(world.body_contacts(tops[7]).count(), 1);
}

#[test]
fn the_sweep_runs_along_the_axis_the_bodies_are_spread_on() {
    // Awake balls in a line, sharing their interval on the other two axes. A sweep along a
    // fixed axis tests every ball against every other when the line lies across it.
    for axis in 0..3 {
        let mut config = WorldConfig::default();
        config.gravity = Vec3::ZERO;
        config.allow_sleep = false;
        let mut world = World::new(config);
        let count = 400;
        for i in 0..count {
            let mut at = [f(i % 5, 10), f(i % 3, 10), f(i % 7, 10)];
            at[axis] = Fixed::from_int(i);
            let b = world.create_body(&BodyDesc::dynamic().at(Vec3::new(at[0], at[1], at[2])));
            world
                .create_collider(b, &ColliderDesc::sphere(f(2, 10)))
                .unwrap();
        }
        world.step(dt());
        let before = world.diagnostics().broadphase_tests;
        world.step(dt());
        let tests = world.diagnostics().broadphase_tests - before;
        assert!(
            tests <= count as u64,
            "{tests} box tests for {count} separate balls spread along axis {axis}"
        );
        assert_eq!(world.contact_pairs().count(), 0);
    }
}

#[test]
fn switching_a_collider_between_solid_and_sensor_keeps_begins_and_ends_paired() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    let collider = world
        .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
        .unwrap();
    let (mut begins, mut ends, mut enters, mut exits) = (0, 0, 0, 0);
    let mut run = |world: &mut World, steps: u32| {
        for _ in 0..steps {
            world.step(dt());
            for e in world.contact_events() {
                match e.phase {
                    ContactPhase::Begin => begins += 1,
                    ContactPhase::End => ends += 1,
                    ContactPhase::Persist => {}
                }
            }
            for e in world.trigger_events() {
                if e.entered { enters += 1 } else { exits += 1 }
            }
        }
        (begins - ends, enters - exits)
    };
    assert_eq!(run(&mut world, 30), (1, 0), "resting on the plane");
    assert!(world.set_collider_sensor(collider, true));
    assert_eq!(run(&mut world, 3), (0, 1), "a sensor inside the plane");
    // Put it back where it rested and make it solid again.
    world.set_position(body, Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO));
    world.set_linear_velocity(body, Vec3::ZERO);
    assert!(world.set_collider_sensor(collider, false));
    assert!(
        world.set_collider_sensor(collider, false),
        "no change is fine"
    );
    assert_eq!(run(&mut world, 30), (1, 0), "solid again");
    assert!(world.remove_body(body));
    assert_eq!(
        run(&mut world, 2),
        (0, 0),
        "everything that began has ended"
    );
    assert_eq!((begins, ends), (2, 2));
    assert!(enters >= 1 && enters == exits);
}

/// One change to a configuration.
type ConfigEdit = fn(&mut WorldConfig);

fn small_scene(config: WorldConfig) -> (World, Vec<BodyHandle>) {
    let mut world = World::new(config);
    ground(&mut world);
    let mut bodies = Vec::new();
    for i in 0..8 {
        let b = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(i * 2, 1, 0)));
        world
            .create_collider(b, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
            .unwrap();
        bodies.push(b);
    }
    (world, bodies)
}

#[test]
fn the_digest_covers_the_configuration_the_free_lists_and_the_overrides() {
    let base = small_scene(WorldConfig::default()).0.digest();
    assert_eq!(base, small_scene(WorldConfig::default()).0.digest());
    let edits: [(&str, ConfigEdit); 17] = [
        ("substeps", |c| c.substeps = 5),
        ("joint_iterations", |c| c.joint_iterations = 4),
        ("contact_hertz", |c| c.contact_hertz = Fixed::from_int(20)),
        ("contact_damping_ratio", |c| {
            c.contact_damping_ratio = Fixed::ONE;
        }),
        ("contact_push_velocity", |c| {
            c.contact_push_velocity = Fixed::ONE;
        }),
        ("joint_hertz", |c| c.joint_hertz = Fixed::from_int(30)),
        ("joint_damping_ratio", |c| {
            c.joint_damping_ratio = Fixed::ONE;
        }),
        ("restitution_threshold", |c| {
            c.restitution_threshold = Fixed::HALF;
        }),
        ("linear_slop", |c| {
            c.linear_slop = Fixed::from_ratio(1, 1000);
        }),
        ("speculative_margin", |c| {
            c.speculative_margin = Fixed::from_ratio(1, 100);
        }),
        ("max_speculative_travel", |c| {
            c.max_speculative_travel = Fixed::HALF;
        }),
        ("sleep_linear", |c| c.sleep_linear = Fixed::ONE),
        ("sleep_angular", |c| c.sleep_angular = Fixed::ONE),
        ("time_to_sleep", |c| c.time_to_sleep = Fixed::ONE),
        ("allow_sleep", |c| c.allow_sleep = false),
        ("max_linear_velocity", |c| {
            c.max_linear_velocity = Fixed::from_int(50);
        }),
        ("max_angular_velocity", |c| {
            c.max_angular_velocity = Fixed::from_int(50);
        }),
    ];
    for (name, edit) in edits {
        let mut config = WorldConfig::default();
        edit(&mut config);
        assert_ne!(small_scene(config).0.digest(), base, "{name} is not hashed");
        // Edited after creation, too.
        let mut world = small_scene(WorldConfig::default()).0;
        edit(world.config_mut());
        assert_ne!(world.digest(), base, "{name} is not hashed after an edit");
    }
    let mut gravity = WorldConfig::default();
    gravity.gravity = Vec3::from_ints(0, -5, 0);
    assert_ne!(small_scene(gravity).0.digest(), base);

    // The order of removals decides which slot the next body gets.
    let (mut a, bodies_a) = small_scene(WorldConfig::default());
    let (mut b, bodies_b) = small_scene(WorldConfig::default());
    a.remove_body(bodies_a[3]);
    a.remove_body(bodies_a[5]);
    b.remove_body(bodies_b[5]);
    b.remove_body(bodies_b[3]);
    assert_ne!(a.digest(), b.digest(), "the free lists are not hashed");
    let (next_a, next_b) = (
        a.create_body(&BodyDesc::dynamic()),
        b.create_body(&BodyDesc::dynamic()),
    );
    assert_ne!(next_a.index(), next_b.index());

    // Mass overrides and per-collider masses, even where they do not show yet.
    let (mut a, bodies_a) = small_scene(WorldConfig::default());
    a.set_body_kind(bodies_a[0], BodyKind::Kinematic);
    let kinematic = a.digest();
    a.set_mass_properties(
        bodies_a[0],
        Some(MassProperties {
            mass: Fixed::from_int(7),
            local_center: Vec3::ZERO,
            inertia: Mat3::IDENTITY,
        }),
    );
    let with_seven = a.digest();
    assert_ne!(with_seven, kinematic, "the mass override is not hashed");
    let build = |mass: i32| {
        let mut w = World::new(WorldConfig::default());
        let sensor_owner = w.create_body(&BodyDesc::fixed());
        w.create_collider(
            sensor_owner,
            &ColliderDesc::sphere(Fixed::ONE).with_mass(Fixed::from_int(mass)),
        )
        .unwrap();
        w.digest()
    };
    assert_ne!(build(5), build(7), "the collider mass is not hashed");

    // Ends waiting to be delivered are state: they decide the next step's events.
    let (mut a, bodies_a) = small_scene(WorldConfig::default());
    settle(&mut a, 60);
    let mut b = a.clone();
    assert_eq!(a.digest(), b.digest());
    a.remove_body(bodies_a[2]);
    b.remove_body(bodies_a[2]);
    assert_eq!(a.digest(), b.digest());
    b.step(dt());
    a.step(dt());
    assert_eq!(a.digest(), b.digest());
    assert_eq!(a.contact_events(), b.contact_events());
}

fn busy_scene() -> World {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let floor = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(20, 0, 0)));
    world
        .create_collider(floor, &ColliderDesc::new(grid_mesh(4)))
        .unwrap();
    let mut previous = None;
    for i in 0..4 {
        let b = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(i, 1 + i, 0)));
        world
            .create_collider(b, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
            .unwrap();
        if let Some(p) = previous {
            world
                .create_joint(&JointDesc::new(p, b, JointKind::Fixed))
                .unwrap();
        }
        previous = Some(b);
    }
    let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(20, 2, 0)));
    world
        .create_collider(ball, &ColliderDesc::sphere(f(3, 10)))
        .unwrap();
    let mover = world.create_body(&BodyDesc::kinematic().at(Vec3::from_ints(-3, 1, 0)));
    world
        .create_collider(mover, &ColliderDesc::capsule(Fixed::HALF, f(3, 10)))
        .unwrap();
    world.set_linear_velocity(mover, Vec3::from_ints(1, 0, 0));
    world
}

#[test]
fn step_takes_any_time_step_and_any_configuration() {
    // Tiny, zero, negative and enormous steps, at every substep count.
    for substeps in [0, 1, 4, 64, 1000, u32::MAX] {
        let mut world = busy_scene();
        world.config_mut().substeps = substeps;
        let tick = world.tick();
        world.step(Fixed::ZERO);
        world.step(-dt());
        world.step(Fixed::MIN);
        assert_eq!(world.tick(), tick, "a step of no length does nothing");
        for bits in [1, 2, 3, 30, 64, 100] {
            world.step(Fixed::from_bits(bits));
        }
        world.step(dt());
        world.step(Fixed::from_int(1000));
        world.step(Fixed::MAX);
        assert_eq!(world.tick(), tick + 9);
    }
    // Every tunable at every extreme.
    let extremes = [
        Fixed::MAX,
        Fixed::MIN,
        Fixed::ZERO,
        -Fixed::ONE,
        Fixed::from_bits(1),
        Fixed::from_int(1 << 30),
    ];
    for (round, value) in extremes.into_iter().enumerate() {
        let hostile = WorldConfig {
            gravity: Vec3::splat(value),
            substeps: [0, u32::MAX, 7][round % 3],
            joint_iterations: [u32::MAX, 0, 3][round % 3],
            contact_hertz: value,
            contact_damping_ratio: value,
            contact_push_velocity: value,
            joint_hertz: value,
            joint_damping_ratio: value,
            restitution_threshold: value,
            linear_slop: value,
            speculative_margin: value,
            max_speculative_travel: value,
            sleep_linear: value,
            sleep_angular: value,
            time_to_sleep: value,
            allow_sleep: round % 2 == 0,
            max_linear_velocity: value,
            max_angular_velocity: value,
        };
        let mut world = busy_scene();
        settle(&mut world, 5);
        *world.config_mut() = hostile;
        for _ in 0..5 {
            world.step(dt());
        }
        world.step(Fixed::from_bits(1));
        assert_eq!(*world.config(), hostile, "the stored configuration is kept");
        let safe = hostile.sanitized();
        assert_eq!(safe, safe.sanitized());
        assert!((1..=64).contains(&safe.substeps));
        assert!((1..=16).contains(&safe.joint_iterations));
        assert!(safe.linear_slop >= Fixed::ZERO && safe.contact_hertz >= Fixed::ZERO);
        // And the world still works with sane values afterwards.
        *world.config_mut() = WorldConfig::default();
        settle(&mut world, 30);
        let _ = world.digest();
    }
    assert_eq!(WorldConfig::default().sanitized(), WorldConfig::default());
}

#[test]
fn events_stay_in_pair_order_when_there_are_many() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let zone = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 1, 0)));
    world
        .create_collider(
            zone,
            &ColliderDesc::cuboid(Vec3::new(
                Fixed::from_int(100),
                f(1, 10),
                Fixed::from_int(5),
            ))
            .as_sensor(),
        )
        .unwrap();
    for i in 0..40 {
        // Created in an order that is not the order of their positions.
        let x = (i * 7) % 40;
        let b = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(x, 2 + i % 3, 0)));
        world
            .create_collider(b, &ColliderDesc::sphere(f(3, 10)))
            .unwrap();
    }
    let (mut most_contacts, mut most_triggers) = (0, 0);
    for _ in 0..120 {
        world.step(dt());
        let contacts = world.contact_events();
        most_contacts = most_contacts.max(contacts.len());
        for pair in contacts.windows(2) {
            let key = |e: &renew_rigid::ContactEvent| (e.collider_a.index(), e.collider_b.index());
            assert!(key(&pair[0]) < key(&pair[1]), "contact events out of order");
        }
        let triggers = world.trigger_events();
        most_triggers = most_triggers.max(triggers.len());
        for pair in triggers.windows(2) {
            let key = |e: &renew_rigid::TriggerEvent| (e.sensor.index(), e.other.index());
            assert!(key(&pair[0]) < key(&pair[1]), "trigger events out of order");
        }
    }
    assert!(
        most_contacts > 20,
        "only {most_contacts} contact events at once"
    );
    assert!(
        most_triggers > 5,
        "only {most_triggers} trigger events at once"
    );
}

#[test]
fn mass_and_inertia_can_be_read_at_the_precision_they_are_stored() {
    let mut world = World::new(WorldConfig::default());
    // A thousand tonnes: the inverse mass is below the step of `Fixed`.
    let heavy = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(
            heavy,
            &ColliderDesc::cuboid(Vec3::splat(Fixed::from_int(5)))
                .with_mass(Fixed::from_int(1_000_000)),
        )
        .unwrap();
    let b = world.body(heavy).unwrap();
    assert_eq!(b.inverse_mass(), Fixed::ZERO);
    let inverse = b.inverse_mass_fine().to_f64();
    assert!((inverse - 1e-6).abs() < 1e-9, "inverse mass {inverse}");
    assert!((b.mass_fine().to_f64() - 1e6).abs() < 1e-3);
    // A 2 cm cube of water: the inertia is below the step of `Fixed`.
    let small = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(50, 0, 0)));
    world
        .create_collider(small, &ColliderDesc::cuboid(Vec3::splat(f(1, 100))))
        .unwrap();
    let b = world.body(small).unwrap();
    assert_eq!(b.local_inertia().cols[0].x, Fixed::ZERO);
    let fine = b.local_inertia_fine();
    let ixx = fine.cols[0].x.to_f64();
    assert!((ixx - 5.33e-7).abs() < 0.3e-7, "ixx {ixx}");
    assert_eq!(fine.cols[0].x, fine.cols[1].y);
    assert_eq!(fine.cols[0].y.to_bits(), 0);
    let inverse = b.inverse_local_inertia_fine().cols[0].x.to_f64();
    assert!(
        (inverse * ixx - 1.0).abs() < 0.01,
        "inverse inertia {inverse}"
    );
}

#[test]
fn a_contact_begins_when_the_surfaces_meet_not_at_the_speculative_margin() {
    let mut config = WorldConfig::default();
    config.gravity = Vec3::ZERO;
    let mut world = World::new(config);
    let g = ground(&mut world);
    let radius = f(2, 10);
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(Fixed::ZERO, radius + f(5, 100), Fixed::ZERO))
            .with_velocity(Vec3::new(Fixed::ZERO, f(-5, 100), Fixed::ZERO), Vec3::ZERO)
            .with_sleep(false),
    );
    world
        .create_collider(ball, &ColliderDesc::sphere(radius))
        .unwrap();
    let mut begun = false;
    let mut near_first = false;
    for _ in 0..180 {
        let gap_before = world.body(ball).unwrap().position().y - radius;
        world.step(dt());
        let began = world
            .contact_events()
            .iter()
            .any(|e| e.phase == ContactPhase::Begin);
        if began {
            assert!(!begun, "one begin only");
            begun = true;
            assert!(
                gap_before <= f(6, 1000),
                "began while still {} m away",
                gap_before.to_f32()
            );
        }
        if !begun {
            assert_eq!(world.body_contacts(ball).count(), 0);
            assert_eq!(world.body_contacts(g).count(), 0);
            assert_eq!(world.contact_events(), []);
            // Near enough for a speculative point, not touching.
            if let Some(pair) = world.contact_pairs().next() {
                assert!(!pair.is_touching());
                near_first |= !pair.manifolds().is_empty();
            }
        }
    }
    assert!(near_first, "the pair should exist before it touches");
    assert!(begun, "the ball reached the floor without a begin event");
    assert_eq!(world.body_contacts(ball).count(), 1);
}

#[test]
fn moving_a_static_body_wakes_the_sleepers_it_meets_or_leaves() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let half = Vec3::splat(Fixed::HALF);
    let sleeper = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    world
        .create_collider(sleeper, &ColliderDesc::cuboid(half))
        .unwrap();
    // A second sleeper resting on a static shelf high up.
    let shelf = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(10, 5, 0)));
    world
        .create_collider(shelf, &ColliderDesc::cuboid(half))
        .unwrap();
    let perched = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(10, 6, 0)));
    world
        .create_collider(perched, &ColliderDesc::cuboid(half))
        .unwrap();
    let wall = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(-30, 0, 0)));
    world
        .create_collider(wall, &ColliderDesc::cuboid(half))
        .unwrap();
    settle(&mut world, 120);
    assert!(world.body(sleeper).unwrap().is_sleeping());
    assert!(world.body(perched).unwrap().is_sleeping());

    // Teleport the wall 0.6 m into the first sleeper, and the shelf out from under the second.
    world.set_position(wall, Vec3::new(f(-4, 10), Fixed::HALF, Fixed::ZERO));
    world.set_position(shelf, Vec3::from_ints(40, 5, 0));
    world.step(dt());
    world.step(dt());
    assert!(
        !world.body(sleeper).unwrap().is_sleeping(),
        "overlapped and still asleep"
    );
    assert!(
        !world.body(perched).unwrap().is_sleeping(),
        "unsupported and still asleep"
    );
    settle(&mut world, 120);
    let pushed = world.body(sleeper).unwrap().position().x;
    assert!(
        pushed > f(4, 10),
        "the sleeper was only pushed to {}",
        pushed.to_f32()
    );
    let fell = world.body(perched).unwrap().position().y;
    assert!(
        fell < Fixed::ONE,
        "the perched box is still at {}",
        fell.to_f32()
    );

    // The same for a parked kinematic body.
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let sleeper = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    world
        .create_collider(sleeper, &ColliderDesc::cuboid(half))
        .unwrap();
    let parked = world.create_body(&BodyDesc::kinematic().at(Vec3::from_ints(-30, 0, 0)));
    world
        .create_collider(parked, &ColliderDesc::cuboid(half))
        .unwrap();
    settle(&mut world, 120);
    assert!(world.body(sleeper).unwrap().is_sleeping());
    world.set_position(parked, Vec3::new(f(-4, 10), Fixed::HALF, Fixed::ZERO));
    world.step(dt());
    world.step(dt());
    assert!(!world.body(sleeper).unwrap().is_sleeping());
}

#[test]
fn small_colliders_keep_their_mass_and_only_massless_bodies_get_the_default() {
    let mut world = World::new(WorldConfig::default());
    let mass = |world: &World, b: BodyHandle| world.body(b).unwrap().mass();
    // A 2 mm grain of water: about 8 mg.
    let grain = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(grain, &ColliderDesc::cuboid(Vec3::splat(f(1, 1000))))
        .unwrap();
    let fine = world.body(grain).unwrap().mass_fine().to_f64();
    assert!(fine > 7e-6 && fine < 9e-6, "grain mass {fine}");
    assert!(mass(&world, grain) < f(1, 1000));
    let inverse = world.body(grain).unwrap().inverse_mass_fine().to_f64();
    assert!(
        (inverse * fine - 1.0).abs() < 0.01,
        "inverse mass {inverse}"
    );
    // Nothing gives these mass: the 1 kg default.
    let empty = world.create_body(&BodyDesc::dynamic());
    assert_eq!(mass(&world, empty), Fixed::ONE);
    let hollow = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(
            hollow,
            &ColliderDesc::sphere(Fixed::ONE).with_density(Fixed::ZERO),
        )
        .unwrap();
    world
        .create_collider(
            hollow,
            &ColliderDesc::sphere(Fixed::ONE).with_mass(-Fixed::ONE),
        )
        .unwrap();
    world
        .create_collider(hollow, &ColliderDesc::sphere(Fixed::ONE).as_sensor())
        .unwrap();
    assert_eq!(mass(&world, hollow), Fixed::ONE);
    // A massless collider beside a real one adds nothing.
    let mixed = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(
            mixed,
            &ColliderDesc::sphere(Fixed::ONE).with_density(Fixed::ZERO),
        )
        .unwrap();
    world
        .create_collider(
            mixed,
            &ColliderDesc::sphere(Fixed::ONE).with_mass(Fixed::from_int(3)),
        )
        .unwrap();
    assert_eq!(mass(&world, mixed), Fixed::from_int(3));
    // The grain falls like anything else and comes to rest on the ground.
    ground(&mut world);
    world.set_position(grain, Vec3::new(Fixed::from_int(30), f(1, 10), Fixed::ZERO));
    settle(&mut world, 60);
    let y = world.body(grain).unwrap().position().y;
    assert!(y > f(-1, 100) && y < f(2, 100), "grain at {}", y.to_f32());
}

#[test]
fn a_body_too_heavy_for_the_number_format_keeps_its_proportions_and_rests() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    // A 200 m cube of water: 8e9 kg and 5.3e13 kg·m², both far beyond 31 integer bits.
    let half = Fixed::from_int(100);
    let giant = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        half + f(1, 100),
        Fixed::ZERO,
    )));
    world
        .create_collider(giant, &ColliderDesc::cuboid(Vec3::splat(half)))
        .unwrap();
    let b = world.body(giant).unwrap();
    // The real mass is still reported; the simulation works with a scaled-down body.
    assert_eq!(b.mass(), Fixed::from_int(8_000_000) * Fixed::from_int(1000));
    let (mass, inertia) = (b.mass_fine().to_f64(), b.local_inertia_fine());
    assert!(mass > 1e4 && mass < 2.2e9, "mass {mass}");
    // Ixx of a cube is m s² / 6 whatever the scale it is stored at.
    let ratio = inertia.cols[0].x.to_f64() / mass;
    assert!((ratio - 6666.67).abs() < 1.0, "inertia / mass = {ratio}");
    assert_eq!(inertia.cols[0].x, inertia.cols[2].z);
    settle(&mut world, 240);
    let b = world.body(giant).unwrap();
    assert!(
        (b.position().y - half).abs() < f(2, 100),
        "y = {}",
        b.position().y.to_f32()
    );
    assert!(b.is_sleeping(), "the giant never came to rest");
}

#[test]
fn the_world_api_takes_hostile_numbers_and_stale_handles() {
    let extremes = [
        Fixed::MAX,
        Fixed::MIN,
        Fixed::ZERO,
        -Fixed::ONE,
        Fixed::from_bits(1),
        Fixed::from_bits(-1),
        Fixed::from_int(1 << 30),
    ];
    for e in extremes {
        let all = Vec3::splat(e);
        let twist = Quat::new(e, e, -e, e);
        let pose = Transform3::new(all, twist);
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        let anchor = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, 1, 0)));
        world
            .create_collider(anchor, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
            .unwrap();
        let mut bodies = vec![anchor];
        let mut colliders: Vec<ColliderHandle> = Vec::new();
        for desc in [
            BodyDesc::dynamic(),
            BodyDesc::kinematic(),
            BodyDesc::fixed(),
        ] {
            let body = world.create_body(
                &desc
                    .at(all)
                    .rotated(twist)
                    .with_velocity(all, all)
                    .with_damping(e, e)
                    .with_gravity_scale(e),
            );
            bodies.push(body);
            let shapes = [
                ColliderDesc::sphere(e),
                ColliderDesc::cuboid(all),
                ColliderDesc::capsule(e, e),
                ColliderDesc::cylinder(e, e),
                ColliderDesc::sphere(Fixed::HALF),
                ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)),
            ];
            for shape in shapes {
                let desc = shape
                    .at(pose)
                    .with_density(e)
                    .with_mass(e)
                    .with_friction(e)
                    .with_restitution(e);
                // Oversized or empty shapes are refused; whatever is accepted must work.
                if let Ok(c) = world.create_collider(body, &desc) {
                    colliders.push(c);
                }
            }
            let plain = ColliderDesc::sphere(Fixed::HALF).with_density(e);
            colliders.push(world.create_collider(body, &plain).unwrap());
        }
        settle(&mut world, 3);
        for &body in &bodies {
            world.set_transform(body, pose);
            world.set_position(body, all);
            world.set_rotation(body, twist);
            world.set_linear_velocity(body, all);
            world.set_angular_velocity(body, all);
            world.set_kinematic_target(body, pose);
            world.set_gravity_scale(body, e);
            world.set_damping(body, e, e);
            world.set_velocity_limits(body, e, e);
            world.apply_force(body, all);
            world.apply_force_at_point(body, all, -all);
            world.apply_torque(body, all);
            world.apply_impulse(body, all);
            world.apply_impulse_at_point(body, all, -all);
            world.apply_angular_impulse(body, all);
            world.apply_acceleration(body, all);
            world.apply_angular_acceleration(body, all);
            world.set_mass_properties(
                body,
                Some(MassProperties {
                    mass: e,
                    local_center: all,
                    inertia: Mat3::from_diagonal(all),
                }),
            );
            settle(&mut world, 2);
            world.set_mass_properties(body, None);
            world.set_body_kind(body, BodyKind::Dynamic);
            settle(&mut world, 2);
            let b = world.body(body).unwrap();
            let limit = Fixed::from_int(1 << 24);
            let p = b.position();
            assert!(
                p.x.abs() <= limit && p.y.abs() <= limit && p.z.abs() <= limit,
                "a body escaped the supported range"
            );
        }
        world.set_gravity(all);
        settle(&mut world, 3);
        let _ = world.digest();
        // Everything created above can be torn down again, and stale handles are refused.
        for &c in &colliders {
            world.set_collider_sensor(c, true);
        }
        settle(&mut world, 2);
        for &c in &colliders {
            assert!(world.remove_collider(c));
            assert!(!world.remove_collider(c));
            assert!(!world.set_collider_sensor(c, false));
            assert!(world.collider(c).is_none());
        }
        for &body in &bodies {
            assert!(world.remove_body(body));
            assert!(!world.remove_body(body));
            assert!(!world.set_transform(body, pose));
            assert!(!world.set_linear_velocity(body, all));
            assert!(!world.apply_impulse(body, all));
            assert!(!world.set_body_kind(body, BodyKind::Static));
            assert!(!world.wake(body));
            assert!(world.body(body).is_none());
            assert!(
                world
                    .create_collider(body, &ColliderDesc::sphere(Fixed::ONE))
                    .is_err()
            );
            assert_eq!(world.body_contacts(body).count(), 0);
        }
        assert!(!world.set_transform(BodyHandle::INVALID, pose));
        assert!(!world.remove_collider(ColliderHandle::INVALID));
        settle(&mut world, 3);
        assert_eq!(world.body_count(), 1, "only the ground is left");
    }
}

#[test]
fn a_kinematic_body_moved_to_a_target_reports_the_velocity_it_moved_with() {
    let mut world = World::new(WorldConfig::default());
    let lift = world.create_body(&BodyDesc::kinematic());
    world
        .create_collider(lift, &ColliderDesc::cuboid(Vec3::from_ints(1, 1, 1)))
        .unwrap();
    // One metre up in one step of 1/60 s.
    world.set_kinematic_target(lift, Transform3::from_translation(Vec3::from_ints(0, 1, 0)));
    world.step(dt());
    let body = world.body(lift).unwrap();
    assert_eq!(body.linear_velocity(), Vec3::ZERO, "it has arrived");
    let moved = body.step_velocity_at_point(Vec3::ZERO);
    // Within the rounding of 1/60 s in fixed point.
    assert!(
        (moved.y - Fixed::from_int(60)).abs() < f(1, 20),
        "moved at {moved:?}"
    );
    // A step without a target: it did not move.
    world.step(dt());
    let body = world.body(lift).unwrap();
    assert_eq!(body.step_velocity_at_point(Vec3::ZERO), Vec3::ZERO);
}

#[test]
fn a_contact_impulse_includes_the_bounce() {
    // A 1 kg ball meeting the ground at about 4 m/s with restitution 1: the step's impulse
    // stops it and sends it back, about 8 N s, not the 4 N s of stopping alone.
    let mut world = World::new(WorldConfig::default());
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(g, &ColliderDesc::plane().with_restitution(Fixed::ONE))
        .unwrap();
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(Fixed::ZERO, f(55, 100), Fixed::ZERO))
            .with_velocity(
                Vec3::new(Fixed::ZERO, -Fixed::from_int(4), Fixed::ZERO),
                Vec3::ZERO,
            ),
    );
    world
        .create_collider(
            ball,
            &ColliderDesc::sphere(Fixed::HALF)
                .with_mass(Fixed::ONE)
                .with_restitution(Fixed::ONE),
        )
        .unwrap();
    let mut largest = Fixed::ZERO;
    for _ in 0..30 {
        world.step(dt());
        for pair in world.body_contacts(ball) {
            largest = largest.max(pair.impulse());
        }
    }
    assert!(largest > f(7, 1), "largest impulse {}", largest.to_f32());
}
