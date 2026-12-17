//! Queries: walk the entities that carry a set of components.
//!
//! A query borrows the values of each component type it names for as long as
//! it lives — shared for `&T`, exclusive for `&mut T` — and visits matching
//! entities in ascending index order. Because it only needs `&World`, the
//! closure it runs may use the world for anything that is not one of its own
//! exclusively borrowed types.

use core::cell::{Cell, Ref, RefMut};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use renew_ecs::{Entities, Entity};

use crate::column::{ABSENT, AnyColumn, Column};
use crate::hierarchy::Layers;
use crate::world::{World, is_link};

/// A component borrowed for writing that records the write.
///
/// As a query term, `Mut<T>` stamps the component changed only when it is
/// actually written through (`*value = …`, or any `&mut` use), where `&mut T`
/// stamps every entity the query visits. Use it when a system looks at many
/// and changes few and something downstream filters on `changed`.
pub struct Mut<'a, T> {
    value: &'a mut T,
    changed: &'a Cell<u64>,
    tick: u64,
}

impl<T> Mut<'_, T> {
    /// Stamp the component changed without writing to it.
    pub fn set_changed(&mut self) {
        self.changed.set(self.tick);
    }

    /// Write access that does not stamp the component changed: for edits
    /// nothing downstream should react to.
    pub fn bypass_change_detection(&mut self) -> &mut T {
        self.value
    }
}

impl<T> Deref for Mut<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value
    }
}

impl<T> DerefMut for Mut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.changed.set(self.tick);
        self.value
    }
}

/// The values of one component type borrowed shared for a query.
#[doc(hidden)]
pub struct Read<'w, T>(Option<(&'w Column<T>, Ref<'w, Vec<T>>)>);

/// The values of one component type borrowed exclusively for a query.
#[doc(hidden)]
pub struct Write<'w, T>(Option<(&'w Column<T>, RefMut<'w, Vec<T>>)>);

/// The column a query can walk instead of walking every slot, when a term
/// requires one.
#[doc(hidden)]
pub struct Driver<'w>(Option<&'w dyn AnyColumn>);

/// One element of a query: what it borrows and what it yields per entity.
///
/// Implemented for `&T`, `&mut T`, [`Mut<T>`], `Option<_>` of those, and
/// [`Entity`]. Not meant to be implemented outside this crate.
pub trait QueryTerm {
    /// What the term holds for the query's lifetime.
    #[doc(hidden)]
    type Guard<'w>;
    /// What the term yields for one entity.
    type Item<'a>;

    /// Borrow what the term needs. `None` on a conflicting borrow.
    #[doc(hidden)]
    fn guard(world: &World) -> Option<Self::Guard<'_>>;
    /// One past the highest slot that can match.
    #[doc(hidden)]
    fn span(guard: &Self::Guard<'_>) -> usize;
    /// The column every match must have a row in, when there is one.
    #[doc(hidden)]
    fn column<'w>(guard: &Self::Guard<'w>) -> Driver<'w>;
    /// The entity's layer mask, when this term is the one holding the
    /// `Layers` values: `Some(None)` for an entity with no `Layers`.
    #[doc(hidden)]
    fn layers(_guard: &Self::Guard<'_>, _slot: u32) -> Option<Option<u32>> {
        None
    }
    /// Where the entity's value is, or `None` when the entity does not match.
    #[doc(hidden)]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32>;
    /// The item for an entity [`QueryTerm::locate`] accepted.
    #[doc(hidden)]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        slot: u32,
        position: u32,
        tick: u64,
    ) -> Option<Self::Item<'a>>;
}

/// A term that only reads, and so can be yielded by an iterator.
pub trait ReadOnlyTerm: QueryTerm {
    /// The item for an entity [`QueryTerm::locate`] accepted.
    #[doc(hidden)]
    fn fetch_shared<'a>(
        guard: &'a Self::Guard<'_>,
        slot: u32,
        position: u32,
    ) -> Option<Self::Item<'a>>;
}

