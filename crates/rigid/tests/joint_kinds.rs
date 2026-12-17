//! Every joint kind's options, edits and state: what they do to the bodies and to the digest.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use renew_fixed::{Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    AngularDrive, AxisMotion, BodyDesc, BodyHandle, ColliderDesc, JointDesc, JointHandle,
    JointKind, Limit, Motor, SixDof, Spring, World, WorldConfig,
};

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

fn near(a: Fixed, b: Fixed, tolerance: Fixed) -> bool {
    (a - b).abs() <= tolerance
}

fn settle(world: &mut World, steps: u32) {
    for _ in 0..steps {
        world.step(dt());
    }
}

/// A fixed pivot at the origin and a 1 kg ball at `at`, jointed at the pivot.
fn rig(kind: JointKind, at: Vec3, gravity: bool) -> (World, BodyHandle, JointHandle) {
    let mut world = World::new(WorldConfig::default());
    if !gravity {
        world.config_mut().gravity = Vec3::ZERO;
    }
    world.config_mut().allow_sleep = false;
    let pivot = world.create_body(&BodyDesc::fixed());
    let bob = world.create_body(
        &BodyDesc::dynamic()
            .at(at)
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    );
    world
        .create_collider(bob, &ColliderDesc::sphere(f(1, 10)).with_mass(Fixed::ONE))
        .unwrap();
    let joint = world
        .create_joint(&JointDesc::new(pivot, bob, kind).at_world(&world, Transform3::IDENTITY))
        .unwrap();
    (world, bob, joint)
}

fn position(world: &World, body: BodyHandle) -> Vec3 {
    world.body(body).unwrap().position()
}

fn hinge(limit: Option<Limit>, motor: Option<Motor>, spring: Option<(Spring, Fixed)>) -> JointKind {
    JointKind::Hinge {
        limit,
        motor,
        spring,
    }
}

#[test]
fn a_hinge_limit_of_zero_width_holds_the_hinge_still() {
    // Horizontal along +Z, hinged about X: gravity would swing it down.
    let at = Vec3::from_ints(0, 0, 1);
    let (mut free, free_bob, _) = rig(hinge(None, None, None), at, true);
    let (mut held, held_bob, _) = rig(
        hinge(Some(Limit::new(Fixed::ZERO, Fixed::ZERO)), None, None),
        at,
        true,
    );
    settle(&mut free, 30);
    settle(&mut held, 30);
    assert!(
        position(&free, free_bob).y < -f(5, 10),
        "the free hinge swings down"
    );
    let p = position(&held, held_bob);
    assert!(
        near(p.y, Fixed::ZERO, f(3, 100)) && near(p.z, Fixed::ONE, f(3, 100)),
        "the zero-width limit keeps it level: {:?}",
        (p.y.to_f32(), p.z.to_f32())
    );
}

#[test]
fn a_spring_with_no_stiffness_and_no_damping_is_no_spring() {
    let at = Vec3::from_ints(0, 0, 1);
    let (mut plain, a, _) = rig(hinge(None, None, None), at, true);
    let idle = Spring {
        stiffness: Fixed::ZERO,
        damping: -Fixed::ONE,
    };
    let (mut sprung, b, _) = rig(hinge(None, None, Some((idle, Fixed::ONE))), at, true);
    settle(&mut plain, 40);
    settle(&mut sprung, 40);
    assert_eq!(
        position(&plain, a),
        position(&sprung, b),
        "same motion bit for bit"
    );
    assert_ne!(
        plain.digest(),
        sprung.digest(),
        "but the parameters are still state"
    );
}

#[test]
fn a_motor_set_after_creation_drives_the_hinge() {
    let (mut world, bob, joint) = rig(hinge(None, None, None), Vec3::from_ints(0, 0, 1), false);
    let motor = Motor {
        target_velocity: Fixed::from_int(2),
        max_force: Fixed::from_int(100),
    };
    world.joint_mut(joint).unwrap().set_motor(Some(motor));
    // Hinge-only settings are ignored on other kinds of joint.
    world.joint_mut(joint).unwrap().set_drive(None);
    world
        .joint_mut(joint)
        .unwrap()
        .set_drive_target(Quat::IDENTITY);
    assert_eq!(
        world.joint(joint).unwrap().kind,
        hinge(None, Some(motor), None)
    );
    settle(&mut world, 30);
    let w = world.body(bob).unwrap().angular_velocity();
    assert!(
        near(w.x, Fixed::from_int(2), f(5, 100)),
        "spins at the motor speed: {}",
        w.x.to_f32()
    );
    assert!(world.joint(joint).unwrap().applied_force() > Fixed::ZERO);
}

