# renew-render2d

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/render2d) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

2D rendering over the rendering crate, in two paths that share the
sprite vocabulary.

- **The painter's path** (`SpriteRenderer`): batched 2D sprites, one
  atlas, one pipeline, one instanced draw per frame. Fill in canvas
  space, take the draw as an item, compose the frame on your own stack,
  hand it to whichever target you hold. Its contract is the one below,
  unchanged.
- **The world path** (`Renderer2d`, `SpriteScene`, `TileLayer`,
  `Lighting2d`, `ScreenPass`): what a shipping 2D game draws with. Many
  textures and texture arrays, sort layers with y-sorting, per-sprite
  blend modes, a 2D camera, chunked tile layers in four grid shapes,
  normal-mapped lighting with soft occluder shadows, and pixel-perfect
  upscaling. It speaks the rendering crate's general frame path, so its
  draws share frames with the canvas, post and scene renderers. See
  [The world path](#the-world-path).

## Why it is a crate

Sprite batching is policy over the rendering crate's mechanisms — which
attributes an instance carries, what order sprites composite in, what
convention the bytes obey. Policy is removable; mechanism is not. An
engine build without 2D rendering drops this crate and loses nothing
else, which the build matrix proves by building and testing without it.

## Contract

- **Fill order is draw order.** Sprites composite in exactly the order
  pushed — painter's algorithm. **No sort keys, no batch splitting**; a
  caller that wants order sorts before pushing.
- **Everything composites premultiplied.** Atlas bytes are authored,
  straight alpha: the hardware decodes them on sample and the fragment
  stage multiplies each texel's colour by its alpha. Tints are
  premultiplied by the caller. The pipeline composites
  `src + dst * (1 - src.a)` by default; a renderer built with
  `with_blend` composites that same premultiplied source by the mode
  it names, and every sprite it draws composites that way. Bytes that
  break either convention — already-premultiplied atlas bytes, a
  straight-alpha tint — composite wrong, visibly, not unsafely.
- **All allocations happen at creation.** `begin`, `push`, and `item`
  allocate nothing; a gate measures it over frames it first proves are
  alive and drawing — including the caller-side frame composition,
  which is stack arrays and allocates nothing either.
- **This crate never renders.** `item` returns the rendering crate's
  own draw item and the rendering crate's `color_attachment` the
  matching color attachment; the
  caller composes the pass and the frame itself (the borrows end at
  the render call), and targets belong to the caller. It never touches
  a window, a clock, or the filesystem — the lint file makes the ways
  that stops being true unwritable.
- **Capacity is refused by name.** Pushing past the size fixed at
  creation is a caller sizing bug and fails with a retained assertion
  saying so, never a truncated draw.
- **Zero rotation and unit scale are exact.** Such a sprite packs the
  corners an axis-aligned sprite always packed, and the vertex stage
  reproduces the previous arithmetic operation for operation, so a
  picture with no turned sprite in it is unchanged by this crate
  having rotation at all. Quarter turns and the negative-scale mirror
  permute an integer-cornered sprite's corners bit for bit, and a flip
  is a lane swap — which is what the computed oracles rely on. The sine
  and cosine of a turn are this crate's own — adds, subtracts and
  multiplies only — so a turned sprite packs the same corners on every
  platform.
- **A region that is ever turned owes a gutter.** Sampling is nearest
  by default and clamped at the atlas's edge, not the region's, and a
  turned edge resolves to a texel inside the region only up to
  interpolation rounding; so the texels bordering such a region are
  kept transparent for one texel on every side. Axis-aligned sprites at
  texel-aligned sizes never reach a neighbour and need none.
- **Under a linear filter every region owes the gutter, in the art's
  own colour.** `AtlasDesc::filter(Filter::Linear)` blends the four
  texels around a sample, so a sample half a texel from a region's edge
  reaches the neighbour at every scale but exactly 1:1 — hence the
  gutter for all. And the hardware blends the *authored* colour before
  the fragment stage multiplies by alpha, so a gutter authored black
  darkens every edge on its way to transparent; one authored in the
  neighbouring art's colour at zero alpha only fades. There is one mip
  level — the rendering crate creates no others — so art drawn at less
  than half its authored size aliases under either filter.
  `AtlasDesc::address(AddressMode::Repeat)` tiles the atlas where a
  region reaches past it, for a background drawn from one tileable
  texture; a sprite inside the atlas is unchanged by it.
- **Additive light needs no second pipeline — and can have one.** A
  tint whose alpha is zero adds `A·(R·r, G·g, B·b)` to what is
  underneath and occludes nothing — the premultiplied blend is
  `src + dst·(1 − α_src)`, and at `α_src = 0` that is addition with the
  destination's own alpha kept. It is the same arithmetic an additive
  blend state performs, out of the one pipeline this crate builds, and
  it is pinned by `additive_light_is_a_tint_with_no_alpha` on fixed
  points of the transfer function, so the oracle is exact on every
  adapter rather than within a tolerance. A tint with an alpha between
  adds and occludes in proportion. A layer of glows, sparks or light
  shafts that should *all* add — and add their own alpha, which the tint
  trick cannot — is a second renderer over the same bytes,
  `SpriteRenderer::with_blend(…, Blend::Additive)`, composited
  `src + dst` colour and alpha alike; there a tint's colour scales the
  light added, its alpha scales only what the sprite adds to the
  target's alpha, and nothing occludes, so the identity tint is light
  and the batch fade dims it. Two quarter-alpha sprites overlapping
  over black read `2α` there and `2α − α²` under the default, which is
  what `additive_sprites_add_where_premultiplied_sprites_cover` pins. Both
  are order-independent by arithmetic, and exact only up to the
  target's eight-bit storage between fragments: stacked arbitrary light
  can differ by one code with draw order.
- **Greying is not darkening, and the two are different fields.**
  `saturation` moves a sprite toward grey *at its own luminance*, so a
  desaturated sprite keeps the brightness it had; a uniform tint
  `[l, l, l, 1.0]` scales every channel toward black and keeps the
  sprite fully occluding. Reaching for the tint to grey something gives
  a dark sprite, which is why the field exists.
- **A smear never reads a neighbour.** `smear` draws a sprite as the
  average of itself over a displacement — the time-average of a moving
  object across an exposure, which is what motion blur is. The footprint
  grows to hold it, and the eight taps that fall outside the sprite's
  own source rectangle count as **transparent rather than clamping**, so
  the band fades out instead of dragging in whatever the atlas holds
  next door. It is an average, not eight copies at an eighth opacity:
  stacking eight layers at `a/8` never gets back to `a` — an opaque
  sprite composited that way lands on about 0.66 — while the mean of
  eight premultiplied samples keeps the sprite's own opacity where the
  motion covered it. A pixel whose eight taps all land in one
  solid region is byte-exact on every adapter, because the taps are
  summed as a tree and eight identical samples average back to
  themselves without rounding. **Zero smear is exact**: it takes a
  single-sample path and packs two lanes of positive zero, so a picture
  with no smeared sprite in it is unchanged by this crate having smear
  at all. Its ceiling is nearest sampling: a smear spanning `k` texels
  yields at most `k + 1` distinct samples, so at 1:1 art the band steps
  rather than gradates, and over a solid region it is a silhouette
  ghost.

## What is here

- `cut_to` — cut a rectangle to a clip box and cut its source by the
  same linear map, so every surviving pixel samples the texel it would
  have sampled uncut. It takes a rectangle and a source rather than a
  `Sprite`, deliberately: the arithmetic is about a rectangle, and an
  earlier shape that took a sprite made its one caller build one to ask
  a question about a rectangle, which cost 24% of the frame that
  exercises it. A turned or scaled quad is out of scope here — an
  axis-aligned cut of a turned quad takes the wrong pixels and cuts the
  source to match, so a caller that turns its geometry owes the clip to
  that geometry.

- `Canvas`, `Region`, `SubRegion`, `Sprite` — the pure vocabulary: a
  logical pixel space (y down from the top-left), a rectangle of atlas
  texels on texel boundaries, the same rectangle with sub-texel edges
  for a cut or nine-sliced sprite, and one placed, sized, tinted
  sprite, mirrored on either axis when asked (`flip_x`/`flip_y` — a swap
  of the sampled edges, so the geometry and its winding never move),
  turned about a fractional pivot and scaled about it (`rotation` in
  turns — a quarter turn is `0.25`, clockwise on screen; `pivot`, the
  centre by default; `scale` per axis, where a negative factor is the
  geometric mirror). A sprite built from a whole `Region` packs the same
  bytes it packed when the field was integral — both paths take the same
  `as f32` cast, so they agree even for coordinates past 2^24 where that
  cast rounds. ("Converts exactly" would be the stronger and false
  claim: `Region { x: 16_777_217, .. }` widens to `16_777_216.0`.) A
  uniform tint `[a, a, a, a]` is a fade to `a` of the sprite's opacity:
  the tint is premultiplied, so scaling all four channels is what "`a`
  as opaque" means, and scaling only the fourth would brighten the sprite
  as it faded. It can also be greyed toward its own luminance (`saturation`)
  and flashed toward a silhouette of its own alpha (`flash`), each an
  identity by default and each one lane of the record, and smeared along
  a direction in canvas pixels (`smear` — projected onto the sprite's own
  drawn axes, so turning a sprite and its smear together smears along the
  same edge of the art), two lanes and an identity of `[0.0, 0.0]`.
- `AtlasDesc` — dimensions plus **authored, straight-alpha** RGBA8
  bytes: the hardware decodes them on sample and the fragment stage
  premultiplies afterwards, so handing this API already-premultiplied
  bytes double-multiplies them. This crate parses nothing: where the
  bytes come from (an asset pack, a test fixture) is the caller's
  business, and the untrusted-input surface here is zero. How the
  texels are read is the atlas's choice — nearest and clamped from
  `new`, or `.filter(Filter::Linear)` for painted art at non-integer
  scales and `.address(AddressMode::Repeat)` for a tileable one — the
  rendering crate's own `Filter` and `AddressMode`, taken as they are,
  the way `Extent` and `TargetFormat` are.
- `SpriteRenderer` — `new` uploads the atlas and builds the pipeline
  (premultiplied blending; the sampling the atlas asked for) and the
  per-frame buffer; `with_blend` is the same with the compositing mode
  named — the rendering crate's `Blend`, so an additive renderer for
  glows is one more constructor argument, and it is a constructor
  variant rather than an atlas field because the mode is the
  renderer's: two renderers over the same bytes may composite
  differently, and that is how a scene keeps its glows beside its
  sprites; `blend` reads it back. `begin`/`push` fill; `set_offset`
  and `set_alpha` move and fade every sprite pushed after them, so a
  whole group slides or dissolves without the code that builds each
  sprite knowing (the fade scales all four premultiplied channels, and
  `begin` resets both); `item` is the frame's draw, for a pass the
  caller composes with `renew_rhi::color_attachment(clear)`:

  ```rust
  let color = [renew_rhi::color_attachment(SKY)];
  let items = [renderer.item()];
  let passes = [Pass::new(&color, &items)];
  target.render(&RenderDesc::new(&passes))?;
  ```

The ortho and UV maps run on the CPU at push time — each instance
carries its own four NDC corners, turned and scaled on the CPU in
canvas pixels before the per-axis ortho map, so a non-square canvas
needs no aspect term and no uniform, matrix, or push constant exists
anywhere in the crate. A consumer that stretches its canvas onto a
surface of another aspect ratio stretches a turned sprite with
everything else, and owns that choice.

## Recipes

Seven things consumers ask for, each one field or one choice and each
stated as its arithmetic rather than as a preset:

| effect | how | what it does |
|---|---|---|
| hit flash | `.flash(f)` | toward a silhouette of the sprite's own alpha, so a full flash is white on an opaque texel and stays transparent where the sprite is |
| grey it | `.saturation(0.0)` | toward the sprite's own luminance, keeping its brightness |
| fade it | `.tint([d; 4])` | scales all four premultiplied channels, which is what `d` of its opacity means |
| light | `.tint([r, g, b, 0.0])` | adds and never occludes |
| a layer of light | a second renderer, `with_blend(…, Blend::Additive)` | every sprite in it adds, colour and alpha; overlapping glows brighten instead of covering |
| painted art at any scale | `AtlasDesc::new(…).filter(Filter::Linear)` | blends the four texels around each sample; every region then owes a gutter in its own colour |
| dim the world | one canvas-sized sprite of a solid region, `.tint([0.0, 0.0, 0.0, a])` | darkens everything under a panel in one draw |

The fade multiplies all four channels together because the tint is
premultiplied: scaling only the fourth would brighten the sprite as it
faded. The flash happens before the tint, so a flashing sprite that is
also fading flashes less as it goes — which is what a dying thing
should look like, and is pinned by `a_flash_fades_with_the_sprite`.

## The instance record

Every sprite becomes one 80-byte record: nine attributes, twenty
`f32`s, native-endian, in the order the vertex stage declares them.

| location | attribute | content |
|---|---|---|
| 0 | `Vec2` | corner a — the local top-left, NDC, after pivot, turn and scale |
| 1 | `Vec2` | corner b — the local top-right |
| 2 | `Vec2` | corner c — the local bottom-left |
| 3 | `Vec2` | corner d — the local bottom-right |
| 4 | `Vec2` | UV at corner a — the source's min, or its max on a flipped axis, grown outward by half the smear |
| 5 | `Vec2` | UV at corner d — the other end of the same rectangle, grown the same way |
| 6 | `Vec4` | premultiplied tint |
| 7 | `Vec2` | effect — how much colour survives, then how far toward a silhouette |
| 8 | `Vec2` | smear — the displacement to average over, in UV units |

The vertex stage selects a corner by a nested mix with weights of zero
and one — along the top edge, along the bottom edge, then between the
two — so for an axis-aligned sprite every position is the arithmetic
the two-corner record used to produce, operation for operation, under
either way a driver evaluates a mix.

`Sprite::instance(canvas, atlas)` packs one without a device, as an
opaque `Instance` whose `bytes()` are what `push` writes when no batch
offset or fade is set — `push` applies the batch state first, then
packs. Public so the packer can be timed and pinned; opaque so the
layout stays the pipeline's: the shader's locations, the layout slice
in the device half and the packer describe the same bytes and change
together.

## Testing

Unit tests pin the maps (all four canvas corners, exact) and the packed
bytes against hand-written records; a property test holds the ortho map
monotone, corner-exact, and invertible over random canvases, two more
hold the batch fade to the premultiplied rule (every channel by the
same factor, composing to the product, never brightening) and the
batch offsets to adding, and two more hold a whole `Region` widened
into a `SubRegion` packing the bytes the integer field packed over the
entire `u32` domain and a fractional source reaching the UVs unrounded;
a flip swaps exactly the two UV lanes of its axis and nothing else,
pinned lane by lane. The turn is pinned three
ways: the untransformed sprite packs the rectangle bit for bit on a
fixture whose general path would round; quarter and half turns and the
negative-scale mirror permute integer corners exactly; and properties
hold a turn rigid about its pivot, compose two turns into one, and keep
edge lengths on a 640×360 canvas (the mutant that turns in NDC shears
by the aspect ratio). The crate's sine and cosine are exact at every
quarter turn, within two ulps of double precision over a fixed sweep,
and hashed to one constant asserted on every platform. A computed
image oracle proves placement, region selection, fill-order overwrite,
the batch offset, both mirrors, a quarter and a half turn, the
negative-scale mirror, and a diagonal turn's exact 264-pixel diamond
byte-exactly on every adapter. Six more device oracles pin the effect
lanes: additive light exactly (its fixture is built from fixed points of
the transfer function, so no rounding can move a byte), light stacking
without touching alpha, a full desaturation landing on the texel's own
luminance, a full flash on an opaque texel landing exactly on white,
a faded flash letting the background through in proportion, and a full
flash on a half-transparent texel staying half transparent — the last
pinning that the flash targets the sprite's own alpha rather than white,
which every other oracle is blind to because they all flash opaque
texels. Three more pin the two choices a renderer makes at creation,
each against its own two-texel atlas: two quarter-alpha sprites overlap
to `2α` under an additive renderer and `2α − α²` under the default,
eleven codes apart and each within one of the transfer function; a
linear filter reads `34/64` and `30/64` of white at the two pixels
either side of a checker's texel boundary where nearest reads `255`
and `0` exactly, and the picture `new` draws equals the one an
explicitly nearest, clamped, premultiplied renderer draws byte for
byte; and a repeating atlas shows a checker again past its edge where
the clamped one holds the edge texel, on fixed points. A committed
golden proves the
premultiplied compositing convention on the pinned software-rasterizer
lane, with the same candidate/provenance ritual as the rendering
crate's goldens. Two scheduled facts about the oracles: the computed
image leans on alpha-1 blending degenerating to replacement, and the
first divergence report on any adapter scopes it to the software
rasterizer, no debate; and the planned move to a linear working space
re-decides it entirely — convert to a committed golden or retire. The
allocation gate measures fill-and-render windows it first proves are
drawing. Fuzzing: N/A — no parser; inputs are first-party structs and
trusted first-party bytes.

## The world path

Everything here is new API beside the painter's path; nothing above
changed. All of it is re-exported at the crate root.

### Contract

- **World space is y-down**, the same space `Sprite` already uses: on
  this path a sprite's `x, y, width, height` are world units, `+y` runs
  down the screen and turns are clockwise. A y-up game negates y where
  its simulation meets this crate.
- **Angles come in two units.** `Sprite::rotation` is in turns, as it
  always was (exact quarter turns); everything added on this path
  (`Camera2d::rotation`, `Light2d::cone`, `CameraShake`) is in radians,
  the engine's convention.
- **Premultiplied end to end, as above.** Texture bytes are authored
  sRGB with straight alpha, decoded on sample and premultiplied in the
  shader; tints are premultiplied linear RGBA.
- **Opt-in order.** A `SpriteScene` sorts by sort layer, then the order
  in the layer (a z-index), then the layer's `LayerSort` (push order by
  default, an axis such as `LayerSort::Y` projected from each sprite's
  sort point, or an explicit depth), then push order. The sort is a
  stable radix sort, so ties never reorder.
