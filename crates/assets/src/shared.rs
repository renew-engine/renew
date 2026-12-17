//! The state the main thread and the load workers share: the table of
//! asset slots, the index from path to slot, and the queue of load work.
//!
//! One mutex guards all of it. Every critical section is short — a map
//! lookup, a push, a few field writes — and never runs a loader, reads a
//! file, or drops an asset value.
//!
//! # The life of a slot
//!
//! A slot is in one [`Phase`], and a *flight* is one load of a file
//! (queued, running, or finished and waiting to be applied) with the
//! slots that wait for it.
//!
//! ```text
//!              request                 apply: value
//!   (none) ───────────────▶ Pending ───────────────▶ Ready ◀─┐ reload / insert
//!                            ▲   │                    │──────┘
//!        request again       │   │ apply: error, missing label, cancel
//!   Failed(Cancelled) ───────┘   ▼
//!   Failed(NoLoader), once ──▶ Failed ──── reload succeeds ───▶ Ready
//!   a loader is registered
//! ```
//!
//! The rule everything else leans on: **a `Pending` slot that anything
//! refers to is a waiter of a flight.** Every way of getting a strong
//! reference to an existing slot keeps it. [`Registry::request`] and
//! [`Shared::revive`] go through [`Registry::ensure_load`], so a slot
//! whose load was dropped while nobody wanted it gets a new one the
//! moment somebody does. [`Shared::acquire_labeled`] runs inside a load
//! and makes the slot a waiter of that load's own flight.
//! [`Shared::existing`] starts nothing, so it refuses a `Pending` slot
//! that is not waiting on a flight. A
//! flight always ends in an output that is applied, and applying an
//! output moves each of its waiters to `Ready` or `Failed`, or starts
//! another flight for it. So every requested asset ends in `Ready` or
//! `Failed`.

use core::any::TypeId;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, Weak};

use crate::error::{AssetError, Priority};
use crate::handle::{DropQueue, Handle, HandleId, StrongRef, UntypedHandle};
use crate::identity::ArtifactCache;
use crate::loader::{Asset, ErasedLoader, ErasedValue, LoadContext};
use crate::path::AssetPath;
use crate::source::lock;
use crate::vfs::{Fingerprint, Vfs};

/// One unit of load work: a file and the loader that reads it. Loading a
/// unit yields the file's root asset and all of its labelled sub-assets.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UnitKey {
    /// The file, without a label.
    pub(crate) path: AssetPath,
    /// Index of the loader in the registry.
    pub(crate) loader: u32,
}

/// Where a slot is, as the registry sees it.
#[derive(Clone, Debug)]
pub(crate) enum Phase {
    /// A load that will fill the slot is queued, running, or finished and
    /// waiting to be applied.
    Pending,
    /// The slot holds a value.
    Ready,
    /// The load failed.
    Failed(AssetError),
}

/// One asset slot.
pub(crate) struct Entry {
    pub(crate) generation: u32,
    pub(crate) occupied: bool,
    /// The strong reference every handle to the slot shares, when any
    /// handle exists.
    pub(crate) weak: Weak<StrongRef>,
    /// Full path with label; empty for assets made at runtime.
    pub(crate) path: AssetPath,
    pub(crate) type_id: TypeId,
    pub(crate) type_name: &'static str,
    pub(crate) phase: Phase,
    /// The unit whose load fills this slot.
    pub(crate) unit: Option<UnitKey>,
}

/// A queued load.
pub(crate) struct Task {
    pub(crate) unit: UnitKey,
    pub(crate) loader: Arc<dyn ErasedLoader>,
    pub(crate) priority: Priority,
    pub(crate) seq: u64,
    /// The reload wave this load belongs to; `None` for a first load.
    pub(crate) reload: Option<u64>,
    pub(crate) cancel: Arc<AtomicBool>,
}

