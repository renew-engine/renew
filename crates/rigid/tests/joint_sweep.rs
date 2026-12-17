//! A sweep of jointed structures that stress the joint solve: closed loops, redundant joints
//! on one pair of bodies, long ropes and chains, heavy and light links mixed, and bodies
//! carrying many jointed children. Each runs for thousands of steps in a release build (a
//! few hundred in a debug build) and is held to bounds on energy and on joint separation.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::float_arithmetic,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, HeightField, JointDesc, JointKind, Limit, Shape, Spring,
    TriMesh, World, WorldConfig,
};
use std::sync::Arc;

fn f(x: f64) -> Fixed {
    Fixed::from_f64(x)
}

fn v3(x: f64, y: f64, z: f64) -> Vec3 {
    Vec3::new(f(x), f(y), f(z))
}

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

/// Steps of a long run: thousands in release builds, a few hundred in debug builds.
fn steps(release: u32, debug: u32) -> u32 {
    if cfg!(debug_assertions) {
        debug
    } else {
        release
    }
}

fn awake() -> WorldConfig {
    WorldConfig {
        allow_sleep: false,
        ..WorldConfig::default()
    }
}

fn dyn_box(world: &mut World, at: Vec3, half: Vec3, mass: f64) -> BodyHandle {
    let body = world.create_body(&BodyDesc::dynamic().at(at));
    world
        .create_collider(body, &ColliderDesc::cuboid(half).with_mass(f(mass)))
        .unwrap();
    body
}

/// Kinetic plus gravitational energy of the bodies, joules.
fn energy(world: &World, bodies: &[BodyHandle]) -> f64 {
    let g = -world.gravity().y.to_f64();
    let mut total = 0.0;
    for body in bodies {
        let b = world.body(*body).unwrap();
        let m = b.mass().to_f64();
        let v = b.linear_velocity().to_f32().map(f64::from);
        let w = b
            .rotation()
            .inverse_rotate(b.angular_velocity())
            .to_f32()
            .map(f64::from);
        let i = b.local_inertia();
        let i = [
            i.cols[0].x.to_f64(),
            i.cols[1].y.to_f64(),
            i.cols[2].z.to_f64(),
        ];
        total += 0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
        total += 0.5 * (i[0] * w[0] * w[0] + i[1] * w[1] * w[1] + i[2] * w[2] * w[2]);
        total += m * g * b.center_of_mass().y.to_f64();
    }
    total
}

fn max_speed(world: &World, bodies: &[BodyHandle]) -> f64 {
    bodies
        .iter()
        .map(|b| world.body(*b).unwrap().linear_velocity().length().to_f64())
        .fold(0.0, f64::max)
}

/// Steps `n` times; returns the largest energy above the start, joules.
fn worst_gain(world: &mut World, bodies: &[BodyHandle], n: u32) -> f64 {
    let start = energy(world, bodies);
    let mut worst = 0.0f64;
    for _ in 0..n {
        world.step(dt());
        worst = worst.max(energy(world, bodies) - start);
    }
    worst
}

/// Four 2 kg bars hinged into a closed square, turned 45° about the hinge axis, 3 m up.
fn four_bar(config: WorldConfig, ground: bool) -> (World, Vec<BodyHandle>) {
    let mut world = World::new(config);
    if ground {
        let floor = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(floor, &ColliderDesc::plane())
            .unwrap();
    }
    let tilt = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(45));
    let origin = v3(0.0, 3.0, 0.0);
    let centres = [(0.0, 0.5), (0.5, 0.0), (0.0, -0.5), (-0.5, 0.0)];
    let halves = [(0.5, 0.05), (0.05, 0.5), (0.5, 0.05), (0.05, 0.5)];
    let corners = [(0.5, 0.5), (0.5, -0.5), (-0.5, -0.5), (-0.5, 0.5)];
    let mut bars = Vec::new();
    for i in 0..4 {
        let at = origin + tilt.rotate(v3(centres[i].0, centres[i].1, 0.0));
        let bar = world.create_body(&BodyDesc::dynamic().at(at).rotated(tilt));
        let half = v3(halves[i].0, halves[i].1, 0.05);
        world
            .create_collider(bar, &ColliderDesc::cuboid(half).with_mass(f(2.0)))
            .unwrap();
        bars.push(bar);
    }
    // Hinge axis (frame X) along world Z.
    let axis = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(-90));
    let hinge = JointKind::Hinge {
        limit: None,
        motor: None,
        spring: None,
    };
    for i in 0..4 {
        let at = origin + tilt.rotate(v3(corners[i].0, corners[i].1, 0.0));
        world
            .create_joint(
                &JointDesc::new(bars[i], bars[(i + 1) % 4], hinge)
                    .at_world(&world, Transform3::new(at, axis)),
            )
            .unwrap();
    }
    (world, bars)
}

