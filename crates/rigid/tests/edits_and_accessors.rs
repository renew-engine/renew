//! What the world's edit calls do to the simulation, and what the accessors report back.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use renew_fixed::{Fixed, Mat3, Quat, Transform3, Vec3};
use renew_rigid::{
    AxisLocks, BodyDesc, BodyHandle, BodyKind, ColliderDesc, ColliderHandle, Combine, Filter,
    JointDesc, JointHandle, JointKind, MassProperties, Material, RigidError, Shape, World,
    WorldConfig,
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

fn ground(world: &mut World) -> (BodyHandle, ColliderHandle) {
    let g = world.create_body(&BodyDesc::fixed());
    let c = world.create_collider(g, &ColliderDesc::plane()).unwrap();
    (g, c)
}

fn ball(world: &mut World, at: Vec3) -> (BodyHandle, ColliderHandle) {
    let b = world.create_body(&BodyDesc::dynamic().at(at));
    let c = world
        .create_collider(b, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    (b, c)
}

#[test]
fn body_settings_given_at_creation_are_reported_back() {
    let mut world = World::new(WorldConfig::default());
    let locks = AxisLocks::LIN_X.union(AxisLocks::ANG_Z);
    let body = world.create_body(
        &BodyDesc::dynamic()
            .with_user_data(0xDEAD_BEEF)
            .with_locks(locks)
            .with_gravity_scale(f(1, 2))
            .with_ccd(true)
            .with_damping(f(1, 10), f(2, 10)),
    );
    let c0 = world
        .create_collider(body, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    let c1 = world
        .create_collider(
            body,
            &ColliderDesc::sphere(Fixed::HALF)
                .at(Transform3::from_translation(Vec3::from_ints(1, 0, 0))),
        )
        .unwrap();
    assert!(world.set_velocity_limits(body, Fixed::from_int(3), -Fixed::ONE));

    let b = world.body(body).unwrap();
    assert_eq!(b.user_data(), 0xDEAD_BEEF);
    assert_eq!(b.locks(), locks);
    assert_eq!(b.gravity_scale(), f(1, 2));
    assert!(b.ccd());
    assert_eq!(b.damping(), (f(1, 10), f(2, 10)));
    assert_eq!(
        b.velocity_limits(),
        (Fixed::from_int(3), Fixed::ZERO),
        "a negative cap is taken as no cap"
    );
    assert_eq!(b.colliders(), &[c0, c1]);
    assert!(!world.set_velocity_limits(BodyHandle::INVALID, Fixed::ONE, Fixed::ONE));
}

#[test]
fn velocity_at_a_point_adds_the_spin_about_the_centre_of_mass() {
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::from_ints(5, 0, 0))
            .with_velocity(Vec3::from_ints(1, 0, 0), Vec3::from_ints(0, 2, 0)),
    );
    let b = world.body(body).unwrap();
    // v + w x r with r = +X: (1, 0, 0) + (0, 2, 0) x (1, 0, 0) = (1, 0, -2).
    assert_eq!(
        b.velocity_at_point(Vec3::from_ints(6, 0, 0)),
        Vec3::from_ints(1, 0, -2)
    );
    // At the centre of mass only the linear velocity is left.
    assert_eq!(
        b.velocity_at_point(b.center_of_mass()),
        Vec3::from_ints(1, 0, 0)
    );
}

#[test]
fn bodies_that_are_not_dynamic_report_no_mass() {
    let mut world = World::new(WorldConfig::default());
    let moving = world.create_body(&BodyDesc::kinematic());
    world
        .create_collider(moving, &ColliderDesc::sphere(Fixed::ONE))
        .unwrap();
    let fixed = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(fixed, &ColliderDesc::sphere(Fixed::ONE))
        .unwrap();
    for body in [moving, fixed] {
        let b = world.body(body).unwrap();
        assert_eq!(b.mass(), Fixed::ZERO);
        assert_eq!(b.mass_fine().to_bits(), 0);
        assert_eq!(b.inverse_mass(), Fixed::ZERO);
    }
}

#[test]
fn locking_an_axis_after_creation_stops_motion_along_it() {
    let mut world = World::new(WorldConfig::default());
    world.config_mut().gravity = Vec3::ZERO;
    let (body, _) = ball(&mut world, Vec3::ZERO);
    assert!(world.set_locks(body, AxisLocks::LIN_X));
    assert_eq!(world.body(body).unwrap().locks(), AxisLocks::LIN_X);
    world.apply_impulse(body, Vec3::from_ints(500, 500, 0));
    settle(&mut world, 30);
    let p = world.body(body).unwrap().position();
    assert_eq!(p.x, Fixed::ZERO, "locked axis stays put");
    assert!(
        p.y > Fixed::ONE / Fixed::from_int(4),
        "free axis moves: {}",
        p.y.to_f32()
    );

    assert!(world.set_ccd(body, true));
    assert!(world.body(body).unwrap().ccd());
    assert!(!world.set_locks(BodyHandle::INVALID, AxisLocks::NONE));
}

#[test]
fn user_data_and_sleep_edits_follow_their_contracts() {
    let mut world = World::new(WorldConfig::default());
    world.config_mut().gravity = Vec3::ZERO;
    let (body, _) = ball(&mut world, Vec3::ZERO);
    world.set_linear_velocity(body, Vec3::from_ints(2, 0, 0));
    assert!(world.put_to_sleep(body));
    let b = world.body(body).unwrap();
    assert!(b.is_sleeping());
    assert_eq!(b.linear_velocity(), Vec3::ZERO, "sleep drops the velocity");

    // User data is bookkeeping, not an edit: the body stays asleep.
    assert!(world.set_user_data(body, 42));
    assert_eq!(world.body(body).unwrap().user_data(), 42);
    assert!(world.body(body).unwrap().is_sleeping());
    assert!(!world.set_user_data(BodyHandle::INVALID, 1));

    // Only dynamic bodies sleep on request.
    let (fixed, _) = ground(&mut world);
    assert!(!world.put_to_sleep(fixed));
    assert!(!world.put_to_sleep(BodyHandle::INVALID));
    let _ = fixed;
}

#[test]
fn stale_handles_are_refused_by_every_edit() {
    let mut world = World::new(WorldConfig::default());
    let (body, collider) = ball(&mut world, Vec3::ZERO);
    assert!(world.remove_body(body));
    assert!(!world.set_position(body, Vec3::ZERO));
    assert!(!world.set_rotation(body, Quat::IDENTITY));
    assert!(!world.set_mass_properties(body, None));
    assert!(!world.set_collider_material(collider, Material::default()));
    assert!(!world.set_collider_filter(collider, Filter::ALL));
    assert!(world.collider_world_pose(collider).is_none());
    assert!(world.collider_aabb(collider).is_none());
    assert!(!world.remove_joint(JointHandle::INVALID));
    assert_eq!(BodyHandle::default(), BodyHandle::INVALID);
    assert_eq!(ColliderHandle::default(), ColliderHandle::INVALID);
    assert_eq!(JointHandle::default(), JointHandle::INVALID);
}

#[test]
fn a_collider_reports_what_it_was_built_with() {
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(&BodyDesc::kinematic().at(Vec3::from_ints(0, 2, 0)));
    let material = Material {
        friction: f(3, 10),
        restitution: f(7, 10),
        friction_combine: Combine::Min,
        restitution_combine: Combine::Max,
        rolling_resistance: f(1, 100),
        spinning_resistance: f(2, 100),
    };
    let local = Transform3::from_translation(Vec3::from_ints(1, 0, 0));
    let mut desc = ColliderDesc::cuboid(Vec3::splat(Fixed::HALF))
        .at(local)
        .with_density(Fixed::from_int(7))
        .with_material(material)
        .with_filter(Filter::new(2, 6))
        .with_user_data(99)
        .as_sensor();
    desc = desc.with_group(5);
    let handle = world.create_collider(body, &desc).unwrap();
    let c = world.collider(handle).unwrap();
    assert!(matches!(c.shape(), Shape::Box { .. }));
    assert_eq!(c.local(), local);
    assert_eq!(c.world_pose().translation, Vec3::from_ints(1, 2, 0));
    assert_eq!(world.collider_world_pose(handle), Some(c.world_pose()));
    // The world box is the shape's box, padded by a few raw units against rounding.
    let tight = f(1, 1000);
    assert!(near(c.aabb().min.x, Fixed::HALF, tight) && c.aabb().min.x <= Fixed::HALF);
    assert!(near(c.aabb().min.y, f(3, 2), tight) && c.aabb().min.y <= f(3, 2));
    assert!(near(c.aabb().max.x, f(3, 2), tight) && c.aabb().max.x >= f(3, 2));
    assert!(near(c.aabb().max.y, f(5, 2), tight) && c.aabb().max.y >= f(5, 2));
    assert_eq!(world.collider_aabb(handle), Some(c.aabb()));
    assert_eq!(c.material(), material);
    assert_eq!(c.filter(), Filter::new(2, 6));
    assert!(c.is_sensor());
    assert_eq!(c.user_data(), 99);
    assert_eq!(c.density(), Fixed::from_int(7));
    assert_eq!(c.group(), 5);
    let listed: Vec<ColliderHandle> = world.colliders().map(|(h, _)| h).collect();
    assert_eq!(listed, vec![handle]);
}

#[test]
fn combine_rules_pick_the_stronger_rule_of_the_two_surfaces() {
    let (a, b) = (f(2, 10), f(6, 10));
    assert!(near(
        Combine::Average.apply(Combine::Average, a, b),
        f(4, 10),
        Fixed::from_bits(1)
    ));
    assert_eq!(Combine::Min.apply(Combine::Average, a, b), a);
    assert_eq!(
        Combine::Average.apply(Combine::Multiply, a, b),
        a * b,
        "multiply outranks average and min"
    );
    assert_eq!(Combine::Multiply.apply(Combine::Max, a, b), b);
    assert_eq!(
        Combine::Max.apply(Combine::Min, a, b),
        b,
        "order does not matter"
    );
}

/// A box sliding on the ground slows at the rate of the friction it is given.
fn slide_speed_after(material_change: Option<Material>) -> Fixed {
    let mut world = World::new(WorldConfig::default());
    let (_, _) = ground(&mut world);
    let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(
        Fixed::ZERO,
        Fixed::HALF,
        Fixed::ZERO,
    )));
    let slick = Material {
        friction: Fixed::ZERO,
        friction_combine: Combine::Min,
        ..Material::default()
    };
    let collider = world
        .create_collider(
            body,
            &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).with_material(slick),
        )
        .unwrap();
    // A second body resting elsewhere: its pair with the ground is not the edited one.
    ball(
        &mut world,
        Vec3::new(Fixed::from_int(-20), Fixed::HALF, Fixed::ZERO),
    );
    settle(&mut world, 10);
    world.set_linear_velocity(body, Vec3::from_ints(4, 0, 0));
    settle(&mut world, 2);
    if let Some(m) = material_change {
        // Edited while the pair is in contact: the stored pair must take the new value.
        assert!(world.set_collider_material(collider, m));
    }
    settle(&mut world, 30);
    world.body(body).unwrap().linear_velocity().x
}

