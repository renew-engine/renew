//! Features exercised through the public API: determinism, continuous
//! collision, joints, events, sensors, one-way platforms, chains, hooks,
//! kinematic bodies and sleep.

#![allow(
    clippy::expect_used,
    clippy::field_reassign_with_default,
    clippy::many_single_char_names,
    clippy::cast_lossless,
    reason = "test scenes: a failed setup is a failed test, and configs read best as edits of the default"
)]

use renew_fixed::{Angle, Fixed, Vec2};
use renew_rigid2d::{
    BodyDesc, BodyHandle, ChainDesc, ContactHooks, Filter, JointDesc, JointKind, Polygon,
    PreSolveContact, ShapeDesc, ShapeHandle, World, WorldConfig,
};

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn floor(world: &mut World) -> ShapeHandle {
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(
            g,
            &ShapeDesc::polygon(Polygon::new_offset_box(
                Fixed::from_int(50),
                Fixed::HALF,
                Vec2::new(Fixed::ZERO, -Fixed::HALF),
                Angle::ZERO,
            )),
        )
        .expect("floor")
}

fn dynamic_box(world: &mut World, at: Vec2, half: Fixed) -> BodyHandle {
    let b = world.create_body(&BodyDesc::dynamic().at(at));
    world
        .create_shape(b, &ShapeDesc::rect(half, half))
        .expect("box");
    b
}

fn y_of(world: &World, b: BodyHandle) -> Fixed {
    world.body(b).expect("live").position().y
}

fn scene() -> World {
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    for i in 0..6 {
        dynamic_box(
            &mut world,
            Vec2::new(Fixed::from_ratio(i, 5), Fixed::from_int(1 + i)),
            Fixed::from_ratio(2, 5),
        );
    }
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(-8, 2))
            .with_velocity(Vec2::from_ints(9, 3), Fixed::ONE),
    );
    world
        .create_shape(
            ball,
            &ShapeDesc::circle(Fixed::HALF).with_restitution(Fixed::HALF),
        )
        .expect("ball");
    world
}

#[test]
fn same_inputs_give_the_same_digests_and_a_clone_replays() {
    let mut a = scene();
    let mut b = scene();
    for _ in 0..120 {
        a.step(dt());
        b.step(dt());
        assert_eq!(a.digest(), b.digest());
    }
    let mut c = a.clone();
    for _ in 0..120 {
        a.step(dt());
        c.step(dt());
    }
    assert_eq!(a.digest(), c.digest());
    // Negative control: one raw unit of difference shows.
    let mut d = scene();
    let first = d.bodies().nth(1).map(|(h, _)| h).expect("a box");
    let p = d.body(first).expect("live").position();
    d.set_transform(
        first,
        p + Vec2::new(Fixed::EPSILON, Fixed::ZERO),
        Angle::ZERO,
    );
    assert_ne!(d.digest(), scene().digest());
}

#[test]
fn fast_bodies_do_not_tunnel_through_a_thin_wall() {
    for bullet in [false, true] {
        let mut config = WorldConfig::default();
        config.gravity = Vec2::ZERO;
        let mut world = World::new(config);
        let wall = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(5, 0)));
        world
            .create_shape(
                wall,
                &ShapeDesc::rect(Fixed::from_ratio(1, 100), Fixed::ONE),
            )
            .expect("wall");
        let mut desc = BodyDesc::dynamic().with_velocity(Vec2::from_ints(300, 0), Fixed::ZERO);
        if bullet {
            desc = desc.as_bullet();
        }
        let b = world.create_body(&desc);
        world
            .create_shape(b, &ShapeDesc::circle(Fixed::from_ratio(1, 20)))
            .expect("projectile");
        for _ in 0..30 {
            world.step(dt());
            let x = world.body(b).expect("live").position().x;
            assert!(x < Fixed::from_ratio(499, 100), "passed the wall: x = {x}");
        }
    }
}

