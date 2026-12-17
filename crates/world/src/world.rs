//! The world: entities, their components, and the singletons beside them.

use core::any::{Any, TypeId, type_name};
use core::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::BTreeMap;
use std::rc::Rc;

use renew_ecs::{Entities, Entity};
use renew_fixed::Fixed;
use renew_rng::{Rng, Seed, StreamId};

use crate::codec::{Component, DecodeError, Encode, Reader, Writer};
use crate::column::{AnyColumn, Column, Description};
use crate::commands::Commands;
use crate::hierarchy::{Children, Layers, Name, Parent, Tags};
use crate::query::{Query, QueryData};
use crate::time::Lifetime;
use crate::transform::{GlobalTransform, LocalTransform, PropagationState};

/// A component type's position in registration order.
///
/// Ids are handed out in the order types are first registered or used, so two
/// worlds built by the same code agree on them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentId(pub(crate) u32);

impl ComponentId {
    /// The position as a plain number.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// A callback run when something happens to an entity.
pub(crate) type Observer = Rc<dyn Fn(&World, Entity)>;

/// A callback run when an entity's effective enabled state flips.
type EnabledObserver = Rc<dyn Fn(&World, Entity, bool)>;

/// How many commands queued by observers one outermost change applies before
/// the cascade is cut: far past anything a real chain reaction reaches, and
/// what keeps an observer that always queues another change from hanging the
/// tick.
const OBSERVER_CASCADE_LIMIT: usize = 1 << 20;

/// How many schedules besides the running one a world remembers its
/// systems' change stamps and event read positions for: enough for a game
/// that switches between a play schedule, a pause schedule and a loading
/// one, and a bound on what a save can carry.
pub(crate) const PARKED_SCHEDULES: usize = 4;

/// Why a type could not be described.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisterError {
    /// Another type already holds this stable name. Stored data is matched by
    /// name, so two holders would write a snapshot that cannot be read back.
    NameTaken {
        /// The stable name both types claim.
        name: String,
        /// The type name of the type that registered it first.
        holder: &'static str,
    },
}

impl core::fmt::Display for RegisterError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NameTaken { name, holder } => {
                write!(
                    f,
                    "the stable name `{name}` is already registered by {holder}"
                )
            }
        }
    }
}

impl std::error::Error for RegisterError {}

/// What the world keeps about a component type beside its column.
#[derive(Clone)]
pub(crate) struct ComponentInfo {
    type_id: TypeId,
    pub(crate) type_name: &'static str,
    on_add: Vec<Observer>,
    on_remove: Vec<Observer>,
}

/// How a described resource is copied and stored.
#[derive(Clone, Copy)]
pub(crate) struct ResourceOps {
    pub(crate) clone: fn(&dyn Any) -> Option<Box<dyn Any>>,
    /// Make the second value a copy of the first in place, reusing what it
    /// has allocated; `false`, changing nothing, when either is another type.
    pub(crate) copy: fn(&dyn Any, &mut dyn Any) -> bool,
    pub(crate) encode: fn(&dyn Any, &mut Writer),
    pub(crate) decode: fn(&mut Reader<'_>) -> Result<Box<dyn Any>, DecodeError>,
}

/// What the world must do to an event channel without knowing its type.
#[derive(Clone, Copy)]
pub(crate) struct ChannelOps {
    /// Make events sent through `&World` readable.
    pub(crate) flush: fn(&mut dyn Any),
    /// Retire the older buffer and deliver delayed events that are due at
    /// the given tick.
    pub(crate) update: fn(&mut dyn Any, u64),
    /// The world moved from one schedule to another (signatures): park the
    /// read positions of the one it left, take back the other's.
    pub(crate) switch_readers: fn(&mut dyn Any, u64, u64),
    /// A channel of the same type with nothing in it.
    pub(crate) empty: fn() -> Box<dyn Any>,
    /// Empty a channel in place, keeping its buffers.
    pub(crate) clear: fn(&mut dyn Any),
}

/// One singleton.
pub(crate) struct ResourceEntry {
    type_id: TypeId,
    pub(crate) type_name: &'static str,
    /// The stable name of a described resource.
    pub(crate) name: Option<String>,
    pub(crate) value: Option<RefCell<Box<dyn Any>>>,
    pub(crate) ops: Option<ResourceOps>,
    pub(crate) channel: Option<ChannelOps>,
}

/// Bit set in an entity's flags when it was disabled itself.
pub(crate) const DISABLED_SELF: u8 = 1;
/// Bit set in an entity's flags when an ancestor is disabled.
pub(crate) const DISABLED_INHERITED: u8 = 2;

/// The world's random stream.
///
/// Every draw advances one shared sequence, so the order systems draw in is
/// part of the simulation — which the schedule fixes. For randomness that must
/// not depend on that order, [`WorldRng::fork`] derives an independent stream
/// from the seed and a name.
#[derive(Debug)]
pub struct WorldRng {
    seed: u64,
    parts: Cell<(u64, u64)>,
}

impl WorldRng {
    fn new(seed: u64) -> Self {
        Self {
            seed,
            parts: Cell::new(Rng::new(Seed::from_u64(seed), StreamId::from_name("world")).parts()),
        }
    }

    pub(crate) fn restore(seed: u64, state: u64, increment: u64) -> Self {
        Self {
            seed,
            parts: Cell::new(Rng::from_parts(state, increment).parts()),
        }
    }

    pub(crate) fn state(&self) -> (u64, u64, u64) {
        let (state, increment) = self.parts.get();
        (self.seed, state, increment)
    }

    fn with<R>(&self, draw: impl FnOnce(&mut Rng) -> R) -> R {
        let (state, increment) = self.parts.get();
        let mut rng = Rng::from_parts(state, increment);
        let out = draw(&mut rng);
        self.parts.set(rng.parts());
        out
    }

    /// The seed the world was built with.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// The next 32 random bits.
    pub fn next_u32(&self) -> u32 {
        self.with(Rng::next_u32)
    }

    /// The next 64 random bits.
    pub fn next_u64(&self) -> u64 {
        self.with(Rng::next_u64)
    }

    /// A fair coin.
    pub fn next_bool(&self) -> bool {
        self.with(Rng::next_bool)
    }

    /// A uniform integer in `0..bound`, without modulo bias. Zero when
    /// `bound` is zero.
    pub fn below(&self, bound: u32) -> u32 {
        match core::num::NonZeroU32::new(bound) {
            Some(bound) => self.with(|rng| rng.below_u32(bound)),
            None => 0,
        }
    }

    /// A uniform integer in `low..high`. `low` when the range is empty.
    pub fn range(&self, low: i32, high: i32) -> i32 {
        let width = i64::from(high) - i64::from(low);
        let Ok(width) = u32::try_from(width) else {
            return low;
        };
        let offset = i64::from(self.below(width));
        i32::try_from(i64::from(low) + offset).unwrap_or(low)
    }

    /// A uniform value in `[0, 1)`, one of 65,536 steps.
    pub fn unit(&self) -> Fixed {
        Fixed::from_bits(i64::from(self.next_u32() >> 16))
    }

    /// A uniform value in `[low, high)`.
    pub fn between(&self, low: Fixed, high: Fixed) -> Fixed {
        low + (high - low) * self.unit()
    }

    /// True with the given probability (`Fixed::ONE` is always).
    pub fn chance(&self, probability: Fixed) -> bool {
        self.unit() < probability
    }

    /// An independent generator derived from the seed and `stream` alone: the
    /// same every time it is asked for, whatever has been drawn from the
    /// shared stream. Combine `StreamId::from_name("loot").child(entity_bits)`
    /// for per-entity randomness that cannot depend on iteration order.
    #[must_use]
    pub fn fork(&self, stream: StreamId) -> Rng {
        Rng::new(Seed::from_u64(self.seed), stream)
    }

