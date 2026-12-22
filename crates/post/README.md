# renew-post

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/post) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The chain of full-screen passes between a rendered scene and the picture
on screen: exposure, bloom and light streaks, tone mapping, colour
grading, lens and film effects, anti-aliasing, ambient occlusion, ink
outlines, fog, depth of field, motion blur, stylisation and the final
output transform.

**At a glance**

- Exposure (manual or automatic), bloom, light streaks, and tone mapping (Reinhard, Hable, ACES, AgX, Neutral)
- Colour grading, 3D LUTs, vignette, film grain and dithering
- FXAA, sharpening, ambient occlusion, ink outlines and fog
- Depth of field, camera motion blur and stylised looks
- Off by default except tone mapping and dithering; each effect is one or more full-screen passes

## What exists

`PostStack` owns every pipeline, intermediate image, bind group, draw
list and the one uniform buffer of the chain. The renderer binds the
scene as images — colour, optionally depth and normals — and each frame
gets back passes to append to its own frame, the last of which renders
into the target it names. `PostSettings` is plain data: one struct per
effect, each with a switch and defaults that can ship.

```rust
let mut post = PostStack::new(&device, &PostDesc::new(target.surface_format()))?;
post.bind(&PostInputs { color: &scene, depth: Some(&depth), normals: Some(&normals),
                        normal_space: NormalSpace::View }, output_extent)?;
// each frame
post.prepare(&device, &settings, &PostCamera { projection, view, previous_view_projection }, dt)?;
let post_passes = post.passes(&Target::Surface);
// Frame::writes gains post.buffer_write(); Frame::passes gains post_passes.as_slice()
```

Effects, in the order they are applied:

