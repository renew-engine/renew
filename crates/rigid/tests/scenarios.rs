//! Headless scenes that exercise the whole step.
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

use renew_fixed::{Fixed, Vec3};
use renew_rigid::{BodyDesc, BodyHandle, ColliderDesc, World, WorldConfig};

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

#[test]
fn a_ball_dropped_on_a_plane_comes_to_rest_on_it() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, 2, 0)));
    world
        .create_collider(ball, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    for _ in 0..180 {
        world.step(dt());
    }
    let b = world.body(ball).unwrap();
    assert!(
        (b.position().y - Fixed::HALF).abs() < f(2, 100),
        "height {:?}",
        b.position().y.to_f32()
    );
    assert!(b.linear_velocity().length() < f(5, 100));
}

#[test]
fn a_stack_of_five_boxes_stands_for_five_seconds() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let mut boxes = Vec::new();
    for i in 0..5 {
        let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
            Fixed::ZERO,
            Fixed::HALF + Fixed::from_int(i),
            Fixed::ZERO,
        )));
        world
            .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
            .unwrap();
        boxes.push(body);
    }
    for _ in 0..300 {
        world.step(dt());
    }
    for (i, body) in boxes.iter().enumerate() {
        let p = world.body(*body).unwrap().position();
        let expected = Fixed::HALF + Fixed::from_int(i as i32);
        assert!(
            (p.y - expected).abs() < f(5, 100),
            "box {i} at height {}",
            p.y.to_f32()
        );
        assert!(
            p.x.abs() < f(5, 100) && p.z.abs() < f(5, 100),
            "box {i} drifted to {} {}",
            p.x.to_f32(),
            p.z.to_f32()
        );
    }
}

#[test]
fn bounce_heights_follow_restitution() {
    let mut world = World::new(WorldConfig::default());
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(g, &ColliderDesc::plane().with_restitution(f(8, 10)))
        .unwrap();
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::from_ints(0, 3, 0))
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    let r = f(2, 10);
    world
        .create_collider(ball, &ColliderDesc::sphere(r).with_restitution(f(8, 10)))
        .unwrap();
    // Track the apex after each bounce.
    let mut peaks = Vec::new();
    let mut last_vy = Fixed::ZERO;
    for _ in 0..600 {
        world.step(dt());
        let b = world.body(ball).unwrap();
        let vy = b.linear_velocity().y;
        if last_vy > Fixed::ZERO && vy <= Fixed::ZERO {
            peaks.push(b.position().y - r);
        }
        last_vy = vy;
    }
    assert!(
        peaks.len() >= 3,
        "peaks {:?}",
        peaks.iter().map(|p| p.to_f32()).collect::<Vec<_>>()
    );
    // Drop height above the surface is 2.8 m; each bounce keeps e^2 = 0.64 of the height.
    let mut expected = f(28, 10) * f(64, 100);
    for peak in peaks.iter().take(3) {
        let error = (*peak - expected).abs();
        assert!(
            error < expected * f(12, 100),
            "peak {} expected {}",
            peak.to_f32(),
            expected.to_f32()
        );
        expected *= f(64, 100);
    }
}

#[test]
fn two_runs_of_a_scene_give_the_same_digest() {
    let run = || {
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        for i in 0..12 {
            let at = Vec3::new(f(i % 3, 2), Fixed::from_int(1 + i), f(i % 2, 3));
            let body = world.create_body(&BodyDesc::dynamic().at(at));
            let desc = match i % 3 {
                0 => ColliderDesc::cuboid(Vec3::new(f(3, 10), f(2, 10), f(4, 10))),
                1 => ColliderDesc::sphere(f(3, 10)),
                _ => ColliderDesc::capsule(f(3, 10), f(2, 10)),
            };
            world.create_collider(body, &desc).unwrap();
        }
        let mut digests = Vec::new();
        for _ in 0..240 {
            world.step(dt());
            digests.push(world.digest());
        }
        (digests, world)
    };
    let (a, world_a) = run();
    let (b, _) = run();
    assert_eq!(a, b);
    // A clone continues identically.
    let mut original = world_a;
    let mut copy = original.clone();
    for _ in 0..30 {
        original.step(dt());
        copy.step(dt());
    }
    assert_eq!(original.digest(), copy.digest());
}

/// A dynamic box of `mass` kg and half extents `half` at `at`.
fn crate_box(world: &mut World, at: Vec3, half: Vec3, mass: Fixed) -> BodyHandle {
    let body = world.create_body(&BodyDesc::dynamic().at(at));
    world
        .create_collider(body, &ColliderDesc::cuboid(half).with_mass(mass))
        .unwrap();
    body
}

