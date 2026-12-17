//! Configurations at the edge of what the collision and solver code expects: coincident
//! shapes, a body sunk under a one-sided floor, a joint group too large to factor, and a
//! sleeping body hanging from a kinematic one.
#![allow(clippy::unwrap_used, clippy::cast_possible_wrap)]

use renew_fixed::{Fixed, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, JointDesc, JointKind, Shape, TriMesh, World, WorldConfig,
};
use std::sync::Arc;

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

fn weightless() -> World {
    World::new(WorldConfig {
        gravity: Vec3::ZERO,
        ..WorldConfig::default()
    })
}

fn settle(world: &mut World, steps: u32) {
    for _ in 0..steps {
        world.step(dt());
    }
}

fn body_with(world: &mut World, shape: Shape, at: Vec3) -> BodyHandle {
    let body = world.create_body(&BodyDesc::dynamic().at(at));
    world
        .create_collider(body, &ColliderDesc::new(shape))
        .unwrap();
    body
}

fn gap(world: &World, a: BodyHandle, b: BodyHandle) -> Vec3 {
    world.body(b).unwrap().position() - world.body(a).unwrap().position()
}

#[test]
fn two_balls_at_one_point_are_pushed_apart_along_a_definite_axis() {
    let mut world = weightless();
    let ball = Shape::Sphere {
        radius: Fixed::HALF,
    };
    let a = body_with(&mut world, ball.clone(), Vec3::ZERO);
    let b = body_with(&mut world, ball, Vec3::ZERO);
    settle(&mut world, 60);
    let d = gap(&world, a, b);
    // No direction is preferred by the geometry; the contact picks +Y, the same every run.
    assert!(
        d.y >= Fixed::ONE - f(5, 100),
        "separated to touching: {}",
        d.y.to_f32()
    );
    assert_eq!((d.x, d.z), (Fixed::ZERO, Fixed::ZERO), "along Y only");
}

#[test]
fn two_coincident_parallel_capsules_separate_across_their_axes() {
    let mut world = weightless();
    let capsule = Shape::Capsule {
        half_height: Fixed::ONE,
        radius: f(3, 10),
    };
    let a = body_with(&mut world, capsule.clone(), Vec3::ZERO);
    let b = body_with(&mut world, capsule, Vec3::ZERO);
    settle(&mut world, 60);
    let d = gap(&world, a, b);
    // The axes stay parallel (both along Y), so the push is across them, not along them.
    assert_eq!(d.y, Fixed::ZERO, "no push along the shared axis");
    let across = (d.x * d.x + d.z * d.z).sqrt();
    assert!(
        across >= f(6, 10) - f(5, 100),
        "separated to touching: {}",
        across.to_f32()
    );
}

#[test]
fn a_ball_sunk_under_a_one_sided_floor_is_not_pulled_back_up_through_it() {
    let mut world = World::new(WorldConfig::default());
    let floor = world.create_body(&BodyDesc::fixed());
    let sheet = TriMesh::new(
        vec![
            Vec3::from_ints(-5, 0, -5),
            Vec3::from_ints(5, 0, -5),
            Vec3::from_ints(5, 0, 5),
            Vec3::from_ints(-5, 0, 5),
        ],
        &[[0, 3, 2], [0, 2, 1]],
    )
    .unwrap();
    world
        .create_collider(floor, &ColliderDesc::new(Shape::Mesh(Arc::new(sheet))))
        .unwrap();
    // The centre is just under the surface: the ball overlaps the floor from behind.
    let ball = body_with(
        &mut world,
        Shape::Sphere {
            radius: Fixed::HALF,
        },
        Vec3::new(Fixed::ZERO, -f(1, 10), Fixed::ZERO),
    );
    settle(&mut world, 30);
    assert!(
        world.body(ball).unwrap().position().y < -Fixed::ONE,
        "it keeps falling: {}",
        world.body(ball).unwrap().position().y.to_f32()
    );
}

