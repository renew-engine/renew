# Shaders

GLSL 450, compiled offline with the pinned `glslc`; each `.spv` is committed
beside its source and embedded with `include_bytes!` in `src/renderer.rs`.
`compile.sh` rebuilds all of them:

```sh
cd crates/render/shaders && GLSLC=/path/to/glslc sh compile.sh
```

| Blob | Command |
|---|---|
| `mesh_static.vert.spv` | `glslc -O mesh.vert` |
| `mesh_skinned.vert.spv` | `glslc -O -DSKINNED mesh.vert` |
| `outline_static.vert.spv` | `glslc -O -DOUTLINE mesh.vert` |
| `outline_skinned.vert.spv` | `glslc -O -DOUTLINE -DSKINNED mesh.vert` |
| `depth_static.vert.spv` | `glslc -O -DDEPTH_ONLY mesh.vert` |
| `depth_skinned.vert.spv` | `glslc -O -DDEPTH_ONLY -DSKINNED mesh.vert` |
| `lit.frag.spv` | `glslc -O lit.frag` |
| `depth.frag.spv` | `glslc -O depth.frag` |
| `prepass.frag.spv` | `glslc -O -DNORMALS depth.frag` |
| `outline.frag.spv` | `glslc -O outline.frag` |
| `fullscreen.vert.spv` | `glslc -O fullscreen.vert` |
| `sky.frag.spv` | `glslc -O sky.frag` |
| `resolve.frag.spv` | `glslc -O resolve.frag` |
| `clear.frag.spv` | `glslc -O clear.frag` |
| `debug_line.vert.spv`, `debug_line.frag.spv` | `glslc -O debug_line.vert`, `glslc -O debug_line.frag` |
| `billboard.vert.spv`, `billboard.frag.spv` | `glslc -O billboard.vert`, `glslc -O billboard.frag` |
| `billboard_scene.vert.spv`, `billboard_scene.frag.spv` | `glslc -O billboard_scene.vert`, `glslc -O billboard_scene.frag` |

`common.glsl` and `lighting.glsl` are included by the others and are not
compiled on their own.

## Bindings

- Set 0, the scene (both stages, read-only storage): 0 passes, 1 instances,
  2 joint matrices, 3 materials, 4 draw indices (which instance record each
  drawn instance of a pass uses, so the records are written once).
- Set 1, a material's textures: 0 base colour, 1 metallic-roughness,
  2 normal, 3 occlusion, 4 emissive.
- Set 2, lighting (fragment stage): storage 0 globals, 1 lights, 2 cluster
  cells, 3 cluster light indices, 4 local shadow views; 5 sun shadow atlas
  and 6 local shadow atlas (comparison samplers); 7 sky cube; 8 sky
  panorama.
- Mesh, sky, outline and depth-tested billboard pipelines take sixteen bytes
  of push constants: the index of the pass record and a word of draw flags.
  Depth-tested billboards bind the scene at set 0, their texture at set 1
  and lighting at set 2 (for fog). Lines and overlay billboards take 128 bytes (view
  projection, viewport size, screen axes, parameters); the resolve takes 32.

The record layouts in `common.glsl` and `lighting.glsl` are written by
`src/compose.rs` and `src/material.rs`; change them together.
