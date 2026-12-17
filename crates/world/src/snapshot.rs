//! Whole-world snapshots and the state digest.
//!
//! A snapshot is every piece of described state in a fixed order: the header
//! (change stamps, tick, step, random stream), the entity table, then one
//! named, length-prefixed section per described component type and per
//! described resource. Reading one back validates all of it before the world
//! is touched.
//!
//! **Left out, by design:** undescribed components and resources (see
//! [`World::undescribed`]), observers, queued commands, and anything a
//! [`Schedule`](crate::Schedule) holds — the systems themselves are code.

use core::any::Any;
use core::fmt;

use renew_ecs::{Entities, Entity};
use renew_fixed::Fixed;

use crate::codec::{DecodeError, Reader, Writer};
use crate::column::{AnyColumn, Column};
use crate::hierarchy::{Children, Parent};
use crate::world::{DISABLED_SELF, PARKED_SCHEDULES, ResourceOps, World, WorldRng};

const MAGIC: &[u8; 4] = b"RNWS";
/// The snapshot layout this build writes and reads.
pub const SNAPSHOT_VERSION: u32 = 1;

/// Why a snapshot was refused. The world is unchanged in every case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// The bytes do not start with a snapshot's signature.
    NotASnapshot,
    /// The snapshot was written by a layout this build does not read.
    UnsupportedVersion(u32),
    /// The snapshot holds a component or resource this world has not
    /// registered; the name is the stored one.
    UnknownSection(String),
    /// A section appears twice.
    DuplicateSection(String),
    /// Part of the snapshot is malformed; `section` says which.
    Invalid {
        /// `"header"`, `"entities"`, `"hierarchy"`, or a stored name.
        section: String,
        /// What was wrong with it.
        error: DecodeError,
    },
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotASnapshot => f.write_str("not a world snapshot"),
            Self::UnsupportedVersion(version) => {
                write!(f, "snapshot layout {version} is not supported")
            }
            Self::UnknownSection(name) => {
                write!(
                    f,
                    "the snapshot holds `{name}`, which this world has not registered"
                )
            }
            Self::DuplicateSection(name) => write!(f, "the snapshot holds `{name}` twice"),
            Self::Invalid { section, error } => write!(f, "snapshot section `{section}`: {error}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

fn invalid(section: &str) -> impl Fn(DecodeError) -> SnapshotError + '_ {
    move |error| SnapshotError::Invalid {
        section: section.to_owned(),
        error,
    }
}

/// The plain fields at the front of a snapshot.
struct Header {
    change_tick: u64,
    tick: u64,
    delta: Fixed,
    rng: (u64, u64, u64),
    propagated: u64,
    system_ticks: Vec<u64>,
    started: bool,
    schedule_signature: u64,
    parked_ticks: Vec<(u64, Vec<u64>)>,
}

/// The highest change stamp a snapshot may carry. Stamps only count up, one
/// per system run; a stored value near the top of the range would saturate
/// and end change detection, so it is refused. At a million stamps a second
/// this ceiling is a hundred thousand years away.
const CHANGE_STAMP_CEILING: u64 = 1 << 62;

impl Header {
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let change_tick = input.u64()?;
        let tick = input.u64()?;
        let delta = Fixed::from_bits(input.i64()?);
        let rng = (input.u64()?, input.u64()?, input.u64()?);
        let propagated = input.u64()?;
        let count = input.count(8)?;
        let mut system_ticks = Vec::with_capacity(count);
        for _ in 0..count {
            system_ticks.push(input.u64()?);
        }
        let started = input.bool()?;
        let schedule_signature = input.u64()?;
        let parked = input.count(12)?;
        // A world that has met no schedule has left none either.
        if parked > PARKED_SCHEDULES || (schedule_signature == 0 && parked != 0) {
            return Err(DecodeError::Invalid("more parked schedules than are kept"));
        }
        let mut parked_ticks: Vec<(u64, Vec<u64>)> = Vec::with_capacity(parked);
        for _ in 0..parked {
            let signature = input.u64()?;
            let count = input.count(8)?;
            let mut stamps = Vec::with_capacity(count);
            for _ in 0..count {
                stamps.push(input.u64()?);
            }
            if signature == 0
                || signature == schedule_signature
                || parked_ticks.iter().any(|(other, _)| *other == signature)
            {
                return Err(DecodeError::Invalid("a parked schedule that cannot occur"));
            }
            parked_ticks.push((signature, stamps));
        }
        if change_tick == 0
            || change_tick > CHANGE_STAMP_CEILING
            || propagated >= change_tick
            || system_ticks
                .iter()
                .chain(parked_ticks.iter().flat_map(|(_, stamps)| stamps))
                .any(|stamp| *stamp >= change_tick)
        {
            return Err(DecodeError::Invalid("a change stamp from the future"));
        }
        if rng.2 % 2 == 0 {
            return Err(DecodeError::Invalid(
                "a random stream with an even increment",
            ));
        }
        Ok(Self {
            change_tick,
            tick,
            delta,
            rng,
            propagated,
            system_ticks,
            started,
            schedule_signature,
            parked_ticks,
        })
    }
}