impl<T: 'static> QueryTerm for &T {
    type Guard<'w> = Read<'w, T>;
    type Item<'a> = &'a T;

    fn guard(world: &World) -> Option<Self::Guard<'_>> {
        match world.column::<T>() {
            Some(column) => Some(Read(Some((column, column.values()?)))),
            None => Some(Read(None)),
        }
    }

    fn span(guard: &Self::Guard<'_>) -> usize {
        guard.0.as_ref().map_or(0, |(column, _)| column.span())
    }

    fn column<'w>(guard: &Self::Guard<'w>) -> Driver<'w> {
        Driver(guard.0.as_ref().map(|(column, _)| {
            let column: &'w dyn AnyColumn = *column;
            column
        }))
    }

    #[inline]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32> {
        guard.0.as_ref()?.0.position(slot)
    }

    #[inline]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        slot: u32,
        position: u32,
        _tick: u64,
    ) -> Option<Self::Item<'a>> {
        <Self as ReadOnlyTerm>::fetch_shared(guard, slot, position)
    }
}

impl<T: 'static> ReadOnlyTerm for &T {
    #[inline]
    fn fetch_shared<'a>(
        guard: &'a Self::Guard<'_>,
        _slot: u32,
        position: u32,
    ) -> Option<Self::Item<'a>> {
        guard.0.as_ref()?.1.get(position as usize)
    }
}

fn write_guard<T: 'static>(world: &World) -> Option<Write<'_, T>> {
    // The two halves of the hierarchy are kept in step by the world and are
    // never lent out for writing; a query that asks matches nothing.
    let writable = !is_link::<T>();
    debug_assert!(
        writable,
        "the hierarchy is changed through set_parent, not by writing {}",
        core::any::type_name::<T>()
    );
    match world.column::<T>() {
        Some(column) => writable
            .then(|| column.values_mut())
            .flatten()
            .map(|values| Write(Some((column, values)))),
        None => writable.then_some(Write(None)),
    }
}

impl<T: 'static> QueryTerm for &mut T {
    type Guard<'w> = Write<'w, T>;
    type Item<'a> = &'a mut T;

    fn guard(world: &World) -> Option<Self::Guard<'_>> {
        write_guard(world)
    }

    fn span(guard: &Self::Guard<'_>) -> usize {
        guard.0.as_ref().map_or(0, |(column, _)| column.span())
    }

    fn column<'w>(guard: &Self::Guard<'w>) -> Driver<'w> {
        Driver(guard.0.as_ref().map(|(column, _)| {
            let column: &'w dyn AnyColumn = *column;
            column
        }))
    }

    fn layers(guard: &Self::Guard<'_>, slot: u32) -> Option<Option<u32>> {
        if core::any::TypeId::of::<T>() != core::any::TypeId::of::<Layers>() {
            return None;
        }
        let (column, values) = guard.0.as_ref()?;
        let value: Option<&dyn core::any::Any> = column
            .position(slot)
            .and_then(|position| values.get(position as usize))
            .map(|value| value as &dyn core::any::Any);
        Some(value.and_then(|value| value.downcast_ref::<Layers>().map(|layers| layers.0)))
    }

    #[inline]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32> {
        guard.0.as_ref()?.0.position(slot)
    }

    #[inline]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        _slot: u32,
        position: u32,
        tick: u64,
    ) -> Option<Self::Item<'a>> {
        let (column, values) = guard.0.as_mut()?;
        column.changed_cell(position)?.set(tick);
        values.get_mut(position as usize)
    }
}

impl<T: 'static> QueryTerm for Mut<'_, T> {
    type Guard<'w> = Write<'w, T>;
    type Item<'a> = Mut<'a, T>;

    fn guard(world: &World) -> Option<Self::Guard<'_>> {
        write_guard(world)
    }

    fn span(guard: &Self::Guard<'_>) -> usize {
        guard.0.as_ref().map_or(0, |(column, _)| column.span())
    }

    fn column<'w>(guard: &Self::Guard<'w>) -> Driver<'w> {
        Driver(guard.0.as_ref().map(|(column, _)| {
            let column: &'w dyn AnyColumn = *column;
            column
        }))
    }

    fn layers(guard: &Self::Guard<'_>, slot: u32) -> Option<Option<u32>> {
        if core::any::TypeId::of::<T>() != core::any::TypeId::of::<Layers>() {
            return None;
        }
        let (column, values) = guard.0.as_ref()?;
        let value: Option<&dyn core::any::Any> = column
            .position(slot)
            .and_then(|position| values.get(position as usize))
            .map(|value| value as &dyn core::any::Any);
        Some(value.and_then(|value| value.downcast_ref::<Layers>().map(|layers| layers.0)))
    }

    #[inline]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32> {
        guard.0.as_ref()?.0.position(slot)
    }

    #[inline]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        _slot: u32,
        position: u32,
        tick: u64,
    ) -> Option<Self::Item<'a>> {
        let (column, values) = guard.0.as_mut()?;
        Some(Mut {
            value: values.get_mut(position as usize)?,
            changed: column.changed_cell(position)?,
            tick,
        })
    }
}

