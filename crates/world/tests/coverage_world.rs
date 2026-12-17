//! The world's own surface: randomness, registration, bundles, resources,
//! change stamps and copies.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;
use renew_world::{ComponentId, RegisterError, World, WorldRng};

component! {
    #[derive(Debug, PartialEq)]
    pub struct Health(pub i32);
}
component! {
    #[derive(Debug, PartialEq, Default)]
    pub struct Score(pub i32);
}
component! { #[derive(Debug, PartialEq)] pub struct Twin(pub u8); as "Health" }
component! { #[derive(Debug, PartialEq, Default)] pub struct Gold(pub i32); }

struct Plain(#[allow(dead_code)] i32);

fn world() -> World {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Score>().is_ok());
    assert!(world.register::<Gold>().is_ok());
    world
}

// ── randomness ──────────────────────────────────────────────────────────

#[test]
fn the_random_stream_is_a_function_of_the_seed_alone() {
    let a = World::with_seed(77);
    let b = World::with_seed(77);
    let c = World::with_seed(78);
    assert_eq!(a.rng().seed(), 77);
    let draws = |rng: &WorldRng| (rng.next_bool(), rng.unit(), rng.next_u64());
    let first = draws(a.rng());
    assert_eq!(draws(b.rng()), first);
    assert_ne!(draws(c.rng()), first);
}

#[test]
fn unit_between_and_chance_stay_in_their_ranges() {
    let world = World::with_seed(3);
    let rng = world.rng();
    for _ in 0..200 {
        let unit = rng.unit();
        assert!(unit >= Fixed::ZERO && unit < Fixed::ONE);
        let low = Fixed::from_int(10);
        let high = Fixed::from_int(14);
        let between = rng.between(low, high);
        assert!(between >= low && between < high);
        assert!(rng.chance(Fixed::ONE));
        assert!(!rng.chance(Fixed::ZERO));
    }
}

#[test]
fn chance_is_true_about_as_often_as_asked() {
    let world = World::with_seed(11);
    let half = Fixed::from_ratio(1, 2);
    let hits = (0..1000).filter(|_| world.rng().chance(half)).count();
    assert!((400..600).contains(&hits), "{hits} of 1000");
}

// ── registration ────────────────────────────────────────────────────────

#[test]
fn a_taken_name_is_refused_and_the_message_names_both_sides() {
    let mut world = World::default();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Health>().is_ok(), "twice is harmless");
    let Err(error) = world.register::<Twin>() else {
        panic!("the name is taken");
    };
    assert!(matches!(&error, RegisterError::NameTaken { name, .. } if name == "Health"));
    let text = error.to_string();
    assert!(text.starts_with("the stable name `Health` is already registered by "));
    assert!(text.ends_with("Health"), "{text}");
}

#[test]
fn component_ids_follow_first_use_and_names_list_what_an_entity_carries() {
    let mut world = World::new();
    let first = world.spawn((Plain(1),));
    let id = world.component_id::<Plain>();
    assert!(id.is_some());
    assert!(world.component_id::<Health>().is_none());
    world.insert(first, Health(4));
    let health = world.component_id::<Health>();
    assert_eq!(health.map(ComponentId::index), id.map(|id| id.index() + 1));

    let names = world.component_names(first);
    assert_eq!(names.len(), 2);
    assert!(
        names[0].ends_with("Plain") && names[1].ends_with("Health"),
        "{names:?}"
    );

    world.despawn(first);
    assert_eq!(world.component_names(first).len(), 0);
}

#[test]
fn undescribed_types_are_listed_while_they_hold_data() {
    let mut world = world();
    let e = world.spawn((Plain(1), Health(1)));
    world.insert_resource(5_u8);
    world.insert_resource(Gold(1));
    assert!(world.register_resource(Score(2)).is_ok());
    let listed = world.undescribed();
    assert_eq!(listed.len(), 3, "{listed:?}");
    assert!(listed[0].ends_with("Plain"));
    assert_eq!(listed[1], "u8");
    assert!(listed[2].ends_with("Gold"));
    world.despawn(e);
    world.remove_resource::<u8>();
    world.remove_resource::<Gold>();
    assert_eq!(world.undescribed().len(), 0);
}

#[test]
fn a_resource_name_cannot_be_shared() {
    let mut world = World::new();
    assert!(world.register_resource(Health(1)).is_ok());
    assert!(matches!(
        world.register_resource_as("Health", Gold(1)),
        Err(RegisterError::NameTaken { .. })
    ));
    assert_eq!(world.resource::<Health>().map(|h| h.0), Some(1));
    assert!(!world.has_resource::<Gold>());
    assert!(world.register_resource_as("gold", Gold(5)).is_ok());
    // Described again under a new name: the old name leads nowhere.
    assert!(world.register_resource_as("gold2", Gold(6)).is_ok());
    assert!(world.register_resource_as("gold", Score(1)).is_ok());
    assert_eq!(world.resource::<Gold>().map(|g| g.0), Some(6));
}

// ── entities and components ─────────────────────────────────────────────

#[test]
fn a_bundle_goes_in_whole_and_edit_creates_what_is_missing() {
    let mut world = world();
    let e = world.spawn_empty();
    world.insert_bundle(e, (Health(3), Score(9)));
    assert_eq!(world.get::<Health>(e).map(|h| h.0), Some(3));
    assert_eq!(world.get::<Score>(e).map(|s| s.0), Some(9));

    world.edit::<Score>(e, |score| score.0 += 1);
    assert_eq!(world.get::<Score>(e).map(|s| s.0), Some(10));

    let bare = world.spawn_empty();
    world.edit::<Score>(bare, |score| score.0 = 4);
    assert_eq!(world.get::<Score>(bare).map(|s| s.0), Some(4));

    world.despawn(bare);
    world.edit::<Score>(bare, |_| panic!("a dead entity is not edited"));
    assert!(!world.has::<Score>(bare));
    assert_eq!(world.count::<Score>(), 1);
}

#[test]
fn entities_reports_the_allocator() {
    let mut world = world();
    let a = world.spawn_empty();
    let b = world.spawn_empty();
    assert_eq!(world.entities().len(), 2);
    assert_eq!(world.entities().iter().collect::<Vec<_>>(), vec![a, b]);
}

#[test]
fn clearing_entities_keeps_resources_and_tells_the_observers() {
    let mut world = world();
    world.insert_resource(Gold(7));
    let gone = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&gone);
    world.on_despawn(move |_, entity| seen.borrow_mut().push(entity));
    let root = world.spawn((Health(1),));
    let child = world.spawn_child(root, (Health(2),));
    let hidden = world.spawn((Health(3),));
    world.set_enabled(hidden, false);

    world.clear_entities();
    assert_eq!(world.entity_count(), 0);
    assert_eq!(*gone.borrow(), vec![child, root, hidden]);
    assert_eq!(world.resource::<Gold>().map(|g| g.0), Some(7));
    assert_eq!(world.count::<Health>(), 0);
}