#[test]
fn a_bullet_stops_at_a_moving_dynamic_plank() {
    let mut config = WorldConfig::default();
    config.gravity = Vec2::ZERO;
    let mut world = World::new(config);
    let plank = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(6, 0)));
    world
        .create_shape(
            plank,
            &ShapeDesc::rect(Fixed::from_ratio(2, 100), Fixed::ONE),
        )
        .expect("plank");
    let bullet = world.create_body(
        &BodyDesc::dynamic()
            .as_bullet()
            .with_velocity(Vec2::from_ints(250, 0), Fixed::ZERO),
    );
    world
        .create_shape(bullet, &ShapeDesc::circle(Fixed::from_ratio(2, 100)))
        .expect("bullet");
    // The bullet is stopped at the plank in the step it arrives, and pushes
    // it in the next.
    for _ in 0..3 {
        world.step(dt());
    }
    let bx = world.body(bullet).expect("live").position().x;
    let px = world.body(plank).expect("live").position().x;
    assert!(bx < px, "bullet at {bx} went past the plank at {px}");
    assert!(world.body(plank).expect("live").linear_velocity().x > Fixed::ZERO);
}

#[test]
fn a_pendulum_keeps_its_pivot() {
    let mut world = World::new(WorldConfig::default());
    let pivot = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 10)));
    let bob = dynamic_box(&mut world, Vec2::from_ints(3, 10), Fixed::from_ratio(1, 4));
    let joint = world
        .create_joint(
            &JointDesc::new(pivot, bob, JointKind::revolute())
                .at_world(&world, Vec2::from_ints(0, 10)),
        )
        .expect("joint");
    let mut lowest = Fixed::MAX;
    for _ in 0..240 {
        world.step(dt());
        let body = world.body(bob).expect("live");
        lowest = lowest.min(body.position().y);
        let gap = (body.position() - Vec2::from_ints(0, 10)).length() - Fixed::from_int(3);
        assert!(gap.abs() < Fixed::from_ratio(2, 100), "pivot gap {gap}");
    }
    assert!(
        lowest < Fixed::from_ratio(71, 10),
        "the bob swung down to {lowest}"
    );
    assert!(world.joint_angle(joint).is_some());
}

#[test]
fn an_overloaded_joint_breaks_and_reports_it() {
    let mut world = World::new(WorldConfig::default());
    let anchor = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 5)));
    let weight = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 4)));
    world
        .create_shape(
            weight,
            &ShapeDesc::rect(Fixed::HALF, Fixed::HALF).with_density(Fixed::from_int(20)),
        )
        .expect("weight");
    // 20 kg hangs on a weld rated for 100 N.
    let joint = world
        .create_joint(
            &JointDesc::new(anchor, weight, JointKind::weld())
                .at_world(&world, Vec2::from_ints(0, 5))
                .with_break(Fixed::from_int(100), Fixed::ZERO),
        )
        .expect("joint");
    let mut broke = false;
    for _ in 0..10 {
        world.step(dt());
        if world.joint_break_events().iter().any(|e| e.joint == joint) {
            broke = true;
            break;
        }
    }
    assert!(broke, "the joint held 196 N");
    assert!(world.joint(joint).is_none());
}

#[test]
fn rope_and_distance_joints_hold_their_lengths() {
    let mut world = World::new(WorldConfig::default());
    let top = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 10)));
    let a = dynamic_box(&mut world, Vec2::from_ints(1, 9), Fixed::from_ratio(1, 5));
    let b = dynamic_box(&mut world, Vec2::from_ints(-2, 10), Fixed::from_ratio(1, 5));
    world
        .create_joint(&JointDesc::new(top, a, JointKind::rope(Fixed::from_int(2))))
        .expect("rope");
    world
        .create_joint(&JointDesc::new(
            top,
            b,
            JointKind::distance(Fixed::from_int(2)),
        ))
        .expect("rod");
    for _ in 0..180 {
        world.step(dt());
        let la = (world.body(a).expect("live").position() - Vec2::from_ints(0, 10)).length();
        let lb = (world.body(b).expect("live").position() - Vec2::from_ints(0, 10)).length();
        assert!(la < Fixed::from_ratio(203, 100), "rope stretched to {la}");
        assert!(
            (lb - Fixed::from_int(2)).abs() < Fixed::from_ratio(3, 100),
            "rod at {lb}"
        );
    }
}

