//! Where asset bytes come from: loose directories, memory, and packs.
//!
//! Every source here passes the path it is asked for through
//! [`sanitize`](crate::path::sanitize) before it looks anything up, so a
//! path from data can never name a drive, a device, a parent directory or
//! a second spelling of a file.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use renew_asset::{IndexedEntry, IndexedPack, Pack, PackCodec};
use renew_platform::fs as os;

use crate::host_fs;
use crate::path::{MAX_PATH_BYTES, PathError, normalize, rooted, sanitize};

/// Lock a mutex, recovering the data if another thread panicked while
/// holding it. Every critical section in this crate is a handful of field
/// updates that leave the data consistent at each step.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A value that changes whenever a file's content changes. Compared for
/// equality only; the fields have no meaning across sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FileStamp {
    /// Modification time or a version counter, source-defined.
    pub modified: u64,
    /// Length of the content in bytes.
    pub len: u64,
}

/// Why a source could not serve a path. The virtual file system adds the
/// path and the source's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// The source holds no such file.
    NotFound,
    /// The path is not one a source may serve; see
    /// [`sanitize`](crate::path::sanitize).
    InvalidPath {
        /// The rule the path broke.
        reason: PathError,
    },
    /// The operating system refused or failed the read.
    Io {
        /// What the system reported.
        detail: String,
    },
    /// The source's own container is damaged or needs a codec it lacks.
    Corrupt {
        /// What was wrong.
        detail: String,
    },
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no such file"),
            Self::InvalidPath { reason } => write!(f, "{reason}"),
            Self::Io { detail } | Self::Corrupt { detail } => f.write_str(detail),
        }
    }
}

impl std::error::Error for SourceError {}

impl From<PathError> for SourceError {
    fn from(reason: PathError) -> Self {
        Self::InvalidPath { reason }
    }
}

/// A place asset bytes can be read from. Paths are relative to the
/// source's own root. The virtual file system only ever passes paths
/// that [`sanitize`](crate::path::sanitize) accepted; a source that can
/// be reached some other way should apply it itself, as the ones in this
/// crate do.
pub trait AssetSource: Send + Sync + 'static {
    /// The whole content of `path`.
    ///
    /// # Errors
    ///
    /// [`SourceError::NotFound`] when the source has no such file, another
    /// variant when it has one and cannot read it.
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError>;

    /// Whether the source holds a file at `path`.
    fn exists(&self, path: &str) -> bool;

    /// Every file in the source, as normalised paths relative to its root.
    ///
    /// # Errors
    ///
    /// A [`SourceError`] when the source cannot be enumerated.
    fn list(&self) -> Result<Vec<String>, SourceError>;

    /// A value that changes when the content of `path` changes, or `None`
    /// when the file is absent or the source cannot tell. Hot reload polls
    /// this. `len` must be the content's length in bytes.
    fn stamp(&self, path: &str) -> Option<FileStamp>;

    /// The size of `path` in bytes, or `None` when the file is absent or
    /// the source cannot tell without reading it.
    fn size(&self, path: &str) -> Option<u64> {
        self.stamp(path).map(|stamp| stamp.len)
    }

    /// Up to `len` bytes of `path` starting at byte `offset`: fewer when
    /// the file ends first, none at or past the end. This is how content
    /// that is too large to hold whole — music, video — is streamed. The
    /// default reads the whole file and slices it; sources that can seek
    /// override it.
    ///
    /// # Errors
    ///
    /// As [`AssetSource::read`].
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, SourceError> {
        let bytes = self.read(path)?;
        Ok(slice_range(&bytes, offset, len).to_vec())
    }
}

/// The part of `bytes` that `offset` and `len` select, clamped to its end.
fn slice_range(bytes: &[u8], offset: u64, len: usize) -> &[u8] {
    let start = usize::try_from(offset).map_or(bytes.len(), |start| start.min(bytes.len()));
    let end = start.saturating_add(len).min(bytes.len());
    bytes.get(start..end).unwrap_or(&[])
}

/// One file held by a [`MemorySource`].
#[derive(Debug)]
struct MemoryFile {
    bytes: Arc<[u8]>,
    version: u64,
}

