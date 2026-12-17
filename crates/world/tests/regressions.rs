//! Regression tests: each test is named for the property it guards.

use std::panic::{AssertUnwindSafe, catch_unwind};

use renew_world::prelude::*;
use renew_world::{Reader, SnapshotError, Writer};

component! {
    #[derive(Debug, PartialEq)]
    pub struct Health { pub current: i32, pub max: i32 }
}
component! {
    #[derive(Debug, PartialEq, Copy)]
    pub struct Velocity(pub Vec3);
}
component! {
    #[derive(Debug, PartialEq)]
    pub struct Counter { pub value: u32 }
}
component! {
    #[derive(Debug, PartialEq)]
    pub struct Boom { pub depth: u32 }
}
component! {
    #[derive(Debug, PartialEq)]
    pub struct Wide { pub a: u64, pub b: u64 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Playing,
    Over,
}
encode_enum!(Phase { Playing = 0, Over = 1 });

// ── Stale handles ───────────────────────────────────────────────────────

#[test]
fn a_stale_handle_never_reaches_the_entity_that_took_its_slot() {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    let old = world.spawn(());
    world.despawn(old);
    let new = world.spawn(());
    assert_eq!(old.index(), new.index(), "the slot is reused");
    let kid = world.spawn_child(new, (Health { current: 1, max: 1 },));
    let grandkid = world.spawn_child(kid, ());

    let mut below = Vec::new();
    world.descendants(old, &mut below);
    assert_eq!(below, Vec::<Entity>::new());
    assert_eq!(world.find_in_descendants::<Health>(old), None);
    world.despawn_children(old);
    assert!(world.is_alive(kid) && world.is_alive(grandkid));
    assert_eq!(world.children(new), vec![kid]);

    // The rest of the surface, with the same stale handle.
    assert!(!world.despawn(old));
    assert_eq!(world.root(old), old);
    assert!(!world.is_ancestor(old, grandkid));
    assert_eq!(world.find_in_ancestors::<Health>(old), None);
    assert_eq!(world.find_child(old, "x"), None);
    assert_eq!(world.find_from(old, ""), None);
    assert_eq!(world.global_of(old), GlobalTransform::IDENTITY);
    world.set_enabled(old, false);
    assert!(world.is_enabled(new));
    world.set_global(old, GlobalTransform::IDENTITY);
    assert!(!world.has::<LocalTransform>(new));
    world.set_sibling_index(old, 0);
    world.remove_parent(old);
    assert!(world.duplicate(old).is_err());
    assert_eq!(world.insert(old, Health { current: 9, max: 9 }), None);
    assert!(!world.has::<Health>(new));
    let mut above = Vec::new();
    world.ancestors(old, &mut above);
    assert_eq!(above, Vec::<Entity>::new());
    assert!(world.set_parent(old, kid).is_err() && world.set_parent(kid, old).is_err());
    assert_eq!(world.query::<Entity>().get(old, |entity| entity), None);
}

// ── Ticks, not frames ───────────────────────────────────────────────────

/// A small game with everything the frame grouping used to leak into:
/// movement and propagation, a delayed event, a state change that gates a
/// system, and a chain of events.
fn partition_game() -> (World, Schedule) {
    let mut world = World::with_seed(3);
    assert!(world.register::<Velocity>().is_ok());
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Counter>().is_ok());
    assert!(world.register_event::<Boom>().is_ok());
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    world.spawn((
        LocalTransform::IDENTITY,
        Velocity(Vec3::from_ints(60, 0, 0)),
        Health { current: 0, max: 0 },
    ));
    let mut schedule = Schedule::new();
    assert!(
        schedule
            .add_state(&mut world, "phase", Phase::Playing)
            .is_ok()
    );
    schedule
        .add_system(Stage::FixedUpdate, |world: &mut World| {
            let dt = world.delta();
            world
                .query::<(&mut LocalTransform, &Velocity)>()
                .for_each(|(transform, velocity)| transform.translation += velocity.0 * dt);
        })
        .add_system(Stage::FixedUpdate, |world: &mut World| {
            // What a fixed-step system reads of the world transform.
            world
                .query::<(&GlobalTransform, &mut Health)>()
                .for_each(|(global, health)| {
                    health.max = i32::try_from(global.translation.x.to_bits()).unwrap_or(i32::MAX);
                });
        })
        .add_system(Stage::FixedUpdate, |world: &mut World| {
            if world.tick() == 0 {
                world.send_in(1, Boom { depth: 0 });
            }
            if world.tick() == 1 {
                world.set_state(Phase::Over);
            }
            let heard = world.events::<Boom>().len();
            if let Some(mut counter) = world.resource_mut::<Counter>() {
                counter.value += 1000 * u32::try_from(heard).unwrap_or(0);
            }
        })
        .add_system(
            Stage::FixedUpdate,
            (|world: &mut World| {
                if let Some(mut counter) = world.resource_mut::<Counter>() {
                    counter.value += 1;
                }
            })
            .run_if(in_state(Phase::Playing)),
        )
        .add_system(Stage::PostUpdate, propagate_transforms);
    (world, schedule)
}

