//! Scenes built from rigid bodies, driven tick by tick, with the outcome asserted.
//! Run with `--nocapture` to see the measured numbers.

// Scene helpers outside `#[test]` functions build fixed scenes whose setup cannot fail, and
// the scenes read best with the short names `w` (world), `c` (character) and `m` (movement).
#![allow(clippy::unwrap_used, clippy::many_single_char_names)]

use renew_character::{
    Character, CharacterConfig, CharacterDesc, CharacterShape, GroundState, HitKind, Movement,
    MovementInput, MovementSettings, PlatformLeave,
};
use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{AxisLocks, BodyDesc, BodyHandle, ColliderDesc, Filter, World, WorldConfig};

/// 1/64 s: a power of two, so tick times are exact.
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

fn forward(z_milli: i32) -> MovementInput {
    MovementInput {
        direction: Vec3::new(Fixed::ZERO, Fixed::ZERO, mm(z_milli)),
        ..MovementInput::default()
    }
}

fn tick(w: &mut World, c: &mut Character, m: &mut Movement, input: &MovementInput) {
    w.step(DT);
    m.update(c, w, input, DT);
}

fn show(label: &str, v: Fixed) {
    println!("{label}: {v:.3}");
}

/// Eight steps 0.2 m high and 0.3 m deep starting at z = 2, then a landing.
fn build_stairs(w: &mut World) {
    for i in 0..8 {
        let top = 200 * (i + 1);
        add_box(
            w,
            v3(0, top / 2, 2000 + 300 * i + 150),
            v3(1500, top / 2, 150),
            Quat::IDENTITY,
        );
    }
    add_box(
        w,
        v3(0, 800, 4400 + 3000),
        v3(1500, 800, 3000),
        Quat::IDENTITY,
    );
}

#[test]
fn walks_up_and_down_stairs() {
    for (name, shape) in [
        ("capsule", capsule()),
        ("sphere", CharacterShape::sphere(mm(350))),
        ("box", CharacterShape::cuboid(v3(250, 900, 250))),
    ] {
        let mut w = world_with_floor();
        build_stairs(&mut w);
        let mut c = spawn(&mut w, shape, v3(0, 0, 0));
        let mut m = Movement::new(MovementSettings::default());
        assert!(c.is_grounded(), "{name} starts grounded");
        let mut airborne = 0;
        let mut climbed = Fixed::ZERO;
        let mut max_rise = Fixed::ZERO;
        for _ in 0..100 {
            let before = c.position().y;
            tick(&mut w, &mut c, &mut m, &forward(1000));
            climbed += m_report_step(&c);
            max_rise = max_rise.max(c.position().y - before);
            if !c.is_grounded() {
                airborne += 1;
            }
        }
        println!(
            "{name} up: z {:.3} y {:.3}, airborne ticks {airborne}, step height total {:.3}, largest rise in a tick {:.3}",
            c.position().z,
            c.position().y,
            climbed,
            max_rise
        );
        assert!(c.position().z > mm(6000), "{name} reached the landing");
        assert!(
            (c.position().y - mm(1600)).abs() < mm(30),
            "{name} stands on the landing"
        );
        assert!(
            airborne <= 4,
            "{name} kept its footing ({airborne} airborne ticks)"
        );

        // And back down.
        let mut airborne = 0;
        let mut snapped = Fixed::ZERO;
        for _ in 0..100 {
            tick(&mut w, &mut c, &mut m, &forward(-1000));
            snapped += c.last_report().snapped_down;
            if !c.is_grounded() {
                airborne += 1;
            }
        }
        println!(
            "{name} down: z {:.3} y {:.3}, airborne ticks {airborne}, snapped {:.3}",
            c.position().z,
            c.position().y,
            snapped
        );
        assert!(c.position().z < mm(1500));
        assert!(c.position().y < mm(30));
        assert!(
            airborne <= 4,
            "{name} walked down without falling ({airborne})"
        );
    }
}

fn m_report_step(c: &Character) -> Fixed {
    c.last_report().stepped_up
}

#[test]
fn a_step_too_high_blocks() {
    let mut w = world_with_floor();
    add_box(&mut w, v3(0, 250, 3000), v3(1500, 250, 500), Quat::IDENTITY);
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
    let mut m = Movement::new(MovementSettings::default());
    let mut wall_hits = 0;
    for _ in 0..128 {
        tick(&mut w, &mut c, &mut m, &forward(1000));
        wall_hits += c.hits().iter().filter(|h| h.kind == HitKind::Wall).count();
    }
    show("blocked at z", c.position().z);
    assert!(c.position().y < mm(20));
    assert!(c.position().z < mm(2500));
    assert!(wall_hits > 0);
}

