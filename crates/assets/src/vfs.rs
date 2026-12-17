//! The virtual file system: named sources mounted at virtual folders,
//! searched by priority.

use core::fmt;
use std::collections::BTreeSet;
use std::sync::Arc;

use crate::path::{Glob, GlobError, PathError, normalize, sanitize};
use crate::source::{AssetSource, FileStamp, SourceError};

/// Why the virtual file system could not serve a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VfsError {
    /// No mounted source holds the path.
    NotFound {
        /// The virtual path asked for.
        path: String,
        /// The sources whose mount point covers the path, in search order.
        searched: Vec<String>,
    },
    /// The path is not one any source may serve: it names a drive, a
    /// device, or a second spelling of a file. See
    /// [`sanitize`](crate::path::sanitize).
    InvalidPath {
        /// The virtual path asked for.
        path: String,
        /// The rule it broke.
        reason: PathError,
    },
    /// A source holds the path and failed to read it.
    Read {
        /// The virtual path asked for.
        path: String,
        /// The name the failing source was mounted under.
        source_name: String,
        /// What the source reported.
        error: SourceError,
    },
}

impl fmt::Display for VfsError {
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
            Self::InvalidPath { path, reason } => {
                write!(
                    f,
                    "`{}` is not a valid asset path: {reason}",
                    path.escape_debug()
                )
            }
            Self::Read {
                path,
                source_name,
                error,
            } => write!(
                f,
                "reading `{path}` from source `{source_name}` failed: {error}"
            ),
        }
    }
}

impl std::error::Error for VfsError {}

/// One mounted source.
#[derive(Clone)]
struct Mount {
    name: Arc<str>,
    /// Normalised virtual folder the source appears under; empty = root.
    point: String,
    priority: i32,
    /// Mount sequence number; later mounts win ties and identify a mount
    /// in change fingerprints.
    order: u64,
    source: Arc<dyn AssetSource>,
    /// Virtual paths this mount removes: mounts searched after it do not
    /// serve them. Shared, so copying a file system description does not
    /// copy the set.
    hidden: Arc<BTreeSet<String>>,
}

impl Mount {
    /// The part of `path` below this mount's folder, when it is under it.
    fn relative<'p>(&self, path: &'p str) -> Option<&'p str> {
        if self.point.is_empty() {
            return Some(path);
        }
        path.strip_prefix(self.point.as_str())?.strip_prefix('/')
    }

    /// The virtual path of a file this mount's source lists.
    fn virtual_path(&self, relative: &str) -> String {
        if self.point.is_empty() {
            relative.to_string()
        } else {
            format!("{}/{relative}", self.point)
        }
    }
}

/// What identifies one file's current content: which mount serves it and
/// that source's stamp for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    /// Sequence number of the mount that serves the file.
    pub mount: u64,
    /// The source's stamp for the file.
    pub stamp: FileStamp,
}

/// A set of mounted sources presenting one tree of virtual paths.
///
/// A path is served by the highest-priority mount that holds it; among
/// equal priorities the mount added last wins. A patch or a mod is
/// therefore just a mount with a higher priority over the same folder,
/// and it can also remove files from the mounts beneath it
/// ([`Vfs::hide`]). Cloning is cheap: sources are shared.
#[derive(Clone, Default)]
pub struct Vfs {
    /// Sorted by search order: priority descending, then newest first.
    mounts: Vec<Mount>,
    next_order: u64,
}

impl fmt::Debug for Vfs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for mount in &self.mounts {
            list.entry(&format_args!(
                "{} @ /{} (priority {})",
                mount.name, mount.point, mount.priority
            ));
        }
        list.finish()
    }
}

impl Vfs {
    /// A file system with nothing mounted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mount `source` under the virtual folder `mount_point` (`""` for the
    /// root). A mount with the same `name` is replaced.
    pub fn mount(
        &mut self,
        name: &str,
        mount_point: &str,
        priority: i32,
        source: impl AssetSource,
    ) {
        self.mount_shared(name, mount_point, priority, Arc::new(source));
    }

