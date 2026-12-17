//! The hierarchy, the schedule, time utilities, prefabs and persistence.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;
use renew_world::{HierarchyError, PrefabError, ScheduleError, SnapshotError, SystemProbe};

component! {
    #[derive(Debug, PartialEq)]
    pub struct Health { pub current: i32, pub max: i32 }
}
component! {
    #[derive(Debug, PartialEq, Copy)]
    pub struct Target(pub Entity);
}
component! {
    #[derive(Debug, PartialEq)]
    pub struct Score { pub points: u32 }
}
component! {
    #[derive(Debug, PartialEq)]
    pub struct Hit { pub target: Entity, pub amount: i32 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Menu,
    Playing,
}
encode_enum!(Mode { Menu = 0, Playing = 1 });

const ENEMY: TagId = TagId::new("enemy");

fn at(x: i32, y: i32, z: i32) -> LocalTransform {
    LocalTransform::from_xyz(x, y, z)
}

fn close(a: Vec3, b: Vec3) -> bool {
    (a - b).length() < Fixed::from_ratio(1, 100)
}

fn global(world: &World, entity: Entity) -> GlobalTransform {
    assert!(
        world.has::<GlobalTransform>(entity),
        "the entity has been propagated"
    );
    world
        .get_copied::<GlobalTransform>(entity)
        .unwrap_or_default()
}

#[test]
fn transforms_propagate_parent_before_child_and_only_when_dirty() {
    let mut world = World::new();
    // The child is spawned first, so it holds the lower index: slot order
    // must not decide the composition order.
    let hand = world.spawn((at(1, 0, 0),));
    let arm = world.spawn((at(0, 2, 0),));
    let body =
        world.spawn((at(10, 0, 0).with_rotation(Quat::from_axis_angle(Vec3::Y, Angle::QUARTER)),));
    world.set_parent(arm, body).expect("a tree");
    world.set_parent(hand, arm).expect("a tree");
    let bystander = world.spawn((at(5, 5, 5),));

    let first = world.propagate_transforms();
    assert_eq!(first.recomputed, 4);
    // A quarter turn about +Y carries +X to -Z.
    assert!(close(
        global(&world, hand).translation,
        Vec3::from_ints(10, 2, -1)
    ));
    assert!(close(
        global(&world, bystander).translation,
        Vec3::from_ints(5, 5, 5)
    ));

    // Nothing moved: nothing is recomputed.
    assert_eq!(world.propagate_transforms().recomputed, 0);

    // Moving the middle of the chain recomputes it and what hangs off it.
    world
        .get_mut::<LocalTransform>(arm)
        .expect("alive")
        .translation = Vec3::from_ints(0, 3, 0);
    let since = world.change_tick();
    let again = world.propagate_transforms();
    assert_eq!((again.dirty, again.recomputed), (1, 2));
    assert!(close(
        global(&world, hand).translation,
        Vec3::from_ints(10, 3, -1)
    ));
    assert!(!world.changed_since::<GlobalTransform>(body, since.saturating_sub(1)));

    // Scale reaches the children's offsets.
    world.get_mut::<LocalTransform>(body).expect("alive").scale = Vec3::splat(Fixed::TWO);
    world.propagate_transforms();
    assert!(close(
        global(&world, hand).translation,
        Vec3::from_ints(10, 6, -2)
    ));
    assert_eq!(global(&world, hand).scale, Vec3::splat(Fixed::TWO));
}

#[test]
fn reparenting_can_keep_the_world_pose_and_loops_are_refused() {
    let mut world = World::new();
    let a =
        world.spawn((at(4, 0, 0).with_rotation(Quat::from_axis_angle(Vec3::Y, Angle::QUARTER)),));
    let b = world.spawn((at(0, 0, 7).with_scale(Vec3::splat(Fixed::TWO)),));
    let item = world.spawn_child(a, (at(1, 1, 1),));
    world.propagate_transforms();
    let before = global(&world, item);

    world.set_parent_keep_global(item, Some(b)).expect("a tree");
    assert_eq!(world.parent(item), Some(b));
    assert_eq!(world.children(a), Vec::<Entity>::new());
    assert_eq!(world.children(b), vec![item]);
    world.propagate_transforms();
    let after = global(&world, item);
    assert!(close(before.translation, after.translation));
    assert!(close(before.forward(), after.forward()));

    world.set_parent_keep_global(item, None).expect("alive");
    world.propagate_transforms();
    assert!(close(before.translation, global(&world, item).translation));

    world.set_parent(b, a).expect("a tree");
    world.set_parent(item, b).expect("a tree");
    assert_eq!(world.set_parent(a, item), Err(HierarchyError::WouldLoop));
    assert_eq!(world.set_parent(a, a), Err(HierarchyError::WouldLoop));
    assert_eq!(world.root(item), a);

    // Despawning the top takes the whole subtree.
    world.despawn(a);
    assert_eq!(world.entity_count(), 0);
}

#[test]
fn disabled_subtrees_are_skipped_and_names_resolve_paths() {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    let rig = world.spawn((Name::new("Rig"), Health { current: 1, max: 1 }));
    let arm = world.spawn_child(rig, (Name::new("Arm"), Health { current: 2, max: 2 }));
    let hand = world.spawn_child(arm, (Name::new("Hand"), Health { current: 3, max: 3 }));
    let other = world.spawn((Name::new("Other"), Health { current: 4, max: 4 }));

    assert_eq!(world.find_by_path("Rig/Arm/Hand"), Some(hand));
    assert_eq!(world.find_from(hand, "../.."), Some(rig));
    assert_eq!(world.find_by_name("Arm"), Some(arm));
    assert_eq!(world.find_by_path("Rig/Leg"), None);
    assert_eq!(world.path_of(hand), "Rig/Arm/Hand");

    world.set_enabled(arm, false);
    assert!(!world.is_enabled(hand));
    assert!(world.is_self_enabled(hand));
    let seen: Vec<Entity> = world.query::<Entity>().with::<Health>().iter().collect();
    assert_eq!(seen, vec![rig, other]);
    assert_eq!(world.query::<&Health>().include_disabled().count(), 4);

    // A child attached under a disabled node is disabled with it; moving it
    // out enables it again.
    let tool = world.spawn_child(hand, (Health { current: 5, max: 5 },));
    assert!(!world.is_enabled(tool));
    world.set_parent(tool, other).expect("a tree");
    assert!(world.is_enabled(tool));
    world.set_enabled(arm, true);
    assert!(world.is_enabled(hand));

    world.insert(other, Tags::one(ENEMY));
    world.insert(other, Layers::layer(3));
    let mut tagged = Vec::new();
    world.find_tagged(ENEMY, &mut tagged);
    assert_eq!(tagged, vec![other]);
    assert_eq!(world.query::<Entity>().in_layers(0b1000).count(), 1);
    assert_eq!(world.query::<Entity>().in_layers(0b0100).count(), 0);
}

#[derive(Default)]
struct Log(Vec<&'static str>);

fn log(world: &World, entry: &'static str) {
    if let Some(mut log) = world.resource_mut::<Log>() {
        log.0.push(entry);
    }
}

fn take_log(world: &World) -> Vec<&'static str> {
    world
        .resource_mut::<Log>()
        .map(|mut log| std::mem::take(&mut log.0))
        .unwrap_or_default()
}

#[test]
fn systems_run_in_constraint_order_and_cycles_are_reported() {
    let mut world = World::new();
    world.init_resource::<Log>();
    let mut schedule = Schedule::new();
    schedule
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "render-sync")).named("render-sync"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "movement"))
                .named("movement")
                .in_set("gameplay"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "input")).named("input"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "damage"))
                .named("damage")
                .in_set("gameplay"),
        )
        .add_system(
            Stage::First,
            (|world: &mut World| log(world, "first")).named("first"),
        )
        .add_system(
            Stage::Startup,
            (|world: &mut World| log(world, "startup")).named("startup"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "odd-ticks-only"))
                .named("odd")
                .run_if(not(every(2))),
        );
    schedule.configure_set(
        Stage::Update,
        "gameplay",
        SetConfig::new().after("input").before("render-sync"),
    );

    schedule.run(&mut world).expect("no cycle");
    // `input` has no constraint of its own; the set is what moves, behind it
    // and ahead of `render-sync`, which was added first.
    assert_eq!(
        take_log(&world),
        vec![
            "startup",
            "first",
            "input",
            "movement",
            "damage",
            "render-sync"
        ]
    );
    assert_eq!(world.tick(), 1);

    // Every stage of a tick sees the same tick number: the second tick is 1.
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(
        take_log(&world),
        vec![
            "first",
            "input",
            "movement",
            "damage",
            "render-sync",
            "odd-ticks-only"
        ]
    );

    // A constraint against a label nothing answers to is a mistake, not a
    // constraint that happens to be vacuous.
    let mut misspelt = Schedule::new();
    misspelt.add_system(Stage::Update, (|_: &mut World| {}).named("first"));
    misspelt.add_system(
        Stage::Update,
        (|_: &mut World| {}).named("second").after("frist"),
    );
    assert_eq!(
        misspelt.order(Stage::Update),
        Err(ScheduleError::UnknownLabel {
            system: "second",
            label: "frist"
        })
    );

    let mut looped = Schedule::new();
    looped.add_system(Stage::Update, (|_: &mut World| {}).named("a").after("b"));
    looped.add_system(Stage::Update, (|_: &mut World| {}).named("b").after("a"));
    assert_eq!(
        looped.run(&mut world),
        Err(ScheduleError::OrderingCycle {
            stage: Stage::Update,
            system: "a"
        })
    );
}

