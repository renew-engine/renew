//! The asset server: the one object a game talks to.

use core::any::{Any, TypeId};
use core::ops::Bound;
use core::sync::atomic::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, MutexGuard};

use crate::background::Background;
use crate::error::{AssetError, AssetEvent, LoadState, Priority};
use crate::handle::{Handle, HandleId, UntypedHandle};
use crate::identity::{ArtifactCache, AssetId, Manifest};
use crate::loader::{Asset, AssetLoader, BytesLoader, ErasedLoader, ErasedValue, TextLoader};
use crate::path::AssetPath;
use crate::shared::{
    EmittedLabels, Labeled, LoadedUnit, Outcome, Phase, PollItem, Registry, Shared, UnitKey,
    UnitOutput,
};
use crate::source::{AssetSource, lock};
use crate::vfs::{Fingerprint, Vfs};

/// How an [`AssetServer`] behaves.
#[derive(Clone, Debug)]
pub struct AssetServerConfig {
    /// Threads that load in the background, at most 64 (a larger number
    /// is treated as 64). With 0, loads run inside
    /// [`AssetServer::update`], at most
    /// [`AssetServerConfig::inline_loads_per_update`] files per call.
    /// These lanes are the server's own: a game that also runs a job
    /// pool should size the two together.
    pub background_threads: usize,
    /// Files loaded per `update()` when there are no background threads.
    pub inline_loads_per_update: usize,
    /// Bytes of loaded assets to stay under. With `None`, an asset is
    /// unloaded as soon as nothing references it. With a budget, assets
    /// nothing references stay cached — a later load of the same path is
    /// free — and the least recently released are unloaded only while the
    /// total is over the budget.
    pub memory_budget: Option<usize>,
    /// Whether `update()` polls loaded files for changes.
    pub hot_reload: bool,
    /// About how many watched files are checked per `update()` when hot
    /// reload is on (whole assets at a time, so slightly more). With
    /// background threads the check itself runs on a load lane, one
    /// round at a time.
    pub watch_files_per_update: usize,
    /// Whether an asset is reloaded when an asset it holds a *handle* to
    /// reloads. Off by default: the handle already sees the new value.
    /// Assets that read a changed *file* always reload.
    pub reload_handle_dependents: bool,
    /// How many updates an asset nothing references is kept before it is
    /// unloaded, when there is no memory budget. A short delay stops a
    /// scene change from unloading what the next scene is about to ask
    /// for. 0 unloads at the next update.
    pub unload_delay_updates: u32,
    /// The most finished loads and unloads one `update()` applies; the
    /// rest wait for the next call. 0 means no limit. Every unload counts:
    /// a released handle, an unload delay running out, an eviction to
    /// stay within the memory budget. Unloads are not held back behind
    /// loads: expired delays go first and released handles take turns
    /// with finished loads. A limit keeps one frame from paying for a
    /// whole level arriving or leaving at once; blocking calls ignore it.
    pub max_applies_per_update: usize,
}

impl Default for AssetServerConfig {
    fn default() -> Self {
        Self {
            background_threads: 2,
            inline_loads_per_update: 4,
            memory_budget: None,
            hot_reload: false,
            watch_files_per_update: 64,
            reload_handle_dependents: false,
            unload_delay_updates: 0,
            max_applies_per_update: 0,
        }
    }
}

impl AssetServerConfig {
    /// A configuration with no background threads: every load runs inside
    /// `update()` or a blocking call. For tools, tests and minimal builds.
    #[must_use]
    pub fn inline() -> Self {
        Self {
            background_threads: 0,
            ..Self::default()
        }
    }
}

/// A set of loads tracked together, for a loading screen or a level's
/// lifetime. The group keeps its members alive until it is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(u32);

/// Options for one load request.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadOptions {
    /// How urgently the load should run.
    pub priority: Priority,
    /// A group to add the asset to.
    pub group: Option<GroupId>,
}

impl LoadOptions {
    /// Default options at `priority`.
    #[must_use]
    pub fn priority(priority: Priority) -> Self {
        Self {
            priority,
            group: None,
        }
    }

    /// Default options, tracked by `group`.
    #[must_use]
    pub fn in_group(group: GroupId) -> Self {
        Self {
            priority: Priority::NORMAL,
            group: Some(group),
        }
    }
}

/// How far a set of loads has come. Dependencies are counted as they are
/// discovered, so `total` can grow while loading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadProgress {
    /// Assets in the set, dependencies included.
    pub total: usize,
    /// Assets whose value is available.
    pub loaded: usize,
    /// Assets whose load failed.
    pub failed: usize,
}

impl LoadProgress {
    /// Assets still queued or loading.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.total
            .saturating_sub(self.loaded)
            .saturating_sub(self.failed)
    }

    /// Whether nothing is still loading. Failed assets count as finished.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.pending() == 0
    }

    /// Finished share of the set, 0.0 to 1.0; 1.0 for an empty set. Counts
    /// that do not add up (more finished than `total`, as a hand-built
    /// value may hold) give 1.0, never more and never an overflow.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        let finished = self.loaded.saturating_add(self.failed);
        if self.total == 0 || finished >= self.total {
            1.0
        } else {
            // Counts of assets: far below the range where f32 loses whole
            // numbers.
            #[allow(clippy::cast_precision_loss)]
            let fraction = finished as f32 / self.total as f32;
            fraction
        }
    }
}

/// Counts and bytes for one asset type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeStats {
    /// The Rust type name of the asset type.
    pub type_name: &'static str,
    /// Slots of this type, loaded or not.
    pub count: usize,
    /// Slots of this type that hold a value.
    pub loaded: usize,
    /// Bytes held by this type's values.
    pub bytes: usize,
}

/// A snapshot of what the server holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssetStats {
    /// Slots known to the server.
    pub total_count: usize,
    /// Slots that hold a value.
    pub loaded_count: usize,
    /// Bytes held by all values.
    pub total_bytes: usize,
    /// The configured budget, if any.
    pub budget: Option<usize>,
    /// Loaded assets nothing references (kept only under a budget).
    pub unreferenced_count: usize,
    /// Bytes held by those assets.
    pub unreferenced_bytes: usize,
    /// Loads waiting to start.
    pub queued: usize,
    /// Loads running right now.
    pub running: usize,
    /// One row per asset type, ordered by type name.
    pub per_type: Vec<TypeStats>,
}

/// One asset the server knows, for debug views and tools.
#[derive(Clone, Debug)]
pub struct AssetInfo {
    /// The asset's slot.
    pub id: HandleId,
    /// Its virtual path (empty for assets made at runtime).
    pub path: AssetPath,
    /// The Rust type name of its asset type.
    pub type_name: &'static str,
    /// Where it is in its life.
    pub state: LoadState,
    /// Bytes its value holds, 0 while not loaded.
    pub bytes: usize,
    /// Whether any strong handle refers to it.
    pub referenced: bool,
    /// How many times its value has been replaced.
    pub version: u32,
}

/// A cloneable, thread-safe way to request assets without access to the
/// [`AssetServer`] itself — for gameplay jobs or a network thread. The
/// handles it returns are the same handles the server gives out; their
/// values still appear only through the server, after its `update()`.
/// Once the server is dropped, requests are never fulfilled.
#[derive(Clone)]
pub struct AssetRequester {
    shared: Arc<Shared>,
}

impl core::fmt::Debug for AssetRequester {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AssetRequester").finish_non_exhaustive()
    }
}

impl AssetRequester {
    /// Request the asset at `path` as a `T`; see [`AssetServer::load`].
    pub fn load<T: Asset>(&self, path: impl Into<AssetPath>) -> Handle<T> {
        self.shared.acquire::<T>(&path.into(), Priority::NORMAL)
    }

    /// [`AssetRequester::load`] at a chosen priority.
    pub fn load_with_priority<T: Asset>(
        &self,
        path: impl Into<AssetPath>,
        priority: Priority,
    ) -> Handle<T> {
        self.shared.acquire::<T>(&path.into(), priority)
    }

    /// Request the file at `path` with whichever loader handles its
    /// extension.
    pub fn load_untyped(&self, path: impl Into<AssetPath>, priority: Priority) -> UntypedHandle {
        self.shared.acquire_untyped(&path.into(), priority)
    }
}

/// The main thread's half of one asset slot: the value itself.
#[derive(Default)]
struct Slot {
    generation: u32,
    value: Option<Box<dyn Any + Send + Sync>>,
    bytes: usize,
    /// Everything this asset needs, kept alive for as long as it lives.
    dependencies: Vec<UntypedHandle>,
    /// How many times the value has been replaced.
    version: u32,
    /// The update at which the last handle was dropped.
    released_at: u64,
    /// The type of the value, while there is one.
    type_id: Option<TypeId>,
}

/// The members of a load group: in the order they were added, and as a
/// set so that adding one twice is cheap to notice.
#[derive(Default)]
struct Group {
    handles: Vec<UntypedHandle>,
    ids: BTreeSet<HandleId>,
}

/// What the server remembers about a loaded file, to reload it.
struct UnitInfo {
    loader: Arc<dyn ErasedLoader>,
    priority: Priority,
    /// Every file the load read, with the fingerprint it had.
    files: Vec<(Arc<str>, Option<Fingerprint>)>,
    /// The last reload wave this unit took part in.
    epoch: u64,
}

