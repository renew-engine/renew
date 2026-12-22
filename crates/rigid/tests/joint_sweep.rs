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

#[test]
fn long_ropes_released_horizontal_hold_together_at_the_default_substeps() {
    // 60 and 100 light links released from horizontal. The free end whips through at tens
    // of metres per second and its links turn at the speed cap; the joints near it may
    // open for a moment while that lasts, but the rope must not tear, and once the whip has
    // passed every joint must be closed again.
    let lengths: &[usize] = if cfg!(debug_assertions) {
        &[60]
    } else {
        &[60, 100]
    };
    for &n in lengths {
        let mut world = World::new(awake());
        let root = world.create_body(&BodyDesc::fixed().at(v3(0.0, 60.0, 0.0)));
        let group = world.new_collision_group();
        let lying = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
        let mut previous = root;
        let mut links = Vec::new();
        for i in 0..n {
            let link =
                world.create_body(&BodyDesc::dynamic().at(v3(0.2 * (i as f64 + 0.5), 60.0, 0.0)));
            world
                .create_collider(
                    link,
                    &ColliderDesc::capsule(f(0.06), f(0.03))
                        .at(Transform3::new(Vec3::ZERO, lying))
                        .with_mass(f(0.2))
                        .with_group(group),
                )
                .unwrap();
            let anchor = Transform3::from_translation(v3(0.2 * i as f64, 60.0, 0.0));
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
        let (mut gain, mut worst, mut settled) = (0.0f64, 0.0f64, 0.0f64);
        let total = steps(600, 240);
        for step in 0..total {
            world.step(dt());
            gain = gain.max(energy(&world, &links) - start);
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
            worst = worst.max(gap);
            if step + 60 >= total {
                settled = settled.max(gap);
            }
        }
        assert!(gain < 1.0, "{n} links gained {gain} J");
        // Before the bounded correction a 60-link rope tore by 23 m, a 100-link one by 27 m.
        assert!(worst < 0.3, "{n} links: joints opened {worst} m");
        assert!(
            settled < 0.06,
            "{n} links: still open by {settled} m at the end"
        );
    }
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

#[test]
fn short_links_and_a_moderate_end_weight_hold_together_at_the_default_substeps() {
    // The supported envelope beyond 0.2 m links of equal mass (see the crate README): 30 links
    // of 5 cm and 50 g, and 60 links of 0.2 m with a 4 kg (20:1) weight at the free end, both
    // released from horizontal.
    for (n, link, mass, end) in [(30usize, 0.05f64, 0.05f64, 0.05f64), (60, 0.2, 0.2, 4.0)] {
        let mut world = World::new(awake());
        let root = world.create_body(&BodyDesc::fixed().at(v3(0.0, 60.0, 0.0)));
        let group = world.new_collision_group();
        let lying = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
        let mut previous = root;
        let mut links = Vec::new();
        for i in 0..n {
            let link_body =
                world.create_body(&BodyDesc::dynamic().at(v3(link * (i as f64 + 0.5), 60.0, 0.0)));
            let m = if i + 1 == n { end } else { mass };
            world
                .create_collider(
                    link_body,
                    &ColliderDesc::capsule(f(link * 0.3), f(link * 0.15))
                        .at(Transform3::new(Vec3::ZERO, lying))
                        .with_mass(f(m))
                        .with_group(group),
                )
                .unwrap();
            let anchor = Transform3::from_translation(v3(link * i as f64, 60.0, 0.0));
            let ball = JointKind::Spherical {
                cone: None,
                twist: None,
            };
            world
                .create_joint(&JointDesc::new(previous, link_body, ball).at_world(&world, anchor))
                .unwrap();
            previous = link_body;
            links.push(link_body);
        }
        let start = energy(&world, &links);
        let (mut gain, mut worst) = (0.0f64, 0.0f64);
        for _ in 0..steps(600, 240) {
            world.step(dt());
            gain = gain.max(energy(&world, &links) - start);
            for pair in links.windows(2) {
                let a = world
                    .body(pair[0])
                    .unwrap()
                    .transform()
                    .apply(v3(link / 2.0, 0.0, 0.0));
                let b = world
                    .body(pair[1])
                    .unwrap()
                    .transform()
                    .apply(v3(-link / 2.0, 0.0, 0.0));
                worst = worst.max((a - b).length().to_f64());
            }
        }
        assert!(gain < 1.0, "{n} links of {link} m gained {gain} J");
        assert!(
            worst < 0.06,
            "{n} links of {link} m: joints opened {worst} m"
        );
    }
}

/// Angular momentum about the origin of the bodies, kg·m²/s.
fn angular_momentum(world: &World, bodies: &[BodyHandle]) -> [f64; 3] {
    let mut total = [0.0f64; 3];
    for body in bodies {
        let b = world.body(*body).unwrap();
        let m = b.mass().to_f64();
        let x = b.center_of_mass().to_f32().map(f64::from);
        let v = b.linear_velocity().to_f32().map(f64::from);
        // Spin: R (I_local (Rᵀ w)).
        let local_w = b.rotation().inverse_rotate(b.angular_velocity());
        let i = b.local_inertia();
        let local_l = Vec3::new(
            i.cols[0].x * local_w.x + i.cols[1].x * local_w.y + i.cols[2].x * local_w.z,
            i.cols[0].y * local_w.x + i.cols[1].y * local_w.y + i.cols[2].y * local_w.z,
            i.cols[0].z * local_w.x + i.cols[1].z * local_w.y + i.cols[2].z * local_w.z,
        );
        let spin = b.rotation().rotate(local_l).to_f32().map(f64::from);
        let orbit = [
            x[1] * v[2] - x[2] * v[1],
            x[2] * v[0] - x[0] * v[2],
            x[0] * v[1] - x[1] * v[0],
        ];
        for k in 0..3 {
            total[k] += m * orbit[k] + spin[k];
        }
    }
    total
}

#[test]
fn a_jointed_assembly_spinning_freely_keeps_its_angular_momentum() {
    // Zero gravity, no damping, everything set turning as one rigid body about the vertical
    // axis through the origin: two 1 kg bars welded end to end, the same bars on a ball
    // joint and on a hinge along the spin axis, two of them on a rod between their centres,
    // and a 20 kg wheel on a fixed axle at the origin, 5 cm off the wheel's centre (its
    // angular momentum about the axle is kept). A jointed assembly used to lose half its
    // spin in two seconds while a single body kept all of it.
    for spin in [20.0, 60.0] {
        for case in 0..5 {
            let mut world = World::new(awake());
            world.set_gravity(Vec3::ZERO);
            let mut bodies = Vec::new();
            if case == 4 {
                let axle = world.create_body(&BodyDesc::fixed());
                let wheel = world.create_body(&BodyDesc::dynamic().at(v3(0.05, 0.0, 0.0)));
                let upright = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(90));
                world
                    .create_collider(
                        wheel,
                        &ColliderDesc::cylinder(f(0.1), f(0.4))
                            .at(Transform3::new(Vec3::ZERO, upright))
                            .with_mass(f(20.0)),
                    )
                    .unwrap();
                // Hinge axis (frame X) along world Y.
                let frame = Transform3::new(
                    Vec3::ZERO,
                    Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90)),
                );
                let hinge = JointKind::Hinge {
                    limit: None,
                    motor: None,
                    spring: None,
                };
                world
                    .create_joint(&JointDesc::new(axle, wheel, hinge).at_world(&world, frame))
                    .unwrap();
                bodies.push(wheel);
            } else {
                let a = dyn_box(&mut world, v3(-0.2, 0.0, 0.0), v3(0.2, 0.05, 0.05), 1.0);
                let b = dyn_box(&mut world, v3(0.2, 0.0, 0.0), v3(0.2, 0.05, 0.05), 1.0);
                let kind = match case {
                    0 => JointKind::Fixed,
                    1 => JointKind::Spherical {
                        cone: None,
                        twist: None,
                    },
                    2 => JointKind::Hinge {
                        limit: None,
                        motor: None,
                        spring: None,
                    },
                    _ => JointKind::Distance {
                        min: f(0.4),
                        max: f(0.4),
                        spring: None,
                    },
                };
                let desc = if case == 3 {
                    JointDesc::new(a, b, kind).with_anchors(Vec3::ZERO, Vec3::ZERO)
                } else {
                    let axis = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
                    JointDesc::new(a, b, kind).at_world(&world, Transform3::new(Vec3::ZERO, axis))
                };
                world.create_joint(&desc).unwrap();
                bodies.extend([a, b]);
            }
            for body in &bodies {
                world.set_damping(*body, Fixed::ZERO, Fixed::ZERO);
                let at = world.body(*body).unwrap().center_of_mass();
                world.set_angular_velocity(*body, v3(0.0, spin, 0.0));
                world.set_linear_velocity(*body, v3(0.0, spin, 0.0).cross(at));
            }
            let start = angular_momentum(&world, &bodies)[1];
            for _ in 0..steps(120, 30) {
                world.step(dt());
            }
            let end = angular_momentum(&world, &bodies)[1];
            assert!(
                (end / start - 1.0).abs() < 0.01,
                "case {case} spun at {spin} rad/s: angular momentum {start} -> {end}"
            );
            let turning = world.body(bodies[0]).unwrap().angular_velocity().y.to_f64();
            assert!(
                turning > 0.9 * spin,
                "case {case} spun at {spin} rad/s turns at {turning} rad/s"
            );
        }
    }
}