/// A ramp rising toward +Z at `degrees`, its top face meeting the floor at z = 2 and running
/// 8 m up the slope.
fn build_ramp(w: &mut World, degrees: i32) -> Quat {
    let rot = Quat::from_axis_angle(Vec3::X, -Angle::from_degrees(degrees));
    let lower_edge = rot.rotate(v3(0, 50, -4000));
    let center = v3(0, -5, 2000) - lower_edge;
    add_box(w, center, v3(1500, 50, 4000), rot);
    rot
}

#[test]
fn ramps_up_to_the_slope_limit_are_climbed_and_steeper_ones_are_not() {
    for degrees in [20, 40, 50, 70] {
        let mut w = world_with_floor();
        build_ramp(&mut w, degrees);
        let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
        let mut m = Movement::new(MovementSettings::default());
        // 1.5 s: about 1.1 s on the ramp, short of its upper end.
        let mut top = Fixed::ZERO;
        let mut grounded = 0;
        for _ in 0..96 {
            tick(&mut w, &mut c, &mut m, &forward(1000));
            top = top.max(c.position().y);
            if c.is_grounded() {
                grounded += 1;
            }
        }
        println!(
            "ramp {degrees} deg: highest feet {:.3} m, grounded {grounded}/96 ticks, state {:?}",
            top,
            c.ground().state
        );
        if degrees <= 40 {
            assert!(top > mm(1500), "{degrees} deg climbed");
            assert!(grounded == 96, "{degrees} deg walked, not hopped");
        } else {
            assert!(top < mm(400), "{degrees} deg not climbed");
        }
    }
}

#[test]
fn steep_ground_slides_and_walkable_ground_holds() {
    // Dropped onto a 60 degree slope: slides down and stands at its foot.
    let mut w = world_with_floor();
    let rot = build_ramp(&mut w, 60);
    let on_slope = v3(0, 50, 2000) + rot.rotate(v3(0, 0, 3000)) + v3(0, 300, 0);
    let mut c = spawn(&mut w, capsule(), on_slope);
    let mut m = Movement::new(MovementSettings::default());
    let start = c.position();
    let mut slid = 0;
    for _ in 0..256 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        if c.ground().state == GroundState::Sliding {
            slid += 1;
        }
    }
    println!(
        "60 deg: from y {:.3} to y {:.3}, sliding ticks {slid}, end state {:?}",
        start.y,
        c.position().y,
        c.ground().state
    );
    assert!(slid > 10);
    assert!(c.position().y < mm(50));
    assert!(c.is_grounded());

    // Standing still on a 30 degree slope: no creep.
    let mut w = world_with_floor();
    let rot = build_ramp(&mut w, 30);
    let on_slope = v3(0, 50, 2000) + rot.rotate(v3(0, 0, 3000)) + v3(0, 100, 0);
    let mut c = spawn(&mut w, capsule(), on_slope);
    let mut m = Movement::new(MovementSettings::default());
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    let rest = c.position();
    for _ in 0..256 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    let creep = (c.position() - rest).length();
    show("30 deg idle creep over 4 s", creep);
    assert!(c.is_grounded());
    assert!(creep < mm(2));
}

/// Moves a kinematic body to `pose` over the next step.
fn drive(w: &mut World, body: BodyHandle, pose: Transform3) {
    assert!(w.set_kinematic_target(body, pose));
}

