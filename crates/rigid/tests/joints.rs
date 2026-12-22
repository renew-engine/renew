//! Joints and articulated figures.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::field_reassign_with_default,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::float_arithmetic,
    clippy::cast_precision_loss
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    AngularDrive, AxisMotion, BodyDesc, BodyHandle, BoneDesc, ColliderDesc, Figure, FigureDesc,
    JointDesc, JointKind, Limit, Motor, Shape, SixDof, Spring, World, WorldConfig,
};

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

fn v(x: Fixed, y: Fixed, z: Fixed) -> Vec3 {
    Vec3::new(x, y, z)
}

fn free_body(world: &mut World, at: Vec3) -> BodyHandle {
    world.create_body(
        &BodyDesc::dynamic()
            .at(at)
            .with_damping(Fixed::ZERO, Fixed::ZERO),
    )
}

#[test]
fn a_pendulum_swings_with_the_right_period() {
    let mut world = World::new(WorldConfig::default());
    let pivot = world.create_body(&BodyDesc::fixed());
    // One metre from the pivot, 0.1 rad off vertical.
    let bob = free_body(&mut world, v(f(998, 10_000), -f(9950, 10_000), Fixed::ZERO));
    world
        .create_collider(bob, &ColliderDesc::sphere(f(5, 100)).with_mass(Fixed::ONE))
        .unwrap();
    world
        .create_joint(&JointDesc::new(
            pivot,
            bob,
            JointKind::Distance {
                min: Fixed::ONE,
                max: Fixed::ONE,
                spring: None,
            },
        ))
        .unwrap();
    let mut crossings = Vec::new();
    let mut last = world.body(bob).unwrap().position().x;
    for step in 0..900 {
        world.step(dt());
        let x = world.body(bob).unwrap().position().x;
        if last > Fixed::ZERO && x <= Fixed::ZERO {
            crossings.push(step);
        }
        last = x;
    }
    assert!(crossings.len() >= 5, "crossings {crossings:?}");
    let steps = crossings[crossings.len() - 1] - crossings[0];
    let period = Fixed::from_int(steps) * dt() / Fixed::from_int(crossings.len() as i32 - 1);
    // 2 pi sqrt(1 / 9.81) = 2.006 s
    assert!(
        (period - f(2006, 1000)).abs() < f(6, 100),
        "period {}",
        period.to_f32()
    );
    // The rod keeps its length.
    let len = world.body(bob).unwrap().position().length();
    assert!(
        (len - Fixed::ONE).abs() < f(1, 100),
        "length {}",
        len.to_f32()
    );
}

fn link(world: &mut World, centre: Vec3) -> BodyHandle {
    let body = free_body(world, centre);
    let shape =
        ColliderDesc::cuboid(v(Fixed::HALF, f(1, 10), f(1, 10))).with_mass(Fixed::from_int(5));
    world.create_collider(body, &shape).unwrap();
    body
}