/// Files held in memory. Cloning shares the same store, so a test or a
/// tool can keep one clone and change files after mounting the other.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    files: Arc<Mutex<MemoryFiles>>,
}

/// The shared store behind a [`MemorySource`].
#[derive(Debug, Default)]
struct MemoryFiles {
    files: BTreeMap<String, MemoryFile>,
    next_version: u64,
}

impl MemorySource {
    /// An empty source.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace the file at `path`. The path is normalised and
    /// must then pass [`sanitize`](crate::path::sanitize) — the same
    /// rule a directory or a pack applies, so content behaves alike from
    /// every source. Returns whether the file was stored. Replacing
    /// changes the file's stamp, which is what hot reload notices.
    // Almost every caller passes a literal it knows is fine.
    #[allow(clippy::must_use_candidate)]
    pub fn insert(&self, path: &str, bytes: impl Into<Vec<u8>>) -> bool {
        let Ok(path) = sanitize(&normalize(path)) else {
            return false;
        };
        let mut store = lock(&self.files);
        store.next_version += 1;
        let version = store.next_version;
        store.files.insert(
            path,
            MemoryFile {
                bytes: Arc::from(bytes.into()),
                version,
            },
        );
        true
    }

    /// Remove the file at `path`. Returns whether it was there.
    // The effect is the point; the result is a courtesy.
    #[allow(clippy::must_use_candidate)]
    pub fn remove(&self, path: &str) -> bool {
        sanitize(&normalize(path)).is_ok_and(|path| lock(&self.files).files.remove(&path).is_some())
    }

    /// How many files the source holds.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.files).files.len()
    }

    /// Whether the source holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl AssetSource for MemorySource {
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        let path = sanitize(path)?;
        lock(&self.files)
            .files
            .get(&path)
            .map(|file| file.bytes.to_vec())
            .ok_or(SourceError::NotFound)
    }

    fn exists(&self, path: &str) -> bool {
        sanitize(path).is_ok_and(|path| lock(&self.files).files.contains_key(&path))
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        Ok(lock(&self.files).files.keys().cloned().collect())
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        let path = sanitize(path).ok()?;
        lock(&self.files).files.get(&path).map(|file| FileStamp {
            modified: file.version,
            len: file.bytes.len() as u64,
        })
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, SourceError> {
        let path = sanitize(path)?;
        lock(&self.files)
            .files
            .get(&path)
            .map(|file| slice_range(&file.bytes, offset, len).to_vec())
            .ok_or(SourceError::NotFound)
    }
}

/// The most entries a [`DirectorySource`] listing visits before it
/// refuses, so that links arranged to multiply a tree cannot make a walk
/// unbounded.
const MAX_LISTING_ENTRIES: usize = os::WALK_LIMIT;

/// The most names one folder remembers as looked for and absent.
const MAX_ABSENT_NAMES: usize = 4096;

/// Whether the host's usual file systems ignore letter case, so that the
/// exact spelling of a name has to be checked against a listing.
const HOST_FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// The names in one folder, as of one modification time of that folder.
#[derive(Debug)]
struct FolderNames {
    modified: Option<u64>,
    /// Each name, with whether it is a link.
    names: BTreeMap<String, bool>,
    /// Names looked for since this modification time and not found, so
    /// that probing for one again costs no listing.
    absent: BTreeSet<String>,
    /// Whether the folder could be listed at all. A folder the process
    /// may enter but not list (execute without read permission) names
    /// nothing, and a name missing from that is unverified, not absent.
    listable: bool,
}

/// What a folder's listing says about one name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Listed {
    /// Listed under exactly this spelling; whether it is a link.
    Entry(bool),
    /// The listing lacks this spelling.
    Absent,
    /// The folder could not be listed, so the spelling cannot be checked.
    Unlisted,
}

