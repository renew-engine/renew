//! Building packs and manifests from a tree of files.

use std::path::Path;

use renew_asset::{IndexedPackBuilder, IndexedPackWriter, PackCodec, PackWriteError, fnv1a64};

use crate::error::AssetError;
use crate::host_fs;
use crate::identity::Manifest;
use crate::path::{Glob, PathError, sanitize};
use crate::source::{AssetSource, DirectorySource, FileStamp, SourceError};

/// How [`pack_source`] and [`pack_directory`] build a pack.
#[derive(Clone, Copy, Default)]
pub struct PackOptions<'a> {
    /// Byte alignment of every entry (a power of two); `None` for the
    /// format's default of 16.
    pub alignment: Option<u32>,
    /// Compress entries with this codec where that makes them smaller.
    pub codec: Option<&'a dyn PackCodec>,
    /// Files with these extensions (lower case, no dot) are stored as
    /// they are: content that is already compressed.
    pub stored_extensions: &'a [&'a str],
    /// Only files matching this pattern are packed; `None` packs all.
    pub include: Option<&'a Glob>,
    /// Files matching this pattern are left out.
    pub exclude: Option<&'a Glob>,
}

impl core::fmt::Debug for PackOptions<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PackOptions")
            .field("alignment", &self.alignment)
            .field("codec", &self.codec.map(PackCodec::id))
            .field("stored_extensions", &self.stored_extensions)
            .field("include", &self.include.map(Glob::pattern))
            .field("exclude", &self.exclude.map(Glob::pattern))
            .finish()
    }
}

/// A pack must not carry a name that could not be served from loose
/// files on every system: only names the path gate leaves unchanged.
fn check_name(file: &str) -> Result<(), AssetError> {
    let refused = |reason| AssetError::InvalidPath {
        path: file.to_string(),
        reason,
    };
    match sanitize(file) {
        Ok(clean) if clean == file => Ok(()),
        // Spelled with a backslash, a doubled or a trailing separator.
        Ok(_) => Err(refused(PathError::Character {
            segment: file.to_string(),
            character: '/',
        })),
        Err(reason) => Err(refused(reason)),
    }
}

/// Describe a failure while packing.
fn failed(what: &str, error: &dyn core::fmt::Display) -> AssetError {
    AssetError::Io {
        detail: format!("{what}: {error}"),
    }
}

/// The files of `source` that `options` selects, in listing order, each
/// with whether it may be compressed.
fn selected(
    source: &dyn AssetSource,
    options: &PackOptions<'_>,
) -> Result<Vec<(String, bool)>, AssetError> {
    let files = source
        .list()
        .map_err(|error| failed("listing the files to pack failed", &error))?;
    let mut chosen = Vec::with_capacity(files.len());
    for file in files {
        if options.include.is_some_and(|glob| !glob.matches(&file))
            || options.exclude.is_some_and(|glob| glob.matches(&file))
        {
            continue;
        }
        check_name(&file)?;
        let stored = file.rsplit_once('.').is_some_and(|(_, extension)| {
            options
                .stored_extensions
                .iter()
                .any(|listed| listed.eq_ignore_ascii_case(extension))
        });
        chosen.push((file, !stored));
    }
    Ok(chosen)
}

/// Pack every file of `source` into a format-2 pack held in memory, each
/// under its path. The result depends only on the files' paths and
/// contents and on `options` — never on the order the source lists them
/// in, on timestamps, or on the machine. A file whose name is not a
/// portable path (see [`sanitize_path`](crate::sanitize_path)) is refused.
///
/// The whole pack and its inputs are in memory at once; for a build that
/// does not fit, use [`pack_source_to`] or [`pack_directory_to_file`].
///
/// # Errors
///
/// [`AssetError::InvalidPath`] for a file that cannot be named in a
/// pack, [`AssetError::Io`] naming the file that could not be read, or
/// the reason the pack could not be built.
pub fn pack_source(
    source: &dyn AssetSource,
    options: &PackOptions<'_>,
) -> Result<Vec<u8>, AssetError> {
    let mut builder = IndexedPackBuilder::new();
    if let Some(alignment) = options.alignment {
        builder = builder.alignment(alignment);
    }
    if let Some(codec) = options.codec {
        builder = builder.codec(codec);
    }
    for (file, compress) in selected(source, options)? {
        let bytes = source
            .read(&file)
            .map_err(|error| failed(&format!("reading `{file}` to pack it failed"), &error))?;
        let added = if compress {
            builder.insert_owned(&file, bytes)
        } else {
            builder.insert_stored_owned(&file, bytes)
        };
        added.map_err(|error| failed(&format!("packing `{file}` failed"), &error))?;
    }
    builder
        .finish()
        .map_err(|error| failed("building the pack failed", &error))
}

