# renew-save

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/save) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Save files: versioned binary sections, compression, checksums and atomic
writes. A save either loads exactly as written or is refused, and is
never half written.

**At a glance**

- A versioned binary container with LZ4 compression and checksums
- Atomic writes with backups, save slots and migrations
- An append-only journal and a settings store
- Hostile input gets a named refusal, and a save that would not load is not written

## What exists

| Piece | What it does |
|---|---|
| `hash` | CRC-32 (IEEE, as zlib and PNG) and XXH64. |
| `lz4` | The LZ4 block format: a greedy hash-table compressor, a slower hash-chain compressor with lazy matching that produces smaller blocks, and a bounds-checked decompressor that reads both. |
| `binary::Writer` / `binary::Reader` | Explicit little-endian values: fixed-width integers and floats, variable-length integers (zigzag for signed), strings, byte runs, counted typed arrays, fixed-point bits (raw, or delta-coded runs), and length-prefixed records. |
| `binary::Encode` / `binary::Decode` | Traits a type implements once by listing its fields; `Option`, `Vec`, arrays, tuples and `BTreeMap` of it then encode and decode with `Writer::put` and `Reader::get`. |
| `SaveBuilder`, `SaveFile`, `SaveView` | The container: named sections, each with a layout version, optional LZ4, optional column storage for tables of fixed-size records, and a checksum. |
| `Migrations` | Steps that rewrite one section from an old layout version to a newer one, and steps that restructure a whole file; they chain. |
| `AtomicFile` | Write to a temporary file beside the target, force it to the device, rotate backups, rename into place. Loading chooses between the copies by what their content says (`Stamp`), never by which file names exist, and says which it used. |
| `SlotStore` | A directory of save slots with caller-supplied metadata and a thumbnail blob per slot; listing reads only those. `rolling_slot` picks the next slot of a ring of autosaves. |
| `Journal` | An append-only autosave log of checksum-chained records, with atomic compaction into a snapshot. |
| `Settings` | A typed settings store: defaults, ranges and choices, change notifications, JSON persistence. |

The container's byte layout is documented at the top of
`src/container.rs`; the journal's at the top of `src/journal.rs`.

## Contract

- **Loads exactly or is refused.** A container is accepted only if its
  length, header checksum, table checksum, table layout, whole-file hash
  and every decoded section's checksum agree. Each refusal is a named
  `SaveError`. Nothing is returned from a file that is wrong anywhere.
- **Never half written.** `AtomicFile` replaces a file by rename after
  the new bytes are on the device; the rename commits the write. A crash
  at any step leaves the previous copy or the new one.
- **Copies are chosen by content, never by name.** Cloud clients, players
  restoring a backup and people editing a settings file all write these
  files, so a temporary left by a crash may be older than the file beside
  it. Each slot save carries a stamp (`slot.gen`: its write sequence and
  the hash of the file it was written to replace). A temporary is used
  only when its stamp shows it was written to replace exactly the file
  that is there, or when the file is missing or damaged; otherwise the
  committed file is current, and the next save replaces the leftover
  temporary and keeps the file as its backup. Content with no stamp
  (`Settings`, `AtomicFile::load`) never lets a temporary outrank a valid
  file. A fallback is never silent: `SlotStore::load` answers which copy
  it used, and `load_detailed` why each copy before it was refused. A
  temporary that is the current copy is promoted to the file's name
  before the next write can truncate it. One writer per file at a time.
- **A save that would not load is not written.** `SaveBuilder::finish_within`
  and `SlotStore::save` check the section count, each section and the
  total against the `Limits` the reader applies (`LimitExceeded`), and the
  slot store opens the finished bytes as a reader would before anything
  on disk changes. Default limits: 4096 sections, 256 MiB per section and
  in total; raise them with `SlotStore::with_limits` for larger saves.
