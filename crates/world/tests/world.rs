//! The world's storage, queries, commands, events and observers.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;

component! {
    #[derive(Debug, PartialEq)]
    pub struct Health { pub current: i32, pub max: i32 }
}
component! {
    #[derive(Debug, PartialEq, Copy)]
    pub struct Position(pub i32);
}
component! {
    #[derive(Debug, PartialEq, Copy)]
    pub struct Velocity(pub i32);
}
component! { pub struct Asleep; }

#[derive(Clone, Debug, PartialEq)]
struct Hit {
    target: Entity,
    amount: i32,
}

fn world() -> World {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Position>().is_ok());
    assert!(world.register::<Velocity>().is_ok());
    assert!(world.register::<Asleep>().is_ok());
    world
}

#[test]
fn queries_join_in_index_order_and_honour_filters() {
    let mut world = world();
    let mover = world.spawn((Position(0), Velocity(1)));
    let still = world.spawn((Position(10),));
    let sleeper = world.spawn((Position(20), Velocity(2), Asleep));
    let fast = world.spawn((Position(30), Velocity(3)));

    world
        .query::<(&mut Position, &Velocity)>()
        .without::<Asleep>()
        .for_each(|(position, velocity)| position.0 += velocity.0);
    assert_eq!(world.get_copied::<Position>(mover), Some(Position(1)));
    assert_eq!(world.get_copied::<Position>(still), Some(Position(10)));
    assert_eq!(world.get_copied::<Position>(sleeper), Some(Position(20)));
    assert_eq!(world.get_copied::<Position>(fast), Some(Position(33)));

    let mut seen = Vec::new();
    world
        .query::<(Entity, &Position, Option<&Velocity>)>()
        .for_each(|(entity, position, velocity)| {
            seen.push((entity, position.0, velocity.map(|velocity| velocity.0)));
        });
    assert_eq!(
        seen,
        vec![
            (mover, 1, Some(1)),
            (still, 10, None),
            (sleeper, 20, Some(2)),
            (fast, 33, Some(3))
        ]
    );

    let asleep: Vec<Entity> = world.query::<Entity>().with::<Asleep>().iter().collect();
    assert_eq!(asleep, vec![sleeper]);
    assert_eq!(world.query::<&Position>().with::<Velocity>().count(), 3);
    // An early exit: the first mover past 10 is found and nothing after it is touched.
    let found = world
        .query::<(Entity, &mut Position)>()
        .with::<Velocity>()
        .find_map(|(entity, position)| {
            position.0 += 100;
            (position.0 > 110).then_some(entity)
        });
    assert_eq!(found, Some(sleeper));
    assert_eq!(world.get_copied::<Position>(fast), Some(Position(33)));
    world
        .query::<&mut Position>()
        .for_each(|position| position.0 %= 100);

    // Slots are reused, and the order is still by index, not by history.
    world.despawn(still);
    let reused = world.spawn((Position(99), Velocity(0)));
    assert_eq!(reused.index(), still.index());
    let order: Vec<i32> = world
        .query::<&Position>()
        .iter()
        .map(|position| position.0)
        .collect();
    assert_eq!(order, vec![1, 99, 20, 33]);
}

#[test]
fn change_detection_sees_writes_after_a_stamp() {
    let mut world = world();
    let a = world.spawn((Health { current: 5, max: 5 },));
    let b = world.spawn((Health { current: 7, max: 7 },));
    let since = world.advance_change_tick();
    assert_eq!(
        world
            .query::<&Health>()
            .changed_since::<Health>(since)
            .count(),
        0
    );

    // `Mut` stamps only what is written through.
    world
        .query::<(Entity, Mut<Health>)>()
        .for_each(|(entity, mut health)| {
            if entity == b {
                health.current -= 1;
            }
        });
    let changed: Vec<Entity> = world
        .query::<Entity>()
        .changed_since::<Health>(since)
        .iter()
        .collect();
    assert_eq!(changed, vec![b]);
    assert!(!world.changed_since::<Health>(a, since));

    // `&mut` stamps everything it visits; a fresh insert counts as added.
    let since = world.advance_change_tick();
    world.query::<&mut Health>().for_each(|_| {});
    assert_eq!(
        world
            .query::<Entity>()
            .changed_since::<Health>(since)
            .count(),
        2
    );
    let c = world.spawn((Health { current: 1, max: 1 },));
    let added: Vec<Entity> = world
        .query::<Entity>()
        .added_since::<Health>(since)
        .iter()
        .collect();
    assert_eq!(added, vec![c]);
}