fn run_partition(frames: &[u32]) -> (u64, Vec<(String, u64)>, u32) {
    let (mut world, mut schedule) = partition_game();
    for &steps in frames {
        assert_eq!(schedule.run_frame(&mut world, steps), Ok(()));
    }
    let counter = world
        .resource::<Counter>()
        .map_or(0, |counter| counter.value);
    (world.digest(), world.digest_sections(), counter)
}

#[test]
fn the_simulation_does_not_depend_on_how_ticks_are_grouped_into_frames() {
    let reference = run_partition(&[1; 12]);
    for frames in [
        &[2, 2, 2, 2, 2, 2][..],
        &[3, 3, 6],
        &[12],
        &[0, 5, 0, 0, 7, 0],
        &[1, 11],
        &[4, 4, 4],
    ] {
        let grouped = run_partition(frames);
        assert_eq!(grouped.2, reference.2, "counter with frames {frames:?}");
        let differing: Vec<&str> = grouped
            .1
            .iter()
            .zip(&reference.1)
            .filter(|(ours, theirs)| ours != theirs)
            .map(|(ours, _)| ours.0.as_str())
            .collect();
        assert_eq!(
            differing,
            Vec::<&str>::new(),
            "sections with frames {frames:?}"
        );
        assert_eq!(grouped.0, reference.0, "digest with frames {frames:?}");
    }
    // The delayed event was heard exactly once, and the gated system ran on
    // ticks 0 and 1 and the tick the transition took effect before.
    assert_eq!(reference.2 / 1000, 1);
}

// ── Events a system sent itself ─────────────────────────────────────────

#[test]
fn a_system_sees_the_events_it_sent_itself_on_its_next_run() {
    let mut world = World::new();
    assert!(world.register_event::<Boom>().is_ok());
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::FixedUpdate, |world: &mut World| {
        let mut deepest = None;
        for boom in world.events::<Boom>().iter() {
            deepest = Some(boom.depth);
            if boom.depth < 3 {
                world.send(Boom {
                    depth: boom.depth + 1,
                });
            }
        }
        if let (Some(depth), Some(mut counter)) = (deepest, world.resource_mut::<Counter>()) {
            counter.value = counter.value * 10 + depth + 1;
        }
    });
    world.send(Boom { depth: 0 });
    for _ in 0..6 {
        assert_eq!(schedule.run(&mut world), Ok(()));
    }
    // Depths 0, 1, 2, 3 on four successive runs, each seen once.
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(1234)
    );
}

// ── Copies and restores ─────────────────────────────────────────────────

#[test]
fn restore_and_copy_from_leave_exactly_the_described_state_of_the_source() {
    // A resource the snapshot did not hold is gone after restoring it.
    let mut world = World::new();
    assert!(world.register_resource(Counter { value: 1 }).is_ok());
    world.remove_resource::<Counter>();
    let (digest, bytes) = (world.digest(), world.snapshot());
    world.insert_resource(Counter { value: 99 });
    assert_eq!(world.restore(&bytes), Ok(()));
    assert!(!world.has_resource::<Counter>());
    assert_eq!(world.digest(), digest);

    // A resource that appeared after the rollback point is rolled away.
    let saved = world.clone();
    assert!(world.register_resource(Counter { value: 5 }).is_ok());
    world.copy_from(&saved);
    assert!(!world.has_resource::<Counter>());
    assert_eq!(world.digest(), saved.digest());
}

component! { pub struct C1(pub u8); }
component! { pub struct C2(pub u8); }
component! { pub struct C3(pub u8); }
component! { pub struct C4(pub u8); }
component! { pub struct C5(pub u8); }
component! { pub struct C6(pub u8); }

#[test]
fn copying_into_a_fresh_world_keeps_the_source_component_numbering() {
    let mut source = World::new();
    assert!(source.register::<C1>().is_ok());
    assert!(source.register::<C2>().is_ok());
    assert!(source.register::<C3>().is_ok());
    assert!(source.register::<C4>().is_ok());
    assert!(source.register::<C5>().is_ok());
    assert!(source.register::<C6>().is_ok());
    source.spawn((C1(1), C2(2), C3(3), C4(4), C5(5), C6(6)));
    let mut copy = World::new();
    copy.copy_from(&source);
    let ids = |world: &World| {
        [
            world.component_id::<C1>(),
            world.component_id::<C2>(),
            world.component_id::<C3>(),
            world.component_id::<C4>(),
            world.component_id::<C5>(),
            world.component_id::<C6>(),
        ]
    };
    assert_eq!(ids(&copy), ids(&source));
    assert_eq!(copy.digest(), source.digest());
}

// ── Stored values and the digest ────────────────────────────────────────

fn bytes_of<T: Encode>(value: &T) -> Vec<u8> {
    let mut out = Writer::new();
    value.encode(&mut out);
    out.into_bytes()
}

