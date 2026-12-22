# renew-tilemap

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/tilemap) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Worlds built from a grid of tiles: storage, editing, auto-tiling, lookups, and the collision
geometry and path costs a physics world and a path search consume. A simulation crate: integers
and fixed point only, no floats, no hashing, defined iteration order, a `digest()` on every
stateful type.

## What exists

- **Tiles and tile sets.** A `Tile` is four bytes: tile set, id, and one of the eight flips and
  rotations (`TileTransform`, the map editors' three flags). A `TileSet` holds per-tile class,
  typed properties, collision (`Full` cell or integer polygons), a one-way side, frame
  animations in ticks, auto-tiling probability, a path cost and terrain data. Only tiles that
  carry data are stored, so a declared tile count costs nothing. Collision polygons have at
  most 1024 corners (`MAX_POLYGON_POINTS`), which bounds the self-crossing check.
- **Maps and layers.** `TileMap` holds a `Grid`, tile sets and layers: tile layers stored in
  32 x 32 chunks that exist only where a cell is set (a chunk with up to 64 cells keeps a short
  sorted list, a fuller one the 4 KiB array), object layers (rectangles, ellipses,
  points, polygons, polylines, tile objects, text, each with a class and properties) and image
  layers. Finite maps refuse cells outside their bounds. Every change stamps the chunk with a
  revision and marks it dirty for renderers (`take_dirty`).
- **Grids.** Orthogonal, isometric diamond, staggered (either axis, odd or even) and hexagonal
  (pointy or flat, offset or axial). Geometry is computed in half layout units where every
  corner is an integer; `world_to_tile` compares a world point against cell edges by exact
  128-bit cross-multiplication, so conversions round-trip and every point has one owner.
  Neighbours, step distance, and axial conversion for hexagons.
- **Editing.** Set, many cells, fill, rectangle outline, line (Bresenham, or the hexagonal line),
  flood fill (side adjacency of the grid shape) and stamps (captured, flipped and rotated with
  their tiles). Each returns a `ChangeList`; `apply` undoes or redoes it atomically and refuses
  with `Conflict` when the map moved on; `History` keeps capped undo and redo stacks.
- **Auto-tiling** (`terrain`). Terrain sets matching sides (4-neighbour bitmask, Wang edges),
  corners (Wang corners) or both (the 47-tile blob). `paint` (and erase) picks the best tile for
  painted cells and re-picks their neighbours; `retile` recomputes a region. Mask helpers for the
  blob, 16-tile side and corner layouts. Flips and rotations stand in for missing tiles when the
  set allows. Ties are broken by tile probability with a per-cell hash of a caller's seed.
- **Queries.** `cast_ray` walks the cells a ray crosses on any grid shape (exact orientation
  tests at 256 bits, a ray starting on a corner or an edge handled like one a hair to its right)
  and reports the first the caller calls solid. Stretches far from anything stored are cut off,
  and on orthogonal and isometric grids whole empty chunks are crossed in one exact step; `cast_ray_collision` tests
  the tiles' real shapes, entering one-way tiles only through their one-way side
  (`cast_ray_collision_with` reuses caller buffers);
  `line_of_sight` between cell centres is conservative at corners and symmetric; `ray_cells`
  lists the cells; `tile_at_world`.
- **Collision geometry.** Whole solid cells merged into the fewest rectangles (minimum
  partition: maximum set of non-crossing chords between reflex corners via bipartite matching);
  the boundary of all solid shapes traced into simple closed loops (counter-clockwise, holes
  clockwise; where holes touch at a corner the loops are cut there) with exact edge
  cancellation, so partial shapes and slopes join the outline; one-way tiles as
  one-sided chains of their facing surfaces, hidden where a solid tile rests on them. Tiles carry
  a collision layer mask, and builds and rays select layers.
  `CollisionCache` keeps this per chunk and rebuilds only chunks whose 3 x 3 neighbourhood
  changed; chains crossing a chunk border carry ghost corners for seamless chain shapes.
- **Navigation export.** `cost_grid` turns layers into blocked cells and cost multipliers (an
  explicit cost below one is kept).

## Contract

- Tile space has row 0 at the top. Layout space is integer units (pixels), y down. The world is
  `origin + scale * layout`, default scale `(1, -1)` (+Y up, rows going down). Tile to world is
  exact when the scale's raw bits are even; world to tile is always exact.
- Solid loops are counter-clockwise in the world and chains keep solid on their left.
- Tile collision polygons are in the tile set's tile box, which sits on the cell's bottom edge
  (at its left on orthogonal grids, centred otherwise). Polygons of one tile must not overlap
  each other, and shapes must stay inside their cell for outlines to merge correctly.
- Digests cover everything that shapes future behaviour; layer revisions, dirty sets and the
  shape revision are consumer bookkeeping and are left out (stated at each digest).

- `build_geometry` costs what is stored in the region, however large; its rectangles are the
  fewest within each chunk (the same ones the cache keeps). `merge_rectangles` on its own costs
  memory in proportion to the region's area and is meant for chunk-sized regions.
- Collision caches rebuild when a tile's collision changes, the grid changes or a tile set is
  added; other tile set edits leave them alone.

## Not there

- Terrain painting on staggered and hexagonal grids (orthogonal and isometric only).
- Numbered alternative tiles with their own data (alternatives are the eight transforms only),
  and ellipse collision shapes.
- Ghost corners of chunked chains see one cell past the chunk border; a straight run longer
  than that reports its nearer point on the same line. Open chains are not cut where holes touch
  at a corner (closed loops are).
- On staggered and hexagonal grids rays skip only the empty space outside everything stored,
  then walk cell by cell (at most `MAX_RAY_CELLS` cells).
- Rectangle merging on staggered and hexagonal grids (their whole cells come out as polygons).

## Using renew-tilemap 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-tilemap = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-tilemap --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