#[test]
fn commands_defer_despawn_until_applied() {
    let mut world = world();
    let entities: Vec<Entity> = (0..6)
        .map(|index| {
            world.spawn((Health {
                current: index % 2,
                max: 1,
            },))
        })
        .collect();

    let mut visited = 0;
    world
        .query::<(Entity, &Health)>()
        .for_each(|(entity, health)| {
            visited += 1;
            if health.current == 0 {
                world.commands().despawn(entity);
                world.commands().spawn((Position(-1),));
            }
        });
    assert_eq!(visited, 6, "nothing disappears under a running query");
    assert_eq!(world.entity_count(), 6);

    world.apply_commands();
    assert_eq!(world.entity_count(), 6, "three gone, three spawned");
    assert!(!world.is_alive(entities[0]));
    assert!(world.is_alive(entities[1]));
    assert_eq!(world.count::<Health>(), 3);
    assert_eq!(world.count::<Position>(), 3);
}

#[test]
fn events_arrive_in_send_order_and_once_per_reader() {
    let mut world = world();
    world.add_event::<Hit>();
    let target = world.spawn_empty();
    let mut reader = EventReader::<Hit>::new();

    for amount in 1..=3 {
        world.send(Hit { target, amount });
    }
    let amounts: Vec<i32> = reader.read(&world).iter().map(|hit| hit.amount).collect();
    assert_eq!(amounts, vec![1, 2, 3]);
    assert!(
        reader.read(&world).is_empty(),
        "a reader sees each event once"
    );

    // Sending while a batch of the same type is being read is held back, not lost.
    world.send(Hit { target, amount: 4 });
    for hit in world.events::<Hit>().iter() {
        if hit.amount == 4 {
            world.send(Hit { target, amount: 5 });
        }
    }
    let amounts: Vec<i32> = reader.read(&world).iter().map(|hit| hit.amount).collect();
    assert_eq!(amounts, vec![4, 5]);

    // Two updates retire an event.
    world.update_events();
    assert_eq!(world.events::<Hit>().len(), 5);
    world.update_events();
    assert!(world.events::<Hit>().is_empty());

    // A delayed event shows up when its tick comes.
    world.send_in(2, Hit { target, amount: 9 });
    world.update_events();
    assert!(world.events::<Hit>().is_empty());
    world.advance_tick();
    world.advance_tick();
    world.update_events();
    assert_eq!(
        world
            .events::<Hit>()
            .iter()
            .map(|hit| hit.amount)
            .collect::<Vec<_>>(),
        vec![9]
    );
}

#[test]
fn observers_run_for_adds_removes_spawns_and_despawns() {
    let mut world = world();
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&log);
    world.on_add::<Health>(move |_, entity| sink.borrow_mut().push(("add", entity.index())));
    let sink = Rc::clone(&log);
    world.on_remove::<Health>(move |world, entity| {
        // The value is still readable when a remove observer runs.
        assert!(world.has::<Health>(entity));
        sink.borrow_mut().push(("remove", entity.index()));
    });
    let sink = Rc::clone(&log);
    world.on_spawn(move |_, entity| sink.borrow_mut().push(("spawn", entity.index())));
    let sink = Rc::clone(&log);
    world.on_despawn(move |_, entity| sink.borrow_mut().push(("despawn", entity.index())));

    let a = world.spawn((Health { current: 1, max: 1 },));
    world.insert(a, Health { current: 2, max: 2 }); // a replacement is not an add
    let b = world.spawn_empty();
    world.insert(b, Health { current: 1, max: 1 });
    world.remove::<Health>(b);
    world.despawn(a);

    assert_eq!(
        *log.borrow(),
        vec![
            ("add", 0),
            ("spawn", 0),
            ("spawn", 1),
            ("add", 1),
            ("remove", 1),
            ("remove", 0),
            ("despawn", 0),
        ]
    );
}

#[test]
fn resources_and_the_random_stream_are_reproducible() {
    #[derive(Default, Debug, PartialEq)]
    struct Score(u32);

    let mut world = World::with_seed(7);
    world.init_resource::<Score>();
    if let Some(mut score) = world.resource_mut::<Score>() {
        score.0 += 3;
    }
    assert_eq!(world.resource::<Score>().map(|score| score.0), Some(3));
    assert_eq!(world.remove_resource::<Score>(), Some(Score(3)));
    assert!(!world.has_resource::<Score>());

    let other = World::with_seed(7);
    let draws: Vec<u32> = (0..4).map(|_| world.rng().below(100)).collect();
    let again: Vec<u32> = (0..4).map(|_| other.rng().below(100)).collect();
    assert_eq!(draws, again);
    assert!(draws.iter().all(|draw| *draw < 100));
    assert_ne!(
        World::with_seed(8).rng().next_u64(),
        World::with_seed(7).rng().next_u64()
    );
}