#[test]
fn rides_a_moving_platform_and_keeps_its_velocity_when_jumping_off() {
    let mut w = world_with_floor();
    let start = v3(0, 500, 0);
    let platform = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(platform, &ColliderDesc::cuboid(v3(1500, 100, 1500)))
        .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 600, 0));
    let mut m = Movement::new(MovementSettings::default());
    assert!(c.is_grounded());
    let speed = Fixed::TWO;
    let mut t = Fixed::ZERO;
    for _ in 0..128 {
        t += DT;
        drive(
            &mut w,
            platform,
            Transform3::from_translation(start + Vec3::X * (speed * t)),
        );
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        assert!(c.is_grounded());
    }
    let pos = w.body(platform).unwrap().position();
    let lag = (c.position().x - pos.x).abs();
    show("platform after 2 s at 2 m/s: lag behind platform", lag);
    assert!(lag < mm(5));
    show("ground velocity x", c.ground().velocity.x);

    // Jump off: the platform's velocity comes along.
    let jump = MovementInput {
        jump: true,
        ..MovementInput::default()
    };
    let x0 = c.position().x;
    t += DT;
    drive(
        &mut w,
        platform,
        Transform3::from_translation(start + Vec3::X * (speed * t)),
    );
    let e = {
        w.step(DT);
        m.update(&mut c, &mut w, &jump, DT)
    };
    assert!(e.jumped && e.moved.left_ground);
    show("world velocity x after jump", c.world_velocity().x);
    assert!((c.world_velocity().x - speed).abs() < mm(50));
    for _ in 0..40 {
        t += DT;
        drive(
            &mut w,
            platform,
            Transform3::from_translation(start + Vec3::X * (speed * t)),
        );
        tick(&mut w, &mut c, &mut m, &jump);
    }
    let drift = c.position().x - x0;
    show("drift during 40 airborne ticks", drift);
    assert!(drift > mm(1100));
}

#[test]
fn rides_a_rotating_platform_without_drifting_outward() {
    let mut w = world_with_floor();
    let center = v3(0, 500, 0);
    let platform = w.create_body(&BodyDesc::kinematic().at(center));
    w.create_collider(platform, &ColliderDesc::cuboid(v3(3000, 100, 3000)))
        .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(1500, 600, 0));
    let mut m = Movement::new(MovementSettings::default());
    // A quarter turn every 128 ticks (2 s), counted in exact angle units.
    let per_tick = Angle::from_bits(Angle::QUARTER.to_bits() / 128);
    let mut angle = Angle::ZERO;
    let facing0 = c.facing();
    for _ in 0..256 {
        angle = angle + per_tick;
        drive(
            &mut w,
            platform,
            Transform3::new(center, Quat::from_axis_angle(Vec3::Y, angle)),
        );
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        assert!(c.is_grounded());
    }
    let r = (c.position() - center).xz().length();
    let turned = (c.facing() - facing0).to_degrees();
    println!(
        "rotating platform after half a turn: radius {:.4} (start 1.5), facing turned {:.2} deg, position ({:.3}, {:.3})",
        r,
        turned,
        c.position().x,
        c.position().z
    );
    assert!((r - mm(1500)).abs() < mm(10));
    assert!((turned.abs() - Fixed::from_int(180)).abs() < Fixed::TWO);
    assert!(c.position().x < -mm(1450));
}

#[test]
fn rides_an_elevator_and_jumps_off_it_with_its_speed() {
    let mut w = world_with_floor();
    let start = v3(0, 400, 0);
    let lift = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(lift, &ColliderDesc::cuboid(v3(1000, 100, 1000)))
        .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 500, 0));
    let mut m = Movement::new(MovementSettings::default());
    let speed = Fixed::TWO;
    let mut t = Fixed::ZERO;
    for _ in 0..128 {
        t += DT;
        drive(
            &mut w,
            lift,
            Transform3::from_translation(start + Vec3::Y * (speed * t)),
        );
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        assert!(c.is_grounded(), "on the lift");
    }
    let top = w.body(lift).unwrap().position().y + mm(100);
    let gap = c.position().y - top;
    show("elevator gap above deck after 2 s up at 2 m/s", gap);
    assert!(gap > Fixed::ZERO && gap < mm(25));

    let jump = MovementInput {
        jump: true,
        ..MovementInput::default()
    };
    t += DT;
    drive(
        &mut w,
        lift,
        Transform3::from_translation(start + Vec3::Y * (speed * t)),
    );
    w.step(DT);
    let e = m.update(&mut c, &mut w, &jump, DT);
    assert!(e.jumped);
    let vy = c.world_velocity().y;
    show("vertical speed jumping off the elevator", vy);
    assert!((vy - (m.settings().jump_speed + speed)).abs() < mm(200));

    // Going down, `AddUpwardVelocity` keeps the full jump.
    let mut w = world_with_floor();
    let start = v3(0, 4000, 0);
    let lift = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(lift, &ColliderDesc::cuboid(v3(1000, 100, 1000)))
        .unwrap();
    let desc = CharacterDesc::new(capsule(), v3(0, 4100, 0)).with_config(CharacterConfig {
        platform_leave: PlatformLeave::AddUpwardVelocity,
        ..CharacterConfig::default()
    });
    let mut c = Character::new(&mut w, &desc).unwrap();
    let mut m = Movement::new(MovementSettings::default());
    let mut t = Fixed::ZERO;
    for _ in 0..32 {
        t += DT;
        drive(
            &mut w,
            lift,
            Transform3::from_translation(start - Vec3::Y * (speed * t)),
        );
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        assert!(c.is_grounded(), "riding down");
    }
    w.step(DT);
    m.update(&mut c, &mut w, &jump, DT);
    show(
        "vertical speed jumping off a descending lift (upward-only rule)",
        c.world_velocity().y,
    );
    assert!(c.world_velocity().y > m.settings().jump_speed - mm(200));
}