| Stage | Effect | Notes |
|---|---|---|
| scene | Outline | ink lines from depth and normal discontinuities; colour, thickness, thresholds, softness, distance fade; nothing past the picture border is read as geometry, so the border is never inked |
| scene | Ambient occlusion | half resolution, golden-angle spiral of taps spread evenly over the disc's area (the strength does not change with the tap count, only the noise), depth-aware separable blur of the linear estimate and depth-aware upsample (view distance travels with the occlusion), intensity curve after the blur; normals read at the depth texel, or rebuilt from depth (never across the picture border) when none are bound |
| scene | Fog | linear, exponential or exponential-squared by distance along each pixel's ray (parallel rays under an orthographic camera), plus an exponential height layer; the sky takes a configurable share (none by default); optional glow toward a light direction |
| scene | Depth of field | thin-lens blur circle from focus distance, focal length and aperture, or a tilt-shift band; half-resolution disc blur with separate near and far layers |
| scene | Motion blur | camera motion, from depth and last frame's view-projection |
| tone | Exposure | manual stops, or automatic from average log luminance (every scene pixel metered up to 2048 lines) with separate adaptation rates, limits, compensation and centre weighting; history in 32-bit float |
| tone | Bloom | soft-knee threshold, 2 to 7 levels at 1080 lines (one more per doubling of the scene's height, up to 9; between doublings the coarsest level fades in, so a changing height widens the glow smoothly), 13-tap down, tent up, scatter, tint, intensity, clamp, lens-dirt mask |
| tone | Light streaks | bright light drawn out along a screen direction, both ways (a lens) or one (a wet road); threshold, length, tint |
| tone | Radial blur, speed lines | centre, strength, sharp inner radius; procedural streaks |
| tone | Lens distortion | barrel or pincushion, scaled to keep the frame filled |
| tone | Chromatic aberration | lateral colour through a continuous spectrum, growing toward the edges |
| tone | Vignette | intensity, smoothness, roundness, colour, centre |
| tone | Grading | white balance (a Bradford adaptation from a light on the black-body locus), contrast, colour filter, split toning, channel mixer, lift / gamma / gain, hue shift, saturation, isolation of one hue |
| tone | Tone mapping | none, Reinhard, Hable, ACES (fitted), AgX, neutral |
| tone | LUT | 3D LUT from `.cube` text, applied on the tone-mapped picture or, indexed by scene stops, in place of the tone curve |
| display | FXAA | the 3.11 quality algorithm |
| display | Sharpen | contrast-adaptive |
| display | Stylise | pixelation (whole output pixels; a block up to 8 pixels shows a mean over all its pixels, a larger one the mean of a 4x4 grid of filtered taps over it), ordered dither, levels, palette (nearest colour or luminance ramp), halftone, scanlines |
| finish | Film grain | intensity, size, luminance response; after anti-aliasing and sharpening (stylise grains before it quantises) |
| finish | Colour vision | protan / deutan / tritan correction, or simulation for checking a design |
| finish | Flash, fade | additive light; blend toward a colour |
| finish | Dither, output | triangular dither of one target step (8- or 10-bit), fading out at black and white; encode for a UNORM target, pass linear light to an sRGB or floating-point one |

Exposure, radial blur, lens distortion, chromatic aberration, vignette,
grading, tone mapping, the LUT and grain run in one pass together with
the finish stage, so a frame with only those effects is a single draw into the
target. Every other effect adds passes only while it is on. All effects
on, with a seven-level bloom, is 34 passes at 1080 lines, 36 at 2160
(eight levels) and 38 from just above 2160 lines (nine levels); a
height part of the way to the next doubling already has the next
level, faded in.

`PostSettings::blend` mixes two looks: numbers interpolate, an effect
that is on in only one of them fades through its own strength instead
of switching, and what cannot be interpolated changes at the midpoint.
It is the data half of a volume system; deciding which looks apply
where is the game's.

`PostSettings::debug_view` replaces the picture with scene depth, the
occlusion term alone, or the glow alone, for tuning.

`Lut3d` reads `.cube` text (`LUT_3D_SIZE` 2 to 65, `DOMAIN_MIN` /
`DOMAIN_MAX`, `LUT_3D_INPUT_RANGE`), and can also be built from a
function or sampled on the CPU.

## Contract

- Scene colour is untrusted: every first read of the bound image is
  sanitised, so +Inf is the brightest light the chain carries (65504),
  NaN and -Inf are no light, and no input value spreads through a blur
  or turns black in a tone curve. Settings may be any numbers: before
  anything reads them, every number is made finite and held to its
  range (`PostSettings::sanitized`, which lists the ranges), and NaN
  reads as the field's default.
- Colour is linear; depth is reversed with the far plane and empty sky
  at exactly zero; clip-space Y points down; the camera is described by
  the matrices it was rendered with (`PostCamera`), perspective or
  orthographic. Distances are metres.
- Lengths in pixels are pixels of a 1080-line picture and scale with the
  output height. The scene images may be smaller or larger than the
  output (render scale): scene-referred passes run at the scene's size,
  and so do tone mapping, FXAA and sharpening up to the last of them,
  which resamples to the output's size as it reads; stylise runs at the
  output's.
- The frame renders every bound input, stored, before the chain's
  passes. The chain never writes into its inputs and holds its own
  handles to them until the next `bind`.
- Every prepared frame is rendered: automatic exposure reads the image
  the previous frame wrote. `reset_history` makes the next frame snap.
  `bind` keeps the history (and the chain's images) when the sizes are
  unchanged, so binding every frame is fine; it rebuilds the frame's
  bind groups, since the inputs may be other images.
- `buffer_write` goes into the frame's writes every frame the passes
  are rendered. One stack serves one target and one set of inputs.
- A frame whose plan (the set of passes) equals the previous one's
  allocates nothing and creates no GPU object. A change of plan creates
  the images and bind groups it needs and releases the images no plan
  in use reads (leaving automatic exposure releases the second, metering
  plan's images too); `held_image_bytes` reports what is held. `bind`
  and the `set_*` calls invalidate the plan. A resize drops the chain's
  images, which are re-made at the new size on the next `prepare`.
- `PostDesc::scene_format` must have three colour channels and be
  renderable (`R16Float` is refused with `PostError::SceneFormat`).
  `Rg11b10Float` holds scene light at half the memory and gives the same
  picture; `Rgb10a2Unorm` and the 8-bit formats are accepted but are not
  HDR: light above 1 is clipped between passes, which changes bloom,
  depth of field and any pass that blurs bright light. Only scene light lives in it;
  every other image has a fixed format: half-float display images
  between the passes after tone mapping (nothing is quantised before
  the last pass dithers), half-float depth-of-field images, two-channel
  half-float occlusion, a 32-bit float exposure.
- Intermediate images: two scene-sized and two output-sized images that
  the full-size passes alternate between (two more scene-sized display
  images under a render scale with FXAA or sharpening), half-size images
  for occlusion, depth of field and streaks, the bloom pyramid, and four
  small images for exposure metering. Only what the enabled effects use
  is created.

## What is not there

- No temporal anti-aliasing and no per-object motion vectors: motion
  blur covers camera movement only.
- No volumetric lighting, light shafts, lens flares or screen-space
  reflections. Light streaks are a screen-space smear: they do not know
  which surface is wet.
- Ambient occlusion multiplies the whole lit scene; it cannot tell
  direct from ambient light, which only the renderer knows.
- Without a normal image, outline creases are found from depth alone
  and are less reliable than silhouettes.
- The LUT is a two-dimensional image of slices blended by hand (a 65-point
  LUT takes two rows of slices to stay within 4096 texels), in half
  float (8-bit where the adapter has no half-float textures), not a 3D
  texture.
- Images are not shared between effects: each effect's intermediates
  are its own while it is on.
- There is no upscaling filter better than bilinear: under a render
  scale the last of tone, FXAA and sharpen resamples bilinearly.
- The colour-vision filters cover dichromacy at full or partial
  strength, not anomalous trichromacy profiles.

## Verification

`tests/regressions.rs` renders by number what was once wrong:
infinite and NaN scene texels through every operator and the blurring
effects, dithering behind FXAA, sharpen and stylise, scene formats
without alpha, slow exposure adaptation, flat orthographic fog, images
released when effects switch off. A unit test sets every number of the
settings in turn to NaN, the infinities, huge values and zero and renders
the full chain, checking that none turns the picture black.
`tests/gallery.rs` renders a synthetic HDR scene (lamps far above
display white, a sub-pixel firefly, a smooth ramp, hard edges, a long
depth range) through each effect and the full chain, asserts the
machine-checkable parts (no validation errors, an identity LUT is the
identity, a scene-log LUT reproduces its curve, exposure snaps then
adapts, the plan sizes, orthographic ink independent of the clip
range), and writes the pictures under the build
directory in `post-gallery/` to be looked at. One of its looks samples an
authored LUT when the environment variable `RENEW_POST_LUT` names a
`.cube` file (scene-referred, -10 to +6.5 stops), and falls back to a
built-in operator when it is unset. `tests/steady_state.rs`
holds the frame contracts: an unchanged plan touches the allocator
zero times, resizes and render scales rebuild the chain, UNORM and
sRGB targets receive the same picture, and misuse is an error.

Shader sources and compile commands:
[shaders/](https://github.com/renew-engine/renew/blob/main/crates/post/shaders/README.md).
The `[package.metadata.renew]` table in
[Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/post/Cargo.toml)
is authoritative for maturity and dependencies.

## Using renew-post 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-post = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-post --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
