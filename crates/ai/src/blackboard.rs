//! Blackboards: typed keys, per-agent and per-group values, and change tracking.

use core::fmt;
use core::marker::PhantomData;

use renew_fixed::{Angle, Digest, Fixed, Vec2, Vec3};

use crate::{AiError, ConditionId, Conditions, Context, DebugKind, DebugSnapshot, EntityId};

/// The most keys one schema can hold.
pub const MAX_KEYS: usize = 1024;

/// The type of value a key holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueKind {
    /// `bool`.
    Bool,
    /// `i64`.
    Int,
    /// [`Fixed`].
    Fixed,
    /// [`Vec2`].
    Vec2,
    /// [`Vec3`].
    Vec3,
    /// [`Angle`].
    Angle,
    /// [`EntityId`].
    Entity,
    /// A game enumeration or name id, as `u32`.
    Enum,
}

/// A blackboard value. `None` means the key is not set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Value {
    /// Not set.
    #[default]
    None,
    /// A flag.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A fixed-point scalar.
    Fixed(Fixed),
    /// A plane vector.
    Vec2(Vec2),
    /// A world vector.
    Vec3(Vec3),
    /// An angle.
    Angle(Angle),
    /// A game object.
    Entity(EntityId),
    /// A game enumeration or name id.
    Enum(u32),
}

impl Value {
    /// The kind of value held, or `None` when unset.
    #[must_use]
    pub const fn kind(&self) -> Option<ValueKind> {
        match self {
            Value::None => None,
            Value::Bool(_) => Some(ValueKind::Bool),
            Value::Int(_) => Some(ValueKind::Int),
            Value::Fixed(_) => Some(ValueKind::Fixed),
            Value::Vec2(_) => Some(ValueKind::Vec2),
            Value::Vec3(_) => Some(ValueKind::Vec3),
            Value::Angle(_) => Some(ValueKind::Angle),
            Value::Entity(_) => Some(ValueKind::Entity),
            Value::Enum(_) => Some(ValueKind::Enum),
        }
    }

    /// Fold this value into a digest (a tag byte, then the payload).
    pub fn write_digest(&self, d: &mut Digest) {
        match *self {
            Value::None => d.write_u8(0),
            Value::Bool(v) => {
                d.write_u8(1);
                d.write_bool(v);
            }
            Value::Int(v) => {
                d.write_u8(2);
                d.write_i64(v);
            }
            Value::Fixed(v) => {
                d.write_u8(3);
                d.write_fixed(v);
            }
            Value::Vec2(v) => {
                d.write_u8(4);
                d.write_vec2(v);
            }
            Value::Vec3(v) => {
                d.write_u8(5);
                d.write_vec3(v);
            }
            Value::Angle(v) => {
                d.write_u8(6);
                d.write_angle(v);
            }
            Value::Entity(v) => {
                d.write_u8(7);
                d.write_u64(v.0);
            }
            Value::Enum(v) => {
                d.write_u8(8);
                d.write_u32(v);
            }
        }
    }

    /// The value as a number for comparisons and utility inputs: integers, fixed values,
    /// enumerations and flags (0 or 1). `None` for everything else.
    #[must_use]
    pub fn as_fixed(&self) -> Option<Fixed> {
        match *self {
            Value::Bool(v) => Some(if v { Fixed::ONE } else { Fixed::ZERO }),
            Value::Int(v) => Some(int_to_fixed(v)),
            Value::Fixed(v) => Some(v),
            Value::Enum(v) => Some(int_to_fixed(i64::from(v))),
            _ => None,
        }
    }
}

impl fmt::Display for Value {
    /// `unset`, `true`, `42`, `1.5`, `(1, 0, 2.5)`, `90 deg`, `entity 7`, `enum 3`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Value::None => f.write_str("unset"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Fixed(v) => write!(f, "{v}"),
            Value::Vec2(v) => write!(f, "({}, {})", v.x, v.y),
            Value::Vec3(v) => write!(f, "({}, {}, {})", v.x, v.y, v.z),
            Value::Angle(v) => write!(f, "{} deg", v.to_degrees()),
            Value::Entity(v) => write!(f, "entity {}", v.0),
            Value::Enum(v) => write!(f, "enum {v}"),
        }
    }
}

/// An integer as a fixed value, saturating at the fixed range.
fn int_to_fixed(v: i64) -> Fixed {
    const LIMIT: i64 = i64::MAX >> 16;
    Fixed::from_bits(v.clamp(-LIMIT, LIMIT) << 16)
}

mod sealed {
    pub trait Sealed {}
}

/// A type a blackboard key can hold.
pub trait BlackboardType: Copy + sealed::Sealed {
    /// The kind tag of this type.
    const KIND: ValueKind;
    /// Wrap into a [`Value`].
    fn into_value(self) -> Value;
    /// Unwrap from a [`Value`] of the same kind.
    fn from_value(value: Value) -> Option<Self>;
}