fn dynamic_box(w: &mut World, center: Vec3, half: Vec3, mass: Fixed) -> BodyHandle {
    let b = w.create_body(&BodyDesc::dynamic().at(center));
    w.create_collider(b, &ColliderDesc::cuboid(half).with_mass(mass))
        .unwrap();
    b
}

#[test]
fn pushes_light_boxes_and_not_heavy_ones() {
    let mut results = Vec::new();
    for mass in [20, 50, 2000] {
        let mut w = world_with_floor();
        let crate_body = dynamic_box(
            &mut w,
            v3(0, 500, 2000),
            v3(500, 500, 500),
            Fixed::from_int(mass),
        );
        for _ in 0..30 {
            w.step(DT);
        }
        let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
        let mut m = Movement::new(MovementSettings::default());
        let z0 = w.body(crate_body).unwrap().position().z;
        let mut impulse = Fixed::ZERO;
        let mut touched = 0;
        for _ in 0..192 {
            tick(&mut w, &mut c, &mut m, &forward(1000));
            for h in c.hits() {
                if h.body == crate_body {
                    touched += 1;
                    impulse += h.impulse.length();
                }
            }
        }
        let moved = w.body(crate_body).unwrap().position().z - z0;
        println!(
            "push {mass} kg crate for 3 s: crate moved {:.3} m, character at z {:.3}, hits {touched}, impulse {:.1} N s",
            moved,
            c.position().z,
            impulse
        );
        assert!(touched > 0);
        results.push(moved);
    }
    assert!(results[0] > Fixed::from_int(4), "light crate keeps pace");
    assert!(results[1] > Fixed::ONE, "medium crate moves");
    assert!(results[2] < mm(50), "heavy crate does not move");
}

#[test]
fn is_pushed_by_a_moving_wall_and_by_a_heavy_sliding_box() {
    let mut w = world_with_floor();
    let start = v3(0, 1000, 3000);
    let wall = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(wall, &ColliderDesc::cuboid(v3(1500, 1000, 200)))
        .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
    let mut m = Movement::new(MovementSettings::default());
    let mut t = Fixed::ZERO;
    for _ in 0..192 {
        t += DT;
        drive(
            &mut w,
            wall,
            Transform3::from_translation(start - Vec3::Z * t),
        );
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    let wall_z = w.body(wall).unwrap().position().z - mm(200);
    let gap = wall_z - (c.position().z + mm(300));
    println!(
        "wall moving 1 m/s for 3 s: character z {:.3}, gap to wall {:.4}",
        c.position().z,
        gap
    );
    // The wall face reaches z = -0.2 after 3 s; the character's front stays a skin ahead of it.
    assert!(c.position().z < -mm(480));
    assert!(gap > -mm(5) && gap < mm(30));

    // A heavy box sliding on ice into the character shoves it.
    let mut w = World::new(WorldConfig::default());
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_collider(ground, &ColliderDesc::plane().with_friction(Fixed::ZERO))
        .unwrap();
    let heavy = w.create_body(
        &BodyDesc::dynamic()
            .at(v3(0, 500, 4000))
            .with_velocity(Vec3::Z * -Fixed::from_int(3), Vec3::ZERO)
            .with_locks(AxisLocks::ALL_ANGULAR),
    );
    w.create_collider(
        heavy,
        &ColliderDesc::cuboid(v3(500, 500, 500))
            .with_mass(Fixed::from_int(800))
            .with_friction(Fixed::ZERO),
    )
    .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
    let mut m = Movement::new(MovementSettings::default());
    for _ in 0..128 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    let box_z = w.body(heavy).unwrap().position().z;
    println!(
        "800 kg box sliding at 3 m/s: character z {:.3}, box z {:.3}",
        c.position().z,
        box_z
    );
    assert!(c.position().z < -mm(1000));
}

#[test]
fn stands_on_a_dynamic_body_and_presses_it_down() {
    let mut w = World::new(WorldConfig::default());
    // A floating raft: no gravity of its own, only vertical motion.
    let raft = w.create_body(
        &BodyDesc::dynamic()
            .at(v3(0, 2000, 0))
            .with_gravity_scale(Fixed::ZERO)
            .with_locks(
                AxisLocks::ALL_ANGULAR
                    .union(AxisLocks::LIN_X)
                    .union(AxisLocks::LIN_Z),
            ),
    );
    w.create_collider(
        raft,
        &ColliderDesc::cuboid(v3(1000, 100, 1000)).with_mass(Fixed::from_int(80)),
    )
    .unwrap();
    let mut c = spawn(&mut w, capsule(), v3(0, 2100, 0));
    let mut m = Movement::new(MovementSettings::default());
    assert_eq!(c.ground().body, raft);
    for _ in 0..32 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
        assert!(c.is_grounded());
    }
    let raft_y = w.body(raft).unwrap().position().y;
    let sink = mm(2000) - raft_y;
    let gap = c.position().y - (raft_y + mm(100));
    println!(
        "80 kg raft under an 80 kg character for 0.5 s: sank {sink:.3} m, character gap {gap:.4}"
    );
    // Weight 785 N on 80 kg: about 9.8 m/s², 1.2 m in half a second.
    assert!(sink > mm(900));
    assert!(gap.abs() < mm(25));
}