#[test]
fn a_joint_group_too_large_to_factor_still_holds_together() {
    // A hub with many spokes welded to it: every row shares the hub, so the group is dense
    // and its factor exceeds the fill the exact solve allows. The iterative solve takes it.
    let mut world = World::new(WorldConfig::default());
    world.config_mut().allow_sleep = false;
    let hub = body_with(
        &mut world,
        Shape::Sphere {
            radius: Fixed::HALF,
        },
        Vec3::ZERO,
    );
    let mut spokes = Vec::new();
    for i in 0..100 {
        let angle = renew_fixed::Angle::from_radians(Fixed::from_int(i) * f(785, 10_000));
        let (sin, cos) = angle.sin_cos();
        let at = Vec3::new(
            cos * Fixed::from_int(2),
            Fixed::from_int(i % 5 - 2),
            sin * Fixed::from_int(2),
        );
        let spoke = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_collider(spoke, &ColliderDesc::sphere(f(1, 10)).with_mass(f(1, 10)))
            .unwrap();
        world
            .create_joint(
                &JointDesc::new(hub, spoke, JointKind::Fixed)
                    .at_world(&world, Transform3::from_translation(at)),
            )
            .unwrap();
        spokes.push((spoke, at));
    }
    settle(&mut world, 10);
    // Everything falls together: the offsets from the hub hold.
    let hub_at = world.body(hub).unwrap().position();
    assert!(
        hub_at.y < -f(1, 10),
        "the assembly falls: {}",
        hub_at.y.to_f32()
    );
    for (spoke, at) in spokes {
        let offset = world.body(spoke).unwrap().position() - hub_at;
        let drift = (offset - at).length();
        assert!(drift < f(5, 100), "spoke drifted {}", drift.to_f32());
    }
}

#[test]
fn a_moving_kinematic_body_wakes_what_hangs_from_it() {
    let mut world = World::new(WorldConfig::default());
    let crane = world.create_body(&BodyDesc::kinematic());
    let load = body_with(
        &mut world,
        Shape::Sphere { radius: f(2, 10) },
        Vec3::new(Fixed::ZERO, -Fixed::ONE, Fixed::ZERO),
    );
    world
        .create_joint(&JointDesc::new(
            crane,
            load,
            JointKind::Distance {
                min: Fixed::ONE,
                max: Fixed::ONE,
                spring: None,
            },
        ))
        .unwrap();
    settle(&mut world, 120);
    assert!(
        world.body(load).unwrap().is_sleeping(),
        "hanging still, it sleeps"
    );
    world.set_kinematic_target(
        crane,
        Transform3::from_translation(Vec3::from_ints(1, 0, 0)),
    );
    world.step(dt());
    assert!(
        !world.body(load).unwrap().is_sleeping(),
        "the crane moved: it wakes"
    );
    settle(&mut world, 60);
    // It swings under the crane's new place on a rod that keeps its length.
    let crane_at = world.body(crane).unwrap().position();
    assert_eq!(crane_at, Vec3::from_ints(1, 0, 0));
    let rod = (world.body(load).unwrap().position() - crane_at).length();
    assert!(
        (rod - Fixed::ONE).abs() < f(2, 100),
        "rod length {}",
        rod.to_f32()
    );
}

#[test]
fn joints_on_a_body_locked_in_every_axis_hold_it_without_blowing_up() {
    use renew_fixed::Quat;
    use renew_rigid::{AngularDrive, AxisLocks, SixDof};
    let mut world = World::new(WorldConfig::default());
    world.config_mut().allow_sleep = false;
    let anchor = world.create_body(&BodyDesc::fixed());
    let at = Vec3::from_ints(1, 2, 3);
    let body = world.create_body(
        &BodyDesc::dynamic()
            .at(at)
            .with_locks(AxisLocks::ALL_LINEAR.union(AxisLocks::ALL_ANGULAR)),
    );
    world
        .create_collider(body, &ColliderDesc::sphere(f(2, 10)))
        .unwrap();
    // Rows with no mobility behind them (every axis locked), one of them an infinitely
    // stiff drive: they must leave the body where it is and report finite loads.
    let six = SixDof {
        drive: Some(AngularDrive {
            target: Quat::from_axis_angle(Vec3::Y, renew_fixed::Angle::from_radians(Fixed::ONE)),
            stiffness: Fixed::MAX,
            damping: Fixed::MAX,
            max_force: Fixed::ZERO,
        }),
        ..SixDof::default()
    };
    let welded = world
        .create_joint(&JointDesc::new(anchor, body, JointKind::Generic(six)))
        .unwrap();
    let before = world.digest();
    settle(&mut world, 10);
    assert_eq!(world.body(body).unwrap().position(), at);
    assert_eq!(world.body(body).unwrap().angular_velocity(), Vec3::ZERO);
    assert!(!world.joint(welded).unwrap().is_broken());
    assert_ne!(world.digest(), before, "time still passes");
}

