//! Public simulation contracts at the boundary between two consecutive steps.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    reason = "short handles in small scenes, setup must succeed"
)]
use renew_fixed::{Angle, Fixed, Vec2};
use renew_rigid2d::{
    BodyDesc, BodyHandle, BodyKind, ChainDesc, ChainHandle, CharacterMover, Combine, ContactHooks,
    Filter, Geometry, JointDesc, JointHandle, JointKind, Limit, Material, Motor, MoverConfig,
    Polygon, QueryFilter, Rigid2dError as Error, ShapeDesc, ShapeHandle, Spring, World,
};
const ONE: Fixed = Fixed::ONE;
const ZERO: Fixed = Fixed::ZERO;
const HALF: Fixed = Fixed::HALF;
const ORIGIN: Vec2 = Vec2::ZERO;
fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}
fn block(world: &mut World, pos: Vec2) -> (BodyHandle, ShapeHandle) {
    let body = world.create_body(&BodyDesc::dynamic().at(pos));
    let shape = world
        .create_shape(body, &ShapeDesc::rect(HALF, HALF))
        .unwrap();
    (body, shape)
}
#[test]
fn mass_overrides_density_and_torque_are_about_the_center() {
    let mut world = World::default();
    let body = world.create_body(
        &BodyDesc::dynamic()
            .with_damping(ONE, HALF)
            .with_gravity_scale(HALF)
            .with_fixed_rotation(true)
            .with_user_data(7),
    );
    let s = world
        .create_shape(body, &ShapeDesc::rect(HALF, HALF))
        .unwrap();
    let b = world.body(body).unwrap();
    assert_eq!(b.damping(), (ONE, HALF));
    assert_eq!(b.gravity_scale(), HALF);
    assert!(b.fixed_rotation());
    assert_eq!(b.user_data(), 7);
    assert_eq!(b.sleep_time(), ZERO);
    assert_eq!(b.inverse_mass().to_fixed(), ONE);
    let mut mass = b.mass_data();
    assert_eq!(mass.mass, ONE);
    assert!(world.set_fixed_rotation(body, false));
    assert!(world.set_gravity_scale(body, ZERO));
    assert!(world.set_damping(body, ZERO, ZERO));
    assert!(world.set_bullet(body, true));
    assert!(world.set_user_data(body, 8));
    assert!(world.set_sleep_enabled(body, false));
    assert!(world.set_sleep_threshold(body, -ONE));
    mass.mass = Fixed::from_int(2);
    mass.center = Vec2::X;
    mass.rotational_inertia = ONE;
    assert!(world.set_mass_data(body, Some(mass)));
    let b = world.body(body).unwrap();
    assert_eq!(b.mass_data(), mass);
    assert_eq!(b.center_of_mass(), Vec2::X);
    assert_eq!(b.user_data(), 8);
    assert!(b.is_bullet() && !b.sleep_enabled());
    assert_eq!(b.damping(), (ZERO, ZERO));
    assert!(world.apply_linear_impulse(body, Vec2::Y, ORIGIN, true));
    assert_eq!(world.body(body).unwrap().angular_velocity(), -ONE);
    assert!(world.apply_angular_impulse(body, ONE, true));
    assert_eq!(world.body(body).unwrap().angular_velocity(), ZERO);
    assert!(world.apply_force(body, Vec2::Y, ORIGIN, true));
    assert!(world.apply_force_to_center(body, Vec2::Y, true));
    assert!(world.apply_torque(body, ONE, true));
    world.step(dt());
    let b = world.body(body).unwrap();
    assert_eq!(b.angular_velocity(), ZERO);
    assert!(b.linear_velocity().y > HALF);
    assert!(world.set_angular_velocity(body, ONE));
    assert!(world.set_fixed_rotation(body, true));
    assert_eq!(world.body(body).unwrap().angular_velocity(), ZERO);
    assert!(world.set_mass_data(body, None));
    assert!(world.set_shape_density(s, HALF));
    assert_eq!(world.body(body).unwrap().mass(), HALF);
    assert!(!world.set_shape_density(s, Fixed::MAX));
    assert_eq!(world.shape(s).unwrap().density(), HALF);
    mass.mass = Fixed::MAX;
    assert!(!world.set_mass_data(body, Some(mass)));
    assert_eq!(world.body(body).unwrap().mass(), HALF);
}
#[test]
fn rejected_mass_change_leaves_the_whole_island_asleep() {
    let mut w = World::default();
    let (a, _) = block(&mut w, ORIGIN);
    let (b, _) = block(&mut w, Vec2::X);
    w.create_joint(&JointDesc::new(a, b, JointKind::distance(ONE)))
        .unwrap();
    let mut mass = w.body(a).unwrap().mass_data();
    mass.mass = Fixed::from_int(2);
    assert!(w.set_mass_data(a, Some(mass)));
    assert!(w.set_awake(a, false));
    let mut control = w.clone();
    mass.mass = Fixed::MAX;
    assert!(!w.set_mass_data(a, Some(mass)));
    for h in [a, b] {
        assert!(!w.body(h).unwrap().is_awake());
    }
    assert_eq!(w.digest(), control.digest());
    w.step(dt());
    control.step(dt());
    assert_eq!(w.digest(), control.digest());
    assert!(w.set_mass_data(a, None));
    assert_eq!(w.body(a).unwrap().mass(), ONE);
    assert!(w.body(b).unwrap().is_awake());
}

