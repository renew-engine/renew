# renew-render

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/render) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The scene renderer: a forward+ HDR renderer that turns a described frame
(cameras, lights, an environment, and draws naming meshes and materials)
into the passes of a picture.

**At a glance**

- Forward+ HDR renderer over the engine's Vulkan interface
- Metallic-roughness PBR and a cel (toon) model with outlines
- A sun with cascaded shadow maps, plus point and spot lights, shadowed or not
- Sky, fog, GPU skinning, instancing, billboards and debug drawing
- A post-processing chain from `renew-post`, and an extension point for custom passes

The caller keeps two things. A `Renderer` owns everything on the GPU behind
generational handles. A `Frame` is plain data refilled every frame; its
buffers are reused, so a steady scene allocates nothing.

```rust
let mut renderer = Renderer::new(&device, &RendererDesc {
    output_format: target.surface_format(),
    ..RendererDesc::default()
})?;
let mesh = renderer.create_mesh(&mesh_data)?;
let material = renderer.create_material(&Material::pbr([0.8, 0.1, 0.1, 1.0], 0.0, 0.4))?;

frame.clear();
frame.views.push(View::new(view_matrix, projection_matrix));
frame.sun = Some(DirectionalLight { shadows: Some(SunShadows::default()), ..Default::default() });
frame.draw(mesh, material, Mat4::IDENTITY);
renderer.render_offscreen(&mut target, &frame, &mut [])?;
```

`examples/showcase.rs` is a complete program that renders every feature
below to a PNG.

## What exists

**Resources.** Meshes from `renew_mesh::MeshData` (static or skinned by
whether the data carries joints; submeshes kept; missing normals, tangents,
coordinates and colours filled in; a position-welded normal stream for
outlines, built unless the mesh options turn it off). Textures from raw bytes — sRGB or linear 8-bit,
half and single float, with generated or provided mips — and cube
textures. Samplers. Materials. Render targets a view can draw into and a
material can sample. Built-in white, black and flat-normal textures, a
default sampler and a default material.

**Materials.** Metallic-roughness PBR: base colour, metallic, roughness,
normal, occlusion and emissive maps; GGX distribution with the
height-correlated visibility term, Schlick Fresnel, diffuse weighted by
what Fresnel leaves, and multiple-scattering energy compensation; ambient
specular from the sky. A cel model: up to four bands with thresholds,
levels and edge softness, wrap, a shadow tint and level, a rim light, a
stepped highlight, and vertex-colour shadow painting. Unlit. Per material:
opaque, masked, dithered (a screen-door fade that needs no sorting),
blended, additive or premultiplied alpha; double-sided; flat (faceted)
shading; a UV transform; vertex-colour modulation; depth bias; a wind
sway weighted uniformly, by vertex alpha or by height; whether it casts
or receives shadows and takes fog. Per draw: a
colour tint.

**Lights.** A sun with one to four cascaded shadow maps: sphere-bounded
cascades that keep their size as the camera turns and move in whole texels
as it translates, a sixteen-tap rotated disc filter over hardware
comparison, constant, slope-scaled and normal-offset bias in texel units,
blending between cascades, a distance fade, and a configurable shadow tint
and strength. Point and spot lights with inverse-square falloff windowed
to a range and a smooth cone; hundreds are affordable because a 16×9×24
cluster grid is rebuilt on the CPU for every view and each fragment shades
only its cell's lights. The nearest few shadow-casting spot and point
lights (six faces each) get tiles in a shared atlas. Ambient light as a
constant, a hemisphere, three colours, or nine spherical-harmonic
coefficients — which `Ambient::from_panorama` and `Ambient::from_cube`
project from a sky image, so the sky that is seen is the sky that lights.

**Environment.** A sky drawn behind the opaque scene: one colour, a
zenith–horizon–ground gradient with a sun disc and glow, a cube texture or
a latitude-longitude panorama. Fog evaluated while shading: linear,
exponential or exponential-squared with start, end, density and a maximum
opacity; exponential height fog; a sun-scatter tint; optionally over the
sky.

**Geometry.** GPU skinning from a per-draw joint palette. Automatic
instancing of draws that share a mesh, submesh and material. Culling
against each view and each shadow volume. Opaque draws sorted by state
then front to back; transparent ones back to front with a per-draw bias.
Inverted-hull outlines per material: width in metres clamped to a pixel
range, a fixed colour or the surface's own colour darkened, optionally
along smoothed normals and scaled by vertex alpha. An optional depth and
world-normal prepass. Layer masks on draws, lights, billboards and views.
Several views per target with viewports, and views into render targets.

**Immediate drawing.** Lines with a width in pixels and antialiased edges;
wire boxes, spheres, capsules, cones and view volumes; arrows, axes,
grids, circles and crosses — depth tested in the scene or overlaid after
tone mapping. World-space billboards, free or locked to an axis. Per-view
diagnostic pictures: base colour, normals, roughness, metalness, lighting
alone, lights per cluster, and which shadow cascade covers what.

**Extension point.** A `RenderExtension` pushes its own `renew_rhi::Draw`s
into the opaque, transparent or overlay phase of each view, and lists the
per-frame buffers they read. Transparent draws can be ordered against the
scene's own; that phase's pass attaches the scene depth read-only and the
image is handed to extensions, so a particle can fade where it meets a
wall. A whole draw list built elsewhere — a 2D canvas, a HUD — can
be handed over as one more pass on the output (`OverlayPass`).

