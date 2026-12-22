# renew-asset

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/asset) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The runtime asset pack: a single file holding many named blobs, each with
a digest of its own contents. A writer that is deterministic, and a
reader that trusts nothing the file tells it.

## Contract

- **The same inputs produce byte-identical output.** Entries are sorted by
  name before writing, so the order they were added in — and therefore the
  order a directory happened to be walked in — never reaches the bytes.
  Nothing here reads a clock, a path, or the environment, and the crate's
  [clippy.toml](https://github.com/renew-engine/renew/blob/main/crates/asset/clippy.toml) rejects all three at lint time rather than by
  review.
- **Names are unique and sorted.** Enforced when writing and re-checked
  when reading, because a reader must not assume the file in front of it
  came from this writer.
- **A pack is read, never trusted.** Every length is validated against the
  bytes actually present before it is used to slice anything; all
  arithmetic is checked; and the four regions must account for the file
  *exactly*, so a truncated download and an appended payload are refused
  alike. A malformed pack costs no allocation — everything the reader
  returns borrows the caller's buffer.
- **The crate never touches the filesystem.** It takes bytes and returns
  bytes. The size bound on reading an untrusted file belongs at the seam
  that can refuse an oversized one, which is the caller.

## The format

Little-endian, four regions:

```
header    magic "RENEWPK\0" (8) | format u32 | count u32 | names_len u32 | data_len u32
entries   count × { hash u64 | name_off u32 | name_len u32 | data_off u64 | data_len u64 }
names     names_len bytes of UTF-8
data      data_len bytes
```

Entries are fixed width, so the table can be bounds-checked as a whole
before any of it is read and an entry can be found by index without
parsing the ones before it. Names live in one blob rather than inline,
which is what keeps the table fixed width. `format` is a version, and a
reader refuses one it does not know rather than guessing — reading an
unknown layout means treating attacker-chosen bytes as offsets.

## Format 2: the indexed pack

Format 1 is read whole and borrowed, which suits a small bundle. A
shipping build of many large files needs to be read in pieces, so there
is a second format beside it (`IndexedPackWriter`, `IndexedPackBuilder`,
`IndexedPack`):

```
header  64 bytes   magic "RENEWPK2" | format u32 | alignment u32 | count u32 | names_len u32
                   | data_off u64 | data_len u64 | index_hash u64 | reserved u64 | header_hash u64
table   count × 56 path_hash u64 | name_off u32 | name_len u32 | offset u64 | stored_len u64
                   | raw_len u64 | content_hash u64 | codec u32 | reserved u32
names   names_len  UTF-8
data    data_len   each entry starts on a multiple of `alignment`
```

- **One entry without the pack.** A reader fetches the 64-byte header,
  learns the length of header + table + names (`prefix_len`), fetches
  that, and from then on reads exactly one entry's byte range per lookup.
  The crate still does no I/O: it parses the pieces the caller read.
- **Lookup by path hash.** The table is sorted by `(path_hash, name)`;
  `find` is a binary search on the hash plus a name comparison, so a
  collision costs a comparison and never a wrong answer.
- **Per-entry compression behind `PackCodec`.** The builder compresses an
  entry when a codec is set and the result is smaller, and records the
  codec's id; `insert_stored` opts an entry out. The application supplies
  the codec — only a small run-length codec (`RleCodec`) is built in.
- **Alignment.** Every entry starts on a multiple of a power-of-two
  alignment chosen at build time (16 by default, 4096 for direct I/O).
- **Integrity.** The header carries its own hash and the hash of table
  and names; each entry carries the hash of its uncompressed bytes, which
  `decode` checks unless told not to. Because the table holds every
  content hash, `index_hash` identifies the whole build. FNV-1a-64 again:
  it detects damage, it does not resist forgery.
- **Deterministic**, like format 1: same names, bytes, alignment and
  codec, same output, whatever the insertion order.
- **Validated, not trusted.** Hashes, bounds, alignment, ordering, name
  encoding and the stored/raw length of uncompressed entries are all
  checked before an index is returned; a codec is told how long its
  output must be and anything else is refused.

Packing a directory lives in `renew-assets` (`pack_directory`), because
this crate never touches the filesystem.

## Public API

Format 1: `PackBuilder::insert` and `finish` to write; `Pack::read` to
validate and borrow; `entries`, `get` (a binary search, which the sort
order exists to allow), and `mismatched` to verify payloads against their
digests.

Format 2, writing: `IndexedPackWriter` is given names (`add`,
`add_stored`) and then `write`s the pack to a sink, asking a callback for
each entry's bytes — twice, once to measure and once to write — so that
a pack of any size is written while one entry is in memory.
`IndexedPackBuilder` (`insert`, `insert_owned`, `insert_stored`, `finish`)
keeps everything in memory and returns one buffer, for small packs. The
two produce identical bytes.

Format 2, reading: `IndexedPack::prefix_len`, `parse_prefix` and `parse`
validate and build an owned index; `find`, `names`, `entries` look
entries up; `decode` (or `decode_owned`, which returns an uncompressed
entry without copying it) turns one entry's stored bytes into its
content; `damaged` checks a whole pack. `PackCodec` is the compression
seam and `RleCodec` the one codec included.

Verification is separate from reading on purpose: reading is what every
consumer does and stays proportional to the table, while verifying touches
every byte. `renew asset-inspect --verify` asks for it; a runtime load
would not.

## Thread safety and ownership

No shared state, no interior mutability, no globals. `Pack<'a>` borrows
the buffer it was read from and cannot outlive it, which is what makes a
malformed file free of allocation. Both types are `Send` and `Sync` when
their contents are; nothing here synchronises because nothing here is
shared.

## Testing

The recorded fuzz corpus is replayed as a merge gate: every committed
input under `fuzz/corpus/asset_pack/` feeds `Pack::read` (and the
integrity walk, result discarded) in a stable test that fails loudly
if the corpus is missing or below its committed floor. A crash input,
when one ever exists, additionally becomes a permanent named
regression test beside this suite, independent of the corpus.

Round-trip and ordering properties over generated packs (seeded), a
hostile-input property that hands the reader arbitrary bytes and
pack-shaped bytes and requires an answer rather than a panic, and a golden
test asserting the exact byte layout by hand.

Format 2 has its own round-trip, determinism and prefix-only tests, plus
one that corrupts every byte of a pack's index in turn *and recomputes the
hashes* — the file a hostile writer would produce — and requires the
reader to refuse it or return an index that is safe to use.

The golden test earns its place: the properties prove the writer and reader
agree with *each other*, which two halves of the same mistake also do. The
golden test is the only one that proves they agree with the format as
documented.

**Real fuzzing is required before this module is called stable, and is
not here yet.** The hostile-input property is a small fuzzer with a fixed
budget standing in for it, and the gap is tracked rather than left
implicit.

## Status

`bootstrap`. The container is settled enough to build on; what is stored
in it is not. The `[package.metadata.renew]` table in
[Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/asset/Cargo.toml) is authoritative for maturity and manifest
metadata.

## Key decisions

- **No importer, and no media codecs.** A real importer needs an image
  or audio decoder, which is a dependency the owner has not approved —
  and a subcommand that only copied bytes would be worse than its
  absence. The crate is the container, which is the part that has to be
  right before anything is stored in it. (Compression of entries in
  format 2 is a seam, `PackCodec`, not a bundled library.)
- **FNV-1a-64 for the digest.** No dependency, a dozen lines, and **not
  collision-resistant**. This is content *addressing* — telling whether
  two blobs are the same one, for change detection and deduplication — not
  integrity against someone choosing the bytes. A pack from an untrusted
  source is safe because the reader validates its structure, not because
  its hashes could not be forged.
- **Sorting is the determinism mechanism**, rather than recording an
  explicit order. It is cheap, it is directly testable, and it makes
  lookup a binary search instead of a scan.
- **Duplicates are refused, not resolved.** A pack with two `mesh/hero`
  entries has no correct reading, and silently keeping one is discovered
  years later by someone whose asset did not change when they changed it.

## Using renew-asset 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-asset = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-asset --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
