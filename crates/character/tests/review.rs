//! Regression tests for the findings of the crate review, one or more per finding, named
//! after it. Run with `--nocapture` to see the measured numbers.

// Scene helpers outside `#[test]` functions build fixed scenes whose setup cannot fail, and
// the scenes read best with the short names `w` (world), `c` (character) and `m` (movement).
#![allow(clippy::unwrap_used, clippy::many_single_char_names)]

use renew_character::{
    Character, CharacterDesc, CharacterShape, GroundState, HitKind, Movement, MovementEvents,
    MovementInput, MovementSettings, PROXY_LAYER, ShapeAnchor,
};
use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    AxisLocks, BodyDesc, BodyHandle, ColliderDesc, Filter, HeightField, Shape, World, WorldConfig,
};
use std::sync::Arc;

const DT: Fixed = Fixed::from_ratio(1, 64);

fn mm(v: i32) -> Fixed {
    Fixed::from_milli(v)
}

fn v3(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::new(mm(x), mm(y), mm(z))
}

fn world_with_floor() -> World {
    let mut w = World::new(WorldConfig::default());
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_collider(ground, &ColliderDesc::plane()).unwrap();
    w
}

fn add_box(w: &mut World, center: Vec3, half: Vec3, rotation: Quat) -> BodyHandle {
    let b = w.create_body(&BodyDesc::fixed().at(center).rotated(rotation));
    w.create_collider(b, &ColliderDesc::cuboid(half)).unwrap();
    b
}

fn capsule() -> CharacterShape {
    CharacterShape::capsule(mm(300), mm(1800))
}

fn spawn(w: &mut World, shape: CharacterShape, feet: Vec3) -> Character {
    Character::new(w, &CharacterDesc::new(shape, feet)).unwrap()
}

fn walk(x: i32, z: i32) -> MovementInput {
    MovementInput {
        direction: Vec3::new(mm(x), Fixed::ZERO, mm(z)),
        ..MovementInput::default()
    }
}

fn tick(
    w: &mut World,
    c: &mut Character,
    m: &mut Movement,
    input: &MovementInput,
) -> MovementEvents {
    w.step(DT);
    m.update(c, w, input, DT)
}

fn kinematic_box(w: &mut World, at: Vec3, half: Vec3) -> BodyHandle {
    let b = w.create_body(&BodyDesc::kinematic().at(at));
    w.create_collider(b, &ColliderDesc::cuboid(half)).unwrap();
    b
}

fn drive(w: &mut World, body: BodyHandle, at: Vec3) {
    assert!(w.set_kinematic_target(body, Transform3::from_translation(at)));
}

/// A ramp rising toward +Z (`rising`) or -Z at `degrees`, its top face's lower edge at
/// (0, -0.005, `edge_z`).
fn ramp(w: &mut World, degrees: i32, edge_z: i32, rising: bool) {
    let (a, lz) = if rising {
        (-degrees, -4000)
    } else {
        (degrees, 4000)
    };
    let rot = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(a));
    let lower = rot.rotate(v3(0, 50, lz));
    add_box(w, v3(0, -5, edge_z) - lower, v3(1500, 50, 4000), rot);
}

// ---- B1: crushing ----

#[test]
fn b1_descending_slab_cannot_push_the_character_through_a_floor() {
    for lowest_underside in [900, 400] {
        // A 0.1 m floor over nothing.
        let mut w = World::new(WorldConfig::default());
        add_box(&mut w, v3(0, -50, 0), v3(2000, 50, 2000), Quat::IDENTITY);
        let start = v3(0, 2300, 0);
        let slab = kinematic_box(&mut w, start, v3(2000, 100, 2000));
        let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
        let mut m = Movement::new(MovementSettings::default());
        let mut y = start.y;
        let mut lowest = Fixed::from_int(100);
        let mut squeezed = 0;
        let mut grounded_below = 0;
        for i in 0..256 {
            y = if i < 160 {
                (y - DT).max(mm(lowest_underside + 100))
            } else {
                (y + DT * Fixed::TWO).min(start.y)
            };
            drive(&mut w, slab, Vec3::new(Fixed::ZERO, y, Fixed::ZERO));
            let e = tick(&mut w, &mut c, &mut m, &MovementInput::default());
            lowest = lowest.min(c.position().y);
            squeezed += i32::from(e.moved.squeezed);
            if c.is_grounded() && c.position().y < -mm(2) {
                grounded_below += 1;
            }
        }
        println!(
            "slab down to {lowest_underside} mm: lowest feet {lowest:.4}, squeezed ticks {squeezed}, end feet {:.4} {:?}",
            c.position().y,
            c.ground().state
        );
        assert!(lowest > -mm(2), "never below the floor");
        assert_eq!(grounded_below, 0);
        assert!(squeezed > 10, "the crush is reported");
        assert!(c.is_grounded());
        if lowest_underside == 900 {
            // The slab never reached the middle of the character: it stays on the floor.
            assert!((c.position().y - mm(10)).abs() < mm(3));
        }
    }
}