#[test]
fn a_fixed_joint_holds_a_cantilever() {
    let mut world = World::new(WorldConfig::default());
    let wall = world.create_body(&BodyDesc::fixed());
    let beam = link(&mut world, v(Fixed::HALF, Fixed::ZERO, Fixed::ZERO));
    world
        .create_joint(
            &JointDesc::new(wall, beam, JointKind::Fixed).at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    for _ in 0..120 {
        world.step(dt());
    }
    let p = world.body(beam).unwrap().position();
    assert!(
        p.y.abs() < f(1, 100) && (p.x - Fixed::HALF).abs() < f(1, 100),
        "sag {} {}",
        p.x.to_f32(),
        p.y.to_f32()
    );
}

#[test]
fn a_stiff_angular_drive_holds_and_tracks() {
    let mut world = World::new(WorldConfig::default());
    let wall = world.create_body(&BodyDesc::fixed());
    let beam = link(&mut world, v(Fixed::HALF, Fixed::ZERO, Fixed::ZERO));
    let six = SixDof {
        twist: AxisMotion::Free,
        swing_y: AxisMotion::Free,
        swing_z: AxisMotion::Free,
        drive: Some(AngularDrive {
            target: Quat::IDENTITY,
            stiffness: Fixed::from_int(9000),
            damping: Fixed::from_int(450),
            max_force: Fixed::ZERO,
        }),
        ..SixDof::default()
    };
    let joint = world
        .create_joint(
            &JointDesc::new(wall, beam, JointKind::Generic(six))
                .at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    for _ in 0..120 {
        world.step(dt());
    }
    let p = world.body(beam).unwrap().position();
    assert!(
        p.y.abs() < f(1, 100),
        "driven beam sagged to {}",
        p.y.to_f32()
    );
    // Ask for 0.5 rad about Z: the beam tip should rise.
    let target = Quat::from_axis_angle(Vec3::Z, Angle::from_radians(Fixed::HALF));
    world.joint_mut(joint).unwrap().set_drive_target(target);
    for _ in 0..120 {
        world.step(dt());
    }
    let p = world.body(beam).unwrap().position();
    // Centre at 0.5 from the pivot, raised by sin(0.5) * 0.5 = 0.24.
    assert!(
        (p.y - f(24, 100)).abs() < f(2, 100),
        "tracked to {}",
        p.y.to_f32()
    );
    // Released, it falls.
    world.joint_mut(joint).unwrap().drive_scale = Fixed::ZERO;
    let mut lowest = Fixed::MAX;
    for _ in 0..60 {
        world.step(dt());
        lowest = lowest.min(world.body(beam).unwrap().position().y);
    }
    assert!(
        lowest < -f(2, 10),
        "released beam only fell to {}",
        lowest.to_f32()
    );
}

#[test]
fn a_hinge_respects_limits_motor_and_break_force() {
    let mut config = WorldConfig::default();
    config.gravity = Vec3::ZERO;
    let mut world = World::new(config);
    let wall = world.create_body(&BodyDesc::fixed());
    // Hinge about X; the link sticks out along Z.
    let arm = free_body(&mut world, v(Fixed::ZERO, Fixed::ZERO, Fixed::HALF));
    world
        .create_collider(
            arm,
            &ColliderDesc::cuboid(v(f(1, 10), f(1, 10), Fixed::HALF)).with_mass(Fixed::from_int(2)),
        )
        .unwrap();
    let hinge = world
        .create_joint(
            &JointDesc::new(
                wall,
                arm,
                JointKind::Hinge {
                    limit: None,
                    motor: Some(Motor {
                        target_velocity: Fixed::from_int(2),
                        max_force: Fixed::from_int(100),
                    }),
                    spring: None,
                },
            )
            .at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    for _ in 0..60 {
        world.step(dt());
    }
    let w = world.body(arm).unwrap().angular_velocity();
    assert!(
        (w.x - Fixed::from_int(2)).abs() < f(1, 10),
        "motor speed {}",
        w.x.to_f32()
    );
    assert!(w.y.abs() < f(1, 10) && w.z.abs() < f(1, 10));
    // Now limit it: the motor pushes into the upper limit and stops there.
    world.joint_mut(hinge).unwrap().kind = JointKind::Hinge {
        limit: Some(Limit::new(-Fixed::ONE, Fixed::ONE)),
        motor: Some(Motor {
            target_velocity: Fixed::from_int(2),
            max_force: Fixed::from_int(100),
        }),
        spring: None,
    };
    for _ in 0..240 {
        world.step(dt());
    }
    let rot = world.body(arm).unwrap().rotation();
    let angle = rot.to_scaled_axis();
    assert!(
        angle.x.abs() < f(108, 100),
        "hinge angle {}",
        angle.x.to_f32()
    );
    assert!(world.body(arm).unwrap().angular_velocity().x.abs() < f(2, 10));

    // A weak joint under load breaks and says so.
    let mut world = World::new(WorldConfig::default());
    let wall = world.create_body(&BodyDesc::fixed());
    let beam = link(&mut world, v(Fixed::HALF, Fixed::ZERO, Fixed::ZERO));
    let weak = world
        .create_joint(
            &JointDesc::new(wall, beam, JointKind::Fixed)
                .at_world(&world, Transform3::IDENTITY)
                .with_break(Fixed::from_int(10), Fixed::ZERO),
        )
        .unwrap();
    let mut broke = false;
    for _ in 0..30 {
        world.step(dt());
        broke |= world.joint_break_events().contains(&weak);
    }
    assert!(broke && world.joint(weak).unwrap().is_broken());
    assert!(world.body(beam).unwrap().position().y < -f(1, 10));
}

#[test]
fn a_chain_of_links_stays_together() {
    let mut world = World::new(WorldConfig::default());
    let mut previous = world.create_body(&BodyDesc::fixed());
    let mut links = Vec::new();
    for i in 0..10 {
        let body = free_body(&mut world, v(f(2 * i + 1, 10), Fixed::ZERO, Fixed::ZERO));
        world
            .create_collider(
                body,
                &ColliderDesc::capsule(f(5, 100), f(4, 100)).with_mass(Fixed::HALF),
            )
            .unwrap();
        let anchor = Transform3::from_translation(v(f(2 * i, 10), Fixed::ZERO, Fixed::ZERO));
        world
            .create_joint(
                &JointDesc::new(
                    previous,
                    body,
                    JointKind::Spherical {
                        cone: None,
                        twist: None,
                    },
                )
                .at_world(&world, anchor),
            )
            .unwrap();
        previous = body;
        links.push(body);
    }
    for _ in 0..300 {
        world.step(dt());
    }
    // The chain swings from its pivot and its free end whips round; every link still hangs
    // from its neighbour's end: the joint's two anchors together, and no link farther than a
    // link length from its neighbour.
    let mut before = Vec3::ZERO;
    let mut end = Vec3::ZERO;
    for (i, body) in links.iter().enumerate() {
        let b = world.body(*body).unwrap();
        let p = b.position();
        let gap = (p - before).length();
        let expected = if i == 0 { f(1, 10) } else { f(2, 10) };
        assert!(
            gap < expected + f(3, 100),
            "link {i} is {} from the previous",
            gap.to_f32()
        );
        let start = b.transform().apply(v(-f(1, 10), Fixed::ZERO, Fixed::ZERO));
        assert!(
            (start - end).length() < f(3, 100),
            "joint {i} is open by {}",
            (start - end).length().to_f32()
        );
        end = b.transform().apply(v(f(1, 10), Fixed::ZERO, Fixed::ZERO));
        assert!(b.linear_velocity().length() < Fixed::from_int(12));
        before = p;
    }
}

fn humanoid() -> FigureDesc {
    let at =
        |x: i32, y: i32, z: i32| Transform3::from_translation(v(f(x, 100), f(y, 100), f(z, 100)));
    let cuboid = |x: i32, y: i32, z: i32| Shape::Box {
        half_extents: v(f(x, 100), f(y, 100), f(z, 100)),
    };
    let capsule = |hh: i32, r: i32| Shape::Capsule {
        half_height: f(hh, 100),
        radius: f(r, 100),
    };
    let mut bones = Vec::new();
    let mut add = |parent: Option<usize>,
                   pose: Transform3,
                   shape: Shape,
                   mass: Fixed,
                   anchor: (i32, i32, i32),
                   stiff: bool| {
        let mut bone = BoneDesc::new(parent, pose, shape, mass);
        bone.joint_anchor = v(f(anchor.0, 100), f(anchor.1, 100), f(anchor.2, 100));
        bone.drive = if stiff {
            Spring {
                stiffness: Fixed::from_int(9000),
                damping: Fixed::from_int(450),
            }
        } else {
            Spring {
                stiffness: Fixed::from_int(1400),
                damping: Fixed::from_int(60),
            }
        };
        bone.max_force = if stiff {
            Fixed::ZERO
        } else {
            Fixed::from_int(4000)
        };
        bone.twist_limit = Limit::symmetric(f(8, 10));
        bone.swing_limit = [
            Limit::symmetric(Fixed::ONE),
            Limit::new(-f(12, 10), f(6, 10)),
        ];
        bones.push(bone);
        bones.len() - 1
    };
    let pelvis = add(
        None,
        at(0, 100, 0),
        cuboid(15, 10, 10),
        Fixed::from_int(10),
        (0, 100, 0),
        true,
    );
    let chest = add(
        Some(pelvis),
        at(0, 135, 0),
        cuboid(17, 20, 10),
        Fixed::from_int(20),
        (0, 112, 0),
        true,
    );
    add(
        Some(chest),
        at(0, 170, 0),
        Shape::Sphere { radius: f(11, 100) },
        Fixed::from_int(5),
        (0, 157, 0),
        true,
    );
    for side in [-1, 1] {
        let x = 24 * side;
        let upper = add(
            Some(chest),
            at(x, 138, 0),
            capsule(11, 5),
            Fixed::from_int(2),
            (x, 153, 0),
            false,
        );
        let fore = add(
            Some(upper),
            at(x, 110, 0),
            capsule(10, 4),
            f(3, 2),
            (x, 124, 0),
            false,
        );
        add(
            Some(fore),
            at(x, 92, 0),
            cuboid(4, 5, 2),
            Fixed::HALF,
            (x, 97, 0),
            false,
        );
        let lx = 10 * side;
        let thigh = add(
            Some(pelvis),
            at(lx, 68, 0),
            capsule(15, 7),
            Fixed::from_int(7),
            (lx, 90, 0),
            false,
        );
        let shin = add(
            Some(thigh),
            at(lx, 27, 0),
            capsule(15, 5),
            Fixed::from_int(4),
            (lx, 48, 0),
            false,
        );
        add(
            Some(shin),
            at(lx, 3, 4),
            cuboid(5, 3, 12),
            Fixed::ONE,
            (lx, 7, 0),
            false,
        );
    }
    FigureDesc {
        bones,
        self_collision: false,
    }
}

#[test]
fn a_driven_figure_holds_a_target_pose_and_goes_limp_when_released() {
    let mut world = World::new(WorldConfig::default());
    let mut desc = humanoid();
    for bone in &mut desc.bones {
        bone.swing_limit = [
            Limit::symmetric(Fixed::ONE),
            Limit::symmetric(Fixed::from_int(2)),
        ];
    }
    let mut figure = Figure::build(&mut world, &desc, Transform3::IDENTITY).unwrap();
    // Hold the pelvis in the air so only the drives fight gravity.
    world.set_body_kind(figure.body(0).unwrap(), renew_rigid::BodyKind::Kinematic);
    // Raise both arms sideways: bones 3 and 9 are the upper arms (left at -x, right at +x).
    let mut targets = vec![Quat::IDENTITY; 15];
    targets[3] = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(-90));
    targets[9] = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
    figure.set_targets(&mut world, &targets, &[Fixed::ONE; 15]);
    for _ in 0..180 {
        world.step(dt());
    }
    let mut poses = Vec::new();
    figure.bone_transforms(&world, &mut poses);
    // Hands (bones 5 and 11) are out at shoulder height, 0.56 m from the shoulders.
    for (hand, side) in [(5usize, -1), (11, 1)] {
        let p = poses[hand].translation;
        assert!(
            (p.y - f(153, 100)).abs() < f(12, 100),
            "hand {hand} at height {}",
            p.y.to_f32()
        );
        assert!(
            p.x * Fixed::from_int(side) > f(65, 100),
            "hand {hand} at x {}",
            p.x.to_f32()
        );
    }
    // Legs still hang straight under the pelvis and the head is still on top.
    assert!((poses[2].translation.y - f(17, 10)).abs() < f(3, 100));
    assert!(
        (poses[8].translation.y - f(3, 100)).abs() < f(4, 100),
        "foot at {}",
        poses[8].translation.y.to_f32()
    );
    // Limp: the arms drop and swing as passive double pendulums. The joints are not
    // damped, so where a hand is at any one moment says little; what must hold is that
    // each hand falls well below shoulder height and the figure never gains energy.
    figure.set_blend(&mut world, Fixed::ZERO);
    let released = figure_energy(&world);
    let mut lowest = [f64::MAX; 2];
    for _ in 0..180 {
        world.step(dt());
        for (k, hand) in [5usize, 11].iter().enumerate() {
            let y = figure.bone_transform(&world, *hand).unwrap().translation.y;
            lowest[k] = lowest[k].min(y.to_f64());
        }
        let energy = figure_energy(&world);
        assert!(
            energy <= released + 0.5,
            "limp figure gained energy: {released:.2} -> {energy:.2} J"
        );
    }
    for (k, hand) in [5usize, 11].iter().enumerate() {
        assert!(
            lowest[k] < 1.1,
            "limp hand {hand} never fell below {:.3}",
            lowest[k]
        );
    }
}

/// Kinetic plus gravitational energy of every dynamic body, in joules.
fn figure_energy(world: &World) -> f64 {
    let mut total = 0.0;
    for (_, b) in world.bodies() {
        if b.kind() != renew_rigid::BodyKind::Dynamic {
            continue;
        }
        let m = b.mass().to_f64();
        let v = b.linear_velocity().to_f32().map(f64::from);
        let w = b
            .rotation()
            .inverse_rotate(b.angular_velocity())
            .to_f32()
            .map(f64::from);
        let inertia = b.local_inertia();
        let i = [
            inertia.cols[0].x.to_f64(),
            inertia.cols[1].y.to_f64(),
            inertia.cols[2].z.to_f64(),
        ];
        total += 0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
        total += 0.5 * (i[0] * w[0] * w[0] + i[1] * w[1] * w[1] + i[2] * w[2] * w[2]);
        total += m * 9.81 * b.center_of_mass().y.to_f64();
    }
    total
}

#[test]
fn a_standing_figure_holds_its_pose_and_collapses_when_released() {
    // A figure carrying its whole weight through one-kilogram feet is a steep mass ratio:
    // the default settings must keep the stance firm.
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(ground, &ColliderDesc::plane())
        .unwrap();
    let desc = humanoid();
    assert_eq!(desc.bones.len(), 15);
    let mut figure = Figure::build(&mut world, &desc, Transform3::IDENTITY).unwrap();
    let total: Fixed = (0..15)
        .map(|i| world.body(figure.body(i).unwrap()).unwrap().mass())
        .sum();
    assert!((total - Fixed::from_int(67)).abs() < Fixed::ONE);
    let digest_after_30 = {
        let mut copy = world.clone();
        for _ in 0..30 {
            copy.step(dt());
        }
        copy.digest()
    };
    for step in 0..120 {
        world.step(dt());
        if step == 29 {
            assert_eq!(world.digest(), digest_after_30);
        }
    }
    let mut poses = Vec::new();
    figure.bone_transforms(&world, &mut poses);
    let pelvis = poses[0].translation;
    let head = poses[2].translation;
    assert!(
        (pelvis.y - Fixed::ONE).abs() < f(6, 100),
        "pelvis at {}",
        pelvis.y.to_f32()
    );
    assert!(
        (head.y - f(17, 10)).abs() < f(8, 100),
        "head at {}",
        head.y.to_f32()
    );
    assert!(
        pelvis.x.abs() < f(1, 10) && pelvis.z.abs() < f(15, 100),
        "pelvis drifted {} {}",
        pelvis.x.to_f32(),
        pelvis.z.to_f32()
    );
    // Limp: the figure folds up on the ground.
    figure.set_blend(&mut world, Fixed::ZERO);
    for _ in 0..180 {
        world.step(dt());
    }
    let head = figure.bone_transform(&world, 2).unwrap().translation;
    assert!(head.y < f(9, 10), "limp head still at {}", head.y.to_f32());
    for i in 0..15 {
        let p = figure.bone_transform(&world, i).unwrap().translation;
        assert!(
            p.y > -f(1, 10) && p.y < Fixed::from_int(2),
            "bone {i} at height {}",
            p.y.to_f32()
        );
    }
}

fn block(world: &mut World, at: Vec3, mass: i32) -> BodyHandle {
    let body = world.create_body(&BodyDesc::dynamic().at(at));
    world
        .create_collider(
            body,
            &ColliderDesc::cuboid(Vec3::splat(f(1, 10))).with_mass(Fixed::from_int(mass)),
        )
        .unwrap();
    body
}

#[test]
fn a_slider_keeps_to_its_axis_with_limit_motor_and_spring() {
    let mut world = World::new(WorldConfig::default());
    let base = world.create_body(&BodyDesc::fixed());
    let cart = block(&mut world, Vec3::ZERO, 2);
    let kind = |motor: Option<Motor>, spring: Option<(Spring, Fixed)>| JointKind::Prismatic {
        limit: Some(Limit::new(-Fixed::HALF, Fixed::ONE)),
        motor,
        spring,
    };
    let joint = world
        .create_joint(&JointDesc::new(base, cart, kind(None, None)))
        .unwrap();
    world.set_linear_velocity(cart, Vec3::from_ints(2, 0, 0));
    for _ in 0..120 {
        world.step(dt());
    }
    let p = world.body(cart).unwrap().position();
    assert!(
        (p.x - Fixed::ONE).abs() < f(3, 100),
        "cart stopped at {}",
        p.x.to_f32()
    );
    // Gravity pulls across the axis the whole time and must not move it off the rail or tip it.
    assert!(
        p.y.abs() < f(1, 100) && p.z.abs() < f(1, 100),
        "cart left the rail: {} {}",
        p.y.to_f32(),
        p.z.to_f32()
    );
    assert!(
        world
            .body(cart)
            .unwrap()
            .rotation()
            .to_scaled_axis()
            .length()
            < f(2, 100)
    );
    // A motor drives it back to the lower stop.
    world.joint_mut(joint).unwrap().kind = kind(
        Some(Motor {
            target_velocity: -Fixed::ONE,
            max_force: Fixed::from_int(1000),
        }),
        None,
    );
    for step in 0..180 {
        world.step(dt());
        if step == 30 {
            let v = world.body(cart).unwrap().linear_velocity().x;
            assert!(
                (v + Fixed::ONE).abs() < f(1, 10),
                "motor speed {}",
                v.to_f32()
            );
        }
    }
    let x = world.body(cart).unwrap().position().x;
    assert!(
        (x + Fixed::HALF).abs() < f(3, 100),
        "cart parked at {}",
        x.to_f32()
    );
    // A spring settles it at its rest offset.
    let spring = Spring {
        stiffness: Fixed::from_int(200),
        damping: Fixed::from_int(20),
    };
    world.joint_mut(joint).unwrap().kind = kind(None, Some((spring, f(3, 10))));
    for _ in 0..240 {
        world.step(dt());
    }
    let x = world.body(cart).unwrap().position().x;
    assert!(
        (x - f(3, 10)).abs() < f(2, 100),
        "sprung cart at {}",
        x.to_f32()
    );
}

#[test]
fn swing_twist_and_distance_limits_hold() {
    let mut world = World::new(WorldConfig::default());
    let pivot = world.create_body(&BodyDesc::fixed());
    // A rod along the joint's twist axis, held at one end; gravity swings it down about Z.
    let bob = link(&mut world, v(Fixed::HALF, Fixed::ZERO, Fixed::ZERO));
    world
        .create_joint(
            &JointDesc::new(
                pivot,
                bob,
                JointKind::Spherical {
                    cone: Some([Limit::symmetric(Fixed::HALF), Limit::symmetric(Fixed::HALF)]),
                    twist: Some(Limit::symmetric(f(3, 10))),
                },
            )
            .at_world(&world, Transform3::IDENTITY),
        )
        .unwrap();
    let mut most_twist = Fixed::ZERO;
    for step in 0..300 {
        if step < 120 {
            // Wind it up about its own axis as well.
            let axis = world.body(bob).unwrap().rotation().rotate(Vec3::X);
            world.apply_torque(bob, axis * Fixed::from_int(5));
        }
        world.step(dt());
        let (_, twist) = world.body(bob).unwrap().rotation().swing_twist(Vec3::X);
        most_twist = most_twist.max(twist.to_scaled_axis().x.abs());
    }
    let p = world.body(bob).unwrap().position();
    // Resting on the swing limit: half a radian below horizontal, centre half a metre out.
    assert!(
        (p.x - f(439, 1000)).abs() < f(3, 100) && (p.y + f(240, 1000)).abs() < f(3, 100),
        "bob at {} {}",
        p.x.to_f32(),
        p.y.to_f32()
    );
    assert!(p.z.abs() < f(5, 100));
    assert!(
        most_twist < f(36, 100),
        "twist reached {}",
        most_twist.to_f32()
    );

    // A rope lets the load fall until it is taut; a sprung tie stretches by m g / k.
    let hook = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(10, 0, 0)));
    let load = block(
        &mut world,
        v(Fixed::from_int(10), -Fixed::ONE, Fixed::ZERO),
        5,
    );
    world
        .create_joint(&JointDesc::new(
            hook,
            load,
            JointKind::Distance {
                min: Fixed::ZERO,
                max: Fixed::from_int(2),
                spring: None,
            },
        ))
        .unwrap();
    let hook2 = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(20, 0, 0)));
    let load2 = block(
        &mut world,
        v(Fixed::from_int(20), -Fixed::ONE, Fixed::ZERO),
        5,
    );
    world
        .create_joint(&JointDesc::new(
            hook2,
            load2,
            JointKind::Distance {
                min: Fixed::ONE,
                max: Fixed::from_int(5),
                spring: Some(Spring {
                    stiffness: Fixed::from_int(500),
                    damping: Fixed::from_int(40),
                }),
            },
        ))
        .unwrap();
    for _ in 0..300 {
        world.step(dt());
    }
    let y = world.body(load).unwrap().position().y;
    assert!(
        (y + Fixed::from_int(2)).abs() < f(3, 100),
        "rope load at {}",
        y.to_f32()
    );
    let y2 = world.body(load2).unwrap().position().y;
    assert!(
        (y2 + f(1098, 1000)).abs() < f(2, 100),
        "sprung load at {}",
        y2.to_f32()
    );
}