#[test]
fn drive_and_motor_edits_leave_other_kinds_alone() {
    let (mut world, _, joint) = rig(JointKind::Fixed, Vec3::from_ints(1, 0, 0), false);
    let j = world.joint_mut(joint).unwrap();
    j.set_motor(Some(Motor::default()));
    j.set_drive(Some(AngularDrive {
        target: Quat::IDENTITY,
        stiffness: Fixed::ONE,
        damping: Fixed::ONE,
        max_force: Fixed::ZERO,
    }));
    assert_eq!(j.kind, JointKind::Fixed);

    // A generic joint without a drive has no target to set; `set_drive` gives it one.
    let generic = JointKind::Generic(SixDof::default());
    let (mut world, _, joint) = rig(generic, Vec3::from_ints(1, 0, 0), false);
    let j = world.joint_mut(joint).unwrap();
    j.set_drive_target(Quat::IDENTITY);
    assert_eq!(j.kind, generic);
    let drive = AngularDrive {
        target: Quat::IDENTITY,
        stiffness: Fixed::from_int(10),
        damping: Fixed::ONE,
        max_force: Fixed::ZERO,
    };
    j.set_drive(Some(drive));
    let JointKind::Generic(six) = j.kind else {
        panic!("still generic");
    };
    assert_eq!(six.drive, Some(drive));
}

#[test]
fn a_welded_cantilever_reports_the_force_and_torque_holding_it() {
    // 1 kg one metre out from the weld: it carries m g = 9.81 N and m g L = 9.81 N m.
    let (mut world, bob, joint) = rig(JointKind::Fixed, Vec3::from_ints(1, 0, 0), true);
    settle(&mut world, 60);
    let j = world.joint(joint).unwrap();
    let g = f(981, 100);
    assert!(
        near(j.applied_force(), g, f(5, 10)),
        "force {}",
        j.applied_force().to_f32()
    );
    assert!(
        near(j.applied_torque(), g, f(5, 10)),
        "torque {}",
        j.applied_torque().to_f32()
    );
    assert!(near(position(&world, bob).y, Fixed::ZERO, f(1, 100)));
}

#[test]
fn a_joint_past_its_breaking_force_lets_go() {
    let mut world = World::new(WorldConfig::default());
    let pivot = world.create_body(&BodyDesc::fixed());
    let bob = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, -1, 0)));
    world
        .create_collider(bob, &ColliderDesc::sphere(f(1, 10)).with_mass(Fixed::ONE))
        .unwrap();
    let joint = world
        .create_joint(
            &JointDesc::new(pivot, bob, JointKind::Fixed)
                .at_world(&world, Transform3::IDENTITY)
                .with_break(Fixed::ONE, Fixed::ZERO),
        )
        .unwrap();
    world.step(dt());
    assert!(world.joint(joint).unwrap().is_broken());
    assert_eq!(world.joint_break_events(), &[joint]);
    settle(&mut world, 30);
    // Free fall: half a second from rest drops about 1.2 m.
    assert!(
        position(&world, bob).y < -f(20, 10),
        "falls once broken: {}",
        position(&world, bob).y.to_f32()
    );
    assert_eq!(world.joint_break_events().len(), 0, "reported once");
}