#[test]
fn b1_closing_wall_cannot_push_the_character_through_a_wall() {
    let mut w = world_with_floor();
    // Static wall from z = 3.0 to 3.2.
    add_box(
        &mut w,
        v3(0, 1000, 3100),
        v3(2000, 1000, 100),
        Quat::IDENTITY,
    );
    let start = v3(0, 1000, -1000);
    let mover = kinematic_box(&mut w, start, v3(2000, 1000, 100));
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 1000));
    let mut m = Movement::new(MovementSettings::default());
    let mut z = start.z;
    let mut squeezed = 0;
    let mut furthest = Fixed::ZERO;
    for _ in 0..256 {
        // The mover's front face stops at 2.8, 0.2 m short of the static wall.
        z = (z + DT * Fixed::TWO).min(mm(2700));
        drive(&mut w, mover, Vec3::new(Fixed::ZERO, mm(1000), z));
        let e = tick(&mut w, &mut c, &mut m, &MovementInput::default());
        squeezed += i32::from(e.moved.squeezed);
        furthest = furthest.max(c.position().z);
    }
    println!(
        "closing wall: furthest axis z {furthest:.4} (front may reach 3.0), end z {:.4}, squeezed ticks {squeezed}",
        c.position().z
    );
    assert!(furthest + mm(300) <= mm(3001), "never into the static wall");
    assert!(squeezed > 10, "the crush is reported");
}

// ---- M1: slope boosting ----

fn steepening_field() -> HeightField {
    // h = 0.1 z^2 along z (45 degrees at z = 5 m), 8 m wide.
    let (rows, cols) = (120u32, 9u32);
    let mut heights = Vec::new();
    for r in 0..120 {
        let z = Fixed::from_ratio(r, 10);
        for _ in 0..cols {
            heights.push(z * z / Fixed::from_int(10));
        }
    }
    HeightField::new(
        cols,
        rows,
        Vec3::new(Fixed::ONE, Fixed::ONE, mm(100)),
        heights,
    )
    .unwrap()
}

#[test]
fn m1_steepening_terrain_does_not_launch_the_character() {
    let field = steepening_field();
    for speed in [5, 9] {
        let mut w = World::new(WorldConfig::default());
        let g = w.create_body(&BodyDesc::fixed().at(v3(-4000, 0, 0)));
        w.create_collider(
            g,
            &ColliderDesc::new(Shape::HeightField(Arc::new(field.clone()))),
        )
        .unwrap();
        let mut c = spawn(&mut w, capsule(), v3(0, 200, 1000));
        let mut m = Movement::new(MovementSettings {
            walk_speed: Fixed::from_int(speed),
            ..MovementSettings::default()
        });
        for _ in 0..16 {
            tick(&mut w, &mut c, &mut m, &MovementInput::default());
        }
        let mut rise = Fixed::ZERO;
        let mut gap = Fixed::ZERO;
        let mut airborne = 0;
        for _ in 0..192 {
            tick(&mut w, &mut c, &mut m, &walk(0, 1000));
            rise = rise.max(c.world_velocity().y);
            airborne += i32::from(c.ground().state == GroundState::Airborne);
            let p = c.position();
            if let Some(h) = field.height_at(p.x + mm(4000), p.z) {
                gap = gap.max(p.y - h);
            }
        }
        println!(
            "steepening terrain at {speed} m/s: end z {:.2}, upward speed {rise:.3}, gap {gap:.3}, airborne {airborne}",
            c.position().z
        );
        assert_eq!(airborne, 0);
        assert!(rise < mm(300));
        // On a 45 degree slope the capsule's lowest point sits r (sqrt 2 - 1) = 0.124 m above
        // the ground under its axis; a launch shows as more than that.
        assert!(gap < mm(150));
    }
}

