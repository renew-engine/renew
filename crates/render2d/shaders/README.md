# Shaders

GLSL sources are the truth; the `.spv` files beside them are the exact
bytes the crate embeds and the golden tests attest. Source and blob
change together in one commit — one without the other is a review
reject. Same ritual as the rendering crate's `shaders/` directory.

## Compile record (provenance)

Compiled 2026-09-05 with `glslc` from the pinned Vulkan SDK 1.4.328.1,
version output observed at compile time:

```
> C:\VulkanSDK\1.4.328.1\Bin\glslc.exe --version
shaderc v2023.8 v2025.3-10-gc7e73e8
spirv-tools v2025.4 v2022.4-970-g19042c89
glslang 11.1.0-1302-gd213562e

Target: SPIR-V 1.0

> glslc -O sprite.vert -o sprite.vert.spv
> glslc -O sprite.frag -o sprite.frag.spv
```

`sprite.vert.spv` (2092 bytes) and `sprite.frag.spv` (6404 bytes) were
both compiled that day from the sources beside them. Both grew: the
vertex stage gained the ninth instance attribute and the three flat
varyings that carry the smear and the source's own bounds, and the
fragment stage gained the eight-tap branch, which is most of the
fragment blob's new size — the tap is inlined eight times, each copy
carrying its own bounds test.

The eight taps are averaged by a **tree**, and the blob is where that is
checked: `spirv-dis sprite.frag.spv` shows seven `OpFAdd %v4float` whose
operands nest as `((t0+t1)+(t2+t3)) + ((t4+t5)+(t6+t7))`, never a
running sum. The optimiser is not permitted to reassociate float adds,
and on this compiler it does not.

To recompile: install the same SDK version, run the same commands, and
update this record with the observed `--version` output in the same
commit as the new bytes.

## The world path's blobs

Compiled 2026-12-17 with the same pinned `glslc` (version output as
above), each from the source beside it; `tile.vert`, `light.frag`,
`world.frag` (and so `tile.frag`) and `normal.frag` were recompiled the
same day after their last edits:

```
> glslc -O world.vert -o world.vert.spv
> glslc -O world.frag -o world.frag.spv
> glslc -O -DLIGHT_SET=2 world.frag -o tile.frag.spv
> glslc -O normal.frag -o normal.frag.spv
> glslc -O tile.vert -o tile.vert.spv
> glslc -O light.vert -o light.vert.spv
> glslc -O light.frag -o light.frag.spv
> glslc -O shadow.vert -o shadow.vert.spv
> glslc -O screen.vert -o screen.vert.spv
> glslc -O screen.frag -o screen.frag.spv
```

`tile.frag.spv` has no source of its own: it is `world.frag` with the
light buffer moved from set 1 to set 2, because a tile pipeline's set 1
holds the tile tables. Recompile both whenever `world.frag` changes.

| blob | what it is |
|---|---|
| `world.vert` | world-space sprite records (88 bytes) through the view's affine map; optional pixel snap; the texture's tangent frame for the normal pass |
| `world.frag` | the sprite colour stage of `sprite.frag` from a texture-array layer, with mip selection by gradient, times the light buffer for lit sprites |
| `normal.frag` | the normal pass: world-space normals from a tangent-space (+Y up) normal map, premultiplied by coverage |
| `tile.vert` | 12-byte tile instances (absolute cell, cell word) placed by the layer's grid, textured from the tile table through the animation table, every index bounded by the table's length |
| `light.vert`, `light.frag` | one quad per light into the light buffer: falloff, cone, N.L, filtered shadow-map lookup wrapping around the row; directional lights cover the buffer |
| `shadow.vert` | occluder edges into one quadrant of one light's shadow-map row (depth only, no fragment stage) |
| `screen.vert`, `screen.frag` | a quad over a target rectangle sampling one image: the upscaler (nearest or sharp bilinear); `screen.vert`'s push block is the interface custom screen effects compile against |