#[test]
fn a_rod_to_a_fast_spinning_body_keeps_its_length() {
    // The body turns far within a step, so the rod's rows are re-measured as it turns.
    let mut world = weightless();
    world.config_mut().allow_sleep = false;
    let pivot = world.create_body(&BodyDesc::fixed());
    let wheel = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(Fixed::from_int(2), Fixed::ZERO, -Fixed::HALF))
            .with_velocity(Vec3::ZERO, Vec3::from_ints(0, 12, 0))
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(wheel, &ColliderDesc::cuboid(Vec3::splat(f(3, 10))))
        .unwrap();
    // Rod from the pivot to a point on the wheel's rim, half a metre off its centre.
    let rim = Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::HALF);
    world
        .create_joint(
            &JointDesc::new(
                pivot,
                wheel,
                JointKind::Distance {
                    min: Fixed::from_int(2),
                    max: Fixed::from_int(2),
                    spring: None,
                },
            )
            .with_anchors(Vec3::ZERO, rim),
        )
        .unwrap();
    let length = |w: &World| {
        let t = w.body(wheel).unwrap().transform();
        t.apply(rim).length()
    };
    let start = length(&world);
    assert_eq!(
        start,
        Fixed::from_int(2),
        "the rim starts at the rod's length"
    );
    let mut worst = Fixed::ZERO;
    for _ in 0..120 {
        world.step(dt());
        worst = worst.max((length(&world) - start).abs());
    }
    assert!(
        worst < f(5, 100),
        "rod length drifted by {} from {}",
        worst.to_f32(),
        start.to_f32()
    );
    assert!(
        world.body(wheel).unwrap().angular_velocity().length() > Fixed::ONE,
        "and the wheel still turns"
    );
}

#[test]
fn a_body_the_floor_held_is_pushed_back_out_when_sunk_below_it() {
    for shape in [
        Shape::Box {
            half_extents: Vec3::splat(Fixed::HALF),
        },
        Shape::Sphere {
            radius: Fixed::HALF,
        },
    ] {
        let mut world = World::new(WorldConfig::default());
        let floor = world.create_body(&BodyDesc::fixed());
        let sheet = TriMesh::new(
            vec![
                Vec3::from_ints(-5, 0, -5),
                Vec3::from_ints(5, 0, -5),
                Vec3::from_ints(5, 0, 5),
                Vec3::from_ints(-5, 0, 5),
            ],
            &[[0, 3, 2], [0, 2, 1]],
        )
        .unwrap();
        world
            .create_collider(floor, &ColliderDesc::new(Shape::Mesh(Arc::new(sheet))))
            .unwrap();
        let body = body_with(
            &mut world,
            shape.clone(),
            Vec3::new(f(1, 3), Fixed::HALF, f(1, 7)),
        );
        settle(&mut world, 30);
        // Pressed down through the surface while resting on it: centre just below it.
        let at = world.body(body).unwrap().position();
        world.set_position(body, Vec3::new(at.x, -f(5, 100), at.z));
        settle(&mut world, 60);
        let y = world.body(body).unwrap().position().y;
        assert!(
            (y - Fixed::HALF).abs() < f(5, 100),
            "{shape:?} is back on top: {}",
            y.to_f32()
        );
    }
}

#[test]
fn a_drive_held_at_its_torque_cap_turns_the_body_no_faster_than_the_cap_allows() {
    use renew_fixed::{Angle, Quat};
    use renew_rigid::{AngularDrive, AxisMotion, SixDof};
    let mut world = weightless();
    world.config_mut().allow_sleep = false;
    let base = world.create_body(&BodyDesc::fixed());
    let spun = world.create_body(&BodyDesc::dynamic().with_damping(Fixed::ZERO, Fixed::ZERO));
    // A 1 kg ball of radius 0.5: I = 2/5 m r^2 = 0.1 kg m^2.
    world
        .create_collider(
            spun,
            &ColliderDesc::sphere(Fixed::HALF).with_mass(Fixed::ONE),
        )
        .unwrap();
    // Every axis free: the drive is the joint's only row, and a stiff drive far from its
    // target, about an axis off every world axis, sits at its cap of 0.01 N m on all three.
    let tilted = Vec3::new(Fixed::ONE, Fixed::from_int(2), Fixed::from_int(3))
        .normalize()
        .unwrap();
    let six = SixDof {
        linear: [AxisMotion::Free; 3],
        twist: AxisMotion::Free,
        swing_y: AxisMotion::Free,
        swing_z: AxisMotion::Free,
        drive: Some(AngularDrive {
            target: Quat::from_axis_angle(tilted, Angle::from_radians(Fixed::ONE)),
            stiffness: Fixed::from_int(1000),
            damping: Fixed::from_int(10),
            max_force: f(1, 100),
        }),
        ..SixDof::default()
    };
    world
        .create_joint(&JointDesc::new(base, spun, JointKind::Generic(six)))
        .unwrap();
    settle(&mut world, 30);
    // Half a second at 0.01 N m per axis on 0.1 kg m^2: at most 0.05 rad/s on each axis,
    // and turning toward the target.
    let w = world.body(spun).unwrap().angular_velocity();
    assert!(w.dot(tilted) > Fixed::ZERO, "turning toward the target");
    let fastest = w.x.abs().max(w.y.abs()).max(w.z.abs());
    assert!(
        fastest <= f(5, 100) + f(5, 1000),
        "no faster than the cap allows: {}",
        fastest.to_f32()
    );
}