#[test]
fn m1_ramp_at_the_slope_limit_is_walkable_everywhere() {
    let mut w = world_with_floor();
    ramp(&mut w, 45, 2000, true);
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings::default());
    let mut landed = 0;
    let mut not_grounded = 0;
    let mut top = Fixed::ZERO;
    for _ in 0..96 {
        let e = tick(&mut w, &mut c, &mut m, &walk(0, 1000));
        landed += i32::from(e.moved.landed);
        not_grounded += i32::from(!c.is_grounded());
        top = top.max(c.position().y);
    }
    println!("45 degree ramp: top {top:.3}, not grounded {not_grounded}, landed {landed}");
    assert_eq!((not_grounded, landed), (0, 0));
    assert!(top > Fixed::TWO);
}

// ---- M2: V crevice ----

#[test]
fn m2_a_crevice_of_steep_slopes_is_ground() {
    let mut w = World::new(WorldConfig::default());
    ramp(&mut w, 60, 0, true);
    ramp(&mut w, 60, 0, false);
    let mut c = spawn(&mut w, capsule(), v3(0, 2000, 0));
    let mut m = Movement::new(MovementSettings::default());
    let mut grounded = 0;
    let mut jumped = false;
    for i in 0..256 {
        let input = MovementInput {
            jump: i == 200,
            ..MovementInput::default()
        };
        let e = tick(&mut w, &mut c, &mut m, &input);
        jumped |= e.jumped;
        if (64..200).contains(&i) && c.is_grounded() {
            grounded += 1;
        }
    }
    println!("V crevice: grounded {grounded}/136 settled ticks, jumped {jumped}");
    assert_eq!(grounded, 136);
    assert!(jumped);
}

// ---- M3: rising dynamic platform ----

#[test]
fn m3_a_rising_dynamic_platform_keeps_the_character() {
    for speed in [2000, 3000] {
        let mut w = World::new(WorldConfig::default());
        let deck = w.create_body(
            &BodyDesc::dynamic()
                .at(v3(0, 1000, 0))
                .with_gravity_scale(Fixed::ZERO)
                .with_locks(
                    AxisLocks::ALL_ANGULAR
                        .union(AxisLocks::LIN_X)
                        .union(AxisLocks::LIN_Z),
                ),
        );
        w.create_collider(
            deck,
            &ColliderDesc::cuboid(v3(1500, 100, 1500)).with_mass(Fixed::from_int(500)),
        )
        .unwrap();
        let mut c = spawn(&mut w, capsule(), v3(0, 1100, 0));
        let mut m = Movement::new(MovementSettings::default());
        let mut left = 0;
        let mut airborne = 0;
        let mut gap = Fixed::ZERO;
        for _ in 0..64 {
            w.set_linear_velocity(deck, Vec3::Y * mm(speed));
            let e = tick(&mut w, &mut c, &mut m, &MovementInput::default());
            left += i32::from(e.moved.left_ground);
            airborne += i32::from(!c.is_grounded());
            gap = gap.max(c.position().y - (w.body(deck).unwrap().position().y + mm(100)));
        }
        println!(
            "dynamic deck rising at {:.1} m/s: left {left}, airborne {airborne}, gap {gap:.4}",
            mm(speed)
        );
        assert_eq!((left, airborne), (0, 0));
        assert!(gap < mm(25));
    }
}

// ---- M4: narrow gaps ----

