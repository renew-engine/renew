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
