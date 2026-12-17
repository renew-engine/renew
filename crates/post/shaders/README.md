# Shaders

GLSL 450, compiled offline with the pinned `glslc`; each `.spv` is
committed beside its source and embedded with `include_bytes!`
(`src/shaders.rs`). Run from this directory:

```sh
"$GLSLC" -O fullscreen.vert -o fullscreen.vert.spv
for f in *.frag; do "$GLSLC" -O -DPOST_SINGLE_SET "$f" -o "$f.spv"; done
```

`POST_SINGLE_SET` selects the binding layout the stack uses: one
descriptor set per pass, the parameter block at binding 0 and the
pass's images at bindings 1 and up. Without the define each image gets
a set of its own and the block follows the last (`GLOBALS_SET`).

| Blob | Images sampled (slot order) | Writes |
|---|---|---|
| `fullscreen.vert` | — | one triangle over the target; forwards the pass's two push vectors |
| `uber.frag` | scene, bloom, LUT slices, exposure | display-referred colour: radial blur, chromatic aberration, exposure, bloom, vignette, grading, tone map, LUT, speed lines; the finish when last |
| `fxaa.frag` | display colour with luma in alpha | anti-aliased colour |
| `sharpen.frag` | display colour | contrast-adaptive sharpening |
| `stylise.frag` | display colour | pixelation (block mean), grain, ordered dither, levels, palette, halftone, scanlines |
| `bloom_prefilter.frag` | scene, exposure | thresholded half-size scene (bloom's threshold or the streaks') |
| `bloom_down.frag` | level above | next pyramid level |
| `bloom_up.frag` | coarser level, this level, dirt mask | blended level (the coarsest by its faded share); last step applies tint and dirt |
| `luma.frag` | scene | 64x64 log luminance |
| `luma_reduce.frag` | 64x64 luminance | 8x8 log luminance |
| `exposure.frag` | 8x8 luminance, last frame's exposure | 1x1 adapted exposure in stops (32-bit float) |
| `ao.frag` | depth, normals | half-size linear occlusion estimate (intensity applied), view distance beside it |
| `ao_blur.frag` | occlusion and distance | one direction of the depth-aware blur |
| `outline.frag` | scene, depth, normals | scene with ink lines |
| `scene.frag` | scene, depth, occlusion | scene with occlusion (power curve and distance fade applied here, after the blur) and fog |
| `dof_prefilter.frag` | scene, depth | half-size scene, blur radius in alpha |
| `dof_blur.frag` | prefiltered | disc blur, foreground cover in alpha |
| `dof_post.frag` | blurred | tent-filtered blur |
| `dof_composite.frag` | scene, depth, blurred | scene with depth of field |
| `motion_blur.frag` | scene, depth | scene blurred along camera motion |
| `streak.frag` | bright pass or previous streak pass, bloom | one pass of the directional streak blur; the last lays it over the bloom |

Includes, not compiled on their own: `globals.glsl` (the parameter
block and shared helpers — the scene-light sanitiser every first read
of the bound scene goes through, the view ray — `src/globals.rs` writes
the block and a unit test holds the two field lists to being equal),
`finish.glsl` (the end of the chain: film grain, colour-vision filter,
flash, fade, dither, output transform), `fog.glsl`, `dof.glsl`.

The gallery test's scene shaders are in `../tests/shaders/`:

```sh
"$GLSLC" -O scene.vert -o scene.vert.spv
"$GLSLC" -O scene.frag -o scene.frag.spv
```
