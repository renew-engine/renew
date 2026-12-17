//! Regression tests for the solver and joint fixes: driven chains, cantilevers, heavy loads.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::field_reassign_with_default,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::float_arithmetic
)]

use renew_fixed::{Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    AngularDrive, AxisMotion, BodyDesc, BodyHandle, ColliderDesc, JointDesc, JointKind, Limit,
    SixDof, Spring, World, WorldConfig,
};

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

const SPACING: f64 = 0.4;

/// Simulated seconds of the long runs: a minute in release builds, where it takes a moment,
/// and a short version in debug builds so the suite stays quick.
const LONG_RUN: u32 = if cfg!(debug_assertions) { 6 } else { 60 };

/// A chain hanging off a static root along +X: box links 0.4 m apart, each joined to the
/// previous one at the midpoint between them. `masses` are in tenths of a kilogram.
fn driven_chain(
    config: WorldConfig,
    masses: &[i32],
    stiffness: i32,
    damping: i32,
    hinge: bool,
) -> (World, Vec<BodyHandle>) {
    let mut world = World::new(config);
    let mut previous = world.create_body(&BodyDesc::fixed());
    let mut links = Vec::new();
    for (i, mass) in masses.iter().enumerate() {
        let x = f(4, 10) * Fixed::from_int(i as i32 + 1);
        let body =
            world.create_body(&BodyDesc::dynamic().at(Vec3::new(x, Fixed::ZERO, Fixed::ZERO)));
        let shape = ColliderDesc::cuboid(Vec3::new(f(18, 100), f(6, 100), f(6, 100)))
            .with_mass(f(*mass, 10));
        world.create_collider(body, &shape).unwrap();
        let anchor = Vec3::new(x - f(2, 10), Fixed::ZERO, Fixed::ZERO);
        let spring = Spring {
            stiffness: Fixed::from_int(stiffness),
            damping: Fixed::from_int(damping),
        };
        let (kind, frame) = if hinge {
            (
                JointKind::Hinge {
                    limit: None,
                    motor: None,
                    spring: Some((spring, Fixed::ZERO)),
                },
                Transform3::new(anchor, Quat::from_rotation_arc(Vec3::X, Vec3::Z)),
            )
        } else {
            (
                JointKind::Generic(SixDof {
                    twist: AxisMotion::Free,
                    swing_y: AxisMotion::Free,
                    swing_z: AxisMotion::Free,
                    drive: Some(AngularDrive {
                        target: Quat::IDENTITY,
                        stiffness: spring.stiffness,
                        damping: spring.damping,
                        max_force: Fixed::ZERO,
                    }),
                    ..SixDof::default()
                }),
                Transform3::from_translation(anchor),
            )
        };
        world
            .create_joint(&JointDesc::new(previous, body, kind).at_world(&world, frame))
            .unwrap();
        previous = body;
        links.push(body);
    }
    (world, links)
}

/// Kinetic plus gravitational energy of the links, in joules, relative to their start heights.
fn energy(world: &World, links: &[BodyHandle]) -> f64 {
    let mut total = 0.0;
    for link in links {
        let b = world.body(*link).unwrap();
        let m = b.mass().to_f64();
        let v = b.linear_velocity().to_f32().map(f64::from);
        let w = b
            .rotation()
            .inverse_rotate(b.angular_velocity())
            .to_f32()
            .map(f64::from);
        let inertia = b.local_inertia();
        let i = [
            inertia.cols[0].x.to_f64(),
            inertia.cols[1].y.to_f64(),
            inertia.cols[2].z.to_f64(),
        ];
        total += 0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
        total += 0.5 * (i[0] * w[0] * w[0] + i[1] * w[1] * w[1] + i[2] * w[2] * w[2]);
        total += m * 9.81 * b.center_of_mass().y.to_f64();
    }
    total
}