fn decode_entities(input: &mut Reader<'_>) -> Result<(Entities, Vec<u8>), DecodeError> {
    let capacity = input.count(6)?;
    let mut generations = Vec::with_capacity(capacity);
    let mut alive = Vec::with_capacity(capacity);
    let mut flags = Vec::with_capacity(capacity);
    for _ in 0..capacity {
        generations.push(input.u32()?);
        let live = input.bool()?;
        let flag = input.u8()?;
        if flag & !DISABLED_SELF != 0 || (!live && flag != 0) {
            return Err(DecodeError::Invalid("entity flags that cannot occur"));
        }
        alive.push(live);
        flags.push(flag);
    }
    let free_count = input.count(4)?;
    let mut free = Vec::with_capacity(free_count);
    for _ in 0..free_count {
        free.push(input.u32()?);
    }
    let entities = Entities::from_parts(generations, alive, free).ok_or(DecodeError::Invalid(
        "an entity table that contradicts itself",
    ))?;
    Ok((entities, flags))
}

/// Whether the two halves of the hierarchy describe the same forest: every
/// parent link has its entry in the parent's child list, every entry has its
/// link, and no entity is its own ancestor.
/// What the loop check knows about one entity's chain of parents.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Climb {
    Unknown,
    /// On the chain being climbed right now.
    OnPath,
    /// Known to end at a root.
    Settled,
}

fn hierarchy_is_sound(
    entities: &Entities,
    parents: Option<&Column<Parent>>,
    children: Option<&Column<Children>>,
) -> bool {
    let parent_values = parents.and_then(Column::values);
    let child_values = children.and_then(Column::values);
    let parent_of = |entity: Entity| -> Option<Entity> {
        let position = parents?.position(entity.index())?;
        Some(parent_values.as_ref()?.get(position as usize)?.0)
    };
    let mut links = 0_usize;
    let mut reaches_root = vec![Climb::Unknown; entities.capacity()];
    let mut path: Vec<u32> = Vec::new();
    for entity in entities.iter() {
        let Some(parent) = parent_of(entity) else {
            continue;
        };
        links += 1;
        if !entities.is_alive(parent) || parent == entity {
            return false;
        }
        // Climb until a root, or an entity already known to reach one. Each
        // entity is climbed through once across the whole check, so this is
        // linear however deep the chains are.
        path.clear();
        let mut cursor = entity;
        loop {
            match reaches_root.get(cursor.index() as usize).copied() {
                Some(Climb::Settled) => break,
                // Back on the path being climbed: a loop.
                Some(Climb::OnPath) | None => return false,
                Some(Climb::Unknown) => {}
            }
            let mark = reaches_root.get_mut(cursor.index() as usize);
            let _ = mark.map(|mark| *mark = Climb::OnPath);
            path.push(cursor.index());
            match parent_of(cursor) {
                Some(above) => cursor = above,
                None => break,
            }
        }
        for slot in &path {
            let mark = reaches_root.get_mut(*slot as usize);
            let _ = mark.map(|mark| *mark = Climb::Settled);
        }
    }
    let mut entries = 0_usize;
    let mut sorted: Vec<Entity> = Vec::new();
    for entity in entities.iter() {
        let list = children
            .and_then(|children| children.position(entity.index()))
            .and_then(|position| child_values.as_ref()?.get(position as usize));
        let Some(list) = list else {
            continue;
        };
        entries += list.0.len();
        if list.iter().any(|child| parent_of(child) != Some(entity)) {
            return false;
        }
        sorted.clear();
        sorted.extend(list.iter());
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair.first() == pair.get(1)) {
            return false;
        }
    }
    // Every entry is a distinct child whose link points back, so equal
    // counts mean every link is listed too.
    links == entries
}