#[test]
fn crouches_and_cannot_stand_up_under_a_low_ceiling() {
    let mut w = world_with_floor();
    // Ceiling underside at 1.4 m between z = 2 and z = 6.
    add_box(
        &mut w,
        v3(0, 1600, 4000),
        v3(1500, 200, 2000),
        Quat::IDENTITY,
    );
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
    let mut m = Movement::new(MovementSettings {
        crouch_shape: Some(CharacterShape::capsule(mm(300), mm(1000))),
        ..MovementSettings::default()
    });
    let crouch_walk = MovementInput {
        crouch: true,
        ..forward(1000)
    };
    let e = {
        w.step(DT);
        m.update(&mut c, &mut w, &crouch_walk, DT)
    };
    assert!(e.crouched && m.is_crouching());
    while c.position().z < mm(4000) {
        tick(&mut w, &mut c, &mut m, &crouch_walk);
    }
    // Under the ceiling: letting go of crouch is refused.
    w.step(DT);
    let e = m.update(&mut c, &mut w, &MovementInput::default(), DT);
    assert!(e.stand_blocked && m.is_crouching());
    assert!(!c.fits(&w, capsule(), renew_character::ShapeAnchor::Feet));
    // Walking out from under it, it stands as soon as there is room.
    let mut stood_at = None;
    for _ in 0..128 {
        w.step(DT);
        let e = m.update(&mut c, &mut w, &forward(1000), DT);
        if e.stood_up {
            stood_at = Some(c.position().z);
            break;
        }
    }
    let z = stood_at.unwrap();
    show("stood up at z (ceiling ends at 6.0, radius 0.3)", z);
    assert!(z > mm(6300) && z < mm(6600));
    assert_eq!(c.shape(), capsule());
}

#[test]
fn does_not_tunnel_at_high_speed() {
    let mut w = world_with_floor();
    add_box(
        &mut w,
        v3(0, 1000, 5000),
        v3(2000, 1000, 25),
        Quat::IDENTITY,
    );
    let mut c = spawn(&mut w, capsule(), v3(0, 0, 0));
    for _ in 0..8 {
        w.step(DT);
        c.move_and_slide(&mut w, Vec3::Z * Fixed::from_int(300), DT);
    }
    show("300 m/s at a 5 cm wall: stopped at z", c.position().z);
    assert!(c.position().z < mm(4700));
    assert!(c.position().z > mm(4600));

    // Falling at 300 m/s onto the floor from 100 m.
    let mut c = spawn(&mut w, capsule(), v3(0, 100_000, -5000));
    let mut landed = false;
    for _ in 0..32 {
        w.step(DT);
        let r = c.move_and_slide(&mut w, -Vec3::Y * Fixed::from_int(300), DT);
        landed |= r.landed;
    }
    show("falling at 300 m/s: feet at y", c.position().y);
    assert!(landed && c.is_grounded());
    assert!(c.position().y >= Fixed::ZERO && c.position().y < mm(25));
}