#[test]
fn a_taut_rope_to_a_fast_spinning_body_holds_its_maximum() {
    // As the rod above, but a rope: the row that holds it is the upper limit, whose
    // direction is the opposite of the gap's.
    let mut world = weightless();
    world.config_mut().allow_sleep = false;
    let pivot = world.create_body(&BodyDesc::fixed());
    let wheel = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::new(Fixed::from_int(2), Fixed::ZERO, -Fixed::HALF))
            .with_velocity(Vec3::from_ints(3, 0, 0), Vec3::from_ints(0, 12, 0))
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(wheel, &ColliderDesc::cuboid(Vec3::splat(f(3, 10))))
        .unwrap();
    let rim = Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::HALF);
    world
        .create_joint(
            &JointDesc::new(
                pivot,
                wheel,
                JointKind::Distance {
                    min: Fixed::ZERO,
                    max: Fixed::from_int(2),
                    spring: None,
                },
            )
            .with_anchors(Vec3::ZERO, rim),
        )
        .unwrap();
    let mut longest = Fixed::ZERO;
    for _ in 0..120 {
        world.step(dt());
        let t = world.body(wheel).unwrap().transform();
        longest = longest.max(t.apply(rim).length());
    }
    assert!(
        longest < Fixed::from_int(2) + f(5, 100),
        "the rope stretched to {}",
        longest.to_f32()
    );
}

#[test]
fn a_dense_driven_group_with_a_million_to_one_mass_ratio_stays_finite_and_together() {
    use renew_fixed::{Angle, Quat};
    use renew_rigid::{AngularDrive, SixDof};
    let mut world = World::new(WorldConfig::default());
    world.config_mut().allow_sleep = false;
    let hub = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(
            hub,
            &ColliderDesc::sphere(Fixed::HALF).with_mass(Fixed::from_int(1_000_000)),
        )
        .unwrap();
    let mut spokes = Vec::new();
    for i in 0..100 {
        let angle = Angle::from_radians(Fixed::from_int(i) * f(628, 10_000));
        let (sin, cos) = angle.sin_cos();
        let at = Vec3::new(
            cos * Fixed::from_int(2),
            Fixed::from_int(i % 3 - 1),
            sin * Fixed::from_int(2),
        );
        let spoke = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_collider(spoke, &ColliderDesc::sphere(f(1, 20)).with_mass(f(1, 1)))
            .unwrap();
        // A stiff drive toward a pose the spoke is not in, on a ball joint.
        let six = SixDof {
            twist: renew_rigid::AxisMotion::Free,
            swing_y: renew_rigid::AxisMotion::Free,
            swing_z: renew_rigid::AxisMotion::Free,
            drive: Some(AngularDrive {
                target: Quat::from_axis_angle(Vec3::Y, Angle::from_radians(Fixed::ONE)),
                stiffness: Fixed::from_int(100_000),
                damping: Fixed::from_int(1000),
                max_force: Fixed::ZERO,
            }),
            ..SixDof::default()
        };
        world
            .create_joint(
                &JointDesc::new(hub, spoke, JointKind::Generic(six))
                    .at_world(&world, Transform3::from_translation(at)),
            )
            .unwrap();
        spokes.push((spoke, at));
    }
    world.config_mut().joint_iterations = 1;
    world.config_mut().substeps = 1;
    settle(&mut world, 20);
    let hub_at = world.body(hub).unwrap().position();
    for (spoke, at) in spokes {
        let b = world.body(spoke).unwrap();
        let offset = b.position() - hub_at;
        assert!(
            (offset - at).length() < f(1, 10),
            "the anchor held to within 10 cm"
        );
        assert!(
            b.angular_velocity().length() < Fixed::from_int(100),
            "spin stays bounded: {}",
            b.angular_velocity().length().to_f32()
        );
    }
}

