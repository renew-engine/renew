# renew-assets

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/assets) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Runtime asset management: finds asset bytes through a virtual file system,
loads them off the main thread, and owns the results behind typed,
reference-counted handles that follow hot reloads.

**At a glance**

- A virtual file system with named sources and one path gate for every read
- Typed strong and weak handles, background loading and load events
- Hot reload and a memory budget
- Stable asset ids and packing a directory into a pack file

The crate knows nothing about any asset type. Textures, meshes, sounds
and the rest register a loader from their own crates; only raw bytes and
UTF-8 text are built in.

```rust
let mut assets = AssetServer::new(AssetServerConfig::default())?;
assets.mount("game", "", 0, DirectorySource::new("assets"));
assets.register_loader(MaterialLoader);
let hero: Handle<Material> = assets.load("characters/hero.mat");

// once a frame
assets.update();
if let Some(material) = assets.get(&hero) { /* ... */ }
```

## What exists

- **Virtual file system** (`Vfs`, `AssetSource`). Named sources mounted at
  virtual folders with a priority: loose directories, memory, pack files.
  A patch or a mod is a higher-priority mount over the same folder, and
  can hide files of the mounts beneath it. Listing, `children`, glob
  matching (`*`, `?`, `**`, classes, `{a,b}`), ranged reads for streamed
  content.
- **One path gate** (`sanitize_path`, `rooted_path`). Every source passes
  what it is asked for through it; see the contract below.
- **`AssetServer`**. Typed `Handle<T>` (strong, weak, untyped;
  generational ids), load states, loaders registered by asset type and
  extension. A loader can request **dependencies** (`ctx.load`), read
  other files into its asset (`ctx.read`, `ctx.load_direct`), and emit
  **labelled sub-assets** (`robot.glb#mesh0`). In-flight loads are shared,
  never duplicated. Blocking loads exist for tools and tests.
- **Background loading.** Loads run on worker lanes; results are applied
  in `update()`, optionally a bounded number per call. Priorities
  (dependencies inherit them; asking again raises a queued load),
  cancellation, load groups with progress, a cross-thread
  `AssetRequester`.
- **Hot reload.** Polls the stamps of the files each asset was built
  from, a bounded number per update, on a load lane. A changed file
  reloads in place — same handle, new value — along with every asset
  that read it. A failed reload keeps the old value. Missing or broken
  files are watched too.
- **Events.** `Loaded`, `Reloaded`, `Unloaded`, `Failed`, drained by the
  game once a frame.
- **Memory.** Assets report their size; a budget keeps unreferenced
  assets as a cache and unloads the least recently released when over.
  Without a budget an optional delay bridges scene changes. Per-type
  statistics, a per-asset listing, placeholders for assets not loaded yet.
- **Stable identity.** `AssetId`s that survive renames, a text `Manifest`
  of ids, paths, dependencies and tags, and an `ArtifactCache` keyed by
  a SHA-256 of the source, the importer and its version, so expensive
  conversions run once. `prune` keeps the cache to a size.
- **Packing.** `pack_directory_to_file` / `pack_source_to` write a
  format-2 pack (see `renew-asset`) of any size holding one file at a
  time; `pack_directory` / `pack_source` build a small one in memory.
  Both are deterministic. `PackSource` serves a pack, reading one entry
  — or one range of an entry — at a time from disk.

## Contract

- **Poll-based.** No async runtime, no callbacks. Requests return a
  handle at once; `update()`, called once a frame on the thread that owns
  the server, is the only point at which values appear, change or
  disappear. A reference from `get` is valid until the next `&mut` call.
- **`update()` does not block on I/O.** With background threads it reads
  no file, runs no loader, and does not even ask a watched file for its
  modification time — the load lanes do all three. The blocking calls
  are named as such: `load_sync`, `wait_until_idle`, `check_for_changes`,
  `read_manifest`, `load_glob` (it lists the sources). With
  `background_threads: 0` loads and change checks run inside `update()`,
  at most `inline_loads_per_update` files and about
  `watch_files_per_update` checks per call.
- **No path from data leaves its source.** Paths are virtual: `/` or `\`
  separated, with `.` and `..` folded lexically and never above the
  root. What remains must pass one gate, `sanitize_path`, before any
  source looks at it: no leading separator (absolute, network or device
  paths), no `..`, no `:` (drive prefixes, alternate data streams), no
  control characters or `* ? " < > |`, no segment ending in a dot or a
  space, no device names (`CON`, `NUL`, `COM1`, …), nothing over 1024
  bytes. The rules are the same on every operating system, so content
  behaves the same everywhere. A directory source joins what is left
  one plain segment at a time and checks that the result is still under
  its root (`rooted_path`); a pack serves an entry only under a name the
  gate leaves unchanged, and refuses to be built from any other name.
  A refused path is an error naming the path and the rule
  (`AssetError::InvalidPath`). Links (symbolic links, junctions) inside
  a directory source are followed when what they lead to lies under the
  root, and only then: a link out of the root is neither read nor
  listed (`follow_links_out_of_root` opts in, for a development tree
  that links a shared folder in).