/// [`pack_source`] for packs of any size: the pack is handed to `sink`
/// front to back, in pieces, and only one file is in memory at a time.
/// Every file is read twice (once to measure it, once to write it). The
/// bytes are identical to what [`pack_source`] returns. Returns the size
/// of the pack.
///
/// # Errors
///
/// As [`pack_source`], plus whatever `sink` returns, and
/// [`AssetError::Io`] when a file changes while it is being packed.
pub fn pack_source_to(
    source: &dyn AssetSource,
    options: &PackOptions<'_>,
    sink: impl FnMut(&[u8]) -> Result<(), AssetError>,
) -> Result<u64, AssetError> {
    let mut writer = IndexedPackWriter::new();
    if let Some(alignment) = options.alignment {
        writer = writer.alignment(alignment);
    }
    if let Some(codec) = options.codec {
        writer = writer.codec(codec);
    }
    for (file, compress) in selected(source, options)? {
        let added = if compress {
            writer.add(&file)
        } else {
            writer.add_stored(&file)
        };
        added.map_err(|error| failed(&format!("packing `{file}` failed"), &error))?;
    }
    let read = |file: &str| {
        source
            .read(file)
            .map_err(|error| failed(&format!("reading `{file}` to pack it failed"), &error))
    };
    writer.write(read, sink).map_err(|error| match error {
        PackWriteError::Build(error) => failed("building the pack failed", &error),
        PackWriteError::Io(error) => error,
        PackWriteError::Changed { name } => AssetError::Io {
            detail: format!("`{name}` changed while it was being packed"),
        },
    })
}

/// Pack every file under the directory `root` into memory; see
/// [`pack_source`].
///
/// # Errors
///
/// As [`pack_source`].
pub fn pack_directory(root: &Path, options: &PackOptions<'_>) -> Result<Vec<u8>, AssetError> {
    pack_source(&DirectorySource::new(root), options)
}

/// How much of a pack is gathered before it is appended to the file.
const FILE_PIECE_BYTES: usize = 4 << 20;

/// A directory source with some of its files left out of its listing.
struct Without {
    inner: DirectorySource,
    left_out: Vec<String>,
}

impl AssetSource for Without {
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        self.inner.read(path)
    }

    fn exists(&self, path: &str) -> bool {
        self.inner.exists(path)
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        let mut files = self.inner.list()?;
        // Letter case is compared loosely: on a host that folds it, the
        // output's name as given may differ from the name on disk.
        files.retain(|file| {
            !self
                .left_out
                .iter()
                .any(|skip| skip == file || (HOST_FOLDS_CASE && skip.eq_ignore_ascii_case(file)))
        });
        Ok(files)
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.inner.stamp(path)
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, SourceError> {
        self.inner.read_range(path, offset, len)
    }
}

/// Whether the host's usual file systems ignore letter case.
const HOST_FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// The virtual name the file `file` has under the directory `root`, when
/// it lies there. `file` need not exist; its folder must.
fn name_under(root: &Path, file: &Path) -> Option<String> {
    let root = host_fs::resolved(root)?;
    let folder = match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let real = host_fs::resolved(folder)?.join(file.file_name()?);
    let below = real.strip_prefix(&root).ok()?;
    let parts: Option<Vec<&str>> = below
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
}

