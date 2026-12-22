//! Regression tests for defects found in review: waking through kinematic
//! joints, teleporting static and kinematic bodies, continuous collision in
//! the middle of a rotation, and mass integrals of large shapes.

#![allow(
    clippy::expect_used,
    clippy::field_reassign_with_default,
    reason = "test scenes: a failed setup is a failed test, and configs read best as edits of the default"
)]

use renew_fixed::{Angle, Fixed, Vec2};
use renew_rigid2d::{
    BodyDesc, BodyHandle, JointDesc, JointKind, Polygon, Rigid2dError, ShapeDesc, World,
    WorldConfig,
};

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn steps(world: &mut World, n: usize) {
    for _ in 0..n {
        world.step(dt());
    }
}

fn awake(world: &World, b: BodyHandle) -> bool {
    world.body(b).expect("live").is_awake()
}

fn pos(world: &World, b: BodyHandle) -> Vec2 {
    world.body(b).expect("live").position()
}

#[test]
fn a_sleeping_pendulum_wakes_when_its_kinematic_anchor_moves() {
    let mut world = World::new(WorldConfig::default());
    let k = world.create_body(&BodyDesc::kinematic().at(Vec2::from_ints(0, 10)));
    world
        .create_shape(
            k,
            &ShapeDesc::rect(Fixed::from_ratio(1, 10), Fixed::from_ratio(1, 10)),
        )
        .expect("anchor");
    let bob = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 8)));
    world
        .create_shape(
            bob,
            &ShapeDesc::rect(Fixed::from_ratio(1, 4), Fixed::from_ratio(1, 4)),
        )
        .expect("bob");
    world
        .create_joint(&JointDesc::new(
            k,
            bob,
            JointKind::distance(Fixed::from_int(2)),
        ))
        .expect("joint");
    steps(&mut world, 120);
    assert!(!awake(&world, bob) && !awake(&world, k), "both rest first");
    world.set_linear_velocity(k, Vec2::from_ints(5, 0));
    steps(&mut world, 60);
    assert!(awake(&world, bob), "the bob stayed asleep");
    let length = (pos(&world, bob) - pos(&world, k)).length();
    assert!(
        (length - Fixed::from_int(2)).abs() < Fixed::from_ratio(5, 100),
        "the 2 m joint measures {length}"
    );
}

fn box_on(world: &mut World, support: BodyHandle) -> BodyHandle {
    let _ = support;
    let b = world
        .create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::ZERO, Fixed::from_ratio(6, 10))));
    world
        .create_shape(
            b,
            &ShapeDesc::rect(Fixed::from_ratio(1, 2), Fixed::from_ratio(1, 2)),
        )
        .expect("box");
    b
}

#[test]
fn teleporting_a_platform_drops_what_slept_on_it() {
    for kinematic in [true, false] {
        let mut world = World::new(WorldConfig::default());
        let desc = if kinematic {
            BodyDesc::kinematic()
        } else {
            BodyDesc::fixed()
        };
        let platform = world.create_body(&desc.at(Vec2::new(Fixed::ZERO, Fixed::ZERO)));
        world
            .create_shape(
                platform,
                &ShapeDesc::rect(Fixed::from_int(2), Fixed::from_ratio(1, 10)),
            )
            .expect("platform");
        let b = box_on(&mut world, platform);
        steps(&mut world, 120);
        assert!(!awake(&world, b), "the box rests first");
        world.set_transform(platform, Vec2::from_ints(0, -5), Angle::ZERO);
        steps(&mut world, 60);
        let y = pos(&world, b).y;
        assert!(
            y < Fixed::ZERO,
            "kinematic {kinematic}: the box floats at {y}"
        );
    }
}