#[test]
fn changing_a_material_mid_contact_changes_the_friction_at_once() {
    let frictionless = slide_speed_after(None);
    assert!(
        near(frictionless, Fixed::from_int(4), f(1, 20)),
        "no friction keeps the speed: {}",
        frictionless.to_f32()
    );
    let grippy = Material {
        friction: Fixed::ONE,
        friction_combine: Combine::Max,
        ..Material::default()
    };
    let slowed = slide_speed_after(Some(grippy));
    // mu g t = 1 * 9.81 * 0.5 s ~ 4.9 m/s of braking: the box stops.
    assert!(
        slowed < f(1, 10),
        "friction 1 brings it to rest within half a second: {}",
        slowed.to_f32()
    );
}

#[test]
fn a_filter_change_lets_a_body_fall_through_what_held_it() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let (body, collider) = ball(&mut world, Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO));
    settle(&mut world, 30);
    assert!(near(
        world.body(body).unwrap().position().y,
        Fixed::HALF,
        f(2, 100)
    ));
    assert!(world.set_collider_filter(collider, Filter::new(1, 0)));
    settle(&mut world, 30);
    // Half a second of free fall from rest is g t^2 / 2 = 1.23 m.
    assert!(
        world.body(body).unwrap().position().y < -Fixed::HALF,
        "masked out of everything, it drops through the ground"
    );
}

