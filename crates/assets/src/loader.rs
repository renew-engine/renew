//! Loaders: how bytes become assets, and what a loader may ask for while
//! it runs.

use core::any::{Any, TypeId};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::error::{AssetError, BoxedError, Priority};
use crate::handle::{Handle, UntypedHandle};
use crate::identity::ArtifactKey;
use crate::path::AssetPath;
use crate::shared::{Labeled, Shared, UnitKey};
use crate::vfs::{Fingerprint, Vfs};

/// A value the asset server can hold.
///
/// Implementing it is one line (`impl Asset for Texture {}`); override
/// [`Asset::memory_bytes`] when the value owns heap or GPU memory, so the
/// memory budget and statistics see its real size.
pub trait Asset: Any + Send + Sync {
    /// Approximate bytes this value keeps alive, CPU and GPU together.
    fn memory_bytes(&self) -> usize {
        core::mem::size_of_val(self)
    }
}

/// Turns the bytes of one file into an asset.
///
/// A loader runs on a worker thread, possibly several files at once, and
/// must not panic: report bad input as an error.
pub trait AssetLoader: Send + Sync + 'static {
    /// The asset type this loader produces for the file itself.
    type Asset: Asset;

    /// The file extensions this loader handles: lower case, without the
    /// leading dot. An extension may be compound (`scene.json`); the
    /// longest one that matches a file wins. Empty means any extension.
    fn extensions(&self) -> &[&str];

    /// The loader's version. Bump it when the output for the same input
    /// changes, so artefacts cached by [`LoadContext::cached`] are rebuilt.
    fn version(&self) -> u32 {
        0
    }

    /// How much of the file [`AssetLoader::load`] is given: `None` (the
    /// default) for all of it, `Some(n)` for at most the first `n` bytes.
    /// A loader for content that is streamed while it plays asks for the
    /// header only and fetches the rest later with
    /// [`LoadContext::read_range`] or [`Vfs::read_range`].
    fn read_limit(&self) -> Option<usize> {
        None
    }

    /// Build the asset from the content of the file (all of it, unless
    /// [`AssetLoader::read_limit`] says otherwise).
    ///
    /// # Errors
    ///
    /// Any error; the server wraps it with the path and the loader's name.
    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Self::Asset, BoxedError>;

    /// [`AssetLoader::load`] given ownership of the bytes. This is what
    /// the server calls; the default borrows them and calls `load`.
    /// Override it when the asset keeps the buffer itself (raw data, a
    /// compressed stream decoded while playing) to avoid copying it.
    ///
    /// # Errors
    ///
    /// As [`AssetLoader::load`].
    fn load_owned(
        &self,
        bytes: Vec<u8>,
        ctx: &mut LoadContext<'_>,
    ) -> Result<Self::Asset, BoxedError> {
        self.load(&bytes, ctx)
    }
}

/// How deep [`LoadContext::load_direct`] may nest.
const MAX_DIRECT_DEPTH: usize = 16;

/// A loaded value with its type erased.
pub(crate) struct ErasedValue {
    pub(crate) value: Box<dyn Any + Send + Sync>,
    pub(crate) type_id: TypeId,
    pub(crate) bytes: usize,
}

impl ErasedValue {
    /// Erase `value`, measuring it first.
    pub(crate) fn new<T: Asset>(value: T) -> Self {
        Self {
            bytes: value.memory_bytes(),
            type_id: TypeId::of::<T>(),
            value: Box::new(value),
        }
    }
}

/// [`AssetLoader`] without its associated type, as the server stores it.
pub(crate) trait ErasedLoader: Send + Sync {
    fn extensions(&self) -> &[&str];
    fn asset_type(&self) -> TypeId;
    fn asset_type_name(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn version(&self) -> u32;
    fn read_limit(&self) -> Option<usize>;
    fn load(&self, bytes: Vec<u8>, ctx: &mut LoadContext<'_>) -> Result<ErasedValue, BoxedError>;
}

impl<L: AssetLoader> ErasedLoader for L {
    fn extensions(&self) -> &[&str] {
        AssetLoader::extensions(self)
    }

    fn asset_type(&self) -> TypeId {
        TypeId::of::<L::Asset>()
    }

    fn asset_type_name(&self) -> &'static str {
        core::any::type_name::<L::Asset>()
    }

    fn name(&self) -> &'static str {
        core::any::type_name::<L>()
    }