/// Loose files under one directory.
///
/// A path is served only if [`rooted`](crate::path::rooted) accepts it —
/// so nothing outside the directory, no device and no second spelling of
/// a file can be reached — and, by default, only if it is spelled with
/// the letter case the file has on disk.
///
/// Directory and file links inside the root are followed, by reads and
/// by [`AssetSource::list`] alike, as long as what they lead to is itself
/// under the root; a link that leads out of it is treated as absent (and
/// a read of a path through it is refused as
/// [`PathError::OutsideRoot`]) unless
/// [`DirectorySource::follow_links_out_of_root`] allows it. A link back
/// up to a folder it sits in is not walked into: the files behind it are
/// listed under their plain paths, not under the endless spellings the
/// loop would give them.
#[derive(Clone, Debug)]
pub struct DirectorySource {
    root: PathBuf,
    strict_case: bool,
    links_out: bool,
    /// Where the root really is, once it has been found.
    resolved_root: Arc<Mutex<Option<PathBuf>>>,
    /// Folder listings kept for the exact-case and link checks.
    folders: Arc<Mutex<BTreeMap<PathBuf, FolderNames>>>,
}

impl DirectorySource {
    /// Serve the files under `root`. The directory is not touched until a
    /// file is asked for.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            strict_case: true,
            links_out: false,
            resolved_root: Arc::new(Mutex::new(None)),
            folders: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// The directory this source serves.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether a path must match the file's name on disk exactly, letter
    /// case included. On by default. Virtual paths are case-sensitive,
    /// but Windows and macOS folders are not; without this check a
    /// wrongly cased path would work from loose files and then fail from
    /// a pack or on another system, and a file an overlay hides could be
    /// reached by another spelling. The check keeps one listing per
    /// folder, refreshed when the folder changes, and remembers the names
    /// it did not find. (The same listings tell which names are links, so
    /// a path with no link on the way is never resolved.)
    #[must_use]
    pub fn strict_case(mut self, strict: bool) -> Self {
        self.strict_case = strict;
        self
    }

    /// Whether links inside the root may lead out of it. Off by default:
    /// what a link leads to must itself lie under the root, or the path is
    /// not served and not listed. Turn it on for a development tree that
    /// links a shared folder in from elsewhere; such content is then read,
    /// listed and packed like the rest. (Mounting the shared folder as a
    /// source of its own does the same without a link.)
    #[must_use]
    pub fn follow_links_out_of_root(mut self, follow: bool) -> Self {
        self.links_out = follow;
        self
    }

    /// The real path of a virtual path, or why it may not be served.
    fn real(&self, path: &str) -> Result<PathBuf, PathError> {
        rooted(&self.root, path)
    }

    /// Where the root really is, links resolved; `None` while it does not
    /// exist.
    fn resolved_root(&self) -> Option<PathBuf> {
        let mut known = lock(&self.resolved_root);
        if known.is_none() {
            *known = host_fs::resolved(&self.root);
        }
        known.clone()
    }

    /// Whether a resolved path may be served from this source.
    fn confines(&self, root: &Path, resolved: &Path) -> bool {
        self.links_out || resolved.starts_with(root)
    }

    /// The real path of `path` when it names an existing file spelled as
    /// on disk and lying under the root once links are resolved, with
    /// what the file system says about it.
    ///
    /// The folder listings on the way settle both questions: whether each
    /// name is spelled as listed, and whether any is a link. Only a path
    /// with a link on it (or a name the listings cannot place) is resolved
    /// to see where it really leads.
    fn locate(&self, path: &str) -> Result<(PathBuf, os::Metadata), SourceError> {
        let clean = sanitize(path)?;
        let real = self.real(&clean)?;
        let meta = os::metadata(&real).map_err(|error| fs_error(&error))?;
        if meta.is_dir {
            return Err(SourceError::NotFound);
        }
        let mut folder = self.root.clone();
        let (mut exact, mut through_link) = (true, false);
        for name in clean.split('/') {
            match self.listed(&folder, name) {
                Listed::Entry(is_link) => through_link |= is_link,
                Listed::Absent => {
                    // Not spelled as listed: where it leads is not known.
                    exact = false;
                    through_link = true;
                }
                // The spelling cannot be checked in a folder that cannot
                // be listed, and the file was opened by this name, so it
                // is served; where it leads is still checked below.
                Listed::Unlisted => through_link = true,
            }
            folder.push(name);
        }
        // A wrongly cased name only names the file where the host folds
        // case, so only there is it refused.
        let spelled = exact || !self.strict_case || !HOST_FOLDS_CASE;
        spelled.then_some(()).ok_or(SourceError::NotFound)?;
        if through_link && !self.links_out {
            let confined = self
                .resolved_root()
                .zip(host_fs::resolved(&real))
                .is_some_and(|(root, resolved)| self.confines(&root, &resolved));
            if !confined {
                return Err(PathError::OutsideRoot.into());
            }
        }
        Ok((real, meta))
    }