#[test]
fn stored_values_that_would_break_the_world_are_refused() {
    // Tags stored out of order would make lookups miss.
    let (low, high) = (TagId(1), TagId(2));
    let good = bytes_of(&Tags::one(low).with(high));
    assert!(Tags::decode(&mut Reader::new(&good)).is_ok());
    let mut swapped = good.clone();
    let (first, second) = swapped[4..].split_at_mut(8);
    first.swap_with_slice(second);
    assert!(Tags::decode(&mut Reader::new(&swapped)).is_err());

    // A change stamp at the ceiling would end change detection.
    let world = World::new();
    let mut bytes = world.snapshot();
    bytes[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    let mut target = World::new();
    assert!(matches!(
        target.restore(&bytes),
        Err(SnapshotError::Invalid { .. })
    ));
}

#[test]
fn the_digest_notices_the_top_bits_of_wide_fields() {
    let digest_of = |a: u64, b: u64| {
        let mut world = World::new();
        assert!(world.register::<Wide>().is_ok());
        world.spawn((Wide { a, b },));
        world.digest()
    };
    let zero = digest_of(0, 0);
    assert_ne!(digest_of(1 << 63, 1 << 63), zero);
    for top in 1..=255_u64 {
        assert_ne!(digest_of(top << 56, top << 56), zero, "top byte {top}");
    }
}

// ── Observers ───────────────────────────────────────────────────────────

component! { pub struct Body; }
component! {
    #[derive(Copy)]
    pub struct Linked(pub Entity);
}
component! { pub struct Marker; }

/// A world is sound when it can read back what it writes.
fn assert_sound(world: &World) {
    let bytes = world.snapshot();
    let mut copy = world.clone();
    assert_eq!(
        copy.restore(&bytes),
        Ok(()),
        "the world's own snapshot is refused"
    );
    assert_eq!(copy.digest(), world.digest());
}

fn observed_world() -> World {
    let mut world = World::new();
    assert!(world.register::<Body>().is_ok());
    assert!(world.register::<Linked>().is_ok());
    assert!(world.register::<Marker>().is_ok());
    assert!(world.register::<Health>().is_ok());
    world
}

#[test]
fn an_observer_that_despawns_does_so_after_the_change_and_never_recurses() {
    // "When the body goes, the entity goes."
    let mut world = observed_world();
    world.on_remove::<Body>(|world, entity| world.commands().despawn(entity));
    let entity = world.spawn((Body,));
    assert!(world.remove::<Body>(entity).is_some());
    assert!(!world.is_alive(entity));

    // "When one of a linked pair goes, the other goes."
    let mut world = observed_world();
    world.on_despawn(|world, entity| {
        if let Some(Linked(other)) = world.get_copied::<Linked>(entity) {
            world.commands().despawn(other);
        }
    });
    let a = world.spawn_empty();
    let b = world.spawn((Linked(a),));
    world.insert(a, Linked(b));
    assert!(world.despawn(a));
    assert!(!world.is_alive(a) && !world.is_alive(b));
    assert_sound(&world);

    // A chain long enough that one despawn inside another would run out of
    // stack: each link takes the next with it.
    let mut previous = world.spawn_empty();
    let first = previous;
    for _ in 0..50_000 {
        let next = world.spawn_empty();
        world.insert(previous, Linked(next));
        previous = next;
    }
    assert!(world.despawn(first));
    assert_eq!(world.entity_count(), 0);
    assert_sound(&world);
}

#[test]
fn observers_cannot_leave_the_world_half_changed() {
    // An add observer that kills what a prefab is still being built into.
    let mut world = observed_world();
    world.on_add::<Marker>(|world, entity| world.commands().despawn(entity));
    let mut prefab = Prefab::new();
    let node = prefab.add_node(None);
    prefab.insert(node, &Marker);
    prefab.insert(node, &Health { current: 5, max: 5 });
    let built = world.instantiate(&prefab);
    assert!(built.is_ok_and(|entity| !world.is_alive(entity)));
    assert_eq!(
        world.count::<Health>(),
        0,
        "no row is left on a slot with no entity"
    );
    let fresh = world.spawn_empty();
    assert!(!world.has::<Health>(fresh));
    assert_sound(&world);

    // A despawn observer that tries to move a dying child under a survivor.
    let mut world = observed_world();
    let survivor = world.spawn_empty();
    let doomed = world.spawn_empty();
    let child = world.spawn_child(doomed, ());
    world.on_despawn(move |world, entity| {
        if entity == doomed {
            world.commands().set_parent(child, Some(survivor));
        }
    });
    world.despawn(doomed);
    assert_eq!(world.children(survivor), Vec::<Entity>::new());
    let newcomer = world.spawn_empty();
    let newcomers_child = world.spawn_child(newcomer, ());
    world.despawn(survivor);
    assert!(world.is_alive(newcomers_child));
    assert_sound(&world);

    // An observer on the parent link that kills the parent being linked to.
    let mut world = observed_world();
    let parent = world.spawn_empty();
    let child = world.spawn_empty();
    world.on_add::<Parent>(move |world, _| world.commands().despawn(parent));
    assert_eq!(world.set_parent(child, parent), Ok(()));
    assert!(!world.is_alive(parent) && !world.is_alive(child));
    assert_sound(&world);
}

// ── Restoring is not a change ───────────────────────────────────────────

#[test]
fn restoring_a_snapshot_runs_no_observer() {
    let mut world = World::new();
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    world.on_enabled_changed(|world, _, _| {
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += 1;
        }
    });
    let parent = world.spawn_empty();
    world.spawn_child(parent, ());
    world.spawn_child(parent, ());
    world.set_enabled(parent, false);
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(3)
    );
    let (digest, bytes) = (world.digest(), world.snapshot());
    assert_eq!(world.restore(&bytes), Ok(()));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(3)
    );
    assert_eq!(world.digest(), digest);
}

