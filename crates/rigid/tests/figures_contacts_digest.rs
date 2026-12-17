//! Articulated figures, the contact pair readouts, shape geometry, rays at moving bodies,
//! and the state the digest must cover.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use renew_fixed::{Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BoneDesc, ColliderDesc, ConvexHull, Figure, FigureDesc, HeightField, JointDesc,
    JointKind, QueryFilter, RigidError, Shape, Spring, TriMesh, World, WorldConfig,
};
use std::sync::Arc;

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

fn capsule() -> Shape {
    Shape::Capsule {
        half_height: f(2, 10),
        radius: f(1, 10),
    }
}

/// Three bones in a row along X: root, middle, tip.
fn chain() -> FigureDesc {
    let mut bones = Vec::new();
    for i in 0..3usize {
        let pose = Transform3::from_translation(Vec3::new(
            Fixed::from_int(i as i32),
            Fixed::ZERO,
            Fixed::ZERO,
        ));
        let mut bone = BoneDesc::new(i.checked_sub(1), pose, capsule(), Fixed::ONE);
        bone.drive = Spring {
            stiffness: Fixed::from_int(50),
            damping: Fixed::from_int(5),
        };
        bones.push(bone);
    }
    FigureDesc {
        bones,
        self_collision: false,
    }
}

#[test]
fn a_figure_reports_its_bones_and_joints_and_removes_cleanly() {
    let mut world = World::new(WorldConfig::default());
    let figure = Figure::build(&mut world, &chain(), Transform3::IDENTITY).unwrap();
    assert_eq!(figure.bone_count(), 3);
    assert_eq!(world.body_count(), 3);
    assert!(figure.joint(0).is_none(), "the root hangs from nothing");
    let j1 = figure.joint(1).unwrap();
    assert_eq!(
        world.joint(j1).unwrap().bodies(),
        (figure.body(0).unwrap(), figure.body(1).unwrap())
    );
    assert!(figure.joint(7).is_none());
    assert_eq!(figure.blend(), Fixed::ONE);
    figure.remove(&mut world);
    assert_eq!(world.body_count(), 0);
    assert_eq!(world.joints().count(), 0);
}

#[test]
fn a_figure_with_a_bad_bone_is_refused_and_leaves_nothing_behind() {
    let mut world = World::new(WorldConfig::default());
    assert_eq!(
        Figure::build(&mut world, &FigureDesc::default(), Transform3::IDENTITY).err(),
        Some(RigidError::InvalidFigure),
        "no bones"
    );
    let mut forward = chain();
    forward.bones[1].parent = Some(2);
    assert_eq!(
        Figure::build(&mut world, &forward, Transform3::IDENTITY).err(),
        Some(RigidError::InvalidFigure),
        "a parent after its child"
    );
    let mut broken = chain();
    broken.bones[2].shape = Shape::Sphere {
        radius: Fixed::ZERO,
    };
    assert_eq!(
        Figure::build(&mut world, &broken, Transform3::IDENTITY).err(),
        Some(RigidError::InvalidShape)
    );
    assert_eq!(
        world.body_count(),
        0,
        "the bones built before it were removed"
    );
    assert_eq!(world.joints().count(), 0);

    // With self collision, no collision group is taken.
    let mut touching = chain();
    touching.self_collision = true;
    let figure = Figure::build(&mut world, &touching, Transform3::IDENTITY).unwrap();
    let collider = world.body_colliders(figure.body(1).unwrap())[0];
    assert_eq!(world.collider(collider).unwrap().group(), 0);
}

#[test]
fn short_target_slices_leave_the_remaining_bones_as_they_were() {
    let mut world = World::new(WorldConfig::default());
    world.config_mut().gravity = Vec3::ZERO;
    let mut figure = Figure::build(&mut world, &chain(), Transform3::IDENTITY).unwrap();
    let bent = Quat::from_axis_angle(Vec3::Z, renew_fixed::Angle::from_radians(f(1, 2)));
    // Every bone bent, full strength.
    figure.set_targets(&mut world, &[Quat::IDENTITY, bent, bent], &[Fixed::ONE; 3]);
    // Then only the first bone named, and no strengths at all: bone 2 keeps its bent target
    // and its strength.
    figure.set_targets(&mut world, &[Quat::IDENTITY], &[]);
    let tip = world.joint(figure.joint(2).unwrap()).unwrap();
    let JointKind::Generic(six) = tip.kind else {
        panic!("figure joints are generic");
    };
    let target = six.drive.unwrap().target;
    assert_eq!(
        target,
        bent.normalize(),
        "bind pose is identity, so target is the bend"
    );
    assert_eq!(tip.drive_scale, Fixed::ONE);

    figure.set_blend(&mut world, Fixed::HALF);
    assert_eq!(figure.blend(), Fixed::HALF);
    assert_eq!(
        world.joint(figure.joint(2).unwrap()).unwrap().drive_scale,
        Fixed::HALF
    );
}

