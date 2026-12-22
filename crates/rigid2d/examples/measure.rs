//! Measures the scenes the dynamics are judged by: a 20-row pyramid
//! settling, a 1000-body pile, a bullet fired at a thin wall, and two runs
//! of the same scene compared by digest. Prints plain text.
//!
//! Run with `cargo run -p renew-rigid2d --example measure --release`.

#![allow(
    clippy::disallowed_methods,
    reason = "a measurement harness reads the wall clock; the library never does"
)]
#![allow(clippy::print_stdout, reason = "this example reports to the terminal")]

use std::time::Instant;

use renew_fixed::{Fixed, Vec2};
use renew_rigid2d::{BodyDesc, BodyHandle, Polygon, ShapeDesc, World, WorldConfig};

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn ground(world: &mut World) {
    let g = world.create_body(&BodyDesc::fixed());
    let _ = world.create_shape(
        g,
        &ShapeDesc::polygon(Polygon::new_offset_box(
            Fixed::from_int(60),
            Fixed::ONE,
            Vec2::from_ints(0, -1),
            renew_fixed::Angle::ZERO,
        )),
    );
}

fn pyramid(world: &mut World, rows: i32) -> Vec<BodyHandle> {
    let half = Fixed::HALF;
    let mut out = Vec::new();
    for row in 0..rows {
        let count = rows - row;
        for i in 0..count {
            let x = Fixed::from_int(i) - Fixed::from_int(count - 1) * half;
            let y = half + Fixed::from_int(row);
            let b = world.create_body(&BodyDesc::dynamic().at(Vec2::new(x, y)));
            let _ = world.create_shape(b, &ShapeDesc::rect(half, half));
            out.push(b);
        }
    }
    out
}

fn ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn measure_pyramid() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let boxes = pyramid(&mut world, 20);
    let start: Vec<Vec2> = boxes
        .iter()
        .filter_map(|b| world.body(*b))
        .map(renew_rigid2d::Body::position)
        .collect();
    let mut settled = None;
    let mut total = std::time::Duration::ZERO;
    let mut worst_step = 0.0f64;
    let mut steps = 0;
    for step in 0..3000 {
        let t = Instant::now();
        world.step(dt());
        let e = t.elapsed();
        total += e;
        worst_step = worst_step.max(ms(e));
        steps += 1;
        if boxes
            .iter()
            .all(|b| world.body(*b).is_some_and(|b| !b.is_awake()))
        {
            settled = Some(step + 1);
            break;
        }
    }
    let mut worst = 0.0f32;
    let mut top_drop = 0.0f32;
    for (b, s) in boxes.iter().zip(&start) {
        if let Some(body) = world.body(*b) {
            let d = (body.position() - *s).length().to_f32();
            worst = worst.max(d);
        }
    }
    if let (Some(top), Some(s)) = (boxes.last().and_then(|b| world.body(*b)), start.last()) {
        top_drop = (s.y - top.position().y).to_f32();
    }
    println!(
        "pyramid 20 rows ({} boxes): settled (all asleep) after {:?} steps = {:.2} s simulated; mean step {:.3} ms, worst {:.3} ms; largest box displacement {:.4} m; top box sank {:.4} m",
        boxes.len(),
        settled,
        settled.map_or(0.0, |s| f64::from(s) / 60.0),
        ms(total) / f64::from(steps),
        worst_step,
        worst,
        top_drop
    );
    // Same pyramid with sleeping off: does it hold for 10 s, and what does a step cost?
    let config = WorldConfig {
        allow_sleep: false,
        ..WorldConfig::default()
    };
    let mut world = World::new(config);
    ground(&mut world);
    let boxes = pyramid(&mut world, 20);
    let start: Vec<Vec2> = boxes
        .iter()
        .filter_map(|b| world.body(*b))
        .map(renew_rigid2d::Body::position)
        .collect();
    let t = Instant::now();
    for _ in 0..600 {
        world.step(dt());
    }
    let e = t.elapsed();
    let mut worst = 0.0f32;
    for (b, s) in boxes.iter().zip(&start) {
        if let Some(body) = world.body(*b) {
            worst = worst.max((body.position() - *s).length().to_f32());
        }
    }
    println!(
        "pyramid 20 rows, sleep off, 600 steps: mean step {:.3} ms; largest box displacement after 10 s {:.4} m; contacts {}",
        ms(e) / 600.0,
        worst,
        world.counters().solved_contacts
    );
}

