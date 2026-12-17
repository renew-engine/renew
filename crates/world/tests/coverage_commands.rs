//! Deferred changes: every kind of command, and the observers that queue them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use renew_world::prelude::*;

component! { #[derive(Debug, PartialEq, Copy)] pub struct Hp(pub u32); }
component! { #[derive(Debug, PartialEq, Copy)] pub struct Mark(pub u32); }

fn world() -> World {
    let mut world = World::new();
    assert!(world.register::<Hp>().is_ok());
    assert!(world.register::<Mark>().is_ok());
    world
}

#[test]
fn queued_changes_wait_until_applied_and_then_run_in_order() {
    let mut world = world();
    let victim = world.spawn((Hp(1), Mark(1)));
    let boss = world.spawn_empty();
    let kid = world.spawn_empty();
    let commands = world.commands();
    assert!(commands.is_empty());
    commands.remove::<Mark>(victim);
    commands.set_enabled(boss, false);
    commands.set_parent(kid, Some(boss));
    commands.insert(kid, Hp(7));
    commands.spawn((Hp(9),));
    commands.spawn_child(boss, (Hp(10),));
    commands.add(|world| {
        world.spawn((Mark(3),));
    });
    assert_eq!(commands.len(), 7);
    assert!(!commands.is_empty());
    assert!(world.has::<Mark>(victim), "nothing has happened yet");
    assert_eq!(world.entity_count(), 3);

    world.apply_commands();
    assert!(world.commands().is_empty());
    assert!(!world.has::<Mark>(victim));
    assert!(!world.is_self_enabled(boss));
    assert_eq!(world.parent(kid), Some(boss));
    assert_eq!(world.get_copied::<Hp>(kid), Some(Hp(7)));
    assert_eq!(world.entity_count(), 6);
    assert_eq!(world.child_count(boss), 2);
    assert_eq!(world.count::<Mark>(), 1);
}

#[test]
fn a_child_is_detached_by_a_command_and_the_dead_are_left_alone() {
    let mut world = world();
    let parent = world.spawn_empty();
    let child = world.spawn_child(parent, ());
    let gone = world.spawn_empty();
    world.despawn(gone);
    let commands = world.commands();
    commands.set_parent(child, None);
    commands.set_parent(child, Some(gone));
    commands.set_parent(parent, Some(child));
    commands.set_parent(parent, Some(parent));
    commands.despawn(gone);
    commands.despawn(parent);
    commands.spawn_child(parent, (Hp(1),));
    commands.insert(gone, Hp(2));
    commands.remove::<Hp>(gone);
    world.apply_commands();
    assert!(!world.is_alive(parent));
    assert_eq!(world.parent(child), None, "detached before the parent went");
    assert!(world.is_alive(child));
    assert_eq!(
        world.count::<Hp>(),
        0,
        "nothing was spawned under a dead parent"
    );
    assert_eq!(world.entity_count(), 1);
}

#[test]
fn a_command_that_queues_another_runs_in_the_same_apply() {
    let mut world = world();
    world.commands().add(|world| {
        world.commands().add(|world| {
            world.spawn((Hp(5),));
        });
    });
    world.apply_commands();
    assert_eq!(world.count::<Hp>(), 1);
    assert!(world.commands().is_empty());
}

#[test]
fn an_observer_queues_changes_that_run_when_the_change_that_called_it_is_done() {
    let mut world = world();
    let order = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&order);
    world.on_add::<Hp>(move |world, entity| {
        sink.borrow_mut().push("observer");
        world.commands().insert(entity, Mark(1));
        world.commands().set_enabled(entity, false);
        world.commands().remove::<Mark>(entity);
        world.commands().set_parent(entity, None);
    });
    let e = world.spawn((Hp(1),));
    order.borrow_mut().push("after spawn");
    assert_eq!(*order.borrow(), vec!["observer", "after spawn"]);
    assert!(
        !world.has::<Mark>(e),
        "inserted, then removed, by the cascade"
    );
    assert!(!world.is_self_enabled(e));
}

#[test]
fn a_cascade_of_consequences_runs_to_its_end() {
    let mut world = world();
    world.on_add::<Mark>(|world, entity| {
        let Some(mark) = world.get_copied::<Mark>(entity) else {
            return;
        };
        if mark.0 < 40 {
            world.commands().spawn((Mark(mark.0 + 1),));
        }
    });
    world.spawn((Mark(0),));
    assert_eq!(world.count::<Mark>(), 41);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "observers kept queueing changes past")]
fn a_runaway_cascade_is_cut_and_reported() {
    let mut world = world();
    world.on_add::<Mark>(|world, _| {
        world.commands().spawn((Mark(0),));
    });
    world.spawn((Mark(0),));
}

#[test]
#[cfg(not(debug_assertions))]
fn a_runaway_cascade_is_cut_off_in_release() {
    let mut world = world();
    let calls = Rc::new(Cell::new(0_u32));
    let counter = Rc::clone(&calls);
    world.on_add::<Mark>(move |world, _| {
        counter.set(counter.get() + 1);
        world.commands().spawn((Mark(0),));
    });
    world.spawn((Mark(0),));
    assert!(calls.get() > 1000 && calls.get() < u32::MAX);
    assert!(world.commands().is_empty());
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "commands kept queueing commands")]
fn commands_that_always_queue_more_are_cut_after_a_bound() {
    fn again(world: &mut World) {
        world.commands().add(again);
    }
    let mut world = world();
    world.commands().add(again);
    world.apply_commands();
}

fn step(counter: Rc<Cell<u32>>) -> impl FnOnce(&mut World) + 'static {
    move |world| {
        counter.set(counter.get() + 1);
        if counter.get() < 100 {
            world.commands().add(step(Rc::clone(&counter)));
        }
    }
}

#[test]
fn counting_how_many_rounds_a_bounded_cascade_takes_is_stable() {
    let mut world = world();
    let rounds = Rc::new(Cell::new(0_u32));
    let counter = Rc::clone(&rounds);
    world.commands().add(step(counter));
    world.apply_commands();
    assert_eq!(rounds.get(), 100);
}
