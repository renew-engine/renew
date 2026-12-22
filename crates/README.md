# Rust crates in renew 0.3.0

Start with [renew-app](app) to build a game, or pick a smaller library for one task.
The engine has five [core crates](core) and 52 optional crates. Each link below opens the crate's
guide with its API contract, examples or tests, and an entry you can copy into Cargo.toml.

## Use a single library

For example, to add the fixed-point types from the [0.3.0 release](https://github.com/renew-engine/renew/releases/tag/v0.3.0),
put this in your manifest. If you already have a `[dependencies]` table, add only the second line.

```toml
[dependencies]
renew-fixed = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

Keep engine dependencies on the same source and version so shared types come from one build.
In a checkout, run `cargo run --bin renew -- modules` to inspect maturity and
`cargo doc -p renew-fixed --no-deps --open` to browse a crate's API.

## Core

- [renew-diag](core/diag) · Diagnostic records, severity and log sinks
- [renew-event](core/event) · Shared input and window events
- [renew-math](core/math) · Vectors, matrices, transforms and colour for presentation
- [renew-memory](core/memory) · Arenas, pools and allocation counters
- [renew-platform](core/platform) · Window management, files, threads, clocks, input devices and UDP

## Running a game

- [renew-app](app) · Windowed, headless and capture modes for a game
- [renew-frame](frame) · Fixed timesteps, catch-up limits and interpolation
- [renew-input](input) · Actions, bindings, devices and per-tick commands
- [renew-world](world) · Entities, events, queries, parenting and system schedules
- [renew-ecs](ecs) · Sparse component storage with defined iteration order
- [renew-scene](scene) · Local placements and hierarchical transforms
- [renew-snapshot](snapshot) · Match two snapshots for interpolation
- [renew-jobs](jobs) · Thread pools and parallel loops
- [renew-fixed](fixed) · Q47.16 arithmetic, vectors and transforms
- [renew-rng](rng) · Seeded random streams

## Gameplay and physics

- [renew-ai](ai) · Behaviour trees, utility selection, perception and planning
- [renew-anim](anim) · Skeletons, clips, blending and inverse kinematics
- [renew-character](character) · Walking, stepping and sliding over 3D surfaces
- [renew-nav](nav) · Paths through grids, graphs and navigation meshes
- [renew-vehicle](vehicle) · Suspension, tyres, gears, steering and brakes
- [renew-physics2d](physics2d) · 2D collision queries and kinematic movement
- [renew-rigid2d](rigid2d) · 2D body dynamics, contacts, joints and continuous collision
- [renew-physics3d](physics3d) · 3D collision queries and shape tests
- [renew-rigid](rigid) · 3D body dynamics, joints, welds and continuous collision
- [renew-tilemap](tilemap) · Tile sets, layers, automatic tiling and collision geometry
- [renew-tilemap-import](tilemap-import) · Import Tiled and LDtk maps
- [renew-volume](volume) · Chunked voxels, picking and swept boxes

## Drawing and interfaces

- [renew-rhi](rhi) · GPU resources, render targets and command submission
- [renew-render](render) · Materials, lights, shadows and scene rendering
- [renew-render2d](render2d) · Sprites, tile layers, 2D lighting and shadows
- [renew-render3d](render3d) · Indexed geometry and mesh pipelines
- [renew-camera](camera) · Views, projections and camera rigs
- [renew-geom](geom) · Procedural meshes, paths and sweeps
- [renew-post](post) · Bloom, grading, anti-aliasing and other screen effects
- [renew-particles](particles) · Emitters, ribbons and trails
- [renew-curve](curve) · Easing, tweens, gradients, springs and noise
- [renew-canvas](canvas) · Batched vector graphics, images and text
- [renew-font](font) · TrueType fonts, rasterisation, atlases and text layout
- [renew-ui](ui) · Fixed-point layout, styling and widgets
- [renew-ui-render](ui-render) · Draw UI on the GPU or with the CPU reference rasteriser

## Content and storage

- [renew-asset](asset) · Read and write content-addressed asset packs
- [renew-assets](assets) · Load assets, track handles and reload content
- [renew-mesh](mesh) · Import glTF, OBJ, STL and PLY geometry
- [renew-model](model) · Draw imported scenes with materials, skeletons and animation
- [renew-image](image) · Convert, resize and generate mipmaps
- [renew-jpeg](jpeg) · Decode JPEG images
- [renew-png](png) · Read and write PNG images
- [renew-csv](csv) · Read and write delimited tables
- [renew-json](json) · Parse and emit JSON
- [renew-l10n](l10n) · String tables, fallback languages, plurals and formatting
- [renew-save](save) · Versioned save files, compression and recovery

## Audio

- [renew-audio](audio) · Mix spatial sound, buses, synthesis and streaming audio
- [renew-mp3](mp3) · Decode and seek in MP3 streams
- [renew-vorbis](vorbis) · Decode Ogg Vorbis streams

## Networking and replay

- [renew-net](net) · Lockstep, replication, prediction and rollback
- [renew-trace](trace) · Read and write recorded input traces
- [renew-replay](replay) · Record and replay input events

[Samples](../samples) · [Command line and MCP](../tools) · [Engine overview](../README.md)
