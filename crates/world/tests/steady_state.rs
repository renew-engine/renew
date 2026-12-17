//! What a running game costs the heap once it has reached its working size:
//! nothing, for a tick and for a rollback.
//!
//! Counted by the engine's own counting allocator, installed for this test
//! binary only. Its counters are process-wide, so this file holds a single
//! test, and each measured window is retried a few times so that a stray
//! allocation from the test harness itself cannot fail it.

use renew_memory::{CountingAllocator, counters};
use renew_world::prelude::*;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

component! {
    #[derive(Copy)]
    pub struct Velocity(pub Vec3);
}
component! { pub struct Bullet { pub age: u32 } }
component! { pub struct Hit { pub damage: u32 } }
component! { pub struct Score { pub hits: u32, pub ticks: u32 } }

/// A small game that does a bit of everything each tick: moves things,
/// spawns and despawns by command (a root and a child), sends and reads an
/// event, sends a delayed one, keeps score in a described resource, and
/// propagates transforms.
fn game() -> (World, Schedule) {
    let mut world = World::with_seed(9);
    assert!(world.register::<Velocity>().is_ok());
    assert!(world.register::<Bullet>().is_ok());
    assert!(world.register_event::<Hit>().is_ok());
    assert!(world.register_resource(Score { hits: 0, ticks: 0 }).is_ok());
    let gun = world.spawn((LocalTransform::IDENTITY, Velocity(Vec3::from_ints(0, 1, 0))));
    for x in 0..8 {
        world.spawn_child(gun, (LocalTransform::from_xyz(x, 0, 0),));
    }
    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::FixedUpdate, |world: &mut World| {
            let dt = world.delta();
            world
                .query::<(&mut LocalTransform, &Velocity)>()
                .for_each(|(transform, velocity)| transform.translation += velocity.0 * dt);
        })
        .add_system(Stage::FixedUpdate, move |world: &mut World| {
            // The oldest bullet goes, a new one comes: a steady population.
            world
                .query::<(Entity, &mut Bullet)>()
                .for_each(|(bullet, state)| {
                    state.age += 1;
                    if state.age > 3 {
                        world.commands().despawn(bullet);
                        world.send(Hit { damage: state.age });
                    }
                });
            world.commands().spawn_child(
                gun,
                (
                    Bullet { age: 0 },
                    LocalTransform::IDENTITY,
                    Velocity(Vec3::from_ints(0, 0, 1)),
                ),
            );
            world.send_in(2, Hit { damage: 0 });
        })
        .add_system(Stage::FixedUpdate, |world: &mut World| {
            let hits = u32::try_from(world.events::<Hit>().len()).unwrap_or(0);
            if let Some(mut score) = world.resource_mut::<Score>() {
                score.hits += hits;
                score.ticks += 1;
            }
        })
        .add_system(Stage::PostUpdate, propagate_transforms);
    (world, schedule)
}

#[test]
fn a_running_game_and_its_rollbacks_allocate_nothing_once_warm() {
    let (mut world, mut schedule) = game();
    // Everything that may allocate happens out here: every buffer grows to
    // its working size.
    assert_eq!(schedule.run_frame(&mut world, 60), Ok(()));
    let saved = world.clone();
    assert_eq!(schedule.run_frame(&mut world, 10), Ok(()));
    world.copy_from(&saved);
    assert_eq!(schedule.run_frame(&mut world, 10), Ok(()));
    world.copy_from(&saved);

    let ticking = counters::quiet_window(5, || {
        let _ = schedule.run_frame(&mut world, 100);
    });
    assert!(ticking.is_ok(), "a steady tick allocated: {ticking:?}");

    let rolling_back = counters::quiet_window(5, || {
        for _ in 0..10 {
            world.copy_from(&saved);
            let _ = schedule.run_frame(&mut world, 5);
        }
    });
    assert!(
        rolling_back.is_ok(),
        "a rollback into a warm world allocated: {rolling_back:?}"
    );

    // The windows measured real work.
    world.copy_from(&saved);
    let _ = schedule.run_frame(&mut world, 5);
    let score = world
        .resource::<Score>()
        .map(|score| (score.hits, score.ticks));
    assert!(score.is_some_and(|(hits, ticks)| hits > 0 && ticks == 65));
    assert!(world.count::<Bullet>() > 0);
}
