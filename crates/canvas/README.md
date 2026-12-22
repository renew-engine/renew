# renew-canvas

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/canvas) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The engine's 2D vector drawing layer: what interfaces, HUDs, tool and
debug overlays and world-anchored labels are drawn with. Shapes, paint,
images, text and clipping are recorded in painter's order and reach the
GPU as a handful of instanced draws.

**At a glance**

- Anti-aliased shapes, filled and stroked, with dashes, gradients and shadows
- Images, nine-slice and tiling; text through `renew-font`, including distance fields
- Clipping, transforms, opacity and blend modes
- Batched into few draw calls; a steady frame allocates nothing

## Two halves

- **`Canvas`** records one frame of draw commands. It touches no GPU
  type: it can be built, measured and tested without a device.
- **`CanvasRenderer`** owns the pipelines, per-frame buffers, image
  table and glyph-atlas textures, and turns a recorded canvas into
  `renew_rhi` draws for a pass the caller composes — over a scene, or
  into a render target of its own.

```rust
canvas.begin_frame(Vec2::new(1280.0, 720.0), 1.5); // logical size, display scale
canvas.drop_shadow(panel, 12.0, &Shadow::new(Vec2::new(0.0, 6.0), 24.0, shade));
canvas.fill_rounded_rect(panel, 12.0, LinearGradient::vertical(panel, top, bottom));
canvas.text(&fonts, face, 16.0, "Inventory", Vec2::new(60.0, 52.0), Color::WHITE);

renderer.prepare(&device, &mut canvas)?;
draws.clear();
renderer.draws(&canvas, &mut draws);
let writes = renderer.writes(&canvas);
target.render_frame(&Frame {
    writes: &writes,
    passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, clear)]).draws(&draws)],
})?;
```

## What exists

- **Shapes**, filled and stroked: rectangle, rounded rectangle with
  per-corner radii, circle, ellipse, capsule, line, polyline, arc, pie,
  ring segment, triangle, polygon, and paths of lines, quadratic and cubic
  Béziers and arcs, filled under the non-zero or even-odd rule — holes,
  overlaps and self-crossing contours included. Strokes have a
  width, caps (butt, round, square), joins (miter with a limit, round,
  bevel), alignment (centre, inside, outside) and dash patterns.
- **Paint**: solid colour; linear, radial and sweep gradients of up to
  eight stops with pad, repeat or reflect; gaussian drop shadows and
  inner shadows of rounded rectangles, with offset, blur and spread.
- **Images**: tint, source region, rotation, flips, rounded corners,
  alpha-mask drawing, nine-slice (stretched or tiled), tiling, and
  horizontal, vertical and radial fill amounts.
- **Text** through `renew-font`: coverage glyphs rasterised at the
  physical size with sub-pixel positions; multi-channel distance-field
  glyphs for rotated, very large or decorated text, with outline, shadow
  and glow, sharp-cornered at any size.
  Glyphs can be filled with any paint (a gradient across a title).
- **State**: save/restore of transform, clip, opacity, blend mode and
  wobble. Clips are rectangles that intersect, and rounded rectangles
  evaluated as shader masks (nested, any transform). Blend modes are
  alpha, premultiplied, additive, multiply and screen.
- **Pixel snapping** (opt-in state): rectangle edges, their strokes,
  straight rules and unrotated images land on whole physical pixels, so
  one-pixel chrome stays crisp at fractional display scales.
- **Viewports**: a canvas can cover part of a target (split-screen
  views, tool panels), and a canvas rendered into a target of its own
  can be drawn back as an image — a layer faded or transformed as one
  piece.
- **Hand-drawn edges**: a wobble that displaces the outline of analytic
  shapes by smooth noise.
- **Meshes** of vertex-coloured, optionally textured triangles, and
  `project_point` for placing labels and bars at 3D world positions.
- **Conveniences**: text laid out inside a rectangle, arrows, single
  Bézier links, fill-and-border in one call.