#[test]
fn contact_events_begin_and_end() {
    let mut world = World::new(WorldConfig::default());
    let ground = floor(&mut world);
    let b = dynamic_box(&mut world, Vec2::from_ints(0, 2), Fixed::HALF);
    let mut began = false;
    for _ in 0..90 {
        world.step(dt());
        began |= world.contact_begin_events().iter().any(|e| {
            (e.shape_a == ground || e.shape_b == ground) && (e.body_a == b || e.body_b == b)
        });
    }
    assert!(began);
    assert!(world.body_contacts(b).count() > 0);
    world.set_transform(b, Vec2::from_ints(0, 20), Angle::ZERO);
    world.step(dt());
    assert!(
        world
            .contact_end_events()
            .iter()
            .any(|e| e.body_a == b || e.body_b == b)
    );
}

#[test]
fn hit_events_report_the_impact_speed() {
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    let b = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 5)));
    world
        .create_shape(b, &ShapeDesc::circle(Fixed::HALF).with_hit_events(true))
        .expect("ball");
    let mut fastest = Fixed::ZERO;
    for _ in 0..90 {
        world.step(dt());
        for e in world.contact_hit_events() {
            fastest = fastest.max(e.approach_speed);
        }
    }
    // Dropped 4.5 m: about 9.4 m/s at impact.
    assert!(
        fastest > Fixed::from_int(8) && fastest < Fixed::from_int(11),
        "hit at {fastest}"
    );
}

#[test]
fn sensors_report_entry_and_exit() {
    let mut world = World::new(WorldConfig::default());
    let zone = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 5)));
    let sensor = world
        .create_shape(zone, &ShapeDesc::rect(Fixed::ONE, Fixed::HALF).as_sensor())
        .expect("sensor");
    let b = dynamic_box(&mut world, Vec2::from_ints(0, 8), Fixed::from_ratio(1, 4));
    let (mut entered, mut left) = (false, false);
    for _ in 0..120 {
        world.step(dt());
        entered |= world
            .sensor_begin_events()
            .iter()
            .any(|e| e.sensor == sensor && e.visitor_body == b);
        left |= entered
            && world
                .sensor_end_events()
                .iter()
                .any(|e| e.sensor == sensor && e.visitor_body == b);
    }
    assert!(entered && left);
}

#[test]
fn one_way_platform_lets_bodies_up_and_holds_them_on_top() {
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    let platform = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 3)));
    world
        .create_shape(
            platform,
            &ShapeDesc::rect(Fixed::from_int(3), Fixed::from_ratio(1, 10)).as_one_way(),
        )
        .expect("platform");
    let b = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(0, 1))
            .with_velocity(Vec2::from_ints(0, 10), Fixed::ZERO),
    );
    world
        .create_shape(
            b,
            &ShapeDesc::rect(Fixed::from_ratio(3, 10), Fixed::from_ratio(3, 10)),
        )
        .expect("box");
    for _ in 0..180 {
        world.step(dt());
    }
    let y = y_of(&world, b);
    // Resting on top: platform top 3.1 plus the half height 0.3.
    assert!(
        (y - Fixed::from_ratio(34, 10)).abs() < Fixed::from_ratio(2, 100),
        "box at {y}"
    );
}

#[test]
fn smooth_chain_does_not_snag_a_sliding_box() {
    let mut config = WorldConfig::default();
    config.allow_sleep = false;
    let mut world = World::new(config);
    let ground = world.create_body(&BodyDesc::fixed());
    // Twenty collinear links: a flat floor with nineteen joins.
    let points: Vec<Vec2> = (-10..=10).map(|x| Vec2::from_ints(x, 0)).collect();
    world
        .create_chain(ground, &ChainDesc::open(points))
        .expect("chain");
    let b = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::new(-Fixed::from_int(8), Fixed::from_ratio(25, 100)))
            .with_velocity(Vec2::from_ints(6, 0), Fixed::ZERO),
    );
    world
        .create_shape(
            b,
            &ShapeDesc::rect(Fixed::from_ratio(25, 100), Fixed::from_ratio(25, 100))
                .with_friction(Fixed::ZERO),
        )
        .expect("box");
    for _ in 0..120 {
        world.step(dt());
        let body = world.body(b).expect("live");
        if body.position().x > Fixed::from_int(9) {
            break;
        }
        assert!(
            body.linear_velocity().x > Fixed::from_ratio(59, 10),
            "snagged: {:?}",
            body.linear_velocity()
        );
        assert!(body.angular_velocity().abs() < Fixed::from_ratio(1, 10));
    }
    // From below, the chain is open.
    let under = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(0, -1))
            .with_velocity(Vec2::from_ints(0, 12), Fixed::ZERO),
    );
    world
        .create_shape(under, &ShapeDesc::circle(Fixed::from_ratio(1, 5)))
        .expect("ball");
    for _ in 0..20 {
        world.step(dt());
    }
    assert!(y_of(&world, under) > Fixed::ONE);
}