    fn version(&self) -> u32 {
        AssetLoader::version(self)
    }

    fn read_limit(&self) -> Option<usize> {
        AssetLoader::read_limit(self)
    }

    fn load(&self, bytes: Vec<u8>, ctx: &mut LoadContext<'_>) -> Result<ErasedValue, BoxedError> {
        AssetLoader::load_owned(self, bytes, ctx).map(ErasedValue::new)
    }
}

/// What a loader can do while loading one file: ask for dependencies,
/// read other files, and emit labelled sub-assets.
///
/// Everything here is safe to call from the worker thread the loader runs
/// on. Handles returned are valid immediately; their assets arrive later.
pub struct LoadContext<'a> {
    pub(crate) shared: &'a Arc<Shared>,
    /// The file this context reads.
    pub(crate) unit: &'a UnitKey,
    /// The unit in flight: `unit` itself, or the file that is loading
    /// `unit` directly. Sub-asset slots wait on this one.
    pub(crate) owner: &'a UnitKey,
    pub(crate) vfs: Arc<Vfs>,
    pub(crate) priority: Priority,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) loader_name: &'static str,
    pub(crate) loader_version: u32,
    /// How many direct loads deep this context is.
    pub(crate) depth: usize,
    pub(crate) dependencies: Vec<UntypedHandle>,
    /// Every file read so far, shared with nested direct loads and kept
    /// by the caller even if the loader fails.
    pub(crate) files: &'a mut Vec<(String, Option<Fingerprint>)>,
    pub(crate) labeled: Vec<Labeled>,
}

