# renew-rhi

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/rhi) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The engine's only interface to the GPU, over Vulkan: device bring-up,
render targets and the v0 draw path. The caller describes a frame as data:
it composes a `RenderDesc` on its own stack (a list of `Pass`es, each
rendering into the target's surface or a render image, with `Item`s drawn
in order: a pipeline, optionally the geometry it walks, this frame's bytes
and the bindings it samples) and hands it to a target's `render`. The
offscreen target renders and reads back pixels without a window or a
display server, so golden-image tests check the bytes headless.

- `Device` — the GPU context, built from a plain-data `DeviceDesc`
  (validation policy: `Off` / `IfAvailable` / `Required`). Deterministic
  adapter choice: discrete > integrated > virtual > software, then
  lowest device id; requires Vulkan 1.3 dynamic rendering and
  synchronization2 plus a graphics queue.
- `OffscreenTarget` — a fixed-size image (RGBA8 sRGB, or any colour
  format through `create_offscreen_target_with`, float ones included)
  with a synchronous `render(&RenderDesc)` and CPU readback
  (`read_back_into`). The correctness spine.
- `WindowTarget` (feature `present`, default on) — surface + swapchain
  over an opaque window handle; `render(&RenderDesc)` returns
  `Presented` or `NeedsResize` (resizes and minimized windows are
  protocol outcomes, never errors). Two frames in flight, FIFO
  presentation.
- `RenderDesc` / `Pass` / `Attachment` / `Item` / `ItemList` /
  `color_attachment` — the frame vocabulary.
  Attachments carry their load and store ops (`LoadOp::Clear` holds its
  `ClearValue`, so a clear value without a clearing load is
  unrepresentable); depth is a per-target internal image a pass opts
  into, sized and owned by the target. An `Item` may name geometry
  (`Item::mesh`), which makes its draw indexed — over the whole index list,
  or over a slice of it (`Item::indices`, an `IndexRange`) so that geometry
  meshed in contiguous pieces can be culled or sorted per piece without a
  second buffer — and may carry push data
  (`Item::push_data`) for a pipeline that declares a range. Malformed
  frames — no passes, no surface pass, a first-use `Load` on any
  attachment identity, a clear value of the wrong kind, a
  depth-testing pipeline in a depthless pass, two items carrying
  different data for one per-frame buffer, an item whose geometry and
  whose pipeline's per-vertex input disagree, a mesh whose stride the
  pipeline does not pack to, an index range without a mesh or reaching
  past the end of one, push data or bindings missing,
  mis-counted or of the wrong class against the declaration, uniform data
  missing, surplus or mis-sized, a block buffer a different size from the
  block its pipeline declares, a frame that reads a render
  image it never wrote or discarded — are refused by named assertions
  before any GPU call.