#[test]
fn a_resting_box_reports_the_impulse_that_holds_it_and_a_dropped_ball_its_impact_speed() {
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(ground, &ColliderDesc::plane())
        .unwrap();
    let block = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    world
        .create_collider(
            block,
            &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).with_mass(Fixed::from_int(2)),
        )
        .unwrap();
    world.config_mut().allow_sleep = false;
    settle(&mut world, 30);
    let pair = world.body_contacts(block).next().unwrap();
    assert!(!pair.is_sensor());
    // m g dt = 2 * 9.81 / 60 = 0.327 N s per step.
    assert!(
        near(pair.impulse(), f(327, 1000), f(2, 100)),
        "impulse {}",
        pair.impulse().to_f32()
    );
    assert!(pair.approach_speed() < f(1, 10), "resting: nothing closes");

    // A ball dropped from 1.25 m (its bottom) meets the ground at sqrt(2 g h) = 4.95 m/s.
    let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::from_int(5),
        f(175, 100),
        Fixed::ZERO,
    )));
    world
        .create_collider(ball, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    let mut fastest = Fixed::ZERO;
    for _ in 0..60 {
        world.step(dt());
        for pair in world.body_contacts(ball) {
            fastest = fastest.max(pair.approach_speed());
        }
    }
    assert!(
        near(fastest, f(495, 100), f(25, 100)),
        "impact speed {}",
        fastest.to_f32()
    );

    // A sensor pair says so.
    let zone = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(
            zone,
            &ColliderDesc::cuboid(Vec3::from_ints(10, 1, 10)).as_sensor(),
        )
        .unwrap();
    settle(&mut world, 2);
    assert!(
        world
            .contact_pairs()
            .any(|p| p.is_sensor() && (p.body_a == zone || p.body_b == zone))
    );
}

#[test]
fn unbounded_and_grid_shapes_have_the_bounds_they_describe() {
    let plane = Shape::Plane;
    let local = plane.local_aabb();
    assert_eq!(local.max.y, Fixed::ZERO, "everything below the surface");
    assert!(local.min.y < -Fixed::from_int(1000) && local.max.x > Fixed::from_int(1000));
    assert!(plane.bounding_radius() > Fixed::from_int(1000));

    let mesh = Shape::Mesh(Arc::new(
        TriMesh::new(
            vec![
                Vec3::from_ints(-3, 0, -4),
                Vec3::from_ints(3, 0, -4),
                Vec3::from_ints(0, 0, 4),
            ],
            &[[0, 2, 1]],
        )
        .unwrap(),
    ));
    // The corner furthest out on every axis: (3, 0, 4), five metres away.
    assert_eq!(mesh.bounding_radius(), Fixed::from_int(5));

    let field = Shape::HeightField(Arc::new(
        HeightField::new(
            2,
            2,
            Vec3::new(Fixed::from_int(3), Fixed::ONE, Fixed::from_int(4)),
            vec![Fixed::ZERO; 4],
        )
        .unwrap(),
    ));
    assert_eq!(field.bounding_radius(), Fixed::from_int(5));
}

#[test]
fn a_ray_finds_a_moving_body_unless_the_filter_leaves_moving_bodies_out() {
    let mut world = World::new(WorldConfig::default());
    world.config_mut().gravity = Vec3::ZERO;
    let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(5, 0, 0)));
    world
        .create_collider(ball, &ColliderDesc::sphere(Fixed::ONE))
        .unwrap();
    world.step(dt());
    let hit = world
        .cast_ray(
            Vec3::ZERO,
            Vec3::X,
            Fixed::from_int(10),
            &QueryFilter::default(),
        )
        .unwrap();
    assert_eq!(hit.body, ball);
    assert!(near(hit.point.x, Fixed::from_int(4), f(1, 100)));
    assert!(near(hit.fraction, f(4, 10), f(1, 1000)));
    let statics_only = QueryFilter {
        include_dynamic: false,
        ..QueryFilter::default()
    };
    assert!(
        world
            .cast_ray(Vec3::ZERO, Vec3::X, Fixed::from_int(10), &statics_only)
            .is_none()
    );
}