#[test]
fn a_closed_loop_of_hinges_dropped_on_the_ground_settles_without_gaining_energy() {
    // A closed loop has more joint rows than the bodies have freedoms: the rows are
    // redundant. They must share their load, not fight over it.
    for (label, hertz, substeps) in [
        ("default", 1000, 4),
        ("60 Hz", 60, 4),
        ("8 substeps", 1000, 8),
    ] {
        let config = WorldConfig {
            joint_hertz: Fixed::from_int(hertz),
            substeps,
            ..awake()
        };
        let (mut world, bars) = four_bar(config, true);
        let gain = worst_gain(&mut world, &bars, steps(3000, 400));
        assert!(gain < 1.0, "{label}: the loop gained {gain} J");
        let speed = max_speed(&world, &bars);
        assert!(speed < 0.5, "{label}: still moving at {speed} m/s");
        for bar in &bars {
            let y = world.body(*bar).unwrap().position().y.to_f64();
            assert!((-0.1..1.5).contains(&y), "{label}: a bar ended at y {y}");
        }
    }
}

#[test]
fn a_door_hung_on_two_ball_joints_reports_its_weight_and_holds() {
    // Two spherical joints 1.6 m apart make a hinge whose rows along the axis are redundant.
    let mut world = World::new(awake());
    let post = world.create_body(&BodyDesc::fixed());
    let door = dyn_box(&mut world, v3(0.5, 1.0, 0.0), v3(0.5, 1.0, 0.02), 10.0);
    let ball = JointKind::Spherical {
        cone: None,
        twist: None,
    };
    let mut joints = Vec::new();
    for y in [0.2, 1.8] {
        let desc = JointDesc::new(post, door, ball)
            .at_world(&world, Transform3::from_translation(v3(0.0, y, 0.0)))
            .with_break(Fixed::from_int(5000), Fixed::ZERO);
        joints.push(world.create_joint(&desc).unwrap());
    }
    world.set_angular_velocity(door, v3(0.0, 1.0, 0.0));
    let mut largest = 0.0f64;
    for _ in 0..steps(1800, 300) {
        world.step(dt());
        assert_eq!(world.joint_break_events().len(), 0, "a joint broke");
        for joint in &joints {
            largest = largest.max(world.joint(*joint).unwrap().applied_force().to_f64());
        }
    }
    // The door weighs 98 N; the pair of joints carries it (and the swing) between them.
    assert!(largest < 300.0, "a joint reported {largest} N");

    // Spun hard about the axis the two joints share, it neither gains energy nor comes loose.
    let mut world = World::new(awake());
    let post = world.create_body(&BodyDesc::fixed());
    let door = dyn_box(&mut world, v3(0.5, 1.0, 0.0), v3(0.5, 1.0, 0.02), 10.0);
    for y in [0.2, 1.8] {
        world
            .create_joint(
                &JointDesc::new(post, door, ball)
                    .at_world(&world, Transform3::from_translation(v3(0.0, y, 0.0))),
            )
            .unwrap();
    }
    world.set_angular_velocity(door, v3(0.0, 4.0, 0.0));
    let gain = worst_gain(&mut world, &[door], steps(1800, 300));
    assert!(gain < 0.5, "the spun door gained {gain} J");
    let hinge = world
        .body(door)
        .unwrap()
        .transform()
        .apply(v3(-0.5, 0.0, 0.0));
    assert!(
        (hinge - v3(0.0, 1.0, 0.0)).length().to_f64() < 0.01,
        "the door's hinge line moved to {:?}",
        hinge.to_f32()
    );
}

