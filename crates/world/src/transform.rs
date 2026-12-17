//! Placements in 3D: a local transform per node, and the pass that composes
//! them down the hierarchy into world transforms.
//!
//! A transform is translation, rotation and per-axis scale. A child's world
//! transform is its parent's composed with its own local one: scale
//! multiplies per axis, rotation multiplies, and the child's offset is scaled
//! and rotated by the parent before it is added. That is exact for uniform
//! scale and for non-uniform scale on unrotated children; a rotated child of a
//! non-uniformly scaled parent keeps its own axes rather than shearing.

use renew_ecs::Entity;
use renew_fixed::{Fixed, Quat, Transform3, Vec3};

use crate::codec::{DecodeError, Encode, Reader, Writer};
use crate::column::AnyColumn;
use crate::hierarchy::{Children, HierarchyError, Parent};
use crate::world::World;

impl Encode for Quat {
    fn encode(&self, out: &mut Writer) {
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        self.w.encode(out);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(
            Fixed::decode(input)?,
            Fixed::decode(input)?,
            Fixed::decode(input)?,
            Fixed::decode(input)?,
        ))
    }
}

/// Where a node sits relative to its parent — or relative to the world when
/// it has none. This is the transform a game writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTransform {
    /// Offset from the parent's origin, in the parent's frame, in metres.
    pub translation: Vec3,
    /// Rotation relative to the parent's. Unit length.
    pub rotation: Quat,
    /// Scale per axis, relative to the parent's.
    pub scale: Vec3,
}

crate::component!(impl LocalTransform { translation, rotation, scale } as "renew.local_transform");

impl Default for LocalTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl LocalTransform {
    /// At the parent's origin, unrotated, unscaled.
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// A transform with only a translation.
    #[must_use]
    pub const fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            ..Self::IDENTITY
        }
    }

    /// A transform at whole-number coordinates.
    #[must_use]
    pub const fn from_xyz(x: i32, y: i32, z: i32) -> Self {
        Self::from_translation(Vec3::from_ints(x, y, z))
    }

    /// A transform with only a rotation.
    #[must_use]
    pub const fn from_rotation(rotation: Quat) -> Self {
        Self {
            rotation,
            ..Self::IDENTITY
        }
    }

    /// A transform with the pose of a [`Transform3`] and unit scale.
    #[must_use]
    pub const fn from_transform3(pose: Transform3) -> Self {
        Self {
            translation: pose.translation,
            rotation: pose.rotation,
            scale: Vec3::ONE,
        }
    }

    /// The same transform at another translation.
    #[must_use]
    pub const fn with_translation(mut self, translation: Vec3) -> Self {
        self.translation = translation;
        self
    }

    /// The same transform with another rotation.
    #[must_use]
    pub const fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// The same transform with another scale.
    #[must_use]
    pub const fn with_scale(mut self, scale: Vec3) -> Self {
        self.scale = scale;
        self
    }

    /// Translation and rotation as a rigid pose, dropping scale.
    #[must_use]
    pub const fn to_transform3(self) -> Transform3 {
        Transform3::new(self.translation, self.rotation)
    }

    /// The direction the node faces: its local +Z in the parent's frame.
    #[must_use]
    pub fn forward(self) -> Vec3 {
        self.rotation.rotate(Vec3::Z)
    }

    /// The node's up direction: its local +Y in the parent's frame.
    #[must_use]
    pub fn up(self) -> Vec3 {
        self.rotation.rotate(Vec3::Y)
    }

    /// The node's right direction: its local -X in the parent's frame.
    #[must_use]
    pub fn right(self) -> Vec3 {
        self.rotation.rotate(-Vec3::X)
    }

    /// Turn to face `target` (a point in the parent's frame) with `up` as the
    /// up hint. Unchanged when the target is where the node already is.
    pub fn look_at(&mut self, target: Vec3, up: Vec3) {
        if let Some(forward) = (target - self.translation).normalize() {
            self.rotation = Quat::look_rotation(forward, up.normalize_or(Vec3::Y));
        }
    }
}

/// Where a node sits in the world. Written by
/// [`World::propagate_transforms`]; a game reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalTransform {
    /// Position in world space, in metres.
    pub translation: Vec3,
    /// Orientation in world space. Unit length.
    pub rotation: Quat,
    /// Accumulated scale per axis.
    pub scale: Vec3,
}

crate::component!(impl GlobalTransform { translation, rotation, scale } as "renew.global_transform");