/// The labelled paths one load emitted, each with the types it was
/// emitted as and their names.
pub(crate) type EmittedLabels = BTreeMap<AssetPath, Vec<(TypeId, &'static str)>>;

/// Where a task sits in the queue: most urgent first, then oldest first.
type QueueKey = (Reverse<Priority>, u64);

/// A unit that is queued, running, or finished but not yet applied.
pub(crate) struct Flight {
    /// Slots waiting for this unit's result.
    pub(crate) waiters: Vec<HandleId>,
    /// A reload asked for while this flight was already under way.
    pub(crate) again: Option<u64>,
    /// Whether this flight is itself a reload, which runs to the end
    /// whoever stops waiting for it.
    pub(crate) reload: bool,
    pub(crate) cancel: Arc<AtomicBool>,
}

/// A labelled sub-asset a loader emitted.
pub(crate) struct Labeled {
    pub(crate) handle: UntypedHandle,
    pub(crate) value: ErasedValue,
}

/// How a unit's load ended.
pub(crate) enum Outcome {
    /// Skipped: nobody wanted the result any more.
    Cancelled,
    /// The file could not be read or the loader failed.
    Failed(AssetError),
    /// The loader produced the root value and any sub-assets.
    Loaded(LoadedUnit),
}

/// What one successful run of a loader produced.
pub(crate) struct LoadedUnit {
    pub(crate) root: ErasedValue,
    pub(crate) labeled: Vec<Labeled>,
    pub(crate) dependencies: Vec<UntypedHandle>,
}

/// Everything a finished load hands to the main thread.
pub(crate) struct UnitOutput {
    pub(crate) unit: UnitKey,
    pub(crate) loader: Arc<dyn ErasedLoader>,
    pub(crate) priority: Priority,
    pub(crate) reload: Option<u64>,
    pub(crate) outcome: Outcome,
    /// Every file the load read, with its fingerprint from just before
    /// the read. The unit's own file is first.
    pub(crate) files: Vec<(String, Option<Fingerprint>)>,
}

/// One watched file in a round of change polling.
pub(crate) struct PollItem {
    /// The unit that read the file.
    pub(crate) unit: UnitKey,
    /// The file's virtual path.
    pub(crate) file: Arc<str>,
    /// The fingerprint the server had on record when the round was sent.
    pub(crate) seen: Option<Fingerprint>,
    /// The fingerprint the lane found; starts out equal to `seen`.
    pub(crate) now: Option<Fingerprint>,
}

/// What a load lane does next.
pub(crate) enum Work {
    /// Load one file.
    Load(Task),
    /// Look at a batch of watched files for changes.
    Poll(Vec<PollItem>),
}

/// What kind of slot a request is for.
pub(crate) enum Wanted {
    /// A slot of a known asset type.
    Typed {
        type_id: TypeId,
        type_name: &'static str,
    },
    /// Whatever the loader registered for the file's extension produces.
    ByExtension,
}

/// What removing a slot tells the caller.
pub(crate) struct Removed {
    pub(crate) path: AssetPath,
    pub(crate) type_id: TypeId,
    /// The unit that filled the slot.
    pub(crate) unit: Option<UnitKey>,
    /// Whether that unit now has no slots left.
    pub(crate) orphaned: bool,
}

/// The mutex-guarded state.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) entries: Vec<Entry>,
    free: Vec<u32>,
    pub(crate) by_key: BTreeMap<(AssetPath, TypeId), u32>,
    pub(crate) loaders: Vec<Arc<dyn ErasedLoader>>,
    /// Queued loads in the order they will run.
    queue: BTreeMap<QueueKey, Task>,
    /// Where each queued unit sits in `queue`.
    queued: BTreeMap<UnitKey, QueueKey>,
    pub(crate) flights: BTreeMap<UnitKey, Flight>,
    /// How many live slots each unit fills.
    pub(crate) unit_members: BTreeMap<UnitKey, u32>,
    /// The sub-assets each unit emitted the last time it loaded, for as
    /// long as the unit has live slots: a request for any other label of
    /// that file can be refused without loading the file again. Each
    /// labelled path maps to the types it was emitted as, with their names.
    pub(crate) unit_labels: BTreeMap<UnitKey, EmittedLabels>,
    /// Slots that failed the moment they were requested.
    pub(crate) notices: Vec<HandleId>,
    /// A batch of watched files waiting for a lane to look at them.
    pub(crate) poll: Option<Vec<PollItem>>,
    next_seq: u64,
    /// Loads being executed right now, on any thread.
    pub(crate) running: usize,
    pub(crate) shutdown: bool,
}

impl Registry {
    /// The live entry for `id`, if the id is current.
    pub(crate) fn entry(&self, id: HandleId) -> Option<&Entry> {
        self.entries
            .get(id.index as usize)
            .filter(|entry| entry.occupied && entry.generation == id.generation)
    }

    /// Mutable access to the live entry for `id`.
    pub(crate) fn entry_mut(&mut self, id: HandleId) -> Option<&mut Entry> {
        self.entries
            .get_mut(id.index as usize)
            .filter(|entry| entry.occupied && entry.generation == id.generation)
    }

    /// Whether any strong handle to `id` exists.
    pub(crate) fn is_referenced(&self, id: HandleId) -> bool {
        self.entry(id)
            .is_some_and(|entry| entry.weak.strong_count() > 0)
    }

