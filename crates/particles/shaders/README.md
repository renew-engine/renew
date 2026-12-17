# Shaders

GLSL 450 sources are the truth; the `.spv` files beside them are the
exact bytes the crate embeds with `include_bytes!`. Source and blob
change together.

`fx_view.glsl` is not a stage: it is the per-view uniform block every
stage includes, with `VIEW_SET` naming its descriptor set.

Compiled with `glslc` from the pinned Vulkan SDK 1.4.328.1
(shaderc v2023.8, glslang 11.1.0), from this directory:

```
glslc -O fx_billboard.vert -o fx_billboard.vert.spv
glslc -O fx.frag -o fx_billboard.frag.spv
glslc -O fx_ribbon.vert -o fx_ribbon.vert.spv
glslc -O -DRIBBON fx.frag -o fx_ribbon.frag.spv
glslc -O fx_mesh.vert -o fx_mesh.vert.spv
glslc -O fx_mesh.frag -o fx_mesh.frag.spv
```

| Blob | Draws | Instance record |
|---|---|---|
| `fx_billboard.*` | particle quads: camera-facing, stretched, upright, fixed-facing; flipbooks | 96 bytes, six `vec4` |
| `fx_ribbon.*` | ribbon and trail segments | 128 bytes, eight `vec4` |
| `fx_mesh.*` | instanced mesh particles | 80 bytes, five `vec4` (after the shared mesh vertex record) |

`fx.frag` is compiled twice: plain for quads, with `RIBBON` defined for
ribbons (tiled mapping and the bright core). The record layouts are
documented where they are written, in `src/pack.rs`.