impl Default for GlobalTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// `value / by` per axis, leaving an axis alone where `by` is zero.
fn unscale(value: Vec3, by: Vec3) -> Vec3 {
    let axis = |value: Fixed, by: Fixed| if by == Fixed::ZERO { value } else { value / by };
    Vec3::new(
        axis(value.x, by.x),
        axis(value.y, by.y),
        axis(value.z, by.z),
    )
}

impl GlobalTransform {
    /// The world origin, unrotated, unscaled.
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// The world transform of a child with local transform `local` under a
    /// parent with this world transform.
    #[must_use]
    pub fn compose(self, local: LocalTransform) -> Self {
        Self {
            translation: self.translation
                + self
                    .rotation
                    .rotate(self.scale.component_mul(local.translation)),
            rotation: (self.rotation * local.rotation).normalize(),
            scale: self.scale.component_mul(local.scale),
        }
    }

    /// The local transform a child needs under this parent to end up at
    /// `child` in the world: the inverse of [`GlobalTransform::compose`]. An
    /// axis this parent scales to zero cannot be undone and is left as is.
    #[must_use]
    pub fn to_local(self, child: Self) -> LocalTransform {
        let offset = self
            .rotation
            .inverse_rotate(child.translation - self.translation);
        LocalTransform {
            translation: unscale(offset, self.scale),
            rotation: (self.rotation.inverse() * child.rotation).normalize(),
            scale: unscale(child.scale, self.scale),
        }
    }

    /// Translation and rotation as a rigid pose, dropping scale.
    #[must_use]
    pub const fn to_transform3(self) -> Transform3 {
        Transform3::new(self.translation, self.rotation)
    }

    /// A point in this node's local space, in world space.
    #[must_use]
    pub fn apply(self, local_point: Vec3) -> Vec3 {
        self.translation + self.rotation.rotate(self.scale.component_mul(local_point))
    }

    /// A point in world space, in this node's local space: the inverse of
    /// [`GlobalTransform::apply`]. An axis scaled to zero is left unscaled.
    #[must_use]
    pub fn inverse_apply(self, world_point: Vec3) -> Vec3 {
        unscale(
            self.rotation.inverse_rotate(world_point - self.translation),
            self.scale,
        )
    }

    /// A direction in this node's local space, in world space (rotated, not
    /// scaled or moved).
    #[must_use]
    pub fn apply_vector(self, local_vector: Vec3) -> Vec3 {
        self.rotation.rotate(local_vector)
    }

    /// The direction the node faces in the world: its local +Z.
    #[must_use]
    pub fn forward(self) -> Vec3 {
        self.rotation.rotate(Vec3::Z)
    }

    /// The node's up direction in the world: its local +Y.
    #[must_use]
    pub fn up(self) -> Vec3 {
        self.rotation.rotate(Vec3::Y)
    }

    /// The node's right direction in the world: its local -X.
    #[must_use]
    pub fn right(self) -> Vec3 {
        self.rotation.rotate(-Vec3::X)
    }
}

/// What one [`World::propagate_transforms`] call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Propagated {
    /// Nodes whose local transform or parent changed since the last call.
    pub dirty: u32,
    /// Nodes whose world transform was recomputed: the dirty nodes and
    /// everything below them.
    pub recomputed: u32,
}

/// [`World::propagate_transforms`] as a system, for a schedule: add it to a
/// stage that runs after gameplay has moved things.
pub fn propagate_transforms(world: &mut World) {
    let _ = world.propagate_transforms();
}

/// Buffers and the one piece of state propagation carries between calls.
#[derive(Clone, Debug, Default)]
pub(crate) struct PropagationState {
    /// The change stamp the previous propagation closed. State, not
    /// capacity: it decides which nodes are dirty next time.
    pub(crate) last: u64,
    dirty: Vec<u32>,
    stack: Vec<(u32, GlobalTransform)>,
    results: Vec<(u32, GlobalTransform)>,
    /// Per slot, the pass that last recomputed it.
    visited: Vec<u32>,
    pass: u32,
}