/// Steps the chain and returns the largest energy it ever had above its starting energy,
/// as a fraction of the energy scale `m g L` of the chain.
fn worst_energy_gain(world: &mut World, links: &[BodyHandle], seconds: u32) -> f64 {
    let scale: f64 = links
        .iter()
        .enumerate()
        .map(|(i, l)| world.body(*l).unwrap().mass().to_f64() * 9.81 * SPACING * (i + 1) as f64)
        .sum();
    let start = energy(world, links);
    let mut worst = 0.0f64;
    for _ in 0..seconds * 60 {
        world.step(dt());
        worst = worst.max((energy(world, links) - start) / scale);
    }
    worst
}

#[test]
fn driven_chains_never_gain_energy_for_any_mass_ratio_or_stiffness() {
    // Masses in tenths of a kilogram: uniform, light-then-heavy, heavy-then-light, alternating
    // 40:1, descending, and a hundred to one.
    let chains: [&[i32]; 9] = [
        &[50, 50, 50, 50],
        &[5, 5, 5, 5],
        &[5, 50],
        &[50, 5],
        &[200, 5, 100, 5, 50, 5],
        &[100, 50, 30, 20, 10, 5],
        &[1, 100],
        &[50; 10],
        &[5; 15],
    ];
    // Stiffness and damping: the two drive settings physically driven characters use, ten
    // and a hundred times stiffer, an undamped spring and a pure damper.
    let drives = [
        (9000, 450),
        (1400, 60),
        (100_000, 5000),
        (1_000_000, 10_000),
        (9000, 0),
        (0, 450),
    ];
    for masses in chains {
        for (stiffness, damping) in drives {
            let (mut world, links) =
                driven_chain(WorldConfig::default(), masses, stiffness, damping, false);
            let gain = worst_energy_gain(&mut world, &links, LONG_RUN / 3);
            assert!(
                gain < 0.02,
                "chain {masses:?} with drive {stiffness}/{damping} gained {gain:.3} of its m g L in energy"
            );
        }
    }
}

#[test]
fn the_driven_chains_that_used_to_diverge_hold_for_a_minute() {
    // (masses in tenths of a kilogram, stiffness, damping, hinge springs instead of drives)
    let cases: [(&[i32], i32, i32, bool); 5] = [
        (&[50, 50, 50, 50], 9000, 450, false),
        (&[5, 5, 5, 5], 1400, 60, false),
        (&[50; 10], 9000, 450, false),
        (&[5, 50], 9000, 450, false),
        (&[50, 50, 50, 50], 9000, 450, true),
    ];
    for (masses, stiffness, damping, hinge) in cases {
        let (mut world, links) =
            driven_chain(WorldConfig::default(), masses, stiffness, damping, hinge);
        let gain = worst_energy_gain(&mut world, &links, LONG_RUN);
        assert!(
            gain < 0.02,
            "{masses:?} {stiffness}/{damping} hinge {hinge}: gained {gain:.3}"
        );
        let fastest = links
            .iter()
            .map(|l| world.body(*l).unwrap().linear_velocity().length().to_f64())
            .fold(0.0, f64::max);
        assert!(
            fastest < 0.5,
            "{masses:?} {stiffness}/{damping} hinge {hinge}: still moving at {fastest:.3} m/s"
        );
    }
}