    /// An independent generator for one subject and one purpose: a function
    /// of the seed, `purpose` and `subject` only, so asking again gives the
    /// same numbers and no other draw can disturb them. Pass an entity's
    /// `to_bits()`, a tile index, a day number — whatever the roll is about.
    #[must_use]
    pub fn keyed(&self, purpose: StreamId, subject: u64) -> Rng {
        self.fork(purpose.child(subject))
    }
}

/// A set of components inserted together.
///
/// Implemented for tuples of one to twelve components — `(Health(5),)`,
/// `(position, velocity)` — and implementable by hand for a game's own
/// spawn recipes.
///
/// A tuple's elements are components, never bundles: any `'static` type may
/// be a component, so a tuple nested inside a tuple cannot be told from one.
/// To go past twelve, or to add to a recipe, join bundles with
/// [`Bundle::and`]: `(a, b).and((c, d)).and(recipe)`.
pub trait Bundle {
    /// Insert every component onto `entity`.
    fn insert_into(self, world: &mut World, entity: Entity);

    /// This bundle followed by `other`, as one bundle.
    fn and<B: Bundle>(self, other: B) -> Joined<Self, B>
    where
        Self: Sized,
    {
        Joined(self, other)
    }
}

/// Two bundles as one: what [`Bundle::and`] returns.
#[derive(Clone, Copy, Debug)]
pub struct Joined<A, B>(A, B);

impl<A: Bundle, B: Bundle> Bundle for Joined<A, B> {
    fn insert_into(self, world: &mut World, entity: Entity) {
        self.0.insert_into(world, entity);
        self.1.insert_into(world, entity);
    }
}

macro_rules! bundle_tuple {
    ($($name:ident $index:tt),+) => {
        impl<$($name: 'static),+> Bundle for ($($name,)+) {
            fn insert_into(self, world: &mut World, entity: Entity) {
                $(world.insert(entity, self.$index);)+
            }
        }
    };
}
bundle_tuple!(A 0);
bundle_tuple!(A 0, B 1);
bundle_tuple!(A 0, B 1, C 2);
bundle_tuple!(A 0, B 1, C 2, D 3);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10);
bundle_tuple!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11);

impl Bundle for () {
    fn insert_into(self, _world: &mut World, _entity: Entity) {}
}

/// Entities, their components, resources, events, time and randomness: the
/// whole state of a simulation.
///
/// Structure — which entities exist and which components they carry — changes
/// only through `&mut World`. Values are reached through `&World` and are
/// borrow-checked per component type at run time, so a system can run a query
/// and, inside it, read another component, send an event or queue a command.
pub struct World {
    pub(crate) entities: Entities,
    /// Per slot: [`DISABLED_SELF`] and [`DISABLED_INHERITED`].
    pub(crate) flags: Vec<u8>,
    pub(crate) columns: Vec<Box<dyn AnyColumn>>,
    pub(crate) info: Vec<ComponentInfo>,
    ids: BTreeMap<TypeId, u32>,
    pub(crate) resources: Vec<ResourceEntry>,
    resource_ids: BTreeMap<TypeId, u32>,
    /// Described component columns by stable name.
    pub(crate) column_names: BTreeMap<&'static str, u32>,
    /// Described resources by stable name.
    pub(crate) resource_names: BTreeMap<String, u32>,
    commands: Commands,
    /// Commands queued by observers: applied as soon as the change that
    /// called them is complete, not at the next stage boundary.
    observer_commands: Commands,
    /// Set while an observer runs, so the commands it queues go to
    /// `observer_commands`.
    in_observer: Cell<bool>,
    /// How many structural changes are in progress, one inside another.
    change_depth: u32,
    /// Set while observer commands are being applied.
    settling: bool,
    /// The schedule whose system stamps `system_ticks` holds: a hash of its
    /// system names in order, zero before any schedule has run.
    pub(crate) schedule_signature: u64,
    pub(crate) change_tick: u64,
    pub(crate) last_run: u64,
    /// The scheduled system running now, by its position in the schedule.
    pub(crate) current_system: Option<u32>,
    /// The change stamp each scheduled system last ran at, by system index.
    pub(crate) system_ticks: Vec<u64>,
    /// The `system_ticks` of schedules run before the current one, by
    /// signature, the most recently left first; at most
    /// [`PARKED_SCHEDULES`].
    pub(crate) parked_ticks: Vec<(u64, Vec<u64>)>,
    /// Whether a schedule has run its startup stage against this world.
    /// World state rather than schedule state, so a world restored from a
    /// save is not started a second time.
    pub(crate) started: bool,
    pub(crate) tick: u64,
    pub(crate) delta: Fixed,
    pub(crate) rng: WorldRng,
    spawn_observers: Vec<Observer>,
    despawn_observers: Vec<Observer>,
    enabled_observers: Vec<EnabledObserver>,
    /// Stable names that stored data may still carry and this build has
    /// dropped: read past, never an error.
    retired: Vec<String>,
    pub(crate) propagation: PropagationState,
    /// Reused by subtree walks.
    pub(crate) scratch: Vec<Entity>,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    /// An empty world: tick 0, sixty fixed steps per second, seed 0.
    #[must_use]
    pub fn new() -> Self {
        Self::with_seed(0)
    }

    /// An empty world whose random stream starts from `seed`.
    #[must_use]
    pub fn with_seed(seed: u64) -> Self {
        let mut world = Self {
            entities: Entities::new(),
            flags: Vec::new(),
            columns: Vec::new(),
            info: Vec::new(),
            ids: BTreeMap::new(),
            resources: Vec::new(),
            resource_ids: BTreeMap::new(),
            column_names: BTreeMap::new(),
            resource_names: BTreeMap::new(),
            commands: Commands::default(),
            observer_commands: Commands::default(),
            in_observer: Cell::new(false),
            change_depth: 0,
            settling: false,
            schedule_signature: 0,
            change_tick: 1,
            last_run: 0,
            current_system: None,
            system_ticks: Vec::new(),
            parked_ticks: Vec::new(),
            started: false,
            tick: 0,
            delta: Fixed::from_ratio(1, 60),
            rng: WorldRng::new(seed),
            spawn_observers: Vec::new(),
            despawn_observers: Vec::new(),
            enabled_observers: Vec::new(),
            retired: Vec::new(),
            propagation: PropagationState::default(),
            scratch: Vec::new(),
        };
        // The built-in components take the first ids, in this order, in
        // every world.
        world.describe::<Parent>();
        world.describe::<Children>();
        world.describe::<LocalTransform>();
        world.describe::<GlobalTransform>();
        world.describe::<Name>();
        world.describe::<Tags>();
        world.describe::<Layers>();
        world.describe::<Lifetime>();
        world
    }

    // ── Changes and the observers they call ─────────────────────────────

