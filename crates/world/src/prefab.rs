//! Prefabs: an entity tree as data.
//!
//! A [`Prefab`] is a list of nodes, each with an optional parent node and a
//! set of described components stored as bytes under their stable names. It
//! can be built in code, captured from a live subtree, written to bytes and
//! read back, and instantiated any number of times — each time producing
//! fresh entities, with every entity handle stored inside a component
//! pointing at the new copies.

use core::any::Any;
use core::fmt;
use std::collections::BTreeSet;

use renew_ecs::Entity;

use crate::codec::{Component, DecodeError, EntityMap, Reader, Writer, reserve_for};
use crate::hierarchy::{Children, Parent};
use crate::transform::GlobalTransform;
use crate::world::World;

const MAGIC: &[u8; 4] = b"RNPF";
const VERSION: u32 = 1;
/// The generation that marks a handle as "node N of this prefab".
const PLACEHOLDER: u32 = u32::MAX;
/// "No parent", in the stored form.
const NO_PARENT: u32 = u32::MAX;

/// A node of a prefab: its position in the node list. Node 0 is the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    parent: Option<u32>,
    enabled: bool,
    /// `(stable name, encoding revision followed by the encoded value)`, in
    /// insertion order.
    components: Vec<(String, Vec<u8>)>,
}

/// An entity tree as data. See the module docs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefab {
    nodes: Vec<Node>,
}

/// Why a prefab could not be instantiated. Nothing was spawned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrefabError {
    /// The prefab has no nodes.
    Empty,
    /// A node carries a component this world has not registered.
    UnknownComponent(String),
    /// A stored component value could not be decoded.
    Invalid {
        /// The component's stable name.
        component: String,
        /// What was wrong with its bytes.
        error: DecodeError,
    },
}

impl fmt::Display for PrefabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the prefab has no nodes"),
            Self::UnknownComponent(name) => {
                write!(
                    f,
                    "the prefab uses `{name}`, which this world has not registered"
                )
            }
            Self::Invalid { component, error } => {
                write!(f, "prefab component `{component}`: {error}")
            }
        }
    }
}

impl std::error::Error for PrefabError {}

/// Per-instance changes to a prefab: components to set or leave out on
/// particular nodes.
///
/// The calls are applied in the order they were made, so when a `set` and a
/// `remove` name the same component of the same node, the later one decides —
/// whether the overrides are used for one instance or baked into a prefab.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// `(node, stable name, new value or None to leave the component off)`.
    changes: Vec<(u32, String, Option<Vec<u8>>)>,
}

impl Overrides {
    /// No changes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Give `node` this component value instead of (or in addition to) what
    /// the prefab stores.
    #[must_use]
    pub fn set<T: Component>(mut self, node: NodeId, value: &T) -> Self {
        let mut out = Writer::new();
        out.u32(T::REVISION);
        value.encode(&mut out);
        self.changes
            .push((node.0, T::NAME.to_owned(), Some(out.into_bytes())));
        self
    }

    /// Leave this component off `node`.
    #[must_use]
    pub fn remove<T: Component>(mut self, node: NodeId) -> Self {
        self.changes.push((node.0, T::NAME.to_owned(), None));
        self
    }

    /// The components node `index` ends up with: what it stores, with every
    /// change for that node applied in order. A replaced component keeps its
    /// place; a new one goes last.
    fn resolve<'a>(&'a self, index: usize, node: &'a Node) -> Vec<(&'a str, &'a [u8])> {
        let mut list: Vec<(&str, &[u8])> = node
            .components
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        for (at, name, value) in &self.changes {
            if *at as usize != index {
                continue;
            }
            let found = list
                .iter()
                .position(|(existing, _)| *existing == name.as_str());
            match (value, found) {
                (Some(bytes), Some(found)) => {
                    let _ = list.get_mut(found).map(|entry| entry.1 = bytes);
                }
                (Some(bytes), None) => list.push((name, bytes)),
                (None, Some(found)) => {
                    list.remove(found);
                }
                (None, None) => {}
            }
        }
        list
    }
}

impl Prefab {
    /// A prefab with no nodes.
    #[must_use]
    pub const fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// How many nodes the prefab has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the prefab has no nodes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Add a node under `parent` (or as a root). The first node added is the
    /// root [`World::instantiate`] returns. A parent that is not an existing
    /// node is treated as no parent.
    pub fn add_node(&mut self, parent: Option<NodeId>) -> NodeId {
        let id = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        self.nodes.push(Node {
            parent: parent.map(|parent| parent.0).filter(|parent| *parent < id),
            enabled: true,
            components: Vec::new(),
        });
        NodeId(id)
    }

    /// Give a node a component, replacing one of the same type.
    pub fn insert<T: Component>(&mut self, node: NodeId, value: &T) {
        let Some(node) = self.nodes.get_mut(node.0 as usize) else {
            return;
        };
        let mut out = Writer::new();
        out.u32(T::REVISION);
        value.encode(&mut out);
        let bytes = out.into_bytes();
        match node.components.iter_mut().find(|(name, _)| name == T::NAME) {
            Some(existing) => existing.1 = bytes,
            None => node.components.push((T::NAME.to_owned(), bytes)),
        }
    }