#[test]
fn rejected_mass_change_preserves_spin_and_velocity() {
    let mut w = World::default();
    let (body, _) = block(&mut w, ORIGIN);
    assert!(w.set_angular_velocity(body, ONE));
    let mut invalid = w.body(body).unwrap().mass_data();
    invalid.mass = Fixed::MAX;
    invalid.rotational_inertia = ZERO;
    invalid.center = Vec2::X;
    let before = w.digest();
    assert!(!w.set_mass_data(body, Some(invalid)));
    assert_eq!(w.body(body).unwrap().angular_velocity(), ONE);
    assert_eq!(w.digest(), before);
    invalid.mass = ONE;
    invalid.rotational_inertia = Fixed::MAX;
    assert!(!w.set_mass_data(body, Some(invalid)));
    assert_eq!(w.digest(), before);
}

#[test]
fn removed_shapes_bodies_and_links_stay_stale_after_reuse() {
    let mut w = World::default();
    let (a, s) = block(&mut w, ORIGIN);
    let (b, _) = block(&mut w, Vec2::X);
    let jd = JointDesc::new(a, b, JointKind::weld());
    let joint = w.create_joint(&jd).unwrap();
    let desc = ChainDesc::looped(vec![ORIGIN, Vec2::X, Vec2::Y]);
    let chain = w.create_chain(a, &desc).unwrap();
    assert_eq!(w.body_count(), 2);
    assert_eq!(w.body(a).unwrap().joints(), [joint]);
    assert!(w.remove_body(a));
    assert_eq!(w.body_count(), 1);
    assert_eq!(w.shapes().count(), 1);
    assert_eq!(w.joints().count(), 0);
    let (c, _) = block(&mut w, ORIGIN);
    assert_ne!(a, c);
    assert!(!w.remove_body(a));
    assert!(!w.set_user_data(a, 9));
    assert!(!w.set_transform(a, ORIGIN, Angle::ZERO));
    assert!(!w.set_body_kind(a, BodyKind::Static));
    assert!(!w.set_awake(a, false));
    assert!(!w.set_fixed_rotation(a, false));
    assert!(!w.set_mass_data(a, None));
    assert!(!w.apply_torque(a, ONE, true));
    assert!(!w.remove_shape(s));
    assert!(!w.set_shape_density(s, ONE));
    assert!(!w.set_shape_material(s, Material::default()));
    assert!(!w.set_shape_filter(s, Filter::default()));
    assert!(!w.remove_chain(chain));
    assert!(!w.remove_joint(joint));
    assert!(w.joint_mut(joint).is_none());
    assert_eq!(
        w.create_shape(a, &ShapeDesc::circle(ONE)),
        Err(Error::StaleBody)
    );
    assert_eq!(w.create_chain(a, &desc), Err(Error::StaleBody));
    assert_eq!(
        w.create_joint(&jd.at_world(&w, ORIGIN)),
        Err(Error::StaleBody)
    );
    assert_eq!(w.body(c).unwrap().user_data(), 0);
}
#[test]
fn chains_own_their_segments_and_require_nonzero_edges() {
    let mut w = World::default();
    let g = w.create_body(&BodyDesc::fixed());
    assert!(w.set_awake(g, false));
    assert!(w.apply_torque(g, ONE, true));
    assert!(w.set_body_kind(g, BodyKind::Static));
    assert!(!w.set_kinematic_target(g, Vec2::X, Angle::ZERO, ZERO));
    assert!(w.set_kinematic_target(g, Vec2::X, Angle::ZERO, ONE));
    assert_eq!(w.body(g).unwrap().linear_velocity(), ORIGIN);
    assert_eq!(
        w.create_chain(g, &ChainDesc::looped(vec![ORIGIN, Vec2::X])),
        Err(Error::InvalidChain)
    );
    assert_eq!(
        w.create_chain(g, &ChainDesc::open(vec![ORIGIN, ORIGIN])),
        Err(Error::InvalidChain)
    );
    let filter = Filter::new(8, 1);
    let material = Material {
        friction: HALF,
        ..Material::default()
    };
    let chain = w
        .create_chain(
            g,
            &ChainDesc::looped(vec![ORIGIN, Vec2::X, Vec2::Y])
                .with_filter(filter)
                .with_material(material),
        )
        .unwrap();
    let handles = w.chain_shapes(chain).to_vec();
    assert_eq!(handles.len(), 3);
    for h in handles {
        let s = w.shape(h).unwrap();
        assert_eq!(s.chain(), Some(chain));
        assert_eq!(s.filter(), filter);
        assert_eq!(s.material(), material);
        assert!(!w.remove_shape(h));
    }
    assert!(w.remove_chain(chain));
    assert_eq!(w.shapes().count(), 0);
}
#[test]
fn filters_update_the_broadphase_and_end_contacts() {
    struct Keep;
    impl ContactHooks for Keep {}
    let mut w = World::default();
    let floor = w.create_body(&BodyDesc::fixed());
    let a = w
        .create_shape(
            floor,
            &ShapeDesc::capsule(Vec2::from_ints(-3, 0), Vec2::from_ints(3, 0), HALF)
                .with_pre_solve(true),
        )
        .unwrap();
    let b = w.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::Y)
            .with_velocity(-Vec2::Y, -ONE),
    );
    let ball = w
        .create_shape(b, &ShapeDesc::circle(HALF).with_user_data(45))
        .unwrap();
    assert_eq!(w.shape(ball).unwrap().user_data(), 45);
    assert!(!w.shape(ball).unwrap().is_sensor());
    assert_eq!(w.shape_aabb(ball), Some(w.shape(ball).unwrap().aabb()));
    w.step_with_hooks(dt(), &mut Keep);
    let contact = w
        .contacts()
        .find(renew_rigid2d::ContactView::is_touching)
        .unwrap();
    assert_eq!(contact.normal(), contact.manifold().normal);
    assert_eq!(contact.points().len(), 1);
    assert_eq!(contact.body_a(), w.shape(contact.shape_a()).unwrap().body());
    assert_eq!(contact.body_b(), w.shape(contact.shape_b()).unwrap().body());
    let point = &contact.points()[0];
    assert!(point.approach_speed() > ZERO);
    assert!(point.normal_impulse() >= ZERO);
    assert!(point.total_normal_impulse() > ZERO);
    assert!(point.tangent_impulse().abs() <= point.total_normal_impulse());
    let material = Material {
        friction: ZERO,
        restitution: HALF,
        ..Material::default()
    };
    assert!(w.set_shape_material(ball, material));
    assert_eq!(w.shape(ball).unwrap().material(), material);
    assert!(w.set_shape_filter(ball, Filter::new(2, 0)));
    let mut hits = Vec::new();
    w.overlap_point(
        w.body(b).unwrap().position(),
        &QueryFilter::default().with_mask(2),
        &mut hits,
    );
    assert_eq!(hits, [ball]);
    w.step(dt());
    assert_eq!(w.contacts().count(), 0);
    assert_eq!(w.contact_end_events().len(), 1);
    assert!(w.set_shape_filter(ball, Filter::default()));
    w.set_transform(b, Vec2::Y, Angle::ZERO);
    w.step(dt());
    assert!(w.contacts().any(|c| c.is_touching()));
    assert!(w.remove_shape(a));
    assert_eq!(w.contacts().count(), 0);
}
// Recycle a slot before or after the overlap. Both worlds end up with the
// same vacant slots, but the next step names different retired handles.
fn pending_end(zone: &ShapeDesc, recycle: fn(&mut World, BodyHandle), before: bool) -> World {
    let mut w = World::default();
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_shape(ground, zone).unwrap();
    if before {
        recycle(&mut w, ground);
    }
    let (body, _) = block(&mut w, ORIGIN);
    w.step(dt());
    assert!(w.remove_body(body));
    if !before {
        recycle(&mut w, ground);
    }
    w
}

