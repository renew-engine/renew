//! Loading and tracking assets at runtime: sources, typed handles,
//! background loads and hot reload.
//!
//! This crate knows nothing about any asset type. It finds bytes through a
//! virtual file system, runs whichever [`AssetLoader`] is registered for
//! them on a background thread, and owns the result behind a
//! reference-counted [`Handle`]. Textures, meshes, sounds and everything
//! else register their loaders from their own crates.
//!
//! # Contract
//!
//! - **Poll-based.** There is no async runtime and no callback. Requests
//!   return a handle at once; [`AssetServer::update`], called once a
//!   frame on the thread that owns the server, is the only point at which
//!   asset values appear, change or disappear.
//! - **Nothing blocks a frame.** With background threads configured,
//!   `update()` touches no file and runs no loader; loading and the
//!   polling behind hot reload both run on the load lanes. The calls
//!   that block say so: [`AssetServer::load_sync`],
//!   [`AssetServer::wait_until_idle`],
//!   [`AssetServer::check_for_changes`], [`AssetServer::read_manifest`].
//! - **A handle is the asset's lifetime.** While a strong handle exists
//!   the asset stays loaded and its id stays valid; a hot reload replaces
//!   the value behind the same handle. Ids are generational, so a stale id
//!   never reaches a newer asset.
//! - **One load per file.** Requests for a path that is loaded or loading
//!   share it. A file loads as a unit: its root asset and every labelled
//!   sub-asset (`robot.glb#mesh0`) come from one run of its loader.
//! - **No path from data leaves its source.** Paths are virtual and
//!   folded lexically; what remains passes one gate, [`sanitize_path`],
//!   before any source looks at it — no drive, device, network or
//!   absolute path, no `..`, no second spelling of a file — and a
//!   directory source checks the joined result is still under its root
//!   ([`rooted_path`]). Errors name the virtual path, the rule and the
//!   source.
//! - **Every requested asset ends loaded or failed.** A wanted slot that
//!   is waiting always has a load behind it; a cancelled or dropped load
//!   starts again when the asset is asked for again.
//! - **Loaders run on worker threads and must not panic.** Bad input is an
//!   error value. Where panics unwind, one fails that asset
//!   ([`AssetError::LoaderPanicked`]) and the lane carries on; where they
//!   abort, it ends the process.
//! - **Total for any input.** Every public entry point returns, in time
//!   and memory bounded by its input, for any path, pattern, pack,
//!   manifest or configuration value.
//!
//! # Examples
//!
//! Loading a built-in type from memory, without threads:
//!
//! ```
//! use renew_assets::{AssetServer, AssetServerConfig, MemorySource, Text};
//!
//! let files = MemorySource::new();
//! files.insert("motd.txt", "hello");
//!
//! let mut assets = AssetServer::new(AssetServerConfig::inline())?;
//! assets.mount("memory", "", 0, files);
//! let motd = assets.load::<Text>("motd.txt");
//! assert!(assets.get(&motd).is_none(), "nothing is loaded before update()");
//!
//! assets.update();
//! assert_eq!(assets.get(&motd).map(|text| text.0.as_str()), Some("hello"));
//! # Ok::<(), renew_assets::AssetError>(())
//! ```
//!
//! A loader that asks for a dependency and emits sub-assets:
//!
//! ```
//! use renew_assets::{
//!     Asset, AssetLoader, AssetServer, AssetServerConfig, BoxedError, Handle, LoadContext,
//!     MemorySource, Text,
//! };
//!
//! /// One page of a book; each page is a sub-asset of the book file.
//! struct Page(String);
//! impl Asset for Page {}
//!
//! struct Book {
//!     cover: Handle<Text>,
//!     pages: Vec<Handle<Page>>,
//! }
//! impl Asset for Book {}
//!
//! struct BookLoader;
//! impl AssetLoader for BookLoader {
//!     type Asset = Book;
//!
//!     fn extensions(&self) -> &[&str] {
//!         &["book"]
//!     }
//!
//!     fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Book, BoxedError> {
//!         let mut lines = core::str::from_utf8(bytes)?.lines();
//!         // The first line names another file: a dependency, loaded in
//!         // the background and kept alive with the book.
//!         let cover = ctx.load_relative(lines.next().ok_or("an empty book")?);
//!         let pages = lines
//!             .enumerate()
//!             .map(|(number, text)| ctx.add_labeled(&format!("page{number}"), Page(text.into())))
//!             .collect();
//!         Ok(Book { cover, pages })
//!     }
//! }
//!
//! let files = MemorySource::new();
//! files.insert("shelf/tales.book", "cover.txt\nOnce upon a time\nThe end");
//! files.insert("shelf/cover.txt", "Tales");
//!
//! let mut assets = AssetServer::new(AssetServerConfig::inline())?;
//! assets.mount("memory", "", 0, files);
//! assets.register_loader(BookLoader);
//!
//! // Blocks until the book and everything it depends on is loaded.
//! let tales = assets.load_sync::<Book>("shelf/tales.book")?;
//! let book = assets.get(&tales).ok_or("loaded")?;
//! assert_eq!(assets.get(&book.cover).map(|text| text.0.as_str()), Some("Tales"));
//! assert_eq!(book.pages.len(), 2);
//!
//! // A sub-asset has a path of its own and shares the file's one load.
//! let last = assets.load::<Page>("shelf/tales.book#page1");
//! assert_eq!(assets.get(&last).map(|page| page.0.as_str()), Some("The end"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

// Diagnostics go through sinks; a library never prints.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod background;
mod error;
mod handle;
mod host_fs;
mod identity;
mod loader;
mod pack;
mod path;
mod server;
mod shared;
mod source;
mod vfs;

#[cfg(test)]
mod tests;

pub use error::{AssetError, AssetEvent, BoxedError, LoadState, Priority};
pub use handle::{Handle, HandleId, UntypedHandle, WeakHandle};
pub use identity::{ArtifactCache, ArtifactKey, AssetId, Manifest, ManifestEntry};
pub use loader::{Asset, AssetLoader, Bytes, BytesLoader, LoadContext, Text, TextLoader};
pub use pack::{
    PackOptions, manifest_of_source, pack_directory, pack_directory_to_file, pack_source,
    pack_source_to,
};
pub use path::{
    AssetPath, Glob, GlobError, MAX_PATH_BYTES, MAX_SEGMENT_BYTES, PathError, normalize,
    rooted as rooted_path, sanitize as sanitize_path,
};
pub use server::{
    AssetInfo, AssetRequester, AssetServer, AssetServerConfig, AssetStats, GroupId, LoadOptions,
    LoadProgress, TypeStats,
};
pub use source::{AssetSource, DirectorySource, FileStamp, MemorySource, PackSource, SourceError};
pub use vfs::{Fingerprint, Vfs, VfsError};