macro_rules! blackboard_type {
    ($t:ty, $kind:ident, $variant:ident) => {
        impl sealed::Sealed for $t {}
        impl BlackboardType for $t {
            const KIND: ValueKind = ValueKind::$kind;
            fn into_value(self) -> Value {
                Value::$variant(self)
            }
            fn from_value(value: Value) -> Option<Self> {
                match value {
                    Value::$variant(v) => Some(v),
                    _ => None,
                }
            }
        }
    };
}

blackboard_type!(bool, Bool, Bool);
blackboard_type!(i64, Int, Int);
blackboard_type!(Fixed, Fixed, Fixed);
blackboard_type!(Vec2, Vec2, Vec2);
blackboard_type!(Vec3, Vec3, Vec3);
blackboard_type!(Angle, Angle, Angle);
blackboard_type!(EntityId, Entity, Entity);
blackboard_type!(u32, Enum, Enum);

/// Who shares a key's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Each agent has its own value.
    Agent,
    /// Every agent of a group reads and writes one value. An agent in no group keeps a private
    /// value instead.
    Group,
}

/// A typed handle to one key of a [`BlackboardSchema`].
pub struct Key<T> {
    slot: u16,
    _type: PhantomData<fn() -> T>,
}

impl<T> Clone for Key<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Key<T> {}
impl<T> PartialEq for Key<T> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot
    }
}
impl<T> Eq for Key<T> {}
impl<T> core::fmt::Debug for Key<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Key({})", self.slot)
    }
}

impl<T> Key<T> {
    /// The key's index in its schema.
    #[must_use]
    pub const fn slot(self) -> u16 {
        self.slot
    }
}

/// What a schema records about one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInfo {
    /// The key's name (unique within the schema).
    pub name: String,
    /// The value type.
    pub kind: ValueKind,
    /// Who shares the value.
    pub scope: Scope,
    /// The value a fresh board starts with.
    pub default: Value,
}

/// The set of keys a family of blackboards holds. Built once, then given to [`Blackboards::new`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlackboardSchema {
    keys: Vec<KeyInfo>,
}

impl BlackboardSchema {
    /// An empty schema.
    #[must_use]
    pub fn new() -> Self {
        BlackboardSchema { keys: Vec::new() }
    }

    /// Add a key that starts unset.
    ///
    /// # Errors
    /// [`AiError::TooManyKeys`] past [`MAX_KEYS`] or when the name is taken.
    pub fn add<T: BlackboardType>(&mut self, name: &str, scope: Scope) -> Result<Key<T>, AiError> {
        self.push(name, T::KIND, scope, Value::None)
    }

    /// Add a key that starts at `default`.
    ///
    /// # Errors
    /// [`AiError::TooManyKeys`] past [`MAX_KEYS`] or when the name is taken.
    pub fn add_with_default<T: BlackboardType>(
        &mut self,
        name: &str,
        scope: Scope,
        default: T,
    ) -> Result<Key<T>, AiError> {
        self.push(name, T::KIND, scope, default.into_value())
    }

    fn push<T>(
        &mut self,
        name: &str,
        kind: ValueKind,
        scope: Scope,
        default: Value,
    ) -> Result<Key<T>, AiError> {
        if self.keys.len() >= MAX_KEYS || self.keys.iter().any(|k| k.name == name) {
            return Err(AiError::TooManyKeys);
        }
        let slot = self.keys.len() as u16;
        self.keys.push(KeyInfo {
            name: name.to_owned(),
            kind,
            scope,
            default,
        });
        Ok(Key {
            slot,
            _type: PhantomData,
        })
    }

    /// Find a key by name and type.
    #[must_use]
    pub fn key<T: BlackboardType>(&self, name: &str) -> Option<Key<T>> {
        let slot = self.keys.iter().position(|k| k.name == name)?;
        (self.keys[slot].kind == T::KIND).then_some(Key {
            slot: slot as u16,
            _type: PhantomData,
        })
    }

    /// The number of keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// True when the schema has no keys.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// What the schema records about key `slot`.
    #[must_use]
    pub fn info(&self, slot: u16) -> Option<&KeyInfo> {
        self.keys.get(usize::from(slot))
    }
}

/// A handle to one agent's blackboard in a [`Blackboards`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoardId {
    /// Slot index.
    pub index: u32,
    /// Generation of the slot when the handle was made.
    pub generation: u32,
}