struct DropEverything;

impl ContactHooks for DropEverything {
    fn pre_solve(&mut self, _: &PreSolveContact) -> bool {
        false
    }
}

#[test]
fn pre_solve_can_disable_a_contact() {
    let mut world = World::new(WorldConfig::default());
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(
            g,
            &ShapeDesc::rect(Fixed::from_int(5), Fixed::HALF).with_pre_solve(true),
        )
        .expect("ground");
    let b = dynamic_box(&mut world, Vec2::from_ints(0, 2), Fixed::from_ratio(1, 4));
    for _ in 0..60 {
        world.step_with_hooks(dt(), &mut DropEverything);
    }
    assert!(y_of(&world, b) < Fixed::from_int(-2), "the box was held");
}

#[test]
fn filters_and_groups_decide_who_collides() {
    let mut world = World::new(WorldConfig::default());
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_shape(
            g,
            &ShapeDesc::rect(Fixed::from_int(5), Fixed::HALF).with_filter(Filter::new(1, !2)),
        )
        .expect("ground");
    let ghost = world.create_body(&BodyDesc::dynamic().at(Vec2::from_ints(0, 2)));
    world
        .create_shape(
            ghost,
            &ShapeDesc::rect(Fixed::from_ratio(1, 4), Fixed::from_ratio(1, 4))
                .with_filter(Filter::new(2, u32::MAX)),
        )
        .expect("ghost");
    let solid = dynamic_box(&mut world, Vec2::from_ints(2, 2), Fixed::from_ratio(1, 4));
    for _ in 0..90 {
        world.step(dt());
    }
    assert!(
        y_of(&world, ghost) < Fixed::ZERO,
        "the masked body fell through"
    );
    assert!(y_of(&world, solid) > Fixed::HALF, "the other body rests");
}

#[test]
fn a_kinematic_platform_carries_a_box_and_wakes_it() {
    let mut world = World::new(WorldConfig::default());
    let platform = world.create_body(&BodyDesc::kinematic().at(Vec2::from_ints(0, 1)));
    world
        .create_shape(
            platform,
            &ShapeDesc::rect(Fixed::from_int(4), Fixed::from_ratio(1, 4)),
        )
        .expect("platform");
    let b = dynamic_box(
        &mut world,
        Vec2::new(Fixed::ZERO, Fixed::from_ratio(175, 100)),
        Fixed::HALF,
    );
    for _ in 0..90 {
        world.step(dt());
    }
    assert!(
        !world.body(b).expect("live").is_awake(),
        "the box slept on the still platform"
    );
    world.set_linear_velocity(platform, Vec2::from_ints(1, 0));
    for _ in 0..60 {
        world.step(dt());
    }
    let x = world.body(b).expect("live").position().x;
    assert!(x > Fixed::from_ratio(8, 10), "the box rode to {x}");
}

#[test]
fn compound_bodies_sum_their_shapes() {
    let mut world = World::new(WorldConfig::default());
    let b = world.create_body(&BodyDesc::dynamic());
    world
        .create_shape(b, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF))
        .expect("core");
    world
        .create_shape(
            b,
            &ShapeDesc::polygon(Polygon::new_offset_box(
                Fixed::HALF,
                Fixed::HALF,
                Vec2::from_ints(1, 0),
                Angle::ZERO,
            ))
            .with_friction(Fixed::ZERO),
        )
        .expect("arm");
    let body = world.body(b).expect("live");
    assert_eq!(body.mass(), Fixed::from_int(2));
    assert_eq!(
        body.local_center_of_mass(),
        Vec2::new(Fixed::HALF, Fixed::ZERO)
    );
    // Two unit squares side by side: 2 * (1/6 + 0.25).
    let expected = Fixed::from_ratio(5, 6);
    assert!((body.rotational_inertia() - expected).abs() < Fixed::from_ratio(1, 1000));
}