/// A rope of `n` capsule links of `mass` kg (alternating with `mass * ratio` kg), 0.2 m
/// apart, hanging straight down from a static point on spherical joints.
fn hanging_rope(config: WorldConfig, n: usize, mass: f64, ratio: f64) -> (World, Vec<BodyHandle>) {
    let mut world = World::new(config);
    let root = world.create_body(&BodyDesc::fixed().at(v3(0.0, 60.0, 0.0)));
    let group = world.new_collision_group();
    let mut previous = root;
    let mut links = Vec::new();
    for i in 0..n {
        let y = 60.0 - 0.2 * (i as f64 + 0.5);
        let link = world.create_body(&BodyDesc::dynamic().at(v3(0.0, y, 0.0)));
        let m = if i % 2 == 1 { mass * ratio } else { mass };
        world
            .create_collider(
                link,
                &ColliderDesc::capsule(f(0.06), f(0.03))
                    .with_mass(f(m))
                    .with_group(group),
            )
            .unwrap();
        let anchor = Transform3::from_translation(v3(0.0, 60.0 - 0.2 * i as f64, 0.0));
        let ball = JointKind::Spherical {
            cone: None,
            twist: None,
        };
        world
            .create_joint(&JointDesc::new(previous, link, ball).at_world(&world, anchor))
            .unwrap();
        previous = link;
        links.push(link);
    }
    (world, links)
}

/// The widest gap between consecutive links' joint ends, metres.
fn rope_gap(world: &World, links: &[BodyHandle]) -> f64 {
    let mut worst = 0.0f64;
    for pair in links.windows(2) {
        let a = world
            .body(pair[0])
            .unwrap()
            .transform()
            .apply(v3(0.0, -0.1, 0.0));
        let b = world
            .body(pair[1])
            .unwrap()
            .transform()
            .apply(v3(0.0, 0.1, 0.0));
        worst = worst.max((a - b).length().to_f64());
    }
    worst
}

#[test]
fn long_ropes_hold_together_when_their_end_is_pushed() {
    // (links, push at the free end in m/s, mass ratio of alternate links)
    let cases: &[(usize, f64, f64)] = if cfg!(debug_assertions) {
        &[(60, 1.0, 1.0)]
    } else {
        &[
            (60, 1.0, 1.0),
            (60, 5.0, 1.0),
            (100, 1.0, 1.0),
            (40, 3.0, 10.0),
            (40, 3.0, 100.0),
        ]
    };
    for &(n, kick, ratio) in cases {
        let (mut world, links) = hanging_rope(awake(), n, 0.2, ratio);
        for _ in 0..60 {
            world.step(dt());
        }
        world.set_linear_velocity(*links.last().unwrap(), v3(kick, 0.0, 0.0));
        let start = energy(&world, &links);
        let mut gap = 0.0f64;
        let mut gain = 0.0f64;
        for _ in 0..steps(2400, 200) {
            world.step(dt());
            gap = gap.max(rope_gap(&world, &links));
            gain = gain.max(energy(&world, &links) - start);
        }
        assert!(
            gap < 0.01,
            "{n} links (mass ratio {ratio}) pushed at {kick} m/s: joints opened {gap} m"
        );
        // The energy counted here leaves out what the stretched joints store, which a heavy
        // rope gives back as it bounces: allow that (about 40 J for 400 kg on 100:1 links),
        // and nothing like a runaway.
        let weight: f64 = links
            .iter()
            .map(|l| world.body(*l).unwrap().mass().to_f64() * 9.81)
            .sum();
        let allowed = if ratio > 1.0 {
            0.002 * weight * 0.2 * n as f64
        } else {
            0.05
        };
        assert!(
            gain < allowed,
            "{n} links (mass ratio {ratio}) pushed at {kick} m/s gained {gain} J"
        );
    }
}