fn recycle_shape(w: &mut World, ground: BodyHandle) {
    let shape = w.create_shape(ground, &ShapeDesc::circle(ONE)).unwrap();
    assert!(w.remove_shape(shape));
}

fn recycle_body(w: &mut World, _: BodyHandle) {
    let body = w.create_body(&BodyDesc::dynamic());
    assert!(w.remove_body(body));
}

#[test]
fn digest_remembers_inertia_while_rotation_is_locked() {
    let mut a = World::default();
    let (body, _) = block(&mut a, ORIGIN);
    assert!(a.set_fixed_rotation(body, true));
    let mut b = a.clone();
    let mut mass = a.body(body).unwrap().mass_data();
    mass.rotational_inertia = ONE;
    assert!(a.set_mass_data(body, Some(mass)));
    mass.rotational_inertia = Fixed::from_int(2);
    assert!(b.set_mass_data(body, Some(mass)));
    let locked = (a.digest(), b.digest());
    for w in [&mut a, &mut b] {
        assert_eq!(w.body(body).unwrap().rotational_inertia(), ZERO);
        assert!(w.set_fixed_rotation(body, false));
        assert!(w.apply_angular_impulse(body, ONE, true));
        w.step(dt());
    }
    assert_eq!(a.body(body).unwrap().angular_velocity(), ONE);
    assert_eq!(b.body(body).unwrap().angular_velocity(), HALF);
    assert_ne!(locked.0, locked.1);
}

#[test]
fn digest_remembers_mass_and_centre_while_static() {
    let mut original = World::default();
    let (body, _) = block(&mut original, ORIGIN);
    let mass = original.body(body).unwrap().mass_data();
    assert!(original.set_mass_data(body, Some(mass)));
    for change_centre in [false, true] {
        let mut a = original.clone();
        let mut b = original.clone();
        let mut other = mass;
        if change_centre {
            other.center = Vec2::X;
        } else {
            other.mass = Fixed::from_int(2);
        }
        assert!(b.set_mass_data(body, Some(other)));
        for w in [&mut a, &mut b] {
            assert!(w.set_body_kind(body, BodyKind::Static));
        }
        let inactive = (a.digest(), b.digest());
        for w in [&mut a, &mut b] {
            assert!(w.set_body_kind(body, BodyKind::Dynamic));
        }
        assert_eq!(a.body(body).unwrap().mass_data(), mass);
        assert_eq!(b.body(body).unwrap().mass_data(), other);
        assert_ne!(inactive.0, inactive.1);
    }
}

#[test]
fn digest_distinguishes_retired_handles_in_pending_contact_ends() {
    for recycle in [recycle_shape, recycle_body] {
        let zone = ShapeDesc::circle(ONE);
        let mut a = pending_end(&zone, recycle, true);
        let mut b = pending_end(&zone, recycle, false);
        let digests = (a.digest(), b.digest());
        a.step(dt());
        b.step(dt());
        assert_eq!(a.contact_end_events().len(), 1);
        assert_eq!(b.contact_end_events().len(), 1);
        assert_ne!(a.contact_end_events(), b.contact_end_events());
        assert_ne!(digests.0, digests.1);
        assert_eq!(a.digest(), b.digest());
    }
}

#[test]
fn digest_distinguishes_retired_handles_in_pending_sensor_exits() {
    for recycle in [recycle_shape, recycle_body] {
        let zone = ShapeDesc::circle(ONE).as_sensor();
        let mut a = pending_end(&zone, recycle, true);
        let mut b = pending_end(&zone, recycle, false);
        let digests = (a.digest(), b.digest());
        a.step(dt());
        b.step(dt());
        assert_eq!(a.sensor_end_events().len(), 1);
        assert_eq!(b.sensor_end_events().len(), 1);
        assert_ne!(a.sensor_end_events(), b.sensor_end_events());
        assert_ne!(digests.0, digests.1);
        assert_eq!(a.digest(), b.digest());
    }
}