    /// Run one structural change. Observers called during it can only queue
    /// further changes; those are applied here, one after another, once the
    /// outermost change is complete — so a change never runs inside another
    /// change's observer, however long the chain of consequences.
    pub(crate) fn transact<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        self.change_depth = self.change_depth.saturating_add(1);
        let out = change(self);
        self.change_depth = self.change_depth.saturating_sub(1);
        if self.change_depth == 0 {
            self.settle();
        }
        out
    }

    /// Apply the commands observers queued, and the ones those cause, until
    /// none are left or the cascade limit is reached.
    fn settle(&mut self) {
        if self.settling {
            return;
        }
        self.settling = true;
        let mut budget = OBSERVER_CASCADE_LIMIT;
        let mut cut = false;
        while !cut && !self.observer_commands.is_empty() {
            let mut batch = self.observer_commands.take();
            cut = !batch.apply(self, &mut budget);
            self.observer_commands.give_back(batch);
        }
        if cut {
            // Whatever the cascade still wanted is dropped with it.
            let rest = self.observer_commands.take();
            self.observer_commands.give_back(rest);
            debug_assert!(
                !cut,
                "observers kept queueing changes past {OBSERVER_CASCADE_LIMIT} commands"
            );
        }
        self.settling = false;
    }

    // ── Entities ────────────────────────────────────────────────────────

    pub(crate) fn allocate(&mut self) -> Entity {
        let entity = self.entities.spawn();
        let slot = entity.index() as usize;
        if self.flags.len() <= slot {
            self.flags.resize(slot.saturating_add(1), 0);
        }
        let _ = self.flags.get_mut(slot).map(|flags| *flags = 0);
        entity
    }

    /// Create an entity carrying `bundle`. Spawn observers run after the
    /// components are in place.
    pub fn spawn<B: Bundle>(&mut self, bundle: B) -> Entity {
        self.transact(|world| {
            let entity = world.allocate();
            bundle.insert_into(world, entity);
            world.run_observers(ObserverList::Spawn, entity);
            entity
        })
    }

    /// Create an entity with no components.
    pub fn spawn_empty(&mut self) -> Entity {
        self.spawn(())
    }

    /// Create an entity carrying `bundle` as the last child of `parent`. When
    /// `parent` is not alive the entity is created without one.
    pub fn spawn_child<B: Bundle>(&mut self, parent: Entity, bundle: B) -> Entity {
        self.transact(|world| {
            let entity = world.allocate();
            bundle.insert_into(world, entity);
            // A parent that is not alive leaves a root, as documented.
            let _ = world.set_parent(entity, parent);
            world.run_observers(ObserverList::Spawn, entity);
            entity
        })
    }

    /// Destroy an entity and every descendant, children before parents.
    /// Returns whether it was alive.
    ///
    /// For each entity: remove observers run for every component it carries
    /// (in component order), then despawn observers, then it is gone and
    /// taken off its parent's child list. While an entity's own observers
    /// run, its links are intact, so one can ask what it was attached to;
    /// its children went before it, so a parent's observers find none of
    /// them still listed.
    pub fn despawn(&mut self, entity: Entity) -> bool {
        self.transact(|world| world.despawn_now(entity))
    }

    fn despawn_now(&mut self, entity: Entity) -> bool {
        if !self.entities.is_alive(entity) {
            return false;
        }
        let mut doomed = core::mem::take(&mut self.scratch);
        doomed.clear();
        doomed.push(entity);
        self.descendants(entity, &mut doomed);
        for &each in doomed.iter().rev() {
            self.despawn_one(each);
        }
        doomed.clear();
        self.scratch = doomed;
        true
    }

    /// Destroy every descendant of an entity, leaving the entity itself.
    pub fn despawn_children(&mut self, entity: Entity) {
        self.transact(|world| {
            if !world.entities.is_alive(entity) {
                return;
            }
            let mut doomed = core::mem::take(&mut world.scratch);
            doomed.clear();
            world.descendants(entity, &mut doomed);
            for &each in doomed.iter().rev() {
                world.despawn_one(each);
            }
            doomed.clear();
            world.scratch = doomed;
            // Each child took itself off the list as it went, and the list
            // went with the last one.
        });
    }

    /// Run an entity's remove and despawn observers, then drop its rows,
    /// take it off its parent's child list and free its slot. Observers hold
    /// the world shared, so nothing they do can change which entities or
    /// rows exist while this runs.
    fn despawn_one(&mut self, entity: Entity) {
        if !self.entities.is_alive(entity) {
            return;
        }
        let parent = self.parent(entity);
        let slot = entity.index();
        for id in 0..self.columns.len() {
            let observed = self
                .info
                .get(id)
                .is_some_and(|info| !info.on_remove.is_empty());
            if observed
                && self
                    .columns
                    .get(id)
                    .is_some_and(|column| column.contains(slot))
            {
                self.run_observers(ObserverList::Remove(id), entity);
            }
        }
        self.run_observers(ObserverList::Despawn, entity);
        // Children go before their parents, newest last-listed first, so
        // this is the end of the list and costs nothing to remove.
        if let Some(parent) = parent {
            self.unlist(parent, entity);
        }
        for column in &mut self.columns {
            column.discard(slot);
        }
        let flags = self.flags.get_mut(slot as usize);
        let _ = flags.map(|flags| *flags = 0);
        self.entities.despawn(entity);
    }

    /// Destroy every entity, with the same observer calls as despawning each
    /// root in index order. Resources, registrations and time are kept: this
    /// is "leave the level", not "new world".
    pub fn clear_entities(&mut self) {
        self.transact(|world| {
            let mut roots = Vec::new();
            world
                .query::<Entity>()
                .without::<Parent>()
                .include_disabled()
                .entities(&mut roots);
            for root in roots {
                world.despawn_now(root);
            }
        });
    }

    /// Whether this exact handle names a live entity.
    #[must_use]
    pub fn is_alive(&self, entity: Entity) -> bool {
        self.entities.is_alive(entity)
    }

    /// How many entities are alive.
    #[must_use]
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    /// The entity allocator: liveness, capacity, and every live handle in
    /// index order.
    #[must_use]
    pub const fn entities(&self) -> &Entities {
        &self.entities
    }

    // ── Components ──────────────────────────────────────────────────────

    pub(crate) fn id_of<T: 'static>(&self) -> Option<u32> {
        self.ids.get(&TypeId::of::<T>()).copied()
    }

    fn ensure<T: 'static>(&mut self) -> u32 {
        if let Some(id) = self.id_of::<T>() {
            return id;
        }
        let id = u32::try_from(self.columns.len()).unwrap_or(u32::MAX);
        self.columns.push(Box::new(Column::<T>::new()));
        self.info.push(ComponentInfo {
            type_id: TypeId::of::<T>(),
            type_name: type_name::<T>(),
            on_add: Vec::new(),
            on_remove: Vec::new(),
        });
        self.ids.insert(TypeId::of::<T>(), id);
        id
    }

    pub(crate) fn column<T: 'static>(&self) -> Option<&Column<T>> {
        let id = self.id_of::<T>()?;
        self.columns.get(id as usize)?.as_any().downcast_ref()
    }

    pub(crate) fn column_mut<T: 'static>(&mut self) -> Option<&mut Column<T>> {
        let id = self.id_of::<T>()?;
        self.columns
            .get_mut(id as usize)?
            .as_any_mut()
            .downcast_mut()
    }

    pub(crate) fn any_column<T: 'static>(&self) -> Option<&dyn AnyColumn> {
        let id = self.id_of::<T>()?;
        self.columns.get(id as usize).map(|column| &**column)
    }

    /// Describe a component type: from now on it is part of snapshots,
    /// digests, clones and prefabs under `T::NAME`.
    ///
    /// Registering is optional for storage — any `'static` type can be
    /// inserted — and required for persistence. Register every type in the
    /// same order in every build that must agree on a digest. Registering a
    /// type twice is harmless.
    ///
    /// # Errors
    ///
    /// [`RegisterError::NameTaken`] when a different component type already
    /// holds `T::NAME`; `T` is then left undescribed.
    pub fn register<T: Component>(&mut self) -> Result<ComponentId, RegisterError> {
        if let Some(&holder) = self.column_names.get(T::NAME)
            && Some(holder) != self.id_of::<T>()
        {
            return Err(RegisterError::NameTaken {
                name: T::NAME.to_owned(),
                holder: self
                    .info
                    .get(holder as usize)
                    .map_or("", |info| info.type_name),
            });
        }
        Ok(ComponentId(self.describe::<T>()))
    }

    /// [`World::register`] for a name known not to be taken.
    fn describe<T: Component>(&mut self) -> u32 {
        let id = self.ensure::<T>();
        let column = self.column_mut::<T>();
        let _ = column.map(|column| column.describe(Description::of()));
        self.column_names.insert(T::NAME, id);
        id
    }

    /// Declare that a described component, resource or event type has been
    /// removed from the game. Snapshots and prefabs written while it existed
    /// still carry it under `name`; from now on that data is skipped instead
    /// of refused. An unknown name that was *not* retired stays an error,
    /// so data is never dropped by accident.
    pub fn retire(&mut self, name: &str) {
        if !self.is_retired(name) {
            self.retired.push(name.to_owned());
        }
    }

    pub(crate) fn is_retired(&self, name: &str) -> bool {
        self.retired.iter().any(|retired| retired == name)
    }

    /// The id of a component type, once it has been registered or used.
    #[must_use]
    pub fn component_id<T: 'static>(&self) -> Option<ComponentId> {
        self.id_of::<T>().map(ComponentId)
    }

    /// The type names of the component and resource types that hold data but
    /// were never described, and are therefore left out of snapshots, digests
    /// and clones. A simulation that must be reproducible wants this empty.
    #[must_use]
    pub fn undescribed(&self) -> Vec<&'static str> {
        let components = self
            .columns
            .iter()
            .zip(&self.info)
            .filter(|(column, _)| column.name().is_none() && column.len() > 0)
            .map(|(_, info)| info.type_name);
        let resources = self
            .resources
            .iter()
            .filter(|entry| entry.name.is_none() && entry.value.is_some())
            .map(|entry| entry.type_name);
        components.chain(resources).collect()
    }

    /// The type names of the components an entity carries, in component
    /// order: what a debug overlay or a failed assertion wants to print.
    #[must_use]
    pub fn component_names(&self, entity: Entity) -> Vec<&'static str> {
        if !self.entities.is_alive(entity) {
            return Vec::new();
        }
        self.columns
            .iter()
            .zip(&self.info)
            .filter(|(column, _)| column.contains(entity.index()))
            .map(|(_, info)| info.type_name)
            .collect()
    }

    /// Give an entity a component, returning the value it replaced.
    ///
    /// Add observers run when the entity did not have one before. Inserting
    /// onto a dead entity does nothing and drops the value.
    ///
    /// The hierarchy's own components are routed to the hierarchy: inserting
    /// `Parent(p)` is [`World::set_parent`] (so it can sit in a spawn bundle),
    /// and inserting `Children` by hand is refused — a child list is only
    /// ever the mirror of its children's parent links. A `Parent` that
    /// `set_parent` refuses (a dead parent; a loop, which is also asserted)
    /// replaces nothing, and `None` is returned.
    ///
    /// A tuple is a bundle, never a component: insert its parts, or the
    /// tuple through [`World::insert_bundle`].
    pub fn insert<T: 'static>(&mut self, entity: Entity, value: T) -> Option<T> {
        debug_assert!(
            !type_name::<T>().starts_with('('),
            "a tuple was inserted as one component: {}",
            type_name::<T>()
        );
        let kind = TypeId::of::<T>();
        if kind == TypeId::of::<Parent>() {
            let old = self.get_copied::<Parent>(entity);
            let Parent(parent) = (&value as &dyn Any).downcast_ref::<Parent>().copied()?;
            let attached = self.set_parent(entity, parent);
            debug_assert!(
                attached != Err(crate::HierarchyError::WouldLoop),
                "inserted a Parent that would make a loop"
            );
            // A refused link replaced nothing: the old one is still in place.
            return attached.ok().and(old).and_then(recast);
        }
        let refused = kind == TypeId::of::<Children>();
        debug_assert!(
            !refused,
            "Children is maintained by the world: use set_parent"
        );
        (!refused)
            .then(|| self.transact(|world| world.insert_raw(entity, value)))
            .flatten()
    }

    /// [`World::insert`] without the hierarchy routing.
    pub(crate) fn insert_raw<T: 'static>(&mut self, entity: Entity, value: T) -> Option<T> {
        if !self.entities.is_alive(entity) {
            return None;
        }
        let id = self.ensure::<T>();
        let tick = self.change_tick;
        let old = self.column_mut::<T>()?.insert(entity.index(), value, tick);
        if old.is_none() {
            self.run_observers(ObserverList::Add(id as usize), entity);
        }
        old
    }

    /// Give an entity every component of a bundle.
    pub fn insert_bundle<B: Bundle>(&mut self, entity: Entity, bundle: B) {
        self.transact(|world| bundle.insert_into(world, entity));
    }

    /// Take a component off an entity. Remove observers run first, while the
    /// value is still readable.
    ///
    /// Removing `Parent` is [`World::remove_parent`]; removing `Children`
    /// detaches every child, each becoming a root.
    pub fn remove<T: 'static>(&mut self, entity: Entity) -> Option<T> {
        let kind = TypeId::of::<T>();
        if kind == TypeId::of::<Parent>() {
            let old = self.get_copied::<Parent>(entity);
            self.remove_parent(entity);
            return old.and_then(recast);
        }
        if kind == TypeId::of::<Children>() {
            let old = self
                .get::<Children>(entity)
                .map(|children| children.clone());
            self.transact(|world| {
                for child in old.iter().flat_map(Children::iter) {
                    world.remove_parent(child);
                }
            });
            return old.and_then(recast);
        }
        self.transact(|world| world.remove_raw(entity))
    }

    /// [`World::remove`] without the hierarchy routing.
    pub(crate) fn remove_raw<T: 'static>(&mut self, entity: Entity) -> Option<T> {
        if !self.entities.is_alive(entity) {
            return None;
        }
        let id = self.id_of::<T>()? as usize;
        if !self.columns.get(id)?.contains(entity.index()) {
            return None;
        }
        self.run_observers(ObserverList::Remove(id), entity);
        self.column_mut::<T>()?.remove(entity.index())
    }

    /// Whether an entity carries a component of this type.
    #[must_use]
    pub fn has<T: 'static>(&self, entity: Entity) -> bool {
        self.entities.is_alive(entity)
            && self
                .any_column::<T>()
                .is_some_and(|column| column.contains(entity.index()))
    }

    /// An entity's component, shared.
    #[must_use]
    pub fn get<T: 'static>(&self, entity: Entity) -> Option<Ref<'_, T>> {
        if !self.entities.is_alive(entity) {
            return None;
        }
        let column = self.column::<T>()?;
        let position = column.position(entity.index())? as usize;
        Ref::filter_map(column.values()?, |values| values.get(position)).ok()
    }

    /// An entity's component, exclusive. Stamps it changed.
    ///
    /// `Parent` and `Children` are never handed out for writing — the two
    /// are kept in step by the world, and a direct write would put them out
    /// of step: asking is a contract violation and yields `None`.
    #[must_use]
    pub fn get_mut<T: 'static>(&self, entity: Entity) -> Option<RefMut<'_, T>> {
        let writable = !is_link::<T>();
        debug_assert!(
            writable,
            "the hierarchy is changed through set_parent, not by writing {}",
            type_name::<T>()
        );
        if !(writable && self.entities.is_alive(entity)) {
            return None;
        }
        let column = self.column::<T>()?;
        let position = column.position(entity.index())?;
        let values = column.values_mut()?;
        let value = RefMut::filter_map(values, |v| v.get_mut(position as usize)).ok()?;
        column.changed_cell(position)?.set(self.change_tick);
        Some(value)
    }

    /// A copy of an entity's component.
    #[must_use]
    pub fn get_copied<T: Copy + 'static>(&self, entity: Entity) -> Option<T> {
        self.get::<T>(entity).map(|value| *value)
    }

    /// Replace an entity's component with the result of `edit`, or insert
    /// `T::default()` edited when it has none.
    pub fn edit<T: Default + 'static>(&mut self, entity: Entity, edit: impl FnOnce(&mut T)) {
        self.transact(|world| {
            if !world.entities.is_alive(entity) {
                return;
            }
            if !world.has::<T>(entity) {
                world.insert(entity, T::default());
            }
            let _ = world.get_mut::<T>(entity).map(|mut value| edit(&mut value));
        });
    }

    /// The first entity, in index order, that carries a `T` and is enabled:
    /// the usual way to reach a one-of-a-kind entity such as the player.
    #[must_use]
    pub fn find<T: 'static>(&self) -> Option<Entity> {
        self.query::<Entity>().with::<T>().first()
    }

    /// How many entities carry a component of this type.
    #[must_use]
    pub fn count<T: 'static>(&self) -> usize {
        self.any_column::<T>().map_or(0, AnyColumn::len)
    }

    /// A query over one term or a tuple of up to six: `&T`, `&mut T`,
    /// [`Mut<T>`](crate::Mut), `Option<&T>`, `Option<&mut T>`, `Entity`.
    /// Visits matching entities in ascending index order.
    #[must_use]
    pub fn query<Q: QueryData>(&self) -> Query<'_, Q> {
        Query::new(self)
    }

    // ── Observers ───────────────────────────────────────────────────────

    /// Run `observer` whenever an entity gains a `T` it did not have, right
    /// after the insert.
    ///
    /// Every observer is handed the world *shared*: it can read and write
    /// component values and resources, send events, and queue structural
    /// changes with [`World::commands`], but it cannot change structure
    /// itself. What it queues is applied as soon as the change that called it
    /// is complete — in order, one command at a time — so "when this goes,
    /// that goes" rules chain to any length without one change ever running
    /// inside another.
    pub fn on_add<T: 'static>(&mut self, observer: impl Fn(&Self, Entity) + 'static) {
        let id = self.ensure::<T>() as usize;
        let _ = self
            .info
            .get_mut(id)
            .map(|info| info.on_add.push(Rc::new(observer)));
    }

    /// Run `observer` whenever an entity is about to lose its `T` — by
    /// removal or by despawn. The value is still there to read.
    pub fn on_remove<T: 'static>(&mut self, observer: impl Fn(&Self, Entity) + 'static) {
        let id = self.ensure::<T>() as usize;
        let _ = self
            .info
            .get_mut(id)
            .map(|info| info.on_remove.push(Rc::new(observer)));
    }

    /// Run `observer` after every spawn, once the entity's initial components
    /// are in place.
    pub fn on_spawn(&mut self, observer: impl Fn(&Self, Entity) + 'static) {
        self.spawn_observers.push(Rc::new(observer));
    }

    /// Run `observer` just before an entity is destroyed, while its
    /// components are still there.
    pub fn on_despawn(&mut self, observer: impl Fn(&Self, Entity) + 'static) {
        self.despawn_observers.push(Rc::new(observer));
    }

    /// Run `observer` whenever an entity starts or stops being enabled — by
    /// its own flag or an ancestor's, or by being moved under or out from
    /// under a disabled one. The flag passed is the new state. Within one
    /// change, parents are told before their children.
    pub fn on_enabled_changed(&mut self, observer: impl Fn(&Self, Entity, bool) + 'static) {
        self.enabled_observers.push(Rc::new(observer));
    }

    pub(crate) fn has_enabled_observers(&self) -> bool {
        !self.enabled_observers.is_empty()
    }

    pub(crate) fn notify_enabled(&mut self, entity: Entity, enabled: bool) {
        let mut index = 0;
        while let Some(observer) = self.enabled_observers.get(index).cloned() {
            let outer = self.in_observer.replace(true);
            observer(self, entity, enabled);
            self.in_observer.set(outer);
            index += 1;
        }
    }

    /// Run the spawn observers for an entity created by [`World::allocate`].
    pub(crate) fn notify_spawned(&mut self, entity: Entity) {
        self.run_observers(ObserverList::Spawn, entity);
    }

    /// Run the add observers of component `id` for an entity.
    pub(crate) fn notify_added(&mut self, id: usize, entity: Entity) {
        self.run_observers(ObserverList::Add(id), entity);
    }

    fn observer(&self, list: ObserverList, index: usize) -> Option<Observer> {
        let observers = match list {
            ObserverList::Spawn => &self.spawn_observers,
            ObserverList::Despawn => &self.despawn_observers,
            ObserverList::Add(id) => &self.info.get(id)?.on_add,
            ObserverList::Remove(id) => &self.info.get(id)?.on_remove,
        };
        observers.get(index).cloned()
    }

    fn run_observers(&mut self, list: ObserverList, entity: Entity) {
        let mut index = 0;
        while let Some(observer) = self.observer(list, index) {
            // While it runs, `commands()` is the observer queue.
            let outer = self.in_observer.replace(true);
            observer(self, entity);
            self.in_observer.set(outer);
            index += 1;
        }
    }

    // ── Resources ───────────────────────────────────────────────────────

    fn resource_entry<R: 'static>(&self) -> Option<&ResourceEntry> {
        let id = self.resource_ids.get(&TypeId::of::<R>()).copied()?;
        self.resources.get(id as usize)
    }

    pub(crate) fn resource_entry_mut<R: 'static>(&mut self) -> &mut ResourceEntry {
        let found = self.resource_ids.get(&TypeId::of::<R>()).copied();
        let id = found.map_or_else(
            || {
                let id = self.resources.len();
                self.resources.push(ResourceEntry {
                    type_id: TypeId::of::<R>(),
                    type_name: type_name::<R>(),
                    name: None,
                    value: None,
                    ops: None,
                    channel: None,
                });
                self.resource_ids
                    .insert(TypeId::of::<R>(), u32::try_from(id).unwrap_or(u32::MAX));
                id
            },
            |id| id as usize,
        );
        // The index was just found or just pushed.
        &mut self.resources[id]
    }

    /// Store a singleton, returning the one it replaced.
    pub fn insert_resource<R: 'static>(&mut self, value: R) -> Option<R> {
        let entry = self.resource_entry_mut::<R>();
        let old = entry.value.replace(RefCell::new(Box::new(value)))?;
        old.into_inner().downcast::<R>().ok().map(|boxed| *boxed)
    }

    /// Store `R::default()` unless a value is already there.
    pub fn init_resource<R: Default + 'static>(&mut self) {
        if !self.has_resource::<R>() {
            self.insert_resource(R::default());
        }
    }

    /// Check that a resource of type `R` may hold the stable name `name`.
    fn claim_resource_name<R: 'static>(&self, name: &str) -> Result<(), RegisterError> {
        match self.resource_names.get(name) {
            Some(&holder) if self.resource_ids.get(&TypeId::of::<R>()) != Some(&holder) => {
                Err(RegisterError::NameTaken {
                    name: name.to_owned(),
                    holder: self
                        .resources
                        .get(holder as usize)
                        .map_or("", |entry| entry.type_name),
                })
            }
            _ => Ok(()),
        }
    }

    /// Record the stable name and the copy / encode / decode functions of a
    /// resource whose name has been claimed.
    pub(crate) fn describe_resource<R: 'static>(&mut self, name: &str, ops: ResourceOps) {
        let entry = self.resource_entry_mut::<R>();
        // Described again under another name: the old one no longer leads
        // here, so stored data under it is not read into this type.
        let previous = entry.name.replace(name.to_owned());
        entry.ops = Some(ops);
        let id = self.resource_ids.get(&TypeId::of::<R>()).copied();
        if let Some(previous) = previous.filter(|previous| previous != name)
            && self.resource_names.get(&previous).copied() == id
        {
            self.resource_names.remove(&previous);
        }
        let _ = id.map(|id| {
            self.resource_names.insert(name.to_owned(), id);
        });
    }

    /// Store a described singleton: part of snapshots, digests and clones
    /// under `R::NAME`.
    ///
    /// # Errors
    ///
    /// [`RegisterError::NameTaken`] when a different resource (or event
    /// channel) already holds `R::NAME`; nothing is stored.
    pub fn register_resource<R: Component>(&mut self, value: R) -> Result<(), RegisterError> {
        self.claim_resource_name::<R>(R::NAME)?;
        self.insert_resource(value);
        self.describe_resource::<R>(
            R::NAME,
            ResourceOps {
                clone: clone_any::<R>,
                copy: copy_any::<R>,
                encode: |any, out| {
                    if let Some(value) = any.downcast_ref::<R>() {
                        out.u32(R::REVISION);
                        Encode::encode(value, out);
                    }
                },
                decode: |input| {
                    let revision = input.u32()?;
                    Ok(Box::new(R::decode_revision(input, revision)?))
                },
            },
        );
        Ok(())
    }

    /// Store a singleton described by a name given here rather than by the
    /// type: for generic values, which cannot carry a name of their own.
    ///
    /// # Errors
    ///
    /// [`RegisterError::NameTaken`] when a different resource (or event
    /// channel) already holds `name`; nothing is stored.
    pub fn register_resource_as<R: Encode + Clone + 'static>(
        &mut self,
        name: &str,
        value: R,
    ) -> Result<(), RegisterError> {
        self.claim_resource_name::<R>(name)?;
        self.insert_resource(value);
        self.describe_resource::<R>(
            name,
            ResourceOps {
                clone: clone_any::<R>,
                copy: copy_any::<R>,
                encode: |any, out| {
                    if let Some(value) = any.downcast_ref::<R>() {
                        Encode::encode(value, out);
                    }
                },
                decode: |input| Ok(Box::new(<R as Encode>::decode(input)?)),
            },
        );
        Ok(())
    }

    /// [`World::claim_resource_name`] for other modules of the crate.
    pub(crate) fn claim_name<R: 'static>(&self, name: &str) -> Result<(), RegisterError> {
        self.claim_resource_name::<R>(name)
    }

    /// Take a singleton out of the world.
    pub fn remove_resource<R: 'static>(&mut self) -> Option<R> {
        let id = self.resource_ids.get(&TypeId::of::<R>()).copied()?;
        let old = self.resources.get_mut(id as usize)?.value.take()?;
        old.into_inner().downcast::<R>().ok().map(|boxed| *boxed)
    }

    /// Whether a singleton of this type is stored.
    #[must_use]
    pub fn has_resource<R: 'static>(&self) -> bool {
        self.resource_entry::<R>()
            .is_some_and(|entry| entry.value.is_some())
    }

    pub(crate) fn resource_cell<R: 'static>(&self) -> Option<&RefCell<Box<dyn Any>>> {
        self.resource_entry::<R>()?.value.as_ref()
    }

    /// A singleton, shared.
    #[must_use]
    pub fn resource<R: 'static>(&self) -> Option<Ref<'_, R>> {
        let borrowed = self.resource_cell::<R>()?.try_borrow().ok();
        debug_assert!(
            borrowed.is_some(),
            "{} is mutably borrowed elsewhere",
            type_name::<R>()
        );
        Ref::filter_map(borrowed?, |value| value.downcast_ref::<R>()).ok()
    }

    /// A singleton, exclusive.
    #[must_use]
    pub fn resource_mut<R: 'static>(&self) -> Option<RefMut<'_, R>> {
        let borrowed = self.resource_cell::<R>()?.try_borrow_mut().ok();
        debug_assert!(
            borrowed.is_some(),
            "{} is already borrowed elsewhere",
            type_name::<R>()
        );
        RefMut::filter_map(borrowed?, |value| value.downcast_mut::<R>()).ok()
    }

    /// Lend a singleton out together with the whole world: inside `scope`
    /// the resource is a plain `&mut R` and the world is free for anything,
    /// structure included — the way a system spawns from a table it keeps in
    /// a resource. The resource is absent from the world for the duration and
    /// put back afterwards. `None` when there is no such resource.
    pub fn resource_scope<R: 'static, T>(
        &mut self,
        scope: impl FnOnce(&mut Self, &mut R) -> T,
    ) -> Option<T> {
        let id = self.resource_ids.get(&TypeId::of::<R>()).copied()? as usize;
        let mut value = self.resources.get_mut(id)?.value.take()?.into_inner();
        let out = value
            .downcast_mut::<R>()
            .map(|resource| scope(self, resource));
        let entry = self.resources.get_mut(id);
        let _ = entry.map(|entry| entry.value = Some(RefCell::new(value)));
        out
    }

    /// A singleton through exclusive access to the world: no run-time borrow.
    pub fn resource_exclusive<R: 'static>(&mut self) -> Option<&mut R> {
        let id = self.resource_ids.get(&TypeId::of::<R>()).copied()?;
        self.resources
            .get_mut(id as usize)?
            .value
            .as_mut()?
            .get_mut()
            .downcast_mut::<R>()
    }

    // ── Commands ────────────────────────────────────────────────────────

    /// The deferred-change queue. Push from anywhere that holds `&World`,
    /// including inside a query; the changes happen at the next
    /// [`World::apply_commands`], which the schedule calls after every stage.
    ///
    /// Inside an observer this is a different queue: what an observer pushes
    /// is applied as soon as the change that called it is complete.
    ///
    /// A command that an observer queued counts as the observer's too: what
    /// it queues in turn goes to the observer queue and is applied in the
    /// same cascade, so a chain of consequences runs to its end whether or
    /// not a schedule is running.
    #[must_use]
    pub fn commands(&self) -> &Commands {
        if self.on_behalf_of_a_change() {
            &self.observer_commands
        } else {
            &self.commands
        }
    }

    /// Whether the code running now is an observer, or a command an
    /// observer queued: work done on behalf of a change rather than of the
    /// scheduled system that made it.
    fn on_behalf_of_a_change(&self) -> bool {
        self.in_observer.get() || self.settling
    }

    /// The scheduled system whose event read positions [`World::events`]
    /// moves: the running one, unless the code asking runs on behalf of a
    /// change ([`World::on_add`] and the other observers).
    pub(crate) fn reading_system(&self) -> Option<u32> {
        if self.on_behalf_of_a_change() {
            None
        } else {
            self.current_system
        }
    }

    /// Apply every queued command in the order it was pushed. Commands queued
    /// while applying are applied too, before this returns.
    pub fn apply_commands(&mut self) {
        // A bound on rounds, so a command that always queues another cannot
        // hang the tick; it is far past anything a real cascade reaches.
        for _ in 0..1024 {
            if self.commands.is_empty() {
                return;
            }
            let mut batch = self.commands.take();
            let mut budget = usize::MAX;
            batch.apply(self, &mut budget);
            self.commands.give_back(batch);
        }
        debug_assert!(false, "commands kept queueing commands for 1024 rounds");
    }

    // ── Change detection ────────────────────────────────────────────────

    /// The stamp written by changes made now.
    #[must_use]
    pub const fn change_tick(&self) -> u64 {
        self.change_tick
    }

    /// The stamp at which the running system last ran; zero when it never has
    /// or when no scheduled system is running. `added()` and `changed()`
    /// query filters compare against this.
    #[must_use]
    pub const fn last_run(&self) -> u64 {
        self.last_run
    }

    /// Start a new change stamp and return the one just closed. Everything
    /// written before the call compares as "not after" the returned value;
    /// everything written later compares as after it.
    pub fn advance_change_tick(&mut self) -> u64 {
        let closed = self.change_tick;
        self.change_tick = self.change_tick.saturating_add(1);
        closed
    }

    /// Whether a schedule has already run its startup stage on this world.
    /// True for a world restored from a snapshot taken after startup.
    #[must_use]
    pub const fn has_started(&self) -> bool {
        self.started
    }

    /// Mark the start of a scheduled system: `last_run` becomes the stamp
    /// that system last ran at, and event reads are counted against it.
    pub(crate) fn begin_system(&mut self, index: usize) {
        self.last_run = self.system_ticks.get(index).copied().unwrap_or(0);
        self.current_system = u32::try_from(index).ok();
    }

    /// A system that began was not run after all: forget it began.
    pub(crate) const fn skip_system(&mut self) {
        self.last_run = 0;
        self.current_system = None;
    }

    /// Bind the world to a schedule, named by the hash of its systems. The
    /// per-system stamps and event read positions the world keeps are stored
    /// by position in that schedule; under a different schedule — a save
    /// loaded by a build that gained or reordered a system — they would land
    /// on the wrong systems. So each schedule has its own: the ones of the
    /// schedule being left are parked under its signature, and the new one
    /// takes back what was parked under its own, or starts as if its systems
    /// had never run. Up to [`PARKED_SCHEDULES`] are parked, the one left
    /// longest ago dropped first — so a game may alternate between a play
    /// and a pause schedule without either losing track of what it has seen.
    pub(crate) fn adopt_schedule(&mut self, signature: u64) {
        let leaving = self.schedule_signature;
        if leaving == signature {
            return;
        }
        let current = core::mem::take(&mut self.system_ticks);
        let resumed = self
            .parked_ticks
            .iter()
            .position(|(parked, _)| *parked == signature)
            .map(|at| self.parked_ticks.remove(at).1);
        if leaving != 0 {
            self.parked_ticks.insert(0, (leaving, current));
            self.parked_ticks.truncate(PARKED_SCHEDULES);
        }
        self.system_ticks = resumed.unwrap_or_default();
        for entry in &mut self.resources {
            if let (Some(channel), Some(value)) = (entry.channel, entry.value.as_mut()) {
                (channel.switch_readers)(&mut **value.get_mut(), leaving, signature);
            }
        }
        self.schedule_signature = signature;
    }

    /// Mark the end of a scheduled system and start a new change stamp.
    pub(crate) fn end_system(&mut self, index: usize) {
        if self.system_ticks.len() <= index {
            self.system_ticks.resize(index.saturating_add(1), 0);
        }
        let closed = self.advance_change_tick();
        let stamp = self.system_ticks.get_mut(index);
        let _ = stamp.map(|stamp| *stamp = closed);
        self.last_run = 0;
        self.current_system = None;
    }

    /// Whether an entity's `T` was added after `since`.
    #[must_use]
    pub fn added_since<T: 'static>(&self, entity: Entity, since: u64) -> bool {
        self.entities.is_alive(entity)
            && self
                .any_column::<T>()
                .and_then(|column| column.added_tick(entity.index()))
                .is_some_and(|stamp| stamp > since)
    }

    /// Whether an entity's `T` was added or written after `since`.
    #[must_use]
    pub fn changed_since<T: 'static>(&self, entity: Entity, since: u64) -> bool {
        self.entities.is_alive(entity)
            && self
                .any_column::<T>()
                .and_then(|column| column.changed_tick(entity.index()))
                .is_some_and(|stamp| stamp > since)
    }

    // ── Time and randomness ─────────────────────────────────────────────

    /// How many fixed steps have completed.
    #[must_use]
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    /// Seconds per fixed step.
    #[must_use]
    pub const fn delta(&self) -> Fixed {
        self.delta
    }

    /// Set the seconds per fixed step.
    pub const fn set_delta(&mut self, delta: Fixed) {
        self.delta = delta;
    }

    /// Simulated seconds so far: `tick * delta`, saturating.
    #[must_use]
    pub fn elapsed(&self) -> Fixed {
        let steps = i64::try_from(self.tick).unwrap_or(i64::MAX);
        Fixed::from_bits(steps.saturating_mul(self.delta.to_bits()))
    }

    /// How many fixed steps cover `seconds`, rounded to the nearest step; at
    /// least one for any positive duration.
    #[must_use]
    pub fn ticks_for(&self, seconds: Fixed) -> u32 {
        crate::time::ticks_for(seconds, self.delta)
    }

    /// Count one completed tick without touching the event channels. A
    /// driver wants [`World::end_tick`]; this is the piece for tests and for
    /// code that steps time by hand.
    pub const fn advance_tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }

    /// Close a tick: count it, retire the events that have now been readable
    /// for two ticks, and deliver the delayed events that fall due on the
    /// tick about to start. The schedule calls this at the end of every
    /// tick; nothing in the world ages at any other time.
    pub fn end_tick(&mut self) {
        self.advance_tick();
        self.update_events();
    }

    /// The world's random stream.
    #[must_use]
    pub const fn rng(&self) -> &WorldRng {
        &self.rng
    }

    // ── Copies ──────────────────────────────────────────────────────────

    /// Overwrite this world's described state with `other`'s: entities,
    /// described components and resources, time, randomness and change
    /// stamps. The rollback half of `let saved = world.clone()`; afterwards
    /// the two worlds have the same digest.
    ///
    /// A described resource `other` holds no value for is removed here too.
    /// Undescribed components are cleared (their entities may no longer
    /// exist) and undescribed event channels emptied; undescribed resources,
    /// observers and queued commands are left as they are. Types are matched
    /// by type; ones this world has not met are added in `other`'s order, so
    /// a fresh world copied into numbers its components as `other` does.
    pub fn copy_from(&mut self, other: &Self) {
        self.entities.clone_from(&other.entities);
        self.flags.clone_from(&other.flags);
        for (column, info) in self.columns.iter_mut().zip(&self.info) {
            let source = other
                .ids
                .get(&info.type_id)
                .and_then(|id| other.columns.get(*id as usize))
                .filter(|source| source.name().is_some() && source.name() == column.name());
            // Rows are copied into the buffers this world already has.
            if !source.is_some_and(|source| column.copy_rows_from(&**source)) {
                column.clear();
            }
        }
        for (source, info) in other.columns.iter().zip(&other.info) {
            if self.ids.contains_key(&info.type_id) {
                continue;
            }
            let id = u32::try_from(self.columns.len()).unwrap_or(u32::MAX);
            self.columns.push(source.clone_column());
            // The type, not `other`'s observers on it: observers stay as
            // they are here, and this world had none for a type it never met.
            self.info.push(ComponentInfo {
                type_id: info.type_id,
                type_name: info.type_name,
                on_add: Vec::new(),
                on_remove: Vec::new(),
            });
            self.ids.insert(info.type_id, id);
            if let Some(name) = source.name() {
                self.column_names.insert(name, id);
            }
        }
        for entry in &mut self.resources {
            let Some(ops) = entry.ops else {
                continue;
            };
            let source = other
                .resource_ids
                .get(&entry.type_id)
                .and_then(|id| other.resources.get(*id as usize))
                .filter(|source| source.ops.is_some());
            let Some(source) = source else {
                // A described resource the source holds no value for is gone.
                entry.value = None;
                continue;
            };
            // Copied into the value this world already has, reusing its
            // buffers; a fresh copy only when there is none to reuse.
            let copied = match (source.value.as_ref(), entry.value.as_mut()) {
                (Some(theirs), Some(ours)) => theirs
                    .try_borrow()
                    .is_ok_and(|theirs| (ops.copy)(&**theirs, &mut **ours.get_mut())),
                _ => false,
            };
            if !copied {
                entry.value = source.clone_value().map(RefCell::new);
            }
        }
        for theirs in &other.resources {
            if self.resource_ids.contains_key(&theirs.type_id) {
                continue;
            }
            let id = u32::try_from(self.resources.len()).unwrap_or(u32::MAX);
            let mut copy = theirs.empty_copy();
            copy.value = theirs.clone_value().map(RefCell::new);
            if let Some(name) = &copy.name {
                self.resource_names.insert(name.clone(), id);
            }
            self.resource_ids.insert(theirs.type_id, id);
            self.resources.push(copy);
        }
        for entry in &mut self.resources {
            entry.reset_undescribed_channel();
        }
        self.schedule_signature = other.schedule_signature;
        self.change_tick = other.change_tick;
        self.last_run = 0;
        self.current_system = None;
        self.system_ticks.clone_from(&other.system_ticks);
        self.parked_ticks.clone_from(&other.parked_ticks);
        self.started = other.started;
        self.tick = other.tick;
        self.delta = other.delta;
        let (seed, state, increment) = other.rng.state();
        self.rng = WorldRng::restore(seed, state, increment);
        self.propagation.last = other.propagation.last;
    }
}