#[test]
fn a_driven_chain_bends_by_the_spring_deflection_and_no_more() {
    // Four 5 kg links: the joint torques under gravity are 157, 88, 39 and 9.8 N·m, which
    // bend each joint by torque / stiffness (to within a fifth of a milliradian: the soft
    // linear rows share a little of the load). A solver that kept a chain stable by weakening
    // its drives would bend it further; one that lagged along the chain would not settle.
    for (stiffness, damping) in [(9000, 450), (90_000, 4500)] {
        let (mut world, links) = driven_chain(
            WorldConfig::default(),
            &[50, 50, 50, 50],
            stiffness,
            damping,
            false,
        );
        for _ in 0..600 {
            world.step(dt());
        }
        let mut previous = 0.0;
        for (j, link) in links.iter().enumerate() {
            let b = world.body(*link).unwrap();
            let angle = b.rotation().to_scaled_axis().z.to_f64();
            // Torque of the links from j outward about joint j, at 0.4 m spacing.
            let torque: f64 = (j..links.len())
                .map(|i| 5.0 * 9.81 * SPACING * ((i - j) as f64 + 0.5))
                .sum();
            let expected = -torque / f64::from(stiffness);
            let bend = angle - previous;
            assert!(
                (bend - expected).abs() < expected.abs() * 0.1 + 2e-4,
                "drive {stiffness}: joint {j} bent {bend:.5} rad, the spring alone gives {expected:.5}"
            );
            previous = angle;
        }
        let speed = world
            .body(links[3])
            .unwrap()
            .linear_velocity()
            .length()
            .to_f64();
        assert!(
            speed < 0.01,
            "drive {stiffness}: tip still moving at {speed:.4} m/s"
        );
    }
}

/// Energy of `links` relative to `start`, as a fraction of the chain's `m g L`, at its worst
/// over `steps` steps.
fn worst_gain_over(world: &mut World, links: &[BodyHandle], steps: u32) -> f64 {
    let scale: f64 = links
        .iter()
        .map(|l| world.body(*l).unwrap().mass().to_f64() * 9.81 * SPACING)
        .sum::<f64>()
        * links.len() as f64;
    let start = energy(world, links);
    let mut worst = 0.0f64;
    for _ in 0..steps {
        world.step(dt());
        worst = worst.max((energy(world, links) - start) / scale);
    }
    worst
}

#[test]
fn a_hinged_branch_whose_axis_runs_along_it_stays_still() {
    // Link 2 hangs off link 0 sideways, along Z, on a hinge whose axis is also Z: the spring
    // and the rigid rows of that hinge act on an inertia of a hundredth of a kg·m². Solved one
    // after the other they fed energy into each other until the tree spun at 30 m/s.
    for (stiffness, damping) in [(9000, 450), (0, 450), (3_000_000, 0)] {
        let mut world = World::new(WorldConfig::default());
        let root = world.create_body(&BodyDesc::fixed());
        let mut links: Vec<BodyHandle> = Vec::new();
        let spring = Spring {
            stiffness: Fixed::from_int(stiffness),
            damping: Fixed::from_int(damping),
        };
        // (parent link or the root, joint position, link centre, long axis along Z)
        let layout = [
            (None, (2, 0), (4, 0), false),
            (Some(0), (6, 0), (8, 0), false),
            (Some(0), (4, 2), (4, 4), true),
            (Some(2), (6, 4), (8, 4), false),
        ];
        for (parent, joint, centre, along_z) in layout {
            let p = |xz: (i32, i32)| Vec3::new(f(xz.0, 10), Fixed::ZERO, f(xz.1, 10));
            let body = world.create_body(
                &BodyDesc::dynamic()
                    .at(p(centre))
                    .with_damping(Fixed::ZERO, Fixed::ZERO),
            );
            let half = if along_z {
                Vec3::new(f(6, 100), f(6, 100), f(18, 100))
            } else {
                Vec3::new(f(18, 100), f(6, 100), f(6, 100))
            };
            world
                .create_collider(
                    body,
                    &ColliderDesc::cuboid(half).with_mass(Fixed::from_int(5)),
                )
                .unwrap();
            let kind = JointKind::Hinge {
                limit: None,
                motor: None,
                spring: Some((spring, Fixed::ZERO)),
            };
            let frame = Transform3::new(p(joint), Quat::from_rotation_arc(Vec3::X, Vec3::Z));
            let parent = parent.map_or(root, |i: usize| links[i]);
            world
                .create_joint(&JointDesc::new(parent, body, kind).at_world(&world, frame))
                .unwrap();
            links.push(body);
        }
        let gain = worst_gain_over(&mut world, &links, LONG_RUN * 30);
        assert!(
            gain < 0.02,
            "hinge {stiffness}/{damping}: gained {gain:.3} of m g L"
        );
        let fastest = links
            .iter()
            .map(|l| world.body(*l).unwrap().linear_velocity().length().to_f64())
            .fold(0.0, f64::max);
        assert!(
            fastest < 0.5,
            "hinge {stiffness}/{damping}: still moving at {fastest:.3} m/s"
        );
    }
}

