# Shaders

GLSL sources are the truth; the `.spv` files beside them are the exact
bytes the crate embeds with `include_bytes!`. Source and blob change
together.

| Source | Blob | Stage |
|---|---|---|
| `canvas.vert` | `canvas.vert.spv` | vertex: six generated vertices per instance, expanding a padded quad or one triangle |
| `canvas.frag` | `canvas.frag.spv` | fragment: every primitive kind (analytic shapes, glyphs and masks, triangles, stroke cells, exact convex polygons), paint, clip masks |

## What the pair expects

- One per-instance vertex stream of 184 bytes: eleven `vec4` at
  locations 0 to 10 and one `uvec2` at location 11. The attribute list
  in `canvas.vert`, the layout in `src/gpu.rs` and the encoder in
  `src/instance.rs` describe the same bytes.
- Sets 0, 1 and 2: one combined image sampler each (binding 0), the
  three texture slots of a batch. Glyph atlases are read through the
  same slots: coverage and one-channel distance in red, a multi-channel
  distance as the median of red, green and blue.
- Set 3, binding 0: the `Frame` uniform block (std140, 16 384 bytes):
  the viewport and the canvas's origin in the target, 64 gradient ramps
  and 95 clip masks. Bound with a per-draw offset, one page per
  16 384 bytes.
- Set 3, binding 1: a read-only storage buffer of `vec4` triangle
  corners (x, y in physical pixels, strip distance, end distance), read
  by stroke cells (kind 8): a cell's triangles are consecutive from the
  corner its instance names.
- Output: premultiplied linear colour, for `src + dst * (1 - src.a)`,
  the multiply pipeline's `dst * src + dst * (1 - src.a)`, or the screen
  pipeline's `src + dst * (1 - src)`. Additive draws use the first
  pipeline and write zero alpha.

## Compile record

Compiled with `glslc` from the pinned Vulkan SDK 1.4.328.1:

```
> glslc --version
shaderc v2023.8 v2025.3-10-gc7e73e8
spirv-tools v2025.4 v2022.4-970-g19042c89
glslang 11.1.0-1302-gd213562e

Target: SPIR-V 1.0

> glslc -O canvas.vert -o canvas.vert.spv
> glslc -O canvas.frag -o canvas.frag.spv
```

To recompile: install the same SDK version, run the two commands in this
directory, and commit the sources and blobs together.