#[test]
fn a_chain_released_horizontal_swings_down_without_gaining_energy() {
    // Links 0.2 m apart laid out along +X from a static root, released.
    let n = if cfg!(debug_assertions) { 20 } else { 40 };
    let mut world = World::new(awake());
    let root = world.create_body(&BodyDesc::fixed().at(v3(0.0, 60.0, 0.0)));
    let group = world.new_collision_group();
    let lying = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
    let mut previous = root;
    let mut links = Vec::new();
    for i in 0..n {
        let link =
            world.create_body(&BodyDesc::dynamic().at(v3(0.2 * (f64::from(i) + 0.5), 60.0, 0.0)));
        world
            .create_collider(
                link,
                &ColliderDesc::capsule(f(0.06), f(0.03))
                    .at(Transform3::new(Vec3::ZERO, lying))
                    .with_mass(f(0.2))
                    .with_group(group),
            )
            .unwrap();
        let anchor = Transform3::from_translation(v3(0.2 * f64::from(i), 60.0, 0.0));
        let ball = JointKind::Spherical {
            cone: None,
            twist: None,
        };
        world
            .create_joint(&JointDesc::new(previous, link, ball).at_world(&world, anchor))
            .unwrap();
        previous = link;
        links.push(link);
    }
    let start = energy(&world, &links);
    let mut gain = 0.0f64;
    let mut gap = 0.0f64;
    for _ in 0..steps(1800, 240) {
        world.step(dt());
        gain = gain.max(energy(&world, &links) - start);
        for pair in links.windows(2) {
            let a = world
                .body(pair[0])
                .unwrap()
                .transform()
                .apply(v3(0.1, 0.0, 0.0));
            let b = world
                .body(pair[1])
                .unwrap()
                .transform()
                .apply(v3(-0.1, 0.0, 0.0));
            gap = gap.max((a - b).length().to_f64());
        }
    }
    // The fall releases n * 0.2 kg * g * (up to 8 m): hundreds of joules. None may be gained.
    assert!(gain < 1.0, "{n} links gained {gain} J");
    assert!(gap < 0.05, "{n} links: joints opened {gap} m");
}

/// A 20 kg box hanging from a ball joint with `n` 0.5 kg blocks jointed to it on a ring of
/// radius `ring`. With `group` the blocks share a no-collision group, so a ring too tight for
/// them (where neighbours overlap) is allowed.
fn hub(n: usize, welded: bool, ring: f64, group: bool) -> (World, Vec<BodyHandle>) {
    let mut world = World::new(awake());
    let anchor = world.create_body(&BodyDesc::fixed().at(v3(0.0, 10.0, 0.0)));
    let hub = dyn_box(&mut world, v3(0.0, 9.0, 0.0), v3(0.3, 0.3, 0.3), 20.0);
    let ball = JointKind::Spherical {
        cone: None,
        twist: None,
    };
    world
        .create_joint(
            &JointDesc::new(anchor, hub, ball)
                .at_world(&world, Transform3::from_translation(v3(0.0, 10.0, 0.0))),
        )
        .unwrap();
    let group = if group {
        world.new_collision_group()
    } else {
        0
    };
    let mut bodies = vec![hub];
    for i in 0..n {
        let (s, c) = Angle::from_turn_ratio(i as i32, n as i32).sin_cos();
        let (c, s) = (c.to_f64(), s.to_f64());
        let block = world.create_body(&BodyDesc::dynamic().at(v3(c * ring, 9.0, s * ring)));
        let shape = ColliderDesc::cuboid(v3(0.05, 0.05, 0.05)).with_mass(f(0.5));
        world
            .create_collider(block, &shape.with_group(group))
            .unwrap();
        let kind = if welded { JointKind::Fixed } else { ball };
        world
            .create_joint(&JointDesc::new(hub, block, kind).at_world(
                &world,
                Transform3::from_translation(v3(c * 0.3, 9.0, s * 0.3)),
            ))
            .unwrap();
        bodies.push(block);
    }
    (world, bodies)
}

