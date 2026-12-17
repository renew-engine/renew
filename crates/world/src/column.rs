//! One component type's storage: a sparse set with change stamps.
//!
//! The index (`sparse`, `dense`, `added`) is plain data and only changes
//! through `&mut`, which is what makes structural change impossible while a
//! query is running. The values sit behind a `RefCell` so a query can hold
//! `&World` and still hand out `&mut T`, and the changed stamps are `Cell`s so
//! a filter can read them while the values are mutably borrowed.

use core::any::Any;
use core::cell::{Cell, Ref, RefCell, RefMut};

use renew_ecs::Entities;

use crate::codec::{Component, DecodeError, EntityMap, Reader, Writer};

/// "This slot holds nothing", in `sparse`.
pub(crate) const ABSENT: u32 = u32::MAX;

/// What a described component type can do beyond being stored.
pub(crate) struct Description<T> {
    pub(crate) name: &'static str,
    clone: fn(&T) -> T,
    /// `clone_from`: a copy into an existing value, reusing what it owns.
    clone_into: fn(&mut T, &T),
    revision: u32,
    encode: fn(&T, &mut Writer),
    decode: fn(&mut Reader<'_>, u32) -> Result<T, DecodeError>,
    map_entities: fn(&mut T, &EntityMap),
}

impl<T> Clone for Description<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Description<T> {}

impl<T: Component> Description<T> {
    pub(crate) fn of() -> Self {
        Self {
            name: T::NAME,
            clone: T::clone,
            clone_into: T::clone_from,
            revision: T::REVISION,
            encode: T::encode,
            decode: T::decode_revision,
            map_entities: T::map_entities,
        }
    }
}

/// Components of one type, addressed by entity slot.
pub(crate) struct Column<T> {
    /// Entity slot to dense position, or [`ABSENT`].
    sparse: Vec<u32>,
    /// Dense position to entity slot.
    dense: Vec<u32>,
    /// Change stamp at which each row was inserted.
    added: Vec<u64>,
    /// Change stamp at which each row was last written.
    changed: Vec<Cell<u64>>,
    values: RefCell<Vec<T>>,
    /// The slots that hold a row, ascending: a cache for queries that walk
    /// this column instead of every slot. Rebuilt on demand when stale.
    order: RefCell<Vec<u32>>,
    order_stale: Cell<bool>,
    description: Option<Description<T>>,
}

impl<T: 'static> Column<T> {
    pub(crate) const fn new() -> Self {
        Self {
            sparse: Vec::new(),
            dense: Vec::new(),
            added: Vec::new(),
            changed: Vec::new(),
            values: RefCell::new(Vec::new()),
            order: RefCell::new(Vec::new()),
            order_stale: Cell::new(false),
            description: None,
        }
    }

    pub(crate) fn describe(&mut self, description: Description<T>) {
        self.description = Some(description);
    }

    /// One past the highest slot that can hold a row.
    pub(crate) fn span(&self) -> usize {
        self.sparse.len()
    }

    /// The dense position of a slot's row.
    #[inline]
    pub(crate) fn position(&self, slot: u32) -> Option<u32> {
        match self.sparse.get(slot as usize) {
            Some(&position) if position != ABSENT => Some(position),
            _ => None,
        }
    }