component! {
    #[derive(Debug, PartialEq)]
    pub struct Everything {
        pub byte: u8,
        pub maybe: Option<i64>,
        pub handles: Vec<Entity>,
        pub triple: [u16; 3],
        pub pair: (bool, Fixed),
        pub text: String,
        pub point: Vec3,
        pub turn: Quat,
        pub angle: Angle,
        pub timer: Timer,
        pub cooldown: Cooldown,
        pub nested: Position,
    }
}

#[test]
fn encoded_values_round_trip_and_short_or_malformed_ones_are_refused() {
    use renew_world::{DecodeError, EntityMap, Reader, Writer};

    let mut world = world();
    let (old, new) = (world.spawn_empty(), world.spawn_empty());
    let mut cooldown = Cooldown::new();
    cooldown.trigger(40, 9);
    let mut value = Everything {
        byte: 7,
        maybe: Some(-3),
        handles: vec![old, new],
        triple: [1, 2, 3],
        pair: (true, Fixed::from_ratio(-5, 4)),
        text: "héllo".to_owned(),
        point: Vec3::from_ints(1, -2, 3),
        turn: Quat::from_axis_angle(Vec3::Y, Angle::QUARTER),
        angle: Angle::from_degrees(33),
        timer: Timer::repeating(12),
        cooldown,
        nested: Position(-9),
    };
    let mut out = Writer::new();
    value.encode(&mut out);
    let bytes = out.into_bytes();
    assert_eq!(
        Everything::decode(&mut Reader::new(&bytes)).as_ref(),
        Ok(&value)
    );
    for cut in 0..bytes.len() {
        assert_eq!(
            Everything::decode(&mut Reader::new(&bytes[..cut])).err(),
            Some(DecodeError::UnexpectedEnd),
            "cut at {cut}"
        );
    }
    // Byte 1 is the option's tag: neither "none" nor "some" is refused.
    let mut damaged = bytes.clone();
    damaged[1] = 2;
    assert!(matches!(
        Everything::decode(&mut Reader::new(&damaged)),
        Err(DecodeError::Invalid(_))
    ));
    // A count far larger than the input is refused before anything is allocated.
    assert_eq!(
        Vec::<u64>::decode(&mut Reader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 1, 2])),
        Err(DecodeError::UnexpectedEnd)
    );

    // Handles inside a value follow a remap; everything else stays put.
    let mut map = EntityMap::new();
    map.insert(old, new);
    value.map_entities(&map);
    assert_eq!(value.handles, vec![new, new]);
    assert_eq!(value.byte, 7);
}

#[test]
fn delayed_events_arrive_by_due_tick_then_in_the_order_scheduled() {
    let mut world = world();
    world.add_event::<i32>();
    world.send_in(3, 30);
    world.send_in(1, 10);
    world.send_in(3, 31);
    world.send_in(2, 20);
    world.send_in(1, 11);
    let mut reader = EventReader::<i32>::new();
    let mut arrived = Vec::new();
    for _ in 0..4 {
        world.advance_tick();
        world.update_events();
        arrived.push(reader.read(&world).iter().copied().collect::<Vec<_>>());
    }
    assert_eq!(arrived, vec![vec![10, 11], vec![20], vec![30, 31], vec![]]);
}

#[test]
fn despawn_observers_see_the_hierarchy_and_cannot_leave_orphans() {
    let mut world = world();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    world.on_despawn(move |world, entity| {
        // The dying entity still knows what it hung from.
        sink.borrow_mut()
            .push((entity.index(), world.parent(entity).map(Entity::index)));
    });
    // An observer that asks for something new under whatever loses its
    // Health: by the time the request is applied the entity is gone, and so
    // nothing is spawned under it.
    world.on_remove::<Health>(|world, entity| {
        world.commands().spawn_child(entity, (Position(7),));
    });

    let holder = world.spawn((Position(0),));
    let item = world.spawn_child(holder, (Health { current: 1, max: 1 },));
    let part = world.spawn_child(item, (Position(1),));
    world.despawn(item);

    assert!(world.is_alive(holder) && !world.is_alive(item) && !world.is_alive(part));
    assert_eq!(
        world.entity_count(),
        1,
        "the late child went with its parent"
    );
    assert!(
        !world.has::<Children>(holder),
        "the holder's list was pruned"
    );
    let seen = seen.borrow();
    assert_eq!(seen.first(), Some(&(part.index(), Some(item.index()))));
    assert!(seen.contains(&(item.index(), Some(holder.index()))));
    assert_eq!(seen.len(), 2);
}