#[test]
fn removing_sensors_and_visitors_balances_begin_events() {
    for remove_sensor in [false, true] {
        let mut w = World::default();
        let g = w.create_body(&BodyDesc::fixed());
        let sensor = w
            .create_shape(g, &ShapeDesc::circle(ONE).as_sensor())
            .unwrap();
        let (_, visitor) = block(&mut w, ORIGIN);
        w.step(dt());
        assert_eq!(w.sensor_overlaps(sensor).collect::<Vec<_>>(), [visitor]);
        assert_eq!(w.sensor_begin_events().len(), 1);
        assert!(w.remove_shape(if remove_sensor { sensor } else { visitor }));
        w.step(dt());
        assert_eq!(w.sensor_end_events().len(), 1);
        assert_eq!(w.sensor_overlaps(sensor).count(), 0);
    }
}
#[test]
fn shape_groups_and_material_priority() {
    let positive = Filter::new(1, 0).with_group(4);
    let negative = Filter::new(1, u32::MAX).with_group(-4);
    assert!(positive.should_collide(positive));
    assert!(!negative.should_collide(negative));
    assert!(!positive.should_collide(negative));
    for (rule, expected) in [
        (Combine::Average, Fixed::from_ratio(3, 4)),
        (Combine::Min, HALF),
        (Combine::Multiply, HALF),
        (Combine::Max, ONE),
    ] {
        assert_eq!(
            Combine::mix(HALF, rule, ONE, Combine::GeometricMean),
            expected
        );
    }
}
#[test]
fn sleeping_and_waking_traverses_joint_and_contact_neighbors() {
    let mut w = World::default();
    w.set_gravity(ORIGIN);
    assert_eq!(w.gravity(), ORIGIN);
    w.config_mut().substeps = 3;
    assert_eq!(w.config().substeps, 3);
    let (a, _) = block(&mut w, ORIGIN);
    let (b, _) = block(&mut w, Vec2::X);
    let (c, _) = block(&mut w, Vec2::from_ints(2, 0));
    w.create_joint(&JointDesc::new(b, c, JointKind::distance(ONE)))
        .unwrap();
    w.step(dt());
    assert_eq!(w.tick(), 1);
    assert_eq!(w.counters().bodies, 3);
    assert_eq!(w.counters().shapes, 3);
    assert_eq!(w.counters().joints, 1);
    assert_eq!(w.counters().contacts, 1);
    assert!(w.set_awake(a, false));
    for h in [a, b, c] {
        assert!(!w.body(h).unwrap().is_awake());
    }
    assert!(w.apply_force_to_center(a, Vec2::X, false));
    assert!(!w.body(a).unwrap().is_awake());
    assert!(w.apply_force_to_center(c, Vec2::X, true));
    for h in [a, b, c] {
        assert!(w.body(h).unwrap().is_awake());
    }
    assert!(w.set_awake(a, false));
    assert!(w.set_awake(a, true));
    assert!(w.body(c).unwrap().is_awake());
    assert!(w.set_body_kind(b, BodyKind::Kinematic));
    assert_eq!(w.body(b).unwrap().kind(), BodyKind::Kinematic);
    assert!(w.set_kinematic_target(b, Vec2::from_ints(2, 0), Angle::ZERO, HALF));
    assert_eq!(w.body(b).unwrap().linear_velocity(), Vec2::from_ints(2, 0));
}
#[test]
fn all_joint_kinds_survive_live_retuning_and_replay() {
    let spring = Spring::new(Fixed::from_int(3), HALF);
    for kind in [
        JointKind::motor(),
        JointKind::prismatic(Vec2::X),
        JointKind::revolute(),
        JointKind::wheel(Vec2::X),
        JointKind::distance(ONE),
        JointKind::weld(),
        JointKind::target(Vec2::Y, spring, ONE),
        JointKind::rope(ONE),
    ] {
        let mut w = World::default();
        let a = w.create_body(&BodyDesc::fixed());
        let (b, _) = block(&mut w, Vec2::X);
        let j = w
            .create_joint(
                &JointDesc::new(a, b, kind)
                    .with_reference_angle(Angle::ZERO)
                    .with_collision(true)
                    .with_user_data(82),
            )
            .unwrap();
        let link = w.joint_mut(j).unwrap();
        assert!(link.collide_connected);
        assert_eq!(link.user_data, 82);
        link.set_limit(Some(Limit::new(ZERO, HALF)));
        link.set_spring(Some(spring));
        link.set_motor(Some(Motor::new(ONE, ONE)));
        link.set_target(Vec2::from_ints(1, 1));
        let mut other = w.clone();
        for _ in 0..4 {
            w.step(dt());
            other.step(dt());
            assert_eq!(w.digest(), other.digest());
            assert_eq!(w.joint_translation(j), other.joint_translation(j));
            let x = w.joint(j).unwrap();
            let y = other.joint(j).unwrap();
            assert_eq!(x.constraint_force(), y.constraint_force());
            assert_eq!(x.constraint_torque(), y.constraint_torque());
            assert_eq!(x.motor_force(), y.motor_force());
        }
        let link = w.joint_mut(j).unwrap();
        link.set_motor(None);
        link.set_limit(None);
        link.set_spring(None);
        w.step(dt());
        assert_eq!(w.joints().count(), 1);
        assert!(w.remove_joint(j));
        assert_eq!(w.body(b).unwrap().joints(), []);
    }
}
#[test]
fn relocating_the_mover_clears_its_support() {
    let mut w = World::default();
    let g = w.create_body(&BodyDesc::fixed());
    let base = Polygon::new_box(ONE, HALF).transformed(-Vec2::Y, Angle::ZERO);
    assert_eq!(base.centroid(), -Vec2::Y);
    assert_eq!(base.radius(), ZERO);
    let shape = w
        .create_shape(g, &ShapeDesc::polygon(base).as_one_way())
        .unwrap();
    let floor = w.shape(shape).unwrap();
    assert!(floor.is_one_way());
    assert!(matches!(floor.geometry(), Geometry::Polygon(_)));
    assert_eq!(
        floor.geometry().aabb(w.body(g).unwrap().transform()),
        floor.aabb()
    );
    let mut mover = CharacterMover::new(MoverConfig::default(), Vec2::from_ints(0, 3));
    mover.config_mut().max_iterations = 8;
    assert_eq!(mover.config().max_iterations, 8);
    mover.move_and_slide(&w, Vec2::from_ints(0, -6), &mut Vec::new());
    assert!(mover.ground_normal().y > HALF);
    mover.set_position(Vec2::from_ints(-4, 1));
    assert_eq!(mover.position(), Vec2::from_ints(-4, 1));
    assert!(mover.ground_body().is_none());
}
#[test]
fn default_handles_and_diagnostics_are_specific() {
    assert_eq!(BodyHandle::default(), BodyHandle::INVALID);
    assert_eq!(ShapeHandle::default(), ShapeHandle::INVALID);
    assert_eq!(ChainHandle::default(), ChainHandle::INVALID);
    assert_eq!(JointHandle::default(), JointHandle::INVALID);
    for (e, word) in [
        (Error::InvalidShape, "size"),
        (Error::InvalidChain, "points"),
        (Error::InvalidJoint, "parameter"),
        (Error::StaleBody, "body"),
        (Error::StaleJoint, "joint"),
        (Error::StaleShape, "shape"),
        (Error::StaleChain, "chain"),
        (Error::SameBody, "different"),
        (Error::DegeneratePolygon, "polygon"),
    ] {
        assert!(e.to_string().contains(word));
    }
}