- **What a source serves, it lists.** Listing, globbing and packing see
  every file a read can reach, through links too, so a pack holds what
  the loose tree serves. The one exception is the endless spellings a
  link back up the tree creates (`a/up/a/up/…`): such a link is not
  walked into, and every file behind it is listed under its plain path.
- **File names are taken whole where a file is meant.** Reads in a
  loader (`ctx.read`, `read_range`, `read_relative`), `reload`, globs
  and manifests treat `#` as part of a name; only a requested asset path
  (`load`) reads the text after `#` as a sub-asset label, and a direct
  load refuses one.
- **One spelling per file.** Paths are case-sensitive everywhere, and a
  loose directory enforces the exact case on disk by default
  (`strict_case`), so a path that works from loose files works from a
  pack and on another system, and a hidden file cannot be reached by
  another spelling.
- **Every requested asset ends `Loaded` or `Failed`.** A slot that is
  wanted and waiting always has a load behind it: asking for a path
  whose earlier load was dropped or cancelled starts it again. A load
  that failed for a reason of the file's own (not found, loader error,
  loader panic, missing label) stays failed until the file changes —
  hot reload watches it — or `reload(path)` is called; asking again does
  not retry it.
- **A strong handle is the asset's lifetime.** While one exists the asset
  stays loaded and its id valid; the server also keeps an asset's
  dependencies alive for it. When the last handle drops the asset is
  unloaded at the next update, after the configured delay, or — under a
  memory budget — when room is needed. Ids are generational: a stale id
  never reaches a newer asset.
- **Strong handles that form a cycle keep each other alive**, as with
  any reference counting — and `ctx.load` counts: the server holds what a
  loader requested for as long as the requesting asset lives. For a
  reference back to an owner, store a path, an `AssetId` or a
  `WeakHandle` and resolve it when needed (`handle_for`, `upgrade`).
- **One load per file.** A file loads as a unit: its root asset and all
  of its labelled sub-assets come from a single run of its loader,
  however many of them were requested. A loader is chosen by asset type
  and the file's longest matching extension (`scene.json` before `json`).
  A label a loaded file is known not to hold is refused without loading
  the file again.
- **Loaders run on worker threads and must not panic.** Bad input is an
  error value. In a build that unwinds, a loader that panics anyway
  fails its asset with `LoaderPanicked` and the lane carries on; in a
  build where panics abort (the workspace's release profile) it ends
  the process.
- **Bounded work for any input.** Paths, glob patterns, pack indexes and
  manifests are parsed in time and memory bounded by their length;
  nothing is allocated on the word of a count read from a file.
- **No clock, no ambient state.** Pacing is counted in calls to
  `update()`; files are reached only through `renew-platform`.

## Threads

`background_threads: n` gives `n` load lanes (at most 64). The job
pool's dispatch is blocking by design, so one coordinating thread —
started through the platform seam — owns the pool and stays inside a
single dispatch whose lanes take loads from the queue until the server
is dropped. The main thread only queues requests and collects results.
Dropping the server tells running loaders to stop
(`LoadContext::is_cancelled`), lets them return, and joins every thread.
The lanes are the server's own, beside whatever job pool the game runs;
size the two together. The arrangement is confined to
`src/background.rs` and goes away when the job system offers detached
tasks.

## Not there

- No asset processing pipeline: importers that rewrite source files into
  build artefacts ahead of time. The artefact cache covers conversions
  done at load time.
- No file-system watcher; change detection is polling.
- Hidden paths are set by the application (`hide`, `hide_all`); a pack
  does not carry its own list of deletions.
- No per-request loader settings. A loader that needs import settings
  reads a sidecar file, which then counts as one of its inputs.
- No general-purpose compressor of its own: packs take any `PackCodec`,
  and the one built in is run-length. The engine's LZ4 lives in the save
  crate; the app framework adapts it (`renew_app::plugins::Lz4PackCodec`).
- No saving of assets back to sources.
- Packs are immutable while mounted and are not hot-reloaded. Only the
  engine's own pack formats are read; there is no zip support.
- A sub-asset label that a reloaded file no longer emits keeps its last
  value rather than being unloaded.
- A listing stops below a folder whose path is already longer than a
  served path may be (nothing there could be read) and refuses a tree
  of more than about a million entries, links counted.

## Status

`bootstrap`. The `[package.metadata.renew]` table in `Cargo.toml` is
authoritative for maturity and manifest metadata.

## Using renew-assets 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-assets = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-assets --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