- `RenderPipeline` — two SPIR-V stages (or one, for the depth-only
  shape), optional per-vertex and
  per-instance input, an optional vertex-stage push-constant range (at
  most 128 bytes, the guaranteed device minimum; items then carry
  exactly that many bytes per draw), optional sampled-binding slots
  (items then name exactly that many `Binding`s per draw, which is how N
  textures share one pipeline), an optional `uniform_block` read at the set
  after them (items then name one more `Binding` and carry exactly that
  many bytes) — the two share a budget of 4 bound sets, the guaranteed
  device minimum — and optional
  `DepthState` (test/write, compare fixed
  `GREATER_OR_EQUAL` — depth is reversed: nearer is larger, the far
  plane is zero, depth clears to zero). Three pipeline shapes: `PipelineDesc::new` takes
  `Shaders`, whose stages write their own vertex list and carry the
  count they generate; `PipelineDesc::mesh` takes `MeshShaders` and a
  per-vertex layout, and has no count at all because the geometry
  supplies it; `PipelineDesc::depth_mesh` takes one vertex stage over a
  per-vertex layout — no fragment stage, no color attachment,
  `TargetFormat::DepthOnly` — for pipelines that draw only into
  depth-kinded render images. Any of them may drop one side of every
  triangle (`PipelineDesc::facing`, a `Facing`): closed solids keep
  `Facing::Front` and pay nothing for their own backs, while foliage,
  water and anything else meant to be seen from behind stays `Both`,
  which is the default because a default that can make geometry vanish
  is not one. Front is counter-clockwise **in clip space** — Vulkan
  applies its rule in framebuffer space where Y points down, and the
  rasteriser state undoes that once here so callers do not each meet it. `builtin` carries the embedded shader bundles — a colored
  triangle, textured full-target quads over one, two and four sampled slots,
  instanced quads with and without per-instance depth, the particle
  billboard, and the mesh pairs (sources and compile record in
  [shaders/](https://github.com/renew-engine/renew/blob/main/crates/rhi/shaders/README.md)).
- `Binding` — one written descriptor set behind one of the device's two
  canonical layouts, and shared ownership of what it points at. Either a
  **sampled** binding (a combined image sampler at binding 0: a texture
  or render image, plus the sampler that reads it) or a **uniform
  block** (a dynamic uniform buffer at binding 0, over a per-frame
  buffer). Written once at creation, never rewritten — the
  write-while-outstanding rule a mutable set would need does not exist
  here, and a block's *contents* change without its descriptor moving.
  Items name bindings per draw in slot order (slot *i* is set *i*),
  sampled slots first and the block last; a mismatch against the
  pipeline's declared count **or class** is a named refusal before any
  GPU call, and a binding named by several items costs one retention
  slot, like a mesh.
- **Two per-draw data channels, and the second is the one with room.**
  `PipelineDesc::push_constant_size` declares a vertex-stage push range,
  capped at `MAX_PUSH_CONSTANT_BYTES` because that is what the device
  guarantees; `PipelineDesc::uniform_block` declares a std140 block up
  to `MAX_UNIFORM_BLOCK_BYTES` (16 KiB, the guaranteed
  `maxUniformBufferRange`), read at set `sampled_bindings`. An item
  supplies each with `push_data` and `uniform_data`; both are matched to
  their declaration for presence and length before any GPU call. Push
  bytes go into the command stream and retain nothing; block bytes are
  copied into the frame's slot region of the buffer its binding reads,
  under the same one-buffer-one-write rule instance data follows.
- `RenderImage` — what one pass renders into and a later pass samples:
  one physical image, kinded Color (`Rgba8Unorm`) or Depth (the
  device's chosen format) at creation, with the format pre-checked
  against the adapter's own sampled/attachment features. By default its
  **contents are frame-scoped** — every frame's first use starts
  undefined, enforced by the same walk that plans its barriers — while
  the image itself is retained by any frame that names it. An image
  created **kept** (`RenderImageDesc::kept`) persists its contents
  instead: a later frame may open it with `LoadOp::Load` or sample it
  without rendering it at all — the shape of any render-to-texture on
  its own cadence (a shadow map under a slow sun, a probe, a minimap).
  The first frame ever must still render before anything reads, and a
  discarding write takes the permission back; both refused by name. A pass
  renders into one via `Pass::render_to` (the image's kind decides the
  pass shape, so a mismatch is unrepresentable), and items sample it
  through an ordinary binding. The per-frame identity rules — write
  before read, no feedback within a pass, no re-targeting after
  sampling, Store before a later sample, at most 4 distinct images —
  are named refusals before any GPU call. Depth-kinded images draw
  through `PipelineDesc::depth_mesh` pipelines: no fragment stage, no
  color attachment, `TargetFormat::DepthOnly`.
- `Mesh` — vertex and index bytes written once at creation and read-only
  to the GPU thereafter, in one allocation. Indices are `&[u32]` (or
  `&[u16]` through `MeshDesc::with_u16_indices`), and
  **every index is checked against the vertex count at creation**: an
  out-of-range index is data no validation layer here reads, so creation
  is the only place it can be caught.
- `Texture` — a sampled RGBA8 image, filled once from host bytes during
  creation and immutable thereafter.
- `Sampler` — filter and address mode; `SamplerDesc::atlas()` is
  nearest and clamped. `SamplerInfo` (below) is the full description.

## The general frame path

Beside the vocabulary above there is a second, general one, built for a
full renderer: `Frame` → `FramePass` → `Draw`, executed by
`OffscreenTarget::render_frame` and `WindowTarget::render_frame`. A frame
is one path or the other; the two share the device, both targets,
`Sampler`, `Mesh`, per-frame `Buffer`s and `Texture`, and nothing in the
first path changed to make room for the second.

- `Format` — one pixel-format enum for everything: 8-bit `R`/`Rg`/`Rgba`
  (linear and sRGB, RGBA and BGRA order), 16- and 32-bit float in one,
  two and four channels, `Rg11b10Float`, `Rgb10a2Unorm`, `Depth32Float`,
  a packed `DepthStencil`, and BC1/3/4/5/7 where the adapter has them
  (`Limits::bc_textures`).
- `Image` — the one GPU image type: a texture, a render target, or both.
  2D, cube, 2D array or 3D; mip chains; 4x multisampled render targets.
  Contents persist across frames. Data arrives through `Image::write`
  (any region of any level, at any time — a glyph into an atlas),
  `write_levels` (a caller-supplied chain) and `generate_mips` (linear
  blits); `read_back` returns any level of any uncompressed image,
  floats included. Images live in device-local memory and every transfer
  goes through a staging buffer: synchronously on the device's transfer
  lane, or — `write_deferred` — queued (bounded, with covered writes
  dropped, and kept until a frame carrying it has reached the GPU) and
  recorded at the top of the next frame, which is how a texture changes
  every frame without waiting for the frames in flight. Layouts are
  tracked per mip level and layer and moved by the recorder, so an image
  rendered by one pass is sampled by any later pass or frame, may be
  rendered again after that, and one level or layer may be rendered while
  another is sampled. An attachment rendered again in the layout it is
  already in (a depth prepass then the main pass, a scene then an overlay
  on the surface, the next frame while the last is in flight) still gets
  a barrier ordering it after the earlier writes.
- `SamplerInfo` — separate min/mag/mip filters, per-axis `Wrap`
  (repeat, mirrored, clamp to edge or border), anisotropy clamped to the
  adapter, LOD range and bias, border colour, and a comparison for
  hardware shadow filtering (`SamplerInfo::shadow()`).
- `BindGroupLayout` / `BindGroup` — up to 32 entries per set and 4 sets
  per pipeline: sampled images (whole, or an `ImageSlice` of their
  layers and mip levels — one cascade, one cube face, one level — seen
  as a plain 2D image), uniform blocks (to
  `Limits::max_uniform_block_bytes`), read-only storage buffers, each
  visible to the vertex stage, the fragment stage or both;
  `UniformBlockDynamic` entries take a per-draw byte offset. A group is
  written once and immutable. Buffer entries read per-frame `Buffer`s:
  the group holds one written set per frame slot, each pointing at its
  slot's region.
- `GraphicsPipeline` — explicit vertex layouts over up to 4 buffer slots
  (`VertexFormat`, per-vertex or per-instance), bind-group layouts, a
  push-constant block visible to both stages, up to
  `Limits::max_color_targets` colour targets each with its own
  `BlendState` (alpha, premultiplied, additive, multiply, or any
  factors) and write mask, `DepthStencilState` (any `Compare`, write
  on/off, constant and slope bias with clamp, depth clamp, stencil),
  `Topology`, `Facing`, sample count and alpha-to-coverage. A pipeline's
  target formats and sample count must equal those of the pass it draws
  in. General pipelines are created through one device-wide pipeline
  cache: `Device::pipeline_cache_data` hands its bytes out to be kept
  between runs and `load_pipeline_cache` takes them back. The driver's
  bytes travel in the crate's own envelope (magic, version, length, a
  64-bit hash of the payload), so a file that is truncated, damaged
  anywhere, or written by another adapter or driver build is refused
  before the driver sees a byte of it.
- `Draw` / `DrawList` — a draw owns shared handles to what it names, so
  it has no lifetime and a `DrawList` is kept and refilled every frame:
  a `Mesh` or vertex/index streams, index and vertex ranges, base
  vertex, an instance range (`gl_InstanceIndex` starts at the first
  instance), viewport, scissor, stencil reference, and its push-constant
  bytes.
- `Stream` — a CPU byte arena flushed into a per-frame buffer once per
  frame: immediate geometry, instance records, per-draw blocks. It grows
  when a frame needs more and otherwise allocates nothing.
- `StaticBuffer` stores persistent vertex, index, uniform or storage data
  in device-local memory. `create_static_buffer` and `update` wait for the
  transfer. `create_static_buffer_deferred` and `write_deferred` copy the
  caller's bytes and queue transfers before the next general frame's
  draws. Overlaps follow call order, even across a synchronous update.
  A refused or unsubmitted frame leaves writes queued. Use
  `Device::can_defer_buffer_write` to check room before a large write.
  A device can queue 32 MiB and 65,536 writes. Excess writes return
  `TargetError::Unsupported` without waiting.
- `FramePass` — colour targets (the surface or any mip and layer of an
  image, optionally resolving a multisampled one), an optional
  `DepthTarget` (clear, load, or read-only — a pass may test against a
  depth image and sample it at once), and up to eight draw lists drawn
  in order, so separate systems share a pass without sharing a list.
- `MeshDesc::device_local` and `MeshDesc::with_u16_indices` — static
  geometry uploaded once through staging into device-local memory, with
  16- or 32-bit indices.
- `WindowTarget::set_present_mode` (vsync, mailbox, immediate, falling
  back to vsync) and `render_frame_captured` (a presented frame's pixels
  as RGBA8).

**No fixed ceilings.** The general path's per-frame bookkeeping —
retained resources, barriers, the layout journal — lives in vectors the
target owns and reuses, and a resource remembers the last frame that
retained it, so thousands of draws over hundreds of distinct resources
cost one hold each and a steady-state frame allocates nothing (pinned by
`tests/general_zero_alloc.rs`).

**What the general path asks of its caller.** Per-frame buffers keep one
region per frame in flight and do not carry bytes from one frame to the
next: whatever a frame reads from a buffer, that frame writes
(`Frame::writes`). A per-frame buffer is used by one live target at a
time: the first target to use it owns it until that target is dropped,
after which the next target to use it takes it over (a resized offscreen
view, a window target recreated after a lost surface); a frame on a
second target while the owner is alive is refused. A pass does not
sample a subresource it renders into, except through a read-only depth
target — but layouts are tracked per mip level and layer, so a pass may
render one level or layer of an image while sampling another through an
`ImageSlice` (a mip chain built level by level, one cascade read while
the next is drawn). The surface has no depth of its own on this path: a
depth image at the surface's size is the caller's, recreated on resize.

**A malformed frame is refused whole, in every build profile.** Before
anything is done with a frame — before a buffer is written, a queued
upload consumed, a layout moved or any GPU call made — the whole of it
is checked: targets exist, are render targets and agree in size and
sample count; pipelines match their passes; every declared set and
vertex slot is fed; every vertex, instance and index range lies inside
the buffer it reads; viewports and depth clears are finite and in
range; nothing samples what was never written. A frame that fails
returns `TargetError::InvalidFrame` naming the rule, and the next frame
is unaffected. Builder calls that cannot be honoured (a set or slot
index out of range, too many targets) do not panic: they mark the draw
or pass, and its frame is refused by name. What cannot be checked
without reading the data — the index values of a stream, base-vertex
arithmetic — is bounded by the device's robust buffer access, enabled
whenever the adapter offers it and reported by
`Limits::robust_buffer_access`; on an adapter without it those reads are
not bounded (an out-of-range index reads outside its buffer). It is on
in every build: there is no switch to turn it off for shipping. Creation
calls likewise return `Err` for anything outside the crate's or the
adapter's limits, never an assertion, and samplers replace values that
are not finite or out of the adapter's range with stated ones.

## Contract

- **The GPU API never leaks.** No Vulkan or windowing type appears in
  any public signature; the one shared vocabulary with the platform
  window is the standard window-handle traits.
- **Single-threaded by construction.** Everything hangs off an
  `Rc`-shared spine, so the whole crate is structurally `!Send + !Sync`
  — Vulkan's external-synchronization rules are unrepresentable to
  violate. Lifting this is a future, deliberate change.
- **Errors are the environment's; assertions are the caller's.** A
  missing Vulkan runtime (`LoaderUnavailable`), a lost device, a stale
  swapchain — recoverable results. Mixing objects across devices or a
  wrong-sized readback buffer — contract violations (the readback
  length check is retained in release builds; it guards memory safety).
- **Validation is evidence, and the lanes are uneven.** The device
  suite brings devices up with `Validation::Required` and mechanically
  asserts zero validation errors at teardown; the present smoke suite
  runs its window target under `Validation::Required` too, so both
  target kinds sit under the strict oracle. The fault suite runs
  `IfAvailable` with one `Required` scenario, and the golden and
  present-allocation suites run `IfAvailable`. Golden tests pin exact
  bytes on the CI-pinned software rasterizer.
- **Steady-state frames allocate nothing** on the engine side — pinned
  by allocation-counting integration tests on **both** targets (the
  offscreen gate and the window-path gate). Driver host allocations
  are instrumented separately through `VkAllocationCallbacks` into a
  per-device ledger (`host_allocation_stats`), diagnostics only.

## Ownership and teardown

Every resource holds the device spine alive (`Rc`), so drop order is
free for consumers, and each `Drop` destroys in exact reverse creation
order. The targets and the pipeline quiesce the GPU first (best-effort
wait-idle); `Texture`, `Sampler`, `Binding` and `RenderImage`
deliberately do not.
The binding holds shared ownership of its texture and sampler, so
their `Drop` cannot run while a set still points at them — and the
binding itself is held by the retention table of any frame that named
it, released only after that frame's work provably ended, so its own
`Drop` cannot run while a submit could still read the set. The
`WindowTarget` owns a keep-alive handle to its window: for as long as
the target lives, the OS window cannot be torn down under its surface,
by construction. On a platform that revokes windows, the platform
layer's surface-epoch contract obliges the target's owner to drop the
whole target when the epoch closes — the keep-alive covers the
target's own lifetime, and the epoch decides how long that may be.

## Testing note

Host-pure units (SPIR-V structural checks, allocation-callback
round-trips with seeded property tests, error display) run everywhere
and under the scheduled Miri job. Device, golden, and zero-allocation
suites run wherever a Vulkan runtime exists and skip loudly where none
does — except in the CI rendering lane (`RENEW_GOLDEN=1`), where a
skip is a failure. The present smoke test opens a real window and
presents frames where a display exists.

The general frame path has its own suites: `tests/general.rs` renders
every feature group offscreen under `Validation::Required` and reads
pixels back (it skips, loudly, where the validation layer is not
installed — point `VK_LAYER_PATH` at the SDK's layer directory to run
it); `tests/general_refusals.rs` holds what must be refused or
sanitised and the regressions; `tests/general_zero_alloc.rs` pins the
steady-state frame at zero engine-side allocations; and
`tests/present_general.rs` (its own harness, a small window that closes
itself) presents general frames in every present mode, through a
rebuild, a zero-sized surface and a captured frame.

## Status

Two frame vocabularies over one device. The first (`RenderDesc`) is the
original narrow path — two target kinds, three pipeline shapes, per-draw
sampled bindings and one uniform block, kinded render images, at most
four render images a frame — and stays as it was for everything built on
it. The general path (`Frame`, above) is where new rendering code
belongs.

What is not there, on either path: compute shaders, indirect and
multi-draw, sampling a multisampled image, HDR or non-sRGB swapchain
formats, and more than one swapchain per window. Readbacks, mip
generation, `Image::write` and device-local mesh creation are
synchronous, one submission each. Every image, buffer and mesh has a device memory allocation of
its own; there is no sub-allocator. Each bind group
owns a small descriptor pool of its own rather than sharing a
device-wide one. A `Mesh` is device-local only when its description asks
(`MeshDesc::device_local`, or 16-bit indices); `MeshDesc::new` keeps the
host-visible placement it always had. The window target's general path
(`render_frame`, present modes, capture) is exercised on a real window
by `tests/present_general.rs`; its failure paths (a failed acquire or
submit) are not, because the fault-injection harness that drives the
first path's is not extended to it. The `[package.metadata.renew]` table
in [Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/rhi/Cargo.toml) is authoritative for maturity and manifest
metadata. Contract lints live in [clippy.toml](https://github.com/renew-engine/renew/blob/main/crates/rhi/clippy.toml): thread
spawning, clock reads, and filesystem access are rejected at lint time.
`unsafe` is confined to `src/vk/`; the safe modules deny it, and every
site carries a `// SAFETY:` comment (lint-enforced).

## Key decisions

- **Vulkan through thin bindings, no framework.** The RHI owns its
  abstraction boundary; a middleware layer would own it instead and
  leak its vocabulary upward.
- **`Rc` spine over lifetimes or handles.** Resources outliving their
  device is unrepresentable, drop order stays free, and the crate
  becomes structurally single-threaded — three contracts for one
  mechanism.
- **Offscreen-first.** The headless target is the primary product;
  presentation is a feature-gated passenger. Correctness never needs
  glass.
- **Embedded pre-compiled shaders.** Offline compilation with a pinned
  toolchain keeps the runtime free of a compiler dependency; the asset
  pipeline will own shader delivery later.

## Using renew-rhi 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-rhi = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-rhi --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