#[test]
fn removing_the_ground_collider_lets_a_resting_body_fall() {
    let mut world = World::new(WorldConfig::default());
    let (_, floor) = ground(&mut world);
    let (body, _) = ball(&mut world, Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO));
    settle(&mut world, 60);
    assert!(world.body(body).unwrap().is_sleeping());
    assert!(world.remove_collider(floor));
    settle(&mut world, 30);
    assert!(
        world.body(body).unwrap().position().y < Fixed::ZERO,
        "the static collider is gone from the tree: {}",
        world.body(body).unwrap().position().y.to_f32()
    );
}

#[test]
fn changing_body_kind_moves_it_between_static_and_moving() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let (body, _) = ball(
        &mut world,
        Vec3::new(Fixed::ZERO, Fixed::from_int(3), Fixed::ZERO),
    );
    world.set_linear_velocity(body, Vec3::from_ints(1, 0, 0));
    // Dynamic to kinematic does not cross the static line: it keeps its velocity.
    assert!(world.set_body_kind(body, BodyKind::Kinematic));
    assert_eq!(
        world.body(body).unwrap().linear_velocity(),
        Vec3::from_ints(1, 0, 0)
    );
    // To static: frozen, and in the static tree.
    assert!(world.set_body_kind(body, BodyKind::Static));
    assert_eq!(world.body(body).unwrap().linear_velocity(), Vec3::ZERO);
    let start = world.body(body).unwrap().position();
    settle(&mut world, 10);
    assert_eq!(world.body(body).unwrap().position(), start);
    // A dynamic ball dropped on it now rests on it.
    let (top, _) = ball(
        &mut world,
        Vec3::new(Fixed::ZERO, Fixed::from_int(5), Fixed::ZERO),
    );
    settle(&mut world, 120);
    assert!(
        near(
            world.body(top).unwrap().position().y,
            Fixed::from_int(4),
            f(3, 100)
        ),
        "rests on the frozen ball: {}",
        world.body(top).unwrap().position().y.to_f32()
    );
    // And back to dynamic: it falls to the ground.
    assert!(world.set_body_kind(body, BodyKind::Dynamic));
    settle(&mut world, 120);
    assert!(near(
        world.body(body).unwrap().position().y,
        Fixed::HALF,
        f(3, 100)
    ));
}

