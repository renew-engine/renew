# renew-world

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/world) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The gameplay object layer: the container a game's simulation is written
against. Entities carry components, systems are plain functions that query
them, events and deferred commands connect systems, a 3D hierarchy places
things, and a schedule fixes the order everything runs in. All of it is
deterministic, fixed point and single-threaded.

**At a glance**

- Entities with generational handles, queries of one to six terms, and change detection
- Deferred commands, typed double-buffered events, and a 3D parent/child transform hierarchy
- An ordered per-tick schedule with stages and states
- Prefabs and snapshots, with validated restore from bytes
- Deterministic: queries visit entities in ascending index order

## What exists

- **`World`** — entities (generational handles from `renew-ecs`) and storage
  for components of any `'static` type; spawn, recursive despawn, insert,
  remove, bundles (tuples of components, joined with `and`); resources (one
  value per type, lendable with the whole world through `resource_scope`);
  observers for component add / remove, entity spawn / despawn, and
  enabled-state flips.
- **Queries** — one to six terms (`&T`, `&mut T`, `Mut<T>`, `Option<_>`,
  `Entity`) narrowed by `with` / `without` / `added` / `changed` /
  `in_layers`, visited in ascending entity-index order by `for_each`, or by
  `iter` when every term only reads. `in_slots` and `staggered` cut a pass
  into per-tick slices.
- **Change detection** — every component row carries the stamp it was added
  and last written at; a scheduled system's filters compare against that
  system's own previous run.
- **Commands** — spawn / despawn / insert / remove / reparent queued from
  inside a query and applied, in order, at stage boundaries.
- **Events** — typed, double-buffered channels, read in send order by
  `world.events::<E>()` (each scheduled system has its own position in each
  channel) or an `EventReader`; `send_in` delivers an event a number of
  ticks later (a heap: thousands waiting cost only the ones that are due).
- **Hierarchy** — `Parent` / `Children`, `LocalTransform` (translation,
  rotation, per-axis scale) composed into `GlobalTransform` for dirty
  subtrees only, parent before child; reparenting with or without keeping
  the world pose; enabled / disabled subtrees; `Name`, `Tags`, `Layers`;
  lookup by name, by `/`-separated path, and by component up or down the
  tree.
- **`Schedule`** — the stages of a tick (startup, first, pre-update,
  fixed-update, update, post-update, last), systems with `before` / `after`
  constraints, system sets, run conditions, game states with enter / exit
  systems and a transition queue, and a begin / end probe for a profiler.
- **Time** — a tick counter and a fixed step, `FixedClock` (elapsed
  microseconds in, whole ticks out, exactly, for whoever owns the real
  clock), `Timer`, `Cooldown`, `Lifetime` (despawn after N ticks), and a
  seeded random stream with order-independent keyed sub-streams
  (`rng().keyed(purpose, subject)`).
