//! Filesystem operations: whole files and byte ranges, directory
//! listings and metadata, replacement by rename, and the per-user
//! directories. Every call opens, does one thing and closes; there is no
//! streaming handle to own.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::ErrorKind;

/// Why a filesystem operation failed — always carrying the path.
#[derive(Debug)]
#[non_exhaustive]
pub enum FsError {
    /// Nothing exists at the path.
    NotFound {
        /// The path that was asked for.
        path: PathBuf,
    },
    /// The operating system refused access to the path.
    PermissionDenied {
        /// The path that was asked for.
        path: PathBuf,
    },
    /// A bounded read was asked for and the file is larger than the
    /// caller allowed (only [`read_to_string_bounded`] and
    /// [`read_bounded`] produce this).
    TooLarge {
        /// The file that is too large.
        path: PathBuf,
        /// The limit the caller set, in bytes.
        limit: usize,
    },
    /// Text was requested and the content is not UTF-8
    /// (only [`read_to_string`] and [`read_to_string_bounded`] produce
    /// this).
    InvalidUtf8 {
        /// The file that is not text.
        path: PathBuf,
    },
    /// Any other failure, classified by kind.
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// What kind of failure the operating system reported.
        kind: ErrorKind,
    },
    /// Another process holds the file open in a way that forbids the
    /// operation (a sharing or lock violation on Windows). Usually
    /// temporary: a scanner, a sync client, an editor. Produced by
    /// [`rename`], [`copy`] and [`write_atomic`] after their retries.
    InUse {
        /// The file that is in use.
        path: PathBuf,
    },
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { path } => write!(f, "not found: {}", path.display()),
            Self::PermissionDenied { path } => {
                write!(f, "permission denied: {}", path.display())
            }
            Self::TooLarge { path, limit } => {
                write!(f, "larger than the {limit}-byte limit: {}", path.display())
            }
            Self::InvalidUtf8 { path } => {
                write!(f, "not valid UTF-8: {}", path.display())
            }
            Self::Io { path, kind } => write!(f, "{kind}: {}", path.display()),
            Self::InUse { path } => {
                write!(f, "in use by another process: {}", path.display())
            }
        }
    }
}

impl std::error::Error for FsError {}

/// Classification for byte-level operations: `InvalidData` here is NOT a
/// text-encoding problem, so it stays a plain [`FsError::Io`].
fn classify(path: &Path, error: &std::io::Error) -> FsError {
    let path = path.to_path_buf();
    match error.kind() {
        ErrorKind::NotFound => FsError::NotFound { path },
        ErrorKind::PermissionDenied => FsError::PermissionDenied { path },
        kind => FsError::Io { path, kind },
    }
}

/// Whether `error` is Windows saying another handle is in the way: a
/// sharing violation (32) or a lock violation (33).
fn is_in_use(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// Whether another process holds `path` open in a way that forbids
/// deleting or replacing it. Windows reports a held *destination* of a
/// rename as access denied rather than as a sharing violation, so a
/// refusal is told apart from a read-only file or a missing right by
/// asking for delete access with every kind of sharing allowed: only
/// another handle that withholds delete sharing makes that fail with a
/// sharing violation. The probe handle is closed at once.
#[cfg(windows)]
fn held_by_another(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_READ_WRITE_DELETE: u32 = 0x1 | 0x2 | 0x4;
    std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(SHARE_READ_WRITE_DELETE)
        .open(path)
        .is_err_and(|error| is_in_use(&error))
}

#[cfg(not(windows))]
const fn held_by_another(_path: &Path) -> bool {
    false
}

/// Classification for an operation on two paths (`from` → `to`), naming
/// the one at fault: a missing source names the source, a missing
/// destination directory names the destination, a file another process
/// holds is named as [`FsError::InUse`] whichever side it is on (the
/// source when both are held, or when the operating system says the
/// source is shared and neither probe can tell), and any other refusal
/// names the destination when it exists (it is the file being
/// replaced) and the source otherwise.
fn classify_pair(from: &Path, to: &Path, error: &std::io::Error) -> FsError {
    classify_pair_with(from, to, error, is_in_use(error), &held_by_another)
}

/// [`classify_pair`] with the two host questions answered by the caller:
/// whether `error` is a sharing violation, and which paths another
/// process holds. Separate so every branch can be exercised on any host.
fn classify_pair_with(
    from: &Path,
    to: &Path,
    error: &std::io::Error,
    in_use: bool,
    held_by_another: &dyn Fn(&Path) -> bool,
) -> FsError {
    if error.kind() == ErrorKind::NotFound {
        return classify(if from.exists() { to } else { from }, error);
    }
    if (in_use || error.kind() == ErrorKind::PermissionDenied)
        && let Some(held) = [from, to].into_iter().find(|path| held_by_another(path))
    {
        return FsError::InUse {
            path: held.to_path_buf(),
        };
    }
    if in_use {
        // A sharing violation on a rename is usually the file being
        // moved; the destination only when the source is gone.
        return FsError::InUse {
            path: if from.exists() { from } else { to }.to_path_buf(),
        };
    }
    classify(if to.exists() { to } else { from }, error)
}

/// Run `operation`, retrying a few times with a short, growing pause
/// while Windows reports the file as in use or access as denied — the
/// usual signs of a scanner or sync client that has just opened it and
/// will let go within milliseconds. About 150 ms in all before giving
/// up; elsewhere the operation runs once.
fn retry_while_busy<T>(operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    retry_busy(cfg!(windows), operation)
}

/// [`retry_while_busy`] with the host decision made by the caller.
fn retry_busy<T>(
    retries: bool,
    mut operation: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut pause_ms = 10;
    loop {
        match operation() {
            Err(error)
                if retries
                    && pause_ms <= 80
                    && (is_in_use(&error) || error.kind() == ErrorKind::PermissionDenied) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                pause_ms *= 2;
            }
            result => return result,
        }
    }
}

/// Classification for text reads, where `InvalidData` means exactly
/// "the bytes are not UTF-8".
fn classify_text(path: &Path, error: &std::io::Error) -> FsError {
    if error.kind() == ErrorKind::InvalidData {
        FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        }
    } else {
        classify(path, error)
    }
}

/// Read a whole file.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn read(path: &Path) -> Result<Vec<u8>, FsError> {
    std::fs::read(path).map_err(|error| classify(path, &error))
}

/// Read a whole file as UTF-8 text.
///
/// # Errors
///
/// [`FsError`] naming the path; non-UTF-8 content is
/// [`FsError::InvalidUtf8`].
pub fn read_to_string(path: &Path) -> Result<String, FsError> {
    std::fs::read_to_string(path).map_err(|error| classify_text(path, &error))
}