#[test]
fn m4_a_corridor_barely_wider_than_the_character_is_walkable() {
    for width in [605, 610, 611] {
        let mut w = world_with_floor();
        let half = Fixed::from_milli(width) / Fixed::TWO;
        add_box(
            &mut w,
            Vec3::new(-half - mm(100), mm(1000), mm(10_000)),
            v3(100, 1000, 12_000),
            Quat::IDENTITY,
        );
        add_box(
            &mut w,
            Vec3::new(half + mm(100), mm(1000), mm(10_000)),
            v3(100, 1000, 12_000),
            Quat::IDENTITY,
        );
        let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
        let mut m = Movement::new(MovementSettings::default());
        for _ in 0..64 {
            tick(&mut w, &mut c, &mut m, &walk(300, 1000));
        }
        let x = c.position().x;
        println!(
            "corridor {width} mm: progress {:.3} m in 1 s, x {x:.4}",
            c.position().z
        );
        assert!(c.position().z > Fixed::from_int(4));
        assert!(x.abs() + mm(300) <= half);
    }
}

// ---- M5: teleport and the proxy ----

#[test]
fn m5_teleport_after_an_update_moves_the_proxy_for_good() {
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings::default());
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    c.teleport(&mut w, v3(0, 0, 20_000));
    let proxy = c.proxy_body().unwrap();
    w.step(DT);
    let z = w.body(proxy).unwrap().position().z;
    println!("proxy after teleport and a step: z {z:.3}");
    assert!((z - Fixed::from_int(20)).abs() < mm(5));

    // A shape change after an update keeps the proxy where the new shape is.
    tick(&mut w, &mut c, &mut m, &MovementInput::default());
    c.try_set_shape(
        &mut w,
        CharacterShape::capsule(mm(300), mm(1000)),
        ShapeAnchor::Feet,
    )
    .unwrap();
    w.step(DT);
    let y = w.body(proxy).unwrap().position().y;
    println!("proxy after a shape change and a step: y {y:.3}");
    assert!((y - mm(510)).abs() < mm(5));
}

// ---- m1: target-driven kinematic bodies ----

/// Drops the character from `drop` metres onto a deck moving at 3 m/s and returns how far
/// it slid along the deck over the rest of the second.
fn landing_slip(by_target: bool, drop: i32) -> Fixed {
    let mut w = world_with_floor();
    let start = v3(0, 1000, 0);
    let deck = kinematic_box(&mut w, start, v3(3000, 100, 20_000));
    let speed = Fixed::from_int(3);
    let mut c = spawn(&mut w, capsule(), v3(0, 1100 + drop, 0));
    let mut m = Movement::new(MovementSettings::default());
    let mut t = Fixed::ZERO;
    let mut landed_at = None;
    for i in 0..128 {
        t += DT;
        if by_target {
            drive(&mut w, deck, start + Vec3::Z * (speed * t));
        } else {
            w.set_linear_velocity(deck, Vec3::Z * speed);
        }
        let e = tick(&mut w, &mut c, &mut m, &MovementInput::default());
        if e.moved.landed && landed_at.is_none() {
            let rel = c.position().z - w.body(deck).unwrap().position().z;
            landed_at = Some((i, rel));
        }
    }
    let (_, rel0) = landed_at.unwrap();
    let rel = c.position().z - w.body(deck).unwrap().position().z;
    rel - rel0
}

#[test]
fn m1_minor_target_and_velocity_driven_decks_behave_alike() {
    // From 0.5 m the deck is seen a tick before landing; from 6 m it is first met in the
    // landing tick and its speed is only known one tick later.
    for drop in [500, 6000] {
        let a = landing_slip(true, drop);
        let b = landing_slip(false, drop);
        println!(
            "slip after a {drop} mm drop onto a 3 m/s deck: target-driven {a:.4}, velocity-driven {b:.4}"
        );
        assert!((a - b).abs() < mm(15));
    }
    // Falling at 30 m/s (0.47 m a tick), last seen 0.3 m above the deck: it is first met in
    // the landing tick. Afterwards the character's world velocity is what it was (zero along
    // the deck), however the deck is driven.
    for by_target in [true, false] {
        let mut w = world_with_floor();
        let start = v3(0, 1000, 0);
        let deck = kinematic_box(&mut w, start, v3(3000, 100, 20_000));
        let mut c = spawn(&mut w, capsule(), v3(0, 4223, 0));
        let mut t = Fixed::ZERO;
        let mut landed = false;
        for _ in 0..12 {
            t += DT;
            if by_target {
                drive(&mut w, deck, start + Vec3::Z * (Fixed::from_int(3) * t));
            } else {
                w.set_linear_velocity(deck, Vec3::Z * Fixed::from_int(3));
            }
            w.step(DT);
            let v = if c.is_grounded() {
                c.velocity()
            } else {
                -Vec3::Y * Fixed::from_int(30)
            };
            landed |= c.move_and_slide(&mut w, v, DT).landed;
        }
        let vz = c.world_velocity().z;
        println!(
            "fast landing, deck driven by {}: world velocity along the deck {vz:.4}",
            if by_target { "target" } else { "velocity" }
        );
        assert!(landed && vz.abs() < mm(50));
    }
}