#[test]
fn state_transitions_run_exit_then_enter_and_gate_systems() {
    let mut world = World::new();
    world.init_resource::<Log>();
    let mut schedule = Schedule::new();
    assert!(schedule.add_state(&mut world, "mode", Mode::Menu).is_ok());
    schedule
        .on_enter(Mode::Menu, |world: &mut World| log(world, "enter menu"))
        .on_exit(Mode::Menu, |world: &mut World| log(world, "exit menu"))
        .on_enter(Mode::Playing, |world: &mut World| {
            log(world, "enter playing");
        })
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "play")).run_if(in_state(Mode::Playing)),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| world.set_state(Mode::Playing)).run_if(in_state(Mode::Menu)),
        );

    schedule.run(&mut world).expect("no cycle");
    assert_eq!(take_log(&world), vec!["enter menu"]);
    assert_eq!(
        world.state::<Mode>(),
        Some(Mode::Menu),
        "a change waits for the next frame"
    );

    schedule.run(&mut world).expect("no cycle");
    assert_eq!(take_log(&world), vec!["exit menu", "enter playing", "play"]);
    assert_eq!(world.state::<Mode>(), Some(Mode::Playing));
}

#[test]
fn the_probe_brackets_every_system_and_changed_filters_follow_the_system() {
    struct Recorder(Rc<RefCell<Vec<String>>>);
    impl SystemProbe for Recorder {
        fn begin(&mut self, stage: &'static str, system: &'static str) {
            self.0.borrow_mut().push(format!("+{stage}/{system}"));
        }
        fn end(&mut self, stage: &'static str, system: &'static str) {
            self.0.borrow_mut().push(format!("-{stage}/{system}"));
        }
    }

    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Score>().is_ok());
    assert!(world.register_resource(Score { points: 0 }).is_ok());
    let entity = world.spawn((Health { current: 3, max: 3 },));

    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule.set_probe(Box::new(Recorder(Rc::clone(&seen))));
    // Counts how many times it saw the component as changed since its own
    // previous run.
    schedule.add_system(
        Stage::Update,
        (|world: &mut World| {
            let changed = world.query::<&Health>().changed::<Health>().count();
            if let Some(mut score) = world.resource_mut::<Score>() {
                score.points += u32::try_from(changed).expect("small");
            }
        })
        .named("watch"),
    );
    schedule.run(&mut world).expect("no cycle");
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(
        world.resource::<Score>().map(|score| score.points),
        Some(1),
        "added counts once"
    );
    world.get_mut::<Health>(entity).expect("alive").current = 1;
    schedule.run(&mut world).expect("no cycle");
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(world.resource::<Score>().map(|score| score.points), Some(2));
    assert_eq!(
        seen.borrow().first().map(String::as_str),
        Some("+update/watch")
    );
    assert_eq!(seen.borrow().len(), 8);
}

