# Releases

Where the renew game engine is, what the current release contains, and what comes next. Each
release lists only what exists in the tree and is covered by tests; plans are marked as plans.

## 0.3.0 gameplay

Released on 22 December 2026. [Download the source](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Browse the crates](crates) · [Run the samples](samples)

Eight new optional crates bring the engine to 57 crates. All eight are at bootstrap maturity.

| Area | Crates | Changes |
|---|---|---|
| 3D physics | [rigid](crates/rigid) | Closed welds form rigid clusters that share loads and can break. The solver takes extra substeps for heavy chains and stacks. Mesh seams and reusable query storage improve movement over terrain. |
| Movement | [character](crates/character), [vehicle](crates/vehicle) | A character controller for steps, slopes and moving platforms, and wheeled vehicles with suspension, tyres, a gearbox and differentials. Both use the public rigid-body API. |
| 2D worlds | [rigid2d](crates/rigid2d), [tilemap](crates/tilemap), [tilemap-import](crates/tilemap-import) | Fixed-point bodies, joints and continuous collision, tile editing and collision geometry, Tiled and LDtk readers. |
| Decisions | [ai](crates/ai) | Behaviour trees, utility selection, state machines, goal planning, perception and group tactics. |
| 2D graphics | [render2d](crates/render2d) | Layered sprites, tiles, normal maps, lights, shadows and parallax. Unchanged visible tiles reuse a GPU buffer with no instance upload. |
| Multiplayer | [net](crates/net) | Client and server connections, delta replication, prediction, reconciliation and rollback alongside lockstep. A peer leaving can no longer hide a disagreement on a confirmed tick. |
| Audio | [audio](crates/audio), [vorbis](crates/vorbis), [mp3](crates/mp3) | Decoding for Ogg Vorbis and MP3. Matches on `AudioError` now need a wildcard arm. |

The [showcase](samples/showcase) adds a platformer, a driving scene and a character course.
The [gameplay sample](samples/gameplay) reports six state histories for the five-target
determinism comparison. It runs without a GPU or external assets.

### Release verification