    /// Bake per-instance changes into the prefab itself: the way to derive a
    /// variant — the same tree with a few components different — from a base.
    /// Instantiating the result gives what instantiating the original with
    /// the same overrides would.
    pub fn apply(&mut self, overrides: &Overrides) {
        for (index, node) in self.nodes.iter_mut().enumerate() {
            let resolved: Vec<(String, Vec<u8>)> = overrides
                .resolve(index, node)
                .into_iter()
                .map(|(name, bytes)| (name.to_owned(), bytes.to_vec()))
                .collect();
            node.components = resolved;
        }
    }

    /// Whether instances of a node start enabled.
    pub fn set_enabled(&mut self, node: NodeId, enabled: bool) {
        if let Some(node) = self.nodes.get_mut(node.0 as usize) {
            node.enabled = enabled;
        }
    }

    /// The handle to store inside a component to mean "node `node` of this
    /// prefab". Instantiating rewrites it to the entity that node became.
    #[must_use]
    pub const fn node_entity(node: NodeId) -> Entity {
        Entity::from_parts(node.0, PLACEHOLDER)
    }

    /// Capture a live entity and everything below it. Described components
    /// are copied; handles between captured entities become node handles,
    /// handles to anything else are kept as they are. The world transform is
    /// not captured — it is derived.
    #[must_use]
    pub fn from_entity(world: &World, root: Entity) -> Self {
        let mut prefab = Self::new();
        if !world.is_alive(root) {
            return prefab;
        }
        let mut entities = vec![root];
        world.descendants(root, &mut entities);
        let map = EntityMap::from_pairs(
            entities
                .iter()
                .enumerate()
                .map(|(index, entity)| {
                    let node = NodeId(u32::try_from(index).unwrap_or(u32::MAX));
                    (*entity, Self::node_entity(node))
                })
                .collect(),
        );
        let skipped = [
            world.id_of::<Parent>(),
            world.id_of::<Children>(),
            world.id_of::<GlobalTransform>(),
        ];
        for (index, entity) in entities.iter().enumerate() {
            let parent = if index == 0 {
                None
            } else {
                world.parent(*entity)
            };
            let mut node = Node {
                parent: parent
                    .map(|parent| map.get(parent))
                    .filter(|parent| parent.generation() == PLACEHOLDER)
                    .map(Entity::index),
                enabled: world.is_self_enabled(*entity),
                components: Vec::new(),
            };
            for (id, column) in world.columns.iter().enumerate() {
                let Some(name) = column.name() else { continue };
                if skipped.contains(&u32::try_from(id).ok()) {
                    continue;
                }
                let mut out = Writer::new();
                if column.encode_value(entity.index(), &map, &mut out) {
                    node.components.push((name.to_owned(), out.into_bytes()));
                }
            }
            prefab.nodes.push(node);
        }
        prefab
    }

    /// The prefab as bytes, for a file or a network message.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Writer::new();
        out.raw(MAGIC);
        out.u32(VERSION);
        out.len_prefix(self.nodes.len());
        for node in &self.nodes {
            out.u32(node.parent.unwrap_or(NO_PARENT));
            out.bool(node.enabled);
            out.len_prefix(node.components.len());
            for (name, bytes) in &node.components {
                out.str(name);
                out.bytes(bytes);
            }
        }
        out.into_bytes()
    }

    /// Read a prefab written by [`Prefab::to_bytes`].
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the bytes are not a prefab of a known version,
    /// are truncated, or name a parent that does not come before its child.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut input = Reader::new(bytes);
        if input.raw(MAGIC.len())? != MAGIC.as_slice() {
            return Err(DecodeError::Invalid("not a prefab"));
        }
        if input.u32()? != VERSION {
            return Err(DecodeError::Invalid("an unsupported prefab version"));
        }
        let count = input.count(9)?;
        let mut nodes = Vec::with_capacity(reserve_for(count));
        for index in 0..count {
            let parent = Some(input.u32()?).filter(|parent| *parent != NO_PARENT);
            if parent.is_some_and(|parent| parent as usize >= index) {
                return Err(DecodeError::Invalid(
                    "a prefab node listed before its parent",
                ));
            }
            let enabled = input.bool()?;
            let component_count = input.count(8)?;
            let mut components: Vec<(String, Vec<u8>)> =
                Vec::with_capacity(reserve_for(component_count));
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for _ in 0..component_count {
                let name = input.str()?;
                if !seen.insert(name) {
                    return Err(DecodeError::Invalid(
                        "a prefab node with one component twice",
                    ));
                }
                components.push((name.to_owned(), input.bytes()?.to_vec()));
            }
            nodes.push(Node {
                parent,
                enabled,
                components,
            });
        }
        if !input.is_empty() {
            return Err(DecodeError::Invalid("bytes left over after the prefab"));
        }
        Ok(Self { nodes })
    }
}