// ---- m3: jump on the landing tick ----

#[test]
fn m3_minor_a_jump_pressed_on_the_landing_tick_fires_without_a_buffer() {
    let run = |press: Option<i32>| -> (Option<i32>, Option<i32>) {
        let mut w = world_with_floor();
        let mut c = spawn(&mut w, capsule(), v3(0, 1000, 0));
        let mut m = Movement::new(MovementSettings {
            jump_buffer_time: Fixed::ZERO,
            ..MovementSettings::default()
        });
        let (mut landed, mut jumped) = (None, None);
        for i in 0..80 {
            let input = MovementInput {
                jump: press.is_some_and(|p| i >= p && i < p + 20),
                ..MovementInput::default()
            };
            let e = tick(&mut w, &mut c, &mut m, &input);
            if e.moved.landed && landed.is_none() {
                landed = Some(i);
            }
            if e.jumped && jumped.is_none() {
                jumped = Some(i);
            }
        }
        (landed, jumped)
    };
    let (land, _) = run(None);
    let land = land.unwrap();
    let (_, jumped) = run(Some(land));
    println!("no buffer: landing tick {land}, jump at {jumped:?}");
    assert!(jumped.is_some_and(|j| j <= land + 1));
}

// ---- m4: jump hold under a ceiling ----

#[test]
fn m4_minor_jump_hold_ends_at_a_ceiling() {
    let mut w = world_with_floor();
    add_box(&mut w, v3(0, 2600, 0), v3(2000, 200, 2000), Quat::IDENTITY);
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings {
        jump_hold_time: mm(250),
        ..MovementSettings::default()
    });
    let mut pressed = 0;
    for i in 0..64 {
        let input = MovementInput {
            jump: i < 40,
            ..MovementInput::default()
        };
        tick(&mut w, &mut c, &mut m, &input);
        if c.hits().iter().any(|h| h.kind == HitKind::Ceiling) {
            pressed += 1;
        }
    }
    println!("ticks against the ceiling with a 0.25 s hold: {pressed}");
    assert!(pressed <= 2);
}

// ---- m5: characters overlapping ----

#[test]
fn m5_minor_characters_at_rest_do_not_overlap() {
    let mut w = world_with_floor();
    let mut a = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut b = spawn(&mut w, capsule(), v3(0, 0, 4000));
    let mut ma = Movement::new(MovementSettings::default());
    let mut mb = Movement::new(MovementSettings::default());
    for i in 0..256 {
        let (ia, ib) = if i < 128 {
            (walk(0, 1000), walk(0, -1000))
        } else {
            (walk(0, 0), walk(0, 0))
        };
        w.step(DT);
        ma.update(&mut a, &mut w, &ia, DT);
        mb.update(&mut b, &mut w, &ib, DT);
    }
    let d = (b.position() - a.position()).length();
    println!("two characters at rest: axis distance {d:.4} (touching 0.600)");
    assert!(d >= mm(600));
    assert!(d < mm(640));
}

// ---- m6: step height ----

#[test]
fn m6_minor_step_height_is_a_hard_limit() {
    for (name, shape) in [
        ("capsule r0.3", capsule()),
        ("capsule r0.5", CharacterShape::capsule(mm(500), mm(1800))),
        ("box", CharacterShape::cuboid(v3(250, 900, 250))),
    ] {
        for (h, climbs) in [(340, true), (350, true), (356, false), (370, false)] {
            let mut w = world_with_floor();
            add_box(
                &mut w,
                v3(0, h / 2, 8000),
                v3(1500, h / 2, 6000),
                Quat::IDENTITY,
            );
            let mut c = spawn(&mut w, shape, Vec3::ZERO);
            let mut m = Movement::new(MovementSettings::default());
            for _ in 0..96 {
                tick(&mut w, &mut c, &mut m, &walk(0, 1000));
            }
            let up = c.position().y > mm(h - 50);
            println!(
                "{name} step {h} mm: {}",
                if up { "climbed" } else { "blocked" }
            );
            assert_eq!(up, climbs, "{name} {h}");
        }
    }
}