#[test]
fn timers_cooldowns_and_lifetimes_count_ticks() {
    let mut once = Timer::once(3);
    assert_eq!(
        [once.tick(), once.tick(), once.tick(), once.tick()],
        [false, false, true, false]
    );
    assert!(once.finished());
    let mut repeating = Timer::repeating(2);
    let fired: Vec<bool> = (0..6).map(|_| repeating.tick()).collect();
    assert_eq!(fired, vec![false, true, false, true, false, true]);
    assert_eq!(
        Timer::from_seconds(Fixed::ONE, Fixed::from_ratio(1, 60), false).duration(),
        60
    );

    let mut cooldown = Cooldown::new();
    assert!(cooldown.try_trigger(10, 5));
    assert!(!cooldown.try_trigger(14, 5));
    assert_eq!(cooldown.remaining(12), 3);
    assert!(cooldown.try_trigger(15, 5));

    let mut world = World::new();
    let short = world.spawn((Lifetime(2),));
    let long = world.spawn((Lifetime(5),));
    let child = world.spawn_child(short, ());
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::FixedUpdate, despawn_expired);
    schedule.run(&mut world).expect("no cycle");
    assert!(world.is_alive(short));
    schedule.run(&mut world).expect("no cycle");
    assert!(!world.is_alive(short) && !world.is_alive(child) && world.is_alive(long));
}