#[test]
fn teleporting_a_static_or_kinematic_body_into_a_sleeper_wakes_it() {
    for kinematic in [true, false] {
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_shape(
                ground,
                &ShapeDesc::polygon(Polygon::new_offset_box(
                    Fixed::from_int(20),
                    Fixed::HALF,
                    Vec2::new(Fixed::ZERO, -Fixed::HALF),
                    Angle::ZERO,
                )),
            )
            .expect("ground");
        let b = world.create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::ZERO, Fixed::HALF)));
        world
            .create_shape(b, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF))
            .expect("box");
        let desc = if kinematic {
            BodyDesc::kinematic()
        } else {
            BodyDesc::fixed()
        };
        let wall = world.create_body(&desc.at(Vec2::from_ints(5, 1)));
        world
            .create_shape(wall, &ShapeDesc::rect(Fixed::HALF, Fixed::ONE))
            .expect("wall");
        steps(&mut world, 120);
        assert!(!awake(&world, b), "the box rests first");
        // Overlap the box by 0.6 m.
        world.set_transform(
            wall,
            Vec2::new(Fixed::from_ratio(4, 10), Fixed::ONE),
            Angle::ZERO,
        );
        steps(&mut world, 60);
        let x = pos(&world, b).x;
        assert!(
            x < -Fixed::from_ratio(5, 10),
            "kinematic {kinematic}: the box is still at {x}"
        );
    }
}

#[test]
fn continuous_collision_catches_a_post_in_the_middle_of_a_fast_turn() {
    let mut config = WorldConfig::default();
    config.gravity = Vec2::ZERO;
    let mut world = World::new(config);
    let hub = world.create_body(&BodyDesc::fixed());
    let post = world
        .create_body(&BodyDesc::fixed().at(Vec2::new(Fixed::from_ratio(93, 100), Fixed::ZERO)));
    world
        .create_shape(
            post,
            &ShapeDesc::rect(Fixed::from_ratio(5, 100), Fixed::from_ratio(5, 100)),
        )
        .expect("post");
    let start = Angle::from_radians(-Fixed::from_ratio(833, 1000));
    let rod = world.create_body(
        &BodyDesc::dynamic()
            .rotated(start)
            .with_velocity(Vec2::ZERO, Fixed::from_int(100)),
    );
    world
        .create_shape(rod, &ShapeDesc::rect(Fixed::ONE, Fixed::from_ratio(1, 100)))
        .expect("rod");
    world
        .create_joint(&JointDesc::new(hub, rod, JointKind::revolute()))
        .expect("pin");
    world.step(dt());
    let angle = world.body(rod).expect("live").angle().to_radians();
    assert!(
        angle < Fixed::ZERO,
        "the rod swept through the post to {angle} rad; continuous hits {}",
        world.counters().continuous_hits
    );
}

#[test]
fn huge_shapes_do_not_overflow_mass_integrals() {
    let mut world = World::new(WorldConfig::default());
    // A static planet: accepted, and no mass is integrated for it.
    let planet = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(planet, &ShapeDesc::circle(Fixed::from_int(36_000)))
        .expect("a static circle of 36 km is accepted");
    world
        .create_shape(planet, &ShapeDesc::circle(Fixed::from_int(500_000)))
        .expect("a static circle of 500 km is accepted");
    // A dynamic one whose mass or inertia would not fit is refused.
    let moon = world.create_body(&BodyDesc::dynamic());
    assert_eq!(
        world.create_shape(moon, &ShapeDesc::circle(Fixed::from_int(50_000))),
        Err(Rigid2dError::InvalidShape)
    );
    assert_eq!(world.body(moon).expect("live").shapes().len(), 0);
    // A large but representable one keeps a positive inertia.
    world
        .create_shape(moon, &ShapeDesc::circle(Fixed::from_int(100)))
        .expect("a 100 m disc fits");
    assert!(world.body(moon).expect("live").rotational_inertia() > Fixed::ZERO);
    steps(&mut world, 2);
}