impl World {
    /// Spawn a copy of a prefab and return its root (node 0).
    ///
    /// # Errors
    ///
    /// [`PrefabError`] when the prefab is empty, uses a component this world
    /// has not registered, or holds a value that does not decode. The world
    /// is untouched in that case: nothing was spawned and no observer ran.
    pub fn instantiate(&mut self, prefab: &Prefab) -> Result<Entity, PrefabError> {
        self.instantiate_with(prefab, &Overrides::default())
    }

    /// Spawn a copy of a prefab with per-instance changes applied.
    ///
    /// Every name is resolved and every value decoded before anything is
    /// spawned. Then components are inserted in the prefab's stored order
    /// (overrides for components the node lacks come last), add observers
    /// run for each, and spawn observers run once every node is complete and
    /// attached.
    ///
    /// # Errors
    ///
    /// As [`World::instantiate`].
    pub fn instantiate_with(
        &mut self,
        prefab: &Prefab,
        overrides: &Overrides,
    ) -> Result<Entity, PrefabError> {
        if prefab.nodes.is_empty() {
            return Err(PrefabError::Empty);
        }
        let mut staged: Vec<(usize, u32, Box<dyn Any>)> = Vec::new();
        for (index, node) in prefab.nodes.iter().enumerate() {
            for (name, bytes) in overrides.resolve(index, node) {
                // The tree is the node list; a stored link would fight it.
                if name == Parent::NAME || name == Children::NAME || self.is_retired(name) {
                    continue;
                }
                let (id, column) = self
                    .column_names
                    .get(name)
                    .and_then(|&id| Some((id, self.columns.get(id as usize)?)))
                    .ok_or_else(|| PrefabError::UnknownComponent(name.to_owned()))?;
                let mut input = Reader::new(bytes);
                let value = column
                    .decode_value(&mut input)
                    .and_then(|value| {
                        if input.is_empty() {
                            Ok(value)
                        } else {
                            Err(DecodeError::Invalid("bytes left over after a component"))
                        }
                    })
                    .map_err(|error| PrefabError::Invalid {
                        component: name.to_owned(),
                        error,
                    })?;
                staged.push((index, id, value));
            }
        }
        self.transact(|world| world.build_instance(prefab, staged))
            .ok_or(PrefabError::Empty)
    }

    /// Spawn the nodes of a prefab whose values have all been decoded.
    fn build_instance(
        &mut self,
        prefab: &Prefab,
        staged: Vec<(usize, u32, Box<dyn Any>)>,
    ) -> Option<Entity> {
        let mut spawned = Vec::with_capacity(prefab.nodes.len());
        let mut map = EntityMap::new();
        for index in 0..prefab.nodes.len() {
            let entity = self.allocate();
            let node = NodeId(u32::try_from(index).unwrap_or(u32::MAX));
            map.insert(Prefab::node_entity(node), entity);
            spawned.push(entity);
        }
        let tick = self.change_tick;
        let placed = staged
            .into_iter()
            .filter_map(|(node, id, value)| Some((*spawned.get(node)?, id, value)));
        for (entity, id, value) in placed {
            let added = self
                .columns
                .get_mut(id as usize)
                .is_some_and(|column| column.insert_value(entity.index(), value, tick, &map));
            let _ = added.then(|| self.notify_added(id as usize, entity));
        }
        for (node, entity) in prefab.nodes.iter().zip(&spawned) {
            if let Some(parent) = node.parent.and_then(|parent| spawned.get(parent as usize)) {
                // Fresh entities, parent before child: this cannot loop.
                let _ = self.set_parent(*entity, *parent);
            }
            if !node.enabled {
                self.set_enabled(*entity, false);
            }
        }
        for entity in &spawned {
            self.notify_spawned(*entity);
        }
        spawned.first().copied()
    }

    /// Spawn a copy of a prefab as the last child of `parent`.
    ///
    /// # Errors
    ///
    /// As [`World::instantiate`]; nothing is left behind.
    pub fn instantiate_child(
        &mut self,
        parent: Entity,
        prefab: &Prefab,
        overrides: &Overrides,
    ) -> Result<Entity, PrefabError> {
        self.transact(|world| {
            let root = world.instantiate_with(prefab, overrides)?;
            // A fresh root under a live parent cannot loop; a dead parent
            // leaves it a root, as `spawn_child` does.
            let _ = world.set_parent(root, parent);
            Ok(root)
        })
    }

    /// Spawn a copy of a live entity and everything below it, attached to the
    /// same parent as the original. Described components are copied; handles
    /// between the copied entities point at the copies.
    ///
    /// # Errors
    ///
    /// [`PrefabError::Empty`] when `root` is not alive.
    pub fn duplicate(&mut self, root: Entity) -> Result<Entity, PrefabError> {
        self.transact(|world| {
            let prefab = Prefab::from_entity(world, root);
            let copy = world.instantiate(&prefab)?;
            if let Some(parent) = world.parent(root) {
                // The original hangs there already, so this cannot loop.
                let _ = world.set_parent(copy, parent);
            }
            Ok(copy)
        })
    }
}