impl<X: QueryTerm> QueryTerm for Option<X> {
    type Guard<'w> = X::Guard<'w>;
    type Item<'a> = Option<X::Item<'a>>;

    fn guard(world: &World) -> Option<Self::Guard<'_>> {
        X::guard(world)
    }

    fn span(_guard: &Self::Guard<'_>) -> usize {
        usize::MAX
    }

    fn column<'w>(_guard: &Self::Guard<'w>) -> Driver<'w> {
        Driver(None)
    }

    fn layers(guard: &Self::Guard<'_>, slot: u32) -> Option<Option<u32>> {
        X::layers(guard, slot)
    }

    #[inline]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32> {
        Some(X::locate(guard, slot).unwrap_or(ABSENT))
    }

    #[inline]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        slot: u32,
        position: u32,
        tick: u64,
    ) -> Option<Self::Item<'a>> {
        if position == ABSENT {
            Some(None)
        } else {
            Some(X::fetch(guard, slot, position, tick))
        }
    }
}

impl<X: ReadOnlyTerm> ReadOnlyTerm for Option<X> {
    #[inline]
    fn fetch_shared<'a>(
        guard: &'a Self::Guard<'_>,
        slot: u32,
        position: u32,
    ) -> Option<Self::Item<'a>> {
        if position == ABSENT {
            Some(None)
        } else {
            Some(X::fetch_shared(guard, slot, position))
        }
    }
}

impl QueryTerm for Entity {
    type Guard<'w> = &'w Entities;
    type Item<'a> = Entity;

    fn guard(world: &World) -> Option<Self::Guard<'_>> {
        Some(&world.entities)
    }

    fn span(_guard: &Self::Guard<'_>) -> usize {
        usize::MAX
    }

    fn column<'w>(_guard: &Self::Guard<'w>) -> Driver<'w> {
        Driver(None)
    }

    #[inline]
    fn locate(guard: &Self::Guard<'_>, slot: u32) -> Option<u32> {
        guard.entity_at(slot).map(|_| 0)
    }

    #[inline]
    fn fetch<'a>(
        guard: &'a mut Self::Guard<'_>,
        slot: u32,
        _position: u32,
        _tick: u64,
    ) -> Option<Self::Item<'a>> {
        guard.entity_at(slot)
    }
}

impl ReadOnlyTerm for Entity {
    #[inline]
    fn fetch_shared<'a>(
        guard: &'a Self::Guard<'_>,
        slot: u32,
        _position: u32,
    ) -> Option<Self::Item<'a>> {
        guard.entity_at(slot)
    }
}

/// What a query asks for: one [`QueryTerm`], or a tuple of one to six.
pub trait QueryData {
    /// What the query holds for its lifetime.
    #[doc(hidden)]
    type Guards<'w>;
    /// What the query yields for one entity.
    type Item<'a>;