#[test]
fn a_scoped_resource_leaves_the_world_free_for_structural_change() {
    struct Wave {
        sizes: Vec<i32>,
    }
    let mut world = world();
    world.insert_resource(Wave {
        sizes: vec![3, 1, 2],
    });
    let spawned = world.resource_scope(|world, wave: &mut Wave| {
        assert!(!world.has_resource::<Wave>(), "lent out for the duration");
        let size = wave.sizes.remove(0);
        for index in 0..size {
            world.spawn((Position(index),));
        }
        size
    });
    assert_eq!(spawned, Some(3));
    assert_eq!(world.count::<Position>(), 3);
    assert_eq!(
        world.resource::<Wave>().map(|wave| wave.sizes.len()),
        Some(2)
    );
    assert_eq!(world.resource_scope(|_, _: &mut Health| ()), None);
}

#[test]
fn a_query_of_only_optional_terms_still_visits_only_live_entities() {
    let mut world = world();
    let kept = world.spawn((Position(1),));
    let gone = world.spawn((Position(2),));
    let bare = world.spawn_empty();
    world.despawn(gone);
    let mut seen = Vec::new();
    world
        .query::<(Option<&Position>, Option<&Velocity>)>()
        .for_each(|(position, _)| seen.push(position.map(|position| position.0)));
    assert_eq!(seen, vec![Some(1), None]);
    assert_eq!(world.query::<Option<&Position>>().count(), 2);
    let all: Vec<Entity> = world.query::<Entity>().iter().collect();
    assert_eq!(all, vec![kept, bare]);

    // Lists of markers round-trip too.
    let markers = vec![Asleep, Asleep, Asleep];
    let mut out = renew_world::Writer::new();
    markers.encode(&mut out);
    let back = Vec::<Asleep>::decode(&mut renew_world::Reader::new(out.as_bytes()));
    assert_eq!(back.map(|list| list.len()), Ok(3));
}

/// A query over a component few entities carry walks that component's own
/// slots rather than the whole world. The walk is a cost decision: it must
/// yield exactly what the slot-by-slot walk does, in the same order.
#[test]
fn a_query_over_a_rare_component_agrees_with_a_walk_of_every_slot() {
    let mut world = world();
    let entities: Vec<Entity> = (0..2000)
        .map(|index| world.spawn((Position(index),)))
        .collect();
    // Inserted out of index order, so the column's own order is scrambled.
    for index in [1700_usize, 3, 950, 42, 1999, 600] {
        world.insert(entities[index], Velocity(1));
    }
    let brute = |world: &World, range: std::ops::Range<usize>| -> Vec<Entity> {
        entities[range]
            .iter()
            .copied()
            .filter(|entity| world.has::<Velocity>(*entity) && world.is_enabled(*entity))
            .collect()
    };
    let rare = |world: &World| -> Vec<Entity> {
        world
            .query::<(Entity, &Velocity)>()
            .iter()
            .map(|(entity, _)| entity)
            .collect()
    };
    assert_eq!(rare(&world), brute(&world, 0..2000));
    assert_eq!(rare(&world).len(), 6);

    // Churn: the cached order goes stale and is rebuilt.
    world.remove::<Velocity>(entities[950]);
    world.insert(entities[7], Velocity(1));
    world.despawn(entities[42]);
    world.set_enabled(entities[600], false);
    assert_eq!(rare(&world), brute(&world, 0..2000));

    // Ranges, filters and writes behave the same on this walk.
    let mut ranged = Vec::new();
    world
        .query::<&Velocity>()
        .with::<Position>()
        .in_slots(5..1800)
        .entities(&mut ranged);
    assert_eq!(ranged, brute(&world, 5..1800));
    let mut nested = 0;
    world
        .query::<(&mut Position, &Velocity)>()
        .for_each(|(position, velocity)| {
            position.0 += velocity.0;
            // Another query over the same rare column, while this one runs.
            nested += world.query::<&Velocity>().count();
        });
    assert_eq!(nested, 4 * 4);
    assert_eq!(world.get_copied::<Position>(entities[3]), Some(Position(4)));
    assert_eq!(world.get_copied::<Position>(entities[4]), Some(Position(4)));
}
