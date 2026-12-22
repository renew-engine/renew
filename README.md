<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/renew-banner-wide.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/renew-banner-wide-light.svg">
  <img src="assets/brand/renew-banner-wide.svg" alt="renew, an open-source game engine in Rust" width="820">
</picture>

<br>
<br>

[![CI](https://github.com/renew-engine/renew/actions/workflows/ci.yml/badge.svg)](https://github.com/renew-engine/renew/actions/workflows/ci.yml) [![Nightly checks](https://github.com/renew-engine/renew/actions/workflows/nightly-checks.yml/badge.svg)](https://github.com/renew-engine/renew/actions/workflows/nightly-checks.yml) [![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE) [![Rust](https://img.shields.io/badge/rust-1.97%2B-orange)](Cargo.toml) [![crates.io](https://img.shields.io/badge/crates.io-0.1.1-yellow)](https://crates.io/crates/renew-math)

**[Showcase](#showcase)**&nbsp; · &nbsp;**[Quick start](#quick-start)**&nbsp; · &nbsp;**[Features](#features)**&nbsp; · &nbsp;**[AI assistants](#working-with-ai-coding-assistants)**&nbsp; · &nbsp;**[Benchmarks](#benchmarks)**&nbsp; · &nbsp;**[FAQ](#faq)**&nbsp; · &nbsp;**[Website](https://renew-engine.github.io/renew/)**

</div>

---

**renew is a free, open-source game engine written in Rust.** It has a deterministic fixed-point
simulation, a Vulkan renderer, and a command line with JSON output and an MCP server, so scripts
and AI coding assistants can build, run and test a game headless. It is licensed under
Apache-2.0.

| Topic | Details |
|---|---|
| License | Apache-2.0: free for commercial games, no royalties |
| Language | Rust (edition 2024, stable 1.97 or newer); games are written in Rust |
| Simulation | Q47.16 fixed point on a fixed timestep; same build, seed and inputs give bit-identical state, checked across five targets in CI |
| Graphics | Vulkan 1.3, MoltenVK on macOS; forward+ HDR, PBR, shadows, post-processing |
| Features | rendering, physics, animation, navigation, UI, audio, input, assets, saves, procedural geometry |
| Tooling | the `renew` CLI (`--json` on every command), the `renew-mcp` MCP server, project templates with `AGENTS.md` |
| Platforms | Windows, Linux and macOS; the simulation also runs on Android and iOS |
| Status | early development, version 0.2.0, no editor |

> [!IMPORTANT]
> **Early development.** The published crates are at 0.1.1, APIs change without notice, and no
> crate has reached `stable` maturity, so renew is not ready for a shipping game. Everything this
> page describes exists in the repository and runs, and the page says where a feature is partial.

<!-- showcase:start -->
## Showcase

Every picture and loop here was rendered headless by [`samples/showcase`](samples/showcase)
through the engine's app framework, scene renderer and post-processing chain, or by its 2D renderer.
The fox and the showroom use public glTF sample models that a script fetches; everything else is
generated in code. The
[sample's README](samples/showcase/README.md#the-sample-models) credits them and shows how to
render each scene. The [website](https://renew-engine.github.io/renew/showcase.html) has the same
scenes as video.

<table>
<tr>
<td width="50%"><img src="samples/showcase/hero.gif" alt="Animation: a low-poly red fox runs laps across a sunlit lawn at golden hour, casting a soft shadow, with conifers and long tree shadows behind it"></td>
<td width="50%"><img src="samples/showcase/toon.gif" alt="Animation: the same fox and lawn cel-shaded, with flat bands of light and dark ink outlines on the fox and the trees"></td>
</tr>
<tr>
<td><b>Animated character.</b> <sub>A skinned glTF fox. <code>renew-model</code> puts its mesh and texture on the GPU and its node hierarchy into a fixed-point <code>renew-anim</code> skeleton; the run clip becomes a skinning palette every frame. Cascaded soft shadows, fog, bloom, ambient occlusion, depth of field.</sub></td>
<td><b>Toon.</b> <sub>The same shot with two-band cel shading, rim light and ink outlines on the fox and the land, and the post chain's outline pass on top.</sub></td>
</tr>
<tr>
<td><img src="samples/showcase/showroom.gif" alt="Animation: a lantern, a boom box, a sci-fi helmet, a toy car and a corset on black pedestals in a dark studio, each turning slowly, with soft reflections on the floor"></td>
<td><img src="samples/showcase/effects.gif" alt="Animation: a fire burns in a stone urn at night while snow falls, sparks and smoke rise, two blue light ribbons circle the urn and street lamps glow in the background"></td>
</tr>
<tr>
<td><b>PBR showroom.</b> <sub>Five glTF sample models with their base colour, metallic-roughness, normal, occlusion and emissive maps. A studio panorama generated in code lights them and is what the metal reflects.</sub></td>
<td><b>Effects.</b> <sub>Fire, smoke, sparks, snow and light ribbons from <code>renew-particles</code>, drawn inside the renderer's frame against its depth, among fifty-one lights.</sub></td>
</tr>
<tr>
<td><img src="samples/showcase/cycle.gif" alt="Animation: a generated landscape with a winding road, trees and a garden passes from afternoon through sunset to a lamp-lit night and back to day"></td>
<td><img src="samples/showcase/wrecking.gif" alt="Animation: a steel wrecking ball on a rope swings through a brick wall; the bricks tumble onto a checkered floor beside a small tower"></td>
</tr>
<tr>
<td><b>Procedural world, day to night.</b> <sub>Terrain, a road with kerbs and lane dashes, and scattered trees from <code>renew-geom</code>. The sun sets, twenty-four street lamps come on, the moon crosses and the sun rises.</sub></td>
<td><b>Physics.</b> <sub>A 785 kg ball on a rope joint and 62 bricks in Q47.16 fixed point at 64 ticks a second. After 256 ticks the world's digest is the same on every run, headless or rendered.</sub></td>
</tr>
<tr>
<td colspan="2"><img src="samples/showcase/platformer.gif" alt="Animation: a pixel-art night level; a hooded runner pushes a stack of crates against a step, climbs over them, jumps across plank platforms while a green slime below notices it and gives chase, and crosses a sagging rope bridge over a chasm lit by glowing crystals"></td>
</tr>
<tr>
<td colspan="2"><b>2D platformer.</b> <sub>Pixel art drawn by <code>renew-render2d</code> at 400 x 225 and scaled up by whole pixels: a <code>renew-tilemap</code> map auto-tiled from two 47-tile sets, normal-mapped tiles and sprites under torches, lanterns, crystals and fireflies with soft occluder shadows, four parallax layers. The runner rides the <code>renew-rigid2d</code> character mover, pushes crates and sags a rope bridge of fifteen jointed planks; two creatures patrol and give chase under a <code>renew-ai</code> behaviour tree. All in fixed point, all art drawn in code.</sub></td>
</tr>
<tr>
<td><img src="samples/showcase/drive.gif" alt="Animation: a blue rally buggy with a roll cage and coil-over springs slides sideways round and round an orange cone on a concrete skid pad, its tail held out, rear tyres smoking and laying dark rings of skid marks"></td>
<td><img src="samples/showcase/character.gif" alt="Animation: a wooden artist's mannequin runs across a green lawn in low sunlight, climbs a flight of white steps and walks off along the deck at the top"></td>
</tr>
<tr>
<td><b>Vehicle.</b> <sub>A 1050 kg buggy from <code>renew-vehicle</code>: magic-formula tyres, a five-speed gearbox, suspension you can see. Its driver holds it in a steady power slide round a cone, the tail out on the throttle, the circle on the steering; smoke and skid marks follow each wheel's skid reading. The same car also drives the landscape's road, in the fixed-point <code>renew-rigid</code> world.</sub></td>
<td><b>Character controller.</b> <sub>A mannequin moved by <code>renew-character</code> climbs stairs; the full course adds a kinematic shuttle platform, crates to push and a ramp. Its pose follows the controller every frame: stride from distance walked, leg IK onto each step, a lean, a landing dip, arms forward while pushing.</sub></td>
</tr>
<tr>
<td><img src="samples/showcase/day.webp" alt="A generated landscape in afternoon light: rolling hills, a winding road with kerbs and lamp posts, conifer trees and rocks, and a stone plinth holding a bronze urn, a chrome ring and cel-shaded blocks, all casting soft shadows"></td>
<td><img src="samples/showcase/hud.webp" alt="The landscape seen lower down with a game HUD drawn over it: health, stamina and mana bars, a circular minimap showing the road, ability slots with cooldown sweeps, a crosshair and ammunition pips"></td>
</tr>
<tr>
<td><b>Day.</b> <sub>PBR and cel-shaded props, cascaded sun shadows, height fog, bloom, ambient occlusion and FXAA over the generated landscape.</sub></td>
<td><b>HUD.</b> <sub>Bars, a clipped minimap, cooldown sweeps and a crosshair drawn by the 2D vector canvas over the finished 3D frame, in the same submission.</sub></td>
</tr>
</table>
<!-- showcase:end -->

## Quick start

You need stable [Rust](https://rustup.rs) 1.97 or newer. The headless samples need nothing else.
Rendering needs a GPU with Vulkan 1.3 (MoltenVK on macOS). On Linux, opening a window or playing
sound also needs the usual desktop development packages.

```sh
git clone https://github.com/renew-engine/renew
cd renew
cargo run --bin renew -- build
cargo run --bin renew -- test
```

Then run a sample:

```sh
# render the showcase landscape to a PNG, headless
cargo run -p renew-sample-showcase --release -- --shot day.png --ticks 64 -- --scene day

# a 3D voxel world, drawn to a window
cargo run --bin renew -- --features window run cube -- --window

# the same world, headless, answered with one line
cargo run -p renew-sample-cube --bin cube -- --script patrol --ticks 2000

# chess, counting every legal game four plies deep
cargo run -p renew-sample-chess --bin chess
```

Start a game of your own from a template (`3d`, `2d`, `ui` or `headless`):

```sh
cargo run --bin renew -- new my-game --template 3d --path ..
cd ../my-game
cargo run                                   # play in a window
cargo run -- --headless --ticks 600         # simulate without a window; prints a digest
cargo run -- --shot shot.png --ticks 120    # render tick 120 offscreen to a PNG
```

A game on renew is one Rust type that implements `Game`, handed to the app framework
(`renew-app`) with the plugins it needs. The same binary runs in a window, headless with a digest,
or in capture mode writing PNGs. [`crates/app/README.md`](crates/app/README.md) shows a complete
game in one file.

## Working with AI coding assistants

An AI coding assistant can build a game with renew and check its own work without anyone watching
the screen. This is what the project means by *AI-first*: every operation works headless, from the
command line, with machine-readable output. The engine itself has no AI features.

| An assistant needs | renew gives it |
|---|---|
| Results it can parse | `--json` on every `renew` command, answering with one document that carries a `schema_version` |
| A behaviour check | `--headless --ticks N` on any game built on the app framework prints a digest of the simulation state; the same seed and inputs print the same digest |
| A look at the screen | `--shot out.png` renders a chosen tick offscreen to a PNG; `--shot-every K` writes a sequence |
| A reproducible bug | `--record` writes every input event to a trace file and `--replay` plays it back |
| Documentation | each crate's README lists what exists, its contract and what is missing; `renew doc <crate>` prints a README and API summary, `renew doc --search "<terms>"` searches them all |

`renew new` creates a project with an `AGENTS.md` (and an identical `CLAUDE.md`) that lists the
project's build, run, screenshot and test commands and the engine's conventions, and a `.mcp.json`
that registers the engine's MCP server.

[`renew-mcp`](tools/mcp) is a [Model Context Protocol](https://modelcontextprotocol.io) server over
standard input and output. An MCP client can use it to create a project from a template; check,
build and test it with summarised diagnostics; run it headless; capture a screenshot, returned as
an image; compare the digests of repeated runs; import models, process textures, pack atlases,
bake fonts and navigation meshes, and build asset packs; and search and read the engine's crate
documentation. The server reads and writes only inside the project directory it is given, runs no
shell commands, and runs cargo offline unless started with `--allow-network`.

```sh
cargo install --path tools/mcp            # from an engine checkout
renew-mcp --root /path/to/my-game         # what an MCP client runs
```

Client configuration for project files, JSON maps, command-line clients and TOML is in
[`tools/mcp/README.md`](tools/mcp/README.md).

## Features

In the status column, *established* crates have been in the tree since the first releases and are
covered by the CI matrix described [below](#the-engine). *New* crates landed in this release, are
at `bootstrap` maturity and have their own tests, and are not yet in that matrix.

| Area | What exists | Crates | Status |
|---|---|---|---|
| Rendering | Forward+ HDR renderer over Vulkan: metallic-roughness PBR and a cel model with outlines; a sun with cascaded shadows; point and spot lights with optional shadows; sky, fog, GPU skinning, instancing, billboards, debug drawing, render targets and extra views. Sprites and plain indexed geometry for simpler renderers. | `render` `rhi` `render2d` `render3d` `camera` | new (`render`); established |
| Post-processing | Exposure, bloom, light streaks, tone mapping, grading and LUTs, vignette, grain, FXAA, sharpening, ambient occlusion, ink outlines, fog, depth of field, motion blur, stylised looks. | `post` | new |
| 2D, UI and text | A GPU vector canvas (shapes, gradients, images, text, clipping); a UI framework with flex, grid and anchor layout, themes, a widget set and gamepad navigation; TrueType and OpenType fonts with distance-field text and layout. | `canvas` `ui` `ui-render` `font` | new (`canvas`, `font`); established |
| Physics | Fixed-point 3D rigid bodies: eight collider shapes, joints including a driven six-axis joint, queries, events, continuous collision. 2D and 3D collision detection for simpler games. | `rigid` `physics2d` `physics3d` | new (`rigid`); established |
| Animation | Fixed-point skeletal animation: clips, blending, layers, a state-machine graph, inverse kinematics, physics hand-over, retargeting. | `anim` | new |
| Navigation and AI movement | A*, jump-point search, flow fields, waypoint graphs, navigation-mesh baking and crowds with local avoidance, all deterministic. | `nav` | new |
| Gameplay objects | A world of entities and components with queries, change detection, events, a 3D hierarchy and an ordered schedule; sparse-set storage and transform propagation underneath. | `world` `ecs` `scene` | new (`world`); established |
| Procedural content | Over twenty primitives, paths and sweeps, extrusion and lathes, mesh operations, simplification and LOD chains, terrain, scattering, a triangle BVH; easing, curves, springs, tweens and noise. | `geom` `curve` | new |
| Particles and effects | Modular emitters, forces, collision, sub-emitters, trails and ribbons, effects saved as data, and a renderer for them. | `particles` | established, extended |
| Input | Keyboard, mouse and gamepads (Windows and Linux) mapped to named actions, with rebinding, players and a per-tick command. | `input` `event` | established, extended |
| Audio | Voices, 3D positioning, a bus graph with effects and ducking, synthesis, streaming and music; WAV files. | `audio` | established, extended |
| Assets and content | Model import (glTF 2.0 with skins and animation, OBJ, STL, PLY); image decoding (PNG, JPEG, WebP, TGA, BMP, HDR, OpenEXR, QOI, DDS and more) with mip chains and BC compression; asset loading with handles and hot reload; content-addressed packs. | `mesh` `image` `jpeg` `png` `assets` `asset` | new (`image`, `jpeg`, `assets`); established |
| Data | Save files with compression, checksums, atomic writes and migrations; CSV; JSON reading and writing; localisation with plural rules and formatting. | `save` `csv` `json` `l10n` | new (`save`, `csv`, `l10n`); established |
| Simulation core | Q47.16 fixed-point maths, a fixed-timestep loop over integer nanoseconds, seeded random streams, voxel volumes, input traces with record and replay, lockstep datagrams. | `fixed` `frame` `rng` `volume` `trace` `replay` `net` `snapshot` `jobs` | established |
| Application | The runner a game starts from: windowed, headless and capture modes, plugins, screens, pacing, record and replay. | `app` | new |

Not there yet: an editor; a scripting language (games are written in Rust); character
controllers and vehicles; 2D rigid-body dynamics; a finished path from an imported, skinned and
animated model to the screen (`renew-model` is work in progress, so import, animation and
rendering are joined by hand today); Ogg Vorbis audio; networking beyond inputs-only lockstep;
temporal anti-aliasing, MSAA in the scene renderer, light probes and compute passes;
right-to-left and complex-script text. Each crate's README lists its own gaps.

## Deterministic simulation

renew's simulation gives bit-identical state for the same source revision, toolchain, build
profile, seed and inputs. Lockstep multiplayer, replays and digest-based tests depend on this, and
four rules provide it:

- the simulation runs on a fixed timestep over integer nanoseconds, and the frame loop receives the
  clock from its caller instead of reading one;
- simulation arithmetic is Q47.16 fixed point, so floating-point modes and instruction selection
  cannot change a result;
- storage iterates in a defined order, so a rehash cannot reorder a system's work;
- randomness comes from seeded, explicit streams, with no thread-local state.

`renew determinism` runs a pinned set of simulations and writes the digests they produced:

```console
$ cargo run --bin renew -- determinism --emit windows.json
wrote 15 digests for windows/x86_64 to windows.json
```

```jsonc
{
  "schema_version": 1,
  "os": "windows",
  "arch": "x86_64",
  "toolchain": "rustc 1.100.1 (20ddd0171 2026-11-25)",
  "digests": {
    "chess/play-60/digest": "0x6bf0be22d95711ee",
    "cube/build-900/digest": "0xce632722e5698fa1",
    "cube/patrol-600/digest": "0x29559b5af5e634d2"
    // 12 more, in key order
  }
}
```

On every commit, CI writes this file on five targets (Windows, Linux and macOS on the desktop, an
Android emulator and an iOS simulator) and compares the targets with each other. A digest that
differs on any target fails the build. A digest compared only with a value committed to the
repository would show that one machine repeats itself, which is weaker evidence. The pinned set
covers the established samples (chess, cube, glide, leap, lockstep networking and the UI menu).
The newer simulation crates (`world`, `rigid`, `anim`, `nav`) follow the same rules, enforced by
lints, and are not in the pinned set yet.

Seven samples ship with the engine. The four simulation samples run headless and answer with a
digest:

```console
$ cargo run -p renew-sample-cube --bin cube
cube script=stand source=script ticks=600 digest=0xcbc2871e466a6bfc solids=5012 broken=0 placed=0 grounded=true

$ cargo run -p renew-sample-leap --bin leap
leap script=stand ticks=600 digest=0xd7058b85479adeb4 grounded=true wall=false

$ cargo run -p renew-sample-glide --bin glide -- --frames 600
renew-frame sample=glide seed=7 source=soar frames=600 ticks=600 dropped=0 score=3 alive=1 schedule_hash=0x55ce27c8dcb97c4d state_hash=0xe8f68645bf927702
```

The same command prints the same digest on every run and every supported operating system. Of
the other three samples, `hello_triangle` and `input_echo` open a window to exercise the renderer
and the input path, and `showcase` renders the pictures above. Its physics scene also runs
headless, and the capture run and the headless run end on the same digest, so drawing the scene
does not change the simulation.

```console
$ cargo run -p renew-sample-showcase --release -- --headless --ticks 192 -- --scene physics
renew-app name=showcase mode=headless ticks=192 frames=192 dropped=0 seed=0 digest=657036584b5b2a90
```

## Platforms

| Target | CI compiles | Test suite runs | Simulation digests match | Draws a frame |
|---|---|---|---|---|
| Windows, Linux, macOS | yes | yes | yes | yes |
| Android | yes, and lints | no, the pinned simulations only | yes, on an emulator | not yet in CI |
| iOS | yes, and lints | no, the pinned simulations only | yes, on a simulator | yes, on a simulator |

Graphics go through an internal interface backed by Vulkan 1.3 through
[`ash`](https://github.com/ash-rs/ash), with MoltenVK on Apple platforms. Windowing and input use
[`winit`](https://github.com/rust-windowing/winit). The rendering interface's public API names no
Vulkan type, so the backend can be replaced.

The mobile rows name the emulator or simulator CI used, because neither is a physical device. CI
does not draw an Android frame yet because the emulator supports Vulkan 1.2 and the renderer
requires 1.3.

## The renew command line

`cargo run --bin renew -- help` lists every command:

| Commands | What they cover |
|---|---|
| `build` `test` `bench` `lint` `check` | the workspace, with one canonical command each |
| `run` `record` `replay` | start a sample, capture the input it saw, play it back and compare |
| `determinism` | emit this target's digests, or compare several targets' |
| `asset-pack` `asset-inspect` `asset-import` `ui-compile` | content, built, imported and verified from the command line |
| `coverage` `modules` `doctor` `configure` | the state of the tree and the machine it is on |
| `new` `templates` | start a game project from a template |
| `compile` `project-test` `headless` `shot` | build, test, run headless and screenshot a game project, with summarised results |
| `doc` | crate list, one crate's README and API summary, or a search across them |
| `texture` `atlas` `font-bake` `navmesh-bake` `asset-info` `image-info` `audio-info` | process and inspect content files |

Every command accepts `--json` and answers with one document carrying a `schema_version`, so
scripts can rely on a stable format while the human-readable output is free to change. renew has
no editor; a future one would be one more client of these commands and APIs.

## Benchmarks

Measured with the engine's own suite ([`bench/suite`](bench/suite)) on an Intel Core i7-14700K (8 performance and 12 efficiency cores, 28 threads), 64 GB DDR at 3200 MT/s, Windows 11 Home 10.0.26300; rustc 1.100.1 (stable), cargo's bench profile (release optimisation settings). Criterion 0.8 with its default 100 samples per benchmark after a 3 s warm-up; each bench process was pinned to one performance core at high priority. Medians and the middle 50% (interquartile range) are computed from the raw per-iteration sample times. Run on 15 December 2026. The machine was in normal desktop use, with a 3D application running, and was not dedicated to benchmarking. Two unpinned runs the same night, at the default below-normal build priority, gave medians between 0.7 and 1.6 times these, so treat differences smaller than that as noise. Raw numbers: [`bench/suite/results/2026-12-15.json`](bench/suite/results/2026-12-15.json).

| Benchmark | What one iteration does | Median | Middle 50% |
|---|---|---|---|
| `rigid_step_100_boxes` | one 1/64 s step of 100 one-metre boxes resting in towers of four, sleeping off, 4 substeps | 391.4 µs | 389.8 µs to 393.7 µs |
| `rigid_step_400_boxes` | the same with 400 boxes | 1.73 ms | 1.71 ms to 1.76 ms |
| `rigid_step_chain_32_joints` | one step of a swinging chain of 32 bodies joined by spherical joints | 296.1 µs | 294.3 µs to 298.3 µs |
| `nav_astar_grid_256` | A* across a 256 x 256 grid with seven walls, corner to corner, 8-connected | 5.88 ms | 5.40 ms to 6.30 ms |
| `nav_jps_grid_256` | the same path by jump-point search | 204.7 µs | 195.6 µs to 216.6 µs |
| `nav_crowd_100_agents_x32_ticks ÷ 32` | one tick of 100 agents in two crossing streams on a 64 x 64 grid (32 ticks measured, divided by 32) | 95.6 µs | 87.9 µs to 100.3 µs |
| `nav_crowd_400_agents_x32_ticks ÷ 32` | the same with 400 agents | 568.8 µs | 530.7 µs to 608.2 µs |
| `anim_100_characters_60_joints` | one tick for 100 characters: sample two clips, blend, model space, skinning palette; 60 joints each | 712.8 µs | 688.2 µs to 757.5 µs |
| `anim_400_characters_60_joints` | the same for 400 characters | 3.08 ms | 3.02 ms to 3.20 ms |
| `canvas_record_2700_primitives` | record a 1920 x 1080 page of 900 rounded rectangles, 900 circles and 900 lines (CPU side only) | 125.1 µs | 112.8 µs to 131.3 µs |
| `font_layout_2000_chars` | lay out 2,000 characters at 18 px wrapped to 640 px, Arial (Windows 11) | 37.1 µs | 36.2 µs to 39.5 µs |
| `font_rasterize_glyph_32px` | rasterise one glyph ('g') at 32 px with anti-aliasing | 3.8 µs | 3.8 µs to 3.9 µs |
| `font_sdf_glyph_48px_spread_6` | build a signed distance field for one glyph at 48 px, spread 6 | 134.0 µs | 132.5 µs to 137.2 µs |
| `image_decode_1024/png` | decode a 1024 x 1024 RGBA PNG | 41.53 ms (101 MB/s) | 38.87 ms to 43.15 ms |
| `image_decode_1024/qoi` | decode the same picture as QOI | 7.33 ms (572 MB/s) | 6.90 ms to 7.74 ms |
| `image_decode_1024/tga_rle` | decode the same picture as run-length TGA | 4.34 ms (966 MB/s) | 4.24 ms to 4.48 ms |
| `image_mip_chain_1024` | build the full mip chain of the 1024 x 1024 picture | 20.02 ms | 17.83 ms to 22.77 ms |
| `image_resize_1024_to_512` | resize it to 512 x 512, bilinear | 24.92 ms | 23.97 ms to 27.72 ms |
| `audio_mix_1_voices_1024_frames` | mix one 1,024-frame stereo block at 48 kHz (21.3 ms of sound) with 1 voice | 20.2 µs | 18.2 µs to 22.7 µs |
| `audio_mix_16_voices_1024_frames` | the same block with 16 voices | 152.2 µs | 140.8 µs to 159.3 µs |
| `audio_mix_64_voices_1024_frames` | the same block with 64 voices, each resampled and panned | 511.6 µs | 491.2 µs to 554.2 µs |
| `ecs_iter_ordered_dense_4096` | iterate 4,096 components in defined order | 2.4 µs | 2.3 µs to 2.5 µs |
| `particle_update_4096` | step a pool of 4,096 particles | 8.6 µs | 8.6 µs to 8.8 µs |
| `ui_frame_1024` | one UI frame for a 1,024-widget tree | 8.4 µs | 8.3 µs to 8.7 µs |
| `sprite_pack_2048` | pack 2,048 sprite instances | 11.4 µs | 11.3 µs to 11.9 µs |
| `math_mat4_mul_chain_4096` | multiply a chain of 4,096 4x4 matrices | 20.1 µs | 19.6 µs to 20.8 µs |

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="bench/suite/results/medians-dark.svg">
  <img src="bench/suite/results/medians-light.svg" alt="Bar chart of the median times in the table above, on a logarithmic scale" width="820">
</picture>

Physics, navigation and animation compute in fixed point under the simulation rules, so their results are the same on every machine and only the time varies. The canvas row times command recording on the CPU. Run the suite with `cargo bench -p renew-bench`; the font benchmarks read the font file named by `RENEW_BENCH_FONT`.

### Scene rendering

The renderer's own stress scene, rendered offscreen at 1280 x 720: 10,000 cubes over 16 materials, 502 lights (490 visible after culling), a sun with cascaded shadows, a shadowed spot light and a shadowed point light, 100 glow billboards and fog. Each run averages 30 frames of CPU frame composition, submission and waiting for the GPU. Seven runs on the discrete GPU (NVIDIA GeForce RTX 5070; the engine picks a discrete adapter first), release build, on 17 December 2026 with the GPU otherwise idle (under 5% utilisation before each run): median 2.67 ms per frame, range 2.64 to 2.71 ms.

### Determinism run

Two runs of `renew determinism --emit` each wrote 15 digests for windows/x86_64 (rustc 1.100.1), and the two files are byte-identical (SHA-256 8787f498...1bc3). The digests quoted in the README match them. The showcase physics scene ends with digest 0x657036584b5b2a90 in two headless runs and in a capture run, so drawing the scene does not change the simulation. One machine can only show that runs repeat; agreement across platforms is what CI's five-target comparison checks.

## Rendering the showcase

[`samples/showcase`](samples/showcase) is one binary on the app framework with eight scenes: `hero`,
`toon`, `showroom`, `effects`, `cycle`, `wrecking`, `day` and `hud`. The model scenes use glTF
sample models that a script downloads and checks by SHA-256; they are not in the repository.

```sh
samples/showcase/fetch-assets.sh                     # or: pwsh samples/showcase/fetch-assets.ps1
cargo run -p renew-sample-showcase --release -- --shot hero.png --ticks 64 -- --scene hero
# a numbered frame sequence for a seamless 4-second loop
cargo run -p renew-sample-showcase --release -- --shot hero.png --tick-rate 50 --shot-every 1 --ticks 200 -- --scene hero --loop 4
# the physics scene without a GPU, ending with the world's digest
cargo run -p renew-sample-showcase --release -- --headless --ticks 256 -- --scene wrecking
```

Model credits and licences are in [samples/showcase/README.md](samples/showcase/README.md).

## The engine

Forty-nine engine crates, five of them core. Everything outside the core is optional and
removable, and CI proves it *one crate at a time*: forty-four configurations, each excluding one
optional crate and everything that depends on it, each one built and tested.
A forty-fifth builds the minimal core alone and checks that no optional crate reached its graph.

| Group | Crates |
|---|---|
| **Core** | `diag` logging and sinks · `event` the input vocabulary · `math` vectors, matrices, quaternions · `memory` arenas, pools, a counting allocator · `platform` the only doorway to the OS |
| **Simulation and runtime** | `world` *new* entities, queries, events, a 3D hierarchy and a schedule · `rigid` *new* rigid bodies, colliders and joints in fixed point · `anim` *new* skeletal animation, blending, state machines and IK · `nav` *new* path search, navigation meshes and crowds · `fixed` Q47.16 arithmetic · `frame` the fixed-timestep loop · `ecs` sparse-set storage · `scene` transform hierarchies · `physics2d` and `physics3d` · `volume` chunked voxels · `particles` · `ui` layout solved in fixed point · `input` actions, bindings and gamepads · `rng` · `jobs` |
| **Rendering** | `render` *new* the forward scene renderer · `post` *new* post-processing · `canvas` *new* 2D vector drawing · `font` *new* font parsing, rasterising and text layout · `geom` *new* procedural geometry · `curve` *new* easing, curves, springs and noise · `rhi` the GPU doorway · `render2d` sprites · `render3d` indexed geometry · `camera` views and projections · `snapshot` interpolation between ticks · `ui-render` |
| **Content and IO** | `assets` *new* loading, handles and hot reload · `image` *new* decoding, encoding and texture processing · `jpeg` *new* a JPEG decoder · `save` *new* save files · `csv` *new* tables · `l10n` *new* localised text · `asset` content-addressed packs · `png` reading and writing with no dependencies · `json` a reader for untrusted data, and a writer · `mesh` model import: glTF with skins and animation, OBJ, STL, PLY, and a cooked format · `model` *new* an imported glTF scene on screen: meshes, materials, textures, skeleton, clips and skinning · `audio` voices, 3D sound, buses, effects and streaming · `net` lockstep datagrams · `replay` record a run and play it back · `trace` the recorded-input file format |
| **Application** | `app` *new* the runner a game starts from: windowed, headless and capture modes, plugins and record/replay |

Twenty-seven of the 49 are published on [crates.io](https://crates.io/crates/renew-math)
at 0.1.1. `cargo run --bin renew -- modules` prints the live list with each crate's declared
maturity, read from its manifest. Maturity runs from `bootstrap` to `internal` to `stable`, and no
crate has reached `stable` yet.

## What CI checks on every commit

Every commit on `main` passes these checks. The test suite runs on all three desktop platforms;
the other checks run once, on Linux:

| Gate | What it enforces |
|---|---|
| Format and lints | `rustfmt`, and `clippy` with warnings denied |
| Tests | the workspace suite on Windows, Linux and macOS, plus a release build |
| Coverage | every line of engine code covered, or individually exempted with a written reason. The gate fails in both directions, so an exemption that becomes covered again is also an error |
| No panicking shortcuts | `unwrap`, `expect` and `panic` denied outside tests; `todo`, `unimplemented` and `dbg!` denied everywhere |
| `unsafe` denied by default | denied workspace-wide; four crates opt in (`memory`, `jobs`, `platform`, `rhi`), and every block must document the invariant that makes it sound |
| Module graph is a DAG | manifests are checked against the real dependency graph |
| Optional crates stay removable | one build and test per crate removed, plus the minimal core alone |
| Licenses and advisories | `cargo-deny` across the whole tree, dev-dependencies included |
| Determinism | five targets compared against each other |
| Sanitizers, Miri, fuzzing | on a schedule, against the parsers and the threaded code |

Performance claims in this repository come with numbers and the configuration that produced
them. The steady-state frame loop makes zero heap allocations through the engine's allocators,
counted in development builds.

Every reader of bytes the engine did not write follows [REFUSALS.md](REFUSALS.md): each way the
input can be wrong has its own named refusal carrying the numbers, a test that provokes it, and a
recorded corpus replayed on every merge. Two readers in the command-line tool do not meet that bar
yet, and REFUSALS.md names them.

## FAQ

**What is renew?**
renew is a free, open-source game engine written in Rust and licensed under Apache-2.0. Its
simulation is deterministic fixed point, its renderer uses Vulkan, and every capability can be
driven from a command line that answers in JSON or through its MCP server.

**Is renew free for commercial games?**
Yes. The Apache-2.0 license allows commercial use, modification and distribution, with no
royalties. It also carries an explicit patent grant.

**Is renew ready for a production game?**
No. It is in early development: APIs change between releases and no crate has reached `stable`
maturity. Today it suits experiments, prototypes, tools and simulations, and people who want to
follow or shape an engine early.

**How do I use renew with an AI coding assistant?**
Create the project with `renew new`, which writes an `AGENTS.md` for the assistant and a
`.mcp.json` for the MCP server. The assistant builds and tests with `cargo run --bin renew -- build`
and `-- test`, checks behaviour with `--headless --ticks N` by comparing the printed digest, and
checks pictures with `--shot out.png`. Every command takes `--json`. See
[Working with AI coding assistants](#working-with-ai-coding-assistants).

**Does renew have an MCP server?**
Yes. `renew-mcp`, in [`tools/mcp`](tools/mcp), speaks the Model Context Protocol over standard
input and output. Its tools cover project creation, build, test, headless runs, screenshots,
determinism checks, asset processing and the engine's documentation. Install it with
`cargo install --path tools/mcp` from a checkout; projects made with `renew new` register it in
their `.mcp.json`.

**How do I start a new game with renew?**
Run `cargo run --bin renew -- new my-game --template 3d` from an engine checkout. The templates are
`3d`, `2d`, `ui` and `headless`; `renew templates` lists them.

**What does "deterministic" mean in renew?**
Given the same source revision, toolchain, build profile, seed and input trace, the simulation
produces bit-identical state on every supported target. CI checks this on every commit by
comparing digests from five targets with each other. Rendering, audio and other presentation code
use floating point and are outside that guarantee.

**Why fixed point instead of floating point?**
Floating-point results can differ between compilers, instruction sets, optimisation settings and
maths libraries, which breaks lockstep multiplayer and replays. Q47.16 fixed point is integer
arithmetic, so it gives the same bits on every target.

**Which platforms does renew support?**
Windows, Linux and macOS run the full test suite. Android and iOS compile and pass the determinism
check on an emulator and a simulator respectively; see [Platforms](#platforms).

**Which graphics API does renew use?**
Vulkan 1.3, through an internal interface built on `ash`, with MoltenVK on Apple platforms.

**Does renew have an editor?**
No. Games are built in code and from the command line. A planned editor would be one more client
of the same public APIs.

**Does renew have a scripting language?**
No. Games are written in Rust.

**Can renew make 2D games?**
Yes, with sprites (`render2d`), the vector canvas, the UI framework and 2D collision detection
(`physics2d`). 2D rigid-body dynamics are not there yet.

**Does renew support multiplayer?**
Partly. It has an inputs-only lockstep datagram codec (`net`), and the deterministic simulation is
what lockstep and replays need. Snapshot and rollback networking are not there yet.

**How does renew compare with other Rust engines?**
renew is younger and smaller than established Rust engines. It differs in three choices: a
fixed-point simulation whose digests CI compares across platforms, a command line with JSON output
for every operation, and a crate graph where every optional crate can be removed. If you need a
large ecosystem or a visual editor today, choose an established engine.

**Can I use one crate without the rest of the engine?**
Yes. Each crate is an ordinary Rust library, and 27 of them are on crates.io. Outside the five core
crates, each one can be left out of a build.

**How fast is renew?**
On an Intel Core i7-14700K, one fixed-point physics step of 400 resting boxes takes 1.73 ms, an
animation tick for 100 characters of 60 joints takes 0.71 ms, and mixing 64 audio voices for a
21.3 ms block takes 0.51 ms (medians, one core). [Benchmarks](#benchmarks) has every number with
the machine, the method and the run-to-run variation.

**How do I report a bug or contribute?**
Open an issue on GitHub. [CONTRIBUTING.md](CONTRIBUTING.md) has the workflow and the bar a change
is held to.

## Contributing

Issues and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) has the workflow: a
change comes with its tests, its documentation and evidence that it works.

## License

[Apache-2.0](LICENSE). Contributions are accepted under the same license.

<div align="center">
<br>
<sub>Brand assets and usage guidelines: <a href="assets/brand/"><code>assets/brand/</code></a>.</sub>
</div>
