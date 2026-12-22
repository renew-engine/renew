<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/renew-banner-wide.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/renew-banner-wide-light.svg">
  <img src="assets/brand/renew-banner-wide.svg" alt="renew, an open-source game engine in Rust" width="820">
</picture>

<br>
<br>

[![CI](https://github.com/renew-engine/renew/actions/workflows/ci.yml/badge.svg)](https://github.com/renew-engine/renew/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/renew-engine/renew)](https://github.com/renew-engine/renew/releases/latest) [![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE) [![Rust](https://img.shields.io/badge/rust-1.97%2B-orange)](Cargo.toml) [![renew-math on crates.io](https://img.shields.io/crates/v/renew-math?label=renew-math)](https://crates.io/crates/renew-math)

**[Showcase](#showcase)**&nbsp; · &nbsp;**[Quick start](#quick-start)**&nbsp; · &nbsp;**[Crates](crates)**&nbsp; · &nbsp;**[Features](#features)**&nbsp; · &nbsp;**[AI assistants](#working-with-ai-coding-assistants)**&nbsp; · &nbsp;**[Benchmarks](#benchmarks)**&nbsp; · &nbsp;**[FAQ](#faq)**&nbsp; · &nbsp;**[Website](https://renew-engine.github.io/renew/)**

</div>

---

**renew is an open-source Rust game engine for 2D and 3D games.** It combines deterministic
fixed-point simulation with Vulkan rendering. Run a game in a window, replay inputs without a
GPU or capture a frame from the command line. The CLI returns JSON for scripts, and an MCP
server connects game projects to coding assistants.

**[Download 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0)** · [Release notes](RELEASES.md) · [Run a sample](samples) · [Developer tools](tools)

The gameplay release adds 2D rigid bodies, tile maps, behaviour trees, character movement,
vehicles and two audio decoders. Try the [platformer, driving and character scenes](samples/showcase)
or compare [six gameplay histories](samples/gameplay) without a GPU.

| Topic | Details |
|---|---|
| License | Apache-2.0: free for commercial games, no royalties |
| Language | Rust (edition 2024, stable 1.97 or newer); games are written in Rust |
| Simulation | Q47.16 fixed point on a fixed timestep; same build, seed and inputs give bit-identical state, checked across five targets in CI |
| Graphics | Vulkan 1.3, MoltenVK on macOS; forward+ HDR, PBR, shadows, post-processing |
| Features | rendering, physics, animation, navigation, UI, audio, input, assets, saves, procedural geometry |
| Tooling | the `renew` CLI (`--json` on every command), the `renew-mcp` MCP server, project templates with `AGENTS.md` |
| Platforms | Windows, Linux and macOS; the simulation also runs on Android and iOS |
| Workflow | Write games in Rust and use the CLI to build, test and capture frames |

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

These commands pin [0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) so you can
repeat the examples. APIs can change between releases. Review the [changes](RELEASES.md) when upgrading.

You need stable [Rust](https://rustup.rs) 1.97 or newer. The gameplay sample needs no GPU.
Rendering needs a GPU with Vulkan 1.3 (MoltenVK on macOS). On Linux, opening a window or playing
sound also needs the usual desktop development packages.

```sh
git clone --branch v0.3.0 --depth 1 https://github.com/renew-engine/renew
cd renew
cargo run --locked -p renew-sample-gameplay
```

The last command prints six digests as JSON. Run it twice with the same build to compare results.
To build and test the workspace, run

```sh
cargo run --bin renew -- build
cargo run --bin renew -- test
```

Try the [samples](samples) with or without a window.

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

Start a game of your own from a [template](tools/cli/templates) (`3d`, `2d`, `ui` or `headless`).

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
the screen. The CLI can build a project, run a simulation and return machine-readable results.
The *AI-first* label on the banner refers to these tools. For in-game decision making,
see [renew-ai](crates/ai/README.md).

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

All engine crates are covered by the [removability checks](#the-engine). The [release notes](RELEASES.md)
list changes by version.

| Area | What exists | Crates |
|---|---|---|
| Rendering | Forward+ HDR renderer over Vulkan: metallic-roughness PBR and a cel model with outlines; a sun with cascaded shadows; point and spot lights with optional shadows; sky, fog, GPU skinning, instancing, billboards, debug drawing, render targets and extra views. Lit 2D sprites and tiles, normal maps, parallax layers and shadows. | `render` `rhi` `render2d` `render3d` `camera` |
| Post-processing | Exposure, bloom, light streaks, tone mapping, grading and LUTs, vignette, grain, FXAA, sharpening, ambient occlusion, ink outlines, fog, depth of field, motion blur, stylised looks. | `post` |
| 2D, UI and text | A GPU vector canvas (shapes, gradients, images, text, clipping); a UI framework with flex, grid and anchor layout, themes, a widget set and gamepad navigation; TrueType and OpenType fonts with distance-field text and layout. | `canvas` `ui` `ui-render` `font` |
| Physics | Fixed-point 3D rigid bodies: eight collider shapes, joints including a driven six-axis joint, queries, events, continuous collision. 2D rigid bodies, joints, continuous collision and a character mover. | `rigid` `rigid2d` `physics2d` `physics3d` |
| Movement | Character movement over stairs, slopes and moving platforms. Vehicles with suspension, tyre forces, gears and differentials. | `character` `vehicle` |
| Tile maps | Terrain painting, animated tiles, collision geometry and imports from Tiled and LDtk. | `tilemap` `tilemap-import` |
| Decision making | Behaviour trees, utility selection, hierarchical state machines, goal planning, perception and group coordination. | `ai` |
| Animation | Fixed-point skeletal animation: clips, blending, layers, a state-machine graph, inverse kinematics, physics hand-over, retargeting. | `anim` |
| Navigation and AI movement | A*, jump-point search, flow fields, waypoint graphs, navigation-mesh baking and crowds with local avoidance, all deterministic. | `nav` |
| Gameplay objects | A world of entities and components with queries, change detection, events, a 3D hierarchy and an ordered schedule; sparse-set storage and transform propagation underneath. | `world` `ecs` `scene` |
| Procedural content | Over twenty primitives, paths and sweeps, extrusion and lathes, mesh operations, simplification and LOD chains, terrain, scattering, a triangle BVH; easing, curves, springs, tweens and noise. | `geom` `curve` |
| Particles and effects | Modular emitters, forces, collision, sub-emitters, trails and ribbons, effects saved as data, and a renderer for them. | `particles` |
| Input | Keyboard, mouse and gamepads (Windows and Linux) mapped to named actions, with rebinding, players and a per-tick command. | `input` `event` |
| Audio | Voices, 3D positioning, a bus graph with effects and ducking, synthesis, streaming and music. WAV, Ogg Vorbis and MP3 decoding. | `audio` `vorbis` `mp3` |
| Assets and content | Model import (glTF 2.0 with skins and animation, OBJ, STL, PLY); image decoding (PNG, JPEG, WebP, TGA, BMP, HDR, OpenEXR, QOI, DDS and more) with mip chains and BC compression; asset loading with handles and hot reload; content-addressed packs. | `mesh` `image` `jpeg` `png` `assets` `asset` |
| Data | Save files with compression, checksums, atomic writes and migrations; CSV; JSON reading and writing; localisation with plural rules and formatting. | `save` `csv` `json` `l10n` |
| Simulation core | Q47.16 fixed-point maths, a fixed-timestep loop over integer nanoseconds, seeded random streams, voxel volumes, input traces with record and replay. | `fixed` `frame` `rng` `volume` `trace` `replay` `jobs` |
| Networking | Lockstep, client and server connections, delta replication, snapshot interpolation, prediction, reconciliation and rollback. | `net` `snapshot` |
| Application | The runner a game starts from: windowed, headless and capture modes, plugins, screens, pacing, record and replay. | `app` |

Games are written in Rust. The engine has no editor or scripting language yet. Rendering gaps
include temporal anti-aliasing, light probes and compute passes. Text layout does not yet support
right-to-left or complex scripts. Each crate's README lists its own limits.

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
wrote 21 digests for windows/x86_64 to windows.json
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
    // 18 more, in key order
  }
}
```

On pull requests and pushes to `main`, CI writes this file on five targets (Windows, Linux and macOS on the desktop, an
Android emulator and an iOS simulator) and compares the targets with each other. A digest that
differs on any target fails the build. A digest compared only with a value committed to the
repository would show that one machine repeats itself, which is weaker evidence. The pinned set
covers chess, cube, glide, leap, lockstep networking, the UI menu and [gameplay](samples/gameplay).
Gameplay adds six histories for 2D and 3D rigid bodies, character movement, driving, tile editing
and group decisions. Each history includes every tick. The `world`, `anim` and `nav` crates
have separate tests and no dedicated digest in this comparison.

Eight samples ship with the engine. These three examples run without a GPU and report simulation state.

```console
$ cargo run -p renew-sample-cube --bin cube
cube script=stand source=script ticks=600 digest=0xcbc2871e466a6bfc solids=5012 broken=0 placed=0 grounded=true

$ cargo run -p renew-sample-leap --bin leap
leap script=stand ticks=600 digest=0xd7058b85479adeb4 grounded=true wall=false

$ cargo run -p renew-sample-glide --bin glide -- --frames 600
renew-frame sample=glide seed=7 source=soar frames=600 ticks=600 dropped=0 score=3 alive=1 schedule_hash=0x55ce27c8dcb97c4d state_hash=0xe8f68645bf927702
```

Run `cargo run -p renew-sample-gameplay` to print the six gameplay digests as JSON.
`hello_triangle` and `input_echo` exercise the renderer and input path.
The `showcase` scenes above support capture. The platformer, driving, character and rigid-body
scenes can also run without a GPU.

```sh
cargo run -p renew-sample-showcase --release -- --headless --ticks 192 -- --scene physics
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

Physics, navigation and animation compute in fixed point under the simulation rules, so the timings measure reproducible workloads. The canvas row times command recording on the CPU. Run the suite with `cargo bench -p renew-bench`; the font benchmarks read the font file named by `RENEW_BENCH_FONT`.

### Scene rendering

The renderer's own stress scene, rendered offscreen at 1280 x 720: 10,000 cubes over 16 materials, 502 lights (490 visible after culling), a sun with cascaded shadows, a shadowed spot light and a shadowed point light, 100 glow billboards and fog. Each run averages 30 frames of CPU frame composition, submission and waiting for the GPU. On 22 December 2026, 14 release runs on an NVIDIA GeForce RTX 5070 had a median of 4.17 ms per frame and a range of 3.19 to 5.01 ms. GPU utilisation was below 5% before each run. Builds and tests were running on the CPU, so these timings include desktop workload variation.

### Determinism run

To compare two local runs, write a report for each with `renew determinism --emit FILE`.
The CI comparison checks the same set of digests across five targets. It fails on a missing
digest, a different toolchain or a disagreement between targets.

## Rendering the showcase

[`samples/showcase`](samples/showcase) runs thirteen scenes. The platformer, driving and
character scenes generate all their art in code. The `hero`, `toon` and `showroom` scenes
need glTF models that the asset script downloads and verifies with SHA-256. The remaining
scenes are `effects`, `cycle`, `wrecking`, `physics`, `day`, `night` and `hud`.

```sh
# the platformer needs no external assets
cargo run -p renew-sample-showcase --release -- --shot level.png --ticks 200 -- --scene platformer
# download the models for the following shots
samples/showcase/fetch-assets.sh                     # or: pwsh samples/showcase/fetch-assets.ps1
cargo run -p renew-sample-showcase --release -- --shot hero.png --ticks 64 -- --scene hero
# a numbered frame sequence for a seamless 4-second loop
cargo run -p renew-sample-showcase --release -- --shot hero.png --tick-rate 50 --shot-every 1 --ticks 200 -- --scene hero --loop 4
# the physics scene without a GPU, ending with the world's digest
cargo run -p renew-sample-showcase --release -- --headless --ticks 256 -- --scene wrecking
```

Model credits and licences are in [samples/showcase/README.md](samples/showcase/README.md).

## The engine

The [crate guide](crates) lists all 57 libraries by task, with links to their APIs and examples.
Five form the [core](crates/core). CI builds and tests 52 configurations that each remove one
optional crate and its dependents. Configuration 53 builds the minimal core alone. CI also checks
headless configurations.

| Group | Crates |
|---|---|
| **Core** | `diag` logging and sinks · `event` the input vocabulary · `math` vectors, matrices, quaternions · `memory` arenas, pools, a counting allocator · `platform` the only doorway to the OS |
| **Simulation and runtime** | `world` entities, queries, events, a 3D hierarchy and a schedule · `rigid` rigid bodies, colliders and joints in fixed point · `anim` skeletal animation, blending, state machines and IK · `nav` path search, navigation meshes and crowds · `fixed` Q47.16 arithmetic · `frame` the fixed-timestep loop · `ecs` sparse-set storage · `scene` transform hierarchies · `physics2d` and `physics3d` · `volume` chunked voxels · `particles` · `ui` layout solved in fixed point · `input` actions, bindings and gamepads · `rng` · `jobs` |
| **Gameplay** | `ai` decision making · `character` walking and jumping · `vehicle` driving · `rigid2d` 2D dynamics · `tilemap` tile worlds · `tilemap-import` Tiled and LDtk readers |
| **Rendering** | `render` the forward scene renderer · `post` post-processing · `canvas` 2D vector drawing · `font` font parsing, rasterising and text layout · `geom` procedural geometry · `curve` easing, curves, springs and noise · `rhi` the GPU doorway · `render2d` sprites, lighting and tiles · `render3d` indexed geometry · `camera` views and projections · `snapshot` interpolation between ticks · `ui-render` |
| **Content and IO** | `assets` loading, handles and hot reload · `image` decoding, encoding and texture processing · `jpeg` a JPEG decoder · `save` save files · `csv` tables · `l10n` localised text · `asset` content-addressed packs · `png` reading and writing with no dependencies · `json` a reader for untrusted data, and a writer · `mesh` model import: glTF with skins and animation, OBJ, STL, PLY, and a cooked format · `model` an imported glTF scene on screen: meshes, materials, textures, skeleton, clips and skinning · `audio` voices, 3D sound, buses, effects and streaming · `vorbis` and `mp3` decoding · `net` lockstep, replication, prediction and rollback · `replay` record a run and play it back · `trace` the recorded-input file format |
| **Application** | `app` the runner a game starts from: windowed, headless and capture modes, plugins and record/replay |

`cargo run --bin renew -- modules` prints the live list with each crate's declared
maturity, read from its manifest. Maturity runs from `bootstrap` to `internal` to `stable`, and no
crate has reached `stable` yet.

## What CI checks

Pull requests and pushes to `main` run the test suite on all three desktop platforms.
The other checks use the platforms listed below or run on Linux.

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
| Determinism | 21 simulation digests compared across five targets |

Performance claims in this repository come with numbers and the configuration that produced
them. The steady-state frame loop makes zero heap allocations through the engine's allocators,
counted in development builds.

[REFUSALS.md](REFUSALS.md) describes how readers report malformed input, which errors tests
exercise and which formats have recorded fuzz corpora. The new tile map, MP3 and Vorbis
readers have malformed-input tests and do not yet have dedicated fuzz targets.

## FAQ

**What is renew?**
renew is a free, open-source game engine written in Rust and licensed under Apache-2.0. Its
simulation is deterministic fixed point, its renderer uses Vulkan, and every capability can be
driven from a command line that answers in JSON or through its MCP server.

**Is renew free for commercial games?**
Yes. The Apache-2.0 license allows commercial use, modification and distribution, with no
royalties. It also carries an explicit patent grant.

**What should I check before shipping a game?**
You can build playable 2D and 3D games with renew. Pin 0.3.0 and test your game on each target
before shipping. APIs can change between releases. Check frame times, long replay sessions,
save compatibility and packaging on real devices. Multiplayer games need their own transport
security.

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
produces bit-identical state on every supported target. CI checks this on pull requests and pushes to `main` by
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
Yes. The [platformer](samples/showcase/README.md) combines lit sprites and tiles, 2D rigid bodies,
a character mover, a jointed bridge and behaviour trees. Maps can be built in Rust or imported from Tiled and LDtk.

**Does renew support multiplayer?**
Yes. [renew-net](crates/net/README.md) supports lockstep, state replication, client prediction,
server reconciliation and rollback. Games supply their own transport integration and state formats.
Use trusted peers or add authentication and encryption at the transport layer.

**When is renew a good fit?**
Use renew when you want to write games in Rust, replay inputs in CI or compare simulation
results without a GPU. The 2D platformer uses tile maps, lighting and behaviour trees. The 3D
driving sample combines suspension, tyre forces and steering. The workflow is code-first and
has no visual editor.

**Can I use one crate without the rest of the engine?**
Yes. Pick a [library](crates) and copy its dependency entry into your `Cargo.toml`.
For example, `renew-fixed` provides fixed-point arithmetic without a renderer or a window.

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