/// A handle to one group of agents sharing group-scoped keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId {
    /// Slot index.
    pub index: u32,
    /// Generation of the slot when the handle was made.
    pub generation: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Slot {
    value: Value,
    changed_at: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Entry {
    generation: u32,
    live: bool,
    /// The group's slot index, for agents in a group.
    group: Option<u32>,
    /// The epoch at which this agent's view of group keys last changed wholesale (joined or
    /// left a group).
    regrouped_at: u64,
}

/// Every agent's and every group's blackboard values under one schema.
///
/// Agents and groups live in index-ordered slabs with generational handles. Each change bumps a
/// global change counter (the *epoch*) and stamps the slot, so an observer that remembers the
/// epoch it last looked at can tell whether a key changed since ([`Blackboards::changed_since`]).
/// Writing a value equal to the current one is not a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blackboards {
    schema: BlackboardSchema,
    agents: Vec<Entry>,
    agent_slots: Vec<Slot>,
    free_agents: Vec<u32>,
    groups: Vec<Entry>,
    group_slots: Vec<Slot>,
    free_groups: Vec<u32>,
    epoch: u64,
}

impl Blackboards {
    /// Blackboards for `schema`, with no agents or groups yet.
    #[must_use]
    pub fn new(schema: BlackboardSchema) -> Self {
        Blackboards {
            schema,
            agents: Vec::new(),
            agent_slots: Vec::new(),
            free_agents: Vec::new(),
            groups: Vec::new(),
            group_slots: Vec::new(),
            free_groups: Vec::new(),
            epoch: 0,
        }
    }

    /// The schema these boards follow.
    #[must_use]
    pub fn schema(&self) -> &BlackboardSchema {
        &self.schema
    }

    /// The change counter: it rises by one at every change of any value.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Add an agent's board, every key at its default. Reuses a removed agent's slot (lowest
    /// freed index first) before growing.
    pub fn add_agent(&mut self) -> BoardId {
        let n = self.schema.len();
        self.epoch += 1;
        let index = if let Some(index) = pop_lowest(&mut self.free_agents) {
            index
        } else {
            self.agents.push(Entry::default());
            self.agent_slots
                .resize(self.agents.len() * n, Slot::default());
            (self.agents.len() - 1) as u32
        };
        let start = index as usize * n;
        reset_slots(
            &self.schema,
            self.epoch,
            &mut self.agent_slots[start..start + n],
        );
        let entry = &mut self.agents[index as usize];
        entry.live = true;
        entry.group = None;
        entry.regrouped_at = self.epoch;
        BoardId {
            index,
            generation: entry.generation,
        }
    }

    /// Remove an agent's board. False when the handle is stale.
    pub fn remove_agent(&mut self, agent: BoardId) -> bool {
        if self.agent_entry(agent).is_none() {
            return false;
        }
        let e = &mut self.agents[agent.index as usize];
        e.live = false;
        e.group = None;
        e.generation = e.generation.wrapping_add(1);
        self.free_agents.push(agent.index);
        self.epoch += 1;
        true
    }

    /// True when `agent` names a live board.
    #[must_use]
    pub fn contains(&self, agent: BoardId) -> bool {
        self.agent_entry(agent).is_some()
    }

    /// The number of live agent boards.
    #[must_use]
    pub fn agent_count(&self) -> usize {
        self.agents.iter().filter(|e| e.live).count()
    }

    /// Add a group, every group-scoped key at its default.
    pub fn add_group(&mut self) -> GroupId {
        let n = self.schema.len();
        self.epoch += 1;
        let index = if let Some(index) = pop_lowest(&mut self.free_groups) {
            index
        } else {
            self.groups.push(Entry::default());
            self.group_slots
                .resize(self.groups.len() * n, Slot::default());
            (self.groups.len() - 1) as u32
        };
        let start = index as usize * n;
        reset_slots(
            &self.schema,
            self.epoch,
            &mut self.group_slots[start..start + n],
        );
        let entry = &mut self.groups[index as usize];
        entry.live = true;
        GroupId {
            index,
            generation: entry.generation,
        }
    }

    /// Remove a group. Its members leave it and read their private values again.
    /// False when the handle is stale.
    pub fn remove_group(&mut self, group: GroupId) -> bool {
        if self.group_entry(group).is_none() {
            return false;
        }
        self.epoch += 1;
        let epoch = self.epoch;
        for agent in &mut self.agents {
            if agent.live && agent.group == Some(group.index) {
                agent.group = None;
                agent.regrouped_at = epoch;
            }
        }
        let e = &mut self.groups[group.index as usize];
        e.live = false;
        e.generation = e.generation.wrapping_add(1);
        self.free_groups.push(group.index);
        true
    }

    /// Put `agent` in `group` (or in no group). Every group-scoped key of the agent counts as
    /// changed. False when a handle is stale.
    pub fn set_group(&mut self, agent: BoardId, group: Option<GroupId>) -> bool {
        if self.agent_entry(agent).is_none() {
            return false;
        }
        if let Some(g) = group
            && self.group_entry(g).is_none()
        {
            return false;
        }
        let index = group.map(|g| g.index);
        let e = &mut self.agents[agent.index as usize];
        if e.group != index {
            self.epoch += 1;
            e.group = index;
            e.regrouped_at = self.epoch;
        }
        true
    }