#[test]
fn removing_a_body_forgets_its_joints_and_its_collision_exceptions() {
    let mut world = World::new(WorldConfig::default());
    let (floor, _) = ground(&mut world);
    let (a, _) = ball(&mut world, Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO));
    let (b, _) = ball(
        &mut world,
        Vec3::new(Fixed::ZERO, Fixed::from_int(2), Fixed::ZERO),
    );
    assert!(!world.set_bodies_collide(a, a, false), "a body with itself");
    assert!(world.set_bodies_collide(a, b, false));
    assert!(
        world.set_bodies_collide(a, b, false),
        "repeating is harmless"
    );
    let joint = world
        .create_joint(&JointDesc::new(floor, b, JointKind::Fixed))
        .unwrap();
    assert_eq!(world.joints().count(), 1);
    let before = world.digest();

    assert!(world.remove_body(b));
    assert!(world.joint(joint).is_none(), "the joint went with its body");
    assert_eq!(world.joints().count(), 0);
    assert_ne!(world.digest(), before);

    // A new body in the freed slot collides with `a` again: the exception was forgotten.
    let (c, _) = ball(
        &mut world,
        Vec3::new(Fixed::ZERO, Fixed::from_int(2), Fixed::ZERO),
    );
    assert_eq!(c.index(), b.index(), "the slot is reused");
    settle(&mut world, 120);
    assert!(
        near(world.body(c).unwrap().position().y, f(3, 2), f(3, 100)),
        "rests on top of a: {}",
        world.body(c).unwrap().position().y.to_f32()
    );
    // Turning collision back on for a pair that was never off is accepted, and they
    // still collide.
    assert!(world.set_bodies_collide(a, c, true));
    settle(&mut world, 30);
    assert!(near(
        world.body(c).unwrap().position().y,
        f(3, 2),
        f(3, 100)
    ));
}

#[test]
fn a_mass_override_replaces_and_restores_the_shape_mass() {
    let mut world = World::new(WorldConfig::default());
    let (body, _) = ball(&mut world, Vec3::ZERO);
    let natural = world.body(body).unwrap().mass();
    let props = MassProperties {
        mass: Fixed::from_int(3),
        local_center: Vec3::from_ints(0, 1, 0),
        inertia: Mat3::IDENTITY,
    };
    assert!(world.set_mass_properties(body, Some(props)));
    assert_eq!(world.body(body).unwrap().mass(), Fixed::from_int(3));
    assert_eq!(
        world.body(body).unwrap().local_center_of_mass(),
        Vec3::from_ints(0, 1, 0)
    );
    // The override is state: two worlds differing only in it hash differently.
    let mut plain = World::new(WorldConfig::default());
    let (other, _) = ball(&mut plain, Vec3::ZERO);
    let _ = other;
    assert_ne!(world.digest(), plain.digest());
    assert!(world.set_mass_properties(body, None));
    assert_eq!(world.body(body).unwrap().mass(), natural);
}

#[test]
fn errors_say_what_went_wrong() {
    let all = [
        RigidError::StaleBody,
        RigidError::StaleCollider,
        RigidError::StaleJoint,
        RigidError::InvalidShape,
        RigidError::ShapeNeedsStaticBody,
        RigidError::DegenerateHull,
        RigidError::InvalidMesh,
        RigidError::InvalidHeightField,
        RigidError::SameBody,
        RigidError::InvalidFigure,
    ];
    let text: Vec<String> = all.iter().map(ToString::to_string).collect();
    assert_eq!(text[0], "the body handle does not name a live body");
    assert_eq!(text[8], "a joint needs two different bodies");
    assert!(text[4].contains("static or kinematic"));
    for (i, a) in text.iter().enumerate() {
        for b in &text[i + 1..] {
            assert_ne!(a, b, "each error reads differently");
        }
    }
    let boxed: Box<dyn std::error::Error> = Box::new(RigidError::InvalidMesh);
    assert!(boxed.to_string().contains("mesh"));
}

#[test]
fn a_default_world_is_a_world_with_the_default_configuration() {
    let a = World::default();
    let b = World::new(WorldConfig::default());
    assert_eq!(a.digest(), b.digest());
    assert_eq!(a.config().substeps, WorldConfig::default().substeps);
}