#[test]
fn despawning_the_children_of_a_dead_entity_does_nothing() {
    let mut world = world();
    let parent = world.spawn_empty();
    let child = world.spawn_child(parent, (Health(1),));
    world.despawn(parent);
    world.despawn_children(parent);
    assert!(!world.is_alive(child));
    assert_eq!(world.entity_count(), 0);
}

#[test]
fn a_parent_component_in_a_bundle_attaches_and_removing_it_detaches() {
    let mut world = world();
    let parent = world.spawn_empty();
    let child = world.spawn((Health(1), Parent::new(parent)));
    assert_eq!(world.parent(child), Some(parent));
    assert_eq!(world.remove::<Parent>(child), Some(Parent::new(parent)));
    assert_eq!(world.parent(child), None);
    let dead = world.spawn_empty();
    world.despawn(dead);
    // A refused link replaced nothing.
    assert_eq!(world.insert(child, Parent::new(dead)), None);
    assert_eq!(world.parent(child), None);
}

#[test]
fn removing_children_detaches_each_child() {
    let mut world = world();
    let parent = world.spawn_empty();
    let a = world.spawn_child(parent, ());
    let b = world.spawn_child(parent, ());
    let old = world.remove::<Children>(parent);
    assert_eq!(old.map(|c| c.len()), Some(2));
    assert_eq!(world.parent(a), None);
    assert_eq!(world.parent(b), None);
    assert!(!world.has::<Children>(parent));
}