// ── The parent link ─────────────────────────────────────────────────────

/// What a contract violation gives back: an assertion in development builds
/// (`None` here), the documented nothing in release builds (`Some`). Each
/// violation is tried on its own, so every one of them is exercised in both.
fn violation<R>(attempt: impl FnOnce() -> R) -> Option<R> {
    let outcome = catch_unwind(AssertUnwindSafe(attempt));
    assert_eq!(
        outcome.is_err(),
        cfg!(debug_assertions),
        "a contract violation asserts in development builds, and only there"
    );
    outcome.ok()
}

/// Writing a parent link directly would put the two halves of the hierarchy
/// out of step. It is a contract violation: asserted in development builds,
/// answered with nothing in release builds — and either way not done.
#[test]
fn a_parent_link_is_never_lent_out_for_writing() {
    let mut world = World::new();
    let a = world.spawn_empty();
    let b = world.spawn_empty();
    let c = world.spawn_child(a, ());
    let visits = |visit: &dyn Fn(&mut u32)| {
        let mut visited = 0;
        visit(&mut visited);
        visited
    };
    let refusals = [
        violation(|| world.get_mut::<Parent>(c).is_none()),
        violation(|| world.get_mut::<Children>(a).is_none()),
        violation(|| 0 == visits(&|count| world.query::<&mut Parent>().for_each(|_| *count += 1))),
        violation(|| {
            0 == visits(&|count| world.query::<Mut<Children>>().for_each(|_| *count += 1))
        }),
        violation(|| {
            0 == visits(&|count| {
                world
                    .query::<(Entity, Option<&mut Parent>)>()
                    .for_each(|_| *count += 1);
            })
        }),
        violation(|| world.query::<&mut Parent>().get(c, |_| ()).is_none()),
    ];
    for refused in refusals.into_iter().flatten() {
        assert!(refused, "a refused write must hand nothing out");
    }
    assert_eq!(world.parent(c), Some(a));
    assert_eq!(world.get_copied::<Parent>(c).map(Parent::get), Some(a));
    assert_eq!(
        (world.children(a), world.children(b)),
        (vec![c], Vec::new())
    );
    assert_sound(&world);
}

// ── Hostile numbers ─────────────────────────────────────────────────────

#[test]
fn hostile_numbers_are_answered_not_obeyed() {
    // A count with nothing behind it fails at once, whatever the element.
    let mut huge = u32::MAX.to_le_bytes().to_vec();
    huge.extend_from_slice(&[7; 64]);
    assert!(Vec::<[Fixed; 32]>::decode(&mut Reader::new(&huge)).is_err());
    assert!(Vec::<Body>::decode(&mut Reader::new(&huge)).is_err());
    assert!(Prefab::from_bytes(&huge).is_err());
    let mut prefab = b"RNPF".to_vec();
    prefab.extend_from_slice(&1_u32.to_le_bytes());
    prefab.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(Prefab::from_bytes(&prefab).is_err());

    // Zero, reversed and enormous arguments.
    let mut world = World::new();
    let entity = world.spawn((Layers::layer(99),));
    assert_eq!(world.get_copied::<Layers>(entity), Some(Layers::NONE));
    let (start, end) = (5, 2);
    assert_eq!(world.query::<Entity>().in_slots(start..end).count(), 0);
    assert_eq!(world.query::<Entity>().staggered(0, u64::MAX).count(), 1);
    assert_eq!(world.rng().below(0), 0);
    assert_eq!(world.rng().range(5, -5), 5);
    assert!(world.rng().range(i32::MIN, i32::MAX) < i32::MAX);
    world.set_sibling_index(entity, usize::MAX);
    world.set_delta(Fixed::ZERO);
    assert_eq!(world.ticks_for(Fixed::ONE), 0);
    world.set_delta(Fixed::from_int(-1));
    assert_eq!(world.ticks_for(Fixed::ONE), 0);
    assert_eq!(renew_world::ticks_for(Fixed::from_int(-3), Fixed::ONE), 0);
    world.add_event::<u8>();
    world.send_in(u32::MAX, 1_u8);
    world.end_tick();
    assert!(world.events::<u8>().is_empty());

    // Transforms with nothing to divide by, and nowhere to look.
    let flat = world.spawn((LocalTransform::IDENTITY.with_scale(Vec3::ZERO),));
    let inside = world.spawn_child(flat, (LocalTransform::from_xyz(1, 2, 3),));
    assert_eq!(world.set_parent_keep_global(inside, None), Ok(()));
    assert_eq!(world.set_parent_keep_global(inside, Some(flat)), Ok(()));
    world.set_global(inside, GlobalTransform::IDENTITY);
    assert_eq!(world.global_of(flat).inverse_apply(Vec3::ONE), Vec3::ONE);
    let mut here = LocalTransform::from_xyz(4, 4, 4);
    here.look_at(Vec3::from_ints(4, 4, 4), Vec3::ZERO);
    assert_eq!(here.rotation, Quat::IDENTITY);
    assert_eq!(world.propagate_transforms().dirty, 2);

    let mut never = Timer::once(0);
    assert!(never.tick() && never.finished() && never.fraction() == Fixed::ONE);
    let mut clock = renew_world::FixedClock::new(0).with_max_steps(0);
    assert_eq!(
        clock.advance(u64::MAX),
        1,
        "a rate and a cap of zero are read as one"
    );
    assert_eq!(clock.advance(0), 0);
    let mut cooldown = Cooldown::new();
    cooldown.trigger(u64::MAX, u32::MAX);
    assert!(!cooldown.ready(u64::MAX - 1));
}