The [release candidate](https://github.com/renew-engine/renew/actions/runs/51080902556)
passed all 35 jobs. The workspace suite passed 7,681 tests on Linux, 7,668 on Windows
and 7,675 on macOS. All 21 simulation digests matched across those systems, Android and iOS.
All 52 optional crates passed the removal checks. The dependency graph passed 119 checks.

### Additional checks on Windows

- The rigid-body, 3D physics, character and vehicle packages passed 477 tests in each of
  the debug and release profiles. Regressions cover a broken weld leaving its load asleep
  in midair, contact handling across separate islands and a fast impact separating a weld.
- Two runs of `renew determinism --emit` produced byte-identical reports with 21 digests.
  The six gameplay histories matched a release build. The three new scenes matched
  headless and capture runs at tick 200.
- The [renderer stress scene](README.md#scene-rendering) recorded zero Vulkan validation
  errors and warnings across fourteen runs.

### Limits of the new systems

- In a loop of breakable welds, the load on each joint is an approximation. Extreme mass
  ratios can still make a stack collapse or open a temporary gap between links. The
  [rigid-body notes](crates/rigid/README.md) give the measured limits.
- A GPU buffer write queued with [`renew-rhi`](crates/rhi) becomes visible on submission.
  A full queue returns an error. The caller can submit a frame and retry.

## 0.2.0: breadth

Version 0.2.0 rather than 0.1.2 because the release changes APIs that shipped in 0.1.x.

### What it adds

| Area | Crates | What landed |
|---|---|---|
| Maths | `fixed`, `math` | Fixed-point quaternions, matrices, transforms, inverse trigonometry, `exp`, `ln`, `pow`; presentation projections, rays, frusta, colour, packing |
| Simulation | `world`, `rigid`, `anim`, `nav` | Entities and queries with a per-tick schedule; rigid bodies, colliders and six joint types; skeletal animation, blend spaces, state machines and IK; navigation meshes, path search and crowd avoidance. All deterministic and digestible |
| Rendering | `rhi`, `render`, `post`, `particles`, `geom`, `curve`, `camera` | HDR targets, bind groups, instancing and MSAA in the GPU layer; a forward renderer with PBR and toon materials, cascaded shadows and clustered lights; post-processing; an effects system with trails; procedural geometry; easing, curves, springs and camera rigs |
| Interface | `font`, `canvas`, `ui`, `ui-render` | TrueType and OpenType text with distance fields; anti-aliased 2D vector drawing; a UI framework with layout, themes, widgets and gamepad navigation |
| Content | `image`, `jpeg`, `png`, `mesh`, `model`, `assets`, `save`, `csv`, `l10n`, `json` | Image codecs and texture processing; complete glTF import with skins and animation; imported models as runtime objects; asset loading with hot reload; save files with recovery; tables and localisation |
| Platform and input | `platform`, `event`, `input`, `trace`, `replay` | Gamepads on Windows and Linux, an action layer with rebinding, trace format 4 that names every key |
| Audio | `audio` | Voices, 3D sound, buses, effects, procedural generators, streaming and music |
| Application | `app` | A game is a trait plus plugins; windowed, headless and capture run modes; record and replay |
| Tools | `renew` CLI, `renew-mcp`, [templates](tools/cli/templates) | `renew new` project templates, asset and texture commands, an MCP server for AI coding assistants |

The [showcase](samples/showcase) renders an animated glTF character, a PBR showroom, effects,
a day and night cycle and a physics demo through the engine.

### How it was verified

- 6,683 tests pass on Windows 11 (448 suites, the doc tests included); CI runs them on Windows,
  Linux and macOS.
- Every subsystem went through two independent review rounds. Each finding was reproduced, fixed
  and guarded by a regression test that fails on the old behaviour.
- Untrusted input (images, fonts, models, saves, packs, effect files) was fuzzed with mutated
  files; no parser panics.
- Simulation digests are identical across runs, build profiles and operating systems.

### What it took to pass the release gate

1. **Removability:** each of the 18 new crates has its own removal cell in the CI matrix, and the
   existing cells also remove the new crates that depend on what they remove: 44 removal cells
   and the minimal core, 101 graph checks in all.
2. **Coverage:** the gate still holds every line of engine code to full coverage. The new crates
   were tested to that bar, older code gained tests for the error arms the current compiler
   counts as lines of their own, and the lines no CI runner can reach (device, window and driver
   failure paths, and lookups an invariant keeps in range) are named in the exemption manifest,
   each with its reason: 406 entries.
3. **Three platform defects found by CI, fixed:** the post-processing chain now cleans each scene
   texel before filtering it, so a non-finite value no longer spreads on the Mesa software Vulkan
   driver; the audio queues lock each slot once when they are built, so the audio callback
   allocates nothing on macOS, where the standard mutex is allocated on its first lock; and an
   image buffer over 16 GiB is refused as too large, where macOS granted the memory and then
   ended the process when it was first touched.

### Known limitations in 0.2.0

- Physics: a long rope released horizontally can separate at the default 4 substeps (8 hold it);
  large hub-shaped joint groups cost cubic time; contacts on internal mesh edges can catch.
- The projection mirrors the X axis relative to a right-handed scene. Changing it is an open
  design question for the next release.
- Slow rotations below about 0.1 degrees per second are not representable in the default
  quaternion; a higher-precision type (`FineQuat`) exists and is not yet used by physics and
  animation.
- The window path is verified on Windows; Android and iOS are not verified for the new crates.
- No editor, scene file format or profiler UI yet.

## 0.4.0: tools (plan)

A scene file format, an inspector and editor built on the engine's own UI, a profiler view, and an
asset pipeline with cached imports.