#[test]
fn a_body_carrying_many_jointed_children_rests_and_spins_steadily() {
    // (children, welded, ring radius, children in one no-collision group): on a ring of 1 m
    // the 63 blocks overlap their neighbours, which their group allows.
    let cases: &[(usize, bool, f64, bool)] = if cfg!(debug_assertions) {
        &[(24, true, 2.0, false)]
    } else {
        &[
            (63, true, 2.0, false),
            (100, false, 2.5, false),
            (63, true, 1.0, true),
        ]
    };
    for &(n, welded, ring, group) in cases {
        let (mut world, bodies) = hub(n, welded, ring, group);
        let gain = worst_gain(&mut world, &bodies, steps(600, 60));
        assert!(
            gain < 0.5,
            "{n} children (welded {welded}) released gained {gain} J"
        );
        // Welded children are still; ball-jointed ones hang out sideways and swing down,
        // which only the energy bound above judges.
        if welded {
            let speed = max_speed(&world, &bodies);
            assert!(
                speed < 0.1,
                "{n} welded children at rest moved at {speed} m/s"
            );
        }

        let (mut world, bodies) = hub(n, welded, ring, group);
        world.set_angular_velocity(bodies[0], v3(0.0, 2.0, 0.0));
        let gain = worst_gain(&mut world, &bodies, steps(600, 60));
        assert!(
            gain < 1.0,
            "{n} children (welded {welded}) spun gained {gain} J"
        );
    }
}

#[test]
fn a_long_welded_chain_holds_its_shape() {
    // 65 links welded end to end (390 joint rows in one group) off a wall.
    let n = if cfg!(debug_assertions) { 20 } else { 65 };
    let mut world = World::new(awake());
    let wall = world.create_body(&BodyDesc::fixed().at(v3(0.0, 20.0, 0.0)));
    let mut previous = wall;
    let mut links = Vec::new();
    for i in 0..n {
        let link = dyn_box(
            &mut world,
            v3(0.2 * (f64::from(i) + 0.5), 20.0, 0.0),
            v3(0.1, 0.03, 0.03),
            0.2,
        );
        world
            .create_joint(&JointDesc::new(previous, link, JointKind::Fixed).at_world(
                &world,
                Transform3::from_translation(v3(0.2 * f64::from(i), 20.0, 0.0)),
            ))
            .unwrap();
        previous = link;
        links.push(link);
    }
    let gain = worst_gain(&mut world, &links, steps(1800, 120));
    assert!(gain < 1.0, "the welded chain gained {gain} J");
    // A 13 m chain of light links is a flexible rod: it may still be swinging after half a
    // minute, but it never gains energy and its welds stay closed.
    let mut gap = 0.0f64;
    for pair in links.windows(2) {
        let a = world
            .body(pair[0])
            .unwrap()
            .transform()
            .apply(v3(0.1, 0.0, 0.0));
        let b = world
            .body(pair[1])
            .unwrap()
            .transform()
            .apply(v3(-0.1, 0.0, 0.0));
        gap = gap.max((a - b).length().to_f64());
    }
    assert!(gap < 0.01, "a weld opened {gap} m");
}