- **Input is hostile until verified.** No read panics or runs past its
  data. Declared sizes are checked against `Limits` and against what the
  stored bytes could possibly expand to before memory is reserved. The
  LZ4 decompressor refuses zero offsets, offsets before the start of its
  own output, truncated sequences, blocks that break the end-of-block
  rules and any block that does not decode to exactly the declared
  length, and leaves its output buffer untouched on refusal. Collections
  never reserve more memory than the input left could describe. Counts a
  caller passes are bounded: at most `MAX_BACKUPS` backups, `MAX_ROLLING`
  slots in a rolling set.
- **Old saves keep loading.** A length-prefixed record lets a newer
  reader see that an older record ended early (`Reader::optional`) and an
  older reader skip fields a newer writer added. Layout changes that
  records cannot absorb go through `Migrations`. A save from a *newer*
  build is refused by name instead of being misread, and so is a gap in
  the file steps (`NoFileMigration`): a file is never stamped current
  without the steps between its version and the build's. Steps and
  settings listeners are `Send + Sync`.
- **Byte order is explicit**: little-endian everywhere, no struct layout.
- **A newer save is not clobbered.** `SlotStore::save` refuses to replace
  an intact save written by a newer application version; `overwrite`
  does it once the player has agreed.
- **Journal records are all-or-nothing.** One record is one write; a
  record cut short by a crash is dropped at the next open. A complete
  record that fails its checksum is damage: it and everything after it
  are dropped, and the file as it was is kept first as
  `<name>.damaged.<sequence>` (a name of its own for each damage). Keeping
  that copy or cutting the tail never fails the open. Each checksum
  covers the one before it, so
  records cannot be removed, reordered or spliced. An append that would
  grow the journal past what `open` reads (1 GiB) is refused
  (`JournalFull`): compact first. Each append opens, writes, syncs and
  closes the file; a few a second is the intended rate.
- **Listing is cheap.** `SlotStore::list` reads only each slot's header,
  table, trailer and three small reserved sections, each verified by its
  own checksum, and lists the copy `load` would choose;
  `load` verifies every byte. Slot names are lowercase
  (`[a-z0-9_-]`, 1 to 64), so a name means one file on every system.
- Only `AtomicFile`, `SlotStore`, `Journal` and `Settings::save`/`load`
  touch the filesystem, and only through `renew_platform::fs`. No module
  reads a clock or keeps global state.
- Checksums detect damage. They are not a defence against tampering.
- The LZ4 code follows the block format's rules on both sides, and its
  blocks have been exchanged with the reference implementation in both
  directions.

## Using it

```rust
use renew_save::binary::Writer;
use renew_save::{Compression, SaveBuilder, SlotMeta, SlotStore};

let mut player = Writer::new();
let record = player.begin_record();
player.str("Ada");
player.var_u64(1200);
player.end_record(record)?;

let mut save = SaveBuilder::new(*b"DEMO", 1);
save.section("player", 1, player.as_bytes(), Compression::Lz4)?;
save.records("units", 1, unit_bytes, 24, Compression::Lz4)?; // 24-byte records

let slots = SlotStore::new(save_dir, *b"DEMO", 2);
slots.save("slot-1", &SlotMeta { metadata: b"Chapter 3", thumbnail: png }, save)?;

let loaded = slots.load_detailed("slot-1")?; // which copy, and why newer ones were refused
let file = loaded.file;
let mut reader = file.reader("player")?;
```

## What is not there

- Encryption or signing: a determined player can edit a save.
- Deriving a struct's encoding automatically: `Encode` and `Decode` are
  written by hand, in an order the code states.
- Streaming a section to disk as it is produced: a save is assembled in
  memory and written whole.
- Background (off-thread) saving and cloud synchronisation; both belong
  to the application, which can hand `SaveBuilder::finish`'s bytes to
  either.
- The LZ4 frame format, dictionaries and optimal parsing; only the block
  format, with a fast and a thorough compressor.
- Merging settings from several files, or settings nested in groups: one
  flat object of dotted keys.

## Manifest

`Cargo.toml` is authoritative for maturity, core status and dependencies.
Contract lints live in `clippy.toml`: clock reads, direct filesystem
access and thread spawning are rejected at lint time.

## Using renew-save 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-save = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-save --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
