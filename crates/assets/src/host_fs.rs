//! Two file-system queries the platform seam does not offer yet; every
//! other file access in this crate goes through `renew_platform::fs`.
//! Neither reads a file's content. When the seam offers them, this file
//! is replaced by calls to it.

use std::io;
use std::path::{Path, PathBuf};

/// One name in a folder, as the folder itself describes it: links are
/// reported as links, not followed.
#[derive(Clone, Debug)]
pub(crate) struct Listed {
    pub(crate) name: String,
    /// A symbolic link or, on Windows, a junction (any name-surrogate
    /// reparse point).
    pub(crate) is_link: bool,
    /// A directory that is not a link.
    pub(crate) is_dir: bool,
}

/// The entries of `folder`, sorted by name, with no query per entry
/// beyond what the listing itself returns. Names that are not UTF-8 and
/// entries that vanish mid-listing are skipped.
///
/// # Errors
///
/// The system's error when the folder cannot be listed.
// The one listing call of this module: it stands in for the seam's
// listing, which asks the file system about every entry separately.
#[allow(clippy::disallowed_methods)]
pub(crate) fn list(folder: &Path) -> io::Result<Vec<Listed>> {
    let mut listed: Vec<Listed> = std::fs::read_dir(folder)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            let name = entry.file_name().into_string().ok()?;
            Some(Listed {
                name,
                is_link: kind.is_symlink(),
                is_dir: kind.is_dir() && !kind.is_symlink(),
            })
        })
        .collect();
    listed.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Ok(listed)
}

/// Where `path` really is: absolute, with every link and junction on
/// the way resolved. `None` when it does not exist or cannot be resolved.
pub(crate) fn resolved(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}