    /// Whether `folder` lists an entry spelled exactly `name`, with
    /// whether it is a link; whether it lacks one; or whether the folder
    /// could not be listed at all. A cached listing is trusted
    /// while the folder's modification time stands. A name it lacks is
    /// looked for once more in a fresh listing — the caller already knows
    /// the entry exists under some spelling, and a coarse clock can leave
    /// a new entry out of a listing — and then remembered as absent, so
    /// another probe for it costs no listing until the folder changes.
    /// The folder is listed without holding the lock other lookups need.
    fn listed(&self, folder: &Path, name: &str) -> Listed {
        let modified = os::metadata(folder).ok().and_then(|meta| meta.modified_ns);
        let mut absent = BTreeSet::new();
        if let Some(known) = lock(&self.folders).get(folder)
            && known.modified == modified
            && modified.is_some()
        {
            if let Some(is_link) = known.names.get(name) {
                return Listed::Entry(*is_link);
            }
            if known.absent.contains(name) {
                return if known.listable {
                    Listed::Absent
                } else {
                    Listed::Unlisted
                };
            }
            absent.clone_from(&known.absent);
        }
        let listing = host_fs::list(folder);
        let listable = listing.is_ok();
        let names: BTreeMap<String, bool> = listing
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| (entry.name, entry.is_link))
                    .collect()
            })
            .unwrap_or_default();
        let found = names.get(name).copied();
        if found.is_none() {
            if absent.len() >= MAX_ABSENT_NAMES {
                absent.clear();
            }
            absent.insert(name.to_string());
        }
        lock(&self.folders).insert(
            folder.to_path_buf(),
            FolderNames {
                modified,
                names,
                absent,
                listable,
            },
        );
        match found {
            Some(is_link) => Listed::Entry(is_link),
            None if listable => Listed::Absent,
            None => Listed::Unlisted,
        }
    }

    /// Every file under the root, following links whose target the
    /// source may serve. A folder whose resolved path is already on the
    /// way down from the root is not entered again, so a loop of links
    /// ends; a folder whose path is longer than a served path may be is
    /// not entered at all, since nothing below it could be read.
    fn walk(&self) -> Result<Vec<String>, SourceError> {
        self.walk_bounded(MAX_LISTING_ENTRIES)
    }

    /// [`DirectorySource::walk`] refusing a tree of more than `limit`
    /// entries.
    fn walk_bounded(&self, limit: usize) -> Result<Vec<String>, SourceError> {
        /// A folder still to be listed.
        struct Pending {
            real: PathBuf,
            relative: String,
            /// Index into `chain` of this folder's resolved path.
            node: usize,
        }
        let root_error = |error: &std::io::Error| match error.kind() {
            std::io::ErrorKind::NotFound => SourceError::NotFound,
            _ => SourceError::Io {
                detail: format!("listing {}: {error}", self.root.display()),
            },
        };
        let Some(root) = self.resolved_root() else {
            // Say why the root cannot be listed, if the system can tell.
            return Err(host_fs::list(&self.root)
                .map_or_else(|error| root_error(&error), |_| SourceError::NotFound));
        };
        // Each folder entered: its resolved path and the folder above it.
        let mut chain: Vec<(PathBuf, Option<usize>)> = vec![(root.clone(), None)];
        let mut files = Vec::new();
        let mut visited = 0usize;
        // Folders are listed when they are taken from the stack, so only
        // one listing is held at a time.
        let mut stack = vec![Pending {
            real: self.root.clone(),
            relative: String::new(),
            node: 0,
        }];
        while let Some(folder) = stack.pop() {
            let entries = match host_fs::list(&folder.real) {
                Ok(entries) => entries,
                Err(error) if folder.node == 0 => return Err(root_error(&error)),
                // A folder that vanished or cannot be read mid-walk is
                // left out rather than failing the whole listing.
                Err(_) => continue,
            };
            visited = visited.saturating_add(entries.len());
            if visited > limit {
                return Err(SourceError::Io {
                    detail: format!(
                        "{} holds more than {limit} entries, links followed",
                        self.root.display()
                    ),
                });
            }
            for entry in entries {
                let relative = if folder.relative.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{}/{}", folder.relative, entry.name)
                };
                if relative.len() > MAX_PATH_BYTES {
                    continue;
                }
                let real = folder.real.join(&entry.name);
                let (is_dir, resolved) = if entry.is_link {
                    // A link counts as what it leads to, when the source
                    // may serve that.
                    let Some(target) = host_fs::resolved(&real) else {
                        continue;
                    };
                    if !self.confines(&root, &target) {
                        continue;
                    }
                    (os::is_dir(&real), target)
                } else {
                    let parent = chain.get(folder.node).map_or(&root, |(path, _)| path);
                    (entry.is_dir, parent.join(&entry.name))
                };
                if !is_dir {
                    files.push(relative);
                    continue;
                }
                // Entering a folder already on the way down would loop.
                let mut above = Some(folder.node);
                while let Some((path, parent)) = above.and_then(|node| chain.get(node)) {
                    if *path == resolved {
                        break;
                    }
                    above = *parent;
                }
                if above.is_some() {
                    continue;
                }
                chain.push((resolved, Some(folder.node)));
                stack.push(Pending {
                    real,
                    relative,
                    node: chain.len() - 1,
                });
            }
        }
        files.sort_unstable();
        Ok(files)
    }
}

