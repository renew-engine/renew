//! Parenting, enabled state, names, tags and layers.
//!
//! [`Parent`] and [`Children`] are two views of one relation and are kept in
//! step by the world: change the hierarchy with [`World::set_parent`],
//! [`World::remove_parent`] and [`World::spawn_child`], never by inserting
//! either component by hand.

use core::fmt;
use std::collections::VecDeque;

use renew_ecs::Entity;

use crate::codec::{DecodeError, Encode, Reader, Writer, fnv1a_str};
use crate::column::AnyColumn;
use crate::transform::LocalTransform;
use crate::world::{DISABLED_INHERITED, DISABLED_SELF, World};

/// The entity this one is attached to.
///
/// Read it freely; it is never handed out for writing. Inserting one (in a
/// spawn bundle, with `insert`, or through a command) attaches the entity as
/// [`World::set_parent`] does, and removing it detaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parent(pub(crate) Entity);

crate::component!(impl Parent(0) as "renew.parent");

impl Parent {
    /// A link to `parent`, for a spawn bundle or an insert.
    #[must_use]
    pub const fn new(parent: Entity) -> Self {
        Self(parent)
    }

    /// The entity this one is attached to.
    #[must_use]
    pub const fn get(self) -> Entity {
        self.0
    }
}

/// The entities attached to this one, in the order they were attached.
/// Maintained by the world; never handed out for writing.
///
/// A double-ended list, so the oldest or the newest child leaves in constant
/// time — the two orders children usually die in. One from the middle costs
/// a shift of the shorter side.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Children(pub(crate) VecDeque<Entity>);

/// `clone_from` reuses the list's buffer, so a rollback copies child lists
/// without allocating.
impl Clone for Children {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

impl Encode for Children {
    fn encode(&self, out: &mut Writer) {
        out.len_prefix(self.0.len());
        for child in &self.0 {
            child.encode(out);
        }
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self(Vec::<Entity>::decode(input)?.into()))
    }

    fn map_entities(&mut self, map: &crate::codec::EntityMap) {
        for child in &mut self.0 {
            child.map_entities(map);
        }
    }
}

impl crate::codec::Component for Children {
    const NAME: &'static str = "renew.children";
}

impl Children {
    /// The children, in attachment order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Entity> + ExactSizeIterator + '_ {
        self.0.iter().copied()
    }

    /// The child at position `index`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<Entity> {
        self.0.get(index).copied()
    }

    /// How many children there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A human-readable name, for lookup and for paths. Not required to be unique.
#[derive(Debug, PartialEq, Eq)]
pub struct Name(pub String);

/// `clone_from` reuses the string's buffer.
impl Clone for Name {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

crate::component!(impl Name(0) as "renew.name");

impl Name {
    /// A name from anything string-like.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A tag: a name reduced to a 64-bit hash, so comparing one is comparing an
/// integer. `const ENEMY: TagId = TagId::new("enemy");`
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TagId(pub u64);

impl TagId {
    /// The tag for a name (FNV-1a of its bytes).
    #[must_use]
    pub const fn new(name: &str) -> Self {
        Self(fnv1a_str(name))
    }
}

impl Encode for TagId {
    fn encode(&self, out: &mut Writer) {
        out.u64(self.0);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self(input.u64()?))
    }
}

/// The set of tags an entity carries, kept sorted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tags(Vec<TagId>);

/// `clone_from` reuses the list's buffer.
impl Clone for Tags {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

impl Encode for Tags {
    fn encode(&self, out: &mut Writer) {
        self.0.encode(out);
    }

    /// Lookups are binary searches, so a stored set that is not strictly
    /// ascending is refused rather than loaded into a set that cannot find
    /// its own members.
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let tags = Vec::<TagId>::decode(input)?;
        if tags.windows(2).any(|pair| pair.first() >= pair.get(1)) {
            return Err(DecodeError::Invalid("tags that are not in ascending order"));
        }
        Ok(Self(tags))
    }
}

impl crate::codec::Component for Tags {
    const NAME: &'static str = "renew.tags";
}

impl Tags {
    /// No tags.
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// A set holding one tag.
    #[must_use]
    pub fn one(tag: TagId) -> Self {
        Self(vec![tag])
    }

    /// The set with `tag` added.
    #[must_use]
    pub fn with(mut self, tag: TagId) -> Self {
        self.insert(tag);
        self
    }

    /// Add a tag. Returns whether it was new.
    pub fn insert(&mut self, tag: TagId) -> bool {
        match self.0.binary_search(&tag) {
            Ok(_) => false,
            Err(at) => {
                self.0.insert(at, tag);
                true
            }
        }
    }