#[test]
fn a_resting_body_sleeps_and_an_impulse_wakes_it() {
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    let b = dynamic_box(&mut world, Vec2::new(Fixed::ZERO, Fixed::HALF), Fixed::HALF);
    for _ in 0..60 {
        world.step(dt());
    }
    assert!(!world.body(b).expect("live").is_awake());
    world.apply_linear_impulse_to_center(b, Vec2::from_ints(0, 5), true);
    world.step(dt());
    assert!(world.body(b).expect("live").is_awake());
    assert!(y_of(&world, b) > Fixed::from_ratio(51, 100));
}

#[test]
fn a_cart_on_wheel_joints_drives_over_chain_terrain() {
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    // Gentle hills, listed left to right so the top is the open side.
    let mut points = Vec::new();
    for i in -10..=40 {
        let bump = if i % 4 == 0 {
            Fixed::from_ratio(15, 100)
        } else {
            Fixed::ZERO
        };
        points.push(Vec2::new(Fixed::from_int(i), bump));
    }
    world
        .create_chain(ground, &ChainDesc::open(points))
        .expect("terrain");
    let chassis = world.create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::ZERO, Fixed::ONE)));
    world
        .create_shape(
            chassis,
            &ShapeDesc::rect(Fixed::ONE, Fixed::from_ratio(1, 4)),
        )
        .expect("chassis");
    let mut wheels = Vec::new();
    for x in [-1, 1] {
        let at = Vec2::new(Fixed::from_ratio(x * 8, 10), Fixed::from_ratio(45, 100));
        let wheel = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_shape(
                wheel,
                &ShapeDesc::circle(Fixed::from_ratio(3, 10))
                    .with_friction(Fixed::from_ratio(9, 10)),
            )
            .expect("wheel");
        let kind = JointKind::wheel(Vec2::Y)
            .with_spring(Some(renew_rigid2d::Spring::new(
                Fixed::from_int(5),
                Fixed::from_ratio(7, 10),
            )))
            .with_motor(Some(renew_rigid2d::Motor::new(
                -Fixed::from_int(12),
                Fixed::from_int(40),
            )));
        world
            .create_joint(&JointDesc::new(chassis, wheel, kind).at_world(&world, at))
            .expect("wheel joint");
        wheels.push(wheel);
    }
    for _ in 0..300 {
        world.step(dt());
    }
    let body = world.body(chassis).expect("live");
    assert!(
        body.position().x > Fixed::from_int(8),
        "the cart reached x = {}",
        body.position().x
    );
    assert!(
        body.position().y > Fixed::ZERO,
        "the cart fell through at y = {}",
        body.position().y
    );
    let tilt = body.angle().to_radians().abs();
    assert!(tilt < Fixed::HALF, "the cart tipped by {tilt} rad");
}

#[test]
fn a_fast_fall_onto_a_thin_one_way_platform_lands_on_it() {
    let mut world = World::new(WorldConfig::default());
    let platform = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 2)));
    world
        .create_shape(
            platform,
            &ShapeDesc::rect(Fixed::from_int(3), Fixed::from_ratio(2, 100)).as_one_way(),
        )
        .expect("platform");
    let b = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(0, 12))
            .with_velocity(Vec2::from_ints(0, -60), Fixed::ZERO),
    );
    world
        .create_shape(
            b,
            &ShapeDesc::rect(Fixed::from_ratio(1, 10), Fixed::from_ratio(1, 10)),
        )
        .expect("box");
    for _ in 0..60 {
        world.step(dt());
    }
    let y = y_of(&world, b);
    assert!(
        (y - Fixed::from_ratio(212, 100)).abs() < Fixed::from_ratio(2, 100),
        "box at {y}"
    );
}