#[test]
fn heavy_bodies_rest_on_light_ones_within_the_supported_ratio() {
    // Contacts are swept one row at a time, so a light body under a heavy one passes the
    // load on to the ground a sliver per sweep: 10:1 holds at the default 4 substeps and
    // 100:1 at 8 (the crate README states this envelope), and a long plank on two light
    // blocks rests.
    let half = Vec3::new(Fixed::HALF, Fixed::HALF, Fixed::HALF);
    for (ratio, substeps) in [(10, 4), (100, 8)] {
        let mut config = WorldConfig::default();
        config.allow_sleep = false;
        config.substeps = substeps;
        let mut world = World::new(config);
        ground(&mut world);
        crate_box(
            &mut world,
            Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO),
            half,
            Fixed::from_int(10),
        );
        let heavy = crate_box(
            &mut world,
            Vec3::new(Fixed::ZERO, f(3, 2), Fixed::ZERO),
            half,
            Fixed::from_int(10 * ratio),
        );
        let mut fastest = Fixed::ZERO;
        for step in 0..600 {
            world.step(dt());
            if step >= 120 {
                fastest = fastest.max(world.body(heavy).unwrap().linear_velocity().length());
            }
        }
        let y = world.body(heavy).unwrap().position().y;
        assert!(
            y > f(145, 100),
            "{ratio}:1: the heavy box sank to {}",
            y.to_f32()
        );
        assert!(
            fastest < f(1, 100),
            "{ratio}:1: the heavy box moved at {} m/s",
            fastest.to_f32()
        );
        // With sleeping allowed the pair comes to rest.
        let mut config = WorldConfig::default();
        config.substeps = substeps;
        let mut world = World::new(config);
        ground(&mut world);
        crate_box(
            &mut world,
            Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO),
            half,
            Fixed::from_int(10),
        );
        let heavy = crate_box(
            &mut world,
            Vec3::new(Fixed::ZERO, f(3, 2), Fixed::ZERO),
            half,
            Fixed::from_int(10 * ratio),
        );
        let mut slept = false;
        for _ in 0..180 {
            world.step(dt());
            slept |= world.body(heavy).unwrap().is_sleeping();
        }
        assert!(slept, "{ratio}:1: the pair never slept");
    }
    let mut config = WorldConfig::default();
    config.allow_sleep = false;
    let mut world = World::new(config);
    ground(&mut world);
    let block = Vec3::new(f(1, 4), f(1, 4), f(1, 4));
    crate_box(
        &mut world,
        Vec3::new(-f(8, 10), f(1, 4), Fixed::ZERO),
        block,
        Fixed::ONE,
    );
    crate_box(
        &mut world,
        Vec3::new(f(8, 10), f(1, 4), Fixed::ZERO),
        block,
        Fixed::ONE,
    );
    let plank = crate_box(
        &mut world,
        Vec3::new(Fixed::ZERO, f(6, 10), Fixed::ZERO),
        Vec3::new(f(12, 10), f(1, 10), f(4, 10)),
        Fixed::from_int(100),
    );
    let mut fastest = Fixed::ZERO;
    for step in 0..1200 {
        world.step(dt());
        if step >= 300 {
            fastest = fastest.max(world.body(plank).unwrap().linear_velocity().length());
        }
    }
    assert!(
        fastest < f(1, 100),
        "the plank moved at {} m/s",
        fastest.to_f32()
    );
}

/// Kinetic plus potential energy of `bodies` (gravity 9.81 m/s² along -Y), joules, as f64 for
/// the comparison only.
fn energy(world: &World, bodies: &[BodyHandle]) -> f64 {
    bodies
        .iter()
        .map(|b| {
            let body = world.body(*b).unwrap();
            let m = body.mass().to_f64();
            let v = body.linear_velocity().to_f32().map(f64::from);
            let w = body
                .rotation()
                .inverse_rotate(body.angular_velocity())
                .to_f32()
                .map(f64::from);
            let i = body.local_inertia();
            let ii = [
                i.cols[0].x.to_f64(),
                i.cols[1].y.to_f64(),
                i.cols[2].z.to_f64(),
            ];
            0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
                + 0.5 * (ii[0] * w[0] * w[0] + ii[1] * w[1] * w[1] + ii[2] * w[2] * w[2])
                + m * 9.81 * body.center_of_mass().y.to_f64()
        })
        .sum()
}

