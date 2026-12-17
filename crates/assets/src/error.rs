//! Errors, load states, priorities and events: the vocabulary the server
//! reports with.

use core::any::TypeId;
use core::fmt;
use std::sync::Arc;

use crate::handle::HandleId;
use crate::identity::AssetId;
use crate::path::{AssetPath, GlobError, PathError};
use crate::vfs::VfsError;

/// The error a loader returns: any error type, boxed.
pub type BoxedError = Box<dyn std::error::Error + Send + Sync>;

/// Why an asset could not be loaded, or an asset operation failed. Every
/// variant that concerns a file names its virtual path.
#[derive(Clone, Debug)]
pub enum AssetError {
    /// No mounted source holds the file.
    NotFound {
        /// The virtual path asked for.
        path: String,
        /// The sources searched, in order.
        searched: Vec<String>,
    },
    /// The path is not one any source may serve: it names a drive, a
    /// device, a parent directory or a second spelling of a file.
    InvalidPath {
        /// The virtual path asked for.
        path: String,
        /// The rule it broke.
        reason: PathError,
    },
    /// A source holds the file and failed to read it.
    Read {
        /// The virtual path asked for.
        path: String,
        /// The name the failing source was mounted under.
        source_name: String,
        /// What the source reported.
        detail: String,
    },
    /// No registered loader produces the requested type from this file.
    NoLoader {
        /// The virtual path asked for.
        path: String,
        /// The asset type asked for (`"any"` for an untyped load).
        type_name: &'static str,
    },
    /// The loader ran and returned an error.
    Loader {
        /// The file being loaded.
        path: String,
        /// The loader's type name.
        loader: &'static str,
        /// What the loader reported.
        error: Arc<dyn std::error::Error + Send + Sync>,
    },
    /// The loader panicked. That is a defect in the loader — bad input
    /// must be an error value. The lane that ran it carries on; in a
    /// build where panics abort, there is no such error, only the abort.
    LoaderPanicked {
        /// The file being loaded.
        path: String,
        /// The loader's type name.
        loader: &'static str,
    },
    /// The file loaded but did not produce the requested sub-asset.
    MissingLabel {
        /// The file that was loaded.
        path: String,
        /// The label asked for.
        label: String,
    },
    /// The file produced the sub-asset with a different type.
    WrongType {
        /// The labelled path asked for.
        path: String,
        /// The type asked for.
        expected: &'static str,
        /// The type the loader produced.
        found: &'static str,
    },
    /// A path with a sub-asset label was given where only a whole file
    /// can be named: a direct load returns a file's root asset.
    UnexpectedLabel {
        /// The file part of the path.
        path: String,
        /// The label that cannot be served.
        label: String,
    },
    /// Loaders loading each other directly nested deeper than the limit —
    /// almost always two files that include each other.
    TooDeep {
        /// The file whose direct load was refused.
        path: String,
        /// The deepest nesting allowed.
        limit: usize,
    },
    /// The load was cancelled before it produced a value.
    Cancelled {
        /// The path whose load was cancelled.
        path: String,
    },
    /// The asset itself loaded, but something it depends on failed.
    Dependency {
        /// The asset that was asked about.
        path: String,
        /// The dependency that failed.
        dependency: String,
        /// Why it failed.
        error: Box<AssetError>,
    },
    /// The manifest has no asset with this stable id.
    UnknownId {
        /// The id asked for.
        id: AssetId,
    },
    /// A glob pattern did not compile.
    Glob(GlobError),
    /// The background workers could not be started.
    Workers {
        /// What the thread or pool layer reported.
        detail: String,
    },
    /// A blocking load could not finish because nothing was left running
    /// that could complete it.
    Stalled {
        /// The path being waited for.
        path: String,
    },
    /// A manifest's text could not be parsed.
    Manifest {
        /// 1-based line number.
        line: usize,
        /// What was wrong with the line.
        detail: String,
    },
    /// A pack could not be built or a file operation outside the virtual
    /// file system failed.
    Io {
        /// What failed, naming the real path.
        detail: String,
    },
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { path, searched } if searched.is_empty() => {
                write!(f, "`{path}` not found: no source is mounted over that path")
            }
            Self::NotFound { path, searched } => write!(
                f,
                "`{path}` not found in any source (searched: {})",
                searched.join(", ")
            ),
            Self::InvalidPath { path, reason } => write!(
                f,
                "`{}` is not a valid asset path: {reason}",
                path.escape_debug()
            ),
            Self::Read {
                path,
                source_name,
                detail,
            } => write!(
                f,
                "reading `{path}` from source `{source_name}` failed: {detail}"
            ),
            Self::NoLoader { path, type_name } => write!(
                f,
                "no loader is registered that produces `{type_name}` from `{path}`"
            ),
            Self::Loader {
                path,
                loader,
                error,
            } => write!(f, "loading `{path}` with `{loader}` failed: {error}"),
            Self::LoaderPanicked { path, loader } => write!(
                f,
                "`{loader}` panicked while loading `{path}`; loaders must report bad input as an error"
            ),
            Self::MissingLabel { path, label } => {
                write!(
                    f,
                    "`{path}` loaded but holds no sub-asset labelled `{label}`"
                )
            }
            Self::WrongType {
                path,
                expected,
                found,
            } => write!(f, "`{path}` is a `{found}`, not the `{expected}` asked for"),
            Self::UnexpectedLabel { path, label } => write!(
                f,
                "`{path}#{label}` names a sub-asset, but a direct load returns a whole file \
                 (name a file whose name holds `#` with `AssetPath::from_file`)"
            ),
            Self::TooDeep { path, limit } => write!(
                f,
                "loading `{path}` directly would nest loaders more than {limit} deep"
            ),
            Self::Cancelled { path } => write!(f, "loading `{path}` was cancelled"),
            Self::Dependency {
                path,
                dependency,
                error,
            } => write!(
                f,
                "`{path}` depends on `{dependency}`, which failed: {error}"
            ),
            Self::UnknownId { id } => write!(f, "the manifest has no asset with id {id}"),
            Self::Glob(error) => write!(f, "{error}"),
            Self::Workers { detail } => {
                write!(f, "the asset workers could not be started: {detail}")
            }
            Self::Stalled { path } => write!(
                f,
                "waiting for `{path}` stalled: nothing is queued or running that could finish it"
            ),
            Self::Manifest { line, detail } => write!(f, "manifest line {line}: {detail}"),
            Self::Io { detail } => f.write_str(detail),
        }
    }
}