fn measure_pile(allow_sleep: bool) {
    let config = WorldConfig {
        allow_sleep,
        ..WorldConfig::default()
    };
    let mut world = World::new(config);
    ground(&mut world);
    // Walls.
    let walls = world.create_body(&BodyDesc::fixed());
    for x in [-21, 21] {
        let _ = world.create_shape(
            walls,
            &ShapeDesc::polygon(Polygon::new_offset_box(
                Fixed::HALF,
                Fixed::from_int(40),
                Vec2::from_ints(x, 40),
                renew_fixed::Angle::ZERO,
            )),
        );
    }
    // 1000 mixed bodies dropped in a column.
    let mut n = 0;
    'outer: for row in 0..200 {
        for col in 0..40 {
            if n == 1000 {
                break 'outer;
            }
            // Staggered rows and tilted bodies, so the column collapses into
            // a heap rather than standing in neat stacks.
            let stagger = Fixed::from_ratio((row % 3) * 3, 10);
            let x = Fixed::from_int(col) - Fixed::from_int(20) + Fixed::from_ratio(1, 5) + stagger;
            let y = Fixed::from_int(2 + row);
            let angle = renew_fixed::Angle::from_degrees((n * 37) % 360);
            let b = world.create_body(&BodyDesc::dynamic().at(Vec2::new(x, y)).rotated(angle));
            let shape = match n % 3 {
                0 => ShapeDesc::rect(Fixed::from_ratio(2, 5), Fixed::from_ratio(2, 5)),
                1 => ShapeDesc::circle(Fixed::from_ratio(2, 5)),
                _ => ShapeDesc::capsule(
                    Vec2::new(-Fixed::from_ratio(1, 4), Fixed::ZERO),
                    Vec2::new(Fixed::from_ratio(1, 4), Fixed::ZERO),
                    Fixed::from_ratio(1, 5),
                ),
            };
            let _ = world.create_shape(b, &shape);
            n += 1;
        }
    }
    let mut total = std::time::Duration::ZERO;
    let mut late = std::time::Duration::ZERO;
    let mut worst = 0.0f64;
    let mut asleep_at = None;
    for step in 0..900 {
        let t = Instant::now();
        world.step(dt());
        let e = t.elapsed();
        total += e;
        if step >= 600 {
            late += e;
        }
        worst = worst.max(ms(e));
        if asleep_at.is_none() && world.counters().awake_bodies == 0 {
            asleep_at = Some(step + 1);
        }
    }
    let ys: Vec<f32> = world
        .bodies()
        .filter(|(_, b)| b.kind() == renew_rigid2d::BodyKind::Dynamic)
        .map(|(_, b)| b.position().y.to_f32())
        .collect();
    let below = ys.iter().filter(|y| **y < 0.0).count();
    let top = ys.iter().copied().fold(f32::MIN, f32::max);
    println!("  pile check: bodies below the floor {below}, highest body y {top:.2}");
    let c = world.counters();
    println!(
        "pile of {n} bodies (boxes, circles, capsules) in a bin, sleep {}: 900 steps mean {:.3} ms, worst {:.3} ms, steps 600-900 (resting pile) mean {:.3} ms; all asleep at step {:?}; at the end awake {} solved contacts {} contacts {}",
        if allow_sleep { "on" } else { "off" },
        ms(total) / 900.0,
        worst,
        ms(late) / 300.0,
        asleep_at,
        c.awake_bodies,
        c.solved_contacts,
        c.contacts
    );
}

fn measure_bullet() {
    for (label, bullet, speed) in [("dynamic box", false, 400), ("bullet circle", true, 400)] {
        let config = WorldConfig {
            gravity: Vec2::ZERO,
            ..WorldConfig::default()
        };
        let mut world = World::new(config);
        let wall = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(10, 0)));
        let _ = world.create_shape(
            wall,
            &ShapeDesc::rect(Fixed::from_ratio(1, 100), Fixed::from_int(2)),
        );
        let mut desc = BodyDesc::dynamic()
            .at(Vec2::ZERO)
            .with_velocity(Vec2::from_ints(speed, 0), Fixed::ZERO);
        if bullet {
            desc = desc.as_bullet();
        }
        let b = world.create_body(&desc);
        let shape = if bullet {
            ShapeDesc::circle(Fixed::from_ratio(5, 100))
        } else {
            ShapeDesc::rect(Fixed::from_ratio(5, 100), Fixed::from_ratio(5, 100))
        };
        let _ = world.create_shape(b, &shape);
        let mut max_x = Fixed::MIN;
        for _ in 0..60 {
            world.step(dt());
            if let Some(body) = world.body(b) {
                max_x = max_x.max(body.position().x);
            }
        }
        let x = world.body(b).map_or(Fixed::ZERO, |b| b.position().x);
        println!(
            "{label} at {speed} m/s (6.7 m per step) at a 2 cm wall: furthest x {} (wall face at 9.99), final x {}, tunnelled: {}",
            max_x.to_f32(),
            x.to_f32(),
            max_x > Fixed::from_ratio(1001, 100)
        );
    }
}

fn measure_determinism() {
    let run = || {
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        pyramid(&mut world, 10);
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(Vec2::from_ints(-30, 3))
                .with_velocity(Vec2::from_ints(25, 4), Fixed::ZERO),
        );
        let _ = world.create_shape(
            ball,
            &ShapeDesc::circle(Fixed::HALF).with_density(Fixed::from_int(5)),
        );
        let mut digests = Vec::new();
        for _ in 0..600 {
            world.step(dt());
            digests.push(world.digest());
        }
        digests
    };
    let a = run();
    let b = run();
    println!(
        "determinism: two runs of 600 steps, digests equal at every step: {}; final digest {:016x}",
        a == b,
        a.last().copied().unwrap_or(0)
    );
}

fn main() {
    measure_pyramid();
    measure_pile(true);
    measure_pile(false);
    measure_bullet();
    measure_determinism();
}