    /// Borrow everything the query needs. `None` on a conflicting borrow.
    #[doc(hidden)]
    fn guards(world: &World) -> Option<Self::Guards<'_>>;
    /// One past the highest slot that can match.
    #[doc(hidden)]
    fn span(guards: &Self::Guards<'_>) -> usize;
    /// The smallest column every match must have a row in, when there is one.
    #[doc(hidden)]
    fn driver<'w>(guards: &Self::Guards<'w>) -> Driver<'w>;
    /// The entity's layer mask, read through whichever term holds the
    /// `Layers` values, when one does.
    #[doc(hidden)]
    fn layers(guards: &Self::Guards<'_>, slot: u32) -> Option<Option<u32>>;
    /// Whether an entity carries everything the query requires.
    #[doc(hidden)]
    fn matches(guards: &Self::Guards<'_>, slot: u32) -> bool;
    /// The item for an entity, or `None` when it does not match.
    #[doc(hidden)]
    fn fetch<'a>(guards: &'a mut Self::Guards<'_>, slot: u32, tick: u64) -> Option<Self::Item<'a>>;
}

/// A query made only of reading terms.
pub trait ReadOnlyQueryData: QueryData {
    /// The item for an entity, or `None` when it does not match.
    #[doc(hidden)]
    fn fetch_shared<'a>(guards: &'a Self::Guards<'_>, slot: u32) -> Option<Self::Item<'a>>;
}

impl<A: QueryTerm> QueryData for A {
    type Guards<'w> = A::Guard<'w>;
    type Item<'a> = A::Item<'a>;

    fn guards(world: &World) -> Option<Self::Guards<'_>> {
        A::guard(world)
    }

    fn span(guards: &Self::Guards<'_>) -> usize {
        A::span(guards)
    }

    fn driver<'w>(guards: &Self::Guards<'w>) -> Driver<'w> {
        A::column(guards)
    }

    fn layers(guards: &Self::Guards<'_>, slot: u32) -> Option<Option<u32>> {
        A::layers(guards, slot)
    }

    #[inline]
    fn matches(guards: &Self::Guards<'_>, slot: u32) -> bool {
        A::locate(guards, slot).is_some()
    }

    #[inline]
    fn fetch<'a>(guards: &'a mut Self::Guards<'_>, slot: u32, tick: u64) -> Option<Self::Item<'a>> {
        let position = A::locate(guards, slot)?;
        A::fetch(guards, slot, position, tick)
    }
}

impl<A: ReadOnlyTerm> ReadOnlyQueryData for A {
    #[inline]
    fn fetch_shared<'a>(guards: &'a Self::Guards<'_>, slot: u32) -> Option<Self::Item<'a>> {
        let position = A::locate(guards, slot)?;
        A::fetch_shared(guards, slot, position)
    }
}

macro_rules! query_tuple {
    ($($name:ident $guard:ident $position:ident),+) => {
        impl<$($name: QueryTerm),+> QueryData for ($($name,)+) {
            type Guards<'w> = ($($name::Guard<'w>,)+);
            type Item<'a> = ($($name::Item<'a>,)+);

            fn guards(world: &World) -> Option<Self::Guards<'_>> {
                Some(($($name::guard(world)?,)+))
            }

            fn span(guards: &Self::Guards<'_>) -> usize {
                let ($($guard,)+) = guards;
                usize::MAX$(.min($name::span($guard)))+
            }

            fn driver<'w>(guards: &Self::Guards<'w>) -> Driver<'w> {
                let ($($guard,)+) = guards;
                let mut best: Option<&'w dyn AnyColumn> = None;
                $(
                    if let Some(column) = $name::column($guard).0
                        && best.is_none_or(|best| column.len() < best.len())
                    {
                        best = Some(column);
                    }
                )+
                Driver(best)
            }

            fn layers(guards: &Self::Guards<'_>, slot: u32) -> Option<Option<u32>> {
                let ($($guard,)+) = guards;
                None$(.or_else(|| $name::layers($guard, slot)))+
            }

            #[inline]
            fn matches(guards: &Self::Guards<'_>, slot: u32) -> bool {
                let ($($guard,)+) = guards;
                true $(&& $name::locate($guard, slot).is_some())+
            }

            #[inline]
            fn fetch<'a>(guards: &'a mut Self::Guards<'_>, slot: u32, tick: u64) -> Option<Self::Item<'a>> {
                let ($($guard,)+) = guards;
                // Every term is located before any is fetched, so a term that
                // stamps its component changed never does so for an entity
                // another term goes on to reject.
                $(let $position = $name::locate($guard, slot)?;)+
                Some(($($name::fetch($guard, slot, $position, tick)?,)+))
            }
        }

        impl<$($name: ReadOnlyTerm),+> ReadOnlyQueryData for ($($name,)+) {
            #[inline]
            fn fetch_shared<'a>(guards: &'a Self::Guards<'_>, slot: u32) -> Option<Self::Item<'a>> {
                let ($($guard,)+) = guards;
                $(let $position = $name::locate($guard, slot)?;)+
                Some(($($name::fetch_shared($guard, slot, $position)?,)+))
            }
        }
    };
}
query_tuple!(A ga pa);
query_tuple!(A ga pa, B gb pb);
query_tuple!(A ga pa, B gb pb, C gc pc);
query_tuple!(A ga pa, B gb pb, C gc pc, D gd pd);
query_tuple!(A ga pa, B gb pb, C gc pc, D gd pd, E ge pe);
query_tuple!(A ga pa, B gb pb, C gc pc, D gd pd, E ge pe, F gf pf);

