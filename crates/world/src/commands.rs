//! Deferred structural changes.
//!
//! A query holds the world shared, so nothing can be spawned, despawned or
//! given a component while one runs. Systems queue those changes here and the
//! world applies them, in the order they were queued, at the next stage
//! boundary. Observers queue theirs the same way, into a queue of their own
//! that is applied as soon as the change that called them is complete.
//!
//! A command that carries a value — a bundle to spawn, a component to
//! insert, a closure to run — is stored in a queue of its own type, so
//! queueing one allocates nothing once that queue has grown to its working
//! size.

use core::any::{Any, TypeId};
use core::cell::RefCell;
use std::collections::BTreeMap;

use renew_ecs::Entity;

use crate::world::{Bundle, World};

/// One queued change, in order.
enum Command {
    Despawn(Entity),
    /// A change that needs no captured value, such as removing a component.
    Call(fn(&mut World, Entity), Entity),
    SetParent(Entity, Option<Entity>),
    SetEnabled(Entity, bool),
    /// The next value waiting in the typed queue with this index.
    Typed(u32),
}

/// A change that carries a value.
trait Queued: 'static {
    fn apply(self, world: &mut World);
}

struct Spawn<B>(B);

impl<B: Bundle + 'static> Queued for Spawn<B> {
    fn apply(self, world: &mut World) {
        world.spawn(self.0);
    }
}

struct SpawnChild<B>(Entity, B);

impl<B: Bundle + 'static> Queued for SpawnChild<B> {
    fn apply(self, world: &mut World) {
        // Under a parent that has died meanwhile there is nothing to spawn.
        if world.is_alive(self.0) {
            world.spawn_child(self.0, self.1);
        }
    }
}

struct Insert<T>(Entity, T);

impl<T: 'static> Queued for Insert<T> {
    fn apply(self, world: &mut World) {
        world.insert(self.0, self.1);
    }
}

struct Run<F>(F);

impl<F: FnOnce(&mut World) + 'static> Queued for Run<F> {
    fn apply(self, world: &mut World) {
        (self.0)(world);
    }
}

/// The values of one kind of command, in the order they were queued.
struct TypedQueue<V> {
    items: Vec<Option<V>>,
    /// The next item to apply.
    cursor: usize,
}

trait AnyQueue {
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Apply the next value that has not been applied.
    fn apply_next(&mut self, world: &mut World);
    /// Drop whatever is left and start over, keeping the allocation.
    fn reset(&mut self);
}

impl<V: Queued> AnyQueue for TypedQueue<V> {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn apply_next(&mut self, world: &mut World) {
        let next = self.items.get_mut(self.cursor).and_then(Option::take);
        self.cursor += 1;
        let _ = next.map(|value| value.apply(world));
    }

    fn reset(&mut self) {
        self.items.clear();
        self.cursor = 0;
    }
}

/// A run of queued commands, taken out of the world to be applied to it.
#[derive(Default)]
pub(crate) struct Batch {
    order: Vec<Command>,
    queues: Vec<Box<dyn AnyQueue>>,
    /// Which queue holds values of which type.
    index: BTreeMap<TypeId, u32>,
}

impl Batch {
    fn push_typed<V: Queued>(&mut self, value: V) {
        let queues = &mut self.queues;
        let id = *self.index.entry(TypeId::of::<V>()).or_insert_with(|| {
            queues.push(Box::new(TypedQueue::<V> {
                items: Vec::new(),
                cursor: 0,
            }));
            u32::try_from(queues.len().saturating_sub(1)).unwrap_or(u32::MAX)
        });
        let queue = queues
            .get_mut(id as usize)
            .and_then(|queue| queue.as_any_mut().downcast_mut::<TypedQueue<V>>());
        let _ = queue.map(|queue| {
            queue.items.push(Some(value));
            self.order.push(Command::Typed(id));
        });
    }

    /// Apply the commands in order, spending one unit of `budget` each, and
    /// stop when it runs out. What is not applied is dropped. Returns
    /// whether everything was applied.
    pub(crate) fn apply(&mut self, world: &mut World, budget: &mut usize) -> bool {
        let Self { order, queues, .. } = self;
        let mut complete = true;
        for command in order.drain(..) {
            if *budget == 0 {
                complete = false;
                break;
            }
            *budget -= 1;
            match command {
                Command::Despawn(entity) => {
                    world.despawn(entity);
                }
                Command::Call(call, entity) => call(world, entity),
                Command::SetParent(child, Some(parent)) => {
                    // A loop or a dead entity leaves the hierarchy as it was.
                    let _ = world.set_parent(child, parent);
                }
                Command::SetParent(child, None) => world.remove_parent(child),
                Command::SetEnabled(entity, enabled) => world.set_enabled(entity, enabled),
                Command::Typed(id) => {
                    let queue = queues.get_mut(id as usize);
                    let _ = queue.map(|queue| queue.apply_next(world));
                }
            }
        }
        for queue in queues {
            queue.reset();
        }
        complete
    }
}

