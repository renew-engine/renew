//! Which walls a swept fast body stops at: the nearest solid one it may collide with,
//! never a sensor, never a body it is jointed to or told to ignore.
#![allow(clippy::unwrap_used)]

use renew_fixed::{Fixed, Transform3, Vec3};
use renew_rigid::{BodyDesc, BodyHandle, ColliderDesc, JointDesc, JointKind, World, WorldConfig};

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn world() -> World {
    // No reach ahead for fast pairs: only the sweep can stop the ball.
    World::new(WorldConfig {
        gravity: Vec3::ZERO,
        max_speculative_travel: Fixed::ZERO,
        ..WorldConfig::default()
    })
}

/// A thin wall across Z at `z`, on a body of the given description.
fn wall(world: &mut World, desc: &BodyDesc, z: i32) -> BodyHandle {
    let body = world.create_body(desc);
    let thin = ColliderDesc::cuboid(Vec3::new(Fixed::from_int(2), Fixed::from_int(2), f(1, 100)))
        .at(Transform3::from_translation(Vec3::from_ints(0, 0, z)));
    world.create_collider(body, &thin).unwrap();
    body
}

/// A 7 cm ball at 32 m/s along +Z, with continuous collision on.
fn ball(world: &mut World, solid: bool) -> BodyHandle {
    let body = world.create_body(
        &BodyDesc::dynamic()
            .with_velocity(Vec3::from_ints(0, 0, 32), Vec3::ZERO)
            .with_ccd(true),
    );
    // A sensor riding along is never what stops it.
    world
        .create_collider(body, &ColliderDesc::sphere(Fixed::HALF).as_sensor())
        .unwrap();
    if solid {
        world
            .create_collider(body, &ColliderDesc::sphere(f(7, 100)).with_mass(f(43, 100)))
            .unwrap();
    }
    body
}

fn furthest(world: &mut World, body: BodyHandle) -> Fixed {
    let mut best = Fixed::MIN;
    for _ in 0..30 {
        world.step(Fixed::from_ratio(1, 60));
        best = best.max(world.body(body).unwrap().position().z);
    }
    best
}

#[test]
fn the_nearest_of_several_walls_stops_a_swept_ball() {
    let mut w = world();
    // Kinematic walls are visited in creation order: the sweep meets a far wall, then a
    // nearer one that replaces it, then one that does not.
    let held = BodyDesc::kinematic();
    wall(&mut w, &held, 9);
    wall(&mut w, &held, 5);
    wall(&mut w, &held, 7);
    let b = ball(&mut w, true);
    let reached = furthest(&mut w, b);
    assert!(
        reached < f(5, 1),
        "stopped at the first wall, got to {}",
        reached.to_f32()
    );
}

#[test]
fn a_ball_with_only_a_sensor_is_not_swept() {
    let mut w = world();
    wall(&mut w, &BodyDesc::fixed(), 5);
    let b = ball(&mut w, false);
    assert!(
        furthest(&mut w, b) > Fixed::from_int(8),
        "nothing solid to stop"
    );
}

#[test]
fn walls_the_ball_may_not_collide_with_do_not_stop_it() {
    let mut w = world();
    let kinematic = BodyDesc::kinematic();
    let tied = wall(&mut w, &kinematic, 3);
    let ignored = wall(&mut w, &kinematic, 5);
    let b = ball(&mut w, true);
    w.create_joint(&JointDesc::new(
        b,
        tied,
        JointKind::Distance {
            min: Fixed::ZERO,
            max: Fixed::from_int(100),
            spring: None,
        },
    ))
    .unwrap();
    assert!(w.set_bodies_collide(b, ignored, false));
    let reached = furthest(&mut w, b);
    assert!(
        reached > Fixed::from_int(8),
        "passes the jointed and the ignored wall: {}",
        reached.to_f32()
    );

    // The same jointed wall stops it once the joint lets its bodies collide.
    let mut w = world();
    let tied = wall(&mut w, &kinematic, 3);
    let b = ball(&mut w, true);
    w.create_joint(
        &JointDesc::new(
            b,
            tied,
            JointKind::Distance {
                min: Fixed::ZERO,
                max: Fixed::from_int(100),
                spring: None,
            },
        )
        .with_collision(true),
    )
    .unwrap();
    let reached = furthest(&mut w, b);
    assert!(reached < f(3, 1), "stopped: {}", reached.to_f32());
}

#[test]
fn a_swept_ball_is_not_stopped_by_the_wall_it_starts_in() {
    let mut w = world();
    // A thick static wall whose face the ball starts half sunk into, moving away from it.
    let slab = w.create_body(&BodyDesc::fixed());
    w.create_collider(
        slab,
        &ColliderDesc::cuboid(Vec3::from_ints(2, 2, 1))
            .at(Transform3::from_translation(Vec3::from_ints(0, 0, -1))),
    )
    .unwrap();
    let b = ball(&mut w, true);
    let reached = furthest(&mut w, b);
    assert!(
        reached > Fixed::from_int(10),
        "it leaves at speed: {}",
        reached.to_f32()
    );
}

#[test]
fn a_swept_ball_that_only_grazes_a_corner_box_passes_it() {
    let mut w = world();
    wall(&mut w, &BodyDesc::fixed(), 5);
    // Off the wall's corner edge (x = 2, y = 2) by 0.06 m on each axis: the boxes overlap,
    // the ball (radius 0.07, 0.085 m from the edge) does not touch.
    let b = ball(&mut w, true);
    let off = Fixed::from_ratio(206, 100);
    w.set_position(b, Vec3::new(off, off, Fixed::ZERO));
    let reached = furthest(&mut w, b);
    assert!(
        reached > Fixed::from_int(8),
        "it passes: {}",
        reached.to_f32()
    );
}

#[test]
fn a_very_fast_ball_meets_several_walls_in_one_sweep_and_stops_at_the_nearest() {
    let mut w = world();
    // 300 m/s covers five metres a step: all three walls lie in the first sweep. They are
    // met in creation order (far, near, middle), so the middle one is a later, worse hit.
    let held = BodyDesc::kinematic();
    wall(&mut w, &held, 4);
    wall(&mut w, &held, 2);
    wall(&mut w, &held, 3);
    let b = ball(&mut w, true);
    w.set_linear_velocity(b, Vec3::from_ints(0, 0, 300));
    w.step(Fixed::from_ratio(1, 60));
    let z = w.body(b).unwrap().position().z;
    assert!(
        z < Fixed::from_int(2),
        "stopped short of the nearest wall: {}",
        z.to_f32()
    );
}