#[test]
fn a_pinned_rod_spinning_near_the_speed_cap_hits_a_post_in_its_tip_circle() {
    let mut config = WorldConfig::default();
    config.gravity = Vec2::ZERO;
    let mut world = World::new(config);
    let hub = world.create_body(&BodyDesc::fixed());
    let post = world
        .create_body(&BodyDesc::fixed().at(Vec2::new(Fixed::from_ratio(95, 100), Fixed::ZERO)));
    world
        .create_shape(
            post,
            &ShapeDesc::rect(Fixed::from_ratio(3, 100), Fixed::from_ratio(3, 100)),
        )
        .expect("post");
    let rod = world.create_body(
        &BodyDesc::dynamic()
            .rotated(Angle::from_radians(-Fixed::from_ratio(3, 2)))
            .with_velocity(Vec2::ZERO, Fixed::from_int(180)),
    );
    world
        .create_shape(rod, &ShapeDesc::rect(Fixed::ONE, Fixed::from_ratio(1, 100)))
        .expect("rod");
    world
        .create_joint(&JointDesc::new(hub, rod, JointKind::revolute()))
        .expect("pin");
    world.step(dt());
    let angle = world.body(rod).expect("live").angle().to_radians();
    assert!(
        angle < Fixed::ZERO,
        "the rod passed through the post to {angle} rad"
    );
}

#[test]
fn strong_motors_do_not_push_through_limits() {
    for (speed, torque) in [(50, 10_000), (500, 1_000_000)] {
        let mut world = World::new(WorldConfig::default());
        let hub = world.create_body(&BodyDesc::fixed());
        // A 1 m by 0.2 m arm at 2 kg/m²: 0.4 kg, pinned at its left end.
        let arm = world.create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::HALF, Fixed::ZERO)));
        world
            .create_shape(
                arm,
                &ShapeDesc::rect(Fixed::HALF, Fixed::from_ratio(1, 10)).with_density(Fixed::TWO),
            )
            .expect("arm");
        let kind = JointKind::revolute()
            .with_limit(Some(renew_rigid2d::Limit::symmetric(Fixed::from_ratio(
                1, 4,
            ))))
            .with_motor(Some(renew_rigid2d::Motor::new(
                Fixed::from_int(speed),
                Fixed::from_int(torque),
            )));
        let joint = world
            .create_joint(&JointDesc::new(hub, arm, kind).at_world(&world, Vec2::ZERO))
            .expect("joint");
        steps(&mut world, 120);
        let angle = world.joint_angle(joint).expect("live");
        assert!(
            angle < Fixed::from_ratio(3, 10),
            "motor {speed} rad/s drove the arm to {angle} rad"
        );
        let gap = (world.body(arm).expect("live").position() - Vec2::new(Fixed::HALF, Fixed::ZERO))
            .length();
        assert!(
            gap < Fixed::from_ratio(15, 100),
            "the pin gave way by {gap}"
        );
    }
    let mut world = World::new(WorldConfig::default());
    let base = world.create_body(&BodyDesc::fixed());
    let slider = world.create_body(&BodyDesc::dynamic());
    world
        .create_shape(
            slider,
            &ShapeDesc::rect(Fixed::from_ratio(1, 5), Fixed::from_ratio(1, 5)),
        )
        .expect("slider");
    let kind = JointKind::prismatic(Vec2::X)
        .with_limit(Some(renew_rigid2d::Limit::new(Fixed::ZERO, Fixed::ONE)))
        .with_motor(Some(renew_rigid2d::Motor::new(
            Fixed::from_int(10),
            Fixed::from_int(1_000_000),
        )));
    let joint = world
        .create_joint(&JointDesc::new(base, slider, kind))
        .expect("joint");
    steps(&mut world, 120);
    let travel = world.joint_translation(joint).expect("live");
    assert!(
        travel < Fixed::from_ratio(105, 100),
        "the slider went to {travel} m"
    );
}

#[test]
fn speed_caps_hold_against_motors() {
    let mut world = World::new(WorldConfig::default());
    let hub = world.create_body(&BodyDesc::fixed());
    let wheel = world.create_body(&BodyDesc::dynamic());
    world
        .create_shape(wheel, &ShapeDesc::circle(Fixed::from_ratio(3, 10)))
        .expect("wheel");
    let kind = JointKind::revolute().with_motor(Some(renew_rigid2d::Motor::new(
        Fixed::from_int(1000),
        Fixed::from_int(100_000),
    )));
    world
        .create_joint(&JointDesc::new(hub, wheel, kind))
        .expect("joint");
    steps(&mut world, 30);
    // An eighth of a turn per substep at 4 substeps of a 60 Hz step.
    let cap = Fixed::PI / Fixed::from_int(4) * Fixed::from_int(240);
    let w = world.body(wheel).expect("live").angular_velocity();
    assert!(
        w <= cap + Fixed::ONE,
        "the wheel spins at {w} rad/s against a cap of {cap}"
    );
}