#[test]
fn a_lightly_pushed_hanging_rope_swings_no_higher_than_it_was_pushed() {
    // A rope whose links turned slowly enough to keep the rows of the start of the step in
    // some steps and not in others gained energy at every switch: pushed at 0.1 m/s (a
    // millijoule), a hanging rope of 20 links swung up to many times that.
    let (mut world, links) = hanging_rope(awake(), 20, 0.2, 1.0);
    for _ in 0..60 {
        world.step(dt());
    }
    world.set_linear_velocity(*links.last().unwrap(), v3(0.1, 0.0, 0.0));
    let gain = worst_gain(&mut world, &links, steps(2400, 600));
    assert!(
        gain < 0.0005,
        "the rope gained {gain} J from a 0.001 J push"
    );
}

#[test]
fn welded_parts_that_overlap_move_as_one_piece() {
    // 63 blocks welded round a hub on a ring of 1 m overlap their neighbours, and nothing
    // keeps them from colliding with each other. Solved as joints, their contacts fought the
    // stiff welds through the hub until it blew apart within a few steps; welded together
    // they are one rigid body, hanging still or spinning on its ball joint.
    let (mut world, bodies) = hub(63, true, 1.0, false);
    let gain = worst_gain(&mut world, &bodies, steps(600, 120));
    assert!(gain < 0.01, "released, the welded hub gained {gain} J");
    let speed = max_speed(&world, &bodies);
    assert!(speed < 0.01, "at rest its parts move at {speed} m/s");
    let (mut world, bodies) = hub(63, true, 1.0, false);
    for body in &bodies {
        let at = world.body(*body).unwrap().center_of_mass() - v3(0.0, 9.0, 0.0);
        world.set_damping(*body, Fixed::ZERO, Fixed::ZERO);
        world.set_angular_velocity(*body, v3(0.0, 3.0, 0.0));
        world.set_linear_velocity(*body, v3(0.0, 3.0, 0.0).cross(at));
    }
    let gain = worst_gain(&mut world, &bodies, steps(600, 120));
    assert!(gain < 0.01, "spun, the welded hub gained {gain} J");
    let spin = world.body(bodies[0]).unwrap().angular_velocity().y.to_f64();
    assert!(spin > 2.9, "spun at 3 rad/s it turns at {spin} rad/s");
}