impl AssetSource for DirectorySource {
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        let (real, _) = self.locate(path)?;
        os::read(&real).map_err(|error| fs_error(&error))
    }

    fn exists(&self, path: &str) -> bool {
        self.locate(path).is_ok()
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, SourceError> {
        let (real, meta) = self.locate(path)?;
        let available = usize::try_from(meta.len.saturating_sub(offset)).unwrap_or(usize::MAX);
        let take = len.min(available);
        if take == 0 {
            return Ok(Vec::new());
        }
        os::read_range(&real, offset, take).map_err(|error| fs_error(&error))
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        self.walk()
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        let (_, meta) = self.locate(path).ok()?;
        Some(FileStamp {
            modified: meta.modified_ns.unwrap_or(0),
            len: meta.len,
        })
    }
}

/// A file-system failure as a source error.
fn fs_error(error: &os::FsError) -> SourceError {
    match error {
        os::FsError::NotFound { .. } => SourceError::NotFound,
        other => SourceError::Io {
            detail: other.to_string(),
        },
    }
}

/// Where a [`PackSource`] keeps its bytes.
enum Backing {
    /// A format-1 pack, validated once and unpacked into its entries:
    /// name to (content, recorded hash).
    Legacy(BTreeMap<String, (Vec<u8>, u64)>),
    /// A format-2 pack: its index, and where the entries are kept.
    Indexed { index: IndexedPack, store: Store },
}

/// Where the entries of a format-2 pack are kept.
enum Store {
    /// The pack held whole.
    Memory(Vec<u8>),
    /// The pack on disk: only the index is in memory.
    File(PathBuf),
}

/// A pack file as a source.
///
/// Format-2 packs (see `renew_asset::IndexedPackWriter`) are looked up by
/// path hash and can be read one entry at a time from disk. Format-1 packs
/// are supported for small bundles: they are validated once and unpacked
/// into memory. Packs never change under a running game, so
/// [`AssetSource::stamp`] reports a constant.
///
/// A pack is content like any other: an entry is served only under a
/// name [`sanitize`](crate::path::sanitize) accepts unchanged. Entries
/// with any other name can be neither read nor listed.
pub struct PackSource {
    backing: Backing,
    codecs: Vec<Arc<dyn PackCodec>>,
    verify: bool,
    /// The compressed entries decoded most recently, least recent first,
    /// so that reading a few of them in ranges — several streams at once
    /// — decodes each once.
    decoded: Mutex<Vec<(IndexedEntry, Arc<[u8]>)>>,
}