// ---- m8: settings sanitized ----

#[test]
fn m8_minor_movement_settings_are_sanitized() {
    // A negative terminal speed: the character still falls and lands.
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), v3(0, 1000, 0));
    let mut m = Movement::new(MovementSettings {
        max_fall_speed: -Fixed::from_int(5),
        ..MovementSettings::default()
    });
    let mut highest = Fixed::ZERO;
    for _ in 0..64 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        highest = highest.max(c.position().y);
    }
    assert!(highest <= mm(1000) && c.is_grounded());

    // Negative air control: steering forward in the air never pushes backward.
    let mut c = spawn(&mut w, capsule(), v3(0, 3000, 5000));
    let mut m = Movement::new(MovementSettings {
        air_control: -Fixed::ONE,
        ..MovementSettings::default()
    });
    let mut back = Fixed::ZERO;
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &walk(0, 1000));
        back = back.min(c.velocity().z);
    }
    // Negative braking and friction: letting go on the ground never speeds up.
    let mut c = spawn(&mut w, capsule(), v3(0, 0, -5000));
    let mut m = Movement::new(MovementSettings::default());
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &walk(0, 1000));
    }
    m.settings_mut().braking = -Fixed::from_int(30);
    m.settings_mut().ground_friction = -Fixed::from_int(8);
    let mut fastest = Fixed::ZERO;
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        fastest = fastest.max(c.velocity().length());
    }
    println!(
        "broken settings: highest {highest:.3}, backward air speed {back:.3}, fastest after letting go {fastest:.3}"
    );
    assert!(back >= Fixed::ZERO);
    assert!(fastest <= Fixed::from_int(5));
}

// ---- m9: momentum with restitution ----

#[test]
fn m9_minor_a_bouncy_body_striking_the_character_keeps_momentum() {
    for (mass, restitution) in [(100, 0), (100, 500), (800, 500)] {
        let mut w = World::new(WorldConfig::default());
        let g = w.create_body(&BodyDesc::fixed());
        w.create_collider(g, &ColliderDesc::plane().with_friction(Fixed::ZERO))
            .unwrap();
        let b = w.create_body(
            &BodyDesc::dynamic()
                .at(v3(0, 500, 3000))
                .with_velocity(Vec3::Z * -Fixed::from_int(3), Vec3::ZERO)
                .with_locks(AxisLocks::ALL_ANGULAR),
        );
        w.create_collider(
            b,
            &ColliderDesc::cuboid(v3(500, 500, 500))
                .with_mass(Fixed::from_int(mass))
                .with_friction(Fixed::ZERO)
                .with_restitution(mm(restitution)),
        )
        .unwrap();
        let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
        let mc = c.config().mass;
        let mb = Fixed::from_int(mass);
        for _ in 0..96 {
            w.step(DT);
            let v = c.velocity();
            c.move_and_slide(&mut w, v, DT);
        }
        let p = mb * w.body(b).unwrap().linear_velocity().z + mc * c.world_velocity().z;
        let p0 = mb * -Fixed::from_int(3);
        println!(
            "{mass} kg, restitution {:.1}: momentum {p0:.1} -> {p:.1}",
            mm(restitution)
        );
        assert!((p - p0).abs() < p0.abs() / Fixed::from_int(50));
    }
}

// ---- m10: carry sweep and proxy-layer bodies ----

