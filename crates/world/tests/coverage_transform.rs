//! Local and global transforms: constructors, directions, composition, and
//! re-parenting without moving.

use renew_world::HierarchyError;
use renew_world::prelude::*;

fn near(a: Vec3, b: Vec3) -> bool {
    let eps = Fixed::from_ratio(1, 200);
    (a.x - b.x).abs() < eps && (a.y - b.y).abs() < eps && (a.z - b.z).abs() < eps
}

fn yaw_90() -> Quat {
    Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(90))
}

#[test]
fn constructors_set_exactly_the_part_they_name() {
    let rotated = LocalTransform::from_rotation(yaw_90());
    assert_eq!(rotated.translation, Vec3::ZERO);
    assert_eq!(rotated.scale, Vec3::ONE);
    assert_eq!(rotated.rotation, yaw_90());

    let pose = Transform3::new(Vec3::from_ints(1, 2, 3), yaw_90());
    let from_pose = LocalTransform::from_transform3(pose);
    assert_eq!(from_pose.translation, Vec3::from_ints(1, 2, 3));
    assert_eq!(from_pose.rotation, yaw_90());
    assert_eq!(from_pose.scale, Vec3::ONE);
    assert_eq!(from_pose.to_transform3(), pose);

    let built = LocalTransform::IDENTITY
        .with_translation(Vec3::from_ints(4, 5, 6))
        .with_rotation(yaw_90())
        .with_scale(Vec3::from_ints(2, 2, 2));
    assert_eq!(built.translation, Vec3::from_ints(4, 5, 6));
    assert_eq!(built.scale, Vec3::from_ints(2, 2, 2));
    assert_eq!(LocalTransform::default(), LocalTransform::IDENTITY);
    assert_eq!(GlobalTransform::default(), GlobalTransform::IDENTITY);
}

#[test]
fn a_quarter_turn_about_up_moves_the_axes_the_documented_way() {
    let local = LocalTransform::from_rotation(yaw_90());
    assert!(near(local.forward(), Vec3::from_ints(1, 0, 0)));
    assert!(near(local.up(), Vec3::from_ints(0, 1, 0)));
    assert!(near(local.right(), Vec3::from_ints(0, 0, 1)));

    let global = GlobalTransform {
        rotation: yaw_90(),
        ..GlobalTransform::IDENTITY
    };
    assert!(near(global.forward(), Vec3::from_ints(1, 0, 0)));
    assert!(near(global.up(), Vec3::from_ints(0, 1, 0)));
    assert!(near(global.right(), Vec3::from_ints(0, 0, 1)));
    assert!(near(global.apply_vector(Vec3::Z), Vec3::from_ints(1, 0, 0)));
    assert_eq!(
        global.to_transform3(),
        Transform3::new(Vec3::ZERO, yaw_90())
    );
}

#[test]
fn looking_at_a_target_faces_it_and_a_target_underfoot_changes_nothing() {
    let mut local = LocalTransform::from_xyz(1, 0, 1);
    local.look_at(Vec3::from_ints(5, 0, 1), Vec3::Y);
    assert!(near(local.forward(), Vec3::from_ints(1, 0, 0)));
    let faced = local;
    local.look_at(local.translation, Vec3::Y);
    assert_eq!(local, faced);
}

#[test]
fn points_map_in_and_out_of_a_nodes_space() {
    let global = GlobalTransform {
        translation: Vec3::from_ints(10, 0, 0),
        rotation: yaw_90(),
        scale: Vec3::from_ints(2, 2, 2),
    };
    let world_point = global.apply(Vec3::from_ints(0, 0, 1));
    assert!(near(world_point, Vec3::from_ints(12, 0, 0)));
    assert!(near(
        global.inverse_apply(world_point),
        Vec3::from_ints(0, 0, 1)
    ));

    let flat = GlobalTransform {
        scale: Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ONE),
        ..GlobalTransform::IDENTITY
    };
    assert_eq!(
        flat.inverse_apply(Vec3::from_ints(3, 4, 5)),
        Vec3::from_ints(3, 4, 5),
        "an axis scaled to zero is left as it is"
    );
}

#[test]
fn to_local_undoes_compose() {
    let parent = GlobalTransform {
        translation: Vec3::from_ints(1, 2, 3),
        rotation: yaw_90(),
        scale: Vec3::from_ints(2, 2, 2),
    };
    let local = LocalTransform::from_xyz(1, 0, 0).with_scale(Vec3::from_ints(1, 3, 1));
    let child = parent.compose(local);
    let back = parent.to_local(child);
    assert!(near(back.translation, local.translation));
    assert!(near(back.scale, local.scale));
    assert!(near(back.forward(), local.forward()));
}

#[test]
fn a_chain_deeper_than_the_inline_buffer_still_composes() {
    let mut world = World::new();
    let mut tip = world.spawn((LocalTransform::from_xyz(1, 0, 0),));
    for _ in 0..39 {
        tip = world.spawn_child(tip, (LocalTransform::from_xyz(1, 0, 0),));
    }
    assert_eq!(world.global_of(tip).translation, Vec3::from_ints(40, 0, 0));
    world.propagate_transforms();
    assert_eq!(
        world.get::<GlobalTransform>(tip).map(|g| g.translation),
        Some(Vec3::from_ints(40, 0, 0))
    );
}

#[test]
fn set_global_places_a_child_by_its_world_pose() {
    let mut world = World::new();
    let parent = world.spawn((LocalTransform::from_xyz(10, 0, 0),));
    let child = world.spawn_child(parent, (LocalTransform::IDENTITY,));
    let target = GlobalTransform {
        translation: Vec3::from_ints(12, 0, 0),
        ..GlobalTransform::IDENTITY
    };
    world.set_global(child, target);
    assert_eq!(
        world.get::<LocalTransform>(child).map(|l| l.translation),
        Some(Vec3::from_ints(2, 0, 0))
    );
    assert_eq!(world.global_of(child).translation, target.translation);

    let loose = world.spawn_empty();
    world.set_global(loose, target);
    assert_eq!(
        world.get::<LocalTransform>(loose).map(|l| l.translation),
        Some(Vec3::from_ints(12, 0, 0)),
        "an entity without one is given a local transform"
    );

    let gone = world.spawn_empty();
    world.despawn(gone);
    world.set_global(gone, target);
    assert!(!world.is_alive(gone));
}

#[test]
fn re_parenting_can_keep_the_world_pose() {
    let mut world = World::new();
    let a = world.spawn((LocalTransform::from_xyz(10, 0, 0),));
    let b = world.spawn((LocalTransform::from_xyz(0, 0, 5),));
    let child = world.spawn_child(a, (LocalTransform::from_xyz(1, 0, 0),));
    let before = world.global_of(child).translation;

    assert_eq!(world.set_parent_keep_global(child, Some(b)), Ok(()));
    assert_eq!(world.parent(child), Some(b));
    assert!(near(world.global_of(child).translation, before));

    assert_eq!(world.set_parent_keep_global(child, None), Ok(()));
    assert_eq!(world.parent(child), None);
    assert!(near(world.global_of(child).translation, before));

    assert_eq!(
        world.set_parent_keep_global(child, Some(child)),
        Err(HierarchyError::WouldLoop)
    );
    let gone = world.spawn_empty();
    world.despawn(gone);
    assert_eq!(
        world.set_parent_keep_global(gone, Some(a)),
        Err(HierarchyError::NotAlive)
    );
}

#[test]
fn an_empty_world_propagates_nothing() {
    let mut world = World::new();
    let report = world.propagate_transforms();
    assert_eq!((report.dirty, report.recomputed), (0, 0));
}