impl ResourceEntry {
    /// A copy of a described resource's value.
    fn clone_value(&self) -> Option<Box<dyn Any>> {
        let ops = self.ops?;
        let value = self.value.as_ref()?.try_borrow().ok()?;
        (ops.clone)(&**value)
    }

    /// An event channel that is not described carries nothing across a copy
    /// or a restore: it is left open and empty, so events from the timeline
    /// being abandoned cannot leak into the one being resumed.
    pub(crate) fn reset_undescribed_channel(&mut self) {
        if let (Some(channel), None) = (self.channel, self.ops) {
            match self.value.as_mut() {
                Some(value) => (channel.clear)(&mut **value.get_mut()),
                None => self.value = Some(RefCell::new((channel.empty)())),
            }
        }
    }

    /// The entry without its value.
    fn empty_copy(&self) -> Self {
        Self {
            type_id: self.type_id,
            type_name: self.type_name,
            name: self.name.clone(),
            value: None,
            ops: self.ops,
            channel: self.channel,
        }
    }
}

/// A rollback copy: every described component and resource, the entity table,
/// time, randomness and change stamps, plus the observers.
///
/// Undescribed components and resources are **not** copied — the clone has
/// their types registered and holds no values for them. Queued commands are
/// not copied either.
impl Clone for World {
    fn clone(&self) -> Self {
        let (seed, state, increment) = self.rng.state();
        Self {
            entities: self.entities.clone(),
            flags: self.flags.clone(),
            columns: self
                .columns
                .iter()
                .map(|column| column.clone_column())
                .collect(),
            info: self.info.clone(),
            ids: self.ids.clone(),
            resources: self
                .resources
                .iter()
                .map(|entry| {
                    let mut copy = entry.empty_copy();
                    copy.value = entry.clone_value().map(RefCell::new);
                    copy.reset_undescribed_channel();
                    copy
                })
                .collect(),
            resource_ids: self.resource_ids.clone(),
            column_names: self.column_names.clone(),
            resource_names: self.resource_names.clone(),
            commands: Commands::default(),
            observer_commands: Commands::default(),
            in_observer: Cell::new(false),
            change_depth: 0,
            settling: false,
            schedule_signature: self.schedule_signature,
            current_system: None,
            change_tick: self.change_tick,
            last_run: 0,
            system_ticks: self.system_ticks.clone(),
            parked_ticks: self.parked_ticks.clone(),
            started: self.started,
            tick: self.tick,
            delta: self.delta,
            rng: WorldRng::restore(seed, state, increment),
            spawn_observers: self.spawn_observers.clone(),
            despawn_observers: self.despawn_observers.clone(),
            enabled_observers: self.enabled_observers.clone(),
            retired: self.retired.clone(),
            propagation: self.propagation.clone(),
            scratch: Vec::new(),
        }
    }
}