#[test]
fn m10_the_carry_sweep_sees_bodies_on_the_proxy_layer() {
    let mut w = World::new(WorldConfig::default());
    let proxy_layer = Filter::new(PROXY_LAYER, u32::MAX);
    // A lift and a ceiling, both on the proxy layer (as other characters' proxies are).
    let start = v3(0, 400, 0);
    let lift = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(
        lift,
        &ColliderDesc::cuboid(v3(1000, 100, 1000)).with_filter(proxy_layer),
    )
    .unwrap();
    let ceiling = w.create_body(&BodyDesc::fixed().at(v3(0, 2700, 0)));
    w.create_collider(
        ceiling,
        &ColliderDesc::cuboid(v3(1000, 100, 1000)).with_filter(proxy_layer),
    )
    .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 500, 0));
    assert!(c.is_grounded());
    // The head is at 2.31, the ceiling's underside at 2.6: a 0.29 m gap. The lift rises 0.5 m.
    drive(&mut w, lift, start + Vec3::Y * mm(500));
    w.step(DT);
    let r = c.move_and_slide(&mut w, Vec3::ZERO, DT);
    let top = c.position().y + mm(1800);
    println!(
        "carried {:.3}, head {top:.3} under a ceiling at 2.6, squeezed {}",
        r.carried.y, r.squeezed
    );
    assert!(r.carried.y < mm(290));
    assert!(top <= mm(2600));
}

// ---- m11: queries take a shared reference ----

#[test]
fn m11_minor_fits_is_a_shared_query() {
    let mut w = world_with_floor();
    add_box(&mut w, v3(0, 2500, 0), v3(1000, 100, 1000), Quat::IDENTITY);
    let c = spawn(&mut w, capsule(), Vec3::ZERO);
    let shared: &Character = &c;
    assert!(shared.fits(
        &w,
        CharacterShape::capsule(mm(300), mm(2300)),
        ShapeAnchor::Feet
    ));
    assert!(!shared.fits(
        &w,
        CharacterShape::capsule(mm(300), mm(2500)),
        ShapeAnchor::Feet
    ));
}

#[test]
fn proxies_are_optional_and_removed_explicitly() {
    use renew_character::{CharacterError, ProxyDesc};
    let mut w = world_with_floor();
    let invalid = CharacterShape::sphere(Fixed::ZERO);
    let fail = |w: &mut World, desc: CharacterDesc| {
        assert!(matches!(
            Character::new(w, &desc),
            Err(CharacterError::InvalidShape)
        ));
    };
    fail(&mut w, CharacterDesc::new(invalid, Vec3::ZERO));
    fail(
        &mut w,
        CharacterDesc::new(capsule(), Vec3::ZERO).with_proxy(Some(ProxyDesc {
            inset: Fixed::ONE,
            ..Default::default()
        })),
    );
    let c = spawn(&mut w, capsule(), Vec3::ZERO);
    let body = c.proxy_body().unwrap();
    c.remove(&mut w);
    assert!(w.body(body).is_none());
    let angle = Angle::from_degrees(90);
    let mut c = Character::new(
        &mut w,
        &CharacterDesc::new(capsule(), Vec3::ZERO)
            .with_proxy(None)
            .with_facing(angle),
    )
    .unwrap();
    assert!(c.proxy_body().is_none());
    assert_eq!(c.facing(), angle);
    assert!(c.forward().x > mm(999));
    assert_eq!(c.pose(), Transform3::new(c.center(), c.rotation()));
    assert!(!c.fits(&w, invalid, ShapeAnchor::Feet));
    assert_eq!(c.shape().inner_radius(), mm(300));
    let sphere = CharacterShape::sphere(mm(300));
    let block = CharacterShape::cuboid(v3(200, 300, 400));
    for shape in [sphere, block] {
        let old = c.digest();
        c.try_set_shape(&mut w, shape, ShapeAnchor::Feet).unwrap();
        assert_ne!(old, c.digest());
        assert_eq!(shape.height(), mm(300) * Fixed::TWO);
    }
    assert_eq!(block.inner_radius(), mm(200));
    let pos = c.position();
    c.move_and_slide(&mut w, Vec3::X, Fixed::ZERO);
    assert_eq!(pos, c.position());
    c.move_and_slide(&mut w, Vec3::X, DT);
    assert!(c.position().x > pos.x);
    c.set_velocity(Vec3::Y * Fixed::from_int(5000));
    assert_eq!(c.velocity(), Vec3::Y * Fixed::from_int(1000));
    c.set_up(Vec3::Z);
    c.set_up(Vec3::ZERO);
    assert_eq!(c.up(), Vec3::Z);
    c.remove(&mut w);
}