    /// [`Vfs::mount`] for a source that is already shared.
    pub fn mount_shared(
        &mut self,
        name: &str,
        mount_point: &str,
        priority: i32,
        source: Arc<dyn AssetSource>,
    ) {
        self.unmount(name);
        self.next_order += 1;
        self.mounts.push(Mount {
            name: Arc::from(name),
            point: normalize(mount_point),
            priority,
            order: self.next_order,
            source,
            hidden: Arc::new(BTreeSet::new()),
        });
        self.mounts.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then(right.order.cmp(&left.order))
        });
    }

    /// Remove the mount called `name`. Returns whether there was one.
    pub fn unmount(&mut self, name: &str) -> bool {
        let before = self.mounts.len();
        self.mounts.retain(|mount| &*mount.name != name);
        self.mounts.len() != before
    }

    /// Make the mount called `mount` remove `path` from every mount
    /// searched after it — how a patch deletes a file that a base pack
    /// still holds. The mount itself, and mounts above it, can still
    /// serve the path. Returns whether there is such a mount.
    pub fn hide(&mut self, mount: &str, path: &str) -> bool {
        self.hide_all(mount, [path])
    }

    /// [`Vfs::hide`] for many paths at once — a patch's whole list of
    /// removed files in one step. Returns whether there is such a mount.
    pub fn hide_all<P: AsRef<str>>(
        &mut self,
        mount: &str,
        paths: impl IntoIterator<Item = P>,
    ) -> bool {
        let Some(found) = self.mounts.iter_mut().find(|m| &*m.name == mount) else {
            return false;
        };
        let hidden = Arc::make_mut(&mut found.hidden);
        for path in paths {
            // A path no source would serve needs no hiding.
            if let Ok(path) = Self::admit(path.as_ref()) {
                hidden.insert(path);
            }
        }
        true
    }

    /// Undo [`Vfs::hide`]. Returns whether the path was hidden by `mount`.
    pub fn unhide(&mut self, mount: &str, path: &str) -> bool {
        self.mounts
            .iter_mut()
            .find(|m| &*m.name == mount)
            .is_some_and(|found| {
                Self::admit(path).is_ok_and(|path| Arc::make_mut(&mut found.hidden).remove(&path))
            })
    }

    /// A virtual path as given by a caller, folded lexically and then
    /// passed through the gate every source path goes through.
    fn admit(path: &str) -> Result<String, VfsError> {
        sanitize(&normalize(path)).map_err(|reason| VfsError::InvalidPath {
            path: path.to_string(),
            reason,
        })
    }

    /// The mounts that may serve the normalised `path`, in search order,
    /// each with the path relative to its source. The search ends at a
    /// mount that hides the path.
    fn covering<'m, 'p>(&'m self, path: &'p str) -> impl Iterator<Item = (&'m Mount, &'p str)> {
        let mut hidden = false;
        self.mounts.iter().filter_map(move |mount| {
            if hidden {
                return None;
            }
            hidden = mount.hidden.contains(path);
            Some((mount, mount.relative(path)?))
        })
    }

    /// The highest priority among current mounts, or 0 with none.
    #[must_use]
    pub fn highest_priority(&self) -> i32 {
        self.mounts.first().map_or(0, |mount| mount.priority)
    }

    /// The names of the mounts, in search order.
    pub fn mount_names(&self) -> impl Iterator<Item = &str> {
        self.mounts.iter().map(|mount| &*mount.name)
    }

    /// Read `path` from the first mount that holds it.
    ///
    /// # Errors
    ///
    /// [`VfsError::NotFound`] listing the sources searched, or
    /// [`VfsError::Read`] naming the source that failed.
    pub fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        self.read_with_origin(path).map(|(bytes, _)| bytes)
    }

    /// [`Vfs::read`], also returning the name of the mount that served it.
    ///
    /// # Errors
    ///
    /// As [`Vfs::read`].
    pub fn read_with_origin(&self, path: &str) -> Result<(Vec<u8>, &str), VfsError> {
        let path = Self::admit(path)?;
        let mut searched = Vec::new();
        let mut failure = None;
        for (mount, relative) in self.covering(&path) {
            match mount.source.read(relative) {
                Ok(bytes) => return Ok((bytes, &mount.name)),
                Err(SourceError::NotFound) => searched.push(mount.name.to_string()),
                Err(error) => {
                    failure = Some((mount.name.to_string(), error));
                    break;
                }
            }
        }
        Err(match failure {
            Some((source_name, error)) => VfsError::Read {
                path,
                source_name,
                error,
            },
            None => VfsError::NotFound { path, searched },
        })
    }

    /// Up to `len` bytes of `path` starting at byte `offset`, from the
    /// first mount that holds it: fewer when the file ends first. For
    /// content streamed in pieces rather than loaded whole.
    ///
    /// # Errors
    ///
    /// As [`Vfs::read`].
    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, VfsError> {
        let path = Self::admit(path)?;
        let mut searched = Vec::new();
        let mut failure = None;
        for (mount, relative) in self.covering(&path) {
            match mount.source.read_range(relative, offset, len) {
                Ok(bytes) => return Ok(bytes),
                Err(SourceError::NotFound) => searched.push(mount.name.to_string()),
                Err(error) => {
                    failure = Some((mount.name.to_string(), error));
                    break;
                }
            }
        }
        Err(match failure {
            Some((source_name, error)) => VfsError::Read {
                path,
                source_name,
                error,
            },
            None => VfsError::NotFound { path, searched },
        })
    }

    /// The size in bytes of `path` in the mount that serves it, when the
    /// file exists and the source can tell without reading it.
    #[must_use]
    pub fn size(&self, path: &str) -> Option<u64> {
        let path = Self::admit(path).ok()?;
        self.covering(&path)
            .find(|(mount, relative)| mount.source.exists(relative))
            .and_then(|(mount, relative)| mount.source.size(relative))
    }

    /// Whether any mount holds `path`.
    #[must_use]
    pub fn exists(&self, path: &str) -> bool {
        self.provider(path).is_some()
    }

    /// The name of the mount that would serve `path`.
    #[must_use]
    pub fn provider(&self, path: &str) -> Option<&str> {
        self.providers(path).into_iter().next()
    }

    /// Every mount that holds `path`, in search order: the first one
    /// serves it, the rest are shadowed.
    #[must_use]
    pub fn providers(&self, path: &str) -> Vec<&str> {
        let Ok(path) = Self::admit(path) else {
            return Vec::new();
        };
        self.covering(&path)
            .filter(|(mount, relative)| mount.source.exists(relative))
            .map(|(mount, _)| &*mount.name)
            .collect()
    }

    /// The serving source's stamp for `path`, when the file exists and the
    /// source can tell.
    #[must_use]
    pub fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.fingerprint(path).map(|print| print.stamp)
    }

    /// Which mount serves `path` and its stamp there; `None` when no mount
    /// holds the file. Changes when the content changes *or* a different
    /// mount starts serving the path.
    #[must_use]
    pub fn fingerprint(&self, path: &str) -> Option<Fingerprint> {
        let path = Self::admit(path).ok()?;
        for (mount, relative) in self.covering(&path) {
            if let Some(stamp) = mount.source.stamp(relative) {
                return Some(Fingerprint {
                    mount: mount.order,
                    stamp,
                });
            }
            if mount.source.exists(relative) {
                return Some(Fingerprint {
                    mount: mount.order,
                    stamp: FileStamp::default(),
                });
            }
        }
        None
    }

    /// Every file under the virtual folder `folder` (`""` for everything),
    /// sorted, each path once however many mounts hold it. A source that
    /// cannot be enumerated is reported through diagnostics and skipped.
    #[must_use]
    pub fn list(&self, folder: &str) -> Vec<String> {
        let folder = normalize(folder);
        let mut files = BTreeSet::new();
        // Paths removed by the mounts searched so far.
        let mut hidden: BTreeSet<&str> = BTreeSet::new();
        for mount in &self.mounts {
            match mount.source.list() {
                Ok(listed) => {
                    for relative in listed {
                        let path = mount.virtual_path(&relative);
                        let inside = folder.is_empty()
                            || path
                                .strip_prefix(folder.as_str())
                                .is_some_and(|rest| rest.starts_with('/'));
                        // A name no source would serve is not listed either.
                        let servable = sanitize(&path).is_ok_and(|clean| clean == path);
                        if inside && servable && !hidden.contains(path.as_str()) {
                            files.insert(path);
                        }
                    }
                }
                Err(error) => {
                    renew_diag::warn!(
                        target: "renew-assets",
                        "listing source `{}` failed: {error}",
                        mount.name
                    );
                }
            }
            hidden.extend(mount.hidden.iter().map(String::as_str));
        }
        files.into_iter().collect()
    }

    /// The immediate children of `folder`: `(name, is_folder)`, sorted.
    #[must_use]
    pub fn children(&self, folder: &str) -> Vec<(String, bool)> {
        let folder = normalize(folder);
        let skip = if folder.is_empty() {
            0
        } else {
            folder.len() + 1
        };
        let mut children = BTreeSet::new();
        let listed = self.list(&folder);
        for rest in listed.iter().filter_map(|path| path.get(skip..)) {
            match rest.split_once('/') {
                Some((name, _)) => children.insert((name.to_string(), true)),
                None => children.insert((rest.to_string(), false)),
            };
        }
        children.into_iter().collect()
    }

    /// Every file whose virtual path matches `pattern`, sorted.
    ///
    /// # Errors
    ///
    /// [`GlobError`] when the pattern does not compile.
    pub fn glob(&self, pattern: &str) -> Result<Vec<String>, GlobError> {
        let glob = Glob::new(pattern)?;
        Ok(self
            .list("")
            .into_iter()
            .filter(|path| glob.matches(path))
            .collect())
    }
}