- **Description and persistence** — the `Component` trait (a stable name
  and an encoding revision over `Encode`'s encode / decode), written by
  hand or by `component!`; prefabs (an entity tree as data, instantiated
  with overrides, or captured from and duplicated in a live world);
  whole-world `snapshot` / `restore`, `Clone` / `copy_from` for rollback,
  `digest`, and `digest_sections` to see which component diverged when two
  runs disagree. A component whose layout changes raises its revision and
  reads its own old saves in `decode_revision`; one that is removed from
  the game is `retire`d by name, so old saves still load.

## Contract

- **Everything advances per tick, never per frame.** `Schedule::run` is one
  tick: startup (once per world), queued state transitions, every stage
  once, then `World::end_tick` — the tick counter advances, events age,
  delayed events fall due. `run_frame(world, n)` is `n` ticks and nothing
  else. There is no stage that follows the frame rate, so the state after a
  given number of ticks, and its digest, do not depend on how those ticks
  were grouped into rendered frames. Frame-rate code (drawing,
  interpolation, input sampling) lives outside the schedule and reads the
  world between ticks.
- **Deterministic.** Queries visit entities by ascending index; components
  are numbered in registration order; events and commands keep the order
  they were sent in; systems run by their declared constraints and
  otherwise in the order they were added. There is no hash map, clock,
  thread or float anywhere in the crate.
- **Structure needs `&mut World`; values need `&World`.** Spawning,
  despawning, inserting and removing take the world exclusively, so none of
  them can happen under a running query — queue them with
  `world.commands()`. Component values, resources and events are reached
  through `&World` and borrow-checked per type at run time, which is what
  lets a query's closure read another component, send an event or push a
  command.
- **Observers hold the world shared.** An observer can read and write
  values, send events and queue commands; it cannot change structure
  itself. What it queues is applied as soon as the change that called it is
  complete, one command after another — so a rule like "when this goes,
  that goes" chains to any length without one change ever running inside
  another, and no observer can leave a change half done. A command an
  observer queued counts as the observer's: what it queues joins the same
  cascade. A cascade past a million commands is cut. Observers act on
  behalf of a change, not of the system that made it: `world.events()`
  read in one returns everything buffered and moves no system's position.
- **Despawning goes children first.** Each entity's remove and despawn
  observers run while its own links are intact; then it is taken off its
  parent's child list. A parent's observers therefore find their children
  already gone from the list, and no list ever names a dead entity.
- **One exclusive borrow per type at a time.** Holding `&mut Health` from a
  query and asking the world for another `Health` inside it is a contract
  violation: a debug assertion in development builds; in release the second
  access sees nothing (`None`, or an empty query). The same holds for
  `in_layers` under another query's `&mut Layers`. Read what you need
  first, or put both needs in one query.
- **The hierarchy is changed only through the world.** `Parent` and
  `Children` are two views of one relation; they are readable everywhere
  and never lent out for writing. Inserting `Parent::new(p)` attaches,
  removing it detaches; a link `set_parent` refuses replaces nothing.
- **Described state is the simulation state.** A component, resource or
  event type that implements `Component` and is registered takes part in
  `snapshot`, `digest`, `Clone`, `copy_from` and prefabs; after `restore`
  or `copy_from` a world has exactly the described state of its source and
  the same digest. The digest and the snapshot bytes are a function of
  that state alone — not of when an event channel was last flushed. A
  stable name can be registered by one type only.
  Anything undescribed is stored and queried like the rest and left out of
  all of those; `World::undescribed` lists it, and a reproducible
  simulation wants that list empty. Game states added through the schedule
  are described.
- **Disabled subtrees are invisible to queries** unless the query says
  `include_disabled()`. Nothing else about them changes.
- **A query that takes `&mut T` stamps `T` changed on every entity it
  visits.** Take `Mut<T>` to stamp only what is actually written.
- **Input is validated, and bounded.** `restore` and `Prefab::from_bytes`
  check everything before changing anything, reserve nothing on the word of
  a stored count, and run in near-linear time in the size of the input; a refused snapshot
  or prefab leaves the world exactly as it was. A stale handle is answered
  as "not alive" by every call that takes one.

## Three systems

```rust
use renew_world::prelude::*;
use renew_world::RegisterError;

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

/// Damage: apply the hits this system has not seen yet; announce and remove
/// whatever they kill.
fn apply_damage(world: &mut World) {
    for hit in world.events::<Hit>().iter() {
        let Some(mut health) = world.get_mut::<Health>(hit.target) else { continue };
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
    let Some(mut spawner) = world.resource_mut::<Spawner>() else { return };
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
    world.register_resource(Spawner { timer: Timer::repeating(30), spawned: 0 })?;

    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::FixedUpdate, spawn_enemies)
        .add_system(Stage::FixedUpdate, movement.after("spawn_enemies"))
        .add_system(Stage::FixedUpdate, apply_damage.after("movement"))
        .add_system(Stage::PostUpdate, propagate_transforms);
    Ok((world, schedule))
}

// One tick:  schedule.run(&mut world)?;
// A rendered frame that owes `n` ticks:  schedule.run_frame(&mut world, clock.advance(elapsed_micros))?;
```

## Performance

Measured on the development machine (shared, so figures vary by a few
tens of percent between runs), release build, best of 300 runs. A
`(&mut A, &B)` `for_each` over 10,000 entities doing an integer add per
entity: 20 µs; a read-only `iter` over the same pair, about 30 µs; each
`with` / `without` filter adds about 1 ns per entity — a query with no
filter, mask or stagger checks one enabled flag per entity and nothing
else. One entity carrying a rare
component among 100,000, named by a term or by a `with` filter: under a
microsecond, because such a query walks that component's rows rather than
every slot. Propagating a 5,000-node hierarchy: 0.7 ms when every node is
dirty, 6 µs with ten dirty nodes, 5 µs with none. For a 5,000-entity world:
digest 0.1–0.15 ms, `copy_from` into a world of the same shape 16 µs.
Restoring a single 100,000-deep parent chain (a 6.6 MB snapshot): 12 ms.
Despawning 20,000 children of one parent one at a time, oldest first or
newest first: 1–2 ms; in an order that takes each from the middle of the
list outward, about 100 ms (80–200 ms across runs) — a child leaves either
end of its parent's list for free and the middle at the cost of a search
and a shift.

Once a game has reached its working size, a tick allocates nothing, and
neither does a rollback (`copy_from`) into a world of the same shape:
entity table, component rows, described resources and event channels are
copied into the buffers already there. `tests/steady_state.rs` holds both
with a counting allocator. Two things still allocate: `global_of` on a
node more than 24 levels deep, and copying a game component whose `Clone`
allocates — a derived `Clone` re-allocates in `clone_from`, so a component
that owns a buffer and is copied every rollback wants `clone_from` written
by hand (the built-in `Children`, `Name` and `Tags` do).

## What is not there

- **No stage that follows the frame rate**, by design — see the contract.
- **No archetypes and no parallel systems.** Storage is one sparse set per
  component type; a query walks slots (or the rarest column it requires)
  and probes the rest; systems run one at a time.
- **No custom stages**: the seven are fixed. No system removal (a system can
  be switched off).
- **No shear.** A rotated child of a non-uniformly scaled parent keeps its
  own axes (the transform is translation / rotation / scale, not a matrix).
- **No nested tuple bundles.** Any `'static` type may be a component, so a
  tuple inside a tuple cannot be told from one; `Bundle::and` joins bundles
  instead, and inserting a tuple as a component trips a debug assertion.
- **No relations other than parent / child**; a component may store an
  `Entity`, and prefabs remap it.
- **No proc-macro derive.** `component!` covers structs whose fields
  implement `Encode`; `encode_enum!` covers field-less enums; anything else
  implements `Encode` and `Component` by hand.
- **No compression or file I/O.** A snapshot is plain bytes for a caller to
  store. The snapshot layout itself has one version and no migration
  between layouts yet; each component migrates its own values.
- **`World` is not `Send`**: observers and resources are not required to be.
- **Events sent into a world that is not ticking are kept**, not aged: a
  caller that keeps sending without running ticks calls `update_events`
  itself, or the channel grows.
- An `EventReader` kept outside the world is not rolled back with it; keep
  readers that must survive a rollback inside a described resource.
- What each system has seen (change stamps, event read positions) is kept
  per schedule, by a hash of its systems. A world can alternate between
  schedules (play and pause, say) and each picks up where it left off; it
  remembers four besides the running one, the one left longest ago dropped
  first. A schedule the world has not met — a save loaded by a build whose
  systems changed — starts as if its systems had never run.
- The 2D hierarchy in `renew-scene` is separate and unchanged.

## Using renew-world 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-world = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-world --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