impl World {
    /// The plain fields: change stamps, tick, step, random stream.
    fn write_header(&self, out: &mut Writer) {
        out.u64(self.change_tick);
        out.u64(self.tick);
        out.i64(self.delta.to_bits());
        let (seed, state, increment) = self.rng.state();
        out.u64(seed);
        out.u64(state);
        out.u64(increment);
        out.u64(self.propagation.last);
        out.len_prefix(self.system_ticks.len());
        for stamp in &self.system_ticks {
            out.u64(*stamp);
        }
        out.bool(self.started);
        out.u64(self.schedule_signature);
        out.len_prefix(self.parked_ticks.len());
        for (signature, stamps) in &self.parked_ticks {
            out.u64(*signature);
            out.len_prefix(stamps.len());
            for stamp in stamps {
                out.u64(*stamp);
            }
        }
    }

    /// The entity table: generation, liveness and enabled flag per slot, and
    /// the free list in reuse order.
    fn write_entities(&self, out: &mut Writer) {
        let capacity = u32::try_from(self.entities.capacity()).unwrap_or(u32::MAX);
        out.u32(capacity);
        for slot in 0..capacity {
            out.u32(self.entities.generation_of(slot).unwrap_or(0));
            out.bool(self.entities.entity_at(slot).is_some());
            out.u8(self.flags.get(slot as usize).copied().unwrap_or(0) & DISABLED_SELF);
        }
        out.len_prefix(self.entities.free_slots().len());
        for slot in self.entities.free_slots() {
            out.u32(*slot);
        }
    }

    /// The described resources that hold a value: name, encoder, value.
    fn stored_resources(
        &self,
    ) -> impl Iterator<Item = (&str, ResourceOps, &core::cell::RefCell<Box<dyn Any>>)> + Clone {
        self.resources
            .iter()
            .filter_map(|entry| Some((entry.name.as_deref()?, entry.ops?, entry.value.as_ref()?)))
    }

    fn write_resource(
        name: &str,
        ops: ResourceOps,
        value: &core::cell::RefCell<Box<dyn Any>>,
        out: &mut Writer,
    ) {
        if let Ok(value) = value.try_borrow() {
            (ops.encode)(&**value, out);
        } else {
            debug_assert!(
                false,
                "resource `{name}` is mutably borrowed during a snapshot"
            );
        }
    }

    /// Write every piece of described state, in a fixed order.
    fn write_state(&self, out: &mut Writer) {
        self.write_header(out);
        self.write_entities(out);

        let described = self.columns.iter().filter(|column| column.name().is_some());
        out.len_prefix(described.clone().count());
        for column in described {
            out.str(column.name().unwrap_or_default());
            let mark = out.begin_section();
            column.encode_rows(out);
            out.end_section(mark);
        }

        let stored = self.stored_resources();
        out.len_prefix(stored.clone().count());
        for (name, ops, value) in stored {
            out.str(name);
            let mark = out.begin_section();
            Self::write_resource(name, ops, value, out);
            out.end_section(mark);
        }
    }

    /// The digest taken apart: one entry per section of described state, in
    /// snapshot order — `"header"` (stamps, tick, step, random stream),
    /// `"entities"`, then every described component and resource under its
    /// stable name.
    ///
    /// For finding out *what* diverged when two runs' digests differ: compare
    /// the two lists and the first unequal entry names the state that went
    /// its own way. The entries are not the pieces [`World::digest`] is made
    /// of; equal lists do imply equal digests.
    #[must_use]
    pub fn digest_sections(&self) -> Vec<(String, u64)> {
        let mut sections = Vec::new();
        let mut section = |name: &str, write: &dyn Fn(&mut Writer)| {
            let mut out = Writer::digesting();
            write(&mut out);
            sections.push((name.to_owned(), out.digest()));
        };
        section("header", &|out| self.write_header(out));
        section("entities", &|out| self.write_entities(out));
        for column in &self.columns {
            if let Some(name) = column.name() {
                section(name, &|out| column.encode_rows(out));
            }
        }
        for (name, ops, value) in self.stored_resources() {
            section(name, &|out| Self::write_resource(name, ops, value, out));
        }
        sections
    }