#[test]
fn a_distance_spring_with_a_maximum_stops_at_the_maximum() {
    // A soft spring toward 0.5 m would let 1 kg sag about ten metres; the maximum holds it at 1 m.
    let kind = JointKind::Distance {
        min: Fixed::HALF,
        max: Fixed::ONE,
        spring: Some(Spring {
            stiffness: Fixed::ONE,
            damping: Fixed::ONE,
        }),
    };
    let (mut world, bob, _) = rig(kind, Vec3::new(Fixed::ZERO, -f(9, 10), Fixed::ZERO), true);
    settle(&mut world, 120);
    // The joint frame was placed at the pivot, so the bob's anchor sits 0.9 m above its
    // centre: one metre of joint puts the centre 1.9 m down.
    let length = position(&world, bob).length();
    assert!(
        near(length, f(19, 10), f(2, 100)),
        "held at the maximum: {}",
        length.to_f32()
    );
}

#[test]
fn a_free_generic_axis_slides_and_a_locked_one_does_not() {
    let six = SixDof {
        linear: [AxisMotion::Free, AxisMotion::Locked, AxisMotion::Locked],
        ..SixDof::default()
    };
    let (mut world, bob, _) = rig(JointKind::Generic(six), Vec3::ZERO, false);
    world.set_linear_velocity(bob, Vec3::from_ints(1, 1, 0));
    settle(&mut world, 60);
    let p = position(&world, bob);
    assert!(near(p.x, Fixed::ONE, f(2, 100)), "free x: {}", p.x.to_f32());
    assert!(
        near(p.y, Fixed::ZERO, f(1, 100)),
        "locked y: {}",
        p.y.to_f32()
    );
}

#[test]
fn a_limited_generic_axis_with_a_spring_stays_in_range_and_returns() {
    let six = SixDof {
        linear: [AxisMotion::Limited, AxisMotion::Locked, AxisMotion::Locked],
        linear_limits: [Limit::symmetric(Fixed::HALF); 3],
        linear_spring: Some(Spring {
            stiffness: Fixed::from_int(40),
            damping: Fixed::from_int(2),
        }),
        ..SixDof::default()
    };
    let (mut world, bob, _) = rig(JointKind::Generic(six), Vec3::ZERO, false);
    world.set_linear_velocity(bob, Vec3::from_ints(10, 0, 0));
    let mut furthest = Fixed::ZERO;
    for _ in 0..120 {
        world.step(dt());
        furthest = furthest.max(position(&world, bob).x);
    }
    assert!(
        furthest <= Fixed::HALF + f(3, 100),
        "the limit caps the travel: {}",
        furthest.to_f32()
    );
    assert!(furthest > f(4, 10), "it does reach the limit");
    assert!(
        position(&world, bob).x.abs() < f(5, 100),
        "the spring brings it back: {}",
        position(&world, bob).x.to_f32()
    );
}

#[test]
fn a_locked_twist_beside_limited_swings_stops_the_spin_about_the_twist_axis() {
    let six = SixDof {
        twist: AxisMotion::Locked,
        swing_y: AxisMotion::Limited,
        swing_z: AxisMotion::Limited,
        swing_limit: [Limit::symmetric(f(3, 10)); 2],
        ..SixDof::default()
    };
    let (mut world, bob, _) = rig(JointKind::Generic(six), Vec3::from_ints(1, 0, 0), false);
    world.set_angular_velocity(bob, Vec3::from_ints(3, 0, 0));
    settle(&mut world, 30);
    let w = world.body(bob).unwrap().angular_velocity();
    assert!(
        w.x.abs() < f(5, 100),
        "no twist rate survives: {}",
        w.x.to_f32()
    );
}

#[test]
fn the_desc_builders_set_what_they_name() {
    let mut world = World::new(WorldConfig::default());
    let a = world.create_body(&BodyDesc::dynamic());
    let b = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(2, 0, 0)));
    let frame_a = Transform3::new(Vec3::from_ints(1, 0, 0), Quat::IDENTITY);
    let frame_b = Transform3::new(Vec3::from_ints(-1, 0, 0), Quat::IDENTITY);
    let desc = JointDesc::new(a, b, JointKind::Fixed)
        .with_frames(frame_a, frame_b)
        .with_collision(true);
    assert_eq!((desc.frame_a, desc.frame_b), (frame_a, frame_b));
    assert!(desc.collide_connected);
    let moved = desc.with_anchors(Vec3::from_ints(0, 1, 0), Vec3::from_ints(0, 2, 0));
    assert_eq!(moved.frame_a.translation, Vec3::from_ints(0, 1, 0));
    assert_eq!(moved.frame_b.translation, Vec3::from_ints(0, 2, 0));
    assert_eq!(moved.frame_a.rotation, frame_a.rotation);
    let joint = world.create_joint(&desc).unwrap();
    assert!(world.joint(joint).unwrap().collide_connected);
    assert_eq!(world.joint(joint).unwrap().bodies(), (a, b));
}