/// Things to drop once the registry lock is released: asset values run
/// arbitrary `Drop` code and can be large.
#[derive(Default)]
struct Graveyard {
    values: Vec<Box<dyn Any + Send + Sync>>,
    handles: Vec<UntypedHandle>,
}

/// Loads assets, owns them, and hands out handles.
///
/// One server per game, owned by the main thread. Requests return at
/// once; [`AssetServer::update`], called once a frame, is where finished
/// loads become visible, unused assets are unloaded and changed files
/// are noticed. Nothing here blocks on I/O except the calls documented
/// as blocking.
pub struct AssetServer {
    shared: Arc<Shared>,
    config: AssetServerConfig,
    slots: Vec<Slot>,
    units: BTreeMap<UnitKey, UnitInfo>,
    events: Vec<AssetEvent>,
    groups: BTreeMap<u32, Group>,
    next_group: u32,
    memory_used: usize,
    tick: u64,
    reload_epoch: u64,
    watch_cursor: Option<UnitKey>,
    manifest: Manifest,
    /// Stand-in values per asset type, for assets that are not loaded.
    placeholders: BTreeMap<TypeId, UntypedHandle>,
    /// Unreferenced assets waiting out the unload delay.
    lingering: Vec<HandleId>,
    /// Loaded assets nothing references, kept as a cache under a budget.
    cached: BTreeSet<HandleId>,
    /// The slots holding a value of each type, for [`AssetServer::iter`].
    typed: BTreeMap<TypeId, BTreeSet<u32>>,
    /// Finished loads and dropped handles taken from the lanes but not
    /// applied yet, when an update's limit was reached.
    backlog: std::collections::VecDeque<UnitOutput>,
    backlog_drops: std::collections::VecDeque<HandleId>,
    /// Whether a batch of watched files is out with a lane.
    poll_outstanding: bool,
    /// The batch allocation, kept between rounds.
    poll_spare: Vec<PollItem>,
    // Declared last, so dropped last: the lanes are stopped and joined
    // after the server's own state has gone.
    background: Option<Background>,
}

impl core::fmt::Debug for AssetServer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AssetServer")
            .field("config", &self.config)
            .field("memory_used", &self.memory_used)
            .field("watched_files", &self.units.len())
            .finish_non_exhaustive()
    }
}

impl AssetServer {
    /// Create a server and start its background threads. The built-in
    /// [`Bytes`](crate::Bytes) and [`Text`](crate::Text) loaders are
    /// registered; nothing is mounted.
    ///
    /// # Errors
    ///
    /// [`AssetError::Workers`] when the background threads cannot start.
    pub fn new(config: AssetServerConfig) -> Result<Self, AssetError> {
        let shared = Arc::new(Shared::new());
        {
            let mut registry = lock(&shared.registry);
            registry.loaders.push(Arc::new(TextLoader));
            registry.loaders.push(Arc::new(BytesLoader));
        }
        let background = if config.background_threads > 0 {
            Some(Background::start(&shared, config.background_threads)?)
        } else {
            None
        };
        Ok(Self {
            shared,
            config,
            slots: Vec::new(),
            units: BTreeMap::new(),
            events: Vec::new(),
            groups: BTreeMap::new(),
            next_group: 0,
            memory_used: 0,
            tick: 0,
            reload_epoch: 0,
            watch_cursor: None,
            manifest: Manifest::new(),
            placeholders: BTreeMap::new(),
            lingering: Vec::new(),
            cached: BTreeSet::new(),
            typed: BTreeMap::new(),
            backlog: std::collections::VecDeque::new(),
            backlog_drops: std::collections::VecDeque::new(),
            poll_outstanding: false,
            poll_spare: Vec::new(),
            background,
        })
    }

    /// The configuration in use.
    #[must_use]
    pub fn config(&self) -> &AssetServerConfig {
        &self.config
    }

    // ---- sources -------------------------------------------------------

    /// Mount `source` under the virtual folder `mount_point` (`""` for
    /// the root). Higher `priority` wins when several mounts hold the
    /// same path; a mount with the same `name` is replaced.
    pub fn mount(&self, name: &str, mount_point: &str, priority: i32, source: impl AssetSource) {
        self.shared
            .edit_vfs(|vfs| vfs.mount(name, mount_point, priority, source));
    }

    /// Mount `source` above everything mounted so far — a patch or a mod
    /// whose files replace the base game's.
    pub fn mount_overlay(&self, name: &str, mount_point: &str, source: impl AssetSource) {
        self.shared.edit_vfs(|vfs| {
            let priority = vfs.highest_priority().saturating_add(1);
            vfs.mount(name, mount_point, priority, source);
        });
    }

    /// Make the mount called `mount` remove `path` from the mounts beneath
    /// it; see [`Vfs::hide`]. Returns whether there is such a mount.
    // The effect is the point; the result is a courtesy.
    #[allow(clippy::must_use_candidate)]
    pub fn hide(&self, mount: &str, path: &str) -> bool {
        let mut hidden = false;
        self.shared.edit_vfs(|vfs| hidden = vfs.hide(mount, path));
        hidden
    }

    /// [`AssetServer::hide`] for many paths in one step: a patch's whole
    /// list of removed files. Returns whether there is such a mount.
    // The effect is the point; the result is a courtesy.
    #[allow(clippy::must_use_candidate)]
    pub fn hide_all<P: AsRef<str>>(&self, mount: &str, paths: impl IntoIterator<Item = P>) -> bool {
        let mut hidden = false;
        self.shared
            .edit_vfs(|vfs| hidden = vfs.hide_all(mount, paths));
        hidden
    }

    /// Remove the mount called `name`. Assets already loaded from it stay
    /// loaded. Returns whether there was such a mount.
    // The effect is the point; the result is a courtesy.
    #[allow(clippy::must_use_candidate)]
    pub fn unmount(&self, name: &str) -> bool {
        let mut removed = false;
        self.shared.edit_vfs(|vfs| removed = vfs.unmount(name));
        removed
    }

    /// A snapshot of the virtual file system, for listing and globbing.
    #[must_use]
    pub fn vfs(&self) -> Arc<Vfs> {
        self.shared.vfs()
    }

    // ---- loaders -------------------------------------------------------

    /// Register a loader. When two loaders claim the same type and
    /// extension, the one registered last is used.
    pub fn register_loader(&self, loader: impl AssetLoader) {
        lock(&self.shared.registry).loaders.push(Arc::new(loader));
    }

