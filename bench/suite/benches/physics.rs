//! Rigid-body step timings: one fixed tick of the fixed-point solver on
//! a field of resting box towers (100 and 400 bodies) and on a hanging
//! chain of 32 jointed links.
//!
//! Every measured step starts from the same state: the world is built
//! and settled once, then each iteration steps a clone of it (a `World`
//! clones because rollback needs it). Sleeping is turned off, so every
//! body is solved on every iteration, which is the worst case for a
//! resting scene and keeps the work per iteration uniform.

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use renew_fixed::{Fixed, Vec3};
use renew_rigid::{BodyDesc, ColliderDesc, JointDesc, JointKind, World, WorldConfig};

/// The tick: 1/64 s, which fixed point represents exactly.
const DT: Fixed = Fixed::from_ratio(1, 64);

/// A world with sleeping switched off and a ground plane.
fn empty_world() -> World {
    let mut world = World::new(WorldConfig {
        allow_sleep: false,
        ..WorldConfig::default()
    });
    let ground = world.create_body(&BodyDesc::fixed());
    assert!(
        world
            .create_collider(ground, &ColliderDesc::plane())
            .is_ok(),
        "the ground plane must be accepted"
    );
    world
}

/// `count` one-metre boxes stacked in towers of four on a two-metre
/// grid, settled for two seconds.
fn towers(count: i32) -> World {
    let mut world = empty_world();
    let towers = (count + 3) / 4;
    let mut side = 1;
    while side * side < towers {
        side += 1;
    }
    for index in 0..count {
        let (tower, level) = (index / 4, index % 4);
        let position = Vec3::new(
            Fixed::from_int((tower % side) * 2),
            Fixed::from_ratio(1, 2) + Fixed::from_int(level),
            Fixed::from_int((tower / side) * 2),
        );
        let body = world.create_body(&BodyDesc::dynamic().at(position));
        assert!(
            world
                .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
                .is_ok(),
            "a box collider must be accepted"
        );
    }
    for _ in 0..128 {
        world.step(DT);
    }
    world
}

/// A chain of `links` capsules joined end to end by spherical joints,
/// hanging from a fixed anchor and released from horizontal, so it is
/// swinging when measured.
fn chain(links: i32) -> World {
    let mut world = empty_world();
    let anchor = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 40, 0)));
    let half = Fixed::from_ratio(1, 2);
    let mut previous = anchor;
    let mut previous_end = Vec3::ZERO;
    for link in 0..links {
        let centre = Vec3::new(
            Fixed::from_int(link) + half,
            Fixed::from_int(40),
            Fixed::ZERO,
        );
        let body = world.create_body(&BodyDesc::dynamic().at(centre));
        // The capsule runs along local Y; turning it would need a
        // rotation, and a sphere pair keeps the inertia simple instead.
        assert!(
            world
                .create_collider(body, &ColliderDesc::sphere(Fixed::from_ratio(1, 4)))
                .is_ok(),
            "a link collider must be accepted"
        );
        let joint = JointDesc::new(
            previous,
            body,
            JointKind::Spherical {
                cone: None,
                twist: None,
            },
        )
        .with_anchors(previous_end, Vec3::new(-half, Fixed::ZERO, Fixed::ZERO));
        assert!(
            world.create_joint(&joint).is_ok(),
            "a chain joint must be accepted"
        );
        previous = body;
        previous_end = Vec3::new(half, Fixed::ZERO, Fixed::ZERO);
    }
    for _ in 0..32 {
        world.step(DT);
    }
    world
}

fn physics(c: &mut Criterion) {
    for count in [100, 400] {
        let settled = towers(count);
        c.bench_function(&format!("rigid_step_{count}_boxes"), |b| {
            b.iter_batched(
                || settled.clone(),
                |mut world| {
                    world.step(black_box(DT));
                    world
                },
                BatchSize::LargeInput,
            );
        });
    }
    let swinging = chain(32);
    c.bench_function("rigid_step_chain_32_joints", |b| {
        b.iter_batched(
            || swinging.clone(),
            |mut world| {
                world.step(black_box(DT));
                world
            },
            BatchSize::LargeInput,
        );
    });
}

criterion_group!(benches, physics);
criterion_main!(benches);
