//! Whole-world scenes: stacking, tunnelling, sleeping, determinism.

#![allow(
    clippy::expect_used,
    clippy::field_reassign_with_default,
    clippy::many_single_char_names,
    clippy::cast_lossless,
    reason = "test scenes: a failed setup is a failed test, and configs read best as edits of the default"
)]

use renew_fixed::{Angle, Fixed, Vec2};
use renew_rigid2d::{BodyDesc, BodyHandle, ShapeDesc, World, WorldConfig};

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn ground(world: &mut World) -> BodyHandle {
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(
            g,
            &ShapeDesc::segment(Vec2::from_ints(-40, 0), Vec2::from_ints(40, 0)),
        )
        .expect("ground segment");
    g
}

/// A pyramid of unit boxes, `rows` high, standing on the ground.
fn pyramid(world: &mut World, rows: i32) -> Vec<BodyHandle> {
    let half = Fixed::HALF;
    let mut out = Vec::new();
    for row in 0..rows {
        let count = rows - row;
        for i in 0..count {
            let x = Fixed::from_int(i) - Fixed::from_int(count - 1) * half;
            let y = half + Fixed::from_int(row);
            let b = world.create_body(&BodyDesc::dynamic().at(Vec2::new(x, y)));
            world
                .create_shape(b, &ShapeDesc::rect(half, half))
                .expect("box");
            out.push(b);
        }
    }
    out
}

#[test]
fn a_box_comes_to_rest_on_the_ground() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let b = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 4)));
    world
        .create_shape(b, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF))
        .expect("box");
    for _ in 0..240 {
        world.step(dt());
    }
    let body = world.body(b).expect("live");
    let y = body.position().y;
    assert!(
        (y - Fixed::HALF).abs() < Fixed::from_ratio(1, 100),
        "box rests at {y}"
    );
    assert!(!body.is_awake(), "box fell asleep");
}

#[test]
fn a_twenty_row_pyramid_holds() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let boxes = pyramid(&mut world, 20);
    let start: Vec<Vec2> = boxes
        .iter()
        .map(|b| world.body(*b).expect("live").position())
        .collect();
    let mut asleep_at = None;
    for step in 0..1200 {
        world.step(dt());
        if asleep_at.is_none()
            && boxes
                .iter()
                .all(|b| !world.body(*b).expect("live").is_awake())
        {
            asleep_at = Some(step);
            break;
        }
    }
    let mut worst = Fixed::ZERO;
    for (b, s) in boxes.iter().zip(&start) {
        let body = world.body(*b).expect("live");
        worst = worst.max((body.position() - *s).length());
        assert!(
            body.angle().signed_bits().unsigned_abs() < Angle::from_degrees(2).to_bits() as u64
        );
    }
    assert!(asleep_at.is_some(), "pyramid never settled");
    assert!(worst < Fixed::from_ratio(1, 10), "a box moved {worst} m");
}

#[test]
fn a_stack_of_small_light_boxes_stands_and_sleeps() {
    // 5 cm boxes at 1 kg/m²: 2.5 g each, inertia about 1e-6 kg·m².
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let half = Fixed::from_ratio(25, 1000);
    let mut boxes = Vec::new();
    for i in 0..10 {
        let y = half + half * Fixed::from_int(2 * i);
        let b = world.create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::ZERO, y)));
        world
            .create_shape(b, &ShapeDesc::rect(half, half))
            .expect("box");
        boxes.push(b);
    }
    let mut slept = false;
    for _ in 0..600 {
        world.step(dt());
        if boxes
            .iter()
            .all(|b| !world.body(*b).expect("live").is_awake())
        {
            slept = true;
            break;
        }
    }
    assert!(slept, "the small stack never settled");
    let top = world.body(boxes[9]).expect("live");
    assert!(
        top.position().x.abs() < Fixed::from_ratio(5, 1000),
        "top box slid to {}",
        top.position().x
    );
    assert!(
        top.position().y > Fixed::from_ratio(44, 100),
        "top box sank to {}",
        top.position().y
    );
}