#[test]
fn welded_parts_part_when_the_weld_is_removed_and_a_breakable_weld_still_breaks() {
    // Two 1 kg bars welded end to end and spun in zero gravity turn as one; with the weld
    // removed each flies off along its own path.
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    let a = dyn_box(&mut world, v3(-0.2, 0.0, 0.0), v3(0.2, 0.05, 0.05), 1.0);
    let b = dyn_box(&mut world, v3(0.2, 0.0, 0.0), v3(0.2, 0.05, 0.05), 1.0);
    let weld = world
        .create_joint(
            &JointDesc::new(a, b, JointKind::Fixed).at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    for body in [a, b] {
        let at = world.body(body).unwrap().center_of_mass();
        world.set_angular_velocity(body, v3(0.0, 5.0, 0.0));
        world.set_linear_velocity(body, v3(0.0, 5.0, 0.0).cross(at));
    }
    for _ in 0..30 {
        world.step(dt());
    }
    let apart = |world: &World| {
        (world.body(b).unwrap().center_of_mass() - world.body(a).unwrap().center_of_mass())
            .length()
            .to_f64()
    };
    assert!(
        (apart(&world) - 0.4).abs() < 0.001,
        "welded: {} apart",
        apart(&world)
    );
    assert!(world.remove_joint(weld));
    for _ in 0..60 {
        world.step(dt());
    }
    assert!(
        apart(&world) > 1.0,
        "unwelded: only {} apart",
        apart(&world)
    );

    // A weld must still break under a load past its threshold.
    let mut world = World::new(awake());
    let a = dyn_box(&mut world, v3(0.0, 5.0, 0.0), v3(0.2, 0.2, 0.2), 1.0);
    let b = dyn_box(&mut world, v3(0.0, 4.6, 0.0), v3(0.2, 0.2, 0.2), 10.0);
    let anchor = world.create_body(&BodyDesc::fixed().at(v3(0.0, 5.2, 0.0)));
    world
        .create_joint(
            &JointDesc::new(anchor, a, JointKind::Fixed)
                .at_world(&world, Transform3::from_translation(v3(0.0, 5.2, 0.0))),
        )
        .unwrap();
    let weak = world
        .create_joint(
            &JointDesc::new(a, b, JointKind::Fixed)
                .at_world(&world, Transform3::from_translation(v3(0.0, 4.8, 0.0)))
                .with_break(f(50.0), Fixed::ZERO),
        )
        .unwrap();
    for _ in 0..30 {
        world.step(dt());
    }
    assert!(
        world.joint(weak).unwrap().is_broken(),
        "98 N on a 50 N weld"
    );
}

#[test]
fn a_heavy_weight_cannot_tear_a_swung_rope_or_retime_a_free_body() {
    // This is a separate weight, beyond the last capsule. In the old
    // solve, the gaps grew without bound while the weight was swinging.
    for (count, mass) in [(20, 50.0), (40, 200.0), (10, 1000.0)] {
        let (mut world, mut links) = hanging_rope(awake(), count, 0.2, 1.0);
        let y = 60.0 - 0.2 * count as f64;
        let weight = world.create_body(&BodyDesc::dynamic().at(v3(0., y - 0.1, 0.)));
        world
            .create_collider(weight, &ColliderDesc::sphere(f(0.1)).with_mass(f(mass)))
            .unwrap();
        let desc = JointDesc::new(
            *links.last().unwrap(),
            weight,
            JointKind::Spherical {
                cone: None,
                twist: None,
            },
        )
        .at_world(&world, Transform3::from_translation(v3(0., y, 0.)));
        world.create_joint(&desc).unwrap();
        links.push(weight);
        world.set_linear_velocity(weight, v3(3., 0., 0.));
        let mut control = World::new(awake());
        let drop = BodyDesc::dynamic().at(v3(20., 100., 1.));
        let free = world.create_body(&drop);
        let reference = control.create_body(&drop);
        let initial = energy(&world, &links);
        let mut worst = 0.0f64;
        let mut gain = 0.0f64;
        for _ in 0..steps(600, 120) {
            world.step(dt());
            control.step(dt());
            worst = worst.max(rope_gap(&world, &links));
            gain = gain.max(energy(&world, &links) - initial);
            assert_eq!(
                world.body(free).unwrap().transform(),
                control.body(reference).unwrap().transform()
            );
        }
        assert!(worst < 0.015, "{mass} kg, gap {worst}");
        assert!(gain < 0.02 * mass, "{mass} kg, gained {gain} J");
    }
}

#[test]
fn parallel_welds_share_the_load_then_a_single_weld_breaks() {
    // Two 1 kg blocks, free in zero gravity. Pull one with 100 N.
    // They accelerate together at 50 m/s² so the welds transmit 50 N.
    // In a loop the reaction splits between the parallel paths.
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    let a = dyn_box(&mut world, v3(-0.2, 0., 0.), v3(0.1, 0.1, 0.1), 1.);
    let b = dyn_box(&mut world, v3(0.2, 0., 0.), v3(0.1, 0.1, 0.1), 1.);
    let mut welds = Vec::new();
    for (from, to) in [(a, b), (b, a)] {
        welds.push(
            world
                .create_joint(
                    &JointDesc::new(from, to, JointKind::Fixed)
                        .at_world(&world, Transform3::IDENTITY)
                        .with_break(f(30.), f(1.)),
                )
                .unwrap(),
        );
    }
    world.apply_force(a, v3(-100., 0., 0.));
    world.step(dt());
    for &w in &welds {
        let weld = world.joint(w).unwrap();
        assert!(!weld.is_broken());
        assert!(
            (weld.applied_force() - f(25.)).abs() < f(0.1),
            "{:?}",
            weld.applied_force()
        );
        assert_eq!(weld.applied_torque(), Fixed::ZERO);
    }
    assert!(world.remove_joint(welds[0]));
    world.apply_force(b, v3(100., 0., 0.));
    world.step(dt());
    assert_eq!(world.joint_break_events(), &[welds[1]]);
    assert!((world.joint(welds[1]).unwrap().applied_force() - f(50.)).abs() < f(0.1));
    let before = world.body(b).unwrap().position().x - world.body(a).unwrap().position().x;
    world.apply_force(b, v3(100., 0., 0.));
    world.step(dt());
    assert!(world.body(b).unwrap().position().x - world.body(a).unwrap().position().x > before);
}

#[test]
fn breakable_welds_report_torque_at_the_weld_and_split_on_impact() {
    for impact in [false, true] {
        let mut world = World::new(awake());
        world.set_gravity(Vec3::ZERO);
        let a = dyn_box(&mut world, v3(-0.2, 0.1, 0.), v3(0.1, 0.1, 0.1), 1.);
        let b = dyn_box(&mut world, v3(0.2, 0.1, 0.), v3(0.1, 0.1, 0.1), 1.);
        let weld = world
            .create_joint(
                &JointDesc::new(a, b, JointKind::Fixed)
                    .at_world(&world, Transform3::from_translation(v3(0., 0.1, 0.)))
                    .with_break(
                        if impact { f(2.) } else { Fixed::ZERO },
                        if impact { Fixed::ZERO } else { f(0.5) },
                    ),
            )
            .unwrap();
        if impact {
            // Strike only a, so the floor impulse must also accelerate b.
            let fixed = world.create_body(&BodyDesc::fixed().at(v3(-0.2, -0.1, 0.)));
            world
                .create_collider(
                    fixed,
                    &ColliderDesc::cuboid(v3(0.1, 0.1, 0.1)).with_restitution(f(0.5)),
                )
                .unwrap();
            world.set_linear_velocity(a, v3(0., -4., 0.));
            world.set_linear_velocity(b, v3(0., -4., 0.));
        } else {
            world.apply_torque(a, v3(1., 0., 0.));
            world.apply_torque(b, v3(-1., 0., 0.));
        }
        world.step(dt());
        assert_eq!(world.joint_break_events(), &[weld]);
        if !impact {
            let torque = world.joint(weld).unwrap().applied_torque();
            assert!((torque - Fixed::ONE).abs() < f(0.01), "{torque:?}");
        }
    }
}

#[test]
fn a_mixed_weld_loop_balances_both_paths_through_a_break() {
    // Pull b and c apart with 30 N. The direct path carries twice the
    // force of the two serial welds through a. The direct weld breaks,
    // leaving a single path carrying the entire 30 N on the next step.
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    let mut block = |x| dyn_box(&mut world, v3(x, 0., 0.), v3(0.1, 0.1, 0.1), 1.);
    let (a, b, c) = (block(0.), block(-0.3), block(0.3));
    let mut weld = |from, to, limit| {
        world
            .create_joint(
                &JointDesc::new(from, to, JointKind::Fixed)
                    .at_world(&world, Transform3::IDENTITY)
                    .with_break(f(limit), Fixed::ZERO),
            )
            .unwrap()
    };
    weld(a, b, 0.);
    let via_a = weld(c, a, 25.);
    let direct = weld(b, c, 15.);
    let pull = |world: &mut World| {
        world.apply_force(b, v3(-30., 0., 0.));
        world.apply_force(c, v3(30., 0., 0.));
        world.step(dt());
    };
    pull(&mut world);
    assert_eq!(world.joint_break_events(), &[direct]);
    assert!((world.joint(via_a).unwrap().applied_force() - f(10.)).abs() < f(0.1));
    assert!((world.joint(direct).unwrap().applied_force() - f(20.)).abs() < f(0.1));
    pull(&mut world);
    assert_eq!(world.joint_break_events(), &[via_a]);
    assert!((world.joint(via_a).unwrap().applied_force() - f(30.)).abs() < f(0.1));
}

fn bead(world: &mut World, at: Vec3, mass: Fixed) -> BodyHandle {
    let b = world.create_body(
        &BodyDesc::dynamic()
            .at(at)
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(b, &ColliderDesc::sphere(f(0.1)).with_mass(mass))
        .unwrap();
    b
}

#[test]
fn tension_in_a_spinning_pair_cannot_twist_the_weld_apart() {
    for rate in [1, 10, 20, 50] {
        let mut world = World::new(awake());
        world.set_gravity(Vec3::ZERO);
        let a = bead(&mut world, -Vec3::X, Fixed::ONE);
        let b = bead(&mut world, Vec3::X, Fixed::ONE);
        let weld = world
            .create_joint(
                &JointDesc::new(a, b, JointKind::Fixed)
                    .at_world(&world, Transform3::IDENTITY)
                    .with_break(Fixed::ZERO, Fixed::ONE),
            )
            .unwrap();
        let speed = Fixed::from_int(rate);
        for (part, at) in [(a, -Vec3::X), (b, Vec3::X)] {
            let spin = Vec3::Z * speed;
            world.set_angular_velocity(part, spin);
            world.set_linear_velocity(part, spin.cross(at));
        }
        world.step(dt());
        let joint = world.joint(weld).unwrap();
        assert!(!joint.is_broken());
        assert!(joint.applied_torque() < f(0.1), "rate {rate}");
        // The chord over one step gives the mean centripetal force.
        let angle = (speed * dt()).to_f64();
        // sin(x)/x through the quadratic term is accurate to 0.03% here.
        let expected = speed.to_f64() * speed.to_f64() * (1. - angle * angle / 24.);
        assert!((joint.applied_force().to_f64() - expected).abs() < expected * 0.01);
    }
}

#[test]
fn identical_free_motion_and_drag_place_no_load_on_a_weld() {
    for damping in [0, 5, 20, 50] {
        let mut world = World::new(awake());
        let a = bead(&mut world, -Vec3::X, f(100.));
        let b = bead(&mut world, Vec3::X, f(100.));
        let weld = world
            .create_joint(
                &JointDesc::new(a, b, JointKind::Fixed)
                    .at_world(&world, Transform3::IDENTITY)
                    .with_break(Fixed::ONE, Fixed::ONE),
            )
            .unwrap();
        for part in [a, b] {
            world.set_damping(part, Fixed::from_int(damping), Fixed::ZERO);
            world.set_linear_velocity(part, Vec3::Y * f(10.));
        }
        for hz in [30, 60, 90, 120, 240] {
            world.step(Fixed::from_ratio(1, hz));
            let joint = world.joint(weld).unwrap();
            assert!(!joint.is_broken());
            assert_eq!(joint.applied_force(), Fixed::ZERO);
            assert_eq!(joint.applied_torque(), Fixed::ZERO);
        }
    }
}

#[test]
fn a_broken_weld_cannot_leave_its_weight_asleep_in_the_air() {
    for time_to_sleep in [dt(), Fixed::ZERO] {
        let mut world = World::new(WorldConfig {
            time_to_sleep,
            ..WorldConfig::default()
        });
        let hook = world.create_body(&BodyDesc::fixed());
        let a = bead(&mut world, Vec3::ZERO, Fixed::ONE);
        let b = bead(&mut world, -Vec3::Y, Fixed::ONE);
        world
            .create_joint(
                &JointDesc::new(hook, a, JointKind::Fixed).at_world(&world, Transform3::IDENTITY),
            )
            .unwrap();
        let weld = world
            .create_joint(
                &JointDesc::new(a, b, JointKind::Fixed)
                    .at_world(&world, Transform3::IDENTITY)
                    .with_break(f(2.), Fixed::ZERO),
            )
            .unwrap();
        world.step(dt());
        assert_eq!(world.joint_break_events(), &[weld]);
        assert!(!world.body(b).unwrap().is_sleeping());
        for _ in 0..60 {
            world.step(dt());
        }
        assert!(world.body(b).unwrap().position().y < f(-5.));
    }
}

#[test]
fn changing_an_unrelated_ropes_mass_cannot_change_contact_sweeps() {
    let pile = |mass| {
        let mut world = World::default();
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(ground, &ColliderDesc::plane())
            .unwrap();
        let a = bead(&mut world, v3(0., 0.1, 0.), Fixed::ONE);
        let b = bead(&mut world, v3(0., 0.299, 0.), Fixed::ONE);
        if mass > 0 {
            let mut last = bead(&mut world, v3(100., 100., 0.), Fixed::ONE);
            for x in [101., 102.] {
                let p = v3(x, 100., 0.);
                let next = bead(&mut world, p, Fixed::from_int(mass));
                let kind = JointKind::Spherical {
                    cone: None,
                    twist: None,
                };
                world
                    .create_joint(
                        &JointDesc::new(last, next, kind)
                            .at_world(&world, Transform3::from_translation(p)),
                    )
                    .unwrap();
                last = next;
            }
        }
        for _ in 0..5 {
            world.step(dt());
        }
        [a, b].map(|h| {
            (
                world.body(h).unwrap().transform(),
                world.body(h).unwrap().linear_velocity(),
            )
        })
    };
    assert_eq!(pile(0), pile(1));
    assert_eq!(pile(0), pile(100));
}

#[test]
fn a_continuous_sweep_moves_a_welded_cluster_together() {
    let mut world = World::new(awake());
    world.set_gravity(Vec3::ZERO);
    let a = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::Z)
            .with_ccd(true)
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(a, &ColliderDesc::sphere(f(0.1)).with_mass(Fixed::ONE))
        .unwrap();
    let b = bead(&mut world, -Vec3::Z, Fixed::ONE);
    let wall = world.create_body(&BodyDesc::fixed().at(v3(2., 0., 1.)));
    world
        .create_collider(wall, &ColliderDesc::cuboid(Vec3::splat(f(0.1))))
        .unwrap();
    let weld = world
        .create_joint(
            &JointDesc::new(a, b, JointKind::Fixed)
                .at_world(&world, Transform3::IDENTITY)
                .with_break(f(10000.), Fixed::ZERO),
        )
        .unwrap();
    for body in [a, b] {
        world.set_linear_velocity(body, Vec3::X * f(180.));
    }
    world.step(dt());
    let x = world.body(a).unwrap().position().x;
    assert!(x > f(1.7) && x < f(1.81));
    assert_eq!(world.body(b).unwrap().position().x, x);
    for _ in 0..3 {
        let joint = world.joint(weld).unwrap();
        let anchor_a = world
            .body(a)
            .unwrap()
            .transform()
            .apply(joint.frame_a.translation);
        let anchor_b = world
            .body(b)
            .unwrap()
            .transform()
            .apply(joint.frame_b.translation);
        assert!((anchor_a - anchor_b).length() < f(0.001));
        assert!(!joint.is_broken());
        world.step(dt());
    }
}

#[test]
fn a_slow_free_spin_above_the_floor_is_not_damped_by_sleep() {
    use renew_rigid::{AxisMotion, SixDof};

    for (hz, substeps) in [(100, 4), (240, 32)] {
        let mut world = World::new(WorldConfig {
            gravity: Vec3::ZERO,
            substeps,
            ..WorldConfig::default()
        });
        let floor = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(floor, &ColliderDesc::plane())
            .unwrap();
        // Within the speculative margin but still clear of the floor.
        let a = bead(&mut world, v3(0., 0.11, 0.), Fixed::ONE);
        let b = bead(&mut world, Vec3::Y, Fixed::ONE);
        let joint = SixDof {
            swing_y: AxisMotion::Free,
            twist: AxisMotion::Limited,
            twist_limit: Limit::symmetric(Fixed::HALF),
            ..SixDof::default()
        };
        world
            .create_joint(
                &JointDesc::new(a, b, JointKind::Generic(joint))
                    .at_world(&world, Transform3::IDENTITY),
            )
            .unwrap();
        let spin = Vec3::Y * f(0.055);
        for body in [a, b] {
            world.set_angular_velocity(body, spin);
        }
        for _ in 0..hz {
            world.step(Fixed::from_ratio(1, hz));
        }
        assert!(!world.body(a).unwrap().is_sleeping());
        assert_eq!(world.body(a).unwrap().angular_velocity(), spin);
    }
}

#[test]
fn a_compound_body_keeps_the_earliest_sweep_hit_in_either_order() {
    for sign in [Fixed::ONE, -Fixed::ONE] {
        let mut world = World::new(awake());
        world.set_gravity(Vec3::ZERO);
        let mover = world.create_body(&BodyDesc::dynamic().with_ccd(true));
        for offset in [sign, -sign] {
            let at = Transform3::from_translation(Vec3::X * (offset * f(0.2)));
            world
                .create_collider(mover, &ColliderDesc::sphere(f(0.1)).at(at))
                .unwrap();
        }
        let wall = world.create_body(&BodyDesc::fixed().at(Vec3::X * f(2.)));
        world
            .create_collider(wall, &ColliderDesc::cuboid(Vec3::splat(f(0.1))))
            .unwrap();
        world.set_linear_velocity(mover, Vec3::X * f(180.));
        world.step(dt());
        let reached = world.body(mover).unwrap().position().x;
        assert!((reached - f(1.6)).abs() < f(0.01), "{reached:?}");
    }
}