#[test]
fn a_welded_cantilever_never_gains_energy() {
    // Eight 2 kg links welded end to end off a wall. An earlier solver let the oscillation grow from
    // 0.6 to 2.5 m/s and never settled.
    let mut world = World::new(WorldConfig::default());
    let mut previous = world.create_body(&BodyDesc::fixed());
    let mut links = Vec::new();
    for i in 0..8 {
        let x = f(4, 10) * Fixed::from_int(i + 1);
        let body =
            world.create_body(&BodyDesc::dynamic().at(Vec3::new(x, Fixed::ZERO, Fixed::ZERO)));
        let shape = ColliderDesc::cuboid(Vec3::new(f(18, 100), f(6, 100), f(6, 100)))
            .with_mass(Fixed::from_int(2));
        world.create_collider(body, &shape).unwrap();
        let anchor =
            Transform3::from_translation(Vec3::new(x - f(2, 10), Fixed::ZERO, Fixed::ZERO));
        world
            .create_joint(
                &JointDesc::new(previous, body, JointKind::Fixed).at_world(&world, anchor),
            )
            .unwrap();
        previous = body;
        links.push(body);
    }
    let gain = worst_gain_over(&mut world, &links, LONG_RUN * 60);
    assert!(gain < 0.02, "welded cantilever gained {gain:.3} of m g L");
}

#[test]
fn a_heavy_box_on_a_light_one_comes_to_rest_and_sleeps() {
    // A 10 t box on a 1 t box on a plane, default configuration: with an earlier solver the pair
    // never slept and the heavy box still rocked at 0.33 m/s after a minute.
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(ground, &ColliderDesc::plane())
        .unwrap();
    let low = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    world
        .create_collider(low, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
        .unwrap();
    let high =
        world.create_body(&BodyDesc::dynamic().at(Vec3::new(Fixed::ZERO, f(3, 2), Fixed::ZERO)));
    world
        .create_collider(
            high,
            &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).with_density(Fixed::from_int(10_000)),
        )
        .unwrap();
    let mut fastest = 0.0f64;
    for step in 0..LONG_RUN * 60 {
        world.step(dt());
        if step >= 120 {
            fastest = fastest.max(
                world
                    .body(high)
                    .unwrap()
                    .linear_velocity()
                    .length()
                    .to_f64(),
            );
        }
    }
    assert!(
        fastest < 0.05,
        "the heavy box still moves at {fastest:.3} m/s"
    );
    let b = world.body(high).unwrap();
    assert!(b.is_sleeping(), "the pair never slept");
    assert!(
        (b.position().y.to_f64() - 1.5).abs() < 0.03,
        "heavy box at {}",
        b.position().y.to_f64()
    );
}

#[test]
fn kicked_hinge_chains_never_gain_energy_for_any_mass_ratio_or_stiffness() {
    // Hinge chains (a spring about the hinge axis, the four other axes locked), every link
    // set spinning about all three axes at up to 3 rad/s. With an earlier solver, and before the joint
    // rows of a chain were solved as one system, a light link between heavy ones or a stiff
    // spring on a long chain buckled the locked axes and gained energy without bound.
    let chains: [&[i32]; 5] = [
        &[50, 50, 50, 50],
        &[10; 20],
        &[1, 5, 20, 50, 100, 200],
        &[500, 2, 500, 2, 500, 2],
        &[100, 50, 20, 10, 5, 1],
    ];
    let drives = [(9000, 450), (100_000, 5000), (3_000_000, 0), (50_000, 50)];
    for masses in chains {
        for (stiffness, damping) in drives {
            let (mut world, links) =
                driven_chain(WorldConfig::default(), masses, stiffness, damping, true);
            for (i, link) in links.iter().enumerate() {
                let spin = |k: usize| f(((i * 7 + k * 3) % 13) as i32 - 6, 2);
                world.set_angular_velocity(*link, Vec3::new(spin(0), spin(1), spin(2)));
            }
            let gain = worst_energy_gain(&mut world, &links, LONG_RUN / 6);
            assert!(
                gain < 0.02,
                "hinge chain {masses:?} with spring {stiffness}/{damping} gained {gain:.3} of its m g L"
            );
        }
    }
}