    /// The group `agent` belongs to.
    #[must_use]
    pub fn group_of(&self, agent: BoardId) -> Option<GroupId> {
        let entry = self.agent_entry(agent)?;
        let g = entry.group?;
        Some(GroupId {
            index: g,
            generation: self.groups[g as usize].generation,
        })
    }

    fn agent_entry(&self, agent: BoardId) -> Option<&Entry> {
        self.agents
            .get(agent.index as usize)
            .filter(|e| e.live && e.generation == agent.generation)
    }

    fn group_entry(&self, group: GroupId) -> Option<&Entry> {
        self.groups
            .get(group.index as usize)
            .filter(|e| e.live && e.generation == group.generation)
    }

    /// Where `agent` reads key `slot` from: (in the group table, flat index).
    fn locate(&self, agent: BoardId, slot: u16) -> Option<(bool, usize)> {
        let entry = self.agent_entry(agent)?;
        let info = self.schema.keys.get(usize::from(slot))?;
        let n = self.schema.len();
        match (info.scope, entry.group) {
            (Scope::Group, Some(g)) => Some((true, g as usize * n + usize::from(slot))),
            _ => Some((false, agent.index as usize * n + usize::from(slot))),
        }
    }

    fn slot_ref(&self, agent: BoardId, slot: u16) -> Option<&Slot> {
        let (group, at) = self.locate(agent, slot)?;
        if group {
            self.group_slots.get(at)
        } else {
            self.agent_slots.get(at)
        }
    }

    /// The value of key `slot` as `agent` sees it. `Value::None` when unset or when a handle is
    /// stale.
    #[must_use]
    pub fn value(&self, agent: BoardId, slot: u16) -> Value {
        self.slot_ref(agent, slot).map_or(Value::None, |s| s.value)
    }

    /// The typed value of `key` as `agent` sees it.
    #[must_use]
    pub fn get<T: BlackboardType>(&self, agent: BoardId, key: Key<T>) -> Option<T> {
        T::from_value(self.value(agent, key.slot))
    }

    /// True when `key` holds a value (for a flag: holds `true`).
    #[must_use]
    pub fn is_set<T: BlackboardType>(&self, agent: BoardId, key: Key<T>) -> bool {
        !matches!(
            self.value(agent, key.slot),
            Value::None | Value::Bool(false)
        )
    }

    /// Write `key` for `agent` (into the group's value for a group-scoped key when the agent is
    /// in a group). Returns true when the value changed.
    pub fn set<T: BlackboardType>(&mut self, agent: BoardId, key: Key<T>, value: T) -> bool {
        self.write(agent, key.slot, value.into_value())
    }

    /// Unset `key` for `agent`. Returns true when the value changed.
    pub fn clear<T: BlackboardType>(&mut self, agent: BoardId, key: Key<T>) -> bool {
        self.write(agent, key.slot, Value::None)
    }

    /// Write an untyped value. `Value::None` clears. Returns true when the value changed; false
    /// also when the handle is stale or the value's kind is not the key's.
    pub fn set_value(&mut self, agent: BoardId, slot: u16, value: Value) -> bool {
        self.write(agent, slot, value)
    }

    fn write(&mut self, agent: BoardId, slot: u16, value: Value) -> bool {
        let Some(info) = self.schema.keys.get(usize::from(slot)) else {
            return false;
        };
        if value.kind().is_some_and(|k| k != info.kind) {
            return false;
        }
        let Some((group, at)) = self.locate(agent, slot) else {
            return false;
        };
        let table = if group {
            &mut self.group_slots
        } else {
            &mut self.agent_slots
        };
        // locate checked the live entry and schema slot. Each live entry
        // has exactly schema.len() slots, including after reuse.
        let s = &mut table[at];
        if s.value == value {
            return false;
        }
        self.epoch += 1;
        s.value = value;
        s.changed_at = self.epoch;
        true
    }

    /// The typed group value of a group-scoped `key`, read without going through a member.
    #[must_use]
    pub fn get_shared<T: BlackboardType>(&self, group: GroupId, key: Key<T>) -> Option<T> {
        self.group_entry(group)?;
        let info = self.schema.keys.get(usize::from(key.slot))?;
        if info.scope != Scope::Group || info.kind != T::KIND {
            return None;
        }
        let at = group.index as usize * self.schema.len() + usize::from(key.slot);
        self.group_slots
            .get(at)
            .and_then(|s| T::from_value(s.value))
    }

    /// Write the group value of a group-scoped `key` without going through a member. Returns true
    /// when it changed. Writing an agent-scoped key this way is refused (false).
    pub fn set_shared<T: BlackboardType>(&mut self, group: GroupId, key: Key<T>, value: T) -> bool {
        if self.group_entry(group).is_none() {
            return false;
        }
        let Some(info) = self.schema.keys.get(usize::from(key.slot)) else {
            return false;
        };
        if info.scope != Scope::Group || info.kind != T::KIND {
            return false;
        }
        let at = group.index as usize * self.schema.len() + usize::from(key.slot);
        let value = value.into_value();
        let s = &mut self.group_slots[at];
        if s.value == value {
            return false;
        }
        self.epoch += 1;
        s.value = value;
        s.changed_at = self.epoch;
        true
    }