#[test]
fn collision_mask_selects_what_blocks() {
    for (mask, blocked) in [(u32::MAX, true), (!0b100, false)] {
        let mut w = world_with_floor();
        let gate = w.create_body(&BodyDesc::fixed().at(v3(0, 1000, 3000)));
        w.create_collider(
            gate,
            &ColliderDesc::cuboid(v3(2000, 1000, 100)).with_filter(Filter::new(0b100, u32::MAX)),
        )
        .unwrap();
        let desc = CharacterDesc::new(capsule(), Vec3::ZERO).with_config(CharacterConfig {
            collision_mask: mask,
            ..CharacterConfig::default()
        });
        let mut c = Character::new(&mut w, &desc).unwrap();
        let mut m = Movement::new(MovementSettings::default());
        for _ in 0..128 {
            tick(&mut w, &mut c, &mut m, &forward(1000));
        }
        assert_eq!(c.position().z < mm(3000), blocked, "mask {mask:#x}");
    }
}

#[test]
fn slides_off_a_ledge_it_hangs_too_far_over() {
    for (past, falls) in [(80, false), (240, true)] {
        let mut w = world_with_floor();
        // A 2 m high block whose edge is at z = 0.
        add_box(
            &mut w,
            v3(0, 1000, -2000),
            v3(2000, 1000, 2000),
            Quat::IDENTITY,
        );
        let mut c = spawn(&mut w, capsule(), v3(0, 2000, past));
        let mut m = Movement::new(MovementSettings::default());
        for _ in 0..96 {
            tick(&mut w, &mut c, &mut m, &MovementInput::default());
        }
        println!(
            "axis {past} mm past a 2 m ledge: feet y {:.3}, z {:.3}, state {:?}",
            c.position().y,
            c.position().z,
            c.ground().state
        );
        assert_eq!(c.position().y < Fixed::ONE, falls);
    }
}

#[test]
fn coyote_time_and_jump_buffering() {
    // Walk off a 1 m block, press jump `late` ticks after leaving it.
    for (late, jumps) in [(3, true), (10, false)] {
        let mut w = world_with_floor();
        add_box(
            &mut w,
            v3(0, 500, -2000),
            v3(2000, 500, 2000),
            Quat::IDENTITY,
        );
        let mut c = spawn(&mut w, capsule(), v3(0, 1000, -1000));
        let mut m = Movement::new(MovementSettings::default());
        let mut since_left = None;
        let mut jumped = false;
        for _ in 0..64 {
            let press = since_left == Some(late);
            let input = MovementInput {
                jump: press,
                ..forward(1000)
            };
            w.step(DT);
            let e = m.update(&mut c, &mut w, &input, DT);
            jumped |= e.jumped;
            if e.moved.left_ground && since_left.is_none() {
                since_left = Some(0);
            } else if let Some(n) = since_left.as_mut() {
                *n += 1;
            }
        }
        assert_eq!(jumped, jumps, "pressed {late} ticks after leaving");
    }

    // Press jump a few ticks before landing: it fires on landing.
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), v3(0, 1500, 0));
    let mut m = Movement::new(MovementSettings::default());
    let mut pressed_at = None;
    let mut jumped_at = None;
    for i in 0..128 {
        let press = pressed_at.is_none() && c.position().y < mm(250);
        if press {
            assert!(!c.is_grounded(), "pressed in the air");
            pressed_at = Some(i);
        }
        let input = MovementInput {
            jump: press,
            ..MovementInput::default()
        };
        w.step(DT);
        let e = m.update(&mut c, &mut w, &input, DT);
        if e.jumped {
            jumped_at = Some(i);
            break;
        }
    }
    let (p, j) = (pressed_at.unwrap(), jumped_at.unwrap());
    println!("buffered jump: pressed at tick {p} in the air, jumped at tick {j}");
    assert!(j > p && j - p <= 6);
}

#[test]
fn jump_height_depends_on_how_long_jump_is_held() {
    let mut heights = Vec::new();
    for hold in [1, 64] {
        let mut w = world_with_floor();
        let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
        let mut m = Movement::new(MovementSettings::default());
        let mut top = Fixed::ZERO;
        for i in 0..96 {
            let input = MovementInput {
                jump: i < hold,
                ..MovementInput::default()
            };
            tick(&mut w, &mut c, &mut m, &input);
            top = top.max(c.position().y);
        }
        heights.push(top);
    }
    println!(
        "jump apex: tap {:.3} m, held {:.3} m",
        heights[0], heights[1]
    );
    // 5.5 m/s under 9.81 m/s² peaks at 1.54 m; the tap halves the speed: a quarter.
    assert!((heights[1] - mm(1540)).abs() < mm(60));
    assert!(heights[0] < heights[1] / Fixed::TWO);
}