#[test]
fn negative_spring_coefficients_are_taken_as_zero() {
    // A 2 kg, 1 m bar on a hinge with a negative spring, in zero gravity, tapped.
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    let post = world.create_body(&BodyDesc::fixed());
    let bar = dyn_box(&mut world, v3(0.5, 0.0, 0.0), v3(0.5, 0.05, 0.05), 2.0);
    let spring = Spring {
        stiffness: Fixed::from_int(-500),
        damping: Fixed::from_int(50),
    };
    let axis = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90)); // frame X = world Y
    world
        .create_joint(
            &JointDesc::new(
                post,
                bar,
                JointKind::Hinge {
                    limit: None,
                    motor: None,
                    spring: Some((spring, Fixed::ZERO)),
                },
            )
            .at_world(&world, Transform3::new(Vec3::ZERO, axis)),
        )
        .unwrap();
    world.set_angular_velocity(bar, v3(0.0, 0.1, 0.0));
    for _ in 0..steps(600, 120) {
        world.step(dt());
        let w = world
            .body(bar)
            .unwrap()
            .angular_velocity()
            .length()
            .to_f64();
        assert!(w <= 0.11, "the bar sped up to {w} rad/s");
    }
}

#[test]
fn a_hinge_limit_holds_however_fast_the_joint_turns() {
    // A 5 kg door hinged about world Y at its edge, limits ±1.5 rad, zero gravity, set
    // turning at up to 90 rad/s (1.5 rad per step) with no damping.
    for speed in [30, 45, 60, 75, 90] {
        let mut world = World::new(awake());
        world.set_gravity(Vec3::ZERO);
        let post = world.create_body(&BodyDesc::fixed());
        let w = f64::from(speed);
        let door = world.create_body(
            &BodyDesc::dynamic()
                .at(v3(0.5, 0.0, 0.0))
                .with_velocity(v3(0.0, 0.0, -w * 0.5), v3(0.0, w, 0.0))
                .with_damping(Fixed::ZERO, Fixed::ZERO),
        );
        world
            .create_collider(
                door,
                &ColliderDesc::cuboid(v3(0.5, 1.0, 0.025)).with_mass(f(5.0)),
            )
            .unwrap();
        let axis = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90)); // frame X = world Y
        world
            .create_joint(
                &JointDesc::new(
                    post,
                    door,
                    JointKind::Hinge {
                        limit: Some(Limit::symmetric(f(1.5))),
                        motor: None,
                        spring: None,
                    },
                )
                .at_world(&world, Transform3::new(Vec3::ZERO, axis)),
            )
            .unwrap();
        for _ in 0..300 {
            world.step(dt());
            let x = world.body(door).unwrap().rotation().rotate(Vec3::X);
            // Within the ±1.6 rad band exactly when cos(angle) > cos(1.6) = -0.0292.
            let cos = x.x.to_f64();
            assert!(
                cos > -0.0292,
                "at {speed} rad/s the door passed 1.6 rad (cos {cos})"
            );
        }
    }
}

#[test]
fn a_cylinder_of_zero_height_is_refused() {
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(&BodyDesc::dynamic());
    assert!(
        world
            .create_collider(body, &ColliderDesc::cylinder(Fixed::ZERO, f(0.5)))
            .is_err()
    );
    // A capsule of zero half height is a sphere and stays valid.
    assert!(
        world
            .create_collider(body, &ColliderDesc::capsule(Fixed::ZERO, f(0.5)))
            .is_ok()
    );
}

#[test]
fn joints_at_the_largest_parameters_step_without_overflow() {
    // Every spring and drive coefficient at the top of the number range, in a group with
    // an ordinary chain: the step must not overflow (debug builds check every operation).
    let mut world = World::new(awake());
    let post = world.create_body(&BodyDesc::fixed());
    let mut previous = post;
    for i in 0..4 {
        let link = dyn_box(
            &mut world,
            v3(0.4 * f64::from(i + 1), 0.0, 0.0),
            v3(0.18, 0.06, 0.06),
            1.0,
        );
        let spring = Spring {
            stiffness: Fixed::MAX,
            damping: Fixed::MAX,
        };
        let axis = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(-90));
        world
            .create_joint(
                &JointDesc::new(
                    previous,
                    link,
                    JointKind::Hinge {
                        limit: Some(Limit::new(Fixed::MIN, Fixed::MAX)),
                        motor: None,
                        spring: Some((spring, Fixed::MAX)),
                    },
                )
                .at_world(
                    &world,
                    Transform3::new(v3(0.4 * f64::from(i + 1) - 0.2, 0.0, 0.0), axis),
                ),
            )
            .unwrap();
        previous = link;
    }
    for _ in 0..30 {
        world.step(dt());
    }
}