    /// A handle for requesting assets from other threads.
    #[must_use]
    pub fn requester(&self) -> AssetRequester {
        AssetRequester {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Set the cache that `LoadContext::cached` uses, or clear it.
    pub fn set_artifact_cache(&self, cache: Option<Arc<ArtifactCache>>) {
        self.shared.set_artifact_cache(cache);
    }

    // ---- requesting ----------------------------------------------------

    /// Request the asset at `path` as a `T`. Returns at once; the value
    /// appears after a later [`AssetServer::update`]. Requesting a path
    /// that is loaded or loading returns a handle to the same asset.
    pub fn load<T: Asset>(&self, path: impl Into<AssetPath>) -> Handle<T> {
        self.shared.acquire::<T>(&path.into(), Priority::NORMAL)
    }

    /// [`AssetServer::load`] with a priority and, optionally, a group.
    pub fn load_with<T: Asset>(
        &mut self,
        path: impl Into<AssetPath>,
        options: LoadOptions,
    ) -> Handle<T> {
        let handle = self.shared.acquire::<T>(&path.into(), options.priority);
        self.track(options.group, handle.untyped());
        handle
    }

    /// Request the file at `path` with whichever loader handles its
    /// extension. A label in `path` is ignored.
    pub fn load_untyped(
        &mut self,
        path: impl Into<AssetPath>,
        options: LoadOptions,
    ) -> UntypedHandle {
        let handle = self.shared.acquire_untyped(&path.into(), options.priority);
        self.track(options.group, handle.clone());
        handle
    }

    /// Request every file matching `pattern` (see [`Glob`](crate::Glob)),
    /// each with the loader for its extension. Finding the matches lists
    /// the mounted sources on the calling thread — walking a large loose
    /// directory takes a moment, so call this at a loading boundary, not
    /// every frame.
    ///
    /// # Errors
    ///
    /// [`AssetError::Glob`] when the pattern does not compile.
    pub fn load_glob(
        &mut self,
        pattern: &str,
        options: LoadOptions,
    ) -> Result<Vec<UntypedHandle>, AssetError> {
        let paths = self.shared.vfs().glob(pattern)?;
        Ok(paths
            .iter()
            .map(|path| self.load_untyped(AssetPath::from_file(path), options))
            .collect())
    }

    /// Load the asset at `path` and everything it depends on, blocking
    /// until done. Other queued loads may be run on the calling thread
    /// meanwhile. For tools, tests and start-up — not for a frame.
    ///
    /// # Errors
    ///
    /// The [`AssetError`] that stopped the asset or one of its
    /// dependencies from loading.
    pub fn load_sync<T: Asset>(
        &mut self,
        path: impl Into<AssetPath>,
    ) -> Result<Handle<T>, AssetError> {
        let path = path.into();
        let handle = self.shared.acquire::<T>(&path, Priority::CRITICAL);
        let id = handle.id();
        self.block_until(|server| {
            // The asset may be waiting on loads someone else queued at a
            // lower priority; a blocked caller outranks all of them.
            server.raise_waiting(id, Priority::CRITICAL);
            !server.state_with_dependencies(id).is_loading()
        });
        match self.state_with_dependencies(id) {
            LoadState::Loaded => Ok(handle),
            LoadState::Failed(error) => Err(error),
            LoadState::Loading | LoadState::NotLoaded => Err(AssetError::Stalled {
                path: path.to_string(),
            }),
        }
    }

    /// Request the asset the manifest lists under `id`.
    ///
    /// # Errors
    ///
    /// [`AssetError::UnknownId`] when the manifest has no such id.
    pub fn load_by_id<T: Asset>(&self, id: AssetId) -> Result<Handle<T>, AssetError> {
        let path = self
            .manifest
            .path_of(id)
            .ok_or(AssetError::UnknownId { id })?;
        Ok(self.load::<T>(AssetPath::from_file(path)))
    }

    /// [`AssetServer::load_by_id`] with options. When `options.group` is
    /// set, everything the manifest lists as a dependency of `id`,
    /// directly or indirectly, is requested into that group straight
    /// away — so the whole tree loads in parallel instead of one level
    /// per loader run.
    ///
    /// # Errors
    ///
    /// [`AssetError::UnknownId`] when the manifest has no such id.
    pub fn load_by_id_with<T: Asset>(
        &mut self,
        id: AssetId,
        options: LoadOptions,
    ) -> Result<Handle<T>, AssetError> {
        let path = self
            .manifest
            .path_of(id)
            .ok_or(AssetError::UnknownId { id })?
            .to_string();
        if options.group.is_some() {
            let needed: Vec<String> = self
                .manifest
                .transitive_dependencies(id)
                .into_iter()
                .filter_map(|dependency| self.manifest.path_of(dependency))
                .map(str::to_string)
                .collect();
            for dependency in needed {
                self.load_untyped(AssetPath::from_file(&dependency), options);
            }
        }
        Ok(self.load_with::<T>(AssetPath::from_file(&path), options))
    }

    /// Request every asset the manifest labels `tag`, each with the
    /// loader for its extension.
    pub fn load_tagged(&mut self, tag: &str, options: LoadOptions) -> Vec<UntypedHandle> {
        let paths: Vec<String> = self
            .manifest
            .tagged(tag)
            .into_iter()
            .filter_map(|id| self.manifest.path_of(id))
            .map(str::to_string)
            .collect();
        paths
            .into_iter()
            .map(|path| self.load_untyped(AssetPath::from_file(&path), options))
            .collect()
    }

    /// Add a value made at runtime. It has no path, is never reloaded,
    /// and lives until its last handle is dropped.
    pub fn add<T: Asset>(&mut self, value: T) -> Handle<T> {
        let shared = Arc::clone(&self.shared);
        let mut grave = Graveyard::default();
        let strong = {
            let mut registry = lock(&shared.registry);
            let strong = registry.allocate(
                &shared.drops,
                AssetPath::default(),
                TypeId::of::<T>(),
                core::any::type_name::<T>(),
                Phase::Ready,
                None,
            );
            self.install(
                strong.id,
                ErasedValue::new(value),
                Vec::new(),
                &AssetPath::default(),
                &mut grave,
            );
            strong
        };
        Handle::from_strong(strong)
    }

    /// Replace the value behind `handle` in place. Every handle to the
    /// asset sees the new value; a `Reloaded` event is emitted (`Loaded`
    /// when the asset had no value yet).
    pub fn insert<T: Asset>(&mut self, handle: &Handle<T>, value: T) {
        let shared = Arc::clone(&self.shared);
        let mut grave = Graveyard::default();
        {
            let mut registry = lock(&shared.registry);
            let path = registry
                .entry_mut(handle.id())
                .map(|entry| {
                    entry.phase = Phase::Ready;
                    entry.path.clone()
                })
                .unwrap_or_default();
            let dependencies = self
                .slots
                .get_mut(handle.id().index as usize)
                .map(|slot| core::mem::take(&mut slot.dependencies))
                .unwrap_or_default();
            self.install(
                handle.id(),
                ErasedValue::new(value),
                dependencies,
                &path,
                &mut grave,
            );
        }
    }

    // ---- reading -------------------------------------------------------

    /// The asset behind `handle`, once it is loaded. The reference is
    /// valid until the next call that takes the server mutably.
    #[must_use]
    pub fn get<T: Asset>(&self, handle: &Handle<T>) -> Option<&T> {
        self.get_by_id(handle.id())
    }

    /// Use `placeholder` wherever a `T` is asked for through
    /// [`AssetServer::get_or_placeholder`] and is not loaded: a checkered
    /// texture, a unit cube, silence. The server keeps it alive.
    pub fn set_placeholder<T: Asset>(&mut self, placeholder: &Handle<T>) {
        self.placeholders
            .insert(TypeId::of::<T>(), placeholder.untyped());
    }

    /// The asset behind `handle`, or the placeholder for `T` while the
    /// asset is loading or has failed. `None` only when neither exists.
    #[must_use]
    pub fn get_or_placeholder<T: Asset>(&self, handle: &Handle<T>) -> Option<&T> {
        self.get(handle).or_else(|| {
            let placeholder = self.placeholders.get(&TypeId::of::<T>())?;
            self.get_by_id(placeholder.id())
        })
    }

    /// Mutable access to the asset behind `handle`. Changing it emits no
    /// event and does not re-measure its size; use [`AssetServer::insert`]
    /// when others must be told or the size changes.
    #[must_use]
    pub fn get_mut<T: Asset>(&mut self, handle: &Handle<T>) -> Option<&mut T> {
        let id = handle.id();
        self.slots
            .get_mut(id.index as usize)
            .filter(|slot| slot.generation == id.generation)?
            .value
            .as_mut()?
            .downcast_mut::<T>()
    }

    /// The asset in slot `id` as a `T`: `None` when the id is stale, the
    /// asset is not loaded, or it is of another type. Accepts weak
    /// handles and raw ids.
    #[must_use]
    pub fn get_by_id<T: Asset>(&self, id: impl Into<HandleId>) -> Option<&T> {
        let id = id.into();
        self.slots
            .get(id.index as usize)
            .filter(|slot| slot.generation == id.generation)?
            .value
            .as_ref()?
            .downcast_ref::<T>()
    }

    /// Every loaded asset of type `T` with its id, in slot order — for a
    /// system that mirrors one asset type elsewhere (GPU uploads, a
    /// browser panel) without tracking events.
    pub fn iter<T: Asset>(&self) -> impl Iterator<Item = (HandleId, &T)> {
        self.typed
            .get(&TypeId::of::<T>())
            .into_iter()
            .flatten()
            .filter_map(|index| {
                let slot = self.slots.get(*index as usize)?;
                let value = slot.value.as_ref()?.downcast_ref::<T>()?;
                let id = HandleId {
                    index: *index,
                    generation: slot.generation,
                };
                Some((id, value))
            })
    }

    /// Where the asset is in its life.
    #[must_use]
    pub fn state(&self, id: impl Into<HandleId>) -> LoadState {
        let registry = lock(&self.shared.registry);
        registry
            .entry(id.into())
            .map_or(LoadState::NotLoaded, |entry| state_of(&entry.phase))
    }

    /// The combined state of the asset and everything it depends on,
    /// directly or indirectly: `Loaded` only when all of it is.
    #[must_use]
    pub fn state_with_dependencies(&self, id: impl Into<HandleId>) -> LoadState {
        let id = id.into();
        let registry = lock(&self.shared.registry);
        let Some(root) = registry.entry(id) else {
            return LoadState::NotLoaded;
        };
        if !matches!(root.phase, Phase::Ready) {
            return state_of(&root.phase);
        }
        let mut loading = false;
        let mut seen = BTreeSet::from([id]);
        let mut pending = vec![id];
        while let Some((next, entry)) = pending
            .pop()
            .and_then(|next| Some((next, registry.entry(next)?)))
        {
            match &entry.phase {
                Phase::Pending => loading = true,
                Phase::Failed(error) => {
                    return LoadState::Failed(AssetError::Dependency {
                        path: root.path.to_string(),
                        dependency: entry.path.to_string(),
                        error: Box::new(error.clone()),
                    });
                }
                Phase::Ready => {
                    for dependency in self.dependencies_of(next) {
                        if seen.insert(dependency.id()) {
                            pending.push(dependency.id());
                        }
                    }
                }
            }
        }
        if loading {
            LoadState::Loading
        } else {
            LoadState::Loaded
        }
    }

    /// Raise to `priority` every queued load that the asset in slot `id`
    /// is still waiting on: its own, and those of its dependencies.
    fn raise_waiting(&self, id: HandleId, priority: Priority) {
        let mut registry = lock(&self.shared.registry);
        let mut seen = BTreeSet::from([id]);
        let mut pending = vec![id];
        while let Some((next, entry)) = pending
            .pop()
            .and_then(|next| Some((next, registry.entry(next)?)))
        {
            match (&entry.phase, entry.unit.clone()) {
                (Phase::Pending, Some(unit)) => registry.raise(&unit, priority),
                (Phase::Ready, _) => {
                    for dependency in self.dependencies_of(next) {
                        if seen.insert(dependency.id()) {
                            pending.push(dependency.id());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether the asset and all of its dependencies are loaded.
    #[must_use]
    pub fn is_loaded_with_dependencies(&self, id: impl Into<HandleId>) -> bool {
        self.state_with_dependencies(id).is_loaded()
    }

    /// The path the asset was loaded from; `None` for a stale id. Assets
    /// made at runtime have an empty path.
    #[must_use]
    pub fn path_of(&self, id: impl Into<HandleId>) -> Option<AssetPath> {
        lock(&self.shared.registry)
            .entry(id.into())
            .map(|entry| entry.path.clone())
    }

    /// A handle to the `T` at `path`, if the server already knows it:
    /// loaded, loading, or failed. Never starts a load — not even for an
    /// asset whose load was cancelled (its handle reports that) or dropped
    /// while nobody wanted it (`None`); [`AssetServer::load`] does that.
    #[must_use]
    pub fn handle_for<T: Asset>(&self, path: impl Into<AssetPath>) -> Option<Handle<T>> {
        self.shared.existing::<T>(&path.into())
    }

    /// A strong handle from a weak one, when the asset still exists and
    /// is a `T`.
    #[must_use]
    pub fn upgrade<T: Asset>(&self, weak: crate::WeakHandle<T>) -> Option<Handle<T>> {
        self.shared.revive::<T>(weak.id())
    }

    /// How many times the asset's value has been replaced since it was
    /// first loaded. Compare against a remembered value to notice a
    /// reload without draining events.
    #[must_use]
    pub fn version(&self, id: impl Into<HandleId>) -> u32 {
        let id = id.into();
        self.slots
            .get(id.index as usize)
            .filter(|slot| slot.generation == id.generation)
            .map_or(0, |slot| slot.version)
    }

    /// The assets the one in slot `id` depends on, as recorded by its
    /// loader (and, for a file's root asset, its sub-assets).
    #[must_use]
    pub fn dependencies_of(&self, id: impl Into<HandleId>) -> &[UntypedHandle] {
        let id = id.into();
        self.slots
            .get(id.index as usize)
            .filter(|slot| slot.generation == id.generation)
            .map_or(&[], |slot| slot.dependencies.as_slice())
    }

    // ---- the frame -----------------------------------------------------

    /// The once-a-frame poll. Makes finished loads visible, unloads
    /// assets nothing references, checks some watched files for changes
    /// when hot reload is on, and enforces the memory budget. With
    /// background threads configured it touches no file at all: loads
    /// and the look at watched files both happen on the load lanes.
    pub fn update(&mut self) {
        self.tick += 1;
        if self.background.is_none() {
            for _ in 0..self.config.inline_loads_per_update {
                let Some(task) = self.shared.pop_task() else {
                    break;
                };
                self.shared.run(&task);
            }
        }
        // One allowance covers every load and unload this call applies.
        // Unloads whose delay ran out go first, and released assets take
        // turns with finished loads, so what a scene change lets go of is
        // given back while the next scene arrives, not after it.
        let mut left = match self.config.max_applies_per_update {
            0 => usize::MAX,
            limit => limit,
        };
        self.expire_lingering(&mut left);
        self.pump(&mut left);
        if self.config.hot_reload {
            let limit = self.config.watch_files_per_update;
            if self.background.is_some() {
                self.poll_in_background(limit);
            } else {
                self.poll_watched(limit);
            }
        }
        self.enforce_budget(&mut left);
    }

    /// Everything that has happened since the last drain, oldest first.
    pub fn drain_events(&mut self) -> impl Iterator<Item = AssetEvent> + '_ {
        self.events.drain(..)
    }

    /// Whether no load is queued, running or waiting to be applied.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        let quiet = {
            let registry = lock(&self.shared.registry);
            registry.queue_len() == 0 && registry.running == 0
        };
        quiet
            && self.backlog.is_empty()
            && self.backlog_drops.is_empty()
            && lock(&self.shared.results).is_empty()
    }

    /// Block until every requested load, and every load those start, has
    /// finished and been applied. For tools, tests and start-up.
    pub fn wait_until_idle(&mut self) {
        self.block_until(Self::is_idle);
        self.pump(&mut unlimited());
    }

    // ---- priorities, cancellation, groups ------------------------------

    /// Change the priority of a load that has not started yet.
    pub fn set_priority(&mut self, id: impl Into<HandleId>, priority: Priority) {
        let mut registry = lock(&self.shared.registry);
        let Some(unit) = registry
            .entry(id.into())
            .and_then(|entry| entry.unit.clone())
        else {
            return;
        };
        registry.set_queued_priority(&unit, priority);
    }

    /// Give up on a load that has not finished. The asset becomes
    /// `Failed` with [`AssetError::Cancelled`]; a load that has not
    /// started is removed from the queue, one that is running is told to
    /// stop. (Dropping every handle to a queued asset cancels it too.)
    pub fn cancel(&mut self, id: impl Into<HandleId>) {
        let id = id.into();
        let mut registry = lock(&self.shared.registry);
        let Some(entry) = registry.entry_mut(id) else {
            return;
        };
        if !matches!(entry.phase, Phase::Pending) {
            return;
        }
        let error = AssetError::Cancelled {
            path: entry.path.to_string(),
        };
        entry.phase = Phase::Failed(error.clone());
        let event = AssetEvent::Failed {
            id,
            type_id: entry.type_id,
            path: entry.path.clone(),
            error,
        };
        entry
            .unit
            .clone()
            .into_iter()
            .for_each(|unit| abandon(&mut registry, &unit, id));
        drop(registry);
        self.events.push(event);
    }

    /// Start a new, empty group.
    pub fn create_group(&mut self) -> GroupId {
        self.next_group += 1;
        self.groups.insert(self.next_group, Group::default());
        GroupId(self.next_group)
    }

    /// Add an asset to a group, which then keeps it alive.
    pub fn add_to_group(&mut self, group: GroupId, handle: UntypedHandle) {
        self.track(Some(group), handle);
    }

    /// How far the group's assets and their dependencies have come.
    #[must_use]
    pub fn group_progress(&self, group: GroupId) -> LoadProgress {
        let Some(members) = self.groups.get(&group.0) else {
            return LoadProgress::default();
        };
        self.progress(members.handles.iter().map(UntypedHandle::id))
    }

    /// How far the given assets and their dependencies have come.
    #[must_use]
    pub fn progress(&self, ids: impl IntoIterator<Item = HandleId>) -> LoadProgress {
        let registry = lock(&self.shared.registry);
        let mut progress = LoadProgress::default();
        let mut seen = BTreeSet::new();
        let mut pending: Vec<HandleId> = ids.into_iter().collect();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(entry) = registry.entry(id) else {
                continue;
            };
            progress.total += 1;
            match entry.phase {
                Phase::Pending => {}
                Phase::Failed(_) => progress.failed += 1,
                Phase::Ready => {
                    progress.loaded += 1;
                    pending.extend(self.dependencies_of(id).iter().map(UntypedHandle::id));
                }
            }
        }
        progress
    }

    /// Cancel every load in the group that has not finished. The group
    /// still exists and still holds its members.
    pub fn cancel_group(&mut self, group: GroupId) {
        let ids: Vec<HandleId> = self
            .groups
            .get(&group.0)
            .map(|members| members.handles.iter().map(UntypedHandle::id).collect())
            .unwrap_or_default();
        for id in ids {
            self.cancel(id);
        }
    }

    /// End the group: its members are no longer kept alive by it.
    pub fn release_group(&mut self, group: GroupId) {
        self.groups.remove(&group.0);
    }

    // ---- hot reload ----------------------------------------------------

    /// Reload every asset that came from, or read, the file at `path`,
    /// whether or not it changed — including assets whose load of it
    /// failed, was cancelled or panicked. `path` names a file and is
    /// taken whole: a `#` in it is part of the name, not a label.
    /// Returns how many files were queued for loading.
    pub fn reload(&mut self, path: &str) -> usize {
        let path = AssetPath::from_file(path);
        let units: Vec<UnitKey> = self
            .units
            .iter()
            .filter(|(_, info)| info.files.iter().any(|(file, _)| &**file == path.path()))
            .map(|(unit, _)| unit.clone())
            .collect();
        let reloaded = self.start_reload_wave(&units);
        // A load that never ran left nothing on record to reload; its
        // failed slots are simply loaded again.
        let retried = {
            let units = &self.units;
            // A record with no files is a load that never read anything:
            // nothing is on record for it either.
            lock(&self.shared.registry).retry_unrecorded(path.path(), |unit| {
                units.get(unit).is_some_and(|info| !info.files.is_empty())
            })
        };
        if retried > 0 {
            self.shared.work.notify_all();
        }
        reloaded + retried
    }

    /// Check every watched file for changes now, on the calling thread,
    /// regardless of the per-update limit — a tool's or a "reload" key's
    /// call. Returns how many files were queued for reloading.
    pub fn check_for_changes(&mut self) -> usize {
        self.poll_watched(usize::MAX)
    }

    // ---- memory --------------------------------------------------------

    /// Bytes held by all loaded assets, as their types report it.
    #[must_use]
    pub fn memory_used(&self) -> usize {
        self.memory_used
    }

    /// Change the memory budget. Removing the budget unloads everything
    /// that was only being kept as a cache.
    pub fn set_memory_budget(&mut self, budget: Option<usize>) {
        self.config.memory_budget = budget;
        if budget.is_none() {
            self.trim();
        } else {
            self.enforce_budget(&mut unlimited());
        }
    }

    /// Unload every asset nothing references, whatever the budget says.
    /// Returns how many were unloaded.
    pub fn trim(&mut self) -> usize {
        self.pump(&mut unlimited());
        self.evict_unreferenced(None, &mut unlimited())
    }

    /// Counts and bytes, overall and per asset type.
    #[must_use]
    pub fn stats(&self) -> AssetStats {
        let registry = lock(&self.shared.registry);
        let mut stats = AssetStats {
            budget: self.config.memory_budget,
            queued: registry.queue_len(),
            running: registry.running,
            ..AssetStats::default()
        };
        let mut per_type: BTreeMap<&'static str, TypeStats> = BTreeMap::new();
        for (index, entry) in registry.entries.iter().enumerate() {
            if !entry.occupied {
                continue;
            }
            let slot = self
                .slots
                .get(index)
                .filter(|slot| slot.generation == entry.generation && slot.value.is_some());
            let row = per_type.entry(entry.type_name).or_insert(TypeStats {
                type_name: entry.type_name,
                count: 0,
                loaded: 0,
                bytes: 0,
            });
            row.count += 1;
            stats.total_count += 1;
            if let Some(slot) = slot {
                row.loaded += 1;
                row.bytes += slot.bytes;
                stats.loaded_count += 1;
                stats.total_bytes += slot.bytes;
                if entry.weak.strong_count() == 0 {
                    stats.unreferenced_count += 1;
                    stats.unreferenced_bytes += slot.bytes;
                }
            }
        }
        stats.per_type = per_type.into_values().collect();
        stats
    }

    /// Every asset the server knows, in slot order — for a debug overlay
    /// or a tool. Allocates; not for every frame of a shipping game.
    #[must_use]
    pub fn assets(&self) -> Vec<AssetInfo> {
        let registry = lock(&self.shared.registry);
        registry
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.occupied)
            .map(|(index, entry)| {
                let slot = self
                    .slots
                    .get(index)
                    .filter(|slot| slot.generation == entry.generation);
                AssetInfo {
                    id: HandleId {
                        index: u32::try_from(index).unwrap_or(u32::MAX),
                        generation: entry.generation,
                    },
                    path: entry.path.clone(),
                    type_name: entry.type_name,
                    state: state_of(&entry.phase),
                    bytes: slot.map_or(0, |slot| slot.bytes),
                    referenced: entry.weak.strong_count() > 0,
                    version: slot.map_or(0, |slot| slot.version),
                }
            })
            .collect()
    }

    // ---- identity ------------------------------------------------------

    /// Replace the manifest that [`AssetServer::load_by_id`] resolves
    /// through.
    pub fn set_manifest(&mut self, manifest: Manifest) {
        self.manifest = manifest;
    }

    /// Read a manifest's text form from the virtual file system and lay
    /// it over the current manifest ([`Manifest::merge`]). Blocks on the
    /// read; meant for start-up and for when a mod is mounted.
    ///
    /// # Errors
    ///
    /// An [`AssetError`] naming the path when the file cannot be read, is
    /// not UTF-8, or does not parse.
    pub fn read_manifest(&mut self, path: &str) -> Result<(), AssetError> {
        let bytes = self.shared.vfs().read(path)?;
        let text = String::from_utf8(bytes).map_err(|_| AssetError::Manifest {
            line: 0,
            detail: format!("`{path}` is not UTF-8"),
        })?;
        self.manifest.merge(&Manifest::parse(&text)?);
        Ok(())
    }

    /// The manifest in use.
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The current manifest extended with every file the server has
    /// loaded: each gets an id (kept if it already had one) and the list
    /// of files it depends on — by handle or by reading them.
    #[must_use]
    pub fn export_manifest(&self) -> Manifest {
        let mut manifest = self.manifest.clone();
        let registry = lock(&self.shared.registry);
        let mut needs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (index, entry) in registry.entries.iter().enumerate() {
            if !entry.occupied || entry.path.is_empty() {
                continue;
            }
            let file = entry.path.path().to_string();
            let list = needs.entry(file.clone()).or_default();
            let id = HandleId {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                generation: entry.generation,
            };
            for dependency in self.dependencies_of(id) {
                if let Some(other) = registry.entry(dependency.id())
                    && !other.path.is_empty()
                    && other.path.path() != file
                {
                    list.insert(other.path.path().to_string());
                }
            }
            if let Some(info) = entry.unit.as_ref().and_then(|unit| self.units.get(unit)) {
                list.extend(info.files.iter().skip(1).map(|(read, _)| read.to_string()));
            }
        }
        for (file, dependencies) in &needs {
            let id = manifest.assign(file);
            let ids: Vec<AssetId> = dependencies
                .iter()
                .map(|dependency| manifest.assign(dependency))
                .collect();
            manifest.set_dependencies(id, &ids);
        }
        manifest
    }

    /// Slots that are wanted and waiting with no load behind them. The
    /// load state machine keeps this empty; tests assert that it is.
    #[cfg(test)]
    pub(crate) fn stranded(&self) -> Vec<String> {
        lock(&self.shared.registry).stranded()
    }

    // ---- internals -----------------------------------------------------

    /// Add `handle` to `group`, when there is such a group.
    fn track(&mut self, group: Option<GroupId>, handle: UntypedHandle) {
        if let Some(members) = group.and_then(|group| self.groups.get_mut(&group.0))
            && members.ids.insert(handle.id())
        {
            members.handles.push(handle);
        }
    }

    /// Apply what the workers and dropped handles have reported, taking
    /// one from `left` for each finished load and each dropped handle;
    /// what does not fit stays in the backlog for the next call. Pass
    /// `usize::MAX` for no limit.
    fn pump(&mut self, left: &mut usize) {
        loop {
            self.backlog
                .extend(core::mem::take(&mut *lock(&self.shared.results)));
            self.backlog_drops.extend(self.shared.drops.take());
            let notices = core::mem::take(&mut lock(&self.shared.registry).notices);
            if self.backlog.is_empty() && self.backlog_drops.is_empty() && notices.is_empty() {
                break;
            }
            if !notices.is_empty() {
                let registry = lock(&self.shared.registry);
                for id in notices {
                    if let Some(entry) = registry.entry(id)
                        && let Phase::Failed(error) = &entry.phase
                    {
                        renew_diag::warn!(target: "renew-assets", "{error}");
                        self.events.push(AssetEvent::Failed {
                            id,
                            type_id: entry.type_id,
                            path: entry.path.clone(),
                            error: error.clone(),
                        });
                    }
                }
            }
            // Released handles and finished loads take turns, so under a
            // limit neither a level arriving nor one leaving holds the
            // other back.
            while *left > 0 && !(self.backlog.is_empty() && self.backlog_drops.is_empty()) {
                if let Some(id) = self.backlog_drops.pop_front() {
                    self.release(id);
                    *left -= 1;
                }
                if *left > 0
                    && let Some(output) = self.backlog.pop_front()
                {
                    self.apply(output);
                    *left -= 1;
                }
            }
            if *left == 0 {
                break;
            }
        }
    }

    /// Run until `done`, applying results as they arrive and helping
    /// with queued loads on this thread. Gives up when nothing is queued
    /// or running that could change the answer.
    fn block_until(&mut self, done: impl Fn(&Self) -> bool) {
        loop {
            self.pump(&mut unlimited());
            if done(self) {
                return;
            }
            if let Some(task) = self.shared.pop_task() {
                self.shared.run(&task);
                continue;
            }
            let results = lock(&self.shared.results);
            // Workers push their result before they stop counting as
            // running, so with this lock held "nothing running, nothing
            // queued, no results" means nothing more will arrive.
            let idle = results.is_empty();
            let stalled = idle && {
                let registry = lock(&self.shared.registry);
                registry.running == 0 && registry.queue_len() == 0
            };
            if stalled {
                return;
            }
            // Results already in are applied at once; otherwise wait for
            // a lane to report one.
            let waited = idle.then(|| {
                self.shared
                    .done
                    .wait(results)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            drop(waited);
        }
    }

    /// Put `value` into slot `id`, replacing what was there, and record
    /// the event. The registry entry must already say `Ready`.
    fn install(
        &mut self,
        id: HandleId,
        value: ErasedValue,
        dependencies: Vec<UntypedHandle>,
        path: &AssetPath,
        grave: &mut Graveyard,
    ) {
        let index = id.index as usize;
        if self.slots.len() <= index {
            self.slots.resize_with(index + 1, Slot::default);
        }
        // The slot exists: the table was just grown to hold it.
        let mut unused = Slot::default();
        let slot = self.slots.get_mut(index).unwrap_or(&mut unused);
        if slot.generation != id.generation {
            // A retired slot was emptied and unindexed by `evict`.
            grave.values.extend(slot.value.take());
            self.memory_used = self.memory_used.saturating_sub(slot.bytes);
            *slot = Slot {
                generation: id.generation,
                ..Slot::default()
            };
        }
        slot.type_id = Some(value.type_id);
        self.typed
            .entry(value.type_id)
            .or_default()
            .insert(id.index);
        let reloaded = slot.value.is_some();
        grave.values.extend(slot.value.replace(value.value));
        grave
            .handles
            .extend(core::mem::replace(&mut slot.dependencies, dependencies));
        self.memory_used = self.memory_used.saturating_sub(slot.bytes) + value.bytes;
        slot.bytes = value.bytes;
        let (type_id, path) = (value.type_id, path.clone());
        self.events.push(if reloaded {
            slot.version = slot.version.wrapping_add(1);
            AssetEvent::Reloaded { id, type_id, path }
        } else {
            AssetEvent::Loaded { id, type_id, path }
        });
    }

    /// Take one finished load and make its results visible.
    fn apply(&mut self, output: UnitOutput) {
        let UnitOutput {
            unit,
            loader,
            priority,
            reload,
            outcome,
            files,
        } = output;
        let shared = Arc::clone(&self.shared);
        let mut grave = Graveyard::default();
        let mut installed: Vec<HandleId> = Vec::new();
        let mut registry = lock(&shared.registry);

        let flight = registry.flights.remove(&unit);
        let (waiters, again, told_to_stop) = flight.map_or((Vec::new(), None, false), |flight| {
            (
                flight.waiters,
                flight.again,
                flight.cancel.load(Ordering::Relaxed),
            )
        });
        match outcome {
            // A load that was skipped or told to stop has no verdict on
            // the file. Anyone who started waiting in the meantime gets a
            // fresh load.
            Outcome::Cancelled => self.requeue(&mut registry, &unit, &waiters, priority),
            Outcome::Failed(_) if told_to_stop => {
                self.requeue(&mut registry, &unit, &waiters, priority);
            }
            Outcome::Failed(error) => {
                renew_diag::warn!(target: "renew-assets", "{error}");
                // A failed reload leaves loaded values alone, but the
                // file's root asset is told about it.
                let root = reload
                    .is_some()
                    .then(|| (unit.path.clone(), loader.asset_type()));
                self.apply_failure(&mut registry, &waiters, root, &error);
            }
            Outcome::Loaded(loaded) => {
                installed = self.apply_loaded(
                    &mut registry,
                    &unit,
                    reload.is_some(),
                    waiters,
                    loaded,
                    &mut grave,
                );
            }
        }

        // Remember what was read, so the file can be watched and reloaded.
        let mut outdated = false;
        let known = self.units.contains_key(&unit);
        if registry.unit_members.contains_key(&unit) && (known || !files.is_empty()) {
            // A load that read nothing (it was cancelled before it ran)
            // leaves no record: `reload` then treats it as never run.
            let epoch = reload.unwrap_or(0);
            let info = self.units.entry(unit.clone()).or_insert_with(|| UnitInfo {
                loader: Arc::clone(&loader),
                priority,
                files: Vec::new(),
                epoch,
            });
            // A load that only filled waiting slots (a sub-asset asked
            // for later) may have read newer files than the values
            // already loaded were made from. Its fingerprints must not
            // replace the record — that would hide the change from hot
            // reload for good. The record stays and a reload brings
            // everything from this file up to date.
            outdated = known
                && reload.is_none()
                && files.iter().any(|(file, now)| {
                    info.files
                        .iter()
                        .any(|(have, seen)| **have == **file && seen != now)
                });
            if !files.is_empty() && !outdated {
                info.files = files
                    .into_iter()
                    .map(|(file, fingerprint)| (Arc::from(file), fingerprint))
                    .collect();
            }
            info.epoch = info.epoch.max(epoch);
        } else {
            self.units.remove(&unit);
        }
        // A reload asked for while this load was under way runs now,
        // provided anything is still left to reload.
        if let Some(epoch) = again
            && registry.unit_members.contains_key(&unit)
            && registry.queue_reload(&unit, &loader, priority, epoch)
        {
            shared.work.notify_one();
        }
        drop(registry);
        drop(grave);

        if outdated {
            self.start_reload_wave(core::slice::from_ref(&unit));
        }
        if let Some(epoch) = reload
            && self.config.reload_handle_dependents
            && !installed.is_empty()
        {
            self.reload_dependents(&unit, &installed, epoch);
        }
    }

    /// A load failed: every slot still waiting for it fails with `error`.
    /// `root` names the file's root slot when this was a reload; it is
    /// told too, and keeps its value if it has one.
    fn apply_failure(
        &mut self,
        registry: &mut MutexGuard<'_, Registry>,
        waiters: &[HandleId],
        root: Option<(AssetPath, TypeId)>,
        error: &AssetError,
    ) {
        let mut report: Vec<HandleId> = waiters
            .iter()
            .copied()
            .filter(|id| is_pending(registry, *id))
            .collect();
        if let Some(root_key) = root
            && let Some(index) = registry.by_key.get(&root_key).copied()
            && let Some(entry) = registry.entries.get(index as usize)
        {
            let id = HandleId {
                index,
                generation: entry.generation,
            };
            let fresh = !report.contains(&id);
            report.extend(fresh.then_some(id));
        }
        for id in report {
            registry
                .entry_mut(id)
                .map(|entry| {
                    if !matches!(entry.phase, Phase::Ready) {
                        entry.phase = Phase::Failed(error.clone());
                    }
                    self.events.push(AssetEvent::Failed {
                        id,
                        type_id: entry.type_id,
                        path: entry.path.clone(),
                        error: error.clone(),
                    });
                })
                .unwrap_or_default();
        }
    }

    /// A load produced values: put them in the slots that want them and
    /// fail the slots that waited for something the file does not hold.
    /// A first load fills only waiting slots; a reload replaces values.
    /// Returns the slots that received a value.
    fn apply_loaded(
        &mut self,
        registry: &mut MutexGuard<'_, Registry>,
        unit: &UnitKey,
        is_reload: bool,
        waiters: Vec<HandleId>,
        loaded: LoadedUnit,
        grave: &mut Graveyard,
    ) -> Vec<HandleId> {
        let LoadedUnit {
            root,
            labeled,
            dependencies,
        } = loaded;
        let mut installed = Vec::new();
        let may_fill = |phase: &Phase| is_reload || matches!(phase, Phase::Pending);
        let label_handles: Vec<UntypedHandle> =
            labeled.iter().map(|sub| sub.handle.clone()).collect();
        // What this file holds, so that a later request for a label it
        // lacks is refused without loading the file again.
        if registry.unit_members.contains_key(unit) {
            let mut emitted = EmittedLabels::new();
            for entry in label_handles
                .iter()
                .filter_map(|handle| registry.entry(handle.id()))
            {
                emitted
                    .entry(entry.path.clone())
                    .or_default()
                    .push((entry.type_id, entry.type_name));
            }
            registry.unit_labels.insert(unit.clone(), emitted);
        }

        // The file's root asset, if anyone holds a slot for it.
        let root_key = (unit.path.clone(), root.type_id);
        let root_slot = registry.by_key.get(&root_key).copied().and_then(|index| {
            let entry = registry.entries.get_mut(index as usize)?;
            may_fill(&entry.phase).then(|| {
                entry.phase = Phase::Ready;
                HandleId {
                    index,
                    generation: entry.generation,
                }
            })
        });
        if let Some(id) = root_slot {
            let mut needs = dependencies.clone();
            needs.extend(label_handles.iter().cloned());
            self.install(id, root, needs, &unit.path, grave);
            installed.push(id);
        } else {
            grave.values.push(root.value);
        }

        // Its sub-assets.
        for Labeled { handle, value } in labeled {
            let id = handle.id();
            let fill = registry.entry_mut(id).and_then(|entry| {
                may_fill(&entry.phase).then(|| {
                    entry.phase = Phase::Ready;
                    entry.path.clone()
                })
            });
            if let Some(path) = fill {
                self.install(id, value, dependencies.clone(), &path, grave);
                installed.push(id);
            } else {
                grave.values.push(value.value);
            }
            grave.handles.push(handle);
        }
        grave.handles.extend(dependencies);

        // Anything still waiting asked for something the file lacks.
        for id in waiters {
            if !is_pending(registry, id) {
                continue;
            }
            let error = missing(registry, id, &label_handles);
            registry
                .entry_mut(id)
                .map(|entry| {
                    entry.phase = Phase::Failed(error.clone());
                    self.events.push(AssetEvent::Failed {
                        id,
                        type_id: entry.type_id,
                        path: entry.path.clone(),
                        error,
                    });
                })
                .unwrap_or_default();
        }
        installed
    }

    /// Start a fresh load of `unit` for the waiters that are still
    /// referenced and still pending.
    fn requeue(
        &mut self,
        registry: &mut MutexGuard<'_, Registry>,
        unit: &UnitKey,
        waiters: &[HandleId],
        priority: Priority,
    ) {
        let mut queued = false;
        for id in waiters {
            let wanted = registry.is_referenced(*id)
                && registry
                    .entry(*id)
                    .is_some_and(|entry| matches!(entry.phase, Phase::Pending));
            if wanted {
                queued |= registry.attach(unit, *id, priority);
            }
        }
        if queued {
            self.shared.work.notify_one();
        }
    }

    /// A handle to slot `id` was dropped: unload the asset if nothing
    /// references it any more (or keep it cached under a budget).
    fn release(&mut self, id: HandleId) {
        let shared = Arc::clone(&self.shared);
        let mut grave = Graveyard::default();
        {
            let mut registry = lock(&shared.registry);
            let Some(entry) = registry.entry(id) else {
                return;
            };
            if entry.weak.strong_count() > 0 {
                return;
            }
            // Only an asset with a path can be asked for again, so only
            // those are worth keeping as a cache.
            let cacheable = matches!(entry.phase, Phase::Ready) && !entry.path.is_empty();
            let budgeted = self.config.memory_budget.is_some();
            let delayed = self.config.unload_delay_updates > 0;
            if cacheable && (budgeted || delayed) {
                self.slots
                    .get_mut(id.index as usize)
                    .map(|slot| slot.released_at = self.tick)
                    .unwrap_or_default();
                // Under a budget the asset stays until memory is needed;
                // otherwise it waits out the delay.
                if budgeted {
                    self.cached.insert(id);
                } else {
                    self.lingering.push(id);
                }
                return;
            }
            self.evict(&mut registry, id, &mut grave);
        }
    }

    /// Unload the unreferenced assets whose unload delay has run out, one
    /// from `left` each; those that do not fit wait for the next call.
    /// What the unloaded values referenced is released by the next pump.
    fn expire_lingering(&mut self, left: &mut usize) {
        if self.lingering.is_empty() {
            return;
        }
        let delay = u64::from(self.config.unload_delay_updates);
        let tick = self.tick;
        let shared = Arc::clone(&self.shared);
        let mut grave = Graveyard::default();
        let mut waiting = core::mem::take(&mut self.lingering);
        {
            let mut registry = lock(&shared.registry);
            waiting.retain(|id| {
                let released = self
                    .slots
                    .get(id.index as usize)
                    .filter(|slot| slot.generation == id.generation)
                    .map(|slot| slot.released_at);
                let Some(released) = released else {
                    return false;
                };
                // Asked for again in the meantime, or already gone.
                if registry.entry(*id).is_none() || registry.is_referenced(*id) {
                    return false;
                }
                if tick.saturating_sub(released) < delay || *left == 0 {
                    return true;
                }
                self.evict(&mut registry, *id, &mut grave);
                *left -= 1;
                false
            });
        }
        self.lingering.append(&mut waiting);
        drop(grave);
    }

    /// Retire slot `id` and move its value into `grave`.
    fn evict(
        &mut self,
        registry: &mut MutexGuard<'_, Registry>,
        id: HandleId,
        grave: &mut Graveyard,
    ) {
        let was_pending = registry
            .entry(id)
            .is_some_and(|entry| matches!(entry.phase, Phase::Pending));
        let Some(removed) = registry.remove(id) else {
            return;
        };
        if let Some(unit) = &removed.unit {
            if was_pending {
                abandon(registry, unit, id);
            }
            if removed.orphaned && !registry.flights.contains_key(unit) {
                self.units.remove(unit);
            }
        }
        let Some(slot) = self.slots.get_mut(id.index as usize) else {
            return;
        };
        let had_value = slot.generation == id.generation && slot.value.is_some();
        if let Some(old) = slot.type_id
            && let Some(of_type) = self.typed.get_mut(&old)
        {
            of_type.remove(&id.index);
        }
        self.cached.remove(&id);
        if slot.generation == id.generation {
            grave.values.extend(slot.value.take());
            grave.handles.append(&mut slot.dependencies);
            self.memory_used = self.memory_used.saturating_sub(slot.bytes);
        }
        *slot = Slot {
            generation: id.generation.wrapping_add(1),
            ..Slot::default()
        };
        if had_value {
            self.events.push(AssetEvent::Unloaded {
                id,
                type_id: removed.type_id,
                path: removed.path,
            });
        }
    }

    /// Unload unreferenced assets, least recently released first, until
    /// the total is within `budget` (or all of them with `None`), taking
    /// one from `left` for each unload and each handle that releases.
    /// Returns how many were unloaded.
    fn evict_unreferenced(&mut self, budget: Option<usize>, left: &mut usize) -> usize {
        let shared = Arc::clone(&self.shared);
        let mut unloaded = 0;
        loop {
            if *left == 0 || budget.is_some_and(|budget| self.memory_used <= budget) {
                break;
            }
            let mut grave = Graveyard::default();
            {
                let mut registry = lock(&shared.registry);
                // Under a budget only the assets known to be cached are
                // looked at, so an update that can evict nothing costs
                // nothing; an explicit trim looks at every slot.
                let pool: Vec<HandleId> = if budget.is_some() {
                    self.cached.iter().copied().collect()
                } else {
                    self.slots
                        .iter()
                        .enumerate()
                        .map(|(index, slot)| HandleId {
                            index: u32::try_from(index).unwrap_or(u32::MAX),
                            generation: slot.generation,
                        })
                        .collect()
                };
                let mut candidates: Vec<(u64, HandleId)> = pool
                    .into_iter()
                    .filter(|id| registry.entry(*id).is_some() && !registry.is_referenced(*id))
                    .filter_map(|id| {
                        let slot = self
                            .slots
                            .get(id.index as usize)
                            .filter(|slot| slot.generation == id.generation)?;
                        slot.value.as_ref().map(|_| (slot.released_at, id))
                    })
                    .collect();
                if budget.is_some() {
                    // What was asked for again is no longer a candidate.
                    self.cached = candidates.iter().map(|(_, id)| *id).collect();
                }
                if candidates.is_empty() {
                    break;
                }
                candidates.sort_unstable();
                for (_, id) in candidates {
                    if *left == 0 || budget.is_some_and(|budget| self.memory_used <= budget) {
                        break;
                    }
                    self.evict(&mut registry, id, &mut grave);
                    unloaded += 1;
                    *left -= 1;
                }
            }
            // Dropping the values releases what they referenced, which
            // may free more candidates for the next round. Releases that
            // do not fit wait in the backlog.
            drop(grave);
            for id in shared.drops.take() {
                if *left == 0 {
                    self.backlog_drops.push_back(id);
                } else {
                    self.release(id);
                    *left -= 1;
                }
            }
        }
        unloaded
    }

    /// Bring memory use within the budget, if there is one, with at most
    /// `left` unloads; the rest of the way is made by later calls.
    fn enforce_budget(&mut self, left: &mut usize) {
        if let Some(budget) = self.config.memory_budget
            && self.memory_used > budget
        {
            self.evict_unreferenced(Some(budget), left);
        }
    }

    /// Visit watched units round-robin, continuing from where the last
    /// round stopped, until units holding `limit` files have been visited.
    fn watch_round(&mut self, limit: usize, mut visit: impl FnMut(&UnitKey, &mut UnitInfo)) {
        if self.units.is_empty() || limit == 0 {
            return;
        }
        let mut visited = 0usize;
        let mut last: Option<UnitKey> = None;
        let start = self.watch_cursor.take();
        let after = start
            .as_ref()
            .map_or(Bound::Unbounded, |unit| Bound::Excluded(unit.clone()));
        let wrapped = start
            .as_ref()
            .map(|unit| (Bound::Unbounded, Bound::Included(unit.clone())));
        let mut exhausted = false;
        for (unit, info) in self.units.range_mut((after, Bound::Unbounded)) {
            last = Some(unit.clone());
            visit(unit, info);
            visited = visited.saturating_add(info.files.len());
            if visited >= limit {
                exhausted = true;
                break;
            }
        }
        if !exhausted && let Some(range) = wrapped {
            for (unit, info) in self.units.range_mut(range) {
                last = Some(unit.clone());
                visit(unit, info);
                visited = visited.saturating_add(info.files.len());
                if visited >= limit {
                    break;
                }
            }
        }
        self.watch_cursor = last.or(start);
    }

    /// Check about `limit` watched files on this thread and reload the
    /// units whose files changed. Returns how many units were queued.
    fn poll_watched(&mut self, limit: usize) -> usize {
        let vfs = self.shared.vfs();
        let mut changed: Vec<UnitKey> = Vec::new();
        self.watch_round(limit, |unit, info| {
            let mut differs = false;
            for (file, fingerprint) in &mut info.files {
                let now = vfs.fingerprint(file);
                if now != *fingerprint {
                    // Remember the new state so one change is one reload.
                    *fingerprint = now;
                    differs = true;
                }
            }
            if differs {
                changed.push(unit.clone());
            }
        });
        self.start_reload_wave(&changed)
    }

    /// The same check without touching a file on this thread: collect
    /// the round a lane has finished, reload what it found changed, and
    /// send the next round of about `limit` files out.
    fn poll_in_background(&mut self, limit: usize) {
        let finished = lock(&self.shared.polled).take();
        if let Some(mut batch) = finished {
            self.poll_outstanding = false;
            let mut changed: Vec<UnitKey> = Vec::new();
            for item in &batch {
                if item.now == item.seen {
                    continue;
                }
                // Act only if the record is still what the round saw; a
                // reload or a forced check in between has its own news.
                let record = self.units.get_mut(&item.unit).and_then(|info| {
                    info.files
                        .iter_mut()
                        .find(|(file, seen)| *file == item.file && *seen == item.seen)
                });
                if let Some((_, fingerprint)) = record {
                    *fingerprint = item.now;
                    let fresh = !changed.contains(&item.unit);
                    changed.extend(fresh.then(|| item.unit.clone()));
                }
            }
            batch.clear();
            self.poll_spare = batch;
            self.start_reload_wave(&changed);
        }
        if self.poll_outstanding {
            return;
        }
        let mut batch = core::mem::take(&mut self.poll_spare);
        self.watch_round(limit, |unit, info| {
            batch.extend(info.files.iter().map(|(file, seen)| PollItem {
                unit: unit.clone(),
                file: Arc::clone(file),
                seen: *seen,
                now: *seen,
            }));
        });
        if batch.is_empty() {
            self.poll_spare = batch;
            return;
        }
        lock(&self.shared.registry).poll = Some(batch);
        self.shared.work.notify_one();
        self.poll_outstanding = true;
    }

    /// Queue reloads of `units` as one wave. Returns how many were queued.
    fn start_reload_wave(&mut self, units: &[UnitKey]) -> usize {
        if units.is_empty() {
            return 0;
        }
        self.reload_epoch += 1;
        let epoch = self.reload_epoch;
        units
            .iter()
            .filter(|unit| self.queue_reload(unit, epoch))
            .count()
    }

    /// Queue a reload of `unit` in wave `epoch`, once per wave.
    fn queue_reload(&mut self, unit: &UnitKey, epoch: u64) -> bool {
        let Some(info) = self.units.get_mut(unit) else {
            return false;
        };
        if info.epoch == epoch {
            return false;
        }
        info.epoch = epoch;
        let queued =
            lock(&self.shared.registry).queue_reload(unit, &info.loader, info.priority, epoch);
        if queued {
            self.shared.work.notify_one();
        }
        true
    }

    /// Reload the files whose assets hold a handle to any of `reloaded`.
    fn reload_dependents(&mut self, source: &UnitKey, reloaded: &[HandleId], epoch: u64) {
        let dependents: BTreeSet<UnitKey> = {
            let registry = lock(&self.shared.registry);
            self.slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| {
                    slot.dependencies
                        .iter()
                        .any(|dependency| reloaded.contains(&dependency.id()))
                })
                .filter_map(|(index, slot)| {
                    let id = HandleId {
                        index: u32::try_from(index).ok()?,
                        generation: slot.generation,
                    };
                    registry.entry(id)?.unit.clone()
                })
                .filter(|unit| unit != source)
                .collect()
        };
        for unit in dependents {
            self.queue_reload(&unit, epoch);
        }
    }
}

/// An allowance of applies with no limit, for the calls that block.
const fn unlimited() -> usize {
    usize::MAX
}

/// Whether slot `id` exists and is still waiting for its load.
fn is_pending(registry: &Registry, id: HandleId) -> bool {
    registry
        .entry(id)
        .is_some_and(|entry| matches!(entry.phase, Phase::Pending))
}

/// The public state for a registry phase.
fn state_of(phase: &Phase) -> LoadState {
    match phase {
        Phase::Pending => LoadState::Loading,
        Phase::Ready => LoadState::Loaded,
        Phase::Failed(error) => LoadState::Failed(error.clone()),
    }
}

/// Slot `id` no longer waits for `unit`. When that leaves nobody waiting,
/// a queued first load is dropped and a running one is told to stop.
fn abandon(registry: &mut Registry, unit: &UnitKey, id: HandleId) {
    let Some(flight) = registry.flights.get_mut(unit) else {
        return;
    };
    flight.waiters.retain(|waiter| *waiter != id);
    if !flight.waiters.is_empty() || flight.again.is_some() || flight.reload {
        return;
    }
    if registry.is_queued(unit) {
        registry.unqueue(unit);
        registry.flights.remove(unit);
    } else {
        registry
            .flights
            .get(unit)
            .into_iter()
            .for_each(|flight| flight.cancel.store(true, Ordering::Relaxed));
    }
}

/// Why slot `id` got nothing from a file that loaded: its label was not
/// emitted, or was emitted as another type.
fn missing(registry: &Registry, id: HandleId, emitted: &[UntypedHandle]) -> AssetError {
    let Some(entry) = registry.entry(id) else {
        return AssetError::MissingLabel {
            path: String::new(),
            label: String::new(),
        };
    };
    let other_type = emitted
        .iter()
        .filter_map(|handle| registry.entry(handle.id()))
        .find(|other| other.path == entry.path && other.type_id != entry.type_id);
    match other_type {
        Some(other) => AssetError::WrongType {
            path: entry.path.to_string(),
            expected: entry.type_name,
            found: other.type_name,
        },
        None => AssetError::MissingLabel {
            path: entry.path.path().to_string(),
            label: entry.path.label().unwrap_or("").to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemorySource;
    use crate::{Bytes, Text};

    fn inline_with(files: &MemorySource) -> AssetServer {
        let assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
        assets.mount("base", "", 0, files.clone());
        assets
    }

    #[test]
    fn a_blocking_load_of_a_slot_nothing_will_fill_reports_a_stall() {
        let mut assets = inline_with(&MemorySource::new());
        // A pending slot with no load behind it: the rule the server is
        // built on is broken on purpose.
        let orphan = lock(&assets.shared.registry).allocate(
            &assets.shared.drops,
            AssetPath::new("ghost.txt"),
            TypeId::of::<Text>(),
            "Text",
            Phase::Pending,
            None,
        );
        let error = assets.load_sync::<Text>("ghost.txt").unwrap_err();
        assert!(
            matches!(&error, AssetError::Stalled { path } if path == "ghost.txt"),
            "{error}"
        );
        drop(orphan);
    }

    #[test]
    fn evicting_reloading_or_abandoning_what_is_unknown_changes_nothing() {
        let mut assets = inline_with(&MemorySource::new());
        let unknown = HandleId {
            index: 40,
            generation: 3,
        };
        let shared = Arc::clone(&assets.shared);
        {
            let mut registry = lock(&shared.registry);
            let mut grave = Graveyard::default();
            assets.evict(&mut registry, unknown, &mut grave);
            assert!(grave.values.is_empty() && grave.handles.is_empty());
            let unit = UnitKey {
                path: AssetPath::new("none.txt"),
                loader: 0,
            };
            abandon(&mut registry, &unit, unknown);
            assert!(registry.flights.is_empty());
            assert!(!registry.is_queued(&unit));
            assert!(!assets.queue_reload(&unit, 1));
        }
        assert_eq!(assets.memory_used(), 0);
        assert!(assets.drain_events().next().is_none());
        assert!(matches!(
            missing(&Registry::default(), unknown, &[]),
            AssetError::MissingLabel { path, label } if path.is_empty() && label.is_empty()
        ));
    }

    #[test]
    fn a_reload_is_queued_once_per_wave() {
        let files = MemorySource::new();
        files.insert("a.txt", "one");
        let mut assets = inline_with(&files);
        let text = assets.load_sync::<Text>("a.txt").expect("text");
        let unit = assets.units.keys().next().cloned().expect("a unit");
        assert!(assets.queue_reload(&unit, 7));
        assert!(!assets.queue_reload(&unit, 7));
        files.insert("a.txt", "two");
        assets.wait_until_idle();
        assert_eq!(assets.get(&text).expect("text").0, "two");
    }

    #[test]
    fn a_load_skipped_for_want_of_a_taker_is_requeued_for_a_late_one() {
        let files = MemorySource::new();
        files.insert("a.txt", "A");
        let mut assets = inline_with(&files);
        let first = assets.load::<Text>("a.txt");
        drop(first);
        // The lane picks the load up after the last handle went and
        // before anybody noticed; it is marked as not wanted.
        let task = assets.shared.pop_task().expect("a queued load");
        let late = assets.load::<Text>("a.txt");
        assets.shared.run(&task);
        assets.wait_until_idle();
        assert_eq!(assets.get(&late).expect("text").0, "A");
        assert!(assets.state(&late).is_loaded());
    }

    /// Fails once it is let go, after announcing that it started.
    struct Gated {
        started: std::sync::mpsc::Sender<()>,
        go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    struct Never;

    impl Asset for Never {}

    impl AssetLoader for Gated {
        type Asset = Never;

        fn extensions(&self) -> &[&str] {
            &["gate"]
        }

        fn load(
            &self,
            _: &[u8],
            _: &mut crate::LoadContext<'_>,
        ) -> Result<Never, crate::BoxedError> {
            self.started.send(()).map_err(|error| error.to_string())?;
            lock(&self.go).recv().map_err(|error| error.to_string())?;
            Err("refused".into())
        }
    }

    #[test]
    fn a_load_that_fails_after_everyone_lost_interest_is_not_a_verdict_on_the_file() {
        let files = MemorySource::new();
        files.insert("x.gate", "x");
        let mut assets = inline_with(&files);
        let (started, started_rx) = std::sync::mpsc::channel();
        let (go_tx, go) = std::sync::mpsc::channel();
        assets.register_loader(Gated {
            started,
            go: std::sync::Mutex::new(go),
        });
        let handle = assets.load::<Never>("x.gate");
        let task = assets.shared.pop_task().expect("a queued load");
        let shared = Arc::clone(&assets.shared);
        let lane =
            renew_platform::thread::spawn_named("renew-assets-test", move || shared.run(&task))
                .expect("a thread");
        started_rx.recv().expect("the loader started");
        drop(handle);
        // Releasing the last handle tells the running load to stop.
        assets.update();
        go_tx.send(()).expect("the loader waits");
        lane.join().expect("the lane finished");
        assets.update();
        assert_eq!(assets.drain_events().count(), 0);
        assert!(assets.is_idle());
    }

    #[test]
    fn ids_that_were_never_issued_are_not_loaded_and_count_for_nothing() {
        let mut assets = inline_with(&MemorySource::new());
        let unknown = HandleId {
            index: 9,
            generation: 9,
        };
        assert!(matches!(
            assets.state_with_dependencies(unknown),
            LoadState::NotLoaded
        ));
        let progress = assets.progress([unknown]);
        assert_eq!(progress.total, 0);
        assert!(assets.get_by_id::<Bytes>(unknown).is_none());
        assets.update();
    }
}