    /// True when key `slot`, as `agent` sees it, changed after `epoch` (including the agent
    /// joining or leaving a group, for group-scoped keys). True for a stale handle, so an
    /// observer re-checks rather than trusting a value it can no longer read.
    #[must_use]
    pub fn changed_since(&self, agent: BoardId, slot: u16, epoch: u64) -> bool {
        let Some(entry) = self.agent_entry(agent) else {
            return true;
        };
        let regrouped = self
            .schema
            .keys
            .get(usize::from(slot))
            .is_some_and(|k| k.scope == Scope::Group && entry.regrouped_at > epoch);
        regrouped
            || self
                .slot_ref(agent, slot)
                .is_none_or(|s| s.changed_at > epoch)
    }

    /// One [`DebugKind::Key`] line per key of `agent`'s board, in slot order: the slot as the id,
    /// active when the key is set, the numeric value (zero for other kinds), and a name like
    /// `target = entity 7 (group)` (`(group)` marks a value shared with the agent's group).
    /// Nothing for a stale handle.
    pub fn inspect(&self, agent: BoardId, out: &mut DebugSnapshot) {
        let Some(entry) = self.agent_entry(agent) else {
            return;
        };
        let grouped = entry.group.is_some();
        for (slot, info) in self.schema.keys.iter().enumerate() {
            let value = self.value(agent, slot as u16);
            let shared = if grouped && info.scope == Scope::Group {
                " (group)"
            } else {
                ""
            };
            out.push_fmt(
                0,
                DebugKind::Key,
                slot as u64,
                !matches!(value, Value::None | Value::Bool(false)),
                None,
                value.as_fixed().unwrap_or(Fixed::ZERO),
                format_args!("{} = {value}{shared}", info.name),
            );
        }
    }

    /// FNV-1a over every value, change stamp, handle generation and free list.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u64(self.epoch);
        d.write_len(self.schema.len());
        for table in [
            (&self.agents, &self.agent_slots, &self.free_agents),
            (&self.groups, &self.group_slots, &self.free_groups),
        ] {
            d.write_len(table.0.len());
            for e in table.0 {
                d.write_u32(e.generation);
                d.write_bool(e.live);
                d.write_u32(e.group.unwrap_or(u32::MAX));
                d.write_u64(e.regrouped_at);
            }
            for s in table.1 {
                s.value.write_digest(&mut d);
                d.write_u64(s.changed_at);
            }
            d.write_len(table.2.len());
            for &f in table.2 {
                d.write_u32(f);
            }
        }
        d.finish()
    }
}

/// Every slot back to its key's default, stamped as changed at `epoch`.
fn reset_slots(schema: &BlackboardSchema, epoch: u64, slots: &mut [Slot]) {
    for (slot, info) in slots.iter_mut().zip(&schema.keys) {
        *slot = Slot {
            value: info.default,
            changed_at: epoch,
        };
    }
}

/// Remove and return the lowest index in a free list.
fn pop_lowest(free: &mut Vec<u32>) -> Option<u32> {
    let (at, _) = free.iter().enumerate().min_by_key(|&(_, &v)| v)?;
    Some(free.swap_remove(at))
}

/// How a [`KeyCondition`] compares a key's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compare {
    /// The key holds a value (a flag: holds `true`).
    IsSet,
    /// The key holds no value (a flag: holds `false` or nothing).
    IsNotSet,
    /// The key holds exactly the operand.
    Equal,
    /// The key does not hold exactly the operand.
    NotEqual,
    /// Numerically below the operand (integers, fixed values, enumerations, flags).
    Less,
    /// Numerically at or below the operand.
    LessOrEqual,
    /// Numerically above the operand.
    Greater,
    /// Numerically at or above the operand.
    GreaterOrEqual,
}

/// A test of one blackboard key, which observers re-check only when the key changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCondition {
    /// The key's slot.
    pub slot: u16,
    /// The comparison.
    pub op: Compare,
    /// The operand for comparisons that take one.
    pub operand: Value,
}

impl KeyCondition {
    /// The key holds a value (a flag: holds `true`).
    #[must_use]
    pub fn is_set<T>(key: Key<T>) -> Self {
        KeyCondition {
            slot: key.slot,
            op: Compare::IsSet,
            operand: Value::None,
        }
    }

    /// The key holds no value (a flag: holds `false` or nothing).
    #[must_use]
    pub fn is_not_set<T>(key: Key<T>) -> Self {
        KeyCondition {
            slot: key.slot,
            op: Compare::IsNotSet,
            operand: Value::None,
        }
    }

    /// The key holds exactly `value`.
    #[must_use]
    pub fn equals<T: BlackboardType>(key: Key<T>, value: T) -> Self {
        Self::compare(key, Compare::Equal, value)
    }