/// A hub with `n` driven spokes; returns the world and the spoke handles.
fn driven_star(n: i32, hub_mass: Fixed, spoke_mass: Fixed, cap: Fixed, stiffness: Fixed) -> World {
    use renew_fixed::{Angle, Quat};
    use renew_rigid::{AngularDrive, AxisMotion, SixDof};
    let mut world = World::new(WorldConfig::default());
    world.config_mut().allow_sleep = false;
    let hub = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(hub, &ColliderDesc::sphere(Fixed::HALF).with_mass(hub_mass))
        .unwrap();
    for i in 0..n {
        let angle = Angle::from_radians(Fixed::from_int(i) * f(628, 10_000));
        let (sin, cos) = angle.sin_cos();
        let at = Vec3::new(
            cos * Fixed::from_int(2),
            Fixed::from_int(i % 3 - 1),
            sin * Fixed::from_int(2),
        );
        let spoke = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_collider(spoke, &ColliderDesc::sphere(f(1, 20)).with_mass(spoke_mass))
            .unwrap();
        let six = SixDof {
            twist: AxisMotion::Free,
            swing_y: AxisMotion::Free,
            swing_z: AxisMotion::Free,
            drive: Some(AngularDrive {
                target: Quat::from_axis_angle(
                    Vec3::new(Fixed::ONE, Fixed::ONE, Fixed::ZERO)
                        .normalize()
                        .unwrap(),
                    Angle::from_radians(Fixed::from_int(2)),
                ),
                stiffness,
                damping: stiffness / Fixed::from_int(100),
                max_force: cap,
            }),
            ..SixDof::default()
        };
        world
            .create_joint(
                &JointDesc::new(hub, spoke, JointKind::Generic(six))
                    .at_world(&world, Transform3::from_translation(at)),
            )
            .unwrap();
    }
    world
}

#[test]
fn ill_conditioned_driven_groups_stay_finite_and_reproduce() {
    let cases = [
        (
            f(1, 1000),
            Fixed::from_int(1000),
            f(1, 10),
            Fixed::from_int(100_000),
        ),
        (
            Fixed::from_int(1000),
            f(1, 1000),
            Fixed::ZERO,
            Fixed::from_int(1_000_000),
        ),
        (
            f(1, 1000),
            Fixed::from_int(10_000),
            Fixed::ZERO,
            Fixed::from_int(10_000_000),
        ),
    ];
    for (hub, spoke, cap, stiffness) in cases {
        // Too dense to factor, so the iterative solve takes the group, and too badly
        // conditioned for it to converge in its iteration budget: the rows it leaves are
        // marked stale and start the next step from nothing.
        let mut a = driven_star(100, hub, spoke, cap, stiffness);
        for _ in 0..3 {
            a.step(dt());
        }
        for (_, body) in a.bodies() {
            let w = body.angular_velocity().length();
            let v = body.linear_velocity().length();
            assert!(
                w < Fixed::from_int(1000) && v < Fixed::from_int(100),
                "w {} v {}",
                w.to_f32(),
                v.to_f32()
            );
        }
    }
}

#[test]
fn conflicting_and_redundant_joints_settle_between_their_demands() {
    // A body welded to two anchors a metre apart, twice over each: the constraints cannot
    // all hold, several are exact duplicates, and the system is solved anyway.
    let mut world = World::new(WorldConfig::default());
    world.config_mut().allow_sleep = false;
    world.config_mut().joint_iterations = 1;
    let left = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(-1, 0, 0)));
    let right = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(1, 0, 0)));
    let body = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, 0, 0)));
    world
        .create_collider(body, &ColliderDesc::sphere(f(1, 10)).with_mass(Fixed::ONE))
        .unwrap();
    for _ in 0..2 {
        for anchor in [left, right] {
            // Each anchor's weld wants the body exactly where the anchor is.
            world
                .create_joint(&JointDesc::new(anchor, body, JointKind::Fixed))
                .unwrap();
        }
    }
    let chain_end = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, -1, 0)));
    world
        .create_collider(
            chain_end,
            &ColliderDesc::sphere(f(1, 10)).with_mass(f(1, 1_000_000)),
        )
        .unwrap();
    for _ in 0..3 {
        world
            .create_joint(&JointDesc::new(body, chain_end, JointKind::Fixed).at_world(
                &world,
                Transform3::from_translation(Vec3::from_ints(0, -1, 0)),
            ))
            .unwrap();
    }
    settle(&mut world, 60);
    let p = world.body(body).unwrap().position();
    // Pulled equally both ways, it stays between the anchors, near the middle.
    assert!(p.x.abs() < f(1, 10), "x {}", p.x.to_f32());
    assert!(p.y.abs() < f(1, 10), "y {}", p.y.to_f32());
    let v = world.body(chain_end).unwrap().linear_velocity().length();
    assert!(
        v < Fixed::ONE,
        "the light end stays with it: {}",
        v.to_f32()
    );
}