    /// The loader for the file at `path`, optionally restricted to those
    /// producing `type_id`: one that lists the file's extension — the
    /// longest extension first, so `scene.json` beats `json` — else one
    /// that takes any extension. Later registrations win.
    fn find_loader(&self, path: &AssetPath, type_id: Option<TypeId>) -> Option<u32> {
        let eligible = || {
            self.loaders
                .iter()
                .enumerate()
                .rev()
                .filter(move |(_, loader)| {
                    type_id.is_none_or(|wanted| loader.asset_type() == wanted)
                })
        };
        path.extensions()
            .find_map(|extension| {
                eligible().find(|(_, loader)| {
                    loader
                        .extensions()
                        .iter()
                        .any(|listed| listed.eq_ignore_ascii_case(extension))
                })
            })
            .or_else(|| eligible().find(|(_, loader)| loader.extensions().is_empty()))
            .and_then(|(index, _)| u32::try_from(index).ok())
    }

    /// The loader a slot for `path` of type `type_id` is filled by: a
    /// sub-asset by whichever loader reads the file, the file's own asset
    /// by a loader of its type.
    fn loader_for_slot(&self, path: &AssetPath, type_id: TypeId) -> Option<u32> {
        if path.label().is_some() {
            self.find_loader(path, None)
        } else {
            self.find_loader(path, Some(type_id))
        }
    }

    /// Create a slot and its first strong reference.
    pub(crate) fn allocate(
        &mut self,
        drops: &Arc<DropQueue>,
        path: AssetPath,
        type_id: TypeId,
        type_name: &'static str,
        phase: Phase,
        unit: Option<UnitKey>,
    ) -> Arc<StrongRef> {
        let index = self.free.pop().unwrap_or_else(|| {
            self.entries.push(Entry {
                generation: 0,
                occupied: false,
                weak: Weak::new(),
                path: AssetPath::default(),
                type_id,
                type_name,
                phase: Phase::Pending,
                unit: None,
            });
            u32::try_from(self.entries.len() - 1).unwrap_or(u32::MAX)
        });
        let generation = self
            .entries
            .get(index as usize)
            .map_or(0, |entry| entry.generation);
        let strong = StrongRef::new(HandleId { index, generation }, drops);
        if !path.is_empty() {
            self.by_key.insert((path.clone(), type_id), index);
        }
        if let Some(unit) = &unit {
            *self.unit_members.entry(unit.clone()).or_insert(0) += 1;
        }
        self.entries
            .get_mut(index as usize)
            .map(|entry| {
                *entry = Entry {
                    generation,
                    occupied: true,
                    weak: Arc::downgrade(&strong),
                    path,
                    type_id,
                    type_name,
                    phase,
                    unit,
                };
            })
            .unwrap_or_default();
        strong
    }

    /// A strong reference to an existing slot: the one its handles share,
    /// or a new one when every handle had been dropped. Callers keep the
    /// module's rule for the slot (see the module documentation).
    fn strong(&mut self, index: u32, drops: &Arc<DropQueue>) -> Option<Arc<StrongRef>> {
        let entry = self.entries.get_mut(index as usize)?;
        if let Some(strong) = entry.weak.upgrade() {
            return Some(strong);
        }
        let strong = StrongRef::new(
            HandleId {
                index,
                generation: entry.generation,
            },
            drops,
        );
        entry.weak = Arc::downgrade(&strong);
        Some(strong)
    }

    /// Retire a slot: its id stops resolving and its index may be reused.
    pub(crate) fn remove(&mut self, id: HandleId) -> Option<Removed> {
        let entry = self.entry_mut(id)?;
        entry.occupied = false;
        entry.generation = entry.generation.wrapping_add(1);
        entry.weak = Weak::new();
        entry.phase = Phase::Pending;
        let path = core::mem::take(&mut entry.path);
        let type_id = entry.type_id;
        let unit = entry.unit.take();
        self.free.push(id.index);
        if !path.is_empty() {
            self.by_key.remove(&(path.clone(), type_id));
        }
        let mut orphaned = false;
        if let Some(unit) = &unit {
            let left = self.unit_members.get_mut(unit).map_or(0, |members| {
                *members = members.saturating_sub(1);
                *members
            });
            if left == 0 {
                self.unit_members.remove(unit);
                self.unit_labels.remove(unit);
                orphaned = true;
            }
        }
        Some(Removed {
            path,
            type_id,
            unit,
            orphaned,
        })
    }

    /// How many loads are waiting to start.
    pub(crate) fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Whether `unit` has a load waiting to start.
    pub(crate) fn is_queued(&self, unit: &UnitKey) -> bool {
        self.queued.contains_key(unit)
    }

    /// Queue one load.
    fn push_task(
        &mut self,
        unit: UnitKey,
        loader: Arc<dyn ErasedLoader>,
        priority: Priority,
        reload: Option<u64>,
        cancel: Arc<AtomicBool>,
    ) {
        self.next_seq += 1;
        let key = (Reverse(priority), self.next_seq);
        self.queued.insert(unit.clone(), key);
        self.queue.insert(
            key,
            Task {
                unit,
                loader,
                priority,
                seq: self.next_seq,
                reload,
                cancel,
            },
        );
    }