/// Read a whole file as UTF-8 text, refusing anything past `limit`
/// bytes.
///
/// [`read_to_string`] allocates whatever the file holds, which is fine
/// for content the engine wrote and wrong for content it did not. A
/// parser can validate a hostile file only once it is in memory, so the
/// only place a size limit can actually be enforced is here, before the
/// allocation happens; a bound declared inside a parser is decorative.
///
/// The limit is applied to the bytes actually read, not to the size the
/// filesystem reports. Reported sizes can be stale, absent, or a lie
/// about a growing or synthetic file, so this reads at most one byte
/// past the limit and refuses if that byte exists — which costs nothing
/// and cannot be fooled.
///
/// # Errors
///
/// [`FsError::TooLarge`] naming the limit when the file exceeds it;
/// otherwise as [`read_to_string`].
pub fn read_to_string_bounded(path: &Path, limit: usize) -> Result<String, FsError> {
    use std::io::Read as _;

    let file = std::fs::File::open(path).map_err(|error| classify(path, &error))?;
    // One byte past the limit is enough to tell "at the limit" from
    // "over it" without reading a byte more than that.
    //
    // Bytes first, decoding second, and the order is load-bearing.
    // Decoding the truncated read would report a character the cut
    // happened to split as invalid text — true about the bytes read, and
    // misleading about the file, whose only fault is its size. Checking
    // the length before anything is decoded makes size win, which is the
    // right precedence: an oversized file is oversized whatever its
    // contents turn out to be.
    let mut bytes = Vec::new();
    let read = file
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| classify(path, &error))?;
    if read > limit {
        return Err(FsError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    // Takes the buffer rather than copying it, so this costs no more
    // than reading into a `String` did.
    String::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
        path: path.to_path_buf(),
    })
}

/// Write a whole file, replacing any existing content.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn write(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    std::fs::write(path, contents).map_err(|error| classify(path, &error))
}

/// Append `contents` to the file at `path`, creating it if it is not
/// there.
///
/// **Open, append, close, once per call — deliberately.** A log that
/// holds a file handle open must decide who closes it and when, and a
/// diagnostic that is only written when something has already gone wrong
/// is the wrong place to spend that complexity. The cost is a syscall
/// per record on a path that is silent in a healthy run.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn append(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(contents))
        .map_err(|error| classify(path, &error))
}

/// Whether the path exists right now. Honest about failure: an
/// inaccessible parent is an error, not `false`. Like every existence
/// check, the answer can be stale by the time it is used — open the
/// file and handle the error where that matters.
///
/// # Errors
///
/// [`FsError`] when existence cannot be determined.
pub fn exists(path: &Path) -> Result<bool, FsError> {
    path.try_exists().map_err(|error| classify(path, &error))
}

/// One child of a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// File name only (no directory part).
    pub name: String,
    /// Whether the child is a directory (symbolic links are followed).
    pub is_dir: bool,
}

/// What the filesystem knows about one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// Size in bytes (0 for directories).
    pub len: u64,
    /// Whether the path is a directory.
    pub is_dir: bool,
    /// Last modification, nanoseconds since the Unix epoch; `None` where
    /// the platform cannot say.
    pub modified_ns: Option<u64>,
}

/// One entry found by [`walk_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkEntry {
    /// The entry's full path (the walked root joined with `relative`).
    pub path: PathBuf,
    /// The path below the walked root, components joined with `/` on
    /// every operating system, so it can be used as a stable key.
    pub relative: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Size in bytes (0 for directories).
    pub len: u64,
    /// Last modification, nanoseconds since the Unix epoch.
    pub modified_ns: Option<u64>,
}

fn modified_ns_of(meta: &std::fs::Metadata) -> Option<u64> {
    let since_epoch = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    u64::try_from(since_epoch.as_nanos()).ok()
}

fn metadata_from(meta: &std::fs::Metadata) -> Metadata {
    let is_dir = meta.is_dir();
    Metadata {
        len: if is_dir { 0 } else { meta.len() },
        is_dir,
        modified_ns: modified_ns_of(meta),
    }
}

/// Size, kind and modification time of `path`. Symbolic links are
/// followed.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn metadata(path: &Path) -> Result<Metadata, FsError> {
    std::fs::metadata(path)
        .map(|meta| metadata_from(&meta))
        .map_err(|error| classify(path, &error))
}

/// Size of the file at `path`, in bytes.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn file_size(path: &Path) -> Result<u64, FsError> {
    metadata(path).map(|meta| meta.len)
}

/// Last modification of `path`, nanoseconds since the Unix epoch, or
/// `None` where the platform cannot say.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn modified_ns(path: &Path) -> Result<Option<u64>, FsError> {
    metadata(path).map(|meta| meta.modified_ns)
}

/// Whether `path` is an existing regular file. Any failure to find out
/// is `false`.
#[must_use]
pub fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Whether `path` is an existing directory. Any failure to find out is
/// `false`.
#[must_use]
pub fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The children of `path`, sorted by `name` (byte order) so a walk is
/// deterministic. Entries whose name is not UTF-8 are skipped.
///
/// # Errors
///
/// [`FsError`] naming the directory, classified by kind.
pub fn read_dir(path: &Path) -> Result<Vec<DirEntry>, FsError> {
    let mut entries = Vec::new();
    let listing = std::fs::read_dir(path).map_err(|error| classify(path, &error))?;
    for entry in listing {
        let entry = entry.map_err(|error| classify(path, &error))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // `metadata` follows links; a dangling link falls back to what
        // the directory itself says about the entry.
        let is_dir = std::fs::metadata(entry.path()).map_or_else(
            |_| entry.file_type().is_ok_and(|kind| kind.is_dir()),
            |meta| meta.is_dir(),
        );
        entries.push(DirEntry { name, is_dir });
    }
    entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Ok(entries)
}

/// Every file and directory below `root`, sorted by relative path.
///
/// `max_depth` bounds how far down the walk goes: `1` lists only the
/// children of `root`, `2` their children too. A link to a directory
/// (a symbolic link, or a junction on Windows) is listed but not walked
/// into, so a link back up the tree cannot multiply the walk. Entries
/// whose name is not UTF-8 are skipped, and a child that vanishes or a
/// sub-directory that cannot be listed mid-walk is left out rather than
/// failing the whole walk. At most [`WALK_LIMIT`] entries are returned;
/// use [`walk_dir_bounded`] to choose the bound.
///
/// # Errors
///
/// [`FsError`] naming `root` if it cannot be listed, and
/// [`FsError::TooLarge`] past [`WALK_LIMIT`] entries.
pub fn walk_dir(root: &Path, max_depth: usize) -> Result<Vec<WalkEntry>, FsError> {
    walk_dir_bounded(root, max_depth, WALK_LIMIT)
}

/// The most entries [`walk_dir`] returns before refusing.
pub const WALK_LIMIT: usize = 1 << 20;

/// [`walk_dir`] with a bound of `max_entries` entries.
///
/// # Errors
///
/// [`FsError`] naming `root` if it cannot be listed, and
/// [`FsError::TooLarge`] (naming `root`, with `max_entries` as the
/// limit) when the walk finds more entries than that.
pub fn walk_dir_bounded(
    root: &Path,
    max_depth: usize,
    max_entries: usize,
) -> Result<Vec<WalkEntry>, FsError> {
    let mut found = Vec::new();
    // (directory, its relative path, its depth below the root)
    let mut pending: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((directory, prefix, depth)) = pending.pop() {
        if depth >= max_depth {
            continue;
        }
        let children = match read_dir(&directory) {
            Ok(children) => children,
            Err(error) if depth == 0 => return Err(error),
            Err(_) => continue,
        };
        for child in children {
            let path = directory.join(&child.name);
            let relative = if prefix.is_empty() {
                child.name.clone()
            } else {
                format!("{prefix}/{}", child.name)
            };
            let Ok(meta) = metadata(&path) else {
                continue;
            };
            let is_link =
                std::fs::symlink_metadata(&path).is_ok_and(|own| own.file_type().is_symlink());
            if meta.is_dir && !is_link {
                pending.push((path.clone(), relative.clone(), depth.saturating_add(1)));
            }
            if found.len() >= max_entries {
                return Err(FsError::TooLarge {
                    path: root.to_path_buf(),
                    limit: max_entries,
                });
            }
            found.push(WalkEntry {
                path,
                relative,
                is_dir: meta.is_dir,
                len: meta.len,
                modified_ns: meta.modified_ns,
            });
        }
    }
    found.sort_by(|a, b| a.relative.as_bytes().cmp(b.relative.as_bytes()));
    Ok(found)
}