#[test]
fn air_jumps_are_counted() {
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings {
        air_jumps: 1,
        ..MovementSettings::default()
    });
    let mut air = 0;
    let mut ground = 0;
    for i in 0..64 {
        // Press on ticks 0, 20 and 30 (release in between).
        let input = MovementInput {
            jump: matches!(i, 0 | 1 | 20 | 21 | 30 | 31),
            ..MovementInput::default()
        };
        w.step(DT);
        let e = m.update(&mut c, &mut w, &input, DT);
        ground += i32::from(e.jumped);
        air += i32::from(e.air_jumped);
    }
    assert_eq!((ground, air), (1, 1));
}

#[test]
fn reports_wall_hits_with_body_and_kind() {
    let mut w = world_with_floor();
    let wall = add_box(
        &mut w,
        v3(0, 1500, 2000),
        v3(2000, 1500, 100),
        Quat::IDENTITY,
    );
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings::default());
    let mut found = None;
    for _ in 0..64 {
        tick(&mut w, &mut c, &mut m, &forward(1000));
        if let Some(h) = c.hits().iter().find(|h| h.body == wall) {
            found = Some(*h);
            break;
        }
    }
    let h = found.unwrap();
    assert_eq!(h.kind, HitKind::Wall);
    assert!(h.normal.z < -mm(990));
    assert!(h.speed > Fixed::ONE);
    // The velocity into the wall is gone.
    assert!(c.velocity().z.abs() < mm(10));
}

#[test]
fn slides_along_a_wall_at_an_angle() {
    let mut w = world_with_floor();
    add_box(
        &mut w,
        v3(0, 1500, 2000),
        v3(20_000, 1500, 100),
        Quat::IDENTITY,
    );
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut m = Movement::new(MovementSettings::default());
    let diagonal = MovementInput {
        direction: Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ONE),
        ..MovementInput::default()
    };
    for _ in 0..128 {
        tick(&mut w, &mut c, &mut m, &diagonal);
    }
    println!(
        "diagonal into a wall for 2 s: x {:.3} z {:.3}",
        c.position().x,
        c.position().z
    );
    assert!(c.position().z < mm(1600) && c.position().z > mm(1550));
    assert!(c.position().x > mm(3000));
}

/// A scene with stairs, a moving platform and a pushable crate, driven by a fixed input
/// script. Returns the per-tick digests of character, movement and world.
fn scripted_run() -> Vec<(u64, u64, u64)> {
    let mut w = world_with_floor();
    build_stairs(&mut w);
    let start = v3(3000, 300, 0);
    let platform = w.create_body(&BodyDesc::kinematic().at(start));
    w.create_collider(platform, &ColliderDesc::cuboid(v3(1000, 100, 1000)))
        .unwrap();
    dynamic_box(
        &mut w,
        v3(-2000, 500, 1000),
        v3(400, 400, 400),
        Fixed::from_int(40),
    );
    let mut c = spawn(&mut w, capsule(), v3(0, 0, -2000));
    let mut m = Movement::new(MovementSettings {
        air_jumps: 1,
        crouch_shape: Some(CharacterShape::capsule(mm(300), mm(1100))),
        ..MovementSettings::default()
    });
    let mut out = Vec::new();
    let mut t = Fixed::ZERO;
    for i in 0..400u32 {
        t += DT;
        let x = Angle::from_bits(i.wrapping_mul(1 << 25)).sin();
        drive(
            &mut w,
            platform,
            Transform3::from_translation(start + Vec3::X * x),
        );
        let phase = i / 50;
        let dir = match phase % 4 {
            0 => Vec3::Z,
            1 => Vec3::new(-Fixed::ONE, Fixed::ZERO, Fixed::ONE),
            2 => -Vec3::X,
            _ => Vec3::new(Fixed::ONE, Fixed::ZERO, -Fixed::HALF),
        };
        let input = MovementInput {
            direction: dir,
            jump: i % 37 < 3,
            crouch: (i / 23) % 5 == 0,
            facing: None,
        };
        tick(&mut w, &mut c, &mut m, &input);
        out.push((c.digest(), m.digest(), w.digest()));
    }
    out
}

#[test]
fn identical_runs_give_identical_digests() {
    let a = scripted_run();
    let b = scripted_run();
    assert_eq!(a.len(), 400);
    assert_eq!(a, b);
    // The state actually changes along the run.
    assert_ne!(a[10].0, a[300].0);
}