    /// Compare the key against `value` with `op`.
    #[must_use]
    pub fn compare<T: BlackboardType>(key: Key<T>, op: Compare, value: T) -> Self {
        KeyCondition {
            slot: key.slot,
            op,
            operand: value.into_value(),
        }
    }

    /// Whether the condition holds for `agent` now.
    #[must_use]
    pub fn evaluate(&self, boards: &Blackboards, agent: BoardId) -> bool {
        compare(self.op, boards.value(agent, self.slot), self.operand)
    }
}

/// `value op operand`. Ordered comparisons need two numeric values of the same kind.
fn compare(op: Compare, value: Value, operand: Value) -> bool {
    let set = !matches!(value, Value::None | Value::Bool(false));
    // Converting an i64 to fixed point can saturate, losing the ordering
    // of adjacent values near either end of the range.
    let ordered = |f: fn(core::cmp::Ordering) -> bool| match (value, operand) {
        (Value::Int(a), Value::Int(b)) => f(a.cmp(&b)),
        (Value::Fixed(a), Value::Fixed(b)) => f(a.cmp(&b)),
        (Value::Enum(a), Value::Enum(b)) => f(a.cmp(&b)),
        (Value::Bool(a), Value::Bool(b)) => f(a.cmp(&b)),
        _ => false,
    };
    match op {
        Compare::IsSet => set,
        Compare::IsNotSet => !set,
        Compare::Equal => value == operand,
        Compare::NotEqual => value != operand,
        Compare::Less => ordered(core::cmp::Ordering::is_lt),
        Compare::LessOrEqual => ordered(core::cmp::Ordering::is_le),
        Compare::Greater => ordered(core::cmp::Ordering::is_gt),
        Compare::GreaterOrEqual => ordered(core::cmp::Ordering::is_ge),
    }
}

/// A comparison of two keys of the same agent (`a op b`), which observers re-check when either
/// key changes. [`Compare::IsSet`] and [`Compare::IsNotSet`] test `a` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyPairCondition {
    /// The left key's slot.
    pub a: u16,
    /// The comparison.
    pub op: Compare,
    /// The right key's slot.
    pub b: u16,
}

impl KeyPairCondition {
    /// `a op b` for two keys of one type.
    #[must_use]
    pub fn new<T: BlackboardType>(a: Key<T>, op: Compare, b: Key<T>) -> Self {
        KeyPairCondition {
            a: a.slot,
            op,
            b: b.slot,
        }
    }

    /// Whether the condition holds for `agent` now.
    #[must_use]
    pub fn evaluate(&self, boards: &Blackboards, agent: BoardId) -> bool {
        compare(
            self.op,
            boards.value(agent, self.a),
            boards.value(agent, self.b),
        )
    }
}

/// A condition a guard, a transition or a precondition tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Condition {
    /// A blackboard key test. Observers re-check it only when the key changes.
    Key(KeyCondition),
    /// A comparison of two blackboard keys. Observers re-check it when either changes.
    KeyPair(KeyPairCondition),
    /// A game condition, true when [`Conditions::condition`] answers true. Observers re-check it
    /// every tick.
    Game(ConditionId),
    /// A game condition, true when [`Conditions::condition`] answers false.
    NotGame(ConditionId),
}

impl Condition {
    /// Whether the condition holds now.
    pub fn evaluate<C: Conditions + ?Sized>(&self, game: &mut C, ctx: &mut Context<'_>) -> bool {
        match *self {
            Condition::Key(k) => k.evaluate(ctx.boards, ctx.agent),
            Condition::KeyPair(k) => k.evaluate(ctx.boards, ctx.agent),
            Condition::Game(id) => game.condition(id, ctx),
            Condition::NotGame(id) => !game.condition(id, ctx),
        }
    }

    /// True for conditions on blackboard keys (observed by key change rather than every tick).
    #[must_use]
    pub fn is_key_based(&self) -> bool {
        matches!(self, Condition::Key(_) | Condition::KeyPair(_))
    }