impl World {
    /// Bring every [`GlobalTransform`] up to date with the
    /// [`LocalTransform`]s and the hierarchy.
    ///
    /// Only subtrees under a node whose local transform or parent changed
    /// since the previous call are recomputed, each parent before its
    /// children. A node whose parent carries no `LocalTransform` composes
    /// against the world. A `GlobalTransform` is stamped changed only when its
    /// value actually changed. Run it once per tick after gameplay has moved
    /// things; the call closes a change stamp, like a system does.
    ///
    /// Taking a `LocalTransform` *off* a node is not noticed by its
    /// children, which keep the world transform they had; write to their
    /// local transforms (or re-attach them) if that should change.
    pub fn propagate_transforms(&mut self) -> Propagated {
        let mut state = core::mem::take(&mut self.propagation);
        let report = self.collect_transforms(&mut state);
        let tick = self.change_tick;
        let _ = self.column_mut::<GlobalTransform>().map(|globals| {
            for &(slot, global) in &state.results {
                match globals.get_exclusive(slot) {
                    Some(existing) if *existing == global => {}
                    Some(existing) => {
                        *existing = global;
                        globals.touch(slot, tick);
                    }
                    None => {
                        globals.insert(slot, global, tick);
                    }
                }
            }
        });
        state.results.clear();
        state.last = self.advance_change_tick();
        self.propagation = state;
        report
    }

    /// The reading half of propagation: find the dirty nodes and compute the
    /// world transform of everything under them into `state.results`.
    fn collect_transforms(&self, state: &mut PropagationState) -> Propagated {
        state.results.clear();
        state.dirty.clear();
        state.stack.clear();
        self.collect_into(state).unwrap_or_default()
    }

    /// [`World::collect_transforms`] once the buffers are clear; `None` when
    /// a column it needs is mutably borrowed, which nothing may be while a
    /// propagation runs.
    fn collect_into(&self, state: &mut PropagationState) -> Option<Propagated> {
        let mut report = Propagated::default();
        let locals = self.column::<LocalTransform>()?;
        let parents = self.column::<Parent>()?;
        let children = self.column::<Children>()?;
        let globals = self.column::<GlobalTransform>()?;
        let local_values = locals.values()?;
        let parent_values = parents.values()?;
        let child_values = children.values()?;
        let global_values = globals.values()?;

        let since = state.last;
        state.pass = state.pass.wrapping_add(1);
        if state.pass == 0 {
            state.visited.clear();
            state.pass = 1;
        }
        let pass = state.pass;
        let capacity = self.entities.capacity();
        if state.visited.len() < capacity {
            state.visited.resize(capacity, 0);
        }

        let is_dirty = |slot: u32| {
            locals.changed_tick(slot).is_some_and(|stamp| stamp > since)
                || parents
                    .changed_tick(slot)
                    .is_some_and(|stamp| stamp > since)
        };
        // The slot this node composes against: a live parent that is itself
        // a transform node.
        let parent_of = |slot: u32| -> Option<u32> {
            let Parent(parent) = *parent_values.get(parents.position(slot)? as usize)?;
            (self.entities.is_alive(parent) && locals.contains(parent.index()))
                .then_some(parent.index())
        };

        let span = u32::try_from(locals.span().min(capacity)).unwrap_or(u32::MAX);
        for slot in 0..span {
            if locals.contains(slot) && is_dirty(slot) {
                state.dirty.push(slot);
            }
        }
        report.dirty = u32::try_from(state.dirty.len()).unwrap_or(u32::MAX);

        let dirty = core::mem::take(&mut state.dirty);
        for &slot in &dirty {
            if state.visited.get(slot as usize) == Some(&pass) {
                continue;
            }
            // Start from the highest dirty ancestor, so nothing below it is
            // composed against a stale parent. Bounded, so a malformed
            // hierarchy cannot spin.
            let mut top = slot;
            let mut cursor = slot;
            for _ in 0..capacity {
                let Some(above) = parent_of(cursor) else {
                    break;
                };
                cursor = above;
                if is_dirty(cursor) {
                    top = cursor;
                }
            }
            let base = parent_of(top)
                .and_then(|above| global_values.get(globals.position(above)? as usize))
                .copied()
                .unwrap_or(GlobalTransform::IDENTITY);
            state.stack.push((top, base));
            while let Some((node, base)) = state.stack.pop() {
                let unvisited = state.visited.get_mut(node as usize);
                let Some(mark) = unvisited.filter(|mark| **mark != pass) else {
                    continue;
                };
                *mark = pass;
                let Some(local) = locals
                    .position(node)
                    .and_then(|position| local_values.get(position as usize))
                else {
                    continue;
                };
                let global = base.compose(*local);
                state.results.push((node, global));
                if let Some(list) = children
                    .position(node)
                    .and_then(|position| child_values.get(position as usize))
                {
                    for child in list.iter().rev() {
                        state.stack.push((child.index(), global));
                    }
                }
            }
        }
        state.dirty = dirty;
        report.recomputed = u32::try_from(state.results.len()).unwrap_or(u32::MAX);
        Some(report)
    }