impl LoadContext<'_> {
    /// The path of the file being loaded.
    #[must_use]
    pub fn path(&self) -> &AssetPath {
        &self.unit.path
    }

    /// Whether the load has been cancelled. A long-running loader may
    /// check this and return early with any error.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Request another asset this one depends on. The handle is returned
    /// at once; the asset loads in the background at this load's
    /// priority, and the server keeps it alive for as long as this asset
    /// lives. A path already loaded or loading is shared, not loaded twice.
    pub fn load<T: Asset>(&mut self, path: impl Into<AssetPath>) -> Handle<T> {
        let handle = self.shared.acquire::<T>(&path.into(), self.priority);
        self.dependencies.push(handle.untyped());
        handle
    }

    /// [`LoadContext::load`] with a path relative to this file's folder
    /// (`"albedo.png"`, `"../shared/noise.png"`); a leading `/` is
    /// absolute.
    pub fn load_relative<T: Asset>(&mut self, relative: &str) -> Handle<T> {
        let path = self.unit.path.resolve(relative);
        self.load(path)
    }

    /// Read another file's bytes into this asset (an external buffer, an
    /// include). `path` names a file and is taken whole: a `#` in it is
    /// part of the file name, not a label. The file is recorded as an
    /// input: when it changes, this asset reloads.
    ///
    /// # Errors
    ///
    /// An [`AssetError`] naming the path and the source.
    pub fn read(&mut self, path: &str) -> Result<Vec<u8>, AssetError> {
        let path = AssetPath::from_file(path);
        self.record_input(path.path());
        Ok(self.vfs.read(path.path())?)
    }

    /// Note that this load depends on the content of `file`, once.
    fn record_input(&mut self, file: &str) {
        if !self.files.iter().any(|(known, _)| known == file) {
            let fingerprint = self.vfs.fingerprint(file);
            self.files.push((file.to_string(), fingerprint));
        }
    }

    /// Up to `len` bytes of another file (or of this one) starting at
    /// `offset`, without holding the rest. `path` is taken whole and the
    /// file is recorded as an input, like [`LoadContext::read`].
    ///
    /// # Errors
    ///
    /// An [`AssetError`] naming the path and the source.
    pub fn read_range(
        &mut self,
        path: &str,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, AssetError> {
        let path = AssetPath::from_file(path);
        self.record_input(path.path());
        Ok(self.vfs.read_range(path.path(), offset, len)?)
    }

    /// The file system this load reads from, as it was when the load
    /// started. An asset that streams its content later can keep it.
    #[must_use]
    pub fn vfs(&self) -> &Arc<Vfs> {
        &self.vfs
    }

    /// Load another file here and now, on this thread, and get its value
    /// rather than a handle — for a loader that bakes other assets into
    /// its own (an atlas from images, a shader from its includes). The
    /// value is not shared with the server; the file is recorded as an
    /// input, so this asset reloads when it changes. Whatever the nested
    /// loader requests or emits becomes part of this load.
    ///
    /// A direct load yields a file's root asset, so `path` may not carry
    /// a label: `"a.png#x"` is refused rather than read as `"a.png"`. A
    /// file whose name holds a `#` is named with
    /// [`AssetPath::from_file`].
    ///
    /// # Errors
    ///
    /// The [`AssetError`] that stopped the file from loading,
    /// [`AssetError::UnexpectedLabel`] for a labelled path, or
    /// [`AssetError::TooDeep`] when direct loads nest too far.
    pub fn load_direct<T: Asset>(&mut self, path: impl Into<AssetPath>) -> Result<T, AssetError> {
        let path = path.into();
        if let Some(label) = path.label() {
            return Err(AssetError::UnexpectedLabel {
                path: path.path().to_string(),
                label: label.to_string(),
            });
        }
        let path = path.without_label();
        if self.depth >= MAX_DIRECT_DEPTH {
            return Err(AssetError::TooDeep {
                path: path.to_string(),
                limit: MAX_DIRECT_DEPTH,
            });
        }
        let no_loader = || AssetError::NoLoader {
            path: path.to_string(),
            type_name: core::any::type_name::<T>(),
        };
        let (index, loader) = self.shared.loader_for::<T>(&path).ok_or_else(no_loader)?;
        self.record_input(path.path());
        let bytes = match loader.read_limit() {
            Some(limit) => self.vfs.read_range(path.path(), 0, limit),
            None => self.vfs.read(path.path()),
        }?;
        let unit = UnitKey {
            path: path.clone(),
            loader: index,
        };
        let mut nested = LoadContext {
            shared: self.shared,
            unit: &unit,
            owner: self.owner,
            vfs: Arc::clone(&self.vfs),
            priority: self.priority,
            cancel: self.cancel,
            loader_name: loader.name(),
            loader_version: loader.version(),
            depth: self.depth + 1,
            dependencies: Vec::new(),
            files: &mut *self.files,
            labeled: Vec::new(),
        };
        let outcome = loader.load(bytes, &mut nested);
        let LoadContext {
            mut dependencies,
            mut labeled,
            ..
        } = nested;
        self.dependencies.append(&mut dependencies);
        self.labeled.append(&mut labeled);
        let value = outcome.map_err(|error| AssetError::Loader {
            path: path.to_string(),
            loader: loader.name(),
            error: Arc::from(error),
        })?;
        // The loader was chosen for `T`, so its value is one; a mismatch
        // is reported like a missing loader rather than trusted.
        let downcast = value.value.downcast::<T>();
        downcast.map_or_else(|_| Err(no_loader()), |value| Ok(*value))
    }

    /// [`LoadContext::read`] with a path relative to this file's folder,
    /// taken whole like the path `read` takes.
    ///
    /// # Errors
    ///
    /// As [`LoadContext::read`].
    pub fn read_relative(&mut self, relative: &str) -> Result<Vec<u8>, AssetError> {
        let path = self.unit.path.resolve_file(relative);
        self.read(path.path())
    }

    /// Emit a sub-asset of this file under `label`, addressable as
    /// `file.ext#label`. Emitting the same label and type twice keeps the
    /// later value.
    pub fn add_labeled<T: Asset>(&mut self, label: &str, asset: T) -> Handle<T> {
        let handle = self.labeled_handle::<T>(label);
        let untyped = handle.untyped();
        let value = ErasedValue::new(asset);
        if let Some(existing) = self
            .labeled
            .iter_mut()
            .find(|labeled| labeled.handle == untyped)
        {
            existing.value = value;
        } else {
            self.labeled.push(Labeled {
                handle: untyped,
                value,
            });
        }
        handle
    }

    /// A handle to a sub-asset of this file that has not been emitted
    /// yet — for values that refer to each other. If the label is never
    /// emitted, the handle ends up failed when the load is applied (the
    /// load of the outermost file, when this one is loaded directly).
    pub fn labeled_handle<T: Asset>(&mut self, label: &str) -> Handle<T> {
        self.shared
            .acquire_labeled::<T>(self.owner, self.unit.path.with_label(label))
    }

    /// Run an expensive conversion of `source` through the server's
    /// artefact cache. `build` runs only when the cache holds no artefact
    /// for this content, this loader at its current
    /// [`AssetLoader::version`], and `stage` — a name that tells apart
    /// several artefacts one loader makes from the same source. Without a
    /// cache it always runs.
    ///
    /// # Errors
    ///
    /// Whatever `build` returns.
    pub fn cached(
        &self,
        stage: &str,
        source: &[u8],
        build: impl FnOnce(&[u8]) -> Result<Vec<u8>, BoxedError>,
    ) -> Result<Vec<u8>, BoxedError> {
        match self.shared.artifact_cache() {
            Some(cache) => {
                let importer = format!("{}/{stage}", self.loader_name);
                let key = ArtifactKey::new(source, &importer, self.loader_version);
                cache.get_or_build(&key, || build(source))
            }
            None => build(source),
        }
    }
}