impl core::fmt::Debug for World {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("World")
            .field("entities", &self.entities.len())
            .field("components", &self.columns.len())
            .field("resources", &self.resources.len())
            .field("tick", &self.tick)
            .field("change_tick", &self.change_tick)
            .finish_non_exhaustive()
    }
}

/// Whether `T` is one of the two components the hierarchy keeps in step.
pub(crate) fn is_link<T: 'static>() -> bool {
    let kind = TypeId::of::<T>();
    kind == TypeId::of::<Parent>() || kind == TypeId::of::<Children>()
}

/// A value handed back as the type the caller named, when it is that type.
fn recast<A: 'static, B: 'static>(value: A) -> Option<B> {
    let boxed: Box<dyn Any> = Box::new(value);
    boxed.downcast::<B>().ok().map(|boxed| *boxed)
}

pub(crate) fn clone_any<R: Clone + 'static>(any: &dyn Any) -> Option<Box<dyn Any>> {
    let value = any.downcast_ref::<R>()?;
    Some(Box::new(value.clone()))
}

pub(crate) fn copy_any<R: Clone + 'static>(source: &dyn Any, target: &mut dyn Any) -> bool {
    match (source.downcast_ref::<R>(), target.downcast_mut::<R>()) {
        (Some(source), Some(target)) => {
            target.clone_from(source);
            true
        }
        _ => false,
    }
}