    /// Remove a tag. Returns whether it was there.
    pub fn remove(&mut self, tag: TagId) -> bool {
        match self.0.binary_search(&tag) {
            Ok(at) => {
                self.0.remove(at);
                true
            }
            Err(_) => false,
        }
    }

    /// Whether the set holds `tag`.
    #[must_use]
    pub fn has(&self, tag: TagId) -> bool {
        self.0.binary_search(&tag).is_ok()
    }

    /// The tags, ascending.
    #[must_use]
    pub fn as_slice(&self) -> &[TagId] {
        &self.0
    }
}

/// A 32-bit layer mask: which of 32 game-defined groups an entity belongs to.
/// Queries narrow by it with `in_layers(mask)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layers(pub u32);

crate::component!(impl Layers(0) as "renew.layers");

impl Layers {
    /// Every layer.
    pub const ALL: Self = Self(u32::MAX);
    /// No layer.
    pub const NONE: Self = Self(0);

    /// The mask with only layer `index` (0–31) set; empty for a larger index.
    #[must_use]
    pub const fn layer(index: u32) -> Self {
        if index < 32 {
            Self(1 << index)
        } else {
            Self(0)
        }
    }

    /// Whether the two masks share a layer.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

/// Why the hierarchy refused a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HierarchyError {
    /// The child or the parent is not alive.
    NotAlive,
    /// The parent is the child itself or one of its descendants.
    WouldLoop,
}

impl fmt::Display for HierarchyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAlive => f.write_str("the child or the parent is not alive"),
            Self::WouldLoop => f.write_str("the parent is the child or one of its descendants"),
        }
    }
}

impl std::error::Error for HierarchyError {}

impl World {
    /// Attach `child` under `parent`, as its last child, detaching it from
    /// any previous parent. The child's local transform is kept, so it moves
    /// with its new parent; see [`World::set_parent_keep_global`] for the
    /// other choice.
    ///
    /// # Errors
    ///
    /// [`HierarchyError`] when either entity is dead, or when the attachment
    /// would make an entity its own ancestor. The hierarchy is unchanged.
    pub fn set_parent(&mut self, child: Entity, parent: Entity) -> Result<(), HierarchyError> {
        self.transact(|world| world.set_parent_now(child, parent))
    }

    fn set_parent_now(&mut self, child: Entity, parent: Entity) -> Result<(), HierarchyError> {
        if !self.entities.is_alive(child) || !self.entities.is_alive(parent) {
            return Err(HierarchyError::NotAlive);
        }
        if child == parent || self.is_ancestor(child, parent) {
            return Err(HierarchyError::WouldLoop);
        }
        if self.parent(child) == Some(parent) {
            return Ok(());
        }
        self.detach(child);
        self.insert_raw(child, Parent(parent));
        let tick = self.change_tick;
        let appended = self.column_mut::<Children>().is_some_and(|column| {
            column.touch(parent.index(), tick);
            match column.get_exclusive(parent.index()) {
                Some(children) => {
                    children.0.push_back(child);
                    true
                }
                None => false,
            }
        });
        if !appended {
            self.insert_raw(parent, Children(VecDeque::from([child])));
        }
        self.update_enabled(child, None, true);
        Ok(())
    }

    /// Detach an entity from its parent, making it a root. Its local
    /// transform is kept and now reads as a world placement.
    pub fn remove_parent(&mut self, child: Entity) {
        self.transact(|world| {
            if world.parent(child).is_none() {
                return;
            }
            world.detach(child);
            // Nothing else records that this node's world placement is stale.
            let locals = world.any_column::<LocalTransform>();
            let _ = locals.map(|column| column.touch(child.index(), world.change_tick));
            world.update_enabled(child, None, true);
        });
    }

    /// Remove the parent link in both directions.
    pub(crate) fn detach(&mut self, child: Entity) {
        if let Some(Parent(parent)) = self.remove_raw::<Parent>(child) {
            self.unlist(parent, child);
        }
    }