/// Read a whole file, refusing anything past `limit` bytes.
///
/// The byte-level sibling of [`read_to_string_bounded`], with the same
/// rule: the limit is applied to the bytes actually read, never to the
/// size the filesystem reports.
///
/// # Errors
///
/// [`FsError::TooLarge`] naming the limit when the file exceeds it;
/// otherwise as [`read`].
pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
    use std::io::Read as _;

    let file = std::fs::File::open(path).map_err(|error| classify(path, &error))?;
    let mut bytes = Vec::new();
    let read = file
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| classify(path, &error))?;
    if read > limit {
        return Err(FsError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    Ok(bytes)
}

/// Exactly `len` bytes starting at `offset`.
///
/// The buffer grows with what is actually read, so asking for more than
/// the file holds costs the file's size and not the number asked for.
///
/// # Errors
///
/// A file shorter than `offset + len` is an
/// `FsError::Io { kind: ErrorKind::UnexpectedEof, .. }`; otherwise as
/// [`read`].
pub fn read_range(path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let mut file = std::fs::File::open(path).map_err(|error| classify(path, &error))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| classify(path, &error))?;
    let mut bytes = Vec::new();
    let read = file
        .take(len as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| classify(path, &error))?;
    if read != len {
        return Err(FsError::Io {
            path: path.to_path_buf(),
            kind: ErrorKind::UnexpectedEof,
        });
    }
    Ok(bytes)
}

/// Create `path` and every missing parent. Succeeds when it already
/// exists.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn create_dir_all(path: &Path) -> Result<(), FsError> {
    std::fs::create_dir_all(path).map_err(|error| classify(path, &error))
}

/// Delete one file. A file that is already gone is
/// [`FsError::NotFound`].
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn remove_file(path: &Path) -> Result<(), FsError> {
    std::fs::remove_file(path).map_err(|error| classify(path, &error))
}

/// Delete one file if it is there. Answers whether anything was deleted.
///
/// # Errors
///
/// [`FsError`] naming the path for every failure except "not found".
pub fn remove_file_if_exists(path: &Path) -> Result<bool, FsError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(classify(path, &error)),
    }
}

/// Delete one empty directory.
///
/// # Errors
///
/// [`FsError`] naming the path; a directory that still has children is
/// an [`FsError::Io`].
pub fn remove_dir(path: &Path) -> Result<(), FsError> {
    std::fs::remove_dir(path).map_err(|error| classify(path, &error))
}

/// Delete a directory and everything below it.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn remove_dir_all(path: &Path) -> Result<(), FsError> {
    std::fs::remove_dir_all(path).map_err(|error| classify(path, &error))
}

/// Rename or move a file, replacing the destination if it exists.
///
/// Within one volume the replacement is a single step: a reader sees
/// either the old destination or the new one, never a mixture. That is
/// what write-temporary-then-rename relies on.
///
/// On Windows a destination or source briefly held open by another
/// process (a virus scanner, a sync client) is retried for about 150 ms
/// before the rename fails.
///
/// # Errors
///
/// [`FsError`] naming the path at fault: `from` if it is missing, `to`
/// if its directory is missing or it exists and cannot be replaced,
/// otherwise `from`. [`FsError::InUse`] when another process holds the
/// file.
pub fn rename(from: &Path, to: &Path) -> Result<(), FsError> {
    retry_while_busy(|| std::fs::rename(from, to)).map_err(|error| classify_pair(from, to, &error))
}

/// Copy a file's contents to `to`, replacing it. Answers the number of
/// bytes copied.
///
/// # Errors
///
/// As [`rename`]: the path at fault is named.
pub fn copy(from: &Path, to: &Path) -> Result<u64, FsError> {
    retry_while_busy(|| std::fs::copy(from, to)).map_err(|error| classify_pair(from, to, &error))
}

/// Write a whole file and force it to the storage device before
/// returning.
///
/// [`write()`] hands the bytes to the operating system, which may hold
/// them in memory for seconds. This one returns only when the device has
/// them, which is the difference between surviving a crashed process and
/// surviving a power cut.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn write_synced(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    use std::io::Write as _;
    std::fs::File::create(path)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .map_err(|error| classify(path, &error))
}

/// Write a whole file as a **new** file and force it to the storage
/// device: whatever is at `path` first is removed — a symbolic link
/// itself, never what it points to — so a link planted at a temporary
/// name cannot redirect the write. For the temporary file of a
/// write-then-rename.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind; also if something
/// appears at `path` between the removal and the creation.
pub fn write_new_synced(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    use std::io::Write as _;
    remove_file_if_exists(path)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .map_err(|error| classify(path, &error))
}

/// Append to a file (creating it if needed) and force the result to the
/// storage device before returning.
///
/// # Errors
///
/// [`FsError`] naming the path, classified by kind.
pub fn append_synced(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .map_err(|error| classify(path, &error))
}

/// Make a rename or a newly created file inside `directory` durable.
///
/// On Unix a rename is recorded in the directory, and the directory has
/// to be flushed like any file. Other systems have no such call and this
/// does nothing there.
///
/// # Errors
///
/// [`FsError`] naming the directory, classified by kind.
pub fn sync_dir(directory: &Path) -> Result<(), FsError> {
    #[cfg(unix)]
    {
        std::fs::File::open(directory)
            .and_then(|handle| handle.sync_all())
            .map_err(|error| classify(directory, &error))
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

/// `path` with `suffix` appended to its file name (`save.dat` and
/// `.tmp` give `save.dat.tmp`), which keeps the sibling on the same
/// volume as the file it stands beside.
#[must_use]
pub fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Replace a file so that a reader sees either all of the old content or
/// all of the new.
///
/// The bytes go to `<name>.tmp` beside the target (created fresh: a
/// link already at that name is removed, not followed), are forced to
/// the device, and the temporary file is then renamed over the target. A
/// crash at any point leaves the old file intact.
///
/// The target is replaced as a directory entry: if it was a symbolic
/// link, the link is replaced by a regular file (its old destination is
/// untouched), and the new file has default permissions rather than the
/// old file's.
///
/// # Errors
///
/// [`FsError`] naming whichever path failed — the target, when it is
/// the file that cannot be replaced. A failed rename removes the
/// temporary file again.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), FsError> {
    let temporary = sibling_with_suffix(path, ".tmp");
    write_new_synced(&temporary, contents)?;
    if let Err(error) = rename(&temporary, path) {
        // Best effort: the rename's failure is the one worth reporting.
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => sync_dir(parent),
        _ => Ok(()),
    }
}

/// Which of the per-user directories is being asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserDir {
    Data,
    Config,
    Cache,
}