// ── resources ───────────────────────────────────────────────────────────

#[test]
fn a_resource_scope_frees_the_world_for_structure() {
    let mut world = world();
    world.insert_resource(Gold(2));
    let spawned = world.resource_scope::<Gold, _>(|world, gold| {
        gold.0 += 1;
        assert!(!world.has_resource::<Gold>(), "lent out for the scope");
        world.spawn((Health(gold.0),))
    });
    let spawned = spawned.expect("the resource exists");
    assert_eq!(world.get::<Health>(spawned).map(|h| h.0), Some(3));
    assert_eq!(world.resource::<Gold>().map(|g| g.0), Some(3));
    assert!(world.resource_scope::<Score, _>(|_, _| ()).is_none());
}

#[test]
fn an_exclusive_resource_needs_no_borrow() {
    let mut world = world();
    assert!(world.resource_exclusive::<Gold>().is_none());
    world.insert_resource(Gold(2));
    if let Some(gold) = world.resource_exclusive::<Gold>() {
        gold.0 = 20;
    }
    assert_eq!(world.resource::<Gold>().map(|g| g.0), Some(20));
    assert_eq!(world.remove_resource::<Gold>(), Some(Gold(20)));
    assert!(world.resource_exclusive::<Gold>().is_none());
    assert_eq!(world.remove_resource::<Gold>(), None);
}

#[test]
fn replacing_a_resource_hands_back_the_old_one() {
    let mut world = World::new();
    assert!(world.insert_resource(Gold(1)).is_none());
    assert_eq!(world.insert_resource(Gold(2)), Some(Gold(1)));
    world.remove_resource::<Gold>();
    assert!(world.insert_resource(Gold(3)).is_none());
    world.init_resource::<Score>();
    world.init_resource::<Gold>();
    assert_eq!(world.resource::<Gold>().map(|g| g.0), Some(3));
    assert_eq!(world.resource::<Score>().map(|s| s.0), Some(0));
}

// ── time and stamps ─────────────────────────────────────────────────────

#[test]
fn elapsed_time_is_ticks_times_the_step() {
    let mut world = World::new();
    world.set_delta(Fixed::from_ratio(1, 4));
    assert_eq!(world.elapsed(), Fixed::ZERO);
    for _ in 0..8 {
        world.end_tick();
    }
    assert_eq!(world.tick(), 8);
    assert_eq!(world.elapsed(), Fixed::from_int(2));
}

#[test]
fn stamps_say_whether_a_component_was_added_or_written_since() {
    let mut world = world();
    let e = world.spawn((Health(1),));
    let before = world.advance_change_tick();
    assert!(world.added_since::<Health>(e, 0));
    assert!(!world.added_since::<Health>(e, before));

    let late = world.spawn_empty();
    world.insert(late, Health(2));
    assert!(world.added_since::<Health>(late, before));
    assert!(world.changed_since::<Health>(late, before));
    assert!(!world.added_since::<Score>(late, 0));

    let marker = world.advance_change_tick();
    if let Some(mut health) = world.get_mut::<Health>(e) {
        health.0 = 9;
    }
    assert!(world.changed_since::<Health>(e, marker));
    assert!(!world.added_since::<Health>(e, marker));
    world.despawn(e);
    assert!(!world.added_since::<Health>(e, 0));
    assert!(!world.changed_since::<Health>(e, 0));
}

#[test]
fn outside_a_scheduled_system_the_last_run_is_zero() {
    let world = World::new();
    assert_eq!(world.last_run(), 0);
}