#[test]
fn a_stiff_drive_through_a_light_link_holds_a_heavy_chain() {
    // 0.1 kg at the root carrying 37 kg of links at 100,000 N·m/rad: the drive bends each
    // joint by a few milliradians, so the tip of the 2.4 m chain hangs a few centimetres low.
    let (mut world, links) = driven_chain(
        WorldConfig::default(),
        &[1, 5, 20, 50, 100, 200],
        100_000,
        5000,
        false,
    );
    let gain = worst_energy_gain(&mut world, &links, LONG_RUN / 6);
    assert!(gain < 0.02, "gained {gain:.3} of m g L");
    for _ in 0..120 {
        world.step(dt());
    }
    let tip = world.body(links[5]).unwrap();
    assert!(
        tip.position().y.to_f64() > -0.1,
        "tip hangs at {}",
        tip.position().y.to_f64()
    );
    assert!(
        tip.linear_velocity().length().to_f64() < 0.05,
        "tip still moving"
    );
}

#[test]
fn joints_carry_heavy_loads_and_fast_spins_without_stretching() {
    let mut config = WorldConfig::default();
    config.allow_sleep = false;
    let ball = |world: &mut World, y: Fixed, mass: i32| {
        let body =
            world.create_body(&BodyDesc::dynamic().at(Vec3::new(Fixed::ZERO, y, Fixed::ZERO)));
        world
            .create_collider(
                body,
                &ColliderDesc::sphere(f(1, 10)).with_mass(Fixed::from_int(mass)),
            )
            .unwrap();
        body
    };
    // A tonne hanging from a 1 kg link: an earlier solver let the joints stretch 15 cm.
    let mut world = World::new(config);
    let root = world.create_body(&BodyDesc::fixed());
    let light = ball(&mut world, -Fixed::HALF, 1);
    let heavy = ball(&mut world, -Fixed::ONE, 1000);
    let spherical = JointKind::Spherical {
        cone: None,
        twist: None,
    };
    world
        .create_joint(
            &JointDesc::new(root, light, spherical).at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    let mid = Transform3::from_translation(Vec3::new(Fixed::ZERO, -Fixed::HALF, Fixed::ZERO));
    world
        .create_joint(&JointDesc::new(light, heavy, spherical).at_world(&world, mid))
        .unwrap();
    for _ in 0..300 {
        world.step(dt());
    }
    let y = world.body(heavy).unwrap().position().y.to_f64();
    assert!(
        (y + 1.0).abs() < 0.01,
        "the tonne hangs at {y:.4}, nominal -1"
    );
    // A 5 kg door on a vertical hinge spun at 60 rad/s: an earlier solver let the hinge open 20 cm.
    let mut world = World::new(config);
    let frame = world.create_body(&BodyDesc::fixed());
    let door = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(Fixed::HALF, Fixed::ZERO, Fixed::ZERO))
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(
            door,
            &ColliderDesc::cuboid(Vec3::new(Fixed::HALF, Fixed::ONE, f(2, 100)))
                .with_mass(Fixed::from_int(5)),
        )
        .unwrap();
    let hinge = JointKind::Hinge {
        limit: None,
        motor: None,
        spring: None,
    };
    let axis = Transform3::new(Vec3::ZERO, Quat::from_rotation_arc(Vec3::X, Vec3::Y));
    world
        .create_joint(&JointDesc::new(frame, door, hinge).at_world(&world, axis))
        .unwrap();
    world.set_angular_velocity(
        door,
        Vec3::new(Fixed::ZERO, Fixed::from_int(60), Fixed::ZERO),
    );
    let mut gap = 0.0f64;
    for _ in 0..120 {
        world.step(dt());
        let hinge_end = world.body(door).unwrap().transform().apply(Vec3::new(
            -Fixed::HALF,
            Fixed::ZERO,
            Fixed::ZERO,
        ));
        gap = gap.max(hinge_end.length().to_f64());
    }
    assert!(gap < 0.01, "the hinge opened {gap:.4} m");
}