/// Pack every file under the directory `root` straight into the file
/// `out`, holding one input file and a few megabytes of output at a
/// time. The pack is written beside `out` and moved into place when it
/// is complete, so a failed run never leaves half a pack under the final
/// name. When `out` lies under `root`, neither it nor the file being
/// written is packed. Returns the size of the pack.
///
/// # Errors
///
/// As [`pack_source_to`], and [`AssetError::Io`] naming the output file
/// when it cannot be written.
pub fn pack_directory_to_file(
    root: &Path,
    options: &PackOptions<'_>,
    out: &Path,
) -> Result<u64, AssetError> {
    use renew_platform::fs;
    let io = |error: fs::FsError| failed("writing the pack failed", &error);
    let partial = fs::sibling_with_suffix(out, ".partial");
    let source = Without {
        inner: DirectorySource::new(root),
        left_out: [out, partial.as_path()]
            .into_iter()
            .filter_map(|file| name_under(root, file))
            .collect(),
    };
    fs::write(&partial, &[]).map_err(io)?;
    let mut pending: Vec<u8> = Vec::with_capacity(FILE_PIECE_BYTES);
    let written = pack_source_to(&source, options, |piece| {
        pending.extend_from_slice(piece);
        if pending.len() >= FILE_PIECE_BYTES {
            fs::append(&partial, &pending).map_err(io)?;
            pending.clear();
        }
        Ok(())
    });
    let finished = written.and_then(|written| {
        fs::append(&partial, &pending).map_err(io)?;
        fs::rename(&partial, out).map_err(io)?;
        Ok(written)
    });
    if finished.is_err() {
        // Best effort: the error being returned is the one that matters.
        let _ = fs::remove_file_if_exists(&partial);
    }
    finished
}

/// A manifest listing every file of `source` with a stable id and its
/// content hash. Files already in `previous` keep the id they had, so a
/// manifest rebuilt after files were added keeps every existing id.
/// Dependencies and tags are carried over from `previous`; a build step
/// that knows them sets the rest.
///
/// # Errors
///
/// [`AssetError::Io`] naming the file that could not be read.
pub fn manifest_of_source(
    source: &dyn AssetSource,
    previous: Option<&Manifest>,
) -> Result<Manifest, AssetError> {
    let mut manifest = Manifest::new();
    let files = source
        .list()
        .map_err(|error| failed("listing the files for the manifest failed", &error))?;
    // Carry existing ids over first, so newly derived ids avoid them.
    if let Some(previous) = previous {
        for file in &files {
            if let Some(id) = previous.id_of(file) {
                manifest.insert(id, file, previous.dependencies(id));
                for tag in previous.tags(id) {
                    manifest.add_tag(id, tag);
                }
            }
        }
    }
    for file in &files {
        let bytes = source.read(file).map_err(|error| {
            failed(&format!("reading `{file}` for the manifest failed"), &error)
        })?;
        let id = manifest.assign(file);
        manifest.set_content_hash(id, fnv1a64(&bytes));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_with_files_left_out_still_answers_for_the_rest() {
        let root = crate::tests::scratch("pack-without");
        renew_platform::fs::write(&root.join("keep.bin"), b"0123456789").expect("write");
        renew_platform::fs::write(&root.join("skip.bin"), b"x").expect("write");
        let source = Without {
            inner: DirectorySource::new(&root),
            left_out: vec!["skip.bin".to_string()],
        };
        assert_eq!(source.list().expect("list"), ["keep.bin"]);
        assert!(source.exists("keep.bin"));
        assert_eq!(source.stamp("keep.bin").expect("stamp").len, 10);
        assert_eq!(source.read_range("keep.bin", 2, 3).expect("range"), b"234");
        assert_eq!(source.read("keep.bin").expect("read"), b"0123456789");

        // A name is found under its root when the folder exists, and a
        // bare file name is looked for beside the working directory.
        assert_eq!(
            name_under(&root, &root.join("new.pack")).as_deref(),
            Some("new.pack")
        );
        assert_eq!(name_under(&root, Path::new("elsewhere.pack")), None);
        assert_eq!(name_under(&root, &root.join("missing").join("x")), None);
        let _ = renew_platform::fs::remove_dir_all(&root);
    }
}