#[test]
fn positive_group_overrides_empty_masks_for_contacts_and_sensors() {
    let mut w = World::default();
    let group = Filter::new(0, 0).with_group(4);
    let g = w.create_body(&BodyDesc::fixed());
    let fixed = ShapeDesc::circle(HALF).with_filter(group);
    w.create_shape(g, &fixed).unwrap();
    let sensor = w
        .create_shape(g, &ShapeDesc::circle(ONE).with_filter(group).as_sensor())
        .unwrap();
    let b = w.create_body(&BodyDesc::dynamic().at(Vec2::Y));
    let ball = w.create_shape(b, &fixed).unwrap();
    w.step(dt());
    assert_eq!(
        w.contacts()
            .filter(renew_rigid2d::ContactView::is_touching)
            .count(),
        1
    );
    assert_eq!(w.sensor_overlaps(sensor).collect::<Vec<_>>(), [ball]);
    let mut visible = Vec::new();
    w.overlap_point(ORIGIN, &QueryFilter::ALL.with_sensors(true), &mut visible);
    assert_eq!(visible, []);
    assert!(w.set_shape_filter(ball, Filter::new(0, 0).with_group(3)));
    w.step(dt());
    assert_eq!(w.sensor_end_events().len(), 1);
    assert_eq!(w.contacts().count(), 0);
}

#[test]
fn continuous_capsule_against_masked_floor_uses_the_same_group_rule() {
    let mut w = World::default();
    let f = Filter::new(0, 0).with_group(4);
    let g = w.create_body(&BodyDesc::fixed());
    w.create_shape(g, &ShapeDesc::rect(ONE, HALF).with_filter(f))
        .unwrap();
    let b = w.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(0, 3))
            .as_bullet()
            .with_velocity(Vec2::from_ints(0, -400), ZERO),
    );
    w.create_shape(
        b,
        &ShapeDesc::capsule(-Vec2::X, Vec2::X, HALF).with_filter(f),
    )
    .unwrap();
    w.step(dt());
    assert_eq!(w.counters().continuous_hits, 1);
    assert!(w.body(b).unwrap().position().y > HALF);
}
#[test]
fn sleeping_neighbors_wake_on_contact_in_both_pair_orders() {
    for reversed in [false, true] {
        let mut w = World::default();
        let mut handles = Vec::new();
        for sleeping in [reversed, !reversed] {
            let mut desc = BodyDesc::dynamic();
            if sleeping {
                desc.awake = false;
            } else {
                desc = desc.at(Vec2::X).with_velocity(-Vec2::X, ZERO);
            }
            let h = w.create_body(&desc);
            w.create_shape(h, &ShapeDesc::rect(HALF, HALF)).unwrap();
            handles.push(h);
        }
        assert_eq!(w.bodies().filter(|(_, body)| body.is_awake()).count(), 1);
        w.step(ZERO);
        assert_eq!(w.tick(), 0);
        w.step(dt());
        assert!(handles.iter().all(|h| w.body(*h).unwrap().is_awake()));
    }
}
#[test]
fn filters_and_sensors_update_while_other_shapes_stay_in_contact() {
    let mut w = World::default();
    let floor = w.create_body(&BodyDesc::fixed());
    let fixed = w.create_shape(floor, &ShapeDesc::rect(ONE, HALF)).unwrap();
    let (a, sa) = block(&mut w, Vec2::Y);
    let (b, sb) = block(&mut w, Vec2::X + Vec2::Y);
    let sensor = w
        .create_shape(floor, &ShapeDesc::circle(Fixed::from_int(3)).as_sensor())
        .unwrap();
    let other = w
        .create_shape(floor, &ShapeDesc::circle(Fixed::from_int(2)).as_sensor())
        .unwrap();
    w.step(dt());
    assert_eq!(w.sensor_begin_events().len(), 4);
    let d = w.digest();
    assert!(w.set_shape_filter(sa, Filter::new(4, u32::MAX)));
    assert!(w.set_shape_material(other, Material::default()));
    assert!(w.set_shape_filter(other, Filter::new(0, 0)));
    assert_eq!(w.sensor_overlaps(sensor).collect::<Vec<_>>(), [sa, sb]);
    assert_ne!(d, w.digest());
    let h = w
        .create_joint(&JointDesc::new(a, b, JointKind::distance(ONE)))
        .unwrap();
    assert!(
        w.body_contacts(a)
            .all(|c| c.shape_a() == fixed || c.shape_b() == fixed)
    );
    assert!(w.set_transform(a, Vec2::Y, Angle::ZERO));
    assert!(w.set_body_kind(b, BodyKind::Static));
    assert!(w.set_body_kind(b, BodyKind::Dynamic));
    w.joint_mut(h).unwrap().kind = JointKind::revolute();
    let before_removal = w.digest();
    assert!(w.remove_shape(sensor));
    assert_ne!(w.digest(), before_removal);
    w.step(dt());
    assert_eq!(w.sensor_end_events().len(), 4);
    assert!(w.set_body_kind(a, BodyKind::Static));
    assert!(w.set_body_kind(b, BodyKind::Static));
    w.step(dt());
    assert_eq!(w.contacts().count(), 0);
}
#[test]
fn malformed_joint_parameters_do_not_change_attachment_lists() {
    let mut w = World::default();
    let (a, _) = block(&mut w, ORIGIN);
    let (b, _) = block(&mut w, Vec2::Y);
    let bad = Spring::new(-ONE, HALF);
    let mut motor = JointKind::motor();
    if let JointKind::Motor { max_torque, .. } = &mut motor {
        *max_torque = -ONE;
    }
    for k in [
        JointKind::weld().with_spring(Some(bad)),
        motor,
        JointKind::target(ORIGIN, bad, ONE),
    ] {
        assert_eq!(
            w.create_joint(&JointDesc::new(a, b, k)),
            Err(Error::InvalidJoint)
        );
        assert_eq!(w.joints().count(), 0);
    }
}