**Output.** Views that render to the output target go through
`renew-post` when the frame carries post settings, and through a built-in
exposure and tone-curve pass otherwise. `FrameStats` reports views,
passes, draws, instances, triangles, culled draws, lights and shadow
work, the bytes uploaded, and everything that was left out or repaired.

## Contract

- Right-handed, +Y up, metres, radians. A view is a world-to-view matrix
  and a view-to-clip matrix with reversed depth and clip Y down. Nothing
  assumes which way view space faces: the eye, the screen axes and the
  near and far distances are recovered from the matrices.
- Colours are linear. A light's `direction` is the way the light travels.
  A white diffuse surface facing a light of colour one and strength one
  shows one; a point or spot light's intensity is that strength at one
  metre.
- A stale handle is refused by the call that takes it, or the draw that
  names it is skipped and counted in `FrameStats::draws_invalid`.
- **No frame description stops a frame.** A draw, light, view, billboard
  or debug line whose placement is not finite is left out and counted
  (`draws_invalid`, `lights_invalid`, `views_invalid`,
  `overlays_invalid`); every other number that is not finite or lies
  outside its range — in lights, the sun, the environment, views, draw
  colours and materials — is replaced by the nearest bound, or by its
  default when it is not a number, and counted in `values_sanitized`.
  No pixel of the scene target is ever not a number. A warning is logged
  when one of those counts changes.
- Winding follows the transform and the view: an instance with a
  mirroring transform (negative determinant) and a view whose matrices
  mirror the world (a reflection camera) both show the outside of their
  meshes, lit from the right side, with their outlines outside.
- A skinned draw whose palette is shorter than its mesh needs, or reaches
  past the frame's joints, is drawn in the bind pose and counted in
  `draws_unposed`.
- A skinned draw is culled with the union of its mesh's bind-pose box
  carried by every joint of its palette, which always encloses the pose;
  `Draw::bounds` overrides it.
- At most 1024 views are rendered per frame.
- Render-target views are rendered before output views; within a target,
  by `View::order`, then by position in the list. A render target keeps
  the alpha its views were cleared with (straight alpha), so it can be
  composited; the output target is opaque.
- After warm-up a frame performs no heap allocation in this crate; the
  frame test measures it. An instance record is uploaded once per draw
  however many passes draw it, and a material record only when it
  changes: a changed record travels with each frame (256 bytes) until it
  has stayed unchanged for a few frames, and is then folded into the
  persistent table. In a window the fold waits until 256 records have
  settled, because writing the table waits for the frames in flight; a
  material animated every frame is never written into it. Offscreen
  frames fold at once, since the device is idle between them.
- A window frame the swapchain drops after it was composed leaves no
  trace: first-use clears stay owed, the post chain forgets its history,
  and extensions are told (`RenderExtension::frame_dropped`). A frame
  that was submitted and only found stale at present counts as drawn.
- Picking-style work (the screen axes, the sky's per-pixel directions,
  shadow-cascade slices) is done relative to the camera with the
  projection kept apart from the camera's turn, so it does not lose
  precision kilometres from the origin. Model matrices are still absolute
  `f32`, so geometry itself does.
- The crate reads no clock and no file, and spawns no thread.

## What is not there

- No image-based lighting from a prefiltered environment: rough
  reflections of a texture sky use its mip chain, which is an
  approximation of the correct convolution.
- No screen-space reflections, no baked lightmaps (the second coordinate
  set is carried but unused), no light probes beyond the single ambient
  term, no decals beyond depth bias.
- Sun and local-light shadows are fitted, chosen and rendered per view,
  every frame; nothing is cached between frames or shared between views.
- With several views on one target, the post chain runs once over the
  whole target with the first view's camera.
- No morph targets, no order-independent transparency, no MSAA.
- Tangents generated for a mesh that has none follow the MikkTSpace
  construction for ordinary meshes (per-corner projection onto the vertex
  normal, corner-angle weights, vertices split along mirrored-coordinate
  seams), but not all of it (no welding of equal vertices with different
  indices, no split of fans that share no edge, its own handling of
  degenerate triangles), and the result has not been compared with the
  reference implementation's. glTF makes tangents optional and common
  exporters leave them out: such a file's normal maps, baked against the
  MikkTSpace basis, can shade visibly differently along seams and on
  irregular triangles here. Export tangents with the mesh (they are used
  as given) where that matters.
- GPU-driven culling and occlusion culling are not attempted; culling is
  per draw on the CPU.

## Tests

Unit tests cover the arithmetic (clusters, cascades, culling, packing,
sanitising) without a device. `tests/frame.rs` and `tests/regressions.rs`
render offscreen and read pixels back; they pass trivially on a machine
without a Vulkan runtime. `tests/window.rs` (feature `present`) presents
forty frames in one small window that closes itself, through a swapchain
rebuild and a zero-sized surface, with a material changed and exposure
metered every frame, under the validation layer. It opens a window, so
it runs only with `RENEW_WINDOW_TESTS=1` and skips otherwise (and without
a display). A frame dropped by the swapchain after it was composed cannot
be produced on demand there; that path is covered by unit tests that
hand the composed frame to a submission reporting it did not run.

Shader sources and their compiled blobs are in `shaders/`; see
`shaders/README.md` for the compile command.

## Using renew-render 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-render = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-render --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