    /// An entity's world transform computed from the local transforms above
    /// it right now, whether or not propagation has run. Identity for an
    /// entity without a [`LocalTransform`].
    #[must_use]
    pub fn global_of(&self, entity: Entity) -> GlobalTransform {
        // The chain is composed from the top down, so it is gathered first:
        // on the stack for any ordinary depth, on the heap beyond that.
        const INLINE_DEPTH: usize = 24;
        let mut inline = [LocalTransform::IDENTITY; INLINE_DEPTH];
        let mut deeper: Vec<LocalTransform> = Vec::new();
        let mut depth = 0_usize;
        let mut cursor = Some(entity);
        for _ in 0..=self.entities.len() {
            let Some(node) = cursor else { break };
            let Some(local) = self.get_copied::<LocalTransform>(node) else {
                break;
            };
            match inline.get_mut(depth) {
                Some(slot) => *slot = local,
                None => deeper.push(local),
            }
            depth += 1;
            cursor = self.parent(node);
        }
        deeper
            .iter()
            .rev()
            .chain(inline.iter().take(depth).rev())
            .fold(GlobalTransform::IDENTITY, |global, local| {
                global.compose(*local)
            })
    }

    /// Place an entity at a world transform by rewriting its local one
    /// against its parent's current world transform. Inserts a
    /// [`LocalTransform`] when the entity has none.
    pub fn set_global(&mut self, entity: Entity, pose: GlobalTransform) {
        if !self.entities.is_alive(entity) {
            return;
        }
        let base = self
            .parent(entity)
            .map_or(GlobalTransform::IDENTITY, |parent| self.global_of(parent));
        self.insert(entity, base.to_local(pose));
    }

    /// Attach `child` under `parent` — or detach it, for `None` — and rewrite
    /// its local transform so that it stays exactly where it is in the world.
    ///
    /// # Errors
    ///
    /// [`HierarchyError`] as for [`World::set_parent`]; nothing changes.
    pub fn set_parent_keep_global(
        &mut self,
        child: Entity,
        parent: Option<Entity>,
    ) -> Result<(), HierarchyError> {
        self.transact(|world| {
            if !world.entities.is_alive(child) {
                return Err(HierarchyError::NotAlive);
            }
            let pose = world.global_of(child);
            match parent {
                Some(parent) => world.set_parent(child, parent)?,
                None => world.remove_parent(child),
            }
            let base = parent.map_or(GlobalTransform::IDENTITY, |parent| world.global_of(parent));
            let local = world.get_mut::<LocalTransform>(child);
            let _ = local.map(|mut local| *local = base.to_local(pose));
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pass_counter_wrapping_around_forgets_the_old_marks() {
        let mut world = World::new();
        let a = world.spawn((LocalTransform::from_xyz(1, 0, 0),));
        world.propagate_transforms();
        world.propagation.pass = u32::MAX;
        let b = world.spawn((LocalTransform::from_xyz(2, 0, 0),));
        let report = world.propagate_transforms();
        assert_eq!(world.propagation.pass, 1);
        assert_eq!(report.recomputed, 1);
        assert_eq!(world.global_of(b).translation, Vec3::from_ints(2, 0, 0));
        assert_eq!(world.global_of(a).translation, Vec3::from_ints(1, 0, 0));
    }

    #[test]
    fn a_child_listed_twice_is_placed_once() {
        let mut world = World::new();
        let parent = world.spawn((LocalTransform::from_xyz(1, 0, 0),));
        let kid = world.spawn_child(parent, (LocalTransform::from_xyz(1, 0, 0),));
        let _ = world
            .column_mut::<Children>()
            .and_then(|column| column.get_exclusive(parent.index()))
            .map(|list| list.0.push_back(kid));
        assert_eq!(world.children(parent), vec![kid, kid]);
        let report = world.propagate_transforms();
        assert_eq!(report.recomputed, 2);
        assert_eq!(
            world.get::<GlobalTransform>(kid).map(|g| g.translation),
            Some(Vec3::from_ints(2, 0, 0))
        );
    }
}