    /// Read the component sections into fresh columns, one slot per column
    /// this world has; `None` where the snapshot had no section.
    fn decode_components(
        &self,
        input: &mut Reader<'_>,
        entities: &Entities,
        change_tick: u64,
    ) -> Result<Vec<Option<Box<dyn AnyColumn>>>, SnapshotError> {
        let mut columns: Vec<Option<Box<dyn AnyColumn>>> =
            self.columns.iter().map(|_| None).collect();
        let count = input.count(8).map_err(invalid("components"))?;
        for _ in 0..count {
            let name = input.str().map_err(invalid("components"))?;
            let mut section = input.section().map_err(invalid(name))?;
            if self.is_retired(name) {
                continue;
            }
            let (column, slot) = self
                .column_names
                .get(name)
                .and_then(|id| {
                    Some((
                        self.columns.get(*id as usize)?,
                        columns.get_mut(*id as usize)?,
                    ))
                })
                .ok_or_else(|| SnapshotError::UnknownSection(name.to_owned()))?;
            if slot.is_some() {
                return Err(SnapshotError::DuplicateSection(name.to_owned()));
            }
            *slot = Some(
                column
                    .decode_rows(&mut section, entities, change_tick)
                    .map_err(invalid(name))?,
            );
        }
        Ok(columns)
    }

    /// Read the resource sections into fresh values, one slot per resource
    /// this world has; `None` where the snapshot had no section.
    fn decode_resources(
        &self,
        input: &mut Reader<'_>,
    ) -> Result<Vec<Option<Box<dyn Any>>>, SnapshotError> {
        let mut values: Vec<Option<Box<dyn Any>>> = self.resources.iter().map(|_| None).collect();
        let count = input.count(8).map_err(invalid("resources"))?;
        for _ in 0..count {
            let name = input.str().map_err(invalid("resources"))?;
            let mut section = input.section().map_err(invalid(name))?;
            if self.is_retired(name) {
                continue;
            }
            let (ops, slot) = self
                .resource_names
                .get(name)
                .and_then(|id| {
                    Some((
                        self.resources.get(*id as usize)?.ops?,
                        values.get_mut(*id as usize)?,
                    ))
                })
                .ok_or_else(|| SnapshotError::UnknownSection(name.to_owned()))?;
            if slot.is_some() {
                return Err(SnapshotError::DuplicateSection(name.to_owned()));
            }
            let value = (ops.decode)(&mut section).map_err(invalid(name))?;
            if !section.is_empty() {
                return Err(invalid(name)(DecodeError::Invalid(
                    "bytes left over after a resource",
                )));
            }
            *slot = Some(value);
        }
        Ok(values)
    }