/// How many decoded compressed entries a [`PackSource`] keeps for ranged
/// reads.
const DECODED_ENTRIES: usize = 4;

/// How many bytes of decoded entries a [`PackSource`] keeps for ranged
/// reads; the entry read last is kept whatever its size.
const DECODED_BYTES: usize = 64 << 20;

impl fmt::Debug for PackSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.backing {
            Backing::Legacy(_) => "format 1, in memory",
            Backing::Indexed {
                store: Store::Memory(_),
                ..
            } => "format 2, in memory",
            Backing::Indexed {
                store: Store::File(_),
                ..
            } => "format 2, on disk",
        };
        f.debug_struct("PackSource")
            .field("backing", &kind)
            .field("codecs", &self.codecs.len())
            .finish_non_exhaustive()
    }
}

/// Describe a pack failure as a source error.
fn corrupt(error: &dyn fmt::Display) -> SourceError {
    SourceError::Corrupt {
        detail: error.to_string(),
    }
}

/// Whether `name` is exactly what the path gate would make of it.
fn is_clean(name: &str) -> bool {
    sanitize(name).is_ok_and(|clean| clean == name)
}

impl PackSource {
    /// Wrap a backing with default settings.
    fn with_backing(backing: Backing) -> Self {
        Self {
            backing,
            codecs: Vec::new(),
            verify: true,
            decoded: Mutex::new(Vec::new()),
        }
    }

