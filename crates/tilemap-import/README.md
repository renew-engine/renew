# renew-tilemap-import

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/tilemap-import) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Reads tile maps authored in Tiled and LDtk into `renew_tilemap::TileMap`.

## What exists

- `read_tiled_map(json, files, options)`: a Tiled JSON map (`.tmj`). Orthogonal, isometric,
  staggered and hexagonal headers; finite layers (CSV array, or base64 plain, zlib or gzip) and
  infinite maps' chunks; tile flips (horizontal, vertical, diagonal); embedded and external tile sets
  (`.tsj`); object layers with rectangles, ellipses, points, polygons, polylines, text and tile
  objects; object templates (`.tj`); image layers; group layers, flattened.
- `read_tiled_tileset(json, options)`: a Tiled tile set on its own.
- Tile sets keep the atlas (image, size, margin, spacing, columns), draw offset, per-tile class,
  properties, image (image collections), probability, collision rectangles and polygons,
  animations and Wang sets (as terrain sets with their transformation rules).
- Properties of every Tiled type: string, int, float (fixed point), bool, color, file, object,
  and class (members typed from their JSON values, since the map file does not carry the
  project's type definitions). The old name-to-value property form is read the same way.
- `read_ldtk(json, level, files, options)`: one level of an LDtk project, picked by index,
  identifier or iid; separately saved levels (`.ldtkl`) come through the file callback.
  IntGrid, Tiles, AutoLayer and Entities layers, level and entity fields, background colour, and
  the level's world position as the grid origin.

## The contract

- The readers never touch the filesystem. Referenced files (external tile sets, templates, a
  template's tile set, separately saved LDtk levels) come from a callback given a path relative
  to the main document's directory, with `.` and `..` folded; `None` is refused as
  `MissingFile`. A referenced path that would leave that directory (absolute, a drive or URL,
  anything with a `:`, or a `..` past the top; backslashes count as separators) is refused as
  `PathEscapes` at the member that names it, and the callback is never called with it. Paths
  that are only stored as text (images, file properties) are not confined: they are joined to
  the referring file's directory and kept as written, for the caller to resolve.
- Every document is untrusted. Numbers are range-checked before they are cast, nesting is
  bounded, and nothing panics. Every refusal is an `ImportError` with the file (for referenced
  files), a JSON pointer, and an `ImportErrorKind` variant naming the fault.
- Units: layout units are editor pixels times `units_per_pixel`; the grid's world scale is
  `(k, -k)` with `k = world_per_pixel / units_per_pixel`, so rows go down the screen and +Y is up.
  Collision coordinates must be whole layout units (within 1e-6) or are refused. No result
  depends on floating-point functions that can differ between platforms: collision objects turn
  by whole quarter turns only, in integers (other angles are refused as `UnsupportedRotation`),
  and LDtk entity positions are `px - pivot * size` in fixed point.

- Tile space has row 0 at the top. Tiled global ids map onto the map's tile sets in their listed
  order; id 0 is empty. Isometric maps' object positions are projected out of Tiled's isometric
  object space so tile `(0, 0)`'s top corner is at layout `(0, 0)`; rectangles there become
  four-point polygons. Staggered and hexagonal maps keep Tiled's pixel positions.
- Animation durations become ticks: `round(ms * ticks_per_second / 1000)`, at least one.
- Wang sets: `corner`, `edge` and `mixed` become `Corners`, `Sides` and `CornersAndSides`; the
  eight wang ids are the eight peering values; a tile's centre terrain is the one on most of its
  matched positions (ties to the lowest).
- Group layers: names joined with `/`, offsets added, opacity, parallax and tint multiplied,
  visibility combined.
- LDtk: the map grid is the cell size of the level's lowest tile-bearing layer; another
  tile-bearing layer with a different cell size is refused (`GridSizeMismatch`). Every tile set of
  the project is added in definition order, then one generated tile set per IntGrid layer
  definition (tile `value - 1`, class = the value's identifier, a `color` property), so indices
  are the same in every level. Tiles stacked in one cell spill into layers named `<layer>#2`,
  `<layer>#3` above it, at a constant cost per tile; an IntGrid layer's auto tiles go into
  `<layer>/auto`. Tile set enum tags
  become a `tags` array property and custom data a `data` string property. Entities become
  rectangle objects: class = identifier, name = iid, position = top-left (pivot applied), ids
  numbered from one in drawing order. An EntityRef to an entity of the same level becomes
  `ObjectRef`; one to another level becomes a `Class "EntityRef"` holding the entity, layer, level
  and world iids. Fields without a value are left out.

## Limits (`ImportOptions::limits`)

Every import runs under a budget of `min(max_bytes, max(1 MiB, max_expansion x input bytes))`,
where the input is the main document plus every file the callback returns, counted as each is
loaded. Defaults: `max_bytes` 128 MiB, `max_expansion` 256. Each thing a document can make the
reader build is charged before it is built; one that does not fit is refused as
`Budget { needed, limit }` at the member that asked for it. The charges, in bytes:

| What | Cost |
|---|---|
| tile set | 512 |
| tile entry (Tiled `tiles` entry, Wang tile, LDtk IntGrid value, enum tag, custom data) | 256 |
| property value (nested ones too) | 64 |
| layer | 256 + name |
| placed cell | 4 |
| chunk a placed cell starts (kept as a short list while it holds few cells) | 128 |
| a chunk's switch to its full array, on its 65th cell | 4096 |
| object | 192 |
| object polygon or polyline point (a template's copy on every use) | 16 |
| collision polygon point | 8 |
| animation frame | 16 |
| terrain | 96 |
| LDtk cell holding stacked tiles, while its layer is read | 32 |
| every string kept, and every template copy's strings and properties | its length |
| base64-decoded tile data | its length |
| compressed tile data | four bytes per cell, charged before inflating, which is also the most the stream may produce |

Parsing the JSON is not charged: its tables are bounded by the input the caller hands over.
Besides the budget: `max_layers` (default 4096, LDtk spill layers included) refuses with
`TooManyLayers`, `max_stacked_tiles` (default 16) refuses an LDtk cell with more stacked tiles
with `StackTooDeep`, a map's 512th tile set (Tiled or LDtk) is refused before it is read, and a
collision polygon past 1024 points is refused by the tile set. Declared tile counts cost nothing,
since tile sets store only the tiles that carry data. An atlas whose tiles reach past its image
(when the image size is given) is refused as `AtlasTooSmall`.

## What is not there

- zstd-compressed tile data is refused as `UnsupportedCompression`. zlib and gzip are read:
  the deflate stream is decoded by `renew-png` with its output capped at four bytes per cell of
  the layer or chunk (charged to the budget first), and the frame is checked here (zlib header and Adler-32; gzip header,
  optional fields, header checksum, CRC-32 and size), each fault named in `CompressionFault`.
  Bytes between the end of the deflate stream and the trailer are not detected (the decoder
  does not report where the stream ended); the checksums still guarantee the tiles read.
- XML formats (`.tmx`, `.tsx`, `.tx`) are refused as not JSON.
- The hexagonal 120-degree rotation flag (gid bit 28) is refused as `HexRotation`.
- Tile collision ellipses, points, polylines, text, tile objects and shapes on tile sets with an
  isometric grid are refused as `UnsupportedCollisionShape`; collision objects rotated by other
  than whole quarter turns as `UnsupportedRotation`.
- A tile in several Wang sets keeps its place in the first only (a tile holds one terrain).
- Not carried over: `parallaxorigin`, layer `locked`, object draw order, text styling, per-tile
  sub-rectangles of image collections, tile set `objectalignment`, `tilerendersize`, `fillmode` and
  `transparentcolor`, Wang colour probabilities and the pre-1.5 terrain format. Ellipses and text
  on isometric maps keep Tiled's isometric-space size.
- LDtk: per-tile alpha, level background images, entity tiles, tags and smart colours, level
  neighbours, and the pre-1.0 IntGrid format (refused as a missing `intGridCsv`).

## Using renew-tilemap-import 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-tilemap-import = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-tilemap-import --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