    /// A 64-bit digest (FNV-1a) of every piece of described state: entities
    /// and their generations, enabled flags, described components with their
    /// change stamps, described resources and events, tick, step, random
    /// stream and change stamps.
    ///
    /// Two worlds that have been through the same history have the same
    /// digest; a world restored from a snapshot has the digest it had when
    /// the snapshot was taken. Left out: everything the module docs list as
    /// not part of a snapshot.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut out = Writer::digesting();
        self.write_state(&mut out);
        out.digest()
    }

    /// Every piece of described state as bytes: a save, a network baseline,
    /// or a rollback point that outlives the process. Apply queued commands
    /// first; they are not part of it.
    #[must_use]
    pub fn snapshot(&self) -> Vec<u8> {
        debug_assert!(
            self.commands().is_empty(),
            "commands are queued and will not be saved"
        );
        let mut out = Writer::new();
        out.raw(MAGIC);
        out.u32(SNAPSHOT_VERSION);
        self.write_state(&mut out);
        out.into_bytes()
    }

    /// Replace this world's described state with a snapshot's.
    ///
    /// Afterwards the world's digest is the one it had when the snapshot was
    /// taken. No observer runs: loading state is not a change in the game.
    ///
    /// The world must have registered every component, resource and event
    /// type the snapshot holds (under the same names), or have declared the
    /// name gone with [`World::retire`]. Described types the snapshot does
    /// not mention end up empty: a component type with no rows, a resource
    /// with no value (it did not exist when the snapshot was taken).
    /// Undescribed components are cleared, since the entities they sat on
    /// are gone, and undescribed event channels emptied; undescribed
    /// resources keep their value.
    ///
    /// # Errors
    ///
    /// [`SnapshotError`] when the bytes are not a snapshot this build reads,
    /// name something unregistered, or are malformed in any way — including
    /// components on dead entities, rows out of order, and a hierarchy whose
    /// parent and child links disagree. The world is left exactly as it was.
    pub fn restore(&mut self, bytes: &[u8]) -> Result<(), SnapshotError> {
        let mut input = Reader::new(bytes);
        if input.raw(MAGIC.len()).ok() != Some(MAGIC.as_slice()) {
            return Err(SnapshotError::NotASnapshot);
        }
        let version = input.u32().map_err(invalid("header"))?;
        if version != SNAPSHOT_VERSION {
            return Err(SnapshotError::UnsupportedVersion(version));
        }
        let header = Header::decode(&mut input).map_err(invalid("header"))?;
        let (entities, flags) = decode_entities(&mut input).map_err(invalid("entities"))?;

        let columns = self.decode_components(&mut input, &entities, header.change_tick)?;
        let values = self.decode_resources(&mut input)?;
        if !input.is_empty() {
            return Err(invalid("end")(DecodeError::Invalid(
                "bytes left over after the snapshot",
            )));
        }

        let typed = |id: Option<u32>| columns.get(id? as usize)?.as_deref();
        let parents =
            typed(self.id_of::<Parent>()).and_then(|column| column.as_any().downcast_ref());
        let children =
            typed(self.id_of::<Children>()).and_then(|column| column.as_any().downcast_ref());
        if !hierarchy_is_sound(&entities, parents, children) {
            return Err(invalid("hierarchy")(DecodeError::Invalid(
                "parent and child links that disagree",
            )));
        }

        // Everything checked out: commit.
        self.entities = entities;
        self.flags = flags;
        for (column, decoded) in self.columns.iter_mut().zip(columns) {
            match decoded {
                Some(decoded) => *column = decoded,
                None => column.clear(),
            }
        }
        for (entry, value) in self.resources.iter_mut().zip(values) {
            // A described resource the snapshot holds no value for did not
            // exist when it was taken, and does not exist after it is loaded.
            if entry.ops.is_some() {
                entry.value = value.map(core::cell::RefCell::new);
            }
            entry.reset_undescribed_channel();
        }
        self.change_tick = header.change_tick;
        self.last_run = 0;
        self.current_system = None;
        self.schedule_signature = header.schedule_signature;
        self.system_ticks = header.system_ticks;
        self.parked_ticks = header.parked_ticks;
        self.started = header.started;
        self.tick = header.tick;
        self.delta = header.delta;
        self.rng = WorldRng::restore(header.rng.0, header.rng.1, header.rng.2);
        self.propagation.last = header.propagated;
        let roots: Vec<Entity> = self
            .entities
            .iter()
            .filter(|entity| self.parent(*entity).is_none())
            .collect();
        for root in roots {
            self.rederive_inherited(root);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Forest {
        entities: Entities,
        parents: Column<Parent>,
        children: Column<Children>,
    }

    fn forest(count: usize) -> (Forest, Vec<Entity>) {
        let mut entities = Entities::new();
        let made = (0..count).map(|_| entities.spawn()).collect();
        let forest = Forest {
            entities,
            parents: Column::new(),
            children: Column::new(),
        };
        (forest, made)
    }

    impl Forest {
        fn link(&mut self, child: Entity, parent: Entity) {
            self.parents.insert(child.index(), Parent(parent), 1);
        }
        fn list(&mut self, parent: Entity, kids: &[Entity]) {
            let list = Children(VecDeque::from(kids.to_vec()));
            self.children.insert(parent.index(), list, 1);
        }
        fn sound(&self) -> bool {
            hierarchy_is_sound(&self.entities, Some(&self.parents), Some(&self.children))
        }
    }

    #[test]
    fn a_forest_whose_links_and_lists_agree_is_sound() {
        let (mut forest, e) = forest(3);
        forest.link(e[1], e[0]);
        forest.link(e[2], e[1]);
        forest.list(e[0], &[e[1]]);
        forest.list(e[1], &[e[2]]);
        assert!(forest.sound());
    }

    #[test]
    fn two_entities_that_are_each_others_parent_are_not() {
        let (mut forest, e) = forest(2);
        forest.link(e[0], e[1]);
        forest.link(e[1], e[0]);
        assert!(!forest.sound());
    }

    #[test]
    fn a_chain_that_climbs_to_something_not_alive_is_not_sound() {
        let (mut forest, e) = forest(2);
        forest.link(e[0], e[1]);
        forest.link(e[1], Entity::from_parts(50, 0));
        assert!(!forest.sound());
    }

    #[test]
    fn a_child_listed_twice_is_not_sound() {
        let (mut forest, e) = forest(2);
        forest.link(e[1], e[0]);
        forest.list(e[0], &[e[1], e[1]]);
        assert!(!forest.sound());
    }

    #[test]
    fn a_child_listed_under_a_parent_it_does_not_name_is_not_sound() {
        let (mut forest, e) = forest(3);
        forest.link(e[1], e[0]);
        forest.list(e[2], &[e[1]]);
        assert!(!forest.sound());
    }
}