    /// Whether this condition may have changed since `epoch` for the deciding agent: a key
    /// condition only when its key changed, a game condition always.
    #[must_use]
    pub fn may_have_changed(&self, ctx: &Context<'_>, epoch: u64) -> bool {
        match self {
            Condition::Key(k) => ctx.boards.changed_since(ctx.agent, k.slot, epoch),
            Condition::KeyPair(k) => {
                ctx.boards.changed_since(ctx.agent, k.a, epoch)
                    || ctx.boards.changed_since(ctx.agent, k.b, epoch)
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_keys_are_shared_and_private_without_a_group() {
        let mut schema = BlackboardSchema::new();
        let target = schema.add::<EntityId>("target", Scope::Group).unwrap();
        let ammo = schema
            .add_with_default::<i64>("ammo", Scope::Agent, 30)
            .unwrap();
        let mut b = Blackboards::new(schema);
        let g = b.add_group();
        let a1 = b.add_agent();
        let a2 = b.add_agent();
        let loner = b.add_agent();
        assert!(b.set_group(a1, Some(g)));
        assert!(b.set_group(a2, Some(g)));
        assert_eq!(b.get(a1, ammo), Some(30));
        assert!(b.set(a1, target, EntityId(7)));
        assert_eq!(b.get(a2, target), Some(EntityId(7)));
        assert_eq!(b.get(loner, target), None);
        assert!(b.set(loner, target, EntityId(9)));
        assert_eq!(b.get(a1, target), Some(EntityId(7)));
        assert_eq!(b.get_shared(g, target), Some(EntityId(7)));
        // Setting the same value is not a change.
        let e = b.epoch();
        assert!(!b.set(a2, target, EntityId(7)));
        assert_eq!(b.epoch(), e);
        assert!(!b.changed_since(a1, target.slot(), e));
        assert!(b.set(a2, target, EntityId(8)));
        assert!(b.changed_since(a1, target.slot(), e));
        assert!(!b.changed_since(a1, ammo.slot(), e));
        // Leaving the group shows the private value and counts as a change.
        let e = b.epoch();
        assert!(b.set_group(a1, None));
        assert_eq!(b.get(a1, target), None);
        assert!(b.changed_since(a1, target.slot(), e));
    }

    #[test]
    fn removed_boards_are_stale_and_slots_are_reset() {
        let mut schema = BlackboardSchema::new();
        let hp = schema
            .add_with_default::<Fixed>("hp", Scope::Agent, Fixed::ONE)
            .unwrap();
        let mut b = Blackboards::new(schema);
        let a = b.add_agent();
        b.set(a, hp, Fixed::from_int(5));
        assert!(b.remove_agent(a));
        assert!(!b.contains(a));
        assert_eq!(b.get(a, hp), None);
        let again = b.add_agent();
        assert_eq!(again.index, a.index);
        assert_ne!(again.generation, a.generation);
        assert_eq!(b.get(again, hp), Some(Fixed::ONE));
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn key_conditions_compare_by_kind() {
        let mut schema = BlackboardSchema::new();
        let n = schema.add::<i64>("n", Scope::Agent).unwrap();
        let flag = schema.add::<bool>("flag", Scope::Agent).unwrap();
        let mut b = Blackboards::new(schema);
        let a = b.add_agent();
        assert!(KeyCondition::is_not_set(n).evaluate(&b, a));
        b.set(a, n, 3);
        assert!(KeyCondition::compare(n, Compare::Greater, 2).evaluate(&b, a));
        assert!(!KeyCondition::compare(n, Compare::Less, 3).evaluate(&b, a));
        assert!(KeyCondition::compare(n, Compare::LessOrEqual, 3).evaluate(&b, a));
        b.set(a, flag, false);
        assert!(!KeyCondition::is_set(flag).evaluate(&b, a));
        b.set(a, flag, true);
        assert!(KeyCondition::is_set(flag).evaluate(&b, a));
        assert!(
            !b.set_value(a, n.slot(), Value::Bool(true)),
            "kind mismatch is refused"
        );
        let m = {
            let mut s = BlackboardSchema::new();
            let x = s.add::<i64>("x", Scope::Agent).unwrap();
            let y = s.add::<i64>("y", Scope::Agent).unwrap();
            let mut b = Blackboards::new(s);
            let a = b.add_agent();
            b.set(a, x, 4);
            b.set(a, y, 5);
            let less = KeyPairCondition::new(x, Compare::Less, y).evaluate(&b, a);
            let equal = KeyPairCondition::new(x, Compare::Equal, y).evaluate(&b, a);
            (less, equal)
        };
        assert_eq!(m, (true, false));
    }

    /// Review m9: a blackboard can be shown in a debug snapshot, one line per key.
    #[test]
    fn inspect_lists_every_key_with_its_value() {
        let mut schema = BlackboardSchema::new();
        let hp = schema
            .add_with_default::<Fixed>("health", Scope::Agent, Fixed::from_int(80))
            .unwrap();
        let target = schema.add::<EntityId>("target", Scope::Group).unwrap();
        let spot = schema.add::<Vec3>("spot", Scope::Agent).unwrap();
        let mut b = Blackboards::new(schema);
        let g = b.add_group();
        let a = b.add_agent();
        b.set_group(a, Some(g));
        b.set(a, target, EntityId(7));
        let _ = (hp, spot);
        let mut out = crate::DebugSnapshot::new();
        b.inspect(a, &mut out);
        let text = out.to_string();
        assert_eq!(
            text,
            "* key 0 health = 80 = 80.000
* key 1 target = entity 7 (group)
  key 2 spot = unset
"
        );
    }

    #[test]
    fn foreign_slots_cannot_reach_the_next_group() {
        let mut schema = BlackboardSchema::new();
        let k = schema.add::<i64>("target", Scope::Group).unwrap();
        let mut boards = Blackboards::new(schema.clone());
        let next = schema.add::<i64>("far", Scope::Group).unwrap();
        let first = boards.add_group();
        let second = boards.add_group();
        assert!(boards.set_shared(second, k, 10));
        assert!(!boards.set_shared(first, next, 3));
        assert_eq!(boards.get_shared(first, next), None);
        assert_eq!(boards.get_shared(second, k), Some(10));
    }
    #[test]
    fn ordering_uses_the_entire_integer_range() {
        assert!(compare(
            Compare::Greater,
            Value::Int(i64::MAX),
            Value::Int(i64::MAX - 1)
        ));
        assert!(compare(
            Compare::Less,
            Value::Int(i64::MIN),
            Value::Int(i64::MIN + 1)
        ));
    }

    #[test]
    fn stale_agents_and_recycled_groups_cannot_observe_or_write_each_other() {
        let mut schema = BlackboardSchema::new();
        assert!(schema.is_empty());
        let target = schema.add::<bool>("target", Scope::Group).unwrap();
        let hidden = schema
            .add_with_default("hidden", Scope::Agent, true)
            .unwrap();
        assert_eq!(
            schema.add::<bool>("target", Scope::Agent),
            Err(AiError::TooManyKeys)
        );
        assert_eq!(schema.key::<bool>("target"), Some(target));
        assert_eq!(schema.key::<i64>("target"), None);
        assert_eq!(format!("{target:?}"), "Key(0)");
        assert_eq!(Clone::clone(&target), target);
        let mut b = Blackboards::new(schema);
        let a = b.add_agent();
        let other = b.add_agent();
        let g = b.add_group();
        assert_eq!(b.get_shared(g, hidden), None);
        assert!(!b.set_shared(g, hidden, false));
        assert!(b.set_group(a, Some(g)));
        assert_eq!(b.group_of(a), Some(g));
        let epoch = b.epoch();
        assert!(b.set_group(a, Some(g)));
        assert_eq!(epoch, b.epoch());
        assert!(b.set_shared(g, target, true));
        assert!(!b.set_shared(g, target, true));
        assert!(b.is_set(a, target));
        assert!(!b.set_value(a, u16::MAX, Value::None));
        let before = b.digest();
        assert!(b.remove_group(g));
        assert_ne!(before, b.digest());
        assert_eq!(b.group_of(a), None);
        assert!(!b.remove_group(g));
        assert!(!b.is_set(a, target));
        let g2 = b.add_group();
        assert_ne!(g, g2);
        assert!(!b.set_group(a, Some(g)));
        assert!(!b.set_shared(g, target, true));
        assert!(b.remove_agent(a));
        assert!(!b.remove_agent(a));
        assert!(!b.set(a, hidden, false));
        assert!(!b.set_group(a, Some(g2)));
        assert!(b.changed_since(a, target.slot, b.epoch()));
        let mut snapshot = DebugSnapshot::new();
        b.inspect(a, &mut snapshot);
        assert!(snapshot.is_empty());
        assert_eq!(b.agent_count(), 1);
        assert!(b.is_set(other, hidden));
    }

    #[test]
    fn value_tags_and_numeric_conversions_remain_distinct() {
        let mut hashes = std::collections::BTreeSet::new();
        for (v, k) in [
            (Value::Bool(true), ValueKind::Bool),
            (Value::Int(1), ValueKind::Int),
            (Value::Fixed(Fixed::ONE), ValueKind::Fixed),
            (Value::Vec2(Vec2::ZERO), ValueKind::Vec2),
            (Value::Vec3(Vec3::ZERO), ValueKind::Vec3),
            (Value::Angle(Angle::ZERO), ValueKind::Angle),
            (Value::Enum(1), ValueKind::Enum),
        ] {
            assert_eq!(v.kind(), Some(k));
            let mut d = Digest::new();
            v.write_digest(&mut d);
            assert!(hashes.insert(d.finish()));
            assert_ne!(v.to_string(), "");
        }
        assert_eq!(Value::Int(-2).as_fixed(), Some(-Fixed::TWO));
        assert_eq!(Value::Bool(true).as_fixed(), Some(Fixed::ONE));
        assert_eq!(Value::Bool(false).as_fixed(), Some(Fixed::ZERO));
        assert_eq!(Value::Enum(2).as_fixed(), Some(Fixed::TWO));
        assert!(compare(
            Compare::GreaterOrEqual,
            Value::Enum(3),
            Value::Enum(3)
        ));
        assert!(compare(
            Compare::Greater,
            Value::Fixed(Fixed::ONE),
            Value::Fixed(Fixed::ZERO)
        ));
        assert!(compare(
            Compare::Less,
            Value::Bool(false),
            Value::Bool(true)
        ));
        assert!(!compare(Compare::Greater, Value::Int(9), Value::Enum(3)));
        assert!(compare(Compare::NotEqual, Value::Int(3), Value::Enum(3)));
    }
}