    /// Take `child` out of `parent`'s child list, and drop the list when it
    /// empties. One entry is removed by position: free at either end of the
    /// list, a shift of the shorter side from the middle.
    pub(crate) fn unlist(&mut self, parent: Entity, child: Entity) {
        // The slot of a dead parent may belong to someone else by now.
        if !self.entities.is_alive(parent) {
            return;
        }
        let tick = self.change_tick;
        let now_empty = self.column_mut::<Children>().is_some_and(|column| {
            column.touch(parent.index(), tick);
            column
                .get_exclusive(parent.index())
                .is_some_and(|children| {
                    let list = &mut children.0;
                    // The newest and the oldest child are the commonest to
                    // go, and both leave without moving anyone.
                    if list.back() == Some(&child) {
                        list.pop_back();
                    } else if let Some(at) = list.iter().position(|each| *each == child) {
                        list.remove(at);
                    }
                    list.is_empty()
                })
        });
        if now_empty {
            let _ = self.remove_raw::<Children>(parent);
        }
    }

    /// The entity this one is attached to.
    #[must_use]
    pub fn parent(&self, entity: Entity) -> Option<Entity> {
        self.get_copied::<Parent>(entity).map(|parent| parent.0)
    }

    /// A copy of an entity's child list, in attachment order.
    #[must_use]
    pub fn children(&self, entity: Entity) -> Vec<Entity> {
        self.get::<Children>(entity)
            .map(|children| children.iter().collect())
            .unwrap_or_default()
    }

    /// How many children an entity has.
    #[must_use]
    pub fn child_count(&self, entity: Entity) -> usize {
        self.get::<Children>(entity)
            .map_or(0, |children| children.len())
    }

    /// Move a child to position `index` among its siblings (clamped to the
    /// end). Sibling order is the order children are visited in.
    pub fn set_sibling_index(&mut self, child: Entity, index: usize) {
        let Some(parent) = self.parent(child) else {
            return;
        };
        let tick = self.change_tick;
        let _ = self.column_mut::<Children>().map(|column| {
            column.touch(parent.index(), tick);
            let _ = column.get_exclusive(parent.index()).map(|children| {
                children.0.retain(|each| *each != child);
                let at = index.min(children.0.len());
                children.0.insert(at, child);
            });
        });
    }

    /// Append every descendant of `entity` to `out`, breadth first: each
    /// entity after its parent, siblings in attachment order. `entity` itself
    /// is not appended. Nothing is appended for a handle that is not alive.
    pub fn descendants(&self, entity: Entity, out: &mut Vec<Entity>) {
        if !self.entities.is_alive(entity) {
            return;
        }
        let column = self.column::<Children>();
        let values = column.and_then(crate::column::Column::values);
        // Only ever asked about entities known to be alive, so the slot it
        // looks at is that entity's own.
        let children_of = |parent: Entity| {
            column
                .zip(values.as_ref())
                .and_then(|(column, values)| values.get(column.position(parent.index())? as usize))
                .into_iter()
                .flat_map(Children::iter)
                .filter(|child| self.entities.is_alive(*child))
        };
        let start = out.len();
        // A tree cannot hold more nodes than there are entities; the bound
        // makes the walk terminate even over a hierarchy that is not one.
        let limit = start.saturating_add(self.entities.len());
        out.extend(children_of(entity));
        let mut cursor = start;
        while let Some(next) = out.get(cursor).copied() {
            if out.len() > limit {
                break;
            }
            out.extend(children_of(next));
            cursor += 1;
        }
        let looped = out.len() > limit;
        out.truncate(limit);
        debug_assert!(!looped, "the hierarchy contains a loop");
    }

    /// The top of the tree an entity is in — itself when it has no parent.
    #[must_use]
    pub fn root(&self, entity: Entity) -> Entity {
        let mut cursor = entity;
        for _ in 0..self.entities.len() {
            match self.parent(cursor) {
                Some(parent) => cursor = parent,
                None => break,
            }
        }
        cursor
    }

    /// Whether `ancestor` is somewhere above `entity` in its tree.
    #[must_use]
    pub fn is_ancestor(&self, ancestor: Entity, entity: Entity) -> bool {
        let mut cursor = entity;
        for _ in 0..self.entities.len() {
            match self.parent(cursor) {
                Some(parent) if parent == ancestor => return true,
                Some(parent) => cursor = parent,
                None => return false,
            }
        }
        false
    }

    /// Append the chain of parents above `entity` to `out`, nearest first.
    pub fn ancestors(&self, entity: Entity, out: &mut Vec<Entity>) {
        let mut cursor = entity;
        for _ in 0..self.entities.len() {
            match self.parent(cursor) {
                Some(parent) => {
                    out.push(parent);
                    cursor = parent;
                }
                None => break,
            }
        }
    }