fn populated() -> (World, Entity) {
    let mut world = World::with_seed(42);
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Target>().is_ok());
    assert!(world.register_resource(Score { points: 7 }).is_ok());
    assert!(world.register_event::<Hit>().is_ok());
    assert!(
        world
            .register_resource_as("mode", State::new(Mode::Menu))
            .is_ok()
    );
    let root = world.spawn((
        Name::new("Root"),
        at(1, 2, 3),
        Health {
            current: 9,
            max: 10,
        },
    ));
    let child = world.spawn_child(root, (Name::new("Child"), at(0, 1, 0), Target(root)));
    let gone = world.spawn((Health { current: 0, max: 1 },));
    world.despawn(gone);
    world.set_enabled(child, false);
    world.send(Hit {
        target: child,
        amount: 3,
    });
    world.send_in(
        5,
        Hit {
            target: root,
            amount: 4,
        },
    );
    world.propagate_transforms();
    let _ = world.rng().next_u64();
    world.advance_tick();
    (world, root)
}

#[test]
fn a_snapshot_round_trips_with_an_identical_digest() {
    let (world, root) = populated();
    let digest = world.digest();
    let bytes = world.snapshot();

    // A second world built by the same code path, then pushed off course.
    let (mut other, _) = populated();
    assert_eq!(
        other.digest(),
        digest,
        "the same history gives the same digest"
    );
    other.get_mut::<Health>(root).expect("alive").current = 1;
    let extra = other.spawn((Health { current: 5, max: 5 },));
    other.advance_tick();
    let _ = other.rng().next_u32();
    assert_ne!(other.digest(), digest);

    other.restore(&bytes).expect("a snapshot this world wrote");
    assert_eq!(other.digest(), digest);
    assert_eq!(other.snapshot(), bytes);
    assert!(!other.is_alive(extra));
    assert_eq!(
        other.get::<Health>(root).map(|health| health.current),
        Some(9)
    );
    assert_eq!(
        other
            .find_by_path("Root/Child")
            .and_then(|child| other.parent(child)),
        Some(root)
    );
    assert_eq!(other.state::<Mode>(), Some(Mode::Menu));
    assert_eq!(other.events::<Hit>().len(), 1);
    // The two worlds now continue identically.
    assert_eq!(other.rng().next_u64(), world.rng().next_u64());
    assert_eq!(other.spawn_empty(), world.clone().spawn_empty());

    // The in-memory rollback path agrees with the byte path.
    // (The draw above moved `world` on, so compare against it as it is now.)
    let saved = world.clone();
    assert_eq!(saved.digest(), world.digest());
    assert_ne!(saved.digest(), digest);
    other.despawn(root);
    other.copy_from(&saved);
    assert_eq!(other.digest(), world.digest());
}