/// One condition an entity must meet beyond carrying the query's terms.
#[derive(Clone, Copy)]
enum Filter<'w> {
    With(&'w dyn AnyColumn),
    Without(&'w dyn AnyColumn),
    Added(&'w dyn AnyColumn, u64),
    Changed(&'w dyn AnyColumn, u64),
}

impl Filter<'_> {
    #[inline]
    fn accepts(&self, slot: u32) -> bool {
        match *self {
            Self::With(column) => column.contains(slot),
            Self::Without(column) => !column.contains(slot),
            Self::Added(column, since) => {
                column.added_tick(slot).is_some_and(|stamp| stamp > since)
            }
            Self::Changed(column, since) => {
                column.changed_tick(slot).is_some_and(|stamp| stamp > since)
            }
        }
    }
}

/// The slots a query walks, ascending either way.
enum Slots<'w> {
    /// Every slot in a range: right when most slots hold a match.
    Range(core::ops::Range<u32>),
    /// The slots of one required column, in order, up to `end`: right when
    /// that column is small beside the world, where walking every slot would
    /// cost the world's size to find a handful of entities.
    Listed {
        order: Ref<'w, Vec<u32>>,
        next: usize,
        end: u32,
    },
}

impl Iterator for Slots<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Self::Range(range) => range.next(),
            Self::Listed { order, next, end } => {
                let slot = *order.get(*next)?;
                *next += 1;
                (slot < *end).then_some(slot)
            }
        }
    }
}

/// A listed walk pays to keep the column's slots sorted, so it is chosen
/// only when the column is this many times smaller than the range.
const LISTED_WALK_RATIO: usize = 16;

/// How many filters a query holds without allocating; more spill to the
/// heap.
const INLINE_FILTERS: usize = 8;

/// The conditions of a query, split from its borrows so both can be used at
/// once.
struct Conditions<'w> {
    flags: &'w [u8],
    filters: [Option<Filter<'w>>; INLINE_FILTERS],
    filter_count: usize,
    /// Filters past the inline ones.
    more_filters: Vec<Filter<'w>>,
    include_disabled: bool,
    /// The mask entities' `Layers` must share a bit with, and the borrowed
    /// `Layers` values — or `None` when one of the query's own terms holds
    /// them for writing and the mask is read through that term instead.
    layers: Option<(u32, Option<Read<'w, Layers>>)>,
    /// Only slots in `first_slot..end_slot`.
    first_slot: u32,
    end_slot: u32,
    /// Only slots equal to `.1` modulo `.0`.
    stagger: Option<(u32, u32)>,
    /// Set for a query with no required component: nothing then implies the
    /// slot is occupied, so it is checked.
    liveness: Option<&'w Entities>,
    /// Set when the query can match nothing: a filter on a type no entity
    /// has ever carried, or a borrow conflict.
    never: bool,
    /// Set while nothing but the enabled flag is checked per slot — no
    /// filter, layer mask, stagger or liveness check — so the common query
    /// pays for one flag and nothing else.
    plain: bool,
}

impl Conditions<'_> {
    #[inline]
    fn enabled(&self, slot: u32) -> bool {
        self.include_disabled
            || self
                .flags
                .get(slot as usize)
                .is_none_or(|flags| *flags == 0)
    }

    #[inline]
    fn accept(&self, slot: u32) -> bool {
        if !self.enabled(slot) {
            return false;
        }
        if let Some((period, phase)) = self.stagger
            && slot % period != phase
        {
            return false;
        }
        if let Some(entities) = self.liveness
            && entities.entity_at(slot).is_none()
        {
            return false;
        }
        // The common query has no filter at all: nothing here may cost it
        // more than these two length checks.
        for filter in self.filters.iter().take(self.filter_count).flatten() {
            if !filter.accepts(slot) {
                return false;
            }
        }
        for filter in &self.more_filters {
            if !filter.accepts(slot) {
                return false;
            }
        }
        if let Some((mask, Some(layers))) = &self.layers {
            let found = <&Layers as QueryTerm>::locate(layers, slot).and_then(|position| {
                <&Layers as ReadOnlyTerm>::fetch_shared(layers, slot, position)
            });
            if found.is_none_or(|layers| layers.0 & mask == 0) {
                return false;
            }
        }
        true
    }

    /// [`Conditions::accept`], plus the layer mask when it has to be read
    /// through the query's own terms.
    #[inline]
    fn accept_with<Q: QueryData>(&self, guards: &Q::Guards<'_>, slot: u32) -> bool {
        if self.plain {
            return self.enabled(slot);
        }
        if !self.accept(slot) {
            return false;
        }
        match self.layers {
            Some((mask, None)) => Q::layers(guards, slot)
                .flatten()
                .is_some_and(|layers| layers & mask != 0),
            _ => true,
        }
    }
}

