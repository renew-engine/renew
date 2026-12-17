//! Event channels, readers, delayed delivery and what a copy of a world
//! carries of them.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;
use renew_world::{EventBatch, Events, Reader, Writer};

component! { #[derive(Debug, PartialEq)] pub struct Ping(pub u32); }

fn world() -> World {
    let mut world = World::new();
    assert!(world.register_event::<Ping>().is_ok());
    world
}

fn drain(world: &World) -> Vec<u32> {
    world.events::<Ping>().iter().map(|ping| ping.0).collect()
}

#[test]
fn a_channel_counts_what_is_readable_and_what_is_still_to_come() {
    let mut world = world();
    {
        let events = world.resource::<Events<Ping>>();
        let events = events.as_deref();
        assert!(events.is_some_and(|e| e.is_empty() && e.pending() == 0));
    }
    world.send(Ping(1));
    world.send_in(3, Ping(2));
    {
        let events = world.resource::<Events<Ping>>();
        assert_eq!(events.as_deref().map(Events::pending), Some(1));
        assert_eq!(
            events.as_deref().map(Events::len),
            Some(0),
            "not folded in yet"
        );
    }
    world.flush_events();
    {
        let events = world.resource::<Events<Ping>>();
        let events = events.as_deref();
        assert_eq!(events.map(|e| (e.len(), e.pending())), Some((1, 1)));
        assert!(events.is_some_and(|e| !e.is_empty()));
    }
    world.end_tick();
    world.end_tick();
    world.end_tick();
    assert_eq!(drain(&world), vec![2]);
}

#[test]
fn a_batch_knows_its_size_and_whether_it_is_empty() {
    let mut world = world();
    let empty: EventBatch<'_, Ping> = world.events::<Ping>();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    drop(empty);
    world.send(Ping(5));
    world.send(Ping(6));
    let batch = world.events::<Ping>();
    assert!(!batch.is_empty());
    assert_eq!(batch.len(), 2);
    drop(batch);
    world.end_tick();
    world.end_tick();
    assert!(world.events::<Ping>().is_empty(), "retired after two ticks");
}

#[test]
fn has_events_asks_without_using_the_events_up() {
    let mut world = world();
    assert!(!world.has_events::<Ping>());
    world.send(Ping(1));
    assert!(world.has_events::<Ping>());
    assert!(world.has_events::<Ping>());
    assert_eq!(drain(&world), vec![1]);
    world.end_tick();
    assert!(world.has_events::<Ping>());
}

#[test]
fn a_scheduled_system_is_given_each_event_once_and_has_events_does_not_spend_it() {
    let mut world = world();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, move |world: &mut World| {
        // Asked twice before reading: asking must not move the position.
        assert_eq!(world.has_events::<Ping>(), world.has_events::<Ping>());
        let mut got: Vec<u32> = world.events::<Ping>().iter().map(|p| p.0).collect();
        sink.borrow_mut().append(&mut got);
    });
    world.send(Ping(1));
    assert!(schedule.run(&mut world).is_ok());
    assert!(schedule.run(&mut world).is_ok());
    world.send(Ping(2));
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*seen.borrow(), vec![1, 2]);
}

#[test]
fn an_event_reader_reads_each_event_once_whenever_it_is_asked() {
    let world = world();
    let mut reader = EventReader::<Ping>::default();
    let mut copy = reader.clone();
    world.send(Ping(1));
    world.send(Ping(2));
    assert_eq!(
        reader.read(&world).iter().map(|p| p.0).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(reader.read(&world).is_empty());
    world.send(Ping(3));
    assert_eq!(reader.read(&world).len(), 1);

    copy.skip(&world);
    world.send(Ping(4));
    assert_eq!(
        copy.read(&world).iter().map(|p| p.0).collect::<Vec<_>>(),
        vec![4]
    );
    assert_eq!(
        format!("{:?}", EventReader::<Ping>::new()),
        "EventReader { next_id: 0 }"
    );
    assert_eq!(format!("{copy:?}"), "EventReader { next_id: 4 }");
}

#[test]
fn a_reader_survives_being_stored_and_restarts_when_the_world_went_back() {
    let mut world = world();
    let saved = world.clone();
    world.send(Ping(1));
    world.send(Ping(2));
    let mut reader = EventReader::<Ping>::new();
    assert_eq!(reader.read(&world).len(), 2);

    let mut out = Writer::new();
    reader.encode(&mut out);
    let mut restored =
        EventReader::<Ping>::decode(&mut Reader::new(out.as_bytes())).expect("eight bytes decode");
    assert_eq!(restored.read(&world).len(), 0);

    world.copy_from(&saved);
    assert!(
        restored.read(&world).is_empty(),
        "a position past the end starts from the end"
    );
    world.send(Ping(9));
    assert_eq!(
        restored
            .read(&world)
            .iter()
            .map(|p| p.0)
            .collect::<Vec<_>>(),
        vec![9]
    );
    assert!(EventReader::<Ping>::decode(&mut Reader::new(&[1, 2])).is_err());
}

#[test]
fn a_reader_of_a_channel_that_does_not_exist_reads_nothing() {
    let world = World::new();
    let mut reader = EventReader::<Ping>::new();
    assert!(reader.read(&world).is_empty());
    assert_eq!(reader.read(&world).len(), 0);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "no channel for")]
fn sending_without_opening_a_channel_is_a_contract_violation() {
    World::new().send(Ping(1));
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "no channel for")]
fn sending_later_without_a_channel_is_one_too() {
    World::new().send_in(2, Ping(1));
}

#[test]
fn a_copy_carries_the_unflushed_events_and_the_waiting_ones() {
    let mut world = world();
    world.send(Ping(1));
    world.send_in(2, Ping(2));
    world.flush_events();
    world.send(Ping(3));
    world.send_in(2, Ping(4));
    let copy = world.clone();
    assert_eq!(drain(&copy), vec![1, 3]);
    assert_eq!(copy.digest(), world.digest());
    let mut copy = copy;
    copy.end_tick();
    copy.end_tick();
    assert_eq!(drain(&copy), vec![2, 4]);

    let mut target = world.clone();
    target.end_tick();
    target.end_tick();
    target.copy_from(&world);
    assert_eq!(drain(&target), vec![1, 3]);
    assert_eq!(target.digest(), world.digest());
}

#[test]
fn an_undescribed_channel_is_left_empty_by_a_copy() {
    let mut world = World::new();
    world.add_event::<u8>();
    world.send(1_u8);
    world.flush_events();
    let copy = world.clone();
    assert!(copy.events::<u8>().is_empty());
    assert_eq!(world.events::<u8>().len(), 1);

    let mut target = World::new();
    target.add_event::<u8>();
    target.send(7_u8);
    target.flush_events();
    target.copy_from(&world);
    assert!(
        target.events::<u8>().is_empty(),
        "the old timeline does not leak"
    );
}

#[test]
fn schedules_keep_their_own_read_positions() {
    let mut world = world();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let make = |name: &'static str| {
        let sink = Rc::clone(&seen);
        move |world: &mut World| {
            let count = world.events::<Ping>().len();
            sink.borrow_mut().push((name, count));
        }
    };
    let mut play = Schedule::new();
    play.add_system(Stage::Update, make("play").named("play"));
    let mut pause = Schedule::new();
    pause.add_system(Stage::Update, make("pause").named("pause"));

    world.send(Ping(1));
    assert!(play.run(&mut world).is_ok());
    assert!(pause.run(&mut world).is_ok());
    assert!(play.run(&mut world).is_ok());
    assert_eq!(*seen.borrow(), vec![("play", 1), ("pause", 1), ("play", 0)]);
}
