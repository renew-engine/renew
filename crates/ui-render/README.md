# renew-ui-render

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/ui-render) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Presentation for the user interface: everything that turns what
`renew-ui` decided into pixels.

Machine-readable facts — maturity, dependencies, core status — live in
this crate's manifest metadata (`Cargo.toml`, `[package.metadata.renew]`).

## Drawing a kit interface

`renew_ui::kit::Interface::draw` produces a `DrawList`: plates, images,
text runs, clips and transforms in paint order, in physical pixels.
This crate draws that list three ways.

- **`CanvasPainter`** — the real path. Replays the list onto a
  `renew-canvas` frame: shadowed, bordered rounded plates with solid or
  gradient paint, textured, nine-sliced and partially filled images
  (flat tinted shapes, pies and rings need no texture), text through
  the font library with outline effects for halos and bold, clips and
  transforms on the canvas state stack. The canvas batches it; the
  showcase's 417-command inventory screen is one draw call. A callback
  receives every custom-draw slot, so a game can draw a minimap inside
  the frame the interface laid out and clipped.
- **`SoftwareSurface`** — a CPU reference rasteriser with no device:
  the same list into a linear-light buffer, shapes anti-aliased from
  signed distances, premultiplied blending, sRGB bytes out. For
  headless pictures, tools and tests, and as the picture the GPU path
  is compared with.
- **`emit_draw_list`** — the sprite fallback for targets that have only
  the 2D sprite renderer. Square corners, banded gradients, the baked
  face, rectangle clips; its module documentation lists exactly what is
  dropped.

`Fonts` holds parsed `renew-font` faces by `FontId` and implements
`renew_ui::kit::TextMetrics`, so layout measures with the same faces
the painter draws with. Its answers are single IEEE multiplies and
divides rounded once to fixed-point, so the same font file is expected
to give the same line breaks on every target; that has been compared
between runs on one machine, not yet between machines. A digest that
must agree across machines today measures with `BakedMetrics`. A `FontId`
with no face measures and draws as the baked 13-pixel ASCII face, at
any size.

```rust
let mut fonts = Fonts::new();
fonts.load(font_file_bytes)?;                    // FontId(0)
ui.update(dt, &fonts);
ui.draw(&fonts, &mut list);

canvas.begin_frame(size, scale);
painter.paint(&list, &mut canvas, &fonts, &mut |tag, rect, canvas| { /* custom draws */ });
```

`examples/ui_showcase.rs` builds a settings screen, an inventory with a
virtual grid, a codex page (a scroll view of wrapped paragraphs), a HUD
and a modal dialog, and writes each as PNGs through the reference
rasteriser and the canvas.

### Contract

- The draw list is in physical pixels. `CanvasPainter::paint` draws
  inside a frame the caller began, at any canvas scale, and leaves the
  canvas state as it found it.
- Colours in the list are sRGB with straight alpha; every path decodes
  to linear light before blending.
- Text commands give the top of the line box; the baseline is the
  face's ascent below it.
- Every path is total over the list: rectangles, radii, scales and
  text ranges of any value — negative, zero, enormous, out of range —
  draw nothing or a clamped shape, in work bounded by the list and the
  target. `SoftwareSurface::new` clamps each side to
  `SoftwareSurface::MAX_SIDE` (8192); an image whose byte count does
  not match its size is not registered; bytes that are not a font are
  an error from `Fonts::load`.
- The sprite fallback draws quads that cannot lean or turn: a transform
  that rotates or shears is ignored whole, so slanted text is drawn
  upright exactly where layout put it.

### What is not there

Bold and italic faces chosen from a family (bold is an outline of the
same face); textures in the sprite fallback; a retained snapshot blend
for kit interfaces (the kit animates in its own update; the snapshot
pair below is for the compact tree).

## Drawing the compact tree

The rest of this document is the presenter for `renew_ui::Ui`: retained
snapshots blended at display rate, clipped on the CPU, emitted as
sprites through the 2D renderer. That tree solves at the fixed
timestep; frames arrive faster; the presenter is the seam between the
two.

## The snapshot pair

`UiPresenter::advance` captures the solved tree once per simulation
tick; every frame until the next capture blends the two most recent by
the ratified interpolation factor. The blend is keyed by
(slot, generation), so a node is only ever blended with *itself*: a
recycled slot's new tenant never inherits the old tenant's motion.
Nodes with one known tick draw unlerped at it — a newborn at the
current tick, a dying node once more at the previous, underneath the
living — so nothing vanishes mid-blend; what can change abruptly is
stacking, never existence.

## Frames as data

`UiPresenter::frame` answers one frame as an iterator of quads —
position, size, source rectangle, premultiplied tint — with clipping
applied and invisible quads dropped. Quads are in the solver's pixel
space, so the sprite renderer's canvas must match the viewport the
tree solves at, and one frame can hold up to `max_quads` of them —
twice the node limit, because a bulk replace draws every dying node
once more under every newborn. Every decision the presenter makes is
observable there without a device, which is where the unit and
property tests hold it; `emit` is a thin adapter pushing each quad as
a sprite. Clipping is rectangle intersection against the ancestor
chain, computed at capture and blended with the rest, and the quad's
source rectangle is cut by the same linear map, so every surviving
pixel samples the texel it would have sampled uncut. The one sampled
atlas region is still a uniform white texel, so no committed picture
The cut itself is `render2d::cut_to` rather than a second copy of it:
this crate carried the derivation for a while, and the proof belongs
with the arithmetic in the crate that owns sprites. What stays here is
what belongs to a node rather than to a quad — a tint that draws
nothing is dropped before any geometry runs.

moves yet.

## Text

The atlas carries a baked typeface: Arimo Regular (the Apache-2.0
croscore release) rasterized offline at one fixed size into a glyph
strip below the tile row — the runtime ships bitmaps and integers,
never a font file or a rasterizer. The recipe, the face's pinned
identity, and the licence notices live in `bake/`. `emit_text` draws
a line of glyph sprites advancing by the same integer table the
simulation measures with, so a label is exactly as wide as the tree
believed; bitmaps sit a fixed bearing to the pen's left, so ink may
reach that margin past either end of the measured box — bearings and
antialiasing live there, as type does. Characters outside the baked
range draw and measure as the question mark.

## Atlas and evidence

The atlas is generated — a white fill tile and a chrome border tile
reserved for later — and tested against its own regions. A computed
image oracle draws a solved tree offscreen and compares byte-exactly
against pixels the test derives from the solver's own answers,
inheriting the 2D renderer's exactness argument and its recorded
sunset (the move to a linear working space re-decides the test). After
construction the presenter allocates nothing: capture and frame churn
run inside a counting-allocator window on every push.

## Using renew-ui-render 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-ui-render = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-ui-render --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