impl<'w> Conditions<'w> {
    /// The columns an entity must have a row in to pass the filters.
    fn required(&self) -> impl Iterator<Item = &'w dyn AnyColumn> + '_ {
        self.filters
            .iter()
            .flatten()
            .chain(&self.more_filters)
            .filter_map(|filter| match *filter {
                Filter::With(column) | Filter::Added(column, _) | Filter::Changed(column, _) => {
                    Some(column)
                }
                Filter::Without(_) => None,
            })
    }
}

/// A query in progress: built by [`World::query`], narrowed by the filter
/// methods, then run with [`Query::for_each`] or read with [`Query::iter`].
///
/// Entities in a disabled subtree are skipped unless
/// [`Query::include_disabled`] is called.
pub struct Query<'w, Q: QueryData> {
    world: &'w World,
    guards: Option<Q::Guards<'w>>,
    conditions: Conditions<'w>,
    marker: PhantomData<fn() -> Q>,
}

impl<'w, Q: QueryData> Query<'w, Q> {
    pub(crate) fn new(world: &'w World) -> Self {
        let guards = Q::guards(world);
        let liveness = guards
            .as_ref()
            .is_some_and(|guards| Q::span(guards) == usize::MAX)
            .then_some(&world.entities);
        Self {
            world,
            conditions: Conditions {
                flags: &world.flags,
                filters: [None; INLINE_FILTERS],
                filter_count: 0,
                more_filters: Vec::new(),
                include_disabled: false,
                layers: None,
                first_slot: 0,
                end_slot: u32::MAX,
                stagger: None,
                liveness,
                never: guards.is_none(),
                plain: liveness.is_none(),
            },
            guards,
            marker: PhantomData,
        }
    }

    fn push(mut self, filter: Filter<'w>) -> Self {
        self.conditions.plain = false;
        if let Some(slot) = self
            .conditions
            .filters
            .get_mut(self.conditions.filter_count)
        {
            *slot = Some(filter);
            self.conditions.filter_count += 1;
        } else {
            self.conditions.more_filters.push(filter);
        }
        self
    }

    /// Add a filter on a component type, or — when no entity has ever
    /// carried that type, so there was no column to filter on — match nothing.
    fn push_or_never(mut self, filter: Option<Filter<'w>>) -> Self {
        if let Some(filter) = filter {
            return self.push(filter);
        }
        self.conditions.never = true;
        self
    }