#[test]
fn a_damaged_snapshot_is_refused_and_changes_nothing() {
    let (world, _) = populated();
    let bytes = world.snapshot();
    let (mut target, _) = populated();
    target.advance_tick();
    let before = target.digest();

    assert_eq!(target.restore(b"nope"), Err(SnapshotError::NotASnapshot));
    let mut wrong_version = bytes.clone();
    wrong_version[4] = 99;
    assert_eq!(
        target.restore(&wrong_version),
        Err(SnapshotError::UnsupportedVersion(99))
    );
    // Every truncation is refused, and so is every single flipped byte that
    // the validation can see; none may leave the world half-written.
    for cut in 0..bytes.len() {
        assert!(target.restore(&bytes[..cut]).is_err(), "truncated at {cut}");
        assert_eq!(target.digest(), before);
    }
    for index in (8..bytes.len()).step_by(7) {
        let mut damaged = bytes.clone();
        damaged[index] ^= 0xFF;
        if target.restore(&damaged).is_err() {
            assert_eq!(target.digest(), before, "byte {index}");
        } else {
            target
                .restore(&target.snapshot())
                .expect("what restored is itself valid");
            let (fresh, _) = populated();
            target.copy_from(&fresh);
            target.advance_tick();
        }
    }

    // A world that never registered a stored type says which one.
    let mut bare = World::new();
    assert_eq!(
        bare.restore(&bytes),
        Err(SnapshotError::UnknownSection("Health".to_owned()))
    );
}

#[test]
fn prefabs_instantiate_repeatedly_with_overrides_and_remapped_handles() {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    assert!(world.register::<Target>().is_ok());

    let mut prefab = Prefab::new();
    let body = prefab.add_node(None);
    let turret = prefab.add_node(Some(body));
    prefab.insert(body, &Name::new("Tank"));
    prefab.insert(
        body,
        &Health {
            current: 50,
            max: 50,
        },
    );
    prefab.insert(body, &at(0, 0, 0));
    prefab.insert(turret, &Name::new("Turret"));
    prefab.insert(turret, &at(0, 1, 0));
    // The turret aims at its own body: a handle to another node.
    prefab.insert(turret, &Target(Prefab::node_entity(body)));
    let prefab = Prefab::from_bytes(&prefab.to_bytes()).expect("a prefab round-trips");

    let first = world.instantiate(&prefab).expect("registered");
    let second = world
        .instantiate_with(
            &prefab,
            &Overrides::new()
                .set(body, &at(20, 0, 0))
                .set(
                    body,
                    &Health {
                        current: 5,
                        max: 50,
                    },
                )
                .remove::<Name>(turret),
        )
        .expect("registered");
    assert_ne!(first, second);
    assert_eq!(world.entity_count(), 4);

    let first_turret = world.find_child(first, "Turret").expect("named");
    assert_eq!(
        world.get_copied::<Target>(first_turret),
        Some(Target(first))
    );
    let second_turret = world.children(second)[0];
    assert_eq!(
        world.get_copied::<Target>(second_turret),
        Some(Target(second))
    );
    assert!(!world.has::<Name>(second_turret));
    assert_eq!(
        world.get::<Health>(second).map(|health| health.current),
        Some(5)
    );
    world.propagate_transforms();
    assert!(close(
        global(&world, second_turret).translation,
        Vec3::from_ints(20, 1, 0)
    ));

    // Capturing a live subtree gives a prefab that instantiates to an equal one.
    let captured = Prefab::from_entity(&world, second);
    let third = world.instantiate(&captured).expect("registered");
    assert_eq!(Prefab::from_entity(&world, third), captured);

    // A world missing a component type refuses, and leaves nothing behind.
    let mut bare = World::new();
    assert_eq!(
        bare.instantiate(&prefab),
        Err(PrefabError::UnknownComponent("Health".to_owned()))
    );
    assert_eq!(bare.entity_count(), 0);
}

/// A component whose stored layout changed: revision 0 held whole points,
/// revision 1 holds tenths. Old saves are read by converting.
#[derive(Clone, Debug, PartialEq)]
struct Armour {
    tenths: u32,
}

impl Encode for Armour {
    fn encode(&self, out: &mut renew_world::Writer) {
        out.u32(self.tenths);
    }

    fn decode(input: &mut renew_world::Reader<'_>) -> Result<Self, renew_world::DecodeError> {
        Ok(Self {
            tenths: input.u32()?,
        })
    }
}