/// Which operating system's rules place the per-user directories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OsFamily {
    Windows,
    MacOs,
    /// Linux and every other Unix: the XDG base-directory rules.
    Xdg,
}

const HOST_FAMILY: OsFamily = if cfg!(windows) {
    OsFamily::Windows
} else if cfg!(any(target_os = "macos", target_os = "ios")) {
    OsFamily::MacOs
} else {
    OsFamily::Xdg
};

/// Whether `part` is a file name every supported system accepts: no
/// characters Windows reserves (`< > : " | ? * \` and controls), no
/// trailing dot or space, and not a device name (`CON`, `nul.txt`).
fn portable_component(part: &str) -> bool {
    const DEVICES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\'))
        && !DEVICES
            .iter()
            .any(|device| device.eq_ignore_ascii_case(stem))
}

/// Refuse an application name that would escape the per-user directory,
/// or that is not a usable directory name on every supported system.
fn checked_app(app: &str) -> Result<&Path, FsError> {
    use std::path::Component;
    let path = Path::new(app);
    let plain = !app.is_empty()
        && app.split('/').all(portable_component)
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(path)
    } else {
        Err(FsError::Io {
            path: path.to_path_buf(),
            kind: ErrorKind::InvalidInput,
        })
    }
}

/// The per-user directory rules, with the environment passed in so every
/// operating system's branch can be exercised on any host.
fn resolve_user_dir(
    which: UserDir,
    family: OsFamily,
    app: &str,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, FsError> {
    let app = checked_app(app)?;
    // A variable that is unset, empty or relative is treated as absent:
    // a relative base would silently depend on the working directory.
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let missing = |name: &str| FsError::NotFound {
        path: PathBuf::from(name),
    };
    let base = match family {
        OsFamily::Windows => {
            let variable = if which == UserDir::Cache {
                "LOCALAPPDATA"
            } else {
                "APPDATA"
            };
            absolute(variable).ok_or_else(|| missing(variable))?
        }
        OsFamily::MacOs => {
            let home = absolute("HOME").ok_or_else(|| missing("HOME"))?;
            let library = home.join("Library");
            if which == UserDir::Cache {
                library.join("Caches")
            } else {
                library.join("Application Support")
            }
        }
        OsFamily::Xdg => {
            let (variable, fallback) = match which {
                UserDir::Data => ("XDG_DATA_HOME", ".local/share"),
                UserDir::Config => ("XDG_CONFIG_HOME", ".config"),
                UserDir::Cache => ("XDG_CACHE_HOME", ".cache"),
            };
            match absolute(variable) {
                Some(base) => base,
                None => absolute("HOME")
                    .ok_or_else(|| missing("HOME"))?
                    .join(fallback),
            }
        }
    };
    Ok(base.join(app))
}

fn host_user_dir(which: UserDir, app: &str) -> Result<PathBuf, FsError> {
    resolve_user_dir(which, HOST_FAMILY, app, &|name| std::env::var_os(name))
}

/// Where this user's saved data for `app` belongs.
///
/// Windows: `%APPDATA%\app` (roaming). Linux and other Unix:
/// `$XDG_DATA_HOME/app`, or `~/.local/share/app`. macOS:
/// `~/Library/Application Support/app`.
///
/// `app` is one or more plain path components (`title` or
/// `studio/title`). The path is computed, not created: call
/// [`create_dir_all`] before writing into it.
///
/// These three functions are the one place this crate reads environment
/// variables, because where a user's files live is the operating
/// system's answer and that is how it gives it.
///
/// # Errors
///
/// [`FsError::NotFound`] naming the environment variable the system did
/// not provide, or `FsError::Io { kind: ErrorKind::InvalidInput, .. }`
/// for an `app` that is empty, absolute or contains `..`, or has a
/// component some supported system cannot use as a directory name
/// (reserved characters such as `:` or `*`, a trailing dot or space, a
/// device name such as `CON`). Components are separated by `/`.
pub fn user_data_dir(app: &str) -> Result<PathBuf, FsError> {
    host_user_dir(UserDir::Data, app)
}

/// Where this user's settings for `app` belong.
///
/// Windows: `%APPDATA%\app` (roaming). Linux and other Unix:
/// `$XDG_CONFIG_HOME/app`, or `~/.config/app`. macOS:
/// `~/Library/Application Support/app`.
///
/// # Errors
///
/// As [`user_data_dir`].
pub fn user_config_dir(app: &str) -> Result<PathBuf, FsError> {
    host_user_dir(UserDir::Config, app)
}

/// Where files for `app` that can be rebuilt at any time belong.
///
/// Windows: `%LOCALAPPDATA%\app`. Linux and other Unix:
/// `$XDG_CACHE_HOME/app`, or `~/.cache/app`. macOS:
/// `~/Library/Caches/app`.
///
/// # Errors
///
/// As [`user_data_dir`].
pub fn user_cache_dir(app: &str) -> Result<PathBuf, FsError> {
    host_user_dir(UserDir::Cache, app)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh scratch directory for one test, removed when it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("renew-fs-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            create_dir_all(&path).expect("the scratch directory can be created");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn listing_is_sorted_and_metadata_matches_what_was_written() {
        let scratch = Scratch::new("listing");
        let root = &scratch.0;
        write(&root.join("b.txt"), b"12345").expect("write b");
        write(&root.join("a.txt"), b"1").expect("write a");
        create_dir_all(&root.join("sub/deeper")).expect("nested directories");
        write(&root.join("sub/c.bin"), b"abc").expect("write c");

        let names: Vec<(String, bool)> = read_dir(root)
            .expect("the directory lists")
            .into_iter()
            .map(|entry| (entry.name, entry.is_dir))
            .collect();
        assert_eq!(
            names,
            [
                ("a.txt".to_owned(), false),
                ("b.txt".to_owned(), false),
                ("sub".to_owned(), true)
            ]
        );

        let meta = metadata(&root.join("b.txt")).expect("metadata");
        assert_eq!((meta.len, meta.is_dir), (5, false));
        assert!(meta.modified_ns.is_some_and(|ns| ns > 1_000_000_000));
        assert_eq!(file_size(&root.join("a.txt")).expect("size"), 1);
        assert!(is_dir(&root.join("sub")) && !is_file(&root.join("sub")));
        assert!(is_file(&root.join("a.txt")) && !is_dir(&root.join("missing")));

        let walked: Vec<String> = walk_dir(root, 8)
            .expect("the tree walks")
            .into_iter()
            .map(|entry| entry.relative)
            .collect();
        assert_eq!(walked, ["a.txt", "b.txt", "sub", "sub/c.bin", "sub/deeper"]);
        assert_eq!(walk_dir(root, 1).expect("one level").len(), 3);

        assert!(matches!(
            read_dir(&root.join("missing")),
            Err(FsError::NotFound { .. })
        ));
    }

    #[test]
    fn ranged_and_bounded_reads_refuse_what_is_not_there() {
        let scratch = Scratch::new("ranges");
        let path = scratch.0.join("data.bin");
        write(&path, b"0123456789").expect("write");
        assert_eq!(read_range(&path, 3, 4).expect("a range"), b"3456");
        assert_eq!(read_range(&path, 10, 0).expect("an empty range"), b"");
        assert!(matches!(
            read_range(&path, 8, 5),
            Err(FsError::Io {
                kind: ErrorKind::UnexpectedEof,
                ..
            })
        ));
        assert_eq!(read_bounded(&path, 10).expect("at the limit").len(), 10);
        assert!(matches!(
            read_bounded(&path, 9),
            Err(FsError::TooLarge { limit: 9, .. })
        ));
    }

    #[test]
    fn rename_replaces_and_atomic_write_leaves_no_temporary() {
        let scratch = Scratch::new("rename");
        let target = scratch.0.join("save.dat");
        write_synced(&target, b"old").expect("first write");
        write_atomic(&target, b"new content").expect("atomic replace");
        assert_eq!(read(&target).expect("read back"), b"new content");
        assert!(!is_file(&sibling_with_suffix(&target, ".tmp")));

        let other = scratch.0.join("other.dat");
        write(&other, b"other").expect("write other");
        rename(&other, &target).expect("rename over an existing file");
        assert_eq!(read(&target).expect("read back"), b"other");
        assert!(!is_file(&other));

        append_synced(&target, b"+more").expect("append");
        assert_eq!(read(&target).expect("read back"), b"other+more");
        assert_eq!(copy(&target, &other).expect("copy"), 10);
        assert!(remove_file_if_exists(&other).expect("remove"));
        assert!(!remove_file_if_exists(&other).expect("already gone"));
        assert!(matches!(remove_file(&other), Err(FsError::NotFound { .. })));
        remove_file(&target).expect("remove the target");
        remove_dir(&scratch.0).expect("the directory is empty again");
    }

    #[test]
    fn per_user_directories_follow_each_systems_rules() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        // Absolute on the host running the test, whichever it is.
        #[cfg(windows)]
        let (home, roaming, local, xdg): (&str, &str, &str, &str) = (
            r"C:\Users\u",
            r"C:\Users\u\AppData\Roaming",
            r"C:\Users\u\AppData\Local",
            r"D:\xdg",
        );
        #[cfg(not(windows))]
        let (home, roaming, local, xdg): (&str, &str, &str, &str) =
            ("/home/u", "/roaming", "/local", "/xdg");
        let windows: &'static [(&str, &str)] =
            Box::leak(vec![("APPDATA", roaming), ("LOCALAPPDATA", local)].into_boxed_slice());
        let unix: &'static [(&str, &str)] = Box::leak(vec![("HOME", home)].into_boxed_slice());
        let unix_xdg: &'static [(&str, &str)] = Box::leak(
            vec![
                ("HOME", home),
                ("XDG_CONFIG_HOME", xdg),
                ("XDG_DATA_HOME", "relative"),
            ]
            .into_boxed_slice(),
        );
        let resolve =
            |which, family, pairs| resolve_user_dir(which, family, "studio/title", &env(pairs));

        assert_eq!(
            resolve(UserDir::Data, OsFamily::Windows, windows).expect("windows data"),
            Path::new(roaming).join("studio/title")
        );
        assert_eq!(
            resolve(UserDir::Cache, OsFamily::Windows, windows).expect("windows cache"),
            Path::new(local).join("studio/title")
        );
        assert_eq!(
            resolve(UserDir::Config, OsFamily::MacOs, unix).expect("mac config"),
            Path::new(home).join("Library/Application Support/studio/title")
        );
        assert_eq!(
            resolve(UserDir::Cache, OsFamily::MacOs, unix).expect("mac cache"),
            Path::new(home).join("Library/Caches/studio/title")
        );
        assert_eq!(
            resolve(UserDir::Data, OsFamily::Xdg, unix).expect("xdg data"),
            Path::new(home).join(".local/share/studio/title")
        );
        assert_eq!(
            resolve(UserDir::Config, OsFamily::Xdg, unix_xdg).expect("xdg config override"),
            Path::new(xdg).join("studio/title")
        );
        // A relative override is ignored in favour of the home default.
        assert_eq!(
            resolve(UserDir::Data, OsFamily::Xdg, unix_xdg).expect("xdg data fallback"),
            Path::new(home).join(".local/share/studio/title")
        );
        assert!(matches!(
            resolve(UserDir::Data, OsFamily::Windows, unix),
            Err(FsError::NotFound { .. })
        ));
        for bad in ["", "../escape", "/absolute"] {
            assert!(
                resolve_user_dir(UserDir::Data, OsFamily::Xdg, bad, &env(unix)).is_err(),
                "{bad:?} must be refused"
            );
        }
        // The host's own answer exists on any machine a test runs on.
        assert!(user_data_dir("title").is_ok_and(|path| path.is_absolute()));
        // The cache and the settings have their own questions and answer
        // the same way the shared rules do for this host.
        assert_eq!(
            user_config_dir("studio/title").ok(),
            host_user_dir(UserDir::Config, "studio/title").ok()
        );
        assert_eq!(
            user_cache_dir("studio/title").ok(),
            host_user_dir(UserDir::Cache, "studio/title").ok()
        );
        assert!(user_cache_dir("studio/title").is_ok_and(|path| path.ends_with("title")));
        assert!(user_config_dir("studio/title").is_ok_and(|path| path.ends_with("title")));
    }

    /// The Unix rules for the cache, and the answer when neither the
    /// specific variable nor the home directory is known.
    #[test]
    fn the_xdg_rules_cover_the_cache_and_a_missing_home() {
        #[cfg(windows)]
        let (home, cache) = (r"C:\Users\u", r"D:\cache");
        #[cfg(not(windows))]
        let (home, cache) = ("/home/u", "/cache");
        let with = |pairs: Vec<(&'static str, &'static str)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let fallback = resolve_user_dir(
            UserDir::Cache,
            OsFamily::Xdg,
            "t",
            &with(vec![("HOME", home)]),
        );
        assert_eq!(
            fallback.expect("cache fallback"),
            Path::new(home).join(".cache/t")
        );
        let overridden = resolve_user_dir(
            UserDir::Cache,
            OsFamily::Xdg,
            "t",
            &with(vec![("HOME", home), ("XDG_CACHE_HOME", cache)]),
        );
        assert_eq!(
            overridden.expect("cache override"),
            Path::new(cache).join("t")
        );
        for which in [UserDir::Data, UserDir::Config, UserDir::Cache] {
            assert!(
                matches!(
                    resolve_user_dir(which, OsFamily::Xdg, "t", &with(Vec::new())),
                    Err(FsError::NotFound { ref path }) if path == Path::new("HOME")
                ),
                "{which:?}"
            );
        }
        assert!(matches!(
            resolve_user_dir(UserDir::Data, OsFamily::MacOs, "t", &with(Vec::new())),
            Err(FsError::NotFound { .. })
        ));
    }

    /// One error of every variant, all naming the same path.
    fn all_variants(path: &Path) -> [FsError; 5] {
        [
            FsError::NotFound {
                path: path.to_path_buf(),
            },
            FsError::PermissionDenied {
                path: path.to_path_buf(),
            },
            FsError::InvalidUtf8 {
                path: path.to_path_buf(),
            },
            FsError::TooLarge {
                path: path.to_path_buf(),
                limit: 16,
            },
            FsError::Io {
                path: path.to_path_buf(),
                kind: ErrorKind::TimedOut,
            },
        ]
    }

    /// The path an error carries, whichever variant it is. The
    /// or-pattern is exhaustive by construction: a future variant that
    /// forgot its path would not compile here.
    fn reported_path(error: &FsError) -> &Path {
        let (FsError::NotFound { path }
        | FsError::PermissionDenied { path }
        | FsError::InvalidUtf8 { path }
        | FsError::TooLarge { path, .. }
        | FsError::InUse { path }
        | FsError::Io { path, .. }) = error;
        path
    }

    /// Which error an [`FsError`] is, as a comparable value — with the
    /// kind, where the variant carries one. Classification is then
    /// asserted with `assert_eq!`, which reports the variant it actually
    /// got, rather than with a pattern whose failing arm no passing run
    /// ever reaches.
    #[derive(Debug, PartialEq, Eq)]
    enum Variant {
        NotFound,
        PermissionDenied,
        InvalidUtf8,
        TooLarge,
        InUse,
        Io(ErrorKind),
    }

    fn variant(error: &FsError) -> Variant {
        match error {
            FsError::NotFound { .. } => Variant::NotFound,
            FsError::PermissionDenied { .. } => Variant::PermissionDenied,
            FsError::InvalidUtf8 { .. } => Variant::InvalidUtf8,
            FsError::TooLarge { .. } => Variant::TooLarge,
            FsError::InUse { .. } => Variant::InUse,
            FsError::Io { kind, .. } => Variant::Io(*kind),
        }
    }

    /// No two variants collapse onto the same classification. The
    /// classifier tests below only ever see errors the classifier itself
    /// builds, so a variant constructed elsewhere — as the size refusal
    /// is — would otherwise never be mapped by anything, and an arm
    /// returning the wrong answer would sit unnoticed.
    #[test]
    fn every_variant_maps_to_a_classification_of_its_own() {
        let path = Path::new("p");
        let seen: Vec<Variant> = all_variants(path).iter().map(variant).collect();
        assert_eq!(seen.len(), all_variants(path).len());
        for (index, one) in seen.iter().enumerate() {
            for other in &seen[index + 1..] {
                assert_ne!(one, other, "two variants share a classification");
            }
        }
        assert!(seen.contains(&Variant::TooLarge), "{seen:?}");
    }

    #[test]
    fn every_error_variant_carries_its_path_in_the_field_and_the_message() {
        let path = PathBuf::from("some/asset.bin");
        let shown = path.display().to_string();
        for error in &all_variants(&path) {
            assert_eq!(reported_path(error), path, "wrong path in {error:?}");
            let text = error.to_string();
            assert!(text.contains(&shown), "path missing from: {text}");
        }
    }

    #[test]
    fn byte_level_classification_maps_the_documented_kinds() {
        let path = Path::new("p");
        let classified = |kind: ErrorKind| variant(&classify(path, &std::io::Error::from(kind)));
        assert_eq!(classified(ErrorKind::NotFound), Variant::NotFound);
        assert_eq!(
            classified(ErrorKind::PermissionDenied),
            Variant::PermissionDenied
        );
        // Byte-level InvalidData is NOT a text problem: plain Io.
        assert_eq!(
            classified(ErrorKind::InvalidData),
            Variant::Io(ErrorKind::InvalidData)
        );
        assert_eq!(
            classified(ErrorKind::WouldBlock),
            Variant::Io(ErrorKind::WouldBlock)
        );
    }

    #[test]
    fn text_classification_reserves_invalid_data_for_utf8() {
        let path = Path::new("p");
        let classified =
            |kind: ErrorKind| variant(&classify_text(path, &std::io::Error::from(kind)));
        assert_eq!(classified(ErrorKind::InvalidData), Variant::InvalidUtf8);
        // Everything else falls through to the byte-level rules.
        assert_eq!(classified(ErrorKind::NotFound), Variant::NotFound);
        assert_eq!(
            classified(ErrorKind::WouldBlock),
            Variant::Io(ErrorKind::WouldBlock)
        );
    }

    #[test]
    fn reading_a_directory_fails_with_the_path_reported() {
        // The kind differs per operating system; the contract is that
        // SOME classified error comes back carrying exactly this path.
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"));
        let error = read(directory).expect_err("directories are not files");
        assert_eq!(reported_path(&error), directory, "wrong path in {error:?}");
    }

    #[test]
    fn writing_and_probing_report_their_failures_against_the_same_path() {
        // A NUL byte never reaches an OS filesystem call: every platform
        // rejects the name itself, so both seams fail without depending
        // on any filesystem state.
        let path = Path::new("renew\0invalid");
        let write_error = write(path, b"never lands").expect_err("a NUL path cannot be written");
        assert_eq!(
            reported_path(&write_error),
            path,
            "wrong path in {write_error:?}"
        );
        let exists_error = exists(path).expect_err("a NUL path's existence is undeterminable");
        assert_eq!(
            reported_path(&exists_error),
            path,
            "wrong path in {exists_error:?}"
        );
    }

    #[test]
    fn two_path_operations_name_the_path_at_fault() {
        let scratch = Scratch::new("pair-errors");
        let source = scratch.0.join("source.dat");
        write(&source, b"x").expect("a source");
        let nowhere = scratch.0.join("missing-dir").join("target.dat");
        for error in [
            rename(&source, &nowhere).expect_err("no such directory"),
            copy(&source, &nowhere)
                .map(|_| ())
                .expect_err("no such directory"),
        ] {
            assert_eq!(variant(&error), Variant::NotFound);
            assert_eq!(reported_path(&error), nowhere, "{error}");
        }
        let gone = scratch.0.join("gone.dat");
        let error = rename(&gone, &scratch.0.join("t.dat")).expect_err("no source");
        assert_eq!(reported_path(&error), gone);
        // A link (or anything) already at the temporary's name is replaced,
        // never written through.
        let temporary = sibling_with_suffix(&source, ".tmp");
        write(&temporary, b"stale").expect("a stale temporary");
        write_atomic(&source, b"fresh").expect("replaced");
        assert_eq!(read(&source).expect("read"), b"fresh");
        assert!(!is_file(&temporary));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_briefly_held_by_another_process_is_waited_for_then_named() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let scratch = Scratch::new("in-use");
        let target = scratch.0.join("held.dat");
        write(&target, b"old").expect("a target");
        let exclusive = || {
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&target)
                .expect("an exclusive handle")
        };
        // Held throughout: the replacement fails, naming the held file
        // as in use.
        let held = exclusive();
        let error = write_atomic(&target, b"new").expect_err("the target is held");
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (Variant::InUse, target.as_path()),
            "{error}"
        );
        // Rotating a held file into a backup that already exists (the
        // second save of a store that keeps one backup): the held file
        // is the source, and it is the one named.
        let backup = scratch.0.join("held.dat.bak1");
        write(&backup, b"older").expect("a backup");
        let error = rename(&target, &backup).expect_err("the source is held");
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (Variant::InUse, target.as_path()),
            "{error}"
        );
        assert_eq!(read(&backup).expect("read"), b"older");
        // Held as the destination of a rename: named too.
        let fresh = scratch.0.join("fresh.dat");
        write(&fresh, b"fresh").expect("a source");
        let error = rename(&fresh, &target).expect_err("the destination is held");
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (Variant::InUse, target.as_path()),
            "{error}"
        );
        drop(held);
        // A read-only destination is not "in use": permission denied,
        // naming it.
        let writable = std::fs::metadata(&backup).expect("metadata").permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&backup, permissions).expect("read-only");
        let error = rename(&fresh, &backup).expect_err("read-only destination");
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (Variant::PermissionDenied, backup.as_path()),
            "{error}"
        );
        std::fs::set_permissions(&backup, writable).expect("writable again");
        // Released within the retry window: the replacement succeeds.
        let held = exclusive();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(held);
        });
        write_atomic(&target, b"new").expect("the hold ends in time");
        release.join().expect("the releasing thread");
        assert_eq!(read(&target).expect("read"), b"new");
    }

    #[test]
    fn a_walk_does_not_follow_directory_links_and_skips_what_it_cannot_list() {
        let scratch = Scratch::new("walk-links");
        let root = &scratch.0;
        create_dir_all(&root.join("a/b")).expect("dirs");
        write(&root.join("a/b/file.txt"), b"x").expect("file");
        // A link from deep inside back to the root. Symbolic links need a
        // privilege on many Windows set-ups; a junction (what users and
        // installers usually make there) does not.
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(root, root.join("a/b/up")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(root, root.join("a/b/up")).is_ok()
            || std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(root.join("a").join("b").join("up"))
                .arg(root)
                .output()
                .is_ok_and(|done| done.status.success());
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        let walked = walk_dir(root, 64).expect("a walk");
        let names: Vec<&str> = walked.iter().map(|entry| entry.relative.as_str()).collect();
        assert_eq!(names[..3], ["a", "a/b", "a/b/file.txt"]);
        assert_eq!(names.get(3).copied(), linked.then_some("a/b/up"));
        assert_eq!(names.len(), 3 + usize::from(linked));
        assert!(matches!(
            walk_dir_bounded(root, 64, 2),
            Err(FsError::TooLarge { limit: 2, .. })
        ));
        assert!(walk_dir(&root.join("absent"), 4).is_err());
        assert_eq!(walk_dir(root, 0).expect("depth zero").len(), 0);
    }

    #[test]
    fn application_names_must_work_on_every_system() {
        for good in ["title", "studio/title", "Title 2", "a.b"] {
            assert!(checked_app(good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "ab:stream",
            "CON",
            "con.txt",
            "studio/NUL",
            "trailing.",
            "trailing ",
            "star*",
            "q?",
            r"a\b",
            "tab\there",
            "../up",
            "/abs",
            "a//b",
        ] {
            assert!(checked_app(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_held_file_reads_as_in_use_in_the_message() {
        let shown = FsError::InUse {
            path: PathBuf::from("save.dat"),
        }
        .to_string();
        assert!(shown.starts_with("in use by another process"), "{shown}");
        assert!(shown.contains("save.dat"), "{shown}");
    }

    /// The two-path classification, with the host's answers supplied so
    /// every branch runs on every system.
    #[test]
    fn a_refused_two_path_operation_names_the_path_at_fault() {
        let scratch = Scratch::new("pair");
        let from = scratch.0.join("from.dat");
        let to = scratch.0.join("to.dat");
        let gone = scratch.0.join("gone.dat");
        write(&from, b"x").expect("source");
        write(&to, b"y").expect("destination");
        let busy = std::io::Error::from_raw_os_error(0);
        let busy = std::io::Error::new(ErrorKind::PermissionDenied, busy);
        let nothing = |_: &Path| false;
        let only_to = |path: &Path| path.ends_with("to.dat");
        let named = |error: FsError| (variant(&error), reported_path(&error).to_path_buf());
        // A sharing violation: the held side is named, the source when
        // neither probe can tell and it exists, else the destination.
        assert_eq!(
            named(classify_pair_with(&from, &to, &busy, true, &only_to)),
            (Variant::InUse, to.clone())
        );
        assert_eq!(
            named(classify_pair_with(&from, &to, &busy, true, &nothing)),
            (Variant::InUse, from.clone())
        );
        assert_eq!(
            named(classify_pair_with(&gone, &to, &busy, true, &nothing)),
            (Variant::InUse, to.clone())
        );
        // Access denied is only "in use" when something holds the file.
        assert_eq!(
            named(classify_pair_with(&from, &to, &busy, false, &only_to)),
            (Variant::InUse, to.clone())
        );
        assert_eq!(
            named(classify_pair_with(&from, &to, &busy, false, &nothing)),
            (Variant::PermissionDenied, to.clone())
        );
        assert_eq!(
            named(classify_pair_with(&from, &gone, &busy, false, &nothing)),
            (Variant::PermissionDenied, from.clone())
        );
        // A missing source is named; a missing destination directory is
        // named when the source exists.
        let absent = std::io::Error::from(ErrorKind::NotFound);
        assert_eq!(
            named(classify_pair_with(&gone, &to, &absent, false, &nothing)),
            (Variant::NotFound, gone.clone())
        );
        assert_eq!(
            named(classify_pair_with(&from, &gone, &absent, false, &nothing)),
            (Variant::NotFound, gone)
        );
    }

    /// A busy file is retried with a growing pause, then given up on;
    /// where retrying is off the operation runs exactly once.
    #[test]
    fn busy_operations_are_retried_only_where_the_host_asks() {
        let mut calls = 0;
        let outcome = retry_busy(true, || {
            calls += 1;
            if calls < 3 {
                Err(std::io::Error::from(ErrorKind::PermissionDenied))
            } else {
                Ok(calls)
            }
        });
        assert_eq!(outcome.expect("the third attempt succeeds"), 3);

        let mut calls = 0;
        let outcome: std::io::Result<()> = retry_busy(true, || {
            calls += 1;
            Err(std::io::Error::from(ErrorKind::PermissionDenied))
        });
        assert_eq!(
            outcome.expect_err("never lets go").kind(),
            ErrorKind::PermissionDenied
        );
        assert_eq!(calls, 5, "pauses of 10, 20, 40 and 80 ms, then the answer");

        let mut calls = 0;
        let outcome: std::io::Result<()> = retry_busy(false, || {
            calls += 1;
            Err(std::io::Error::from(ErrorKind::PermissionDenied))
        });
        assert!(outcome.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_file_dated_before_the_epoch_has_no_modification_time() {
        let scratch = Scratch::new("epoch");
        let path = scratch.0.join("old.dat");
        write(&path, b"x").expect("write");
        let before = std::time::UNIX_EPOCH - std::time::Duration::from_hours(24);
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_modified(before)
            .expect("a date before 1970 is storable");
        drop(file);
        assert_eq!(modified_ns(&path).expect("metadata"), None);
        write(&path, b"y").expect("rewrite");
        assert!(modified_ns(&path).expect("metadata").is_some());
        assert!(matches!(
            modified_ns(&scratch.0.join("absent")),
            Err(FsError::NotFound { .. })
        ));
        assert!(matches!(
            metadata(&scratch.0.join("absent")),
            Err(FsError::NotFound { .. })
        ));
    }

    /// Operations on a path that cannot work say which path and why.
    #[test]
    fn failing_writes_and_removals_name_the_path() {
        let scratch = Scratch::new("failing");
        let root = &scratch.0;
        let orphan = root.join("no-such-dir/file.dat");
        for result in [
            write_synced(&orphan, b"x"),
            write_new_synced(&orphan, b"x"),
            append_synced(&orphan, b"x"),
        ] {
            assert!(
                matches!(result, Err(FsError::NotFound { ref path }) if *path == orphan),
                "{result:?}"
            );
        }
        let taken = root.join("taken.dat");
        write(&taken, b"x").expect("write");
        // A new file replaces whatever was at the name.
        write_new_synced(&taken, b"y").expect("replaces");
        assert_eq!(read(&taken).expect("read back"), b"y");
        let directory = root.join("dir");
        create_dir_all(&directory).expect("dir");
        assert!(remove_file_if_exists(&directory).is_err());
        assert!(matches!(
            remove_dir_all(&root.join("absent")),
            Err(FsError::NotFound { .. })
        ));
        // Reading a range from, or past the end of, what is not a file.
        assert!(read_range(&root.join("absent"), 0, 1).is_err());
        assert!(read_bounded(&root.join("absent"), 1).is_err());
        assert!(read_to_string_bounded(&root.join("absent"), 1).is_err());
        write(&taken, b"0123").expect("rewrite");
        assert!(read_range(&taken, u64::MAX, 1).is_err());
    }

    /// A bare file name has no directory to sync, and the write still
    /// lands. Uses a uniquely named file in the working directory.
    #[test]
    fn an_atomic_write_to_a_bare_file_name_needs_no_directory_sync() {
        let name = format!("renew-fs-bare-{}.tmp-test", std::process::id());
        let path = Path::new(&name);
        write_atomic(path, b"bare").expect("atomic write in the working directory");
        assert_eq!(read(path).expect("read back"), b"bare");
        remove_file(path).expect("cleanup");
    }

    /// Reading a directory as if it were a file fails while reading, not
    /// while opening, on systems that let a directory be opened.
    #[cfg(unix)]
    #[test]
    fn reading_a_directory_as_a_file_is_an_error_naming_it() {
        let scratch = Scratch::new("read-dir-as-file");
        let root = &scratch.0;
        assert!(matches!(read_bounded(root, 8), Err(FsError::Io { .. })));
        assert!(matches!(
            read_to_string_bounded(root, 8),
            Err(FsError::Io { .. })
        ));
        assert!(matches!(read_range(root, 0, 4), Err(FsError::Io { .. })));
    }

    /// Names that are not text are skipped, and a link to nothing is
    /// listed by what the directory says it is.
    #[cfg(unix)]
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "APFS stores names as UTF-8 and refuses any other byte sequence"
    )]
    fn listings_skip_non_text_names_and_keep_dangling_links() {
        use std::os::unix::ffi::OsStrExt as _;
        let scratch = Scratch::new("odd-names");
        let root = &scratch.0;
        write(&root.join("plain.txt"), b"x").expect("write");
        let odd = root.join(std::ffi::OsStr::from_bytes(b"bad-\xff-name"));
        std::fs::write(&odd, b"x").expect("a name that is not UTF-8");
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling")).expect("link");
        let entries = read_dir(root).expect("lists");
        let names: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.is_dir))
            .collect();
        assert_eq!(names, [("dangling", false), ("plain.txt", false)]);
        // A walk leaves out the link whose target is gone.
        let walked: Vec<String> = walk_dir(root, 4)
            .expect("walks")
            .into_iter()
            .map(|entry| entry.relative)
            .collect();
        assert_eq!(walked, ["plain.txt"]);
    }

    /// A sub-directory that cannot be listed is left out of a walk.
    #[cfg(unix)]
    #[test]
    fn a_walk_leaves_out_a_directory_it_may_not_list() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new("walk-locked");
        let root = &scratch.0;
        let locked = root.join("locked");
        create_dir_all(&locked).expect("dir");
        write(&locked.join("inside.txt"), b"x").expect("file");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("lock");
        let listable = std::fs::read_dir(&locked).is_ok();
        let walked: Vec<String> = walk_dir(root, 4)
            .expect("walks")
            .into_iter()
            .map(|entry| entry.relative)
            .collect();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        // A privileged run may list anything, and then walks into it too.
        let mut expected = vec!["locked"];
        expected.extend(listable.then_some("locked/inside.txt"));
        assert_eq!(walked, expected);
    }

    /// On Unix a directory is flushed through a handle opened on it, so
    /// one that is not there is named as missing.
    #[cfg(unix)]
    #[test]
    fn syncing_a_missing_directory_names_it() {
        let scratch = Scratch::new("sync-missing");
        sync_dir(&scratch.0).expect("an existing directory is flushed");
        let missing = scratch.0.join("missing");
        let error = sync_dir(&missing).expect_err("nothing to open");
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (Variant::NotFound, missing.as_path()),
            "{error}"
        );
    }

    /// A replacement whose rename fails names the target, leaves it as it
    /// was, and takes its temporary file away again.
    #[test]
    fn a_failed_atomic_replacement_leaves_the_target_and_no_temporary() {
        let scratch = Scratch::new("atomic-refused");
        // A folder with something in it is never replaced by a file.
        let target = scratch.0.join("occupied");
        create_dir_all(&target).expect("a folder");
        write(&target.join("kept.txt"), b"kept").expect("its content");
        let error = write_atomic(&target, b"new").expect_err("a folder is not replaced");
        #[cfg(unix)]
        let expected = Variant::Io(ErrorKind::IsADirectory);
        #[cfg(not(unix))]
        let expected = Variant::PermissionDenied;
        assert_eq!(
            (variant(&error), reported_path(&error)),
            (expected, target.as_path()),
            "{error}"
        );
        assert!(!is_file(&sibling_with_suffix(&target, ".tmp")));
        assert_eq!(read(&target.join("kept.txt")).expect("kept"), b"kept");
    }

    /// Off Windows no other process can hold a file against a rename, so
    /// a refusal is only a refusal: a file in a folder this process may
    /// not change is named as denied, never as in use.
    #[cfg(unix)]
    #[test]
    fn a_rename_out_of_a_sealed_folder_is_denied_not_in_use() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new("rename-sealed");
        let sealed = scratch.0.join("sealed");
        create_dir_all(&sealed).expect("a folder");
        let from = sealed.join("a.txt");
        write(&from, b"a").expect("a file");
        let to = scratch.0.join("b.txt");
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o555)).expect("seal");
        let refused = rename(&from, &to).err();
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o755)).expect("unseal");
        // A privileged run may change any folder; the move then happens.
        let enforced = !is_file(&to);
        let seen = refused
            .as_ref()
            .map(|error| (variant(error), reported_path(error)));
        assert_eq!(
            seen,
            enforced.then_some((Variant::PermissionDenied, from.as_path()))
        );
        assert!(!held_by_another(&from), "nothing holds a file on Unix");
    }
}