    /// Only entities that also carry a `T`.
    #[must_use]
    pub fn with<T: 'static>(self) -> Self {
        let filter = self.world.any_column::<T>().map(Filter::With);
        self.push_or_never(filter)
    }

    /// Only entities that carry no `T`.
    #[must_use]
    pub fn without<T: 'static>(self) -> Self {
        match self.world.any_column::<T>() {
            Some(column) => self.push(Filter::Without(column)),
            None => self,
        }
    }

    /// Only entities whose `T` was added since the running system last ran.
    #[must_use]
    pub fn added<T: 'static>(self) -> Self {
        let since = self.world.last_run;
        self.added_since::<T>(since)
    }

    /// Only entities whose `T` was added or written since the running system
    /// last ran.
    #[must_use]
    pub fn changed<T: 'static>(self) -> Self {
        let since = self.world.last_run;
        self.changed_since::<T>(since)
    }

    /// Only entities whose `T` was added after the change stamp `since`.
    #[must_use]
    pub fn added_since<T: 'static>(self, since: u64) -> Self {
        let filter = self
            .world
            .any_column::<T>()
            .map(|column| Filter::Added(column, since));
        self.push_or_never(filter)
    }

    /// Only entities whose `T` was added or written after the change stamp
    /// `since`.
    #[must_use]
    pub fn changed_since<T: 'static>(self, since: u64) -> Self {
        let filter = self
            .world
            .any_column::<T>()
            .map(|column| Filter::Changed(column, since));
        self.push_or_never(filter)
    }

    /// Only entities whose [`Layers`] share a bit with `mask`. An entity with
    /// no `Layers` component matches no mask.
    ///
    /// When one of the query's own terms holds `Layers` for writing, the mask
    /// is read through that term. When something else holds them for
    /// writing — another query running around this one — that is a borrow
    /// conflict like any other: asserted in development builds, and the
    /// query matches nothing in release builds.
    #[must_use]
    pub fn in_layers(mut self, mask: u32) -> Self {
        self.conditions.plain = false;
        let borrowed = self
            .world
            .column::<Layers>()
            .map_or(Some(Read(None)), |column| {
                let values = column.values_if_free();
                if values.is_none() {
                    // Held for writing. `Q::layers` answers for any slot
                    // exactly when one of the query's own terms holds the
                    // `Layers` values: then the mask is read through it.
                    let own = self
                        .guards
                        .as_ref()
                        .is_some_and(|guards| Q::layers(guards, 0).is_some());
                    debug_assert!(own, "Layers is mutably borrowed elsewhere");
                    self.conditions.never |= !own;
                }
                values.map(|values| Read(Some((column, values))))
            });
        self.conditions.layers = Some((mask, borrowed));
        self
    }

    /// Only entities whose index lies in `slots`.
    ///
    /// The tool for spreading a pass over several ticks: keep a cursor in a
    /// resource, visit `cursor..cursor + budget` each tick, and wrap at
    /// `world.entities().capacity()`. The result is the same however the
    /// range is cut, because the order within it is still by index.
    #[must_use]
    pub const fn in_slots(mut self, slots: core::ops::Range<u32>) -> Self {
        self.conditions.first_slot = slots.start;
        self.conditions.end_slot = slots.end;
        self
    }

    /// Only entities whose index is `phase` modulo `period`: with
    /// `staggered(8, world.tick())` each entity is visited on one tick in
    /// eight, and an eighth of them on any one tick. A `period` of zero or
    /// one visits everything.
    #[must_use]
    pub fn staggered(mut self, period: u32, phase: u64) -> Self {
        if period > 1 {
            let phase = u32::try_from(phase % u64::from(period)).unwrap_or(0);
            self.conditions.stagger = Some((period, phase));
            self.conditions.plain = false;
        }
        self
    }

    /// Visit entities in disabled subtrees too.
    #[must_use]
    pub const fn include_disabled(mut self) -> Self {
        self.conditions.include_disabled = true;
        self
    }

    fn end(&self) -> u32 {
        // A query with no guards was marked `never` when it was built.
        let guards = self.guards.as_ref().filter(|_| !self.conditions.never);
        guards.map_or(0, |guards| {
            let end = Q::span(guards).min(self.world.entities.capacity());
            u32::try_from(end)
                .unwrap_or(u32::MAX)
                .min(self.conditions.end_slot)
        })
    }

    fn start(&self) -> u32 {
        self.conditions.first_slot
    }

    /// The slots to visit. Which walk is used is a cost decision only: both
    /// yield the same slots in the same ascending order.
    fn slots(&self) -> Slots<'w> {
        let (first, end) = (self.start(), self.end());
        let range = end.saturating_sub(first) as usize;
        // The smallest column a match must have a row in, whether a term or
        // a filter asks for it.
        let smallest = self.guards.as_ref().and_then(|guards| {
            Q::driver(guards)
                .0
                .into_iter()
                .chain(self.conditions.required())
                .min_by_key(|column| column.len())
        });
        if let Some(column) = smallest
            && column.len().saturating_mul(LISTED_WALK_RATIO) < range
            && let Some(order) = column.sorted_slots()
        {
            let next = order.partition_point(|slot| *slot < first);
            return Slots::Listed { order, next, end };
        }
        Slots::Range(first..end)
    }

    /// Run `visit` for every matching entity, in ascending index order.
    pub fn for_each(&mut self, mut visit: impl FnMut(Q::Item<'_>)) {
        let tick = self.world.change_tick;
        let slots = self.slots();
        let conditions = &self.conditions;
        let _ = self.guards.as_mut().map(|guards| {
            let mut step = |slot: u32| {
                if conditions.accept_with::<Q>(guards, slot)
                    && let Some(item) = Q::fetch(guards, slot, tick)
                {
                    visit(item);
                }
            };
            // Matched once here rather than once per slot, so the dense walk
            // stays a plain counted loop.
            match slots {
                Slots::Range(range) => range.for_each(&mut step),
                listed @ Slots::Listed { .. } => listed.for_each(&mut step),
            }
        });
    }

    /// Run `visit` for matching entities, in ascending index order, until it
    /// returns `Some`, and return that. The entities after the one that
    /// answered are not visited (and so not stamped changed).
    pub fn find_map<R>(&mut self, mut visit: impl FnMut(Q::Item<'_>) -> Option<R>) -> Option<R> {
        let tick = self.world.change_tick;
        let slots = self.slots();
        let guards = self.guards.as_mut()?;
        for slot in slots {
            if self.conditions.accept_with::<Q>(guards, slot)
                && let Some(item) = Q::fetch(guards, slot, tick)
                && let Some(found) = visit(item)
            {
                return Some(found);
            }
        }
        None
    }

    /// Run `visit` for one entity if it matches, returning what it returned.
    pub fn get<R>(&mut self, entity: Entity, visit: impl FnOnce(Q::Item<'_>) -> R) -> Option<R> {
        let slots = self.start()..self.end();
        if !self.world.entities.is_alive(entity) || !slots.contains(&entity.index()) {
            return None;
        }
        let tick = self.world.change_tick;
        let guards = self.guards.as_mut()?;
        if !self.conditions.accept_with::<Q>(guards, entity.index()) {
            return None;
        }
        Q::fetch(guards, entity.index(), tick).map(visit)
    }

    /// The matching entities' items, in ascending index order. Available when
    /// every term only reads.
    pub fn iter(&self) -> impl Iterator<Item = Q::Item<'_>> + '_
    where
        Q: ReadOnlyQueryData,
    {
        let guards = self.guards.as_ref();
        self.slots().filter_map(move |slot| {
            let guards = guards?;
            if !self.conditions.accept_with::<Q>(guards, slot) {
                return None;
            }
            Q::fetch_shared(guards, slot)
        })
    }

    /// The first matching entity's item, for queries expected to match one.
    pub fn first(&self) -> Option<Q::Item<'_>>
    where
        Q: ReadOnlyQueryData,
    {
        self.iter().next()
    }

    /// How many entities match.
    #[must_use]
    pub fn count(&self) -> usize {
        let mut count = 0;
        self.for_each_slot(|_| count += 1);
        count
    }

    /// Whether no entity matches.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Append the matching entities to `out`, in ascending index order.
    pub fn entities(&self, out: &mut Vec<Entity>) {
        let entities = &self.world.entities;
        self.for_each_slot(|slot| out.extend(entities.entity_at(slot)));
    }

    /// Visit the slot of every matching entity without yielding items (and so
    /// without stamping anything changed).
    fn for_each_slot(&self, mut visit: impl FnMut(u32)) {
        let _ = self.guards.as_ref().map(|guards| {
            for slot in self.slots() {
                if self.conditions.accept_with::<Q>(guards, slot) && Q::matches(guards, slot) {
                    visit(slot);
                }
            }
        });
    }
}
