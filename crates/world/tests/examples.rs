//! The systems shown in the README, compiled and run as written there.

use renew_world::RegisterError;
use renew_world::prelude::*;

component! { pub struct Velocity(pub Vec3); }
component! { pub struct Health { pub current: i32, pub max: i32 } }
component! { pub struct Enemy; }
component! { pub struct Hit { pub target: Entity, pub amount: i32 } }
component! { pub struct Died { pub entity: Entity } }
component! { pub struct Spawner { pub timer: Timer, pub spawned: u32 } }

/// Movement: integrate velocity into the local transform.
fn movement(world: &mut World) {
    let dt = world.delta();
    world
        .query::<(&mut LocalTransform, &Velocity)>()
        .for_each(|(transform, velocity)| transform.translation += velocity.0 * dt);
}

/// Damage: apply the hits sent since this system last ran; announce and
/// remove whatever they kill.
fn apply_damage(world: &mut World) {
    for hit in world.events::<Hit>().iter() {
        let Some(mut health) = world.get_mut::<Health>(hit.target) else {
            continue;
        };
        health.current -= hit.amount;
        if health.current <= 0 {
            world.send(Died { entity: hit.target });
            world.commands().despawn(hit.target);
        }
    }
}

/// A spawner: every time its timer completes, queue a new enemy somewhere
/// along the far edge.
fn spawn_enemies(world: &mut World) {
    let Some(mut spawner) = world.resource_mut::<Spawner>() else {
        return;
    };
    if spawner.timer.tick() {
        spawner.spawned += 1;
        let x = world.rng().range(-10, 10);
        world.commands().spawn((
            Enemy,
            LocalTransform::from_xyz(x, 0, 20),
            Velocity(Vec3::from_ints(0, 0, -2)),
            Health { current: 3, max: 3 },
        ));
    }
}

fn build() -> Result<(World, Schedule), RegisterError> {
    let mut world = World::with_seed(1);
    world.register::<Velocity>()?;
    world.register::<Health>()?;
    world.register::<Enemy>()?;
    world.register_event::<Hit>()?;
    world.register_event::<Died>()?;
    world.register_resource(Spawner {
        timer: Timer::repeating(30),
        spawned: 0,
    })?;

    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::FixedUpdate, spawn_enemies)
        .add_system(Stage::FixedUpdate, movement.after("spawn_enemies"))
        .add_system(Stage::FixedUpdate, apply_damage.after("movement"))
        .add_system(Stage::PostUpdate, propagate_transforms);
    Ok((world, schedule))
}

/// Run the example game for a while, hitting every enemy once a second.
fn play(ticks: u32) -> (World, u64) {
    let built = build();
    assert!(built.is_ok(), "every stable name is used once");
    let Ok((mut world, mut schedule)) = built else {
        return (World::new(), 0);
    };
    let mut deaths = EventReader::<Died>::new();
    let mut died = 0;
    let mut targets = Vec::new();
    for tick in 0..ticks {
        if tick % 60 == 59 {
            targets.clear();
            world
                .query::<Entity>()
                .with::<Enemy>()
                .entities(&mut targets);
            for target in &targets {
                world.send(Hit {
                    target: *target,
                    amount: 2,
                });
            }
        }
        assert_eq!(schedule.run(&mut world), Ok(()));
        died += deaths.read(&world).len();
    }
    let digest = world.digest();
    assert!(died > 0, "two hits kill a three-point enemy");
    (world, digest)
}

#[test]
fn the_readme_systems_play_out_the_same_every_time() {
    let (world, digest) = play(600);
    let (_, again) = play(600);
    assert_eq!(digest, again, "same seed, same inputs, same world");
    assert!(world.undescribed().is_empty(), "everything is described");

    // Twenty spawns in 600 ticks; enemies older than two hits are gone.
    assert_eq!(
        world.resource::<Spawner>().map(|spawner| spawner.spawned),
        Some(20)
    );
    let alive = world.query::<Entity>().with::<Enemy>().count();
    assert!(alive > 0 && alive < 20, "{alive} enemies alive");
    // Nothing has moved away from the edge it started on, and everything
    // alive has an up-to-date world transform.
    for (local, global) in world.query::<(&LocalTransform, &GlobalTransform)>().iter() {
        assert!(local.translation.z <= Fixed::from_int(20));
        assert_eq!(local.translation, global.translation);
    }
}