/// Two worlds built by `build`, the second with `differ` applied: the digests must differ.
fn digest_sees(what: &str, build: impl Fn(&mut World), differ: impl Fn(&mut World)) {
    let mut a = World::new(WorldConfig::default());
    let mut b = World::new(WorldConfig::default());
    build(&mut a);
    build(&mut b);
    assert_eq!(a.digest(), b.digest(), "{what}: same build, same digest");
    differ(&mut b);
    assert_ne!(a.digest(), b.digest(), "{what}: the digest must see it");
}

#[test]
fn the_digest_covers_hull_and_field_geometry_targets_and_pending_trigger_exits() {
    let hull = |scale: i32| {
        let mut points = Vec::new();
        for x in [-1, 1] {
            for y in [-1, 1] {
                for z in [-1, 1] {
                    points.push(Vec3::from_ints(x * scale, y, z));
                }
            }
        }
        Shape::Convex(Arc::new(ConvexHull::from_points(&points).unwrap()))
    };
    digest_sees(
        "hull vertices",
        |w| {
            let b = w.create_body(&BodyDesc::dynamic());
            w.create_collider(b, &ColliderDesc::new(hull(1))).unwrap();
        },
        |w| {
            let b = w.create_body(&BodyDesc::dynamic());
            w.create_collider(b, &ColliderDesc::new(hull(2))).unwrap();
        },
    );
    let field = |top: i32| {
        Shape::HeightField(Arc::new(
            HeightField::new(
                2,
                2,
                Vec3::splat(Fixed::ONE),
                vec![Fixed::ZERO, Fixed::ZERO, Fixed::ZERO, Fixed::from_int(top)],
            )
            .unwrap(),
        ))
    };
    digest_sees(
        "height samples",
        |w| {
            let b = w.create_body(&BodyDesc::fixed());
            w.create_collider(b, &ColliderDesc::new(field(1))).unwrap();
        },
        |w| {
            let b = w.create_body(&BodyDesc::fixed());
            w.create_collider(b, &ColliderDesc::new(field(2))).unwrap();
        },
    );
    digest_sees(
        "kinematic target",
        |w| {
            w.create_body(&BodyDesc::kinematic());
        },
        |w| {
            let (b, _) = w.bodies().next().unwrap();
            w.set_kinematic_target(b, Transform3::from_translation(Vec3::from_ints(1, 0, 0)));
        },
    );
    // A collider removed while inside a sensor leaves its exit to be reported next step.
    let overlapping = |w: &mut World| {
        let zone = w.create_body(&BodyDesc::fixed());
        w.create_collider(zone, &ColliderDesc::sphere(Fixed::from_int(2)).as_sensor())
            .unwrap();
        let ball = w.create_body(&BodyDesc::kinematic());
        w.create_collider(ball, &ColliderDesc::sphere(Fixed::ONE))
            .unwrap();
        w.step(dt());
        assert_eq!(w.trigger_events().len(), 1, "the ball entered the zone");
    };
    digest_sees("pending trigger exit", overlapping, |w| {
        let (ball, _) = w.bodies().nth(1).unwrap();
        let collider = w.body_colliders(ball)[0];
        w.remove_collider(collider);
    });
    let mut w = World::new(WorldConfig::default());
    overlapping(&mut w);
    let (ball, _) = w.bodies().nth(1).unwrap();
    let collider = w.body_colliders(ball)[0];
    w.remove_collider(collider);
    w.step(dt());
    let exit = w.trigger_events()[0];
    assert!(!exit.entered);
    assert_eq!(exit.other, collider);
}

#[test]
fn joint_creation_refuses_one_body_twice_and_dead_bodies() {
    let mut world = World::new(WorldConfig::default());
    let a = world.create_body(&BodyDesc::dynamic());
    let b = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(2, 0, 0)));
    assert_eq!(
        world
            .create_joint(&JointDesc::new(a, a, JointKind::Fixed))
            .err(),
        Some(RigidError::SameBody)
    );
    world.remove_body(b);
    let desc = JointDesc::new(a, b, JointKind::Fixed);
    // A world frame cannot be placed on a dead body: the frames stay as they were.
    let placed = desc.at_world(
        &world,
        Transform3::from_translation(Vec3::from_ints(1, 0, 0)),
    );
    assert_eq!(placed.frame_a, Transform3::IDENTITY);
    assert_eq!(
        world.create_joint(&placed).err(),
        Some(RigidError::StaleBody)
    );
}