impl Component for Armour {
    const NAME: &'static str = "Armour";
    const REVISION: u32 = 1;

    fn decode_revision(
        input: &mut renew_world::Reader<'_>,
        revision: u32,
    ) -> Result<Self, renew_world::DecodeError> {
        match revision {
            1 => Self::decode(input),
            0 => Ok(Self {
                tenths: u32::from(input.u8()?) * 10,
            }),
            _ => Err(renew_world::DecodeError::Invalid(
                "an Armour from the future",
            )),
        }
    }
}

/// The same component as an older build wrote it.
#[derive(Clone)]
struct OldArmour(u8);

impl Encode for OldArmour {
    fn encode(&self, out: &mut renew_world::Writer) {
        out.u8(self.0);
    }

    fn decode(input: &mut renew_world::Reader<'_>) -> Result<Self, renew_world::DecodeError> {
        Ok(Self(input.u8()?))
    }
}

impl Component for OldArmour {
    const NAME: &'static str = "Armour";
}

#[test]
fn a_component_reads_saves_written_at_an_older_revision() {
    let mut old = World::new();
    assert!(old.register::<OldArmour>().is_ok());
    let entity = old.spawn((OldArmour(7),));
    let mut prefab = Prefab::new();
    let node = prefab.add_node(None);
    prefab.insert(node, &OldArmour(3));

    let mut new = World::new();
    assert!(new.register::<Armour>().is_ok());
    new.restore(&old.snapshot())
        .expect("the old layout is still read");
    assert_eq!(
        new.get::<Armour>(entity).map(|armour| armour.tenths),
        Some(70)
    );
    let spawned = new.instantiate(&prefab).expect("registered");
    assert_eq!(
        new.get::<Armour>(spawned).map(|armour| armour.tenths),
        Some(30)
    );

    // And the other direction is refused rather than misread.
    let mut older = World::new();
    assert!(older.register::<OldArmour>().is_ok());
    assert!(older.restore(&new.snapshot()).is_err());

    // A build that dropped the component altogether refuses the save until it
    // says the name is retired; then the data is skipped, on purpose.
    let mut without = World::new();
    assert_eq!(
        without.restore(&old.snapshot()),
        Err(SnapshotError::UnknownSection("Armour".to_owned()))
    );
    without.retire("Armour");
    without
        .restore(&old.snapshot())
        .expect("retired data is skipped");
    assert!(without.is_alive(entity));
    assert!(without.instantiate(&prefab).is_ok());
}

#[test]
fn work_can_be_spread_over_ticks_and_entities_found_through_the_tree() {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    let entities: Vec<Entity> = (0..10)
        .map(|index| {
            world.spawn((Health {
                current: index,
                max: 10,
            },))
        })
        .collect();

    // Three ticks of "every third entity" visit each entity exactly once.
    let mut visited = Vec::new();
    for tick in 0..3 {
        world
            .query::<Entity>()
            .with::<Health>()
            .staggered(3, tick)
            .entities(&mut visited);
    }
    visited.sort_unstable();
    assert_eq!(visited, entities);
    // A cursor over slot ranges does the same in order.
    let mut in_ranges = Vec::new();
    for start in (0..10).step_by(4) {
        world
            .query::<Entity>()
            .in_slots(start..start + 4)
            .entities(&mut in_ranges);
    }
    assert_eq!(in_ranges, entities);

    world.set_parent(entities[1], entities[0]).expect("a tree");
    world.set_parent(entities[2], entities[1]).expect("a tree");
    world.insert(entities[0], Name::new("Top"));
    world.insert(entities[2], Tags::one(ENEMY));
    assert_eq!(
        world.find_in_ancestors::<Name>(entities[2]),
        Some(entities[0])
    );
    assert_eq!(
        world.find_in_descendants::<Tags>(entities[0]),
        Some(entities[2])
    );
    let mut above = Vec::new();
    world.ancestors(entities[2], &mut above);
    assert_eq!(above, vec![entities[1], entities[0]]);

    let copy = world.duplicate(entities[1]).expect("alive");
    assert_eq!(world.parent(copy), Some(entities[0]));
    let below = world.children(copy);
    assert_eq!(below.len(), 1);
    assert!(world.has_tag(below[0], ENEMY));
    assert_eq!(
        world.get::<Health>(below[0]).map(|health| health.current),
        Some(2)
    );

    // The same key gives the same roll, whatever else was drawn.
    let purpose = renew_world::StreamId::from_name("loot");
    let first = world.rng().keyed(purpose, entities[3].to_bits()).next_u64();
    let _ = world.rng().next_u64();
    assert_eq!(
        world.rng().keyed(purpose, entities[3].to_bits()).next_u64(),
        first
    );
    assert_ne!(
        world.rng().keyed(purpose, entities[4].to_bits()).next_u64(),
        first
    );
}

