//! Handles: how the rest of the engine refers to an asset.

use core::any::TypeId;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use std::sync::{Arc, Mutex};

use crate::source::lock;

/// The runtime identity of one asset slot: an index and the generation of
/// that index. A slot's generation changes when its asset is unloaded, so
/// an old id can never reach a newer asset that reuses the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HandleId {
    /// Position in the server's slot table.
    pub index: u32,
    /// How many times that position had been reused when this id was made.
    pub generation: u32,
}

impl fmt::Display for HandleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}v{}", self.index, self.generation)
    }
}

/// Ids whose last strong handle has been dropped, waiting for the server
/// to notice at its next update.
#[derive(Debug, Default)]
pub(crate) struct DropQueue {
    dropped: Mutex<Vec<HandleId>>,
}

impl DropQueue {
    /// Take everything queued so far.
    pub(crate) fn take(&self) -> Vec<HandleId> {
        core::mem::take(&mut *lock(&self.dropped))
    }
}

/// The shared heart of every strong handle to one asset. Its reference
/// count *is* the asset's reference count; dropping the last one tells
/// the server.
#[derive(Debug)]
pub(crate) struct StrongRef {
    pub(crate) id: HandleId,
    drops: Arc<DropQueue>,
}

impl StrongRef {
    /// A first strong reference to `id`, reporting to `drops`.
    pub(crate) fn new(id: HandleId, drops: &Arc<DropQueue>) -> Arc<Self> {
        Arc::new(Self {
            id,
            drops: Arc::clone(drops),
        })
    }
}

impl Drop for StrongRef {
    fn drop(&mut self) {
        lock(&self.drops.dropped).push(self.id);
    }
}

/// A strong, typed, reference-counted handle to an asset of type `T`.
///
/// Cloning is one atomic increment. While any strong handle exists the
/// asset stays loaded; when the last one is dropped the server unloads it
/// at its next update (or keeps it cached while under a memory budget).
/// The handle stays the same across hot reloads — only the value behind
/// it changes.
pub struct Handle<T> {
    strong: Arc<StrongRef>,
    marker: PhantomData<fn() -> T>,
}

impl<T> Handle<T> {
    /// Wrap a strong reference as a typed handle.
    pub(crate) fn from_strong(strong: Arc<StrongRef>) -> Self {
        Self {
            strong,
            marker: PhantomData,
        }
    }

    /// The slot this handle refers to.
    #[must_use]
    pub fn id(&self) -> HandleId {
        self.strong.id
    }

    /// A weak handle to the same asset: `Copy`, keeps nothing alive.
    #[must_use]
    pub fn downgrade(&self) -> WeakHandle<T> {
        WeakHandle {
            id: self.strong.id,
            marker: PhantomData,
        }
    }

    /// How many strong handles (typed or untyped) refer to the asset now.
    #[must_use]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.strong)
    }
}

impl<T: 'static> Handle<T> {
    /// A strong handle to the same asset that has forgotten its type.
    #[must_use]
    pub fn untyped(&self) -> UntypedHandle {
        UntypedHandle {
            strong: Arc::clone(&self.strong),
            type_id: TypeId::of::<T>(),
        }
    }
}

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        Self {
            strong: Arc::clone(&self.strong),
            marker: PhantomData,
        }
    }
}

impl<T> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Handle<{}>({})",
            core::any::type_name::<T>(),
            self.strong.id
        )
    }
}

impl<T> PartialEq for Handle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.strong.id == other.strong.id
    }
}

impl<T> Eq for Handle<T> {}

impl<T> Hash for Handle<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.strong.id.hash(state);
    }
}

impl<T> PartialOrd for Handle<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Handle<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.strong.id.cmp(&other.strong.id)
    }
}

/// A weak, typed handle: an id that keeps nothing alive. Reading through
/// it yields `None` once the asset has been unloaded.
pub struct WeakHandle<T> {
    id: HandleId,
    marker: PhantomData<fn() -> T>,
}

impl<T> WeakHandle<T> {
    /// A weak handle for a known id.
    #[must_use]
    pub fn new(id: HandleId) -> Self {
        Self {
            id,
            marker: PhantomData,
        }
    }

    /// The slot this handle refers to.
    #[must_use]
    pub fn id(&self) -> HandleId {
        self.id
    }
}

impl<T> Clone for WeakHandle<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for WeakHandle<T> {}

impl<T> fmt::Debug for WeakHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WeakHandle<{}>({})",
            core::any::type_name::<T>(),
            self.id
        )
    }
}

impl<T> PartialEq for WeakHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<T> Eq for WeakHandle<T> {}

impl<T> Hash for WeakHandle<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// A strong handle that carries its asset type as a value instead of a
/// type parameter — for lists of mixed assets (groups, dependency lists).
#[derive(Clone)]
pub struct UntypedHandle {
    strong: Arc<StrongRef>,
    type_id: TypeId,
}

impl UntypedHandle {
    /// Wrap a strong reference with its asset type.
    pub(crate) fn from_strong(strong: Arc<StrongRef>, type_id: TypeId) -> Self {
        Self { strong, type_id }
    }

    /// The slot this handle refers to.
    #[must_use]
    pub fn id(&self) -> HandleId {
        self.strong.id
    }

    /// The asset type the slot holds.
    #[must_use]
    pub fn type_id(&self) -> TypeId {
        self.type_id
    }

    /// The typed handle, when `T` is the slot's asset type.
    #[must_use]
    pub fn typed<T: 'static>(&self) -> Option<Handle<T>> {
        (self.type_id == TypeId::of::<T>()).then(|| Handle::from_strong(Arc::clone(&self.strong)))
    }
}

impl fmt::Debug for UntypedHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UntypedHandle({})", self.strong.id)
    }
}

impl PartialEq for UntypedHandle {
    fn eq(&self, other: &Self) -> bool {
        self.strong.id == other.strong.id
    }
}

impl Eq for UntypedHandle {}

impl Hash for UntypedHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.strong.id.hash(state);
    }
}

impl<T> From<&Handle<T>> for HandleId {
    fn from(handle: &Handle<T>) -> Self {
        handle.id()
    }
}

impl<T> From<WeakHandle<T>> for HandleId {
    fn from(handle: WeakHandle<T>) -> Self {
        handle.id()
    }
}

impl From<&UntypedHandle> for HandleId {
    fn from(handle: &UntypedHandle) -> Self {
        handle.id()
    }
}