impl std::error::Error for AssetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Loader { error, .. } => Some(&**error),
            Self::Dependency { error, .. } => Some(&**error),
            Self::Glob(error) => Some(error),
            _ => None,
        }
    }
}

impl From<VfsError> for AssetError {
    fn from(error: VfsError) -> Self {
        match error {
            VfsError::NotFound { path, searched } => Self::NotFound { path, searched },
            VfsError::InvalidPath { path, reason } => Self::InvalidPath { path, reason },
            VfsError::Read {
                path,
                source_name,
                error,
            } => Self::Read {
                path,
                source_name,
                detail: error.to_string(),
            },
        }
    }
}

impl From<GlobError> for AssetError {
    fn from(error: GlobError) -> Self {
        Self::Glob(error)
    }
}

/// Where an asset is in its life.
#[derive(Clone, Debug)]
pub enum LoadState {
    /// The server knows no such asset (never requested, or unloaded).
    NotLoaded,
    /// Requested; queued or being loaded.
    Loading,
    /// The value is available through its handle.
    Loaded,
    /// Loading failed; the error says why.
    Failed(AssetError),
}

impl LoadState {
    /// Whether the value is available.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded)
    }

    /// Whether a load is queued or running.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// Whether loading failed.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
}

/// How urgently a load should run: higher runs first, and loads of equal
/// priority run in the order they were requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Priority(pub i32);

impl Priority {
    /// Background work: streaming ahead, warm-up.
    pub const LOW: Self = Self(-100);
    /// The default.
    pub const NORMAL: Self = Self(0);
    /// Needed soon: the next room, the menu about to open.
    pub const HIGH: Self = Self(100);
    /// Needed now; what blocking loads use.
    pub const CRITICAL: Self = Self(1000);
}

/// Something that happened to an asset, reported once through
/// `AssetServer::drain_events`.
#[derive(Clone, Debug)]
pub enum AssetEvent {
    /// The asset's first value became available.
    Loaded {
        /// The asset's slot.
        id: HandleId,
        /// The asset's type.
        type_id: TypeId,
        /// Its virtual path (empty for assets made at runtime).
        path: AssetPath,
    },
    /// The asset's value was replaced in place; handles are unchanged.
    Reloaded {
        /// The asset's slot.
        id: HandleId,
        /// The asset's type.
        type_id: TypeId,
        /// Its virtual path.
        path: AssetPath,
    },
    /// The asset's value was dropped and its id retired.
    Unloaded {
        /// The slot the asset had.
        id: HandleId,
        /// The asset's type.
        type_id: TypeId,
        /// Its virtual path.
        path: AssetPath,
    },
    /// A load or reload failed. After a failed *reload* the previous
    /// value is still in place.
    Failed {
        /// The asset's slot.
        id: HandleId,
        /// The asset's type.
        type_id: TypeId,
        /// Its virtual path.
        path: AssetPath,
        /// Why it failed.
        error: AssetError,
    },
}

impl AssetEvent {
    /// The slot the event is about.
    #[must_use]
    pub fn id(&self) -> HandleId {
        match self {
            Self::Loaded { id, .. }
            | Self::Reloaded { id, .. }
            | Self::Unloaded { id, .. }
            | Self::Failed { id, .. } => *id,
        }
    }

    /// The path of the asset the event is about.
    #[must_use]
    pub fn path(&self) -> &AssetPath {
        match self {
            Self::Loaded { path, .. }
            | Self::Reloaded { path, .. }
            | Self::Unloaded { path, .. }
            | Self::Failed { path, .. } => path,
        }
    }

    /// The type of the asset the event is about.
    #[must_use]
    pub fn type_id(&self) -> TypeId {
        match self {
            Self::Loaded { type_id, .. }
            | Self::Reloaded { type_id, .. }
            | Self::Unloaded { type_id, .. }
            | Self::Failed { type_id, .. } => *type_id,
        }
    }

    /// Whether the event is about an asset of type `T`.
    #[must_use]
    pub fn is<T: 'static>(&self) -> bool {
        self.type_id() == TypeId::of::<T>()
    }
}