    /// Use a pack already in memory. Either format is accepted.
    ///
    /// # Errors
    ///
    /// [`SourceError::Corrupt`] describing why the bytes are not a pack.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, SourceError> {
        let backing = if IndexedPack::is_indexed(&bytes) {
            let index = IndexedPack::parse(&bytes).map_err(|error| corrupt(&error))?;
            Backing::Indexed {
                index,
                store: Store::Memory(bytes),
            }
        } else {
            let pack = Pack::read(&bytes).map_err(|error| corrupt(&error))?;
            Backing::Legacy(
                pack.entries()
                    .map(|entry| (entry.name.to_string(), (entry.bytes.to_vec(), entry.hash)))
                    .collect(),
            )
        };
        Ok(Self::with_backing(backing))
    }

    /// Open a pack on disk. For a format-2 pack only the header and index
    /// are read now, and each later read fetches exactly one entry's
    /// bytes; a format-1 pack is read whole, as [`PackSource::from_bytes`]
    /// would.
    ///
    /// # Errors
    ///
    /// [`SourceError::Io`] when the file cannot be read and
    /// [`SourceError::Corrupt`] when it is not a pack.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, SourceError> {
        let path = path.into();
        let io = |error: os::FsError| SourceError::Io {
            detail: error.to_string(),
        };
        let size = os::metadata(&path).map_err(io)?.len;
        let header_len = IndexedPack::HEADER_BYTES.min(usize::try_from(size).unwrap_or(usize::MAX));
        let header = os::read_range(&path, 0, header_len).map_err(io)?;
        if !IndexedPack::is_indexed(&header) {
            return Self::from_bytes(os::read(&path).map_err(io)?);
        }
        let prefix_len = IndexedPack::prefix_len(&header).map_err(|error| corrupt(&error))?;
        // The header is not trusted to size a read: an index larger than
        // the file itself is refused before anything is allocated for it.
        if prefix_len as u64 > size {
            return Err(SourceError::Corrupt {
                detail: format!(
                    "the pack's index claims {prefix_len} bytes but the file holds {size}"
                ),
            });
        }
        let prefix = os::read_range(&path, 0, prefix_len).map_err(io)?;
        let index = IndexedPack::parse_prefix(&prefix).map_err(|error| corrupt(&error))?;
        if index.total_len() != size {
            return Err(SourceError::Corrupt {
                detail: format!(
                    "the pack describes {} bytes but the file holds {size}",
                    index.total_len()
                ),
            });
        }
        Ok(Self::with_backing(Backing::Indexed {
            index,
            store: Store::File(path),
        }))
    }

    /// Add a codec for entries stored compressed with it.
    #[must_use]
    pub fn with_codec(mut self, codec: Arc<dyn PackCodec>) -> Self {
        self.codecs.push(codec);
        self
    }

    /// Whether each entry's content hash is checked when the whole entry
    /// is read. On by default; turning it off skips one pass over the
    /// bytes. Ranged reads of uncompressed entries are never checked:
    /// they do not see the whole entry.
    #[must_use]
    pub fn verify_hashes(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }

    /// How many entries the pack holds, servable or not.
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.backing {
            Backing::Legacy(entries) => entries.len(),
            Backing::Indexed { index, .. } => index.len(),
        }
    }

    /// Whether the pack holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The codec an entry needs, if this source was given it.
    fn codec_for(&self, entry: &IndexedEntry) -> Option<&dyn PackCodec> {
        self.codecs
            .iter()
            .find(|codec| codec.id() == entry.codec)
            .map(AsRef::as_ref)
    }

    /// The stored bytes of `entry` in a pack held in memory.
    fn stored_in<'b>(
        bytes: &'b [u8],
        entry: &IndexedEntry,
        path: &str,
    ) -> Result<&'b [u8], SourceError> {
        usize::try_from(entry.offset)
            .ok()
            .zip(usize::try_from(entry.stored_len).ok())
            .and_then(|(start, len)| bytes.get(start..start.checked_add(len)?))
            .ok_or_else(|| SourceError::Corrupt {
                detail: format!("entry `{path}` lies outside the pack"),
            })
    }

    /// The whole content of a format-2 entry.
    fn read_entry(
        &self,
        index: &IndexedPack,
        store: &Store,
        entry: &IndexedEntry,
        path: &str,
    ) -> Result<Vec<u8>, SourceError> {
        let codec = self.codec_for(entry);
        match store {
            Store::Memory(bytes) => {
                let stored = Self::stored_in(bytes, entry, path)?;
                index.decode(entry, stored, codec, self.verify)
            }
            Store::File(file) => {
                // Past the address space nothing can be read; asking for
                // everything yields a short read, which decoding refuses.
                let len = usize::try_from(entry.stored_len).unwrap_or(usize::MAX);
                let stored =
                    os::read_range(file, entry.offset, len).map_err(|error| fs_error(&error))?;
                // Owning the bytes just read, an uncompressed entry is
                // returned as it is rather than copied again.
                index.decode_owned(entry, stored, codec, self.verify)
            }
        }
        .map_err(|error| corrupt(&error))
    }

    /// The content of a compressed entry, decoded once while it is among
    /// the few entries being read in ranges. Entries are told apart by
    /// their whole index record, never by where they start alone, so two
    /// entries a crafted index places at one offset are never confused.
    fn decoded_entry(
        &self,
        index: &IndexedPack,
        store: &Store,
        entry: &IndexedEntry,
        path: &str,
    ) -> Result<Arc<[u8]>, SourceError> {
        {
            let mut decoded = lock(&self.decoded);
            if let Some(at) = decoded.iter().position(|(known, _)| known == entry) {
                // Most recently used last.
                let hit = decoded.remove(at);
                let bytes = Arc::clone(&hit.1);
                decoded.push(hit);
                return Ok(bytes);
            }
        }
        let bytes: Arc<[u8]> = Arc::from(self.read_entry(index, store, entry, path)?);
        let mut decoded = lock(&self.decoded);
        decoded.push((*entry, Arc::clone(&bytes)));
        // Keep a few streams' worth; the newest stays whatever its size.
        let mut held: usize = decoded.iter().map(|(_, bytes)| bytes.len()).sum();
        while decoded.len() > DECODED_ENTRIES || (decoded.len() > 1 && held > DECODED_BYTES) {
            let (_, dropped) = decoded.remove(0);
            held = held.saturating_sub(dropped.len());
        }
        Ok(bytes)
    }
}