#[test]
fn a_hanging_chain_sleeps_as_one_island_and_wakes_together() {
    let mut world = World::new(WorldConfig::default());
    let anchor = world.create_body(&BodyDesc::fixed().at(Vec2::from_ints(0, 12)));
    let mut previous = anchor;
    let mut links = Vec::new();
    for i in 0..10 {
        let at = Vec2::new(
            Fixed::ZERO,
            Fixed::from_int(12) - Fixed::from_ratio(i * 2 + 1, 4),
        );
        let link = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_shape(
                link,
                &ShapeDesc::rect(Fixed::from_ratio(5, 100), Fixed::from_ratio(1, 4)),
            )
            .expect("link");
        let pivot = Vec2::new(Fixed::ZERO, Fixed::from_int(12) - Fixed::from_ratio(i, 2));
        world
            .create_joint(
                &JointDesc::new(previous, link, JointKind::revolute()).at_world(&world, pivot),
            )
            .expect("joint");
        links.push(link);
        previous = link;
    }
    let mut asleep = false;
    for _ in 0..600 {
        world.step(dt());
        if links
            .iter()
            .all(|l| !world.body(*l).expect("live").is_awake())
        {
            asleep = true;
            break;
        }
    }
    assert!(asleep, "the chain never slept");
    // Kick the bottom link: the whole chain wakes.
    world.apply_linear_impulse_to_center(links[9], Vec2::from_ints(1, 0), true);
    assert!(
        links
            .iter()
            .all(|l| world.body(*l).expect("live").is_awake())
    );
    for _ in 0..30 {
        world.step(dt());
    }
    let bottom = world.body(links[9]).expect("live").position();
    let top_gap = (world.body(links[0]).expect("live").position()
        - Vec2::new(Fixed::ZERO, Fixed::from_ratio(1175, 100)))
    .length();
    assert!(
        top_gap < Fixed::from_ratio(5, 100),
        "top link left its pivot by {top_gap}"
    );
    assert!(bottom.x != Fixed::ZERO, "the kick moved the chain");
}

#[test]
fn restitution_rolling_resistance_and_conveyors() {
    // A ball with restitution 0.8 dropped from 5 m bounces to about 0.64 of it.
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    let ball = world
        .create_body(&BodyDesc::dynamic().at(Vec2::new(Fixed::ZERO, Fixed::from_ratio(55, 10))));
    world
        .create_shape(
            ball,
            &ShapeDesc::circle(Fixed::HALF).with_restitution(Fixed::from_ratio(8, 10)),
        )
        .expect("ball");
    let mut peak = Fixed::ZERO;
    let mut bounced = false;
    for _ in 0..240 {
        world.step(dt());
        let body = world.body(ball).expect("live");
        if body.linear_velocity().y > Fixed::ZERO {
            bounced = true;
        }
        if bounced {
            peak = peak.max(body.position().y);
        }
    }
    let rise = peak - Fixed::HALF;
    assert!(
        rise > Fixed::from_ratio(28, 10) && rise < Fixed::from_ratio(36, 10),
        "bounced to {rise}"
    );

    // Rolling balls: with rolling resistance one stops, the other keeps going.
    let mut world = World::new(WorldConfig::default());
    floor(&mut world);
    let mut balls = Vec::new();
    for (i, rr) in [(0, Fixed::ZERO), (3, Fixed::from_ratio(2, 10))] {
        let b = world.create_body(
            &BodyDesc::dynamic()
                .at(Vec2::new(Fixed::from_int(i * 10), Fixed::HALF))
                .with_velocity(Vec2::from_ints(3, 0), -Fixed::from_int(6)),
        );
        let mut material = renew_rigid2d::Material::default();
        material.rolling_resistance = rr;
        world
            .create_shape(b, &ShapeDesc::circle(Fixed::HALF).with_material(material))
            .expect("ball");
        balls.push(b);
    }
    for _ in 0..180 {
        world.step(dt());
    }
    let free = world.body(balls[0]).expect("live").linear_velocity().x;
    let resisted = world.body(balls[1]).expect("live").linear_velocity().x;
    assert!(
        free > Fixed::from_ratio(25, 10),
        "free ball slowed to {free}"
    );
    assert!(
        resisted.abs() < Fixed::from_ratio(1, 10),
        "resisted ball still at {resisted}"
    );

    // A conveyor carries a box.
    let mut world = World::new(WorldConfig::default());
    let belt = world.create_body(&BodyDesc::fixed());
    let mut material = renew_rigid2d::Material::default();
    material.tangent_speed = Fixed::from_int(2);
    world
        .create_shape(
            belt,
            &ShapeDesc::rect(Fixed::from_int(20), Fixed::HALF).with_material(material),
        )
        .expect("belt");
    let b = dynamic_box(
        &mut world,
        Vec2::new(Fixed::ZERO, Fixed::from_ratio(95, 100)),
        Fixed::from_ratio(45, 100),
    );
    for _ in 0..120 {
        world.step(dt());
    }
    let v = world.body(b).expect("live").linear_velocity().x;
    assert!(
        (v - Fixed::from_int(2)).abs() < Fixed::from_ratio(1, 10),
        "box moves at {v}"
    );
}