#[test]
fn a_fixed_clock_owes_exactly_the_steps_that_fit() {
    // One hour of 144 Hz frames at 60 steps a second.
    let mut clock = renew_world::FixedClock::new(60);
    let frames = 144 * 3600_u64;
    let steps: u64 = (0..frames).map(|_| u64::from(clock.advance(6_944))).sum();
    assert_eq!(steps, frames * 6_944 * 60 / 1_000_000);
    assert_eq!(steps, 215_986);
}

// ── Stable names ────────────────────────────────────────────────────────

mod elsewhere {
    use renew_world::component;
    component! { pub struct Counter { pub other: u8 } }
    component! { pub struct Boom { pub loud: bool } }
}

#[test]
fn two_types_cannot_claim_one_stable_name() {
    use renew_world::RegisterError;
    fn taken(name: &'static str) -> impl Fn(RegisterError) -> bool {
        move |error| matches!(error, RegisterError::NameTaken { name: taken, .. } if taken == name)
    }
    let mut world = World::new();
    assert!(world.register::<Counter>().is_ok());
    assert!(
        world.register::<Counter>().is_ok(),
        "registering again is harmless"
    );
    assert!(
        world
            .register::<elsewhere::Counter>()
            .is_err_and(taken("Counter"))
    );

    assert!(world.register_resource(Counter { value: 1 }).is_ok());
    assert!(
        world
            .register_resource(elsewhere::Counter { other: 2 })
            .is_err_and(taken("Counter"))
    );
    assert!(!world.has_resource::<elsewhere::Counter>());
    assert!(world.register_event::<Boom>().is_ok());
    assert!(
        world
            .register_event::<elsewhere::Boom>()
            .is_err_and(taken("events:Boom"))
    );
    assert!(world.register_resource_as("events:Boom", 3_u8).is_err());
    // What was accepted round-trips.
    assert_sound(&world);
}

// ── Filters and bundles ─────────────────────────────────────────────────

#[test]
fn filters_and_bundles_have_no_hidden_limits() {
    let mut world = World::new();
    let entities: Vec<Entity> = (0..600)
        .map(|index| world.spawn((Layers(1 << (index % 4)),)))
        .collect();
    world.insert(entities[431], Body);

    // A rare component named only by a filter still finds its entity.
    assert_eq!(world.find::<Body>(), Some(entities[431]));
    let with: Vec<Entity> = world.query::<Entity>().with::<Body>().iter().collect();
    assert_eq!(with, vec![entities[431]]);
    assert_eq!(world.query::<&Layers>().with::<Body>().count(), 1);

    // A query may filter on the layers it is writing.
    let mut moved = 0;
    world
        .query::<&mut Layers>()
        .in_layers(0b0010)
        .for_each(|layers| {
            layers.0 <<= 4;
            moved += 1;
        });
    assert_eq!(moved, 150);
    assert_eq!(world.query::<Entity>().in_layers(0b0010).count(), 0);
    assert_eq!(
        world.query::<Mut<Layers>>().in_layers(0b10_0000).count(),
        150
    );

    // More filters than fit inline are still all applied.
    let narrowed = world
        .query::<Entity>()
        .with::<Layers>()
        .without::<Health>()
        .without::<Velocity>()
        .without::<Name>()
        .without::<Tags>()
        .without::<Lifetime>()
        .without::<Parent>()
        .without::<Children>()
        .without::<LocalTransform>()
        .without::<Body>()
        .count();
    assert_eq!(narrowed, 599);

    // Bundles join; nothing is stored as a tuple.
    let joined = world.spawn(
        (Health { current: 1, max: 1 },)
            .and((Body, Name::new("x")))
            .and(()),
    );
    assert!(world.has::<Health>(joined) && world.has::<Body>(joined) && world.has::<Name>(joined));
}

// ── Prefabs ─────────────────────────────────────────────────────────────

#[test]
fn a_refused_prefab_leaves_no_trace_and_overrides_mean_one_thing() {
    let mut world = observed_world();
    world.on_spawn(|world, _| world.commands().add(|_| {}));
    let mut prefab = Prefab::new();
    let node = prefab.add_node(None);
    prefab.insert(node, &Health { current: 5, max: 5 });
    prefab.insert(node, &Wide { a: 1, b: 2 });
    let before = world.digest();
    assert!(
        world.instantiate(&prefab).is_err(),
        "`Wide` is not registered here"
    );
    assert_eq!(world.digest(), before, "no slot was taken and given back");
    assert_eq!(world.entity_count(), 0);

    // The later of a set and a remove decides, baked or not.
    let base = {
        let mut base = Prefab::new();
        let node = base.add_node(None);
        base.insert(node, &Health { current: 1, max: 1 });
        base
    };
    let removed_then_set = Overrides::new()
        .remove::<Health>(node)
        .set(node, &Health { current: 9, max: 9 });
    let set_then_removed = Overrides::new()
        .set(node, &Health { current: 9, max: 9 })
        .remove::<Health>(node);
    for (overrides, expected) in [(removed_then_set, Some(9)), (set_then_removed, None)] {
        let direct = world.instantiate_with(&base, &overrides);
        let mut baked = base.clone();
        baked.apply(&overrides);
        let through = world.instantiate(&baked);
        for built in [direct, through] {
            let health = built
                .ok()
                .and_then(|entity| world.get::<Health>(entity).map(|health| health.current));
            assert_eq!(health, expected);
        }
    }
}