#[test]
fn angular_rows_hold_a_fifty_gram_part() {
    // A 2 x 1 x 2 cm, 50 g box: its inertia is a few millionths of a kg·m², below one step
    // of the 16-bit number format, so its angular rows must not round away.
    let part = |world: &mut World| {
        let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
            f(1, 100),
            Fixed::ZERO,
            Fixed::ZERO,
        )));
        let shape =
            ColliderDesc::cuboid(Vec3::new(f(1, 100), f(5, 1000), f(1, 100))).with_mass(f(5, 100));
        world.create_collider(body, &shape).unwrap();
        body
    };
    // Hinged about Z at its end with a limit of half a radian: it droops onto the limit and stays.
    let mut world = World::new(WorldConfig::default());
    let wall = world.create_body(&BodyDesc::fixed());
    let flap = part(&mut world);
    let frame = Transform3::new(Vec3::ZERO, Quat::from_rotation_arc(Vec3::X, Vec3::Z));
    let hinge = JointKind::Hinge {
        limit: Some(Limit::symmetric(Fixed::HALF)),
        motor: None,
        spring: None,
    };
    world
        .create_joint(&JointDesc::new(wall, flap, hinge).at_world(&world, frame))
        .unwrap();
    for _ in 0..180 {
        world.step(dt());
    }
    let b = world.body(flap).unwrap();
    let droop = b.rotation().to_scaled_axis().z.to_f64();
    assert!(
        (-0.56..=-0.44).contains(&droop),
        "hinged part drooped to {droop:.3} rad"
    );
    assert!(
        b.angular_velocity().length().to_f64() < 0.5,
        "hinged part still spins"
    );

    // Welded: it stays level.
    let mut world = World::new(WorldConfig::default());
    let wall = world.create_body(&BodyDesc::fixed());
    let tab = part(&mut world);
    world
        .create_joint(
            &JointDesc::new(wall, tab, JointKind::Fixed).at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    for _ in 0..180 {
        world.step(dt());
    }
    let x_axis = world.body(tab).unwrap().rotation().rotate(Vec3::X).to_f32();
    assert!(x_axis[0] > 0.999, "welded part swung to {x_axis:?}");

    // On a slider: an angular kick does not set it spinning.
    let mut world = World::new(WorldConfig::default());
    let rail = world.create_body(&BodyDesc::fixed());
    let cart = part(&mut world);
    let slider = JointKind::Prismatic {
        limit: None,
        motor: None,
        spring: None,
    };
    world
        .create_joint(&JointDesc::new(rail, cart, slider).at_world(&world, Transform3::IDENTITY))
        .unwrap();
    world.apply_angular_impulse(cart, Vec3::new(Fixed::ZERO, f(1, 10_000), f(1, 10_000)));
    for _ in 0..60 {
        world.step(dt());
    }
    let b = world.body(cart).unwrap();
    assert!(
        b.angular_velocity().length().to_f64() < 0.2,
        "slider part spins at {:?}",
        b.angular_velocity().to_f32()
    );
    assert!(b.rotation().to_scaled_axis().length().to_f64() < 0.05);
}