#[test]
fn shape_change_errors() {
    let mut w = world_with_floor();
    let mut c = spawn(&mut w, capsule(), Vec3::ZERO);
    let bad = CharacterShape::capsule(mm(300), mm(400));
    assert_eq!(
        c.try_set_shape(&mut w, bad, renew_character::ShapeAnchor::Feet),
        Err(renew_character::CharacterError::InvalidShape)
    );
    // Growing into a box above is refused; the character is unchanged.
    add_box(&mut w, v3(0, 2500, 0), v3(1000, 100, 1000), Quat::IDENTITY);
    let tall = CharacterShape::capsule(mm(300), mm(2600));
    assert_eq!(
        c.try_set_shape(&mut w, tall, renew_character::ShapeAnchor::Feet),
        Err(renew_character::CharacterError::Blocked)
    );
    assert_eq!(c.shape(), capsule());
    let proxy = c.proxy_collider().unwrap();
    let short = CharacterShape::capsule(mm(300), mm(1200));
    c.try_set_shape(&mut w, short, renew_character::ShapeAnchor::Feet)
        .unwrap();
    assert_ne!(c.proxy_collider(), Some(proxy));
    assert!(w.collider(proxy).is_none());
}

#[test]
fn walks_with_a_sideways_up_direction() {
    // Gravity along -X and a floor facing +X: the same scene turned on its side.
    let mut w = World::new(WorldConfig::default());
    w.set_gravity(Vec3::new(
        -Fixed::from_milli(9810),
        Fixed::ZERO,
        Fixed::ZERO,
    ));
    let turn = Quat::from_axis_angle(Vec3::Z, -Angle::QUARTER);
    let floor = w.create_body(&BodyDesc::fixed().rotated(turn));
    w.create_collider(floor, &ColliderDesc::plane()).unwrap();
    // A 0.2 m step, sideways.
    add_box(
        &mut w,
        v3(100, 0, 3000),
        v3(100, 1500, 1000),
        Quat::IDENTITY,
    );
    let desc = CharacterDesc::new(capsule(), v3(500, 0, 0)).with_up(Vec3::X);
    let mut c = Character::new(&mut w, &desc).unwrap();
    let mut m = Movement::new(MovementSettings::default());
    for _ in 0..40 {
        tick(&mut w, &mut c, &mut m, &MovementInput::default());
    }
    assert!(c.is_grounded(), "fell onto the sideways floor");
    show("sideways: feet height above the floor", c.position().x);
    assert!((c.position().x - mm(10)).abs() < mm(3));
    let mut highest = Fixed::ZERO;
    let mut airborne = 0;
    for _ in 0..64 {
        tick(&mut w, &mut c, &mut m, &forward(1000));
        highest = highest.max(c.position().x);
        airborne += i32::from(!c.is_grounded());
    }
    println!(
        "sideways after 1 s: z {:.3}, highest {:.3}, airborne ticks {airborne}",
        c.position().z,
        highest
    );
    // Up the 0.2 m step and down its far side.
    assert!(c.position().z > mm(4500));
    assert!((highest - mm(210)).abs() < mm(5));
    assert!(c.is_grounded() && airborne == 0);
}

#[test]
fn a_character_can_stand_on_another() {
    let mut w = world_with_floor();
    let mut below = spawn(&mut w, capsule(), Vec3::ZERO);
    let mut above = spawn(&mut w, capsule(), v3(0, 2500, 0));
    let mut mb = Movement::new(MovementSettings::default());
    let mut ma = Movement::new(MovementSettings::default());
    for _ in 0..64 {
        w.step(DT);
        mb.update(&mut below, &mut w, &MovementInput::default(), DT);
        ma.update(&mut above, &mut w, &MovementInput::default(), DT);
    }
    show("stacked: upper feet height", above.position().y);
    assert!(above.is_grounded());
    assert_eq!(Some(above.ground().body), below.proxy_body());
    // The lower one walks; the upper one rides along.
    for _ in 0..64 {
        w.step(DT);
        mb.update(&mut below, &mut w, &forward(500), DT);
        ma.update(&mut above, &mut w, &MovementInput::default(), DT);
    }
    let offset = (above.position() - below.position()).xz().length();
    println!(
        "stacked after 1 s walking: lower z {:.3}, upper z {:.3}",
        below.position().z,
        above.position().z
    );
    assert!(below.position().z > Fixed::TWO);
    // The proxy reaches each new pose during the next world step: one tick behind
    // (2.5 m/s / 64 = 39 mm), not drifting.
    assert!(offset < mm(45));
}