    /// The nearest entity at or above `entity` that carries a `T`: the way a
    /// part finds the thing it belongs to.
    #[must_use]
    pub fn find_in_ancestors<T: 'static>(&self, entity: Entity) -> Option<Entity> {
        let mut cursor = entity;
        for _ in 0..=self.entities.len() {
            if self.has::<T>(cursor) {
                return Some(cursor);
            }
            cursor = self.parent(cursor)?;
        }
        None
    }

    /// The first entity at or below `entity` that carries a `T`, searching
    /// breadth first in child order: the way a whole finds one of its parts.
    #[must_use]
    pub fn find_in_descendants<T: 'static>(&self, entity: Entity) -> Option<Entity> {
        if self.has::<T>(entity) {
            return Some(entity);
        }
        let mut below = Vec::new();
        self.descendants(entity, &mut below);
        below.into_iter().find(|each| self.has::<T>(*each))
    }

    // ── Enabled state ───────────────────────────────────────────────────

    fn flags_of(&self, entity: Entity) -> u8 {
        self.flags
            .get(entity.index() as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Enable or disable an entity. A disabled entity and everything below it
    /// are skipped by queries (unless they ask with `include_disabled`); the
    /// entities and their components stay exactly as they are.
    pub fn set_enabled(&mut self, entity: Entity, enabled: bool) {
        self.transact(|world| {
            if world.entities.is_alive(entity) {
                world.update_enabled(entity, Some(enabled), true);
            }
        });
    }

    /// Whether an entity is alive, enabled, and under no disabled ancestor.
    #[must_use]
    pub fn is_enabled(&self, entity: Entity) -> bool {
        self.entities.is_alive(entity) && self.flags_of(entity) == 0
    }

    /// Whether an entity is alive and not disabled itself, whatever its
    /// ancestors are.
    #[must_use]
    pub fn is_self_enabled(&self, entity: Entity) -> bool {
        self.entities.is_alive(entity) && self.flags_of(entity) & DISABLED_SELF == 0
    }

    /// Recompute "an ancestor is disabled" for an entity and its subtree
    /// without telling anyone: for rebuilding the derived bits of state that
    /// was loaded, where nothing has changed from the game's point of view.
    pub(crate) fn rederive_inherited(&mut self, entity: Entity) {
        self.update_enabled(entity, None, false);
    }

    /// Optionally set an entity's own enabled flag, then recompute the
    /// inherited flag down its subtree and — when `notify` — tell the enabled
    /// observers about every entity whose effective state flipped, parents
    /// before children.
    fn update_enabled(&mut self, entity: Entity, set_self: Option<bool>, notify: bool) {
        let mut nodes = core::mem::take(&mut self.scratch);
        nodes.clear();
        nodes.push(entity);
        self.descendants(entity, &mut nodes);
        // Only worth remembering the "before" when somebody is listening.
        let mut flipped: Vec<(Entity, bool)> = Vec::new();
        if notify && self.has_enabled_observers() {
            flipped.extend(nodes.iter().map(|node| (*node, self.flags_of(*node) == 0)));
        }
        if let (Some(enabled), Some(flags)) =
            (set_self, self.flags.get_mut(entity.index() as usize))
        {
            if enabled {
                *flags &= !DISABLED_SELF;
            } else {
                *flags |= DISABLED_SELF;
            }
        }
        // Breadth-first order: a node's parent is settled before the node.
        for &node in &nodes {
            let inherited = self
                .parent(node)
                .is_some_and(|parent| self.flags_of(parent) != 0);
            let flags = self.flags.get_mut(node.index() as usize);
            let _ = flags.map(|flags| {
                if inherited {
                    *flags |= DISABLED_INHERITED;
                } else {
                    *flags &= !DISABLED_INHERITED;
                }
            });
        }
        nodes.clear();
        self.scratch = nodes;
        flipped.retain(|(node, before)| (self.flags_of(*node) == 0) != *before);
        for (node, before) in flipped {
            self.notify_enabled(node, !before);
        }
    }

    // ── Lookup ──────────────────────────────────────────────────────────

    /// The entity with this [`Name`]; the lowest index when several share it.
    /// Disabled entities are found too.
    #[must_use]
    pub fn find_by_name(&self, name: &str) -> Option<Entity> {
        self.query::<(Entity, &Name)>()
            .include_disabled()
            .iter()
            .find(|(_, candidate)| candidate.0 == name)
            .map(|(entity, _)| entity)
    }

    /// The first child of `parent` with this name.
    #[must_use]
    pub fn find_child(&self, parent: Entity, name: &str) -> Option<Entity> {
        let children = self.get::<Children>(parent)?;
        children.iter().find(|child| {
            self.get::<Name>(*child)
                .is_some_and(|candidate| candidate.0 == name)
        })
    }

    /// The entity at a `/`-separated path of names starting from a root:
    /// `"Rig/Arm/Hand"`. The first segment names an entity with no parent.
    #[must_use]
    pub fn find_by_path(&self, path: &str) -> Option<Entity> {
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        let root = self
            .query::<(Entity, &Name)>()
            .without::<Parent>()
            .include_disabled()
            .iter()
            .find(|(_, candidate)| candidate.0 == first)
            .map(|(entity, _)| entity)?;
        self.find_from(root, rest)
    }

    /// The entity reached from `start` by a relative path: child names
    /// separated by `/`, with `..` for the parent and empty segments ignored.
    #[must_use]
    pub fn find_from(&self, start: Entity, path: &str) -> Option<Entity> {
        if !self.entities.is_alive(start) {
            return None;
        }
        let mut cursor = start;
        for segment in path.split('/') {
            cursor = match segment {
                "" | "." => cursor,
                ".." => self.parent(cursor)?,
                name => self.find_child(cursor, name)?,
            };
        }
        Some(cursor)
    }

    /// The path of names from an entity's root down to it. An entity without
    /// a [`Name`] contributes its handle (`e12v0`).
    #[must_use]
    pub fn path_of(&self, entity: Entity) -> String {
        let mut segments = Vec::new();
        let mut cursor = Some(entity);
        for _ in 0..=self.entities.len() {
            let Some(node) = cursor else { break };
            if !self.entities.is_alive(node) {
                break;
            }
            segments.push(
                self.get::<Name>(node)
                    .map_or_else(|| node.to_string(), |name| name.0.clone()),
            );
            cursor = self.parent(node);
        }
        segments.reverse();
        segments.join("/")
    }

    /// Append every entity carrying `tag` to `out`, in index order. Disabled
    /// entities are skipped, as in any query.
    pub fn find_tagged(&self, tag: TagId, out: &mut Vec<Entity>) {
        for (entity, tags) in self.query::<(Entity, &Tags)>().iter() {
            if tags.has(tag) {
                out.push(entity);
            }
        }
    }

    /// Whether an entity carries `tag`.
    #[must_use]
    pub fn has_tag(&self, entity: Entity, tag: TagId) -> bool {
        self.get::<Tags>(entity).is_some_and(|tags| tags.has(tag))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::component! { struct Marker; }

    /// Two entities that name each other as parent and child: a loop the
    /// public calls refuse to build, forged here to see the walks end.
    fn looped() -> (World, Entity, Entity, Entity) {
        let mut world = World::new();
        let a = world.spawn_empty();
        let b = world.spawn_empty();
        let outside = world.spawn_empty();
        world.insert_raw(a, Parent(b));
        world.insert_raw(b, Parent(a));
        world.insert_raw(a, Children(VecDeque::from([b])));
        world.insert_raw(b, Children(VecDeque::from([a])));
        (world, a, b, outside)
    }

    #[test]
    fn walks_up_a_loop_end_without_finding_anything() {
        let (world, a, _, outside) = looped();
        assert!(!world.is_ancestor(outside, a));
        assert_eq!(world.find_in_ancestors::<Marker>(a), None);
        let mut up = Vec::new();
        world.ancestors(a, &mut up);
        assert_eq!(
            up.len(),
            world.entity_count(),
            "bounded by the entity count"
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "the hierarchy contains a loop")]
    fn walking_down_a_loop_is_a_contract_violation() {
        let (world, a, ..) = looped();
        world.descendants(a, &mut Vec::new());
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn walking_down_a_loop_is_cut_at_the_number_of_entities() {
        let (world, a, ..) = looped();
        let mut down = Vec::new();
        world.descendants(a, &mut down);
        assert_eq!(down.len(), world.entity_count());
    }

    #[test]
    fn leaving_a_list_one_is_not_in_changes_nothing() {
        let mut world = World::new();
        let parent = world.spawn_empty();
        let kid = world.spawn_child(parent, ());
        let stranger = world.spawn_empty();
        world.unlist(parent, stranger);
        assert_eq!(world.children(parent), vec![kid]);
    }

    #[test]
    fn a_dead_parent_is_left_alone_even_when_its_slot_is_reused() {
        let mut world = World::new();
        let parent = world.spawn_empty();
        world.despawn(parent);
        let reuse = world.spawn_empty();
        let kid = world.spawn_child(reuse, ());
        world.unlist(parent, kid);
        assert_eq!(world.children(reuse), vec![kid]);
    }
}
