//! Queries: terms, filters, layer masks, slot ranges and change stamps.

use renew_world::prelude::*;

component! { #[derive(Debug, PartialEq, Copy)] pub struct A(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct B(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct C(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct D(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct E(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct F(pub i32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct Never(pub i32); }
struct Plain;

fn world() -> World {
    let mut world = World::new();
    assert!(world.register::<A>().is_ok());
    assert!(world.register::<B>().is_ok());
    world
}

// ── Mut ─────────────────────────────────────────────────────────────────

#[test]
fn a_mut_term_stamps_only_what_is_written() {
    let mut world = world();
    let hit = world.spawn((A(1),));
    let skipped = world.spawn((A(2),));
    let marker = world.advance_change_tick();
    world.query::<Mut<A>>().for_each(|mut a| {
        if a.0 == 1 {
            a.0 = 10;
        }
    });
    assert!(world.changed_since::<A>(hit, marker));
    assert!(!world.changed_since::<A>(skipped, marker));
}

#[test]
fn a_mut_can_stamp_without_writing_or_write_without_stamping() {
    let mut world = world();
    let a = world.spawn((A(1),));
    let b = world.spawn((A(2),));
    let marker = world.advance_change_tick();
    world
        .query::<(Entity, Mut<A>)>()
        .for_each(|(entity, mut value)| {
            if entity == a {
                value.set_changed();
            } else {
                *value.bypass_change_detection() = A(20);
            }
        });
    assert!(world.changed_since::<A>(a, marker));
    assert_eq!(world.get_copied::<A>(a), Some(A(1)), "stamped, not written");
    assert!(!world.changed_since::<A>(b, marker));
    assert_eq!(world.get_copied::<A>(b), Some(A(20)));
}

// ── terms ───────────────────────────────────────────────────────────────

#[test]
fn a_term_for_a_type_nobody_carries_matches_nothing() {
    let mut world = world();
    world.spawn((A(1),));
    assert_eq!(world.query::<&Never>().count(), 0);
    assert_eq!(world.query::<&mut Never>().count(), 0);
    assert_eq!(world.query::<Mut<Never>>().count(), 0);
    let mut seen = 0;
    world
        .query::<(&A, Option<&Never>)>()
        .for_each(|(_, never)| {
            assert!(never.is_none());
            seen += 1;
        });
    assert_eq!(seen, 1);
}

#[test]
fn optional_terms_yield_a_value_or_nothing_for_each_entity() {
    let mut world = world();
    let both = world.spawn((A(1), B(2)));
    let only_a = world.spawn((A(3),));
    let only_b = world.spawn((B(4),));
    let neither = world.spawn_empty();

    let seen: Vec<_> = world
        .query::<(Entity, Option<&A>, Option<&B>)>()
        .iter()
        .map(|(entity, a, b)| (entity, a.map(|a| a.0), b.map(|b| b.0)))
        .collect();
    assert_eq!(
        seen,
        vec![
            (both, Some(1), Some(2)),
            (only_a, Some(3), None),
            (only_b, None, Some(4)),
            (neither, None, None)
        ]
    );

    world.query::<Option<&mut A>>().for_each(|a| {
        if let Some(a) = a {
            a.0 += 100;
        }
    });
    assert_eq!(world.get_copied::<A>(both), Some(A(101)));
    assert_eq!(world.get_copied::<A>(only_a), Some(A(103)));
}

#[test]
fn an_all_optional_query_still_visits_only_live_entities() {
    let mut world = world();
    let a = world.spawn((A(1),));
    let gone = world.spawn_empty();
    world.despawn(gone);
    let b = world.spawn_empty();
    let mut entities = Vec::new();
    world.query::<Option<&A>>().entities(&mut entities);
    assert_eq!(entities, vec![a, b]);
}

#[test]
fn wide_tuples_count_and_list_their_matches() {
    let mut world = World::new();
    let full = world.spawn((A(1), B(2), C(3), D(4), E(5), F(6)));
    world.spawn((A(1), B(2), C(3), D(4), E(5)));
    let query = world.query::<(&A, &B, &C, &D, &E, &F)>();
    assert_eq!(query.count(), 1);
    assert!(!query.is_empty());
    let mut found = Vec::new();
    query.entities(&mut found);
    assert_eq!(found, vec![full]);
    let first = query
        .first()
        .map(|(a, b, c, d, e, f)| a.0 + b.0 + c.0 + d.0 + e.0 + f.0);
    assert_eq!(first, Some(21));
    assert!(world.query::<(&A, &Never)>().is_empty());
}

#[test]
fn a_single_entity_can_be_asked_for_directly() {
    let mut world = world();
    let a = world.spawn((A(1),));
    let b = world.spawn((B(2),));
    let hidden = world.spawn((A(3),));
    world.set_enabled(hidden, false);
    assert_eq!(world.query::<&A>().get(a, |a| a.0), Some(1));
    assert_eq!(world.query::<&A>().get(b, |a| a.0), None);
    assert_eq!(world.query::<&A>().get(hidden, |a| a.0), None);
    assert_eq!(
        world.query::<&A>().include_disabled().get(hidden, |a| a.0),
        Some(3)
    );
    assert_eq!(
        world.query::<&mut A>().get(a, |a| {
            a.0 += 1;
            a.0
        }),
        Some(2)
    );
    assert_eq!(world.query::<&A>().in_slots(5..9).get(a, |a| a.0), None);
    let gone = world.spawn_empty();
    world.despawn(gone);
    assert_eq!(world.query::<Entity>().get(gone, |e| e), None);
}

#[test]
fn find_map_stops_at_the_first_answer() {
    let mut world = world();
    for value in 1..=5 {
        world.spawn((A(value),));
    }
    let mut visited = 0;
    let found = world.query::<&A>().find_map(|a| {
        visited += 1;
        (a.0 == 3).then_some(a.0 * 10)
    });
    assert_eq!(found, Some(30));
    assert_eq!(visited, 3);
    assert_eq!(
        world.query::<&A>().find_map(|a| (a.0 > 9).then_some(())),
        None
    );
}

// ── filters ─────────────────────────────────────────────────────────────

#[test]
fn a_filter_on_a_type_nobody_carries_matches_nothing_but_without_does_not() {
    let mut world = world();
    world.spawn((A(1),));
    assert_eq!(world.query::<&A>().with::<Never>().count(), 0);
    assert_eq!(world.query::<&A>().without::<Never>().count(), 1);
    assert_eq!(world.query::<&A>().added_since::<Never>(0).count(), 0);
    assert_eq!(world.query::<&A>().changed_since::<Never>(0).count(), 0);
}

#[test]
fn more_filters_than_fit_inline_all_still_apply() {
    let mut world = World::new();
    let all = world.spawn((A(1), B(1), C(1), D(1), E(1), F(1), Never(1), Plain));
    let missing_late = world.spawn((A(1), B(1), C(1), D(1), E(1), F(1), Never(1)));
    let layered = world.spawn((A(1), B(1), C(1), D(1), E(1), F(1), Never(1), Plain));
    world.insert(layered, Layers::layer(3));
    // Eleven filters: the last three spill past the inline ones.
    let query = world
        .query::<&A>()
        .with::<B>()
        .with::<C>()
        .with::<D>()
        .with::<E>()
        .with::<F>()
        .with::<Never>()
        .without::<Parent>()
        .with::<Plain>()
        .without::<Children>()
        .without::<Layers>();
    let mut found = Vec::new();
    query.entities(&mut found);
    assert_eq!(found, vec![all]);
    assert!(!found.contains(&missing_late));
    assert_eq!(query.count(), 1);
}

#[test]
fn added_and_changed_filters_follow_the_running_systems_last_run() {
    let mut world = world();
    let mut schedule = Schedule::new();
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&log);
    schedule.add_system(Stage::Update, move |world: &mut World| {
        let added = world.query::<&A>().added::<A>().count();
        let changed = world.query::<&A>().changed::<A>().count();
        sink.borrow_mut().push((added, changed));
    });
    let first = world.spawn((A(1),));
    assert!(schedule.run(&mut world).is_ok());
    assert!(schedule.run(&mut world).is_ok());
    world.spawn((A(2),));
    assert!(schedule.run(&mut world).is_ok());
    if let Some(mut a) = world.get_mut::<A>(first) {
        a.0 = 9;
    }
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec![(1, 1), (0, 0), (1, 1), (0, 1)]);
}