#[test]
fn moving_sensor_tracks_fixed_obstacles_across_body_kind_changes() {
    let mut w = World::default();
    let ground = w.create_body(&BodyDesc::fixed());
    let edge = w
        .create_shape(ground, &ShapeDesc::segment(-Vec2::X, Vec2::X))
        .unwrap();
    let actor = w.create_body(&BodyDesc::dynamic());
    let sense = w
        .create_shape(actor, &ShapeDesc::circle(ONE).as_sensor())
        .unwrap();
    let bar = w
        .create_shape(actor, &ShapeDesc::segment(-Vec2::Y, Vec2::Y))
        .unwrap();
    w.step(dt());
    assert_eq!(w.contacts().count(), 0);
    assert_eq!(w.sensor_overlaps(sense).collect::<Vec<_>>(), [edge]);
    assert!(w.set_body_kind(actor, BodyKind::Kinematic));
    assert!(w.set_transform(actor, Vec2::from_ints(10, 0), Angle::ZERO));
    w.step(dt());
    assert_eq!(w.sensor_end_events().len(), 1);
    assert!(w.remove_shape(bar));
    assert!(!w.remove_shape(bar));
    w.step(dt());
    assert_eq!(w.sensor_overlaps(sense).count(), 0);
}

#[test]
fn digest_includes_chains_segments_and_capsule_geometry() {
    fn scene(end: i32, radius: Fixed, length: i32) -> World {
        let mut w = World::default();
        let body = w.create_body(&BodyDesc::fixed());
        w.create_chain(
            body,
            &ChainDesc::open(vec![
                Vec2::from_ints(-2, 0),
                ORIGIN,
                Vec2::from_ints(end, 0),
            ]),
        )
        .unwrap();
        w.create_shape(
            body,
            &ShapeDesc::segment(ORIGIN, Vec2::from_ints(0, length)),
        )
        .unwrap();
        w.create_shape(body, &ShapeDesc::capsule(-Vec2::X, Vec2::X, radius))
            .unwrap();
        w
    }
    let base = scene(2, HALF, 1).digest();
    assert_eq!(base, scene(2, HALF, 1).digest());
    assert_ne!(base, scene(3, HALF, 1).digest());
    assert_ne!(base, scene(2, ONE, 1).digest());
    assert_ne!(base, scene(2, HALF, 2).digest());
}

struct Disabled;
impl ContactHooks for Disabled {
    fn pre_solve(&mut self, _: &renew_rigid2d::PreSolveContact) -> bool {
        false
    }
}
#[test]