#[test]
fn a_heavy_body_sliding_on_a_light_one_adds_no_energy() {
    // A 100 kg crate (grippy) on a 1 kg board lying on the ground, set sliding at 3 m/s and
    // left to coast, then pushed: the board may be dragged along, never flung ahead of the
    // crate, and coasting the pair can only lose energy.
    for pushed in [false, true] {
        let mut config = WorldConfig::default();
        config.allow_sleep = false;
        let mut world = World::new(config);
        let g = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(g, &ColliderDesc::plane().with_friction(Fixed::HALF))
            .unwrap();
        let board = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
            Fixed::ZERO,
            f(25, 1000),
            Fixed::ZERO,
        )));
        world
            .create_collider(
                board,
                &ColliderDesc::cuboid(Vec3::new(Fixed::ONE, f(25, 1000), Fixed::ONE))
                    .with_mass(Fixed::ONE)
                    .with_friction(Fixed::HALF),
            )
            .unwrap();
        let crate_body = world.create_body(
            &BodyDesc::dynamic()
                .at(Vec3::new(Fixed::ZERO, f(55, 100), Fixed::ZERO))
                .with_velocity(
                    Vec3::new(Fixed::from_int(3), Fixed::ZERO, Fixed::ZERO),
                    Vec3::ZERO,
                ),
        );
        world
            .create_collider(
                crate_body,
                &ColliderDesc::cuboid(Vec3::new(f(4, 10), f(5, 10), f(4, 10)))
                    .with_mass(Fixed::from_int(100))
                    .with_friction(Fixed::from_int(2)),
            )
            .unwrap();
        let bodies = [board, crate_body];
        let start = energy(&world, &bodies);
        let (mut gain, mut fastest_board, mut fastest_crate) = (0.0f64, 0.0f32, 0.0f32);
        for _ in 0..180 {
            if pushed {
                // 60 % of the pair's weight, along +X.
                assert!(world.apply_force(
                    crate_body,
                    Vec3::new(
                        f(6, 10) * f(981, 100) * Fixed::from_int(101),
                        Fixed::ZERO,
                        Fixed::ZERO
                    )
                ));
            }
            world.step(dt());
            fastest_board = fastest_board.max(
                world
                    .body(board)
                    .unwrap()
                    .linear_velocity()
                    .length()
                    .to_f32(),
            );
            fastest_crate = fastest_crate.max(
                world
                    .body(crate_body)
                    .unwrap()
                    .linear_velocity()
                    .length()
                    .to_f32(),
            );
            gain = gain.max(energy(&world, &bodies) - start);
        }
        assert!(
            fastest_board <= fastest_crate + 0.5,
            "pushed {pushed}: the board ran at {fastest_board} m/s, the crate at {fastest_crate}"
        );
        if !pushed {
            assert!(gain < 1.0, "the coasting pair gained {gain} J");
        }
    }
}

#[test]
fn a_heavy_body_walking_over_a_light_board_leaves_it_in_place() {
    // An 80 kg upright capsule standing on a 2 kg board on a grippy floor walks along it: the
    // floor holds
    // the board (friction 0.75 on 82 kg) harder than the walker's feet can drag it
    // (0.5 on 80 kg).
    let mut config = WorldConfig::default();
    config.allow_sleep = false;
    let mut world = World::new(config);
    ground(&mut world);
    let board = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        f(25, 1000),
        Fixed::ZERO,
    )));
    world
        .create_collider(
            board,
            &ColliderDesc::cuboid(Vec3::new(Fixed::ONE, f(25, 1000), f(4, 10)))
                .with_mass(Fixed::from_int(2)),
        )
        .unwrap();
    let walker = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(-f(9, 10), f(96, 100), Fixed::ZERO))
            .with_locks(renew_rigid::AxisLocks::ALL_ANGULAR),
    );
    world
        .create_collider(
            walker,
            &ColliderDesc::capsule(f(6, 10), f(3, 10)).with_mass(Fixed::from_int(80)),
        )
        .unwrap();
    // Standing on the board, it walks to the far end (0.6 s at 3 m/s).
    for _ in 0..36 {
        let v = world.body(walker).unwrap().linear_velocity();
        assert!(world.set_linear_velocity(walker, Vec3::new(Fixed::from_int(3), v.y, Fixed::ZERO)));
        world.step(dt());
    }
    let moved = world.body(board).unwrap().position().length();
    assert!(
        moved < f(2, 10),
        "the board was dragged {} m",
        moved.to_f32()
    );
}