#[test]
fn changing_shape_on_a_deck_reanchors_and_removing_the_deck_drops_support() {
    use renew_character::{CharacterError, PlatformLeave};
    let mut w = World::new(WorldConfig::default());
    let deck = kinematic_box(&mut w, v3(0, -500, 0), v3(1000, 500, 1000));
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    assert!(c.is_grounded());
    c.try_set_shape(&mut w, CharacterShape::sphere(mm(300)), ShapeAnchor::Center)
        .unwrap();
    let old = c.digest();
    let mut config = *c.config();
    config.rotate_with_platform = false;
    config.platform_leave = PlatformLeave::AddUpwardVelocity;
    c.set_config(config);
    assert_ne!(old, c.digest());
    let new = c.digest();
    config.platform_leave = PlatformLeave::Ignore;
    c.set_config(config);
    assert_ne!(new, c.digest());
    c.move_and_slide(&mut w, Vec3::ZERO, DT);
    assert_eq!(c.last_report().carried, Vec3::ZERO);
    c.teleport(&mut w, Vec3::ZERO);
    w.remove_body(deck);
    c.move_and_slide(&mut w, Vec3::ZERO, DT);
    assert!(!c.is_grounded());
    w.remove_body(c.proxy_body().unwrap());
    let err = c
        .try_set_shape(&mut w, capsule(), ShapeAnchor::Feet)
        .unwrap_err();
    assert!(matches!(
        err,
        CharacterError::Rigid(renew_rigid::RigidError::StaleBody)
    ));
    assert!(err.to_string().contains("rigid world refused"));
    assert!(CharacterError::Blocked.to_string().contains("does not fit"));
    assert!(
        CharacterError::InvalidShape
            .to_string()
            .contains("not valid")
    );
}

#[test]
fn crouch_shape_and_anchor_affect_future_motion_even_while_standing() {
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings {
        crouch_shape: None,
        surface_friction: Fixed::ONE,
        ..Default::default()
    });
    let input = MovementInput {
        crouch: true,
        direction: Vec3::X,
        ..Default::default()
    };
    let first = m.digest();
    assert_eq!(
        m.update(&mut c, &mut w, &input, Fixed::ZERO),
        MovementEvents::default()
    );
    assert_eq!(first, m.digest());
    assert!(!m.update(&mut c, &mut w, &input, DT).crouched);
    assert!(c.velocity().x > Fixed::ZERO);
    assert_eq!(m.air_jumps_used(), 0);
    assert!(!m.is_jumping());
    m.settings_mut().crouch_anchor_in_air = ShapeAnchor::Feet;
    m.settings_mut().crouch_shape = Some(CharacterShape::sphere(mm(200)));
    let sphere = m.digest();
    m.settings_mut().crouch_shape = Some(CharacterShape::cuboid(v3(200, 200, 200)));
    assert_ne!(sphere, m.digest());
    let feet = m.digest();
    m.settings_mut().crouch_anchor_in_air = ShapeAnchor::Center;
    assert_ne!(feet, m.digest());
    m.settings_mut().crouch_shape = Some(CharacterShape::sphere(Fixed::ZERO));
    assert!(!m.update(&mut c, &mut w, &input, DT).crouched);
    assert_eq!(c.shape(), capsule());
}

#[test]
fn impacts_from_a_row_of_boxes_reach_a_proxy_created_first() {
    let mut w = world_with_floor();
    let mut c = spawn(
        &mut w,
        CharacterShape::cuboid(v3(5000, 900, 300)),
        Vec3::ZERO,
    );
    for i in -4..=4 {
        let body = w.create_body(
            &BodyDesc::dynamic()
                .at(v3(i * 1000, 500, 700))
                .with_velocity(-Vec3::Z * Fixed::from_int(6), Vec3::ZERO),
        );
        w.create_collider(
            body,
            &ColliderDesc::cuboid(v3(300, 500, 350)).with_mass(Fixed::ONE),
        )
        .unwrap();
    }
    let mut knock = Fixed::ZERO;
    for _ in 0..4 {
        w.step(DT);
        let v = c.velocity();
        knock += c.move_and_slide(&mut w, v, DT).knocked.z;
    }
    assert!(knock < Fixed::ZERO);
}