// ── layers ──────────────────────────────────────────────────────────────

#[test]
fn a_layer_mask_keeps_only_entities_that_share_a_layer() {
    let mut world = world();
    let near = world.spawn((A(1), Layers::layer(1)));
    let far = world.spawn((A(2), Layers::layer(2)));
    let both = world.spawn((A(3), Layers(0b110)));
    let none = world.spawn((A(4),));

    let mut found = Vec::new();
    world.query::<&A>().in_layers(0b010).entities(&mut found);
    assert_eq!(found, vec![near, both]);
    found.clear();
    world.query::<&A>().in_layers(0b100).entities(&mut found);
    assert_eq!(found, vec![far, both]);
    found.clear();
    world.query::<&A>().in_layers(u32::MAX).entities(&mut found);
    assert!(!found.contains(&none), "no Layers matches no mask");
}

#[test]
fn a_layer_mask_is_read_through_the_terms_that_hold_the_layers() {
    let mut world = world();
    let near = world.spawn((A(1), Layers::layer(1)));
    let far = world.spawn((A(2), Layers::layer(2)));
    world.spawn((A(3),));

    let mut with_other_term = Vec::new();
    world
        .query::<(&mut A, &mut Layers)>()
        .in_layers(0b010)
        .for_each(|(a, _)| with_other_term.push(a.0));
    world
        .query::<(Mut<A>, Mut<Layers>)>()
        .in_layers(0b100)
        .for_each(|(a, _)| with_other_term.push(a.0 * 10));
    assert_eq!(with_other_term, vec![1, 20]);

    let mut seen = Vec::new();
    world
        .query::<(Entity, &mut Layers)>()
        .in_layers(0b010)
        .for_each(|(entity, _)| seen.push(entity));
    assert_eq!(seen, vec![near]);

    seen.clear();
    world
        .query::<(Entity, Mut<Layers>)>()
        .in_layers(0b100)
        .for_each(|(entity, _)| seen.push(entity));
    assert_eq!(seen, vec![far]);

    let mut count = 0;
    world
        .query::<(&A, Option<&mut Layers>)>()
        .in_layers(0b110)
        .for_each(|_| count += 1);
    assert_eq!(count, 2);

    let counted = world.query::<(&A, &Layers)>().in_layers(0b010).count();
    assert_eq!(counted, 1);
}