// ── copies ──────────────────────────────────────────────────────────────

#[test]
fn a_world_shows_its_size_in_debug() {
    let mut world = world();
    world.spawn((Health(1),));
    let text = format!("{world:?}");
    assert!(
        text.starts_with("World { entities: 1, components: "),
        "{text}"
    );
    assert!(text.contains("tick: 0"));
}

#[test]
fn copying_into_a_world_that_lacks_a_component_adds_it_in_order() {
    let mut source = world();
    source.insert_resource(Gold(4));
    assert!(source.register_resource(Score(6)).is_ok());
    let e = source.spawn((Health(5), Plain(1)));

    let mut target = World::new();
    target.copy_from(&source);
    assert_eq!(target.get::<Health>(e).map(|h| h.0), Some(5));
    assert!(!target.has::<Plain>(e), "undescribed values are not copied");
    assert_eq!(target.resource::<Score>().map(|s| s.0), Some(6));
    assert_eq!(target.digest(), source.digest());
    assert_eq!(
        target.component_id::<Health>(),
        source.component_id::<Health>()
    );
}

#[test]
fn copying_back_drops_what_the_saved_world_did_not_have() {
    let mut world = world();
    assert!(world.register_resource(Score(1)).is_ok());
    let saved = world.clone();
    let e = world.spawn((Health(5), Plain(2)));
    world.insert_resource(Gold(9));
    assert!(world.register_resource(Score(8)).is_ok());
    world.remove_resource::<Score>();
    world.copy_from(&saved);
    assert!(!world.is_alive(e));
    assert_eq!(world.count::<Plain>(), 0);
    assert_eq!(world.resource::<Score>().map(|s| s.0), Some(1));
    assert_eq!(world.digest(), saved.digest());
}

#[test]
fn a_described_resource_the_source_never_held_is_removed_on_copy() {
    let source = world();
    let mut target = world();
    assert!(target.register_resource(Score(3)).is_ok());
    target.copy_from(&source);
    assert!(!target.has_resource::<Score>());
}

#[test]
fn a_dead_entity_has_no_component_to_write() {
    let mut world = world();
    let e = world.spawn((Health(1),));
    world.despawn(e);
    assert!(world.get_mut::<Health>(e).is_none());
    assert!(world.get::<Health>(e).is_none());
}

#[test]
fn opening_a_channel_twice_keeps_what_it_holds() {
    let mut world = World::new();
    world.add_event::<u8>();
    world.send(1_u8);
    world.add_event::<u8>();
    assert_eq!(world.events::<u8>().len(), 1);
}

#[test]
fn keeping_the_world_pose_of_an_entity_with_no_transform_adds_none() {
    let mut world = World::new();
    let a = world.spawn_empty();
    let b = world.spawn_empty();
    assert_eq!(world.set_parent_keep_global(b, Some(a)), Ok(()));
    assert_eq!(world.parent(b), Some(a));
    assert!(!world.has::<LocalTransform>(b));
}

#[test]
fn a_digest_names_the_undescribed_columns_it_leaves_out() {
    let mut world = World::new();
    world.spawn((Plain(1),));
    let sections: Vec<_> = world
        .digest_sections()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(sections.iter().all(|name| !name.contains("Plain")));
    assert_eq!(world.undescribed().len(), 1);
}

#[test]
fn a_child_without_a_transform_is_skipped_and_the_rest_still_propagate() {
    let mut world = World::new();
    let parent = world.spawn((LocalTransform::from_xyz(1, 0, 0),));
    let bare = world.spawn_child(parent, ());
    let moved = world.spawn_child(parent, (LocalTransform::from_xyz(2, 0, 0),));
    let report = world.propagate_transforms();
    assert_eq!(report.recomputed, 2);
    assert!(!world.has::<GlobalTransform>(bare));
    assert_eq!(
        world.get::<GlobalTransform>(moved).map(|g| g.translation),
        Some(Vec3::from_ints(3, 0, 0))
    );
}
