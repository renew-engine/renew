# renew-csv

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/csv) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Reading and writing delimiter-separated tables: RFC 4180 CSV and its
relatives (tabs, semicolons, comment lines, a header row or none).

**At a glance**

- A record-at-a-time reader, a whole-table view, and an RFC 4180 writer
- Configurable delimiter, quoting and comments; typed field parsing
- Strict mode that refuses malformed tables, and a tolerant mode that reads around them

## What exists

- **`Reader`** — walks a table held in memory one record at a time. Each
  record is decoded into a scratch buffer the reader reuses, so reading
  allocates nothing per field and nothing per record. Columns are looked
  up by header name; fields are read as text or parsed as numbers,
  booleans and options.
- **`Table`** — the whole table in one text arena, for random access by
  row and column.
- **`Writer`** — produces text the reader, and any RFC 4180 reader, reads
  back unchanged; quotes only where needed (or always, on request).
- **`Options`** — delimiter, quote character (or none), comment prefix,
  header row, trimming, strict or tolerant mode, blank-line handling, and
  bounds on fields per record and bytes per field.
- **`FromField`** — the trait behind typed parsing; implement it for a
  type of your own to read it straight from a cell.

```rust
let mut reader = renew_csv::Reader::new(bytes, renew_csv::Options::default())?;
let (id, hp) = (reader.require_column("id")?, reader.require_column("hp")?);
while let Some(row) = reader.next_row()? {
    let id: u32 = row.parse(id)?;
    let hp: f32 = row.parse_or(hp, 100.0)?;
}
```

## Contract

- Every byte string gets records or a `CsvError`; nothing panics.
- Every error names the 1-based line the record starts on, and the
  1-based column where there is one. A failed typed parse also names the
  column's header, what was expected and the text that was there.
- **Strict mode (the default) refuses**: a record whose field count
  differs from the header's, a quote inside an unquoted field, text after
  a closing quote, an unterminated quote, invalid UTF-8, duplicate header
  names.
- **Tolerant mode reads around all of those**: ragged rows come back as
  they are, stray quotes are literal, an unterminated quote ends at the
  end of the input, invalid UTF-8 becomes U+FFFD, the first of two
  identically named columns wins. The two that change what the table
  says — an unterminated quote and invalid UTF-8 — are reported by
  `Reader::repairs`, so a caller that reads loosely can still refuse
  damage.
- Both modes accept LF, CRLF and a bare CR as record ends, keep line
  breaks inside quoted fields, and skip a UTF-8 byte-order mark.
- Bounded work: `max_fields` and `max_field_len` are enforced while a
  record is read (an over-long field is refused before it is copied), and
  the duplicate-header check costs n log n in the header's width.
- What `Writer` writes, `Reader` reads back: a record with no fields, or
  one empty field, is written as `""` (a blank line would be skipped),
  and a first field starting with U+FEFF is quoted (an unquoted one would
  be taken for a byte-order mark).
- Trimming removes spaces and tabs *outside* quotes only.
- An empty unquoted field and `""` are both the empty string;
  `Row::was_quoted` tells them apart for callers that give the difference
  a meaning.
- Typed parsing never depends on regional settings: `.` is the decimal
  separator everywhere. Floats must be finite.
- The crate never touches the filesystem and has no dependencies.

## What is not there

- Reading from a stream: the input is a byte slice already in memory.
- Encodings other than UTF-8. Convert first, or read in tolerant mode and
  accept replacement characters.
- Multi-character delimiters, escape characters other than the doubled
  quote, and per-column quoting rules.
- Mapping a record onto a struct. Read the columns you need by name.

## Manifest

`Cargo.toml` is authoritative for maturity, core status and dependencies.
Contract lints live in `clippy.toml`: clock reads, filesystem access and
thread spawning are rejected at lint time.

## Using renew-csv 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-csv = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-csv --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