- **Stats** per frame: primitives, draw calls, vertices, tessellated
  triangles, culled draws, gradients, clip masks, path masks rasterised,
  and what was dropped or approximated (fills drawn at reduced
  resolution or left out because the mask atlas was full, strokes too
  dense to composite once, glyphs neither atlas could hold, clamped text
  effects, clips nested past the shader's depth).

## How it draws

Every primitive is one instance of one shader pair. Analytic shapes are
evaluated as signed distance fields in the fragment stage; shadows as an
integrated gaussian. Strokes are triangles whose corners carry the
distance from the stroke's centre line, which the fragment stage turns
into exact coverage even below a pixel. A stroke's triangles are sorted
into small square cells of the screen (split while a cell holds many),
and each cell is one quad whose fragment stage finds the cell's
triangles over the pixel and keeps the strongest coverage: every pixel
is written once per stroke, so a translucent stroke (or one under
`push_opacity`, or additive) blends once however it overlaps itself, at
the cost of an opaque one, and a triangle is 48 bytes in a storage
buffer rather than an instance. A cell of 8 x 8 pixels holding more than
2 048 triangles is too dense for that: such a stroke is drawn as plain
triangles and counted (`CanvasStats::dense_strokes`). A dashed straight
line with butt ends, and a dashed square-cornered rectangle outline, are
each one analytic instance cut into dashes in the fragment stage.
A thick convex polygon with no corner sharper than about sixty degrees
is a fan with a one-pixel ramp straddling its outline; a triangle, or a
convex quadrilateral the fan cannot take (sharp or thin), is one
instance whose fragment stage clips each pixel's square by its edges and
takes the exact area. Every other fill — concave, holed, self-crossing,
or thin or sharp-cornered with more than four corners — is rasterised
on the CPU to exact area coverage by a
scanline sweep that resolves the winding rule exactly (no tolerance for
level edges, aligned holes or crossings; edges are clipped to the
region in double precision, so a vertex millions of pixels away keeps
its slope), kept in a coverage-mask atlas, and drawn as one textured
instance per atlas tile. A mask is found again by its geometry, rule,
linear transform and sub-pixel phase in quarter pixels, so a fill that
stands still or moves by whole pixels is rasterised once, one that moves
smoothly at most sixteen times, drawn within an eighth of a pixel of
where it is. A mask keeps up to 128 pixels of its shape beyond the
canvas's edges, so a shape hanging over an edge keeps its mask while it
moves within that margin. The atlas holds at most four pages of
2048 x 8192 coverage texels (16 MB each, plus their copy on the CPU):
pages are added as needed, a page none of whose masks has been drawn in
the current frame is emptied when room is needed, and masks nobody drew
are dropped and the rest repacked between frames. A fill the atlas has
no room for at full resolution in its frame is drawn from a mask at a
half, a quarter or an eighth of the resolution (softer edges, good for
that frame only) and counted (`CanvasStats::degraded_fills`); only one
that fits at none of these is left out (`dropped_fills`). Coverage is
resolved over exactly one physical pixel under any transform.

A batch ends only when a fourth distinct texture is needed, when the
blend mode switches to or from multiply or screen, or when a uniform
page (64 gradient ramps, 95 clip masks) fills up. Solid shapes,
gradients, clips, additive draws, glyphs from both atlases and one
image share a batch. Clip rectangles are applied per fragment, so they
never split a batch; each batch is also scissored to the union of its
draws' clip rectangles.

## Contract

- **Units**: logical pixels, origin top-left, +X right, +Y down. The
  display scale given to `begin_frame` maps them to physical pixels.
  Angles are radians, zero along +X, positive clockwise on screen.
- **Colours** are linear with straight alpha. Image bytes are authored
  sRGB with straight alpha unless the source says otherwise.
- **Painter's order holds**; batching never reorders.
- **A steady frame allocates nothing** in this crate: the recorder's
  buffers, the tessellator's working storage, the per-frame GPU buffers
  and the atlas textures are kept and only grow.
- **The renderer's target format is fixed at creation**, and a renderer
  serves one canvas per frame on one target (its per-frame buffers
  belong to it; `retarget` moves it when the target is replaced). The
  pass it draws in has that colour format, one sample and no depth
  target. Canvases may take turns on a renderer from frame to frame.
- **A steady frame is measured**, not assumed: `tests/steady_state.rs`
  counts allocations across recording, preparing and rendering.
- No clock, no files, no threads.

## What is not there

- Group opacity and layers. Opacity applies to each draw: where two
  draws under `push_opacity(0.5)` overlap, the lower one shows through.
  To fade a group as one piece, render it with a second renderer into a
  target of its own and draw that back with `register_image`.
- Clipping to an arbitrary path; clips are rectangles and rounded
  rectangles.
- Blur of arbitrary content (backdrop blur, blurred layers); only
  rounded-rectangle shadows are blurred, analytically.
- Images or patterns as the paint of a shape or stroke.
- Text on a path, colour glyphs, right-to-left and complex scripts
  (bounded by `renew-font`).
- Strokes aligned inside or outside a path (analytic shapes only), and
  multisampled targets.
- An analytic path for sharp or thin convex polygons of five corners or
  more: they are filled through a cached mask, like a path.
Approximations, stated: stroke widths, shadow blurs and radial gradients
under a non-uniform scale or skew use the transform's mean scale; an
ellipse's distance is first-order (exact on the outline, and for a
circle; eccentric ellipse strokes are stroked as paths); a dash pattern
restarts on each sub-path; outline, shadow and glow on text reach no
further than the distance field stores (an eighth of the font size;
`Canvas::text_effect_reach` says how far, and clamped draws are counted),
and their corners are round; a moving masked fill is drawn at the
nearest quarter pixel. A path fill whose rotation or scale changes every
frame is rasterised every frame: its cost is proportional to the pixel
rows it covers times the edges crossing them (a few milliseconds for
interface art, tens for thousands of crossing contours).

Shader sources and their compile record are in
[shaders/](https://github.com/renew-engine/renew/blob/v0.3.0/crates/canvas/shaders/README.md). The `[package.metadata.renew]` table in
[Cargo.toml](https://github.com/renew-engine/renew/blob/v0.3.0/crates/canvas/Cargo.toml) is authoritative for maturity and dependencies.

## Using renew-canvas 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-canvas = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-canvas --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