/// Raw bytes: the built-in asset for files nothing else understands.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl Asset for Bytes {
    fn memory_bytes(&self) -> usize {
        core::mem::size_of::<Self>() + self.0.capacity()
    }
}

/// UTF-8 text: the built-in asset for scripts, tables and configuration.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Text(pub String);

impl Asset for Text {
    fn memory_bytes(&self) -> usize {
        core::mem::size_of::<Self>() + self.0.capacity()
    }
}

/// Loads any file as [`Bytes`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BytesLoader;

impl AssetLoader for BytesLoader {
    type Asset = Bytes;

    fn extensions(&self) -> &[&str] {
        &[]
    }

    fn load(&self, bytes: &[u8], _ctx: &mut LoadContext<'_>) -> Result<Bytes, BoxedError> {
        Ok(Bytes(bytes.to_vec()))
    }

    fn load_owned(&self, bytes: Vec<u8>, _ctx: &mut LoadContext<'_>) -> Result<Bytes, BoxedError> {
        Ok(Bytes(bytes))
    }
}

/// Loads any file as [`Text`], refusing content that is not UTF-8. A
/// leading byte-order mark is dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextLoader;

impl AssetLoader for TextLoader {
    type Asset = Text;

    fn extensions(&self) -> &[&str] {
        &[]
    }

    fn load(&self, bytes: &[u8], _ctx: &mut LoadContext<'_>) -> Result<Text, BoxedError> {
        let text = core::str::from_utf8(bytes)?;
        Ok(Text(
            text.strip_prefix('\u{feff}').unwrap_or(text).to_string(),
        ))
    }

    fn load_owned(&self, bytes: Vec<u8>, _ctx: &mut LoadContext<'_>) -> Result<Text, BoxedError> {
        let mut text = String::from_utf8(bytes)?;
        if text.starts_with('\u{feff}') {
            text.drain(..'\u{feff}'.len_utf8());
        }
        Ok(Text(text))
    }
}