fn removing_support_in_pre_solve_wakes_either_sleeping_partner() {
    for reversed in [false, true] {
        let mut w = World::default();
        w.config_mut().warm_starting = false;
        w.set_gravity(ORIGIN);
        let mut pair = Vec::new();
        for (dynamic, pos) in [(reversed, ORIGIN), (!reversed, Vec2::X)] {
            let desc = if dynamic {
                BodyDesc::dynamic()
            } else {
                BodyDesc::kinematic()
            };
            let b = w.create_body(&desc.at(pos));
            w.create_shape(b, &ShapeDesc::circle(HALF).with_pre_solve(true))
                .unwrap();
            pair.push(b);
        }
        let sleeper = pair[usize::from(!reversed)];
        w.step(dt());
        assert!(w.set_awake(sleeper, false));
        assert!(!w.body(sleeper).unwrap().is_awake());
        w.step_with_hooks(dt(), &mut Disabled);
        assert!(w.body(sleeper).unwrap().is_awake());
        assert_eq!(
            w.contacts()
                .filter(renew_rigid2d::ContactView::is_touching)
                .count(),
            0
        );
    }
}
#[test]
fn bullet_starting_in_shallow_overlap_cannot_tunnel() {
    let mut w = World::default();
    let wall = w.create_body(&BodyDesc::fixed());
    w.create_shape(wall, &ShapeDesc::rect(HALF, ONE)).unwrap();
    let bullet = w.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::new(-Fixed::from_milli(990), ZERO))
            .as_bullet()
            .with_velocity(Vec2::from_ints(200, 0), ZERO),
    );
    w.create_shape(bullet, &ShapeDesc::circle(HALF).with_pre_solve(true))
        .unwrap();
    w.create_shape(bullet, &ShapeDesc::circle(ONE).as_sensor())
        .unwrap();
    w.step_with_hooks(dt(), &mut Disabled);
    assert_eq!(w.counters().continuous_hits, 1);
    assert!(w.body(bullet).unwrap().position().x < -HALF);
}
#[test]
fn upward_bullet_crosses_one_way_platform_and_other_bullets() {
    let mut w = World::default();
    let floor = w.create_body(&BodyDesc::fixed());
    w.create_shape(floor, &ShapeDesc::rect(ONE, HALF).as_one_way())
        .unwrap();
    let upper = w.create_body(&BodyDesc::dynamic().as_bullet().at(Vec2::from_ints(0, 2)));
    w.create_shape(upper, &ShapeDesc::circle(HALF)).unwrap();
    let actor = w.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::from_ints(0, -2))
            .as_bullet()
            .with_velocity(Vec2::from_ints(0, 400), ZERO),
    );
    w.create_shape(actor, &ShapeDesc::circle(HALF)).unwrap();
    w.step(dt());
    assert_eq!(w.counters().continuous_hits, 0);
    assert!(w.body(actor).unwrap().position().y > Fixed::from_int(3));
}
#[test]
fn sleep_and_wake_walk_joint_cycles_once_and_stop_at_kinematic_neighbors() {
    let mut w = World::default();
    let k = w.create_body(&BodyDesc::kinematic());
    let a = w.create_body(&BodyDesc::dynamic());
    let b = w.create_body(&BodyDesc::dynamic());
    let c = w.create_body(&BodyDesc::dynamic());
    for (x, y) in [(a, k), (a, b), (b, c), (c, a)] {
        w.create_joint(&JointDesc::new(x, y, JointKind::distance(ONE)))
            .unwrap();
    }
    assert!(w.set_awake(a, false));
    assert!(w.body(k).unwrap().is_awake());
    assert!(w.set_awake(k, false));
    assert!(w.set_awake(a, true));
    for h in [a, b, c, k] {
        assert!(w.body(h).unwrap().is_awake());
    }
}

#[test]
fn chain_creation_rolls_back_if_extrapolating_the_last_ghost_overflows_world_bounds() {
    let mut w = World::default();
    let ground = w.create_body(&BodyDesc::fixed());
    let chain = ChainDesc::open(vec![ORIGIN, Vec2::X, Vec2::from_ints(800_000, 0)]);
    assert_eq!(w.create_chain(ground, &chain), Err(Error::InvalidShape));
    assert_eq!(w.shapes().count(), 0);
    assert_eq!(w.body(ground).unwrap().shapes(), []);
}

#[test]
fn velocity_cap_applies_to_impulses_from_a_fast_kinematic_driver() {
    let mut w = World::default();
    w.config_mut().max_linear_speed = ONE;
    let driver = w.create_body(&BodyDesc::kinematic().with_velocity(Vec2::from_ints(10, 0), ZERO));
    w.create_shape(driver, &ShapeDesc::rect(HALF, HALF))
        .unwrap();
    let (b, _) = block(&mut w, Vec2::X);
    w.step(dt());
    let v = w.body(b).unwrap().linear_velocity();
    assert!(v.x > HALF && v.length() <= ONE + Fixed::EPSILON);
}

#[test]
fn upward_pass_reengages_as_the_box_clears_the_platform() {
    let mut w = World::default();
    w.set_gravity(ORIGIN);
    let b = w.create_body(
        &BodyDesc::dynamic()
            .at(Vec2::new(ZERO, Fixed::from_milli(960)))
            .with_velocity(Vec2::new(ZERO, Fixed::from_milli(2400)), ZERO),
    );
    w.create_shape(b, &ShapeDesc::rect(HALF, HALF)).unwrap();
    let platform = w.create_body(&BodyDesc::fixed());
    w.create_shape(platform, &ShapeDesc::rect(ONE, HALF).as_one_way())
        .unwrap();
    w.step(dt());
    assert!(w.contacts().all(|c| !c.is_touching()));
    assert!(w.set_linear_velocity(b, -Vec2::Y));
    w.step(dt());
    assert!(w.contacts().any(|c| c.is_touching()));
    assert!(w.body(b).unwrap().position().y > Fixed::from_milli(990));
}

#[test]
fn moving_kinematic_contact_wakes_a_sleeper_and_removed_body_slots_are_skipped() {
    let mut w = World::default();
    let k = w.create_body(&BodyDesc::kinematic().with_velocity(Vec2::X, ZERO));
    w.create_shape(k, &ShapeDesc::circle(HALF)).unwrap();
    let (b, _) = block(&mut w, Vec2::X);
    assert!(w.set_awake(b, false));
    let (removed, _) = block(&mut w, Vec2::from_ints(10, 0));
    assert!(w.remove_body(removed));
    w.step(dt());
    assert!(w.body(b).unwrap().is_awake());
    assert!(w.body(b).unwrap().linear_velocity().x > ZERO);
    assert_eq!(w.bodies().count(), 2);
}

#[test]
fn fast_moving_chain_sweeps_each_link() {
    let mut w = World::default();
    let ball = w.create_body(&BodyDesc::fixed().at(Vec2::Y));
    w.create_shape(ball, &ShapeDesc::circle(HALF)).unwrap();
    let chain = w.create_body(&BodyDesc::dynamic().with_velocity(Vec2::from_ints(0, 200), ZERO));
    w.create_chain(chain, &ChainDesc::open(vec![-Vec2::X, Vec2::X]))
        .unwrap();
    w.step(dt());
    assert_eq!(w.counters().continuous_hits, 1);
    assert!(w.body(chain).unwrap().position().y <= HALF);
}

