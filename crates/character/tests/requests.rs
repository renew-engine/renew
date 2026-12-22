//! Regression tests for problems reported by users of the crate, one per report.

// Scene helpers outside `#[test]` functions build fixed scenes whose setup cannot fail, and
// the scenes read best with the short names `w` (world), `c` (character) and `m` (movement).
#![allow(clippy::unwrap_used, clippy::many_single_char_names)]

use renew_character::{
    Character, CharacterDesc, CharacterShape, GroundState, Movement, MovementInput,
    MovementSettings,
};
use renew_fixed::{Fixed, Vec3};
use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};

const DT: Fixed = Fixed::from_ratio(1, 64);

fn mm(v: i32) -> Fixed {
    Fixed::from_milli(v)
}

fn v3(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::new(mm(x), mm(y), mm(z))
}

/// A hurdle: a 1.5 x 0.04 x 0.04 m static bar with its top 0.57 m above the floor, along X
/// at z = 2.
fn hurdle() -> World {
    let mut w = World::new(WorldConfig::default());
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_collider(ground, &ColliderDesc::plane()).unwrap();
    let bar = w.create_body(&BodyDesc::fixed().at(v3(0, 550, 2000)));
    w.create_collider(bar, &ColliderDesc::cuboid(v3(750, 20, 20)))
        .unwrap();
    w
}

/// Showcase report: a capsule that landed on a thin bar stayed on it, `Sliding` every tick,
/// with its velocity growing without bound and its position not changing. It must either roll
/// off or stand, with a bounded velocity.
#[test]
fn request_showcase2_a_character_landing_on_a_thin_bar_does_not_stick_sliding() {
    let capsule = CharacterShape::capsule(mm(280), mm(1700));
    let cube = CharacterShape::cuboid(v3(250, 850, 250));
    for (name, shape) in [("capsule", capsule), ("box", cube)] {
        // Axis past the bar's middle by more than the perch radius, by less than the shape.
        for (past, push) in [(180, -1000), (180, 0), (180, 1000), (220, -1000)] {
            let mut w = hurdle();
            let mut c = Character::new(&mut w, &CharacterDesc::new(shape, v3(0, 700, 2000 + past)))
                .unwrap();
            let mut m = Movement::new(MovementSettings::default());
            let input = MovementInput {
                direction: Vec3::new(Fixed::ZERO, Fixed::ZERO, mm(push)),
                ..MovementInput::default()
            };
            let mut fastest = Fixed::ZERO;
            let mut sliding = 0;
            let mut still = 0;
            for _ in 0..192 {
                let before = c.position();
                w.step(DT);
                m.update(&mut c, &mut w, &input, DT);
                fastest = fastest.max(c.velocity().length());
                if c.ground().state == GroundState::Sliding {
                    sliding += 1;
                    if (c.position() - before).length() < mm(1) {
                        still += 1;
                    }
                }
            }
            let on_bar = c.position().y > mm(500);
            println!(
                "{name}, axis {past} mm past the bar, push {push}: end y {:.3} z {:.3} {:?}, sliding ticks {sliding} (motionless {still}), fastest {fastest:.2} m/s",
                c.position().y,
                c.position().z,
                c.ground().state
            );
            // Walking at 5 m/s while dropping 0.57 m off the bar reaches about 6 m/s.
            assert!(
                fastest < Fixed::from_int(8),
                "{name} {past} {push}: velocity bounded"
            );
            assert!(
                !on_bar || c.is_grounded(),
                "{name} {past} {push}: rolled off the bar or stands on it"
            );
            assert!(
                still <= 2,
                "{name} {past} {push}: never stuck sliding in place"
            );
        }
    }
}

/// The showcase's approach: walking at the bar and hopping onto it (2 m/s, a jump just high
/// enough to clear it), at every take-off tick over a metre and a half, so that some landings
/// come down on the bar and on its edges.
#[test]
fn request_showcase2_jumping_onto_a_thin_bar_never_sticks() {
    let mut landed_on_bar = 0;
    let runs = 48;
    for take_off in 0..runs {
        let mut w = hurdle();
        let shape = CharacterShape::capsule(mm(280), mm(1700));
        let mut c = Character::new(&mut w, &CharacterDesc::new(shape, v3(0, 0, -1000))).unwrap();
        let mut m = Movement::new(MovementSettings {
            walk_speed: Fixed::TWO,
            air_speed: Fixed::TWO,
            jump_speed: mm(3800),
            ..MovementSettings::default()
        });
        let mut fastest = Fixed::ZERO;
        let mut still = 0;
        let mut touched = false;
        for i in 0..256 {
            let input = MovementInput {
                direction: Vec3::Z,
                // Held through the hop: a tap is a short hop.
                jump: (take_off + 16..take_off + 56).contains(&i),
                ..MovementInput::default()
            };
            let before = c.position();
            w.step(DT);
            m.update(&mut c, &mut w, &input, DT);
            fastest = fastest.max(c.velocity().length());
            touched |= c.ground().is_supported() && c.position().y > mm(500);
            if c.ground().state == GroundState::Sliding && (c.position() - before).length() < mm(1)
            {
                still += 1;
            }
        }
        landed_on_bar += i32::from(touched);
        assert!(
            fastest < Fixed::from_int(8),
            "take-off {take_off}: velocity bounded"
        );
        assert!(
            still <= 2,
            "take-off {take_off}: never stuck sliding in place"
        );
        assert!(
            c.position().y < mm(50),
            "take-off {take_off}: ends on the floor"
        );
    }
    println!("jumps that came down on the bar: {landed_on_bar} of {runs}");
    assert!(landed_on_bar > 0, "some jumps land on the bar");
}