// ── States and schedules ────────────────────────────────────────────────

#[test]
fn game_state_is_simulation_state_and_exits_finish_before_enters() {
    let mut world = World::new();
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    let leftover = world.spawn((Name::new("left over from playing"),));
    let mut schedule = Schedule::new();
    assert!(
        schedule
            .add_state(&mut world, "phase", Phase::Playing)
            .is_ok()
    );
    schedule
        .on_exit(Phase::Playing, move |world: &mut World| {
            world.commands().despawn(leftover);
        })
        .on_enter(Phase::Over, |world: &mut World| {
            // What the exit system queued has been done by now.
            let names = u32::try_from(world.count::<Name>()).unwrap_or(u32::MAX);
            if let Some(mut counter) = world.resource_mut::<Counter>() {
                counter.value = 100 + names;
            }
        });
    assert_eq!(schedule.run(&mut world), Ok(()));
    let saved = world.clone();
    assert_eq!(
        saved.state::<Phase>(),
        Some(Phase::Playing),
        "a copy carries the state"
    );
    assert_eq!(world.undescribed(), Vec::<&str>::new());

    world.set_state(Phase::Over);
    assert_ne!(
        world.digest(),
        saved.digest(),
        "a queued change is state too"
    );
    assert_eq!(schedule.run(&mut world), Ok(()));
    assert_eq!(world.state::<Phase>(), Some(Phase::Over));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(100)
    );

    world.copy_from(&saved);
    assert_eq!(
        world.state::<Phase>(),
        Some(Phase::Playing),
        "and a rollback takes it back"
    );
    assert_eq!(world.digest(), saved.digest());
}

#[test]
fn a_world_that_meets_another_schedule_drops_what_it_remembered_of_the_first() {
    fn count_changed(world: &mut World) {
        let changed = u32::try_from(world.query::<&Health>().changed::<Health>().count());
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += changed.unwrap_or(0);
        }
    }
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    world.spawn((Health { current: 1, max: 1 },));
    let mut first = Schedule::new();
    first.add_system(Stage::Update, |_: &mut World| {});
    first.add_system(Stage::Update, count_changed);
    assert_eq!(first.run_frame(&mut world, 3), Ok(()));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(1)
    );
    let saved = world.snapshot();

    // The same save under a build whose schedule lost its first system: the
    // counting system now sits where the other one was. Rather than inherit
    // that system's history, it starts from none and sees the component once.
    let mut second = Schedule::new();
    second.add_system(Stage::Update, count_changed);
    assert_eq!(world.restore(&saved), Ok(()));
    assert_eq!(second.run_frame(&mut world, 3), Ok(()));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(2)
    );

    // Under the schedule that wrote it, nothing is seen twice.
    assert_eq!(world.restore(&saved), Ok(()));
    assert_eq!(first.run_frame(&mut world, 3), Ok(()));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(1)
    );
}

// ── Event positions and child order ─────────────────────────────────────

#[test]
fn a_stored_event_position_past_the_end_is_refused() {
    let mut world = World::new();
    assert!(world.register_event::<Boom>().is_ok());
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, |world: &mut World| {
        let _ = world.events::<Boom>().len();
    });
    world.send(Boom { depth: 0 });
    assert_eq!(schedule.run(&mut world), Ok(()));
    let bytes = world.snapshot();
    assert_eq!(world.restore(&bytes), Ok(()));

    // The channel is the last section, and it ends with the one system's
    // read position. A position beyond every event ever sent would hide the
    // events still to come from that system.
    let mut damaged = bytes.clone();
    let end = damaged.len();
    damaged[end - 8..].copy_from_slice(&u64::MAX.to_le_bytes());
    let before = world.digest();
    assert!(matches!(
        world.restore(&damaged),
        Err(SnapshotError::Invalid { section, .. }) if section == "events:Boom"
    ));
    assert_eq!(world.digest(), before);
}

#[test]
fn children_keep_their_order_however_siblings_leave() {
    let mut world = World::new();
    let parent = world.spawn_empty();
    let kids: Vec<Entity> = (0..7).map(|_| world.spawn_child(parent, ())).collect();
    world.despawn(kids[0]); // the oldest
    world.despawn(kids[6]); // the newest
    world.despawn(kids[3]); // one from the middle
    world.remove_parent(kids[4]); // a live one, detached
    assert_eq!(world.children(parent), vec![kids[1], kids[2], kids[5]]);
    world.set_sibling_index(kids[5], 0);
    assert_eq!(world.children(parent), vec![kids[5], kids[1], kids[2]]);
    assert_eq!(
        world
            .get::<Children>(parent)
            .and_then(|children| children.get(1)),
        Some(kids[1])
    );
    assert_sound(&world);
    for kid in [kids[1], kids[2], kids[5]] {
        world.despawn(kid);
    }
    assert!(!world.has::<Children>(parent));
}

