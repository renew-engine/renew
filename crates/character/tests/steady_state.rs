//! What moving characters cost the heap once warm: nothing per update.
//!
//! Counted by the engine's own counting allocator, installed for this test binary only. Its
//! counters are process-wide, so this file holds a single test, and the measured window is
//! retried a few times so that a stray allocation from the test harness cannot fail it. The
//! world step stays outside the window: it is the rigid crate's to keep quiet.

// The scene is fixed and its setup cannot fail; `w` is the world, `c` a character, `m` its
// movement layer.
#![allow(clippy::unwrap_used, clippy::many_single_char_names)]

use renew_character::{
    Character, CharacterDesc, CharacterShape, Movement, MovementInput, MovementSettings,
};
use renew_fixed::{Fixed, Transform3, Vec3};
use renew_memory::{CountingAllocator, counters};
use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const DT: Fixed = Fixed::from_ratio(1, 64);

fn mm(v: i32) -> Fixed {
    Fixed::from_milli(v)
}

fn v3(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::new(mm(x), mm(y), mm(z))
}

#[test]
fn character_updates_allocate_nothing_once_warm() {
    let mut w = World::new(WorldConfig::default());
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_collider(ground, &ColliderDesc::plane()).unwrap();
    // Stairs, a moving platform and a crate to push: every stage of a move gets used.
    for i in 0..6 {
        let top = 200 * (i + 1);
        let step = w.create_body(&BodyDesc::fixed().at(v3(0, top / 2, 3000 + 300 * i + 150)));
        w.create_collider(step, &ColliderDesc::cuboid(v3(6000, top / 2, 150)))
            .unwrap();
    }
    let start = v3(-3000, 400, 0);
    let platform = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(platform, &ColliderDesc::cuboid(v3(1000, 100, 1000)))
        .unwrap();
    let crate_body = w.create_body(&BodyDesc::dynamic().at(v3(3000, 400, 1500)));
    w.create_collider(
        crate_body,
        &ColliderDesc::cuboid(v3(400, 400, 400)).with_mass(Fixed::from_int(30)),
    )
    .unwrap();
    let shape = CharacterShape::capsule(mm(300), mm(1800));
    let feet = [
        v3(0, 0, 0),
        v3(-3000, 500, 0),
        v3(3000, 0, 0),
        v3(1500, 0, -1000),
    ];
    let mut cast: Vec<(Character, Movement)> = feet
        .iter()
        .map(|&p| {
            let settings = MovementSettings {
                crouch_shape: Some(CharacterShape::capsule(mm(300), mm(1100))),
                ..MovementSettings::default()
            };
            (
                Character::new(&mut w, &CharacterDesc::new(shape, p)).unwrap(),
                Movement::new(settings),
            )
        })
        .collect();
    let walk = MovementInput {
        direction: Vec3::Z,
        ..MovementInput::default()
    };
    let mut t = Fixed::ZERO;
    let mut tick = |w: &mut World, cast: &mut Vec<(Character, Movement)>, input: &MovementInput| {
        t += DT;
        let x = (t * Fixed::from_int(2)).min(Fixed::from_int(2));
        w.set_kinematic_target(platform, Transform3::from_translation(start + Vec3::X * x));
        w.step(DT);
        for (c, m) in cast.iter_mut() {
            m.update(c, w, input, DT);
        }
    };
    // Everything that may allocate happens out here: every buffer grows to its working size.
    for _ in 0..64 {
        tick(&mut w, &mut cast, &walk);
    }
    // Measured: one update of every character, world step outside the window.
    let quiet = counters::quiet_window(5, || {
        for (c, m) in &mut cast {
            m.update(c, &mut w, &walk, DT);
        }
    });
    assert!(
        quiet.is_ok(),
        "a warm character update allocated: {quiet:?}"
    );
    // For the record (not asserted: the counters are process-wide): allocations made by 64
    // more ticks of updates, each world step left out.
    let mut counted = 0;
    for _ in 0..64 {
        w.step(DT);
        let before = counters::snapshot().allocations;
        for (c, m) in &mut cast {
            m.update(c, &mut w, &walk, DT);
        }
        counted += counters::snapshot().allocations - before;
    }
    println!(
        "allocations over 64 ticks of {} character updates: {counted}",
        cast.len()
    );
    // The window measured real work.
    assert!(
        cast.iter()
            .any(|(c, _)| c.position().z > Fixed::from_int(3))
    );
}