/// A one-sided 4 × 4 m square at height `y`, its front facing +Y.
fn platform(world: &mut World, y: f64) {
    let vertices = vec![
        v3(-2.0, y, -2.0),
        v3(2.0, y, -2.0),
        v3(2.0, y, 2.0),
        v3(-2.0, y, 2.0),
    ];
    let mesh = TriMesh::new(vertices, &[[0, 2, 1], [0, 3, 2]]).unwrap();
    let body = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(body, &ColliderDesc::new(Shape::Mesh(Arc::new(mesh))))
        .unwrap();
}

#[test]
fn a_one_sided_surface_lets_through_what_reaches_it_from_behind() {
    // A capsule thrown up through a one-way platform at 2 m whose top reaches past it, then
    // falls back: it must not be caught straddling the platform.
    let mut world = World::new(awake());
    platform(&mut world, 2.0);
    let capsule = world.create_body(&BodyDesc::dynamic().at(v3(0.0, 0.8, 0.0)));
    world
        .create_collider(capsule, &ColliderDesc::capsule(f(0.5), f(0.3)))
        .unwrap();
    world.set_linear_velocity(capsule, v3(0.0, 4.2, 0.0));
    for _ in 0..120 {
        world.step(dt());
    }
    let y = world.body(capsule).unwrap().position().y.to_f64();
    assert!(y < 0.0, "the capsule was held under the platform at y {y}");

    // A box resting 0.3 m through the platform from below, in zero gravity, stays put.
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    platform(&mut world, 2.0);
    let block = dyn_box(&mut world, v3(0.0, 1.8, 0.0), v3(0.5, 0.5, 0.5), 1.0);
    for _ in 0..60 {
        world.step(dt());
    }
    let y = world.body(block).unwrap().position().y.to_f64();
    assert!(
        y < 1.85,
        "the box was pulled up through the platform to y {y}"
    );

    // Dropped from above, the same platform still catches a ball and a thin plank.
    let mut world = World::new(awake());
    platform(&mut world, 2.0);
    let ball = world.create_body(&BodyDesc::dynamic().at(v3(0.0, 4.0, 0.0)));
    world
        .create_collider(ball, &ColliderDesc::sphere(f(0.05)))
        .unwrap();
    world.set_linear_velocity(ball, v3(0.0, -20.0, 0.0));
    let plank = dyn_box(&mut world, v3(1.0, 2.5, 0.0), v3(0.5, 0.005, 0.1), 0.5);
    for _ in 0..180 {
        world.step(dt());
    }
    let ball_y = world.body(ball).unwrap().position().y.to_f64();
    let plank_y = world.body(plank).unwrap().position().y.to_f64();
    assert!(
        (1.95..2.1).contains(&ball_y),
        "the ball ended at y {ball_y}"
    );
    assert!(
        (1.99..2.1).contains(&plank_y),
        "the plank ended at y {plank_y}"
    );
}

#[test]
fn a_ball_past_the_border_of_a_height_field_falls_off() {
    // A flat 4 × 4 m field; a ball of radius 0.5 whose centre is 0.1 m past its +X border.
    let mut world = World::new(awake());
    let field = HeightField::new(5, 5, Vec3::splat(Fixed::ONE), vec![Fixed::ZERO; 25]).unwrap();
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(
            ground,
            &ColliderDesc::new(Shape::HeightField(Arc::new(field))),
        )
        .unwrap();
    let ball = world.create_body(&BodyDesc::dynamic().at(v3(4.1, 0.495, 2.0)));
    world
        .create_collider(ball, &ColliderDesc::sphere(f(0.5)))
        .unwrap();
    for _ in 0..120 {
        world.step(dt());
    }
    let y = world.body(ball).unwrap().position().y.to_f64();
    assert!(y < -1.0, "the ball was held up past the border at y {y}");
}