#[test]
fn a_restored_world_is_not_started_twice() {
    fn setup(world: &mut World) {
        world.spawn((Name::new("Level"),));
    }
    let mut world = World::new();
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Startup, setup);
    schedule.run(&mut world).expect("no cycle");
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(world.count::<Name>(), 1);
    let saved = world.snapshot();

    // A fresh process: new world, new schedule, then the save is loaded.
    let mut loaded = World::new();
    let mut fresh = Schedule::new();
    fresh.add_system(Stage::Startup, setup);
    loaded.restore(&saved).expect("a snapshot this code wrote");
    assert!(loaded.has_started());
    fresh.run(&mut loaded).expect("no cycle");
    assert_eq!(
        loaded.count::<Name>(),
        1,
        "startup ran in the saved world already"
    );
    assert_eq!(loaded.tick(), 3);
}

#[test]
fn the_hierarchy_components_cannot_be_put_out_of_step() {
    let mut world = World::new();
    let top = world.spawn((Name::new("Top"),));
    // A parent link in a bundle is an attachment, not a loose component.
    let child = world.spawn((Parent::new(top), Name::new("Child")));
    assert_eq!(world.children(top), vec![child]);
    let other = world.spawn_empty();
    world.commands().insert(child, Parent::new(other));
    world.apply_commands();
    assert_eq!(world.children(top), Vec::<Entity>::new());
    assert_eq!(world.children(other), vec![child]);
    assert!(
        !world.has::<Children>(top),
        "an empty child list is no list"
    );

    assert_eq!(world.remove::<Parent>(child), Some(Parent::new(other)));
    assert_eq!(world.parent(child), None);
    assert!(!world.has::<Children>(other));

    world.set_parent(child, top).expect("a tree");
    world.set_parent(other, top).expect("a tree");
    let detached = world.remove::<Children>(top).expect("it had children");
    assert_eq!(detached.iter().collect::<Vec<_>>(), vec![child, other]);
    assert_eq!((world.parent(child), world.parent(other)), (None, None));
}

#[test]
fn an_undescribed_channel_does_not_carry_events_across_a_rollback() {
    struct Ping;
    let mut world = World::new();
    world.add_event::<Ping>();
    let saved = world.clone();
    world.send(Ping);
    assert_eq!(world.events::<Ping>().len(), 1);
    world.copy_from(&saved);
    assert!(world.events::<Ping>().is_empty());
    // The copy itself still has the channel, open and empty.
    saved.send(Ping);
    assert_eq!(saved.events::<Ping>().len(), 1);
}

#[test]
fn a_fixed_system_does_not_miss_events_sent_between_fixed_steps() {
    let mut world = World::new();
    world.add_event::<u32>();
    world.init_resource::<Log>();
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::FixedUpdate, |world: &mut World| {
        for _ in world.events::<u32>().iter() {
            log(world, "heard");
        }
    });
    schedule.run_frame(&mut world, 1).expect("no cycle");
    // Three rendered frames with no fixed step; an event arrives in the first.
    world.send(7_u32);
    for _ in 0..3 {
        schedule.run_frame(&mut world, 0).expect("no cycle");
    }
    assert_eq!(take_log(&world), Vec::<&str>::new());
    schedule.run_frame(&mut world, 2).expect("no cycle");
    assert_eq!(
        take_log(&world),
        vec!["heard"],
        "once, on the first step that ran"
    );
    schedule.run_frame(&mut world, 1).expect("no cycle");
    schedule.run_frame(&mut world, 1).expect("no cycle");
    assert_eq!(take_log(&world), Vec::<&str>::new());
    assert!(world.events::<u32>().is_empty(), "and then it is retired");
}