- **One draw per run.** Consecutive sprites in sorted order that share
  a texture, blend mode, lighting flag and view are one instanced draw.
  Sprites on different layers of one texture array share a draw, so
  art that interleaves in a y-sorted layer belongs in one array: two
  separate textures interleaved draw in as many runs as they alternate.
- **The caller composes the frame.** Each object `prepare`s once a
  frame, then hands out `DrawList`s for passes the caller builds and
  `BufferWrite`s for `Frame::writes`. Colour passes use the
  `Renderer2d`'s format, one sample and no depth target. A lit frame
  runs, in order: `Lighting2d::normal_pass` (with every lit scene's and
  layer's `normal_draws`), `shadow_pass`, `light_pass`, then the colour
  pass.
- **Allocations happen when things are created or change.** A steady
  frame of scenes, tile layers and lights records, prepares and renders
  without allocating, which `tests/world_zero_alloc.rs` measures.
  Growing past the largest frame so far, adding textures, setting cells
  in a new chunk and a chunk's first build allocate.
- **Nothing per frame waits for the device.** Tile chunks build on the
  CPU and reach the device with the next frame; only adding
  a texture, changing a tile atlas and updating a mipmapped texture
  upload synchronously.
- **Removed textures are skipped, never misdrawn.** `TextureId` is
  generational; a draw naming a removed texture is dropped and counted.

### What is here

- `Renderer2d`, `TextureSource`, `TextureId`, `BlendMode`: the shared
  pipelines and the texture table. A texture is one image or a texture
  array, with an optional tangent-space normal map (+Y up), nearest or
  linear, clamped or repeating, with or without mips. Under linear
  filtering or mips the colour of visible texels is spread into the
  fully transparent ones at upload (their alpha stays zero), so edges
  fade in the art's own colour instead of through black. `register_image`
  draws an image you render into (a minimap, a portal) as a sprite.
  Blend modes: alpha (over), additive, multiply, screen, subtract.
- `SpriteScene`, `SpriteDraw`, `LayerSort`, `ViewId`: sorted, batched,
  culled world sprites. `SpriteDraw` names the texture, array layer,
  sort layer, order, depth or sort point, blend mode, lighting and view.
  Extra views (`add_view`) carry other cameras in the same scene:
  parallax layers, screen-space sprites. `begin_at` draws into a
  rectangle of a larger target for split screen. Optional pixel snap
  moves every sprite's corner onto a whole target pixel.
- `Camera2d`: position, zoom, turn and a final pixel offset, with
  world/screen conversions, the visible rectangle and pixel snapping.
  `CameraFollow` (drag margins, half-life smoothing, look-ahead, world
  limits, smooth zoom), `CameraShake` (trauma, seeded noise).
- `fit_screen`, `FitMode`, `ScreenFit`, `subpixel_camera`: stretch,
  contain, integer, cover and expand fitting of a virtual resolution to
  a window, with letterboxing and the sub-pixel camera fraction that
  keeps a pixel-perfect camera moving smoothly.
- `ScreenPass`, `ScreenSource`, `UpscaleFilter`: a pass drawing one
  image over a target rectangle. `upscaler` draws a low-resolution
  target into the window (nearest, sharp bilinear or linear, shifted by
  the sub-pixel fraction); `custom` runs your own fragment stage against
  the interface in `shaders/screen.vert`, which is the hook for screen
  effects.
- `TileLayer`, `TileLayerDesc`, `TileAtlas`, `TileCell`, `GridShape`:
  tile maps in orthogonal, isometric, staggered and hexagonal grids.
  Cells are plain words (tile index plus editor-style flip bits). Each
  chunk's instances are built once on the CPU and kept until the chunk
  is dirty; a `prepare` rebuilds at most its budget of dirty chunks
  (64 unless set), those in view first, and never waits for the device.
  One device-local buffer holds the visible tiles in editor order
  (row by row, left to right). Oversized tiles overlap identically at
  every chunk size and the layer is one draw. A rebuild or a change
  in the visible chunks gathers the stream again. The layer queues
  only the span from the first changed byte to the last. Growth beyond
  capacity replaces the buffer. When the upload queue lacks room, the
  frame streams its instances instead. `instance_upload_bytes()` reports
  the bytes sent by a prepare, zero for an unchanged visible set.
  Animated tiles resolve through a
  per-frame table, so animation rebuilds nothing. Changing the atlas
  rebuilds the chunks it affects, and every tile index is bounded by
  the table on the device. Tiles taller than their cells stand on the
  cell's bottom edge. `set_view_rect` mirrors `begin_at`.
- `Lighting2d`, `Light2d`, `LightKind`, `OccluderCasting`: point, spot
  and directional lights with inner radius, falloff exponent, cone,
  height (for normal maps; a quarter of the radius by default) and
  intensity (negative removes light); ambient light; soft shadows from
  occluder polygons and polylines, with `BackEdges` keeping an
  occluder's own body lit. When more lights want shadows than the map
  has rows, the rows go to the lights covering the most of the view
  with the most light. Occluder edges are binned in a grid, so each
  light tests only the edges near it. The light and normal buffers may
  be smaller than the view.
- `Flipbook`, `FlipFrame`, `FlipbookPlayer`, `Playback`, `Advance`:
  flipbook playback with per-frame durations and offsets, once, loop,
  ping-pong and reverse, speed, seeking, and frame events that survive
  a large time step.
- `NineSlice`, `SliceFill`: nine-slice layout with stretched, tiled or
  fitted edges and centre and scaled margins, as plain sprites. A
  segment under one texel stretches, and no axis lays more than
  `MAX_TILE_COPIES` copies.
- `ParallaxLayer`: the camera a parallax layer is drawn with, and the
  copies of a repeating layer in view.

### How the lighting works

The normal pass draws lit sprites' and tiles' world-space normals into
a normal buffer; a texture without a normal map marks its pixels so the
lights skip the N.L term there. Each shadow-casting light owns one row
of a depth shadow map: four 90 degree, one-texel-tall perspective views
around it, into which every occluder edge near it is rasterised. A
straight edge stays straight under that projection, so the map is exact
up to its angular resolution. The light pass draws one quad per light,
additively, into a light buffer cleared to the ambient colour, and
filters the shadow map across a softness given in texels, so penumbrae
widen with distance as an area light's do; the filter wraps around the
row, which runs once around the light. Lit sprites and tiles then
multiply by the light buffer at their pixel. Directional lights light
the whole view and cast no shadows.

### Frame cost

`tests/frame_cost.rs` (ignored by default; run it in release with
`--ignored --nocapture`) draws 50,000 y-sorted sprites and a 512 x 512
tile layer at 1920 x 1080. Two release runs of 60 frames on an RTX
5070 shared with other work gave these ranges. One two-layer texture
array took one draw and 3.57 to 5.27 ms per frame including the GPU.
Two interleaved textures took 25,089 draws and 8.92 to 10.85 ms.

The tile layer prepared its 16 visible chunks in 0.012 to 0.025 ms.
Building all 256 chunks took 3.6 to 3.9 ms. With every chunk dirty
the first prepare under the default budget rebuilt 64 in 0.18 to
0.35 ms. The full map in view (262,144 tiles) averaged 0.04 to
0.06 ms to prepare and 0.63 to 0.79 ms to render. After the first
frame, instance uploads were zero. Lighting 256 shadowed lights over
1,000 occluder edges took 0.15 to 0.26 ms to prepare.

### What is not there

- Light masks (lights that reach only some sort layers) and light
  cookies. Every lit sprite in a view reads the same light buffer.
- Shadows from directional lights, and shadows cast by sprites without
  an occluder polygon.
- Sprite masks (stencil clipping of sprites by other sprites).
- Batching across textures: a run breaks where the texture changes.
- Tile layers that interleave with y-sorted sprites tile by tile; a
  layer draws as a unit, before or after the sprites around it.
- One `TileLayer` or `Lighting2d` serves one view a frame (their
  per-frame blocks are single); split screen uses one per view.

## Manifest

Machine-readable fields — maturity, dependencies, core status — live in
`Cargo.toml` under `[package.metadata.renew]`, which is authoritative.

## Using renew-render2d 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-render2d = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-render2d --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