// ── Delayed events and the digest ───────────────────────────────────────

#[test]
fn the_digest_does_not_depend_on_whether_delayed_events_were_flushed() {
    let mut world = World::new();
    assert!(world.register_event::<Boom>().is_ok());
    world.send_in(5, Boom { depth: 5 });
    world.flush_events();
    // Due before the one already waiting, and not folded in yet: sent
    // between ticks, as delayed input is.
    world.send_in(1, Boom { depth: 1 });
    let (digest, bytes) = (world.digest(), world.snapshot());

    let mut restored = World::new();
    assert!(restored.register_event::<Boom>().is_ok());
    assert_eq!(restored.restore(&bytes), Ok(()));
    assert_eq!(restored.digest(), digest, "after a restore");
    assert_eq!(restored.snapshot(), bytes);
    // Presentation code that peeks at events flushes the channel.
    assert!(world.events::<Boom>().is_empty());
    assert_eq!(world.digest(), digest, "after a read flushed the channel");
    world.flush_events();
    assert_eq!(world.digest(), digest, "after an explicit flush");

    let mut heard = Vec::new();
    for _ in 0..6 {
        world.end_tick();
        restored.end_tick();
        assert_eq!(world.digest(), restored.digest());
        heard.extend(world.events::<Boom>().iter().map(|boom| boom.depth));
    }
    heard.dedup();
    assert_eq!(heard, vec![1, 5]);
}

// ── Registering a state ─────────────────────────────────────────────────

#[test]
fn a_refused_add_state_keeps_the_state_the_world_had() {
    let mut world = World::new();
    let mut schedule = Schedule::new();
    assert!(
        schedule
            .add_state(&mut world, "phase", Phase::Playing)
            .is_ok()
    );
    world.set_state(Phase::Over);
    assert_eq!(schedule.run(&mut world), Ok(()));
    assert_eq!(world.state::<Phase>(), Some(Phase::Over));

    assert!(world.register_resource_as("state:taken", 7_u8).is_ok());
    let digest = world.digest();
    assert!(
        schedule
            .add_state(&mut world, "taken", Phase::Playing)
            .is_err()
    );
    assert_eq!(world.state::<Phase>(), Some(Phase::Over));
    assert_eq!(world.digest(), digest, "a refusal changes nothing");

    // Described again under another name, the state answers to that name
    // alone, and the old one is free for something else.
    assert!(
        schedule
            .add_state(&mut world, "mode", Phase::Playing)
            .is_ok()
    );
    assert_eq!(world.state::<Phase>(), Some(Phase::Over));
    assert!(world.register_resource_as("state:phase", 1_u16).is_ok());
    assert_sound(&world);
}

// ── Observers act on behalf of a change ─────────────────────────────────

#[test]
fn reading_events_in_an_observer_moves_no_systems_read_position() {
    let mut world = observed_world();
    assert!(world.register_event::<Boom>().is_ok());
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    // One observer peeks directly, another through a command it queues.
    world.on_add::<Health>(|world, _| {
        let _ = world.events::<Boom>().len();
    });
    world.on_add::<Body>(|world, _| {
        world.commands().add(|world| {
            let _ = world.events::<Boom>().len();
        });
    });
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, |world: &mut World| {
        world.spawn((Health { current: 1, max: 1 }, Body));
        let heard = u32::try_from(world.events::<Boom>().len()).unwrap_or(0);
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += heard;
        }
    });
    world.send(Boom { depth: 0 });
    assert_eq!(schedule.run(&mut world), Ok(()));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(1),
        "the system hears the event its observers peeked at"
    );
}

#[test]
fn a_chain_of_observer_commands_runs_to_its_end_without_a_schedule() {
    let mut world = observed_world();
    world.on_despawn(|world, entity| {
        if world.has::<Marker>(entity) {
            world.commands().add(|world| {
                world.commands().add(|world| {
                    world.commands().spawn((Body,));
                });
            });
        }
    });
    let marked = world.spawn((Marker,));
    assert!(world.despawn(marked));
    assert_eq!(world.count::<Body>(), 1);
    assert!(world.commands().is_empty(), "nothing is left waiting");
    assert_sound(&world);
}

#[test]
fn copying_a_world_brings_none_of_its_observers() {
    let mut source = observed_world();
    assert!(source.register_resource(Counter { value: 0 }).is_ok());
    assert!(source.register::<Velocity>().is_ok());
    let bump = |world: &World, _: Entity| {
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += 1;
        }
    };
    source.on_add::<Velocity>(bump);
    source.on_remove::<Velocity>(bump);
    let mut copy = World::new();
    copy.copy_from(&source);
    assert_eq!(copy.digest(), source.digest());
    let entity = copy.spawn((Velocity(Vec3::ZERO),));
    copy.despawn(entity);
    assert_eq!(
        copy.resource::<Counter>().map(|counter| counter.value),
        Some(0)
    );
}

// ── The hierarchy while it changes ──────────────────────────────────────