#[test]
fn constrained_rotation_and_zero_frequency_do_not_drive_a_resting_pair() {
    for kind in [
        JointKind::wheel(Vec2::Y).with_motor(Some(Motor::new(ONE, ONE))),
        JointKind::distance(ONE)
            .with_limit(Some(Limit::new(HALF, Fixed::TWO)))
            .with_spring(Some(Spring::new(ZERO, HALF))),
    ] {
        let mut w = World::default();
        w.set_gravity(ORIGIN);
        let a = w.create_body(&BodyDesc::dynamic().with_fixed_rotation(true));
        let b = w.create_body(&BodyDesc::fixed().at(Vec2::Y));
        w.create_shape(a, &ShapeDesc::circle(HALF)).unwrap();
        w.create_joint(&JointDesc::new(a, b, kind).at_world(&w, ORIGIN))
            .unwrap();
        w.step(dt());
        assert_eq!(w.body(a).unwrap().angular_velocity(), ZERO);
        assert_eq!(w.body(a).unwrap().linear_velocity(), ORIGIN);
    }
}

#[test]
fn sensors_can_disable_events_and_reject_false_positives_in_their_bounds() {
    let mut w = World::default();
    let mut disabled = ShapeDesc::circle(ONE).as_sensor();
    disabled.sensor_events = false;
    let ground = w.create_body(&BodyDesc::fixed());
    let off = w.create_shape(ground, &disabled).unwrap();
    let on = w
        .create_shape(ground, &ShapeDesc::circle(HALF).as_sensor())
        .unwrap();
    let b = w.create_body(
        &BodyDesc::dynamic().at(Vec2::new(Fixed::from_milli(900), Fixed::from_milli(900))),
    );
    let ball = w.create_shape(b, &ShapeDesc::circle(HALF)).unwrap();
    w.step(dt());
    assert_eq!(w.sensor_overlaps(on).count(), 0);
    assert_eq!(w.sensor_overlaps(off).count(), 0);
    assert!(w.set_transform(b, Vec2::X, Angle::ZERO));
    w.step(dt());
    assert_eq!(w.sensor_overlaps(on).collect::<Vec<_>>(), [ball]);
    assert_eq!(w.sensor_overlaps(off).count(), 0);
    assert_eq!(w.sensor_begin_events().len(), 1);
}

#[test]
fn bullets_travel_through_a_chains_back_face_but_stop_on_its_front() {
    for from_above in [false, true] {
        let mut w = World::default();
        let floor = w.create_body(&BodyDesc::fixed());
        w.create_chain(floor, &ChainDesc::open(vec![-Vec2::X, Vec2::X]))
            .unwrap();
        let sign = if from_above { 1 } else { -1 };
        let b = w.create_body(
            &BodyDesc::dynamic()
                .as_bullet()
                .at(Vec2::from_ints(0, 2 * sign))
                .with_velocity(Vec2::from_ints(0, -250 * sign), ZERO),
        );
        w.create_shape(b, &ShapeDesc::circle(HALF)).unwrap();
        w.step(dt());
        assert_eq!(w.counters().continuous_hits, usize::from(from_above));
        assert!(w.body(b).unwrap().position().y >= HALF);
    }
}

#[test]
fn rejecting_a_pair_does_not_create_contacts_or_move_an_overlapping_bullet_backwards() {
    struct Reject;
    impl ContactHooks for Reject {
        fn should_collide(&mut self, _: ShapeHandle, _: ShapeHandle) -> bool {
            false
        }
    }
    let mut w = World::default();
    let ground = w.create_body(&BodyDesc::fixed());
    w.create_shape(ground, &ShapeDesc::rect(ONE, ONE)).unwrap();
    let b = w.create_body(
        &BodyDesc::dynamic()
            .as_bullet()
            .with_velocity(Vec2::from_ints(200, 0), ZERO),
    );
    w.create_shape(b, &ShapeDesc::circle(HALF)).unwrap();
    w.step_with_hooks(dt(), &mut Reject);
    assert_eq!(w.contacts().count(), 0);
    assert_eq!(w.counters().continuous_hits, 0);
    assert!(w.body(b).unwrap().position().x > ONE);
}

#[test]
fn sleeping_does_not_propagate_across_an_inactive_contact() {
    let mut w = World::default();
    w.config_mut().aabb_margin = Fixed::from_milli(100);
    let (a, _) = block(&mut w, ORIGIN);
    let (b, _) = block(&mut w, Vec2::new(Fixed::from_milli(1090), ZERO));
    w.step(dt());
    assert_eq!(w.counters().contacts, 1);
    assert_eq!(w.contacts().count(), 0);
    assert!(w.set_awake(a, false));
    assert!(w.body(b).unwrap().is_awake());
}

#[test]
fn continuous_sweep_ignores_obstacles_off_the_diagonal_path() {
    let mut w = World::default();
    w.set_gravity(ORIGIN);
    let fixed = w.create_body(&BodyDesc::fixed().at(Vec2::from_ints(-1, 1)));
    w.create_shape(fixed, &ShapeDesc::circle(HALF)).unwrap();
    let b = w.create_body(
        &BodyDesc::dynamic()
            .as_bullet()
            .at(Vec2::from_ints(-2, -2))
            .with_velocity(Vec2::from_ints(240, 240), ZERO),
    );
    w.create_shape(b, &ShapeDesc::circle(HALF)).unwrap();
    w.step(dt());
    assert_eq!(w.counters().continuous_hits, 0);
    assert!(w.body(b).unwrap().position().x > ONE);
    assert!(w.body(b).unwrap().position().y > ONE);
}