#[test]
fn digest_sections_name_what_diverged() {
    let (world, root) = populated();
    let (other, _) = populated();
    assert_eq!(world.digest_sections(), other.digest_sections());
    let names: Vec<String> = world
        .digest_sections()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(&names[..2], ["header", "entities"]);
    assert!(names.contains(&"Health".to_owned()) && names.contains(&"events:Hit".to_owned()));

    // One write: that component's value and changed stamp move, nothing else.
    other.get_mut::<Health>(root).expect("alive").current -= 1;
    let differing: Vec<String> = world
        .digest_sections()
        .into_iter()
        .zip(other.digest_sections())
        .filter(|(ours, theirs)| ours != theirs)
        .map(|(ours, _)| ours.0)
        .collect();
    assert_eq!(differing, vec!["Health".to_owned()]);
    assert_ne!(world.digest(), other.digest());
}

#[test]
fn systems_can_be_switched_off_and_prefab_variants_baked() {
    let mut world = World::new();
    assert!(world.register::<Health>().is_ok());
    world.init_resource::<Log>();
    let mut schedule = Schedule::new();
    schedule
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "a")).named("a"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "b"))
                .named("b")
                .in_set("noisy"),
        )
        .add_system(
            Stage::Update,
            (|world: &mut World| log(world, "c"))
                .named("c")
                .in_set("noisy"),
        );
    assert_eq!(schedule.set_system_enabled("noisy", false), 2);
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(take_log(&world), vec!["a"]);
    assert_eq!(schedule.set_system_enabled("c", true), 1);
    schedule.run(&mut world).expect("no cycle");
    assert_eq!(take_log(&world), vec!["a", "c"]);

    let mut base = Prefab::new();
    let node = base.add_node(None);
    base.insert(
        node,
        &Health {
            current: 10,
            max: 10,
        },
    );
    base.insert(node, &Name::new("Grunt"));
    let mut elite = base.clone();
    elite.apply(
        &Overrides::new()
            .set(
                node,
                &Health {
                    current: 40,
                    max: 40,
                },
            )
            .remove::<Name>(node),
    );
    let holder = world.spawn_empty();
    let grunt = world
        .instantiate_child(holder, &base, &Overrides::new())
        .expect("registered");
    let boss = world.instantiate(&elite).expect("registered");
    assert_eq!(world.parent(grunt), Some(holder));
    assert_eq!(world.get::<Health>(boss).map(|health| health.max), Some(40));
    assert!(world.has::<Name>(grunt) && !world.has::<Name>(boss));
    assert_eq!(world.find::<Name>(), Some(grunt));
}

#[test]
fn enabled_observers_hear_every_flip_and_a_fixed_clock_counts_steps() {
    let mut world = World::new();
    let heard = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&heard);
    world.on_enabled_changed(move |_, entity, enabled| {
        sink.borrow_mut().push((entity.index(), enabled));
    });
    let top = world.spawn_empty();
    let mid = world.spawn_child(top, ());
    let leaf = world.spawn_child(mid, ());
    world.set_enabled(leaf, false);
    world.set_enabled(top, false);
    // The leaf was already off, so only the two above it flip — and it stays
    // off when they come back.
    world.set_enabled(top, true);
    let other = world.spawn_empty();
    world.set_enabled(other, false);
    world.set_parent(mid, other).expect("a tree");
    assert_eq!(
        *heard.borrow(),
        vec![
            (leaf.index(), false),
            (top.index(), false),
            (mid.index(), false),
            (top.index(), true),
            (mid.index(), true),
            (other.index(), false),
            (mid.index(), false),
        ]
    );

    let mut clock = renew_world::FixedClock::new(50).with_max_steps(4);
    assert_eq!(clock.step_micros(), 20_000);
    assert_eq!(clock.delta(), Fixed::from_ratio(1, 50));
    assert_eq!(clock.advance(30_000), 1);
    assert_eq!(clock.alpha(), Fixed::HALF);
    assert_eq!(clock.advance(30_000), 2, "the banked half step counts");
    assert_eq!(clock.alpha(), Fixed::ZERO);
    assert_eq!(
        clock.advance(5_000_000),
        4,
        "a stall is capped, not replayed"
    );
    assert_eq!(clock.advance(19_999), 0);
}