/// Two worlds with one joint each, differing only in `changed`.
fn digests_differ(base: JointKind, changed: JointKind) {
    let at = Vec3::from_ints(0, -1, 0);
    let (first, _, _) = rig(base, at, true);
    let (again, _, _) = rig(base, at, true);
    let (other, _, _) = rig(changed, at, true);
    assert_eq!(first.digest(), again.digest(), "{base:?} hashes stably");
    assert_ne!(
        first.digest(),
        other.digest(),
        "{base:?} vs {changed:?} must hash differently"
    );
}

#[test]
fn every_joint_parameter_is_part_of_the_digest() {
    let limit = Limit::symmetric(Fixed::HALF);
    let wider = Limit::symmetric(Fixed::ONE);
    let spring = Spring {
        stiffness: Fixed::from_int(5),
        damping: Fixed::ONE,
    };
    let motor = Motor {
        target_velocity: Fixed::ONE,
        max_force: Fixed::from_int(3),
    };
    digests_differ(
        JointKind::Spherical {
            cone: Some([limit, limit]),
            twist: Some(limit),
        },
        JointKind::Spherical {
            cone: Some([limit, wider]),
            twist: Some(limit),
        },
    );
    digests_differ(
        JointKind::Spherical {
            cone: None,
            twist: Some(limit),
        },
        JointKind::Spherical {
            cone: None,
            twist: Some(wider),
        },
    );
    digests_differ(
        hinge(Some(limit), Some(motor), Some((spring, Fixed::ZERO))),
        hinge(Some(limit), Some(motor), Some((spring, Fixed::ONE))),
    );
    digests_differ(
        hinge(Some(limit), Some(motor), None),
        JointKind::Prismatic {
            limit: Some(limit),
            motor: Some(motor),
            spring: None,
        },
    );
    digests_differ(
        JointKind::Prismatic {
            limit: None,
            motor: Some(motor),
            spring: Some((spring, Fixed::ZERO)),
        },
        JointKind::Prismatic {
            limit: None,
            motor: Some(Motor {
                max_force: Fixed::ONE,
                ..motor
            }),
            spring: Some((spring, Fixed::ZERO)),
        },
    );
    digests_differ(
        JointKind::Distance {
            min: Fixed::ZERO,
            max: Fixed::ONE,
            spring: Some(spring),
        },
        JointKind::Distance {
            min: Fixed::ZERO,
            max: Fixed::ONE,
            spring: Some(Spring {
                damping: Fixed::from_int(2),
                ..spring
            }),
        },
    );
    digests_differ(
        JointKind::Spherical {
            cone: Some([limit, limit]),
            twist: None,
        },
        JointKind::Spherical {
            cone: Some([wider, limit]),
            twist: None,
        },
    );
    digests_differ(
        JointKind::Distance {
            min: Fixed::ZERO,
            max: Fixed::ONE,
            spring: None,
        },
        JointKind::Distance {
            min: Fixed::ZERO,
            max: Fixed::HALF,
            spring: None,
        },
    );
    digests_differ(
        JointKind::Generic(SixDof::default()),
        JointKind::Generic(SixDof {
            twist: AxisMotion::Free,
            ..SixDof::default()
        }),
    );
    let six = SixDof {
        linear_spring: Some(spring),
        drive: Some(AngularDrive {
            target: Quat::IDENTITY,
            stiffness: Fixed::ONE,
            damping: Fixed::ONE,
            max_force: Fixed::ZERO,
        }),
        ..SixDof::default()
    };
    digests_differ(
        JointKind::Generic(six),
        JointKind::Generic(SixDof {
            linear_spring: Some(Spring {
                stiffness: Fixed::ONE,
                ..spring
            }),
            ..six
        }),
    );
}