impl AssetSource for PackSource {
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        let path = sanitize(path)?;
        match &self.backing {
            Backing::Legacy(entries) => entries
                .get(&path)
                .map(|(bytes, _)| bytes.clone())
                .ok_or(SourceError::NotFound),
            Backing::Indexed { index, store } => {
                let entry = index.find(&path).ok_or(SourceError::NotFound)?;
                self.read_entry(index, store, entry, &path)
            }
        }
    }

    fn exists(&self, path: &str) -> bool {
        let Ok(path) = sanitize(path) else {
            return false;
        };
        match &self.backing {
            Backing::Legacy(entries) => entries.contains_key(&path),
            Backing::Indexed { index, .. } => index.find(&path).is_some(),
        }
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        let names: Vec<String> = match &self.backing {
            Backing::Legacy(entries) => entries.keys().cloned().collect(),
            Backing::Indexed { index, .. } => index.names().map(str::to_string).collect(),
        };
        Ok(names.into_iter().filter(|name| is_clean(name)).collect())
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, SourceError> {
        let path = sanitize(path)?;
        let (index, store, entry) = match &self.backing {
            Backing::Legacy(entries) => {
                return entries
                    .get(&path)
                    .map(|(bytes, _)| slice_range(bytes, offset, len).to_vec())
                    .ok_or(SourceError::NotFound);
            }
            Backing::Indexed { index, store } => (
                index,
                store,
                index.find(&path).ok_or(SourceError::NotFound)?,
            ),
        };
        if entry.codec != renew_asset::CODEC_STORED {
            let bytes = self.decoded_entry(index, store, entry, &path)?;
            return Ok(slice_range(&bytes, offset, len).to_vec());
        }
        // An uncompressed entry is read in place: only the bytes asked
        // for are copied or fetched.
        match store {
            Store::Memory(bytes) => {
                let stored = Self::stored_in(bytes, entry, &path)?;
                Ok(slice_range(stored, offset, len).to_vec())
            }
            Store::File(file) => {
                let available = entry.stored_len.saturating_sub(offset);
                let take = len.min(usize::try_from(available).unwrap_or(usize::MAX));
                if take == 0 {
                    return Ok(Vec::new());
                }
                os::read_range(file, entry.offset.saturating_add(offset), take)
                    .map_err(|error| fs_error(&error))
            }
        }
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        let path = sanitize(path).ok()?;
        match &self.backing {
            Backing::Legacy(entries) => entries.get(&path).map(|(bytes, hash)| FileStamp {
                modified: *hash,
                len: bytes.len() as u64,
            }),
            Backing::Indexed { index, .. } => index.find(&path).map(|entry| FileStamp {
                modified: entry.hash,
                len: entry.raw_len,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_over_the_entry_limit_is_refused_and_one_at_it_is_listed() {
        let dir = crate::tests::scratch("walk-limit");
        for name in ["a.txt", "b.txt", "c.txt"] {
            renew_platform::fs::write(&dir.join(name), b"x").expect("write");
        }
        let source = DirectorySource::new(&dir);
        assert_eq!(
            source.walk_bounded(3).expect("listing"),
            ["a.txt", "b.txt", "c.txt"]
        );
        let error = source.walk_bounded(2).unwrap_err();
        assert!(
            matches!(&error, SourceError::Io { detail } if detail.contains("more than 2 entries")),
            "{error}"
        );
        let _ = renew_platform::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_entry_that_lies_outside_the_bytes_of_a_pack_is_corrupt() {
        let mut builder = renew_asset::IndexedPackBuilder::new();
        builder.insert("a.txt", b"0123456789").expect("insert");
        let packed = builder.finish().expect("pack");
        let index = IndexedPack::parse(&packed).expect("index");
        let entry = *index.find("a.txt").expect("entry");
        // The same index over bytes that were cut short.
        let cut = PackSource::with_backing(Backing::Indexed {
            index,
            store: Store::Memory(packed[..packed.len() - 8].to_vec()),
        });
        for error in [
            cut.read("a.txt").unwrap_err(),
            cut.read_range("a.txt", 0, 4).unwrap_err(),
        ] {
            assert!(
                matches!(&error, SourceError::Corrupt { detail } if detail.contains("lies outside the pack")),
                "{error}"
            );
        }
        assert_eq!(entry.raw_len, 10);
    }
}