/// The world's queue of deferred changes; reach it with
/// [`World::commands`].
///
/// Every method takes `&self`, so a command can be pushed from inside a query
/// or an event loop. Commands apply in push order.
#[derive(Default)]
pub struct Commands {
    /// What is being queued now.
    active: RefCell<Batch>,
    /// An emptied batch whose buffers the next [`Commands::take`] puts back
    /// to work, so commands queued while a batch is being applied reuse
    /// allocations too.
    spare: RefCell<Batch>,
}

impl Commands {
    fn with(&self, push: impl FnOnce(&mut Batch)) {
        // The batch is only ever borrowed for the length of one push or one
        // swap, and neither runs caller code.
        if let Ok(mut batch) = self.active.try_borrow_mut() {
            push(&mut batch);
        }
    }

    fn push(&self, command: Command) {
        self.with(|batch| batch.order.push(command));
    }

    /// Take everything queued, leaving an empty queue in its place.
    pub(crate) fn take(&self) -> Batch {
        match (self.active.try_borrow_mut(), self.spare.try_borrow_mut()) {
            (Ok(mut active), Ok(mut spare)) => {
                core::mem::swap(&mut *active, &mut *spare);
                core::mem::take(&mut *spare)
            }
            _ => Batch::default(),
        }
    }

    /// Hand an applied batch back so its buffers are reused.
    pub(crate) fn give_back(&self, mut batch: Batch) {
        batch.order.clear();
        for queue in &mut batch.queues {
            queue.reset();
        }
        if let Ok(mut spare) = self.spare.try_borrow_mut() {
            *spare = batch;
        }
    }

    /// How many commands are waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.active
            .try_borrow()
            .map_or(0, |batch| batch.order.len())
    }

    /// Whether nothing is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Spawn an entity carrying `bundle`.
    pub fn spawn<B: Bundle + 'static>(&self, bundle: B) {
        self.with(|batch| batch.push_typed(Spawn(bundle)));
    }

    /// Spawn an entity carrying `bundle` as a child of `parent`. Nothing is
    /// spawned when `parent` is no longer alive by then.
    pub fn spawn_child<B: Bundle + 'static>(&self, parent: Entity, bundle: B) {
        self.with(|batch| batch.push_typed(SpawnChild(parent, bundle)));
    }

    /// Despawn an entity and its descendants. Harmless when it is already
    /// gone by the time the command applies.
    pub fn despawn(&self, entity: Entity) {
        self.push(Command::Despawn(entity));
    }

    /// Give an entity a component.
    pub fn insert<T: 'static>(&self, entity: Entity, value: T) {
        self.with(|batch| batch.push_typed(Insert(entity, value)));
    }

    /// Take a component off an entity.
    pub fn remove<T: 'static>(&self, entity: Entity) {
        self.push(Command::Call(
            |world, entity| {
                world.remove::<T>(entity);
            },
            entity,
        ));
    }

    /// Attach `child` under `parent`, or detach it when `parent` is `None`.
    pub fn set_parent(&self, child: Entity, parent: Option<Entity>) {
        self.push(Command::SetParent(child, parent));
    }

    /// Enable or disable an entity's subtree.
    pub fn set_enabled(&self, entity: Entity, enabled: bool) {
        self.push(Command::SetEnabled(entity, enabled));
    }

    /// Run any change against the world.
    pub fn add(&self, run: impl FnOnce(&mut World) + 'static) {
        self.with(|batch| batch.push_typed(Run(run)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queue_that_is_borrowed_answers_with_nothing_and_loses_nothing_else() {
        let commands = Commands::default();
        commands.despawn(Entity::from_parts(1, 0));
        {
            let _held = commands.active.borrow_mut();
            commands.despawn(Entity::from_parts(2, 0));
            assert_eq!(commands.len(), 0, "a borrowed queue reads as empty");
            assert_eq!(commands.take().order.len(), 0);
        }
        assert_eq!(
            commands.len(),
            1,
            "the push made while it was borrowed is dropped"
        );
        let taken = commands.take();
        assert_eq!(taken.order.len(), 1);
        let _held = commands.spare.borrow_mut();
        commands.give_back(taken);
        assert_eq!(commands.len(), 0);
    }
}