#[test]
fn a_parent_link_that_is_refused_replaces_nothing() {
    let mut world = World::new();
    let a = world.spawn_empty();
    let c = world.spawn_child(a, ());
    let dead = world.spawn_empty();
    world.despawn(dead);
    assert_eq!(world.insert(c, Parent::new(dead)), None);
    assert_eq!(world.parent(c), Some(a));
    let b = world.spawn_empty();
    assert_eq!(world.insert(c, Parent::new(b)).map(Parent::get), Some(a));
    assert_eq!(world.parent(c), Some(b));
    assert_eq!(
        world.insert(c, Parent::new(b)).map(Parent::get),
        Some(b),
        "the same link again replaces itself"
    );
}

#[test]
fn a_dying_parent_finds_its_children_already_gone_from_its_list() {
    let mut world = World::new();
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    let parent = world.spawn_empty();
    let kids = [world.spawn_child(parent, ()), world.spawn_child(parent, ())];
    world.on_despawn(move |world, entity| {
        let listed = world.children(entity);
        let dead_listed = listed.iter().filter(|kid| !world.is_alive(**kid)).count();
        // A child still sees itself under its parent; a parent sees no child.
        let own_link = world.children(parent).contains(&entity);
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += 1000 * u32::try_from(dead_listed).unwrap_or(0)
                + 100 * u32::try_from(listed.len()).unwrap_or(0)
                + u32::from(own_link);
        }
    });
    assert!(world.despawn(parent));
    assert!(kids.iter().all(|kid| !world.is_alive(*kid)));
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(2)
    );

    let parent = world.spawn_empty();
    for _ in 0..3 {
        world.spawn_child(parent, ());
    }
    world.despawn_children(parent);
    assert!(!world.has::<Children>(parent));
    assert_sound(&world);
}

#[test]
fn a_layer_mask_under_another_writer_is_a_borrow_conflict() {
    let mut world = World::new();
    world.spawn((Layers(1),));
    let inner = violation(|| {
        let mut inner = usize::MAX;
        world.query::<&mut Layers>().for_each(|_| {
            inner = world.query::<Entity>().in_layers(1).count();
        });
        inner
    });
    if let Some(inner) = inner {
        assert_eq!(inner, 0, "a conflicting query matches nothing");
    }
    // The query's own writing term still answers for the mask.
    assert_eq!(world.query::<&mut Layers>().in_layers(1).count(), 1);
    assert_eq!(world.query::<&Layers>().in_layers(1).count(), 1);
}

// ── More than one schedule ──────────────────────────────────────────────

#[test]
fn two_schedules_keep_separate_memories_of_what_their_systems_saw() {
    fn count_changed(world: &mut World) {
        let changed = u32::try_from(world.query::<&Health>().changed::<Health>().count());
        let heard = u32::try_from(world.events::<Boom>().len());
        if let Some(mut counter) = world.resource_mut::<Counter>() {
            counter.value += changed.unwrap_or(0) + 1000 * heard.unwrap_or(0);
        }
    }
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register_event::<Boom>().is_ok());
    assert!(world.register_resource(Counter { value: 0 }).is_ok());
    world.spawn((Health { current: 1, max: 1 },));
    let mut play = Schedule::new();
    play.add_system(Stage::Update, count_changed);
    let mut pause = Schedule::new();
    pause.add_system(Stage::Update, |_: &mut World| {});
    pause.add_system(Stage::Update, |world: &mut World| {
        let _ = world.events::<Boom>().len();
    });
    assert_eq!(play.run_frame(&mut world, 5), Ok(()));
    world.send(Boom { depth: 0 });
    for _ in 0..5 {
        assert_eq!(pause.run(&mut world), Ok(()));
        assert_eq!(play.run(&mut world), Ok(()));
    }
    // The component was seen once, when it was new; the event once, on
    // play's first run after it was sent.
    assert_eq!(
        world.resource::<Counter>().map(|counter| counter.value),
        Some(1001)
    );
    // What each schedule remembers is state: saved, restored and copied.
    assert_sound(&world);
    let saved = world.clone();
    assert_eq!(pause.run(&mut world), Ok(()));
    world.copy_from(&saved);
    assert_eq!(world.digest(), saved.digest());

    // Stored schedule memories that cannot occur are refused: the running
    // schedule listed again as parked, and more parked than are kept.
    let bytes = world.snapshot();
    let read_u64 = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default());
    let stamps = u32::from_le_bytes(bytes[64..68].try_into().unwrap_or_default()) as usize;
    let signature_at = 68 + 8 * stamps + 1;
    let parked_at = signature_at + 8;
    assert_eq!(bytes[parked_at..parked_at + 4], 1_u32.to_le_bytes());
    let mut itself = bytes.clone();
    let running = read_u64(signature_at).to_le_bytes();
    itself[parked_at + 4..parked_at + 12].copy_from_slice(&running);
    let mut crowded = bytes.clone();
    crowded[parked_at..parked_at + 4].copy_from_slice(&5_u32.to_le_bytes());
    let before = world.digest();
    for damaged in [itself, crowded] {
        assert!(matches!(
            world.restore(&damaged),
            Err(SnapshotError::Invalid { section, .. }) if section == "header"
        ));
    }
    assert_eq!(world.digest(), before);
}