    /// The values, shared. `None` when they are mutably borrowed elsewhere,
    /// which is a contract violation and asserted as one.
    pub(crate) fn values(&self) -> Option<Ref<'_, Vec<T>>> {
        let borrowed = self.values.try_borrow().ok();
        debug_assert!(
            borrowed.is_some(),
            "{} is mutably borrowed elsewhere",
            core::any::type_name::<T>()
        );
        borrowed
    }

    /// The values, shared, or `None` when they are mutably borrowed — for a
    /// caller that has another way to read them and so does not treat that
    /// as a violation.
    pub(crate) fn values_if_free(&self) -> Option<Ref<'_, Vec<T>>> {
        self.values.try_borrow().ok()
    }

    /// The values, exclusive. `None` when they are borrowed elsewhere, which
    /// is a contract violation and asserted as one.
    pub(crate) fn values_mut(&self) -> Option<RefMut<'_, Vec<T>>> {
        let borrowed = self.values.try_borrow_mut().ok();
        debug_assert!(
            borrowed.is_some(),
            "{} is already borrowed elsewhere",
            core::any::type_name::<T>()
        );
        borrowed
    }

    /// The changed stamp of a row.
    #[inline]
    pub(crate) fn changed_cell(&self, position: u32) -> Option<&Cell<u64>> {
        self.changed.get(position as usize)
    }

    /// A row's value through exclusive access to the column: no run-time
    /// borrow to fail.
    pub(crate) fn get_exclusive(&mut self, slot: u32) -> Option<&mut T> {
        let position = self.position(slot)?;
        self.values.get_mut().get_mut(position as usize)
    }

    /// Store a value, returning the one it replaced. A new row is stamped
    /// added and changed; a replaced one only changed.
    pub(crate) fn insert(&mut self, slot: u32, value: T, tick: u64) -> Option<T> {
        if let Some(position) = self.position(slot) {
            let stamp = self.changed.get(position as usize);
            let _ = stamp.map(|cell| cell.set(tick));
            let existing = self.values.get_mut().get_mut(position as usize)?;
            return Some(core::mem::replace(existing, value));
        }
        self.push_row(slot, value, tick, tick);
        None
    }

    /// Append a row for a slot known to hold none.
    fn push_row(&mut self, slot: u32, value: T, added: u64, changed: u64) {
        let Ok(position) = u32::try_from(self.dense.len()) else {
            return;
        };
        let needed = (slot as usize).saturating_add(1);
        if self.sparse.len() < needed {
            self.sparse.resize(needed, ABSENT);
        }
        let entry = self.sparse.get_mut(slot as usize);
        let _ = entry.map(|entry| *entry = position);
        // A slot above every slot so far keeps the sorted cache sorted, which
        // is the common case: fresh entities take ascending slots.
        let order = self.order.get_mut();
        if !self.order_stale.get() && order.last().is_none_or(|last| *last < slot) {
            order.push(slot);
        } else {
            self.order_stale.set(true);
        }
        self.dense.push(slot);
        self.added.push(added);
        self.changed.push(Cell::new(changed));
        self.values.get_mut().push(value);
    }

    /// Remove a slot's row, returning its value. The last row moves into the
    /// hole, so this is constant time.
    pub(crate) fn remove(&mut self, slot: u32) -> Option<T> {
        let position = self.position(slot)? as usize;
        let last = self.dense.len().checked_sub(1)?;
        let moved = self.dense.get(last).copied()?;
        self.order_stale.set(true);
        self.dense.swap_remove(position);
        self.added.swap_remove(position);
        self.changed.swap_remove(position);
        let value = self.values.get_mut().swap_remove(position);
        if position != last
            && let Some(entry) = self.sparse.get_mut(moved as usize)
        {
            *entry = u32::try_from(position).unwrap_or(ABSENT);
        }
        let entry = self.sparse.get_mut(slot as usize);
        let _ = entry.map(|entry| *entry = ABSENT);
        Some(value)
    }

    /// `(slot, position)` for every row, in ascending slot order.
    fn rows(&self) -> impl Iterator<Item = (u32, usize)> + '_ {
        self.sparse
            .iter()
            .enumerate()
            .filter(|(_, position)| **position != ABSENT)
            .filter_map(|(slot, position)| Some((u32::try_from(slot).ok()?, *position as usize)))
    }
}