    /// Take the queued load of `unit` out of the queue.
    pub(crate) fn unqueue(&mut self, unit: &UnitKey) -> Option<Task> {
        let key = self.queued.remove(unit)?;
        self.queue.remove(&key)
    }

    /// Give the queued load of `unit` exactly `priority`. It keeps its
    /// place among loads of that priority by when it was first queued.
    pub(crate) fn set_queued_priority(&mut self, unit: &UnitKey, priority: Priority) {
        if let Some(mut task) = self.unqueue(unit) {
            task.priority = priority;
            let key = (Reverse(priority), task.seq);
            self.queued.insert(unit.clone(), key);
            self.queue.insert(key, task);
        }
    }

    /// Raise the queued load of `unit` to `priority` if that is higher.
    pub(crate) fn raise(&mut self, unit: &UnitKey, priority: Priority) {
        if self
            .queued
            .get(unit)
            .is_some_and(|(Reverse(current), _)| *current < priority)
        {
            self.set_queued_priority(unit, priority);
        }
    }

    /// Make `id` wait for `unit`, starting the unit's load if it is not
    /// already under way, and lift a load that is still queued to
    /// `priority`. Returns whether a task was queued.
    pub(crate) fn attach(&mut self, unit: &UnitKey, id: HandleId, priority: Priority) -> bool {
        if let Some(flight) = self.flights.get_mut(unit) {
            if !flight.waiters.contains(&id) {
                flight.waiters.push(id);
            }
            self.raise(unit, priority);
            return false;
        }
        let Some(loader) = self.loaders.get(unit.loader as usize).cloned() else {
            return false;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.flights.insert(
            unit.clone(),
            Flight {
                waiters: vec![id],
                again: None,
                reload: false,
                cancel: Arc::clone(&cancel),
            },
        );
        self.push_task(unit.clone(), loader, priority, None, cancel);
        true
    }

    /// Re-establish the rule that a wanted `Pending` slot is a waiter of a
    /// flight, for a slot somebody has just taken a reference to:
    ///
    /// - `Pending`: join its unit's flight, or start one if the earlier
    ///   load was dropped while nobody wanted it; raise a queued load to
    ///   `priority`.
    /// - `Failed(Cancelled)`: a cancelled load says nothing about the
    ///   file, so the slot goes back to `Pending` and loads.
    /// - `Failed(NoLoader)`: look for a loader again, in case one has
    ///   been registered since.
    /// - `Ready`, or failed for a reason of the file's own: nothing; a
    ///   failed file is retried by `reload` or when it changes.
    ///
    /// Returns whether a task was queued.
    pub(crate) fn ensure_load(&mut self, id: HandleId, priority: Priority) -> bool {
        /// What the slot needs, decided before anything is changed.
        enum Need {
            Join(UnitKey),
            LoadAgain(UnitKey),
            FindLoader(AssetPath, TypeId),
            Nothing,
        }
        let need = match self.entry(id) {
            Some(entry) => match (&entry.phase, &entry.unit) {
                (Phase::Pending, Some(unit)) => Need::Join(unit.clone()),
                (Phase::Failed(AssetError::Cancelled { .. }), Some(unit)) => {
                    Need::LoadAgain(unit.clone())
                }
                (Phase::Failed(AssetError::NoLoader { .. }), None) => {
                    Need::FindLoader(entry.path.clone(), entry.type_id)
                }
                _ => Need::Nothing,
            },
            None => Need::Nothing,
        };
        let unit = match need {
            Need::Nothing => return false,
            Need::Join(unit) => unit,
            Need::LoadAgain(unit) => {
                self.entry_mut(id)
                    .into_iter()
                    .for_each(|entry| entry.phase = Phase::Pending);
                unit
            }
            Need::FindLoader(path, type_id) => {
                let Some(loader) = self.loader_for_slot(&path, type_id) else {
                    return false;
                };
                let unit = UnitKey {
                    path: path.without_label(),
                    loader,
                };
                *self.unit_members.entry(unit.clone()).or_insert(0) += 1;
                self.entry_mut(id).into_iter().for_each(|entry| {
                    entry.unit = Some(unit.clone());
                    entry.phase = Phase::Pending;
                });
                unit
            }
        };
        self.attach(&unit, id, priority)
    }

    /// Give failed slots of the file `path` whose unit is not in
    /// `recorded` — loads that were cancelled or never ran, so nothing
    /// is on record to reload — a fresh load. Returns how many units
    /// were queued.
    pub(crate) fn retry_unrecorded(
        &mut self,
        path: &str,
        recorded: impl Fn(&UnitKey) -> bool,
    ) -> usize {
        let stuck: Vec<(HandleId, UnitKey)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.occupied
                    && entry.path.path() == path
                    && matches!(entry.phase, Phase::Failed(_))
            })
            .filter_map(|(index, entry)| {
                let unit = entry.unit.clone().filter(|unit| !recorded(unit))?;
                let id = HandleId {
                    index: u32::try_from(index).ok()?,
                    generation: entry.generation,
                };
                Some((id, unit))
            })
            .collect();
        let mut queued = 0;
        for (id, unit) in stuck {
            self.entry_mut(id)
                .into_iter()
                .for_each(|entry| entry.phase = Phase::Pending);
            queued += usize::from(self.attach(&unit, id, Priority::NORMAL));
        }
        queued
    }

    /// Queue a reload of `unit` in reload wave `epoch`. When the unit is
    /// already in flight the reload runs once that flight has been
    /// applied. Returns whether a task was queued now.
    pub(crate) fn queue_reload(
        &mut self,
        unit: &UnitKey,
        loader: &Arc<dyn ErasedLoader>,
        priority: Priority,
        epoch: u64,
    ) -> bool {
        if let Some(flight) = self.flights.get_mut(unit) {
            flight.again = Some(epoch);
            return false;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.flights.insert(
            unit.clone(),
            Flight {
                waiters: Vec::new(),
                again: None,
                reload: true,
                cancel: Arc::clone(&cancel),
            },
        );
        self.push_task(
            unit.clone(),
            Arc::clone(loader),
            priority,
            Some(epoch),
            cancel,
        );
        true
    }

    /// Find or create the slot for `path`, making sure a load is behind
    /// it. Returns the slot's strong reference, its asset type, and
    /// whether a task was queued.
    fn request(
        &mut self,
        drops: &Arc<DropQueue>,
        path: &AssetPath,
        wanted: &Wanted,
        priority: Priority,
    ) -> (Arc<StrongRef>, TypeId, bool) {
        // An untyped request learns its type from the loader; a typed one
        // looks its slot up before it looks for a loader at all.
        let mut loader = None;
        let (type_id, type_name) = match wanted {
            Wanted::Typed { type_id, type_name } => (*type_id, *type_name),
            Wanted::ByExtension => {
                loader = self.find_loader(path, None);
                loader
                    .and_then(|index| self.loaders.get(index as usize))
                    .map_or((TypeId::of::<()>(), "any"), |found| {
                        (found.asset_type(), found.asset_type_name())
                    })
            }
        };
        if let Some(index) = self.by_key.get(&(path.clone(), type_id)).copied()
            && let Some(strong) = self.strong(index, drops)
        {
            let queued = self.ensure_load(strong.id, priority);
            return (strong, type_id, queued);
        }
        if matches!(wanted, Wanted::Typed { .. }) {
            loader = self.loader_for_slot(path, type_id);
        }
        let refuse = |registry: &mut Self, error: AssetError| {
            let strong = registry.allocate(
                drops,
                path.clone(),
                type_id,
                type_name,
                Phase::Failed(error),
                None,
            );
            registry.notices.push(strong.id);
            (strong, type_id, false)
        };
        let Some(loader) = loader else {
            return refuse(
                self,
                AssetError::NoLoader {
                    path: path.to_string(),
                    type_name,
                },
            );
        };
        let unit = UnitKey {
            path: path.without_label(),
            loader,
        };
        // A label the file is known not to hold, or to hold as another
        // type, is refused without loading the file again.
        if let Some(label) = path.label()
            && !self.flights.contains_key(&unit)
            && let Some(known) = self.unit_labels.get(&unit)
        {
            let emitted = known.get(path).map_or(&[][..], Vec::as_slice);
            if !emitted.iter().any(|(emitted, _)| *emitted == type_id) {
                let error = match emitted.first() {
                    Some((_, found)) => AssetError::WrongType {
                        path: path.to_string(),
                        expected: type_name,
                        found,
                    },
                    None => AssetError::MissingLabel {
                        path: unit.path.to_string(),
                        label: label.to_string(),
                    },
                };
                return refuse(self, error);
            }
        }
        let strong = self.allocate(
            drops,
            path.clone(),
            type_id,
            type_name,
            Phase::Pending,
            Some(unit.clone()),
        );
        let queued = self.attach(&unit, strong.id, priority);
        (strong, type_id, queued)
    }

    /// Take the most urgent queued load. A first load nobody is waiting
    /// for any more is returned already cancelled.
    fn pop(&mut self) -> Option<Task> {
        if self.shutdown {
            return None;
        }
        let (_, task) = self.queue.pop_first()?;
        self.queued.remove(&task.unit);
        if task.reload.is_none() {
            let wanted = self
                .flights
                .get(&task.unit)
                .is_some_and(|flight| flight.waiters.iter().any(|id| self.is_referenced(*id)));
            if !wanted {
                task.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.running += 1;
        Some(task)
    }

    /// Tell every load in flight to stop: the server is going away.
    pub(crate) fn cancel_flights(&self) {
        for flight in self.flights.values() {
            flight.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Slots that break the rule this module is built on: referenced,
    /// `Pending`, and not a waiter of any flight. Always empty; tests
    /// assert it.
    #[cfg(test)]
    pub(crate) fn stranded(&self) -> Vec<String> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.occupied && matches!(entry.phase, Phase::Pending))
            .filter(|(_, entry)| entry.weak.strong_count() > 0)
            .filter_map(|(index, entry)| {
                let id = HandleId {
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    generation: entry.generation,
                };
                let waiting = self
                    .flights
                    .values()
                    .any(|flight| flight.waiters.contains(&id));
                (!waiting).then(|| entry.path.to_string())
            })
            .collect()
    }
}

/// Everything shared between the server and its workers.
pub(crate) struct Shared {
    pub(crate) registry: Mutex<Registry>,
    /// Signalled when a load is queued or the server shuts down.
    pub(crate) work: Condvar,
    pub(crate) results: Mutex<Vec<UnitOutput>>,
    /// Signalled when a result is pushed.
    pub(crate) done: Condvar,
    pub(crate) drops: Arc<DropQueue>,
    /// The last batch of watched files a lane finished looking at.
    pub(crate) polled: Mutex<Option<Vec<PollItem>>>,
    vfs: Mutex<Arc<Vfs>>,
    cache: Mutex<Option<Arc<ArtifactCache>>>,
}

impl Shared {
    /// Fresh shared state with nothing mounted and no loaders.
    pub(crate) fn new() -> Self {
        Self {
            registry: Mutex::new(Registry::default()),
            work: Condvar::new(),
            results: Mutex::new(Vec::new()),
            done: Condvar::new(),
            drops: Arc::new(DropQueue::default()),
            polled: Mutex::new(None),
            vfs: Mutex::new(Arc::new(Vfs::new())),
            cache: Mutex::new(None),
        }
    }

    /// The current file system snapshot.
    pub(crate) fn vfs(&self) -> Arc<Vfs> {
        Arc::clone(&lock(&self.vfs))
    }

    /// Change the file system: later loads see the change, loads in
    /// progress keep the snapshot they started with. When nothing holds
    /// a snapshot the change is made in place, so a run of small edits
    /// costs no more than the edits themselves.
    pub(crate) fn edit_vfs(&self, edit: impl FnOnce(&mut Vfs)) {
        let mut current = lock(&self.vfs);
        if let Some(vfs) = Arc::get_mut(&mut current) {
            edit(vfs);
        } else {
            let mut next = Vfs::clone(&current);
            edit(&mut next);
            *current = Arc::new(next);
        }
    }

    /// The artefact cache loaders use, if one is set.
    pub(crate) fn artifact_cache(&self) -> Option<Arc<ArtifactCache>> {
        lock(&self.cache).clone()
    }

    /// Set or clear the artefact cache.
    pub(crate) fn set_artifact_cache(&self, cache: Option<Arc<ArtifactCache>>) {
        *lock(&self.cache) = cache;
    }

    /// Find or create the slot for `path` as a `T`.
    pub(crate) fn acquire<T: Asset>(&self, path: &AssetPath, priority: Priority) -> Handle<T> {
        let wanted = Wanted::Typed {
            type_id: TypeId::of::<T>(),
            type_name: core::any::type_name::<T>(),
        };
        let (strong, _, queued) =
            lock(&self.registry).request(&self.drops, path, &wanted, priority);
        if queued {
            self.work.notify_one();
        }
        Handle::from_strong(strong)
    }

    /// Find or create the slot for the file at `path`, typed by whichever
    /// loader handles its extension.
    pub(crate) fn acquire_untyped(&self, path: &AssetPath, priority: Priority) -> UntypedHandle {
        let (strong, type_id, queued) = lock(&self.registry).request(
            &self.drops,
            &path.without_label(),
            &Wanted::ByExtension,
            priority,
        );
        if queued {
            self.work.notify_one();
        }
        UntypedHandle::from_strong(strong, type_id)
    }

    /// Find or create the slot for the sub-asset `path` during the load
    /// of `owner` — the unit in flight, which is the file itself or a
    /// file loading it directly. The slot becomes a waiter of that
    /// flight, so when the load is applied it is filled or, if the label
    /// was never emitted, failed.
    pub(crate) fn acquire_labeled<T: Asset>(&self, owner: &UnitKey, path: AssetPath) -> Handle<T> {
        let type_id = TypeId::of::<T>();
        let mut registry = lock(&self.registry);
        let existing = registry.by_key.get(&(path.clone(), type_id)).copied();
        let strong = match existing.and_then(|index| registry.strong(index, &self.drops)) {
            Some(strong) => strong,
            None => registry.allocate(
                &self.drops,
                path,
                type_id,
                core::any::type_name::<T>(),
                Phase::Pending,
                Some(owner.clone()),
            ),
        };
        let id = strong.id;
        // A slot whose own file is being loaded separately is left to
        // that load. Any other pending slot — or cancelled one: a cancel
        // says nothing about the file — is this flight's to resolve, the
        // flight running right now, so the rule holds without a new load.
        let loading_elsewhere = registry
            .entry(id)
            .and_then(|entry| entry.unit.as_ref())
            .is_some_and(|unit| unit != owner && registry.flights.contains_key(unit));
        let adopt = !loading_elsewhere && registry.flights.contains_key(owner);
        registry
            .entry_mut(id)
            .filter(|entry| {
                adopt && matches!(entry.phase, Phase::Failed(AssetError::Cancelled { .. }))
            })
            .into_iter()
            .for_each(|entry| entry.phase = Phase::Pending);
        let pending = adopt
            && registry
                .entry(id)
                .is_some_and(|entry| matches!(entry.phase, Phase::Pending));
        registry
            .flights
            .get_mut(owner)
            .filter(|flight| pending && !flight.waiters.contains(&id))
            .into_iter()
            .for_each(|flight| flight.waiters.push(id));
        Handle::from_strong(strong)
    }

    /// A handle to the slot for `path` as a `T`, without starting any
    /// load: `None` when there is no such slot, or when every handle to
    /// it has been dropped.
    pub(crate) fn existing<T: Asset>(&self, path: &AssetPath) -> Option<Handle<T>> {
        let mut registry = lock(&self.registry);
        let index = registry
            .by_key
            .get(&(path.clone(), TypeId::of::<T>()))
            .copied()?;
        registry.strong(index, &self.drops).map(Handle::from_strong)
    }

    /// A strong reference to the live slot `id` when it holds a `T`,
    /// with a load behind it if it needs one.
    pub(crate) fn revive<T: Asset>(&self, id: HandleId) -> Option<Handle<T>> {
        let mut registry = lock(&self.registry);
        registry
            .entry(id)
            .filter(|entry| entry.type_id == TypeId::of::<T>())?;
        let strong = registry.strong(id.index, &self.drops)?;
        let queued = registry.ensure_load(id, Priority::NORMAL);
        drop(registry);
        if queued {
            self.work.notify_one();
        }
        Some(Handle::from_strong(strong))
    }

    /// The loader that makes a `T` from the file at `path`, with its index.
    pub(crate) fn loader_for<T: Asset>(
        &self,
        path: &AssetPath,
    ) -> Option<(u32, Arc<dyn ErasedLoader>)> {
        let registry = lock(&self.registry);
        let index = registry.find_loader(path, Some(TypeId::of::<T>()))?;
        let loader = registry.loaders.get(index as usize)?;
        Some((index, Arc::clone(loader)))
    }

    /// Take the most urgent queued load, if any.
    pub(crate) fn pop_task(&self) -> Option<Task> {
        lock(&self.registry).pop()
    }

    /// Block until there is something for a lane to do, then take it.
    /// `None` at shutdown. A waiting poll goes first: it is short, and
    /// loads must not starve it.
    pub(crate) fn wait_for_work(&self) -> Option<Work> {
        let mut registry = lock(&self.registry);
        loop {
            if registry.shutdown {
                return None;
            }
            if let Some(batch) = registry.poll.take() {
                return Some(Work::Poll(batch));
            }
            if let Some(task) = registry.pop() {
                return Some(Work::Load(task));
            }
            registry = self
                .work
                .wait(registry)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Look up the current fingerprint of every file in `batch` and leave
    /// the batch where the main thread collects it. A source that panics
    /// leaves the files it was not asked about reading as unchanged.
    pub(crate) fn run_poll(&self, mut batch: Vec<PollItem>) {
        let vfs = self.vfs();
        let looked = catch_unwind(AssertUnwindSafe(|| {
            for item in &mut batch {
                item.now = vfs.fingerprint(&item.file);
            }
        }));
        if looked.is_err() {
            renew_diag::error!(
                target: "renew-assets",
                "a source panicked while watched files were being checked"
            );
        }
        *lock(&self.polled) = Some(batch);
    }

    /// Run one load to completion and hand its result to the main thread.
    ///
    /// A loader must not panic, but one that does must not take the lane
    /// — or the caller of a blocking load — with it: every asset still
    /// queued would then wait forever. The panic is contained here and
    /// reported as that file's failure. (Where panics abort the process,
    /// as in the workspace's release profile, there is nothing to
    /// contain: a panicking loader ends the program.)
    pub(crate) fn run(self: &Arc<Self>, task: &Task) {
        let mut files = Vec::new();
        let outcome = catch_unwind(AssertUnwindSafe(|| self.execute(task, &mut files)))
            .unwrap_or_else(|_| {
                Outcome::Failed(AssetError::LoaderPanicked {
                    path: task.unit.path.path().to_string(),
                    loader: task.loader.name(),
                })
            });
        self.deliver(UnitOutput {
            unit: task.unit.clone(),
            loader: Arc::clone(&task.loader),
            priority: task.priority,
            reload: task.reload,
            outcome,
            files,
        });
    }

    /// Hand a finished load to the main thread and stop counting it as
    /// running.
    fn deliver(&self, output: UnitOutput) {
        // Push before clearing `running`, so a waiter that sees nothing
        // running and nothing queued can trust the results are all in.
        lock(&self.results).push(output);
        {
            let mut registry = lock(&self.registry);
            registry.running = registry.running.saturating_sub(1);
        }
        // A blocked caller decides whether to wait while holding the
        // results lock, looking at both the results and `running`. Taking
        // that lock once more before notifying puts this wake-up after
        // its decision: it either saw the final state or is already
        // waiting — never in between, where the wake-up would be lost.
        drop(lock(&self.results));
        self.done.notify_all();
    }

    /// Read the unit's file and run its loader. Every file read is noted
    /// in `files` as it is read, so the record survives a loader that
    /// fails or panics and the file can still be watched and reloaded.
    fn execute(
        self: &Arc<Self>,
        task: &Task,
        files: &mut Vec<(String, Option<Fingerprint>)>,
    ) -> Outcome {
        let path = task.unit.path.path();
        if task.cancel.load(Ordering::Relaxed) {
            return Outcome::Cancelled;
        }
        let vfs = self.vfs();
        // Fingerprint first: a write that lands during the read then
        // shows up as a change at the next poll instead of being missed.
        files.push((path.to_string(), vfs.fingerprint(path)));
        let read = match task.loader.read_limit() {
            Some(limit) => vfs.read_range(path, 0, limit),
            None => vfs.read(path),
        };
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) => return Outcome::Failed(error.into()),
        };
        let mut ctx = LoadContext {
            shared: self,
            unit: &task.unit,
            owner: &task.unit,
            vfs,
            priority: task.priority,
            cancel: &task.cancel,
            loader_name: task.loader.name(),
            loader_version: task.loader.version(),
            depth: 0,
            dependencies: Vec::new(),
            files,
            labeled: Vec::new(),
        };
        let loaded = task.loader.load(bytes, &mut ctx);
        let LoadContext {
            dependencies,
            labeled,
            ..
        } = ctx;
        match loaded {
            Ok(root) => Outcome::Loaded(LoadedUnit {
                root,
                labeled,
                dependencies,
            }),
            Err(error) => Outcome::Failed(AssetError::Loader {
                path: path.to_string(),
                loader: task.loader.name(),
                error: Arc::from(error),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Text;

    fn unit(loader: u32) -> UnitKey {
        UnitKey {
            path: AssetPath::new("a.txt"),
            loader,
        }
    }

    #[test]
    fn a_unit_whose_loader_is_unknown_starts_nothing() {
        let mut registry = Registry::default();
        let id = HandleId {
            index: 0,
            generation: 0,
        };
        assert!(!registry.attach(&unit(5), id, Priority::NORMAL));
        assert!(registry.flights.is_empty());
        assert_eq!(registry.queue_len(), 0);
        // And asking for a load of a slot that does not exist does nothing.
        assert!(!registry.ensure_load(id, Priority::NORMAL));
    }

    #[test]
    fn a_stopped_registry_hands_out_no_more_work() {
        let shared = Shared::new();
        lock(&shared.registry).shutdown = true;
        assert!(lock(&shared.registry).pop().is_none());
        assert!(shared.pop_task().is_none());
        assert!(shared.wait_for_work().is_none());
    }

    #[test]
    fn an_untyped_request_for_a_file_no_loader_takes_fails_as_any() {
        let shared = Shared::new();
        let handle = shared.acquire_untyped(&AssetPath::new("odd.zzz"), Priority::NORMAL);
        let registry = lock(&shared.registry);
        let phase = &registry.entry(handle.id()).expect("slot").phase;
        assert!(
            matches!(
                phase,
                Phase::Failed(AssetError::NoLoader {
                    type_name: "any",
                    ..
                })
            ),
            "an untyped request is named `any`"
        );
        drop(registry);
        assert!(
            shared
                .existing::<Text>(&AssetPath::new("odd.zzz"))
                .is_none()
        );
    }
}