/// Which list of observers to run.
#[derive(Clone, Copy)]
enum ObserverList {
    Spawn,
    Despawn,
    Add(usize),
    Remove(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::component! { #[derive(Debug, PartialEq)] struct Gold(u8); }

    #[test]
    fn despawning_one_dead_entity_changes_nothing() {
        let mut world = World::new();
        let e = world.spawn((Gold(1),));
        world.despawn(e);
        let digest = world.digest();
        world.despawn_one(e);
        assert_eq!(world.digest(), digest);
    }

    #[test]
    fn a_copy_between_values_of_different_types_is_refused() {
        let mut target = 2_u32;
        assert!(!copy_any::<u8>(&1_u8, &mut target));
        assert!(!copy_any::<u8>(&1_u32, &mut 2_u8));
        let mut same = 2_u8;
        assert!(copy_any::<u8>(&1_u8, &mut same));
        assert_eq!(same, 1);
        assert!(clone_any::<u8>(&1_u32).is_none());
    }

    #[test]
    fn the_stored_forms_of_a_resource_ignore_values_of_another_type() {
        let mut world = World::new();
        assert!(world.register_resource(Gold(1)).is_ok());
        assert!(world.register_resource_as("plain", 7_u8).is_ok());
        for name in ["Gold", "plain"] {
            let ops = world
                .resource_names
                .get(name)
                .and_then(|id| world.resources.get(*id as usize))
                .and_then(|entry| entry.ops);
            assert!(ops.is_some(), "{name} is described");
            let _ = ops.map(|ops| {
                let mut out = Writer::new();
                (ops.encode)(&"not it", &mut out);
                assert_eq!(out.len(), 0, "{name}");
            });
        }
    }
}