/// A column with its component type erased: what the world can do to every
/// column without knowing what it holds.
pub(crate) trait AnyColumn {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn contains(&self, slot: u32) -> bool;
    fn len(&self) -> usize;
    /// Drop a slot's row. Returns whether there was one.
    fn discard(&mut self, slot: u32) -> bool;
    fn clear(&mut self);
    fn added_tick(&self, slot: u32) -> Option<u64>;
    fn changed_tick(&self, slot: u32) -> Option<u64>;
    /// Stamp a slot's row as changed.
    fn touch(&self, slot: u32, tick: u64);
    /// The slots that hold a row, ascending. `None` when the cache is stale
    /// and in use, which only tells the caller to walk slots instead.
    fn sorted_slots(&self) -> Option<Ref<'_, Vec<u32>>>;
    /// The stable name, for a described type.
    fn name(&self) -> Option<&'static str>;
    /// A deep copy of a described column; an empty column of the same type
    /// otherwise.
    fn clone_column(&self) -> Box<dyn AnyColumn>;
    /// Every row in slot order: the encoding revision, the count, then slot,
    /// stamps and value per row.
    fn encode_rows(&self, out: &mut Writer);
    /// A fresh column of the same type read from [`AnyColumn::encode_rows`]
    /// output, checked against the entity table it will live beside.
    fn decode_rows(
        &self,
        input: &mut Reader<'_>,
        entities: &Entities,
        max_tick: u64,
    ) -> Result<Box<dyn AnyColumn>, DecodeError>;
    /// One row's value alone, behind its encoding revision, with the entity
    /// handles inside it remapped.
    /// Returns whether the slot had one.
    fn encode_value(&self, slot: u32, map: &EntityMap, out: &mut Writer) -> bool;
    /// Decode one value (revision first) without storing it: the first half
    /// of an insert that must not begin until every value is known good.
    fn decode_value(&self, input: &mut Reader<'_>) -> Result<Box<dyn Any>, DecodeError>;
    /// Store a value [`AnyColumn::decode_value`] produced, remapping the
    /// entity handles inside it. Returns whether the slot had no row before;
    /// a value of another type is dropped.
    fn insert_value(&mut self, slot: u32, value: Box<dyn Any>, tick: u64, map: &EntityMap) -> bool;
    /// Make this column's rows a copy of `source`'s, reusing the buffers it
    /// already has. Returns `false`, changing nothing, when `source` holds
    /// another type or cannot be copied.
    fn copy_rows_from(&mut self, source: &dyn AnyColumn) -> bool;
}

impl<T: 'static> AnyColumn for Column<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn contains(&self, slot: u32) -> bool {
        self.position(slot).is_some()
    }

    fn len(&self) -> usize {
        self.dense.len()
    }

    fn discard(&mut self, slot: u32) -> bool {
        self.remove(slot).is_some()
    }

    fn clear(&mut self) {
        self.sparse.clear();
        self.dense.clear();
        self.added.clear();
        self.changed.clear();
        self.values.get_mut().clear();
        self.order.get_mut().clear();
        self.order_stale.set(false);
    }

    fn added_tick(&self, slot: u32) -> Option<u64> {
        self.added.get(self.position(slot)? as usize).copied()
    }

    fn changed_tick(&self, slot: u32) -> Option<u64> {
        Some(self.changed.get(self.position(slot)? as usize)?.get())
    }

    fn touch(&self, slot: u32, tick: u64) {
        if let Some(cell) = self
            .position(slot)
            .and_then(|position| self.changed.get(position as usize))
        {
            cell.set(tick);
        }
    }

    fn sorted_slots(&self) -> Option<Ref<'_, Vec<u32>>> {
        if self.order_stale.get() {
            let mut order = self.order.try_borrow_mut().ok()?;
            order.clear();
            order.extend_from_slice(&self.dense);
            order.sort_unstable();
            self.order_stale.set(false);
        }
        self.order.try_borrow().ok()
    }

    fn name(&self) -> Option<&'static str> {
        self.description.map(|description| description.name)
    }

    fn clone_column(&self) -> Box<dyn AnyColumn> {
        let mut copy = Self::new();
        copy.description = self.description;
        if let (Some(description), Some(values)) = (self.description, self.values()) {
            copy.sparse.clone_from(&self.sparse);
            copy.dense.clone_from(&self.dense);
            copy.added.clone_from(&self.added);
            copy.changed.clone_from(&self.changed);
            copy.order_stale.set(true);
            let cloned = copy.values.get_mut();
            cloned.reserve(values.len());
            cloned.extend(values.iter().map(description.clone));
        }
        Box::new(copy)
    }

    fn encode_rows(&self, out: &mut Writer) {
        let (Some(description), Some(values)) = (self.description, self.values()) else {
            out.u32(0);
            out.len_prefix(0);
            return;
        };
        out.u32(description.revision);
        out.len_prefix(self.dense.len());
        let complete = |(slot, position): (u32, usize)| {
            Some((
                slot,
                values.get(position)?,
                self.added.get(position)?,
                self.changed.get(position)?,
            ))
        };
        for (slot, value, added, changed) in self.rows().filter_map(complete) {
            out.u32(slot);
            out.u64(*added);
            out.u64(changed.get());
            (description.encode)(value, out);
        }
    }

    fn decode_rows(
        &self,
        input: &mut Reader<'_>,
        entities: &Entities,
        max_tick: u64,
    ) -> Result<Box<dyn AnyColumn>, DecodeError> {
        let description = self.description.ok_or(DecodeError::Invalid(
            "rows for a component that is not described",
        ))?;
        let revision = input.u32()?;
        // Slot and two stamps: the least a row can take.
        let count = input.count(20)?;
        let mut column = Self::new();
        column.description = Some(description);
        let mut previous: Option<u32> = None;
        for _ in 0..count {
            let slot = input.u32()?;
            if previous.is_some_and(|previous| slot <= previous) {
                return Err(DecodeError::Invalid("component rows out of slot order"));
            }
            if entities.entity_at(slot).is_none() {
                return Err(DecodeError::Invalid(
                    "a component on an entity that is not alive",
                ));
            }
            let added = input.u64()?;
            let changed = input.u64()?;
            if added > changed || changed > max_tick {
                return Err(DecodeError::Invalid("a change stamp from the future"));
            }
            let value = (description.decode)(input, revision)?;
            column.push_row(slot, value, added, changed);
            previous = Some(slot);
        }
        if !input.is_empty() {
            return Err(DecodeError::Invalid(
                "bytes left over after a component's rows",
            ));
        }
        Ok(Box::new(column))
    }

    fn encode_value(&self, slot: u32, map: &EntityMap, out: &mut Writer) -> bool {
        let values = self.values();
        let row = self
            .position(slot)
            .and_then(|position| values.as_ref()?.get(position as usize));
        let (Some(description), Some(value)) = (self.description, row) else {
            return false;
        };
        let mut copy = (description.clone)(value);
        (description.map_entities)(&mut copy, map);
        out.u32(description.revision);
        (description.encode)(&copy, out);
        true
    }

    fn decode_value(&self, input: &mut Reader<'_>) -> Result<Box<dyn Any>, DecodeError> {
        let description = self.description.ok_or(DecodeError::Invalid(
            "a value for a component that is not described",
        ))?;
        let revision = input.u32()?;
        Ok(Box::new((description.decode)(input, revision)?))
    }

    fn insert_value(&mut self, slot: u32, value: Box<dyn Any>, tick: u64, map: &EntityMap) -> bool {
        let Ok(mut value) = value.downcast::<T>() else {
            return false;
        };
        let described = self.description;
        let _ = described.map(|description| (description.map_entities)(&mut value, map));
        self.insert(slot, *value, tick).is_none()
    }

    fn copy_rows_from(&mut self, source: &dyn AnyColumn) -> bool {
        let Some(source) = source.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let (Some(description), Some(values)) = (source.description, source.values()) else {
            return false;
        };
        self.description = Some(description);
        self.sparse.clone_from(&source.sparse);
        self.dense.clone_from(&source.dense);
        self.added.clone_from(&source.added);
        self.changed.clone_from(&source.changed);
        // Values that have a counterpart are copied into it, so one that
        // owns a buffer (a child list, a name) keeps it.
        let mine = self.values.get_mut();
        mine.truncate(values.len());
        for (mine, theirs) in mine.iter_mut().zip(values.iter()) {
            (description.clone_into)(mine, theirs);
        }
        let kept = mine.len();
        mine.extend(values.iter().skip(kept).map(description.clone));
        self.order.get_mut().clear();
        self.order_stale.set(true);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component;

    component! { #[derive(Debug, PartialEq)] struct Mass(u8); }

    fn duplicate<C: Clone>(value: &C) -> C {
        value.clone()
    }

    fn ents(count: usize) -> Entities {
        let mut entities = Entities::new();
        for _ in 0..count {
            entities.spawn();
        }
        entities
    }

    fn described() -> Column<Mass> {
        let mut column = Column::new();
        column.describe(Description::of());
        column
    }

    #[test]
    fn a_description_is_a_copyable_record_of_the_type() {
        let description = Description::<Mass>::of();
        let again = duplicate(&description);
        assert_eq!(again.name, "Mass");
    }

    #[test]
    fn an_undescribed_column_stores_rows_but_writes_and_reads_none() {
        let mut column: Column<u8> = Column::new();
        column.insert(3, 9, 1);
        assert_eq!(column.name(), None);
        let mut out = Writer::new();
        column.encode_rows(&mut out);
        assert_eq!(out.as_bytes(), &[0; 8], "a zero revision and a zero count");
        assert!(!column.encode_value(3, &EntityMap::new(), &mut out));
        assert_eq!(out.len(), 8);

        let entities = ents(4);
        let mut input = Reader::new(&[0; 8]);
        assert!(matches!(
            column.decode_rows(&mut input, &entities, 5),
            Err(DecodeError::Invalid(_))
        ));
        let mut input = Reader::new(&[0; 8]);
        assert!(column.decode_value(&mut input).is_err());

        let copy = column.clone_column();
        assert_eq!(
            copy.len(),
            0,
            "an undescribed column clones to an empty one"
        );
        let mut target: Column<u8> = Column::new();
        assert!(!target.copy_rows_from(&column));
        assert_eq!(target.len(), 0);
    }

    #[test]
    fn clearing_drops_every_row_and_the_slot_cache() {
        let mut column = described();
        column.insert(1, Mass(1), 1);
        column.insert(4, Mass(2), 1);
        assert_eq!(
            column.sorted_slots().map(|slots| slots.clone()),
            Some(vec![1, 4])
        );
        AnyColumn::clear(&mut column);
        assert_eq!(column.len(), 0);
        assert!(!column.contains(1));
        assert_eq!(column.sorted_slots().map(|slots| slots.len()), Some(0));
        column.insert(2, Mass(3), 2);
        assert_eq!(
            column.sorted_slots().map(|slots| slots.clone()),
            Some(vec![2])
        );
    }

    #[test]
    fn rows_must_arrive_in_ascending_slot_order() {
        let entities = ents(4);
        let mut out = Writer::new();
        out.u32(0);
        out.u32(2);
        for slot in [3_u32, 1] {
            out.u32(slot);
            out.u64(1);
            out.u64(1);
            out.u8(5);
        }
        let column = described();
        let mut input = Reader::new(out.as_bytes());
        assert!(matches!(
            column.decode_rows(&mut input, &entities, 9),
            Err(DecodeError::Invalid("component rows out of slot order"))
        ));
    }

    #[test]
    fn a_value_of_another_type_is_refused_and_a_column_of_another_type_is_not_copied() {
        let mut column = described();
        let stranger: Box<dyn Any> = Box::new(7_u64);
        assert!(!column.insert_value(1, stranger, 1, &EntityMap::new()));
        assert_eq!(column.len(), 0);

        let mut other: Column<u64> = Column::new();
        assert!(!other.copy_rows_from(&column));
        assert!(!column.copy_rows_from(&other));
    }

    #[test]
    fn a_value_can_be_written_alone_and_stored_elsewhere() {
        let mut column = described();
        column.insert(2, Mass(8), 1);
        let mut out = Writer::new();
        assert!(column.encode_value(2, &EntityMap::new(), &mut out));
        assert!(!column.encode_value(5, &EntityMap::new(), &mut out));
        let mut input = Reader::new(out.as_bytes());
        let value = column.decode_value(&mut input);
        let mut fresh = described();
        assert!(fresh.insert_value(
            6,
            value.unwrap_or_else(|_| Box::new(())),
            3,
            &EntityMap::new()
        ));
        assert_eq!(fresh.get_exclusive(6), Some(&mut Mass(8)));
    }

    #[test]
    fn removing_the_only_row_leaves_nothing_behind() {
        let mut column = described();
        column.insert(0, Mass(1), 1);
        assert_eq!(column.remove(0), Some(Mass(1)));
        assert_eq!(column.remove(0), None);
        assert_eq!(column.len(), 0);
        assert_eq!(column.added_tick(0), None);
        assert_eq!(column.changed_tick(0), None);
    }
}