#[test]
fn positions_and_masses_beyond_range_are_refused_or_bounded() {
    let mut world = World::new(WorldConfig::default());
    let far = world.create_body(
        &BodyDesc::dynamic().at(Vec2::new(Fixed::from_int(2_000_000_000), Fixed::ZERO)),
    );
    assert_eq!(pos(&world, far).x, renew_rigid2d::MAX_POSITION);
    world
        .create_shape(far, &ShapeDesc::circle(Fixed::ONE))
        .expect("ball");
    steps(&mut world, 2);
    assert!(pos(&world, far).x <= renew_rigid2d::MAX_POSITION);
    world.set_transform(
        far,
        Vec2::new(-Fixed::from_int(2_000_000_000), Fixed::ZERO),
        Angle::ZERO,
    );
    assert_eq!(pos(&world, far).x, -renew_rigid2d::MAX_POSITION);
    // A 400 m dynamic box at density 1 has an inertia beyond 2^31 kg·m².
    let big = world.create_body(&BodyDesc::dynamic());
    assert_eq!(
        world.create_shape(
            big,
            &ShapeDesc::rect(Fixed::from_int(200), Fixed::from_int(200))
        ),
        Err(Rigid2dError::InvalidShape)
    );
    // As a static body it is fine, and it cannot be made dynamic.
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(
            ground,
            &ShapeDesc::rect(Fixed::from_int(200), Fixed::from_int(200)),
        )
        .expect("static box");
    assert!(!world.set_body_kind(ground, renew_rigid2d::BodyKind::Dynamic));
    assert_eq!(
        world.body(ground).expect("live").kind(),
        renew_rigid2d::BodyKind::Static
    );
}

#[test]
fn zero_area_polygons_are_refused() {
    let mut world = World::new(WorldConfig::default());
    let b = world.create_body(&BodyDesc::dynamic());
    for (w, h) in [(Fixed::ZERO, Fixed::HALF), (Fixed::ZERO, Fixed::ZERO)] {
        assert_eq!(
            world.create_shape(b, &ShapeDesc::polygon(Polygon::new_box(w, h))),
            Err(Rigid2dError::InvalidShape)
        );
    }
    // Rounded, a zero-area core is a capsule-like shape and is fine.
    world
        .create_shape(
            b,
            &ShapeDesc::polygon(Polygon::new_rounded_box(
                Fixed::ZERO,
                Fixed::HALF,
                Fixed::from_ratio(1, 10),
            )),
        )
        .expect("rounded");
}

#[test]
fn a_body_created_asleep_stays_asleep_while_it_is_built() {
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(ground, &ShapeDesc::rect(Fixed::from_int(10), Fixed::HALF))
        .expect("ground");
    let mut desc = BodyDesc::dynamic().at(Vec2::ONE);
    desc.awake = false;
    let b = world.create_body(&desc);
    world
        .create_shape(b, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF))
        .expect("box");
    assert!(!awake(&world, b));
    steps(&mut world, 10);
    assert!(!awake(&world, b), "a pre-settled body woke by itself");
    world.apply_linear_impulse_to_center(b, Vec2::from_ints(0, 1), true);
    assert!(awake(&world, b));
}

#[test]
fn kinematic_bodies_honour_allow_sleep() {
    let mut world = World::new(WorldConfig::default());
    let k = world.create_body(&BodyDesc::kinematic().with_sleep(false));
    world
        .create_shape(k, &ShapeDesc::rect(Fixed::ONE, Fixed::ONE))
        .expect("platform");
    steps(&mut world, 120);
    assert!(
        awake(&world, k),
        "a kinematic body that may not sleep fell asleep"
    );
}