#[test]
fn slot_ranges_and_staggering_cut_a_pass_by_index() {
    let mut world = world();
    let entities: Vec<_> = (0..10).map(|n| world.spawn((A(n),))).collect();
    let mut found = Vec::new();
    world.query::<&A>().in_slots(3..6).entities(&mut found);
    assert_eq!(found, entities[3..6].to_vec());

    found.clear();
    world.query::<&A>().staggered(4, 5).entities(&mut found);
    assert_eq!(found, vec![entities[1], entities[5], entities[9]]);
    assert_eq!(world.query::<&A>().staggered(0, 3).count(), 10);
    assert_eq!(world.query::<&A>().staggered(1, 3).count(), 10);
}

#[test]
fn a_rare_component_among_many_entities_is_found_by_its_own_list() {
    let mut world = world();
    for _ in 0..200 {
        world.spawn_empty();
    }
    let rare: Vec<_> = (0..3).map(|_| world.spawn((B(0),))).collect();
    let mut found = Vec::new();
    world
        .query::<&B>()
        .in_slots(rare[1].index()..400)
        .entities(&mut found);
    assert_eq!(found, rare[1..].to_vec());
    found.clear();
    world.query::<&B>().entities(&mut found);
    assert_eq!(found, rare);
    let mut summed = 0;
    world.query::<&B>().for_each(|b| summed += b.0 + 1);
    assert_eq!(summed, 3);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "the hierarchy is changed through set_parent")]
fn a_query_that_writes_the_hierarchy_is_a_contract_violation() {
    let world = World::new();
    let _ = world.query::<&mut Parent>();
}