#[test]
fn a_generic_joint_mixes_locked_limited_and_sprung_axes() {
    let mut world = World::new(WorldConfig::default());
    let chassis = world.create_body(&BodyDesc::fixed());
    // A suspension strut: free to travel along Y between stops on a spring, everything else locked.
    let wheel = block(&mut world, Vec3::ZERO, 10);
    let six = SixDof {
        linear: [AxisMotion::Locked, AxisMotion::Limited, AxisMotion::Locked],
        linear_limits: [
            Limit::default(),
            Limit::new(-f(3, 10), f(1, 10)),
            Limit::default(),
        ],
        linear_spring: Some(Spring {
            stiffness: Fixed::from_int(1000),
            damping: Fixed::from_int(60),
        }),
        ..SixDof::default()
    };
    let joint = world
        .create_joint(&JointDesc::new(chassis, wheel, JointKind::Generic(six)))
        .unwrap();
    for _ in 0..240 {
        world.step(dt());
    }
    let b = world.body(wheel).unwrap();
    // m g / k = 0.098 m of sag.
    assert!(
        (b.position().y + f(98, 1000)).abs() < f(1, 100),
        "strut sag {}",
        b.position().y.to_f32()
    );
    assert!(b.position().x.abs() < f(5, 1000) && b.position().z.abs() < f(5, 1000));
    assert!(b.rotation().to_scaled_axis().length() < f(1, 100));
    // Without the spring it drops onto the lower stop.
    if let JointKind::Generic(six) = &mut world.joint_mut(joint).unwrap().kind {
        six.linear_spring = None;
    }
    for _ in 0..120 {
        world.step(dt());
    }
    let y = world.body(wheel).unwrap().position().y;
    assert!(
        (y + f(3, 10)).abs() < f(1, 100),
        "strut bottomed at {}",
        y.to_f32()
    );
    // The joint reports the load it carries: 10 kg of weight on the stop.
    let force = world.joint(joint).unwrap().applied_force();
    assert!(
        (force - f(981, 10)).abs() < Fixed::from_int(8),
        "strut force {}",
        force.to_f32()
    );
}

#[test]
fn the_limbs_of_a_limp_figure_rest_even_when_pinched_against_a_stop() {
    // At rest on the ground, the foot used to turn at more than a radian
    // per second, the floor and its ankle limit each undoing the other.
    for height in [Fixed::ZERO, f(4, 10)] {
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(ground, &ColliderDesc::plane())
            .unwrap();
        let mut figure = Figure::build(
            &mut world,
            &humanoid(),
            Transform3::from_translation(Vec3::Y * height),
        )
        .unwrap();
        figure.set_blend(&mut world, Fixed::ZERO);
        for _ in 0..600 {
            world.step(dt());
            if world.body(figure.body(0).unwrap()).unwrap().is_sleeping() {
                break;
            }
        }
        for i in 0..figure.bone_count() {
            let b = world.body(figure.body(i).unwrap()).unwrap();
            assert!(
                b.is_sleeping(),
                "bone {i} still turning at {:?}",
                b.angular_velocity()
            );
            assert!(b.position().y > -f(1, 10));
        }
    }
}
