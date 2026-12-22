# Showcase

[Samples](../README.md) · [Scene selection](src/main.rs) · [App framework](../../crates/app/README.md)

The 0.3.0 showcase runs thirteen scenes. From the workspace root, simulate
a drive without a graphics device, then capture the same tick with a
Vulkan 1.3 device or compatible software driver. Neither command needs
external models.

```sh
cargo run -p renew-sample-showcase --release -- --headless --ticks 200 -- --scene drive
cargo run -p renew-sample-showcase --release -- --shot drive.png --ticks 200 --size 320x180 -- --scene drive
```

Compare the final `digest=` values. With the same seed, tick count, tick
rate and scene options, both modes should produce the same simulation
digest. The [gameplay sample](../gameplay/README.md) gives separate
histories for six subsystems.

## Choose a scene

Use `--headless` for [physics and wrecking](src/physics.rs),
[platformer](src/platformer.rs), [drive](src/drive.rs) or
[character](src/course.rs). The other scenes need a renderer.
The default scene is `day` at 64 ticks per second. The 3D scenes use
the scene renderer and post-processing stack. The platformer uses
[renew-render2d](../../crates/render2d/README.md).

| Scene | What it shows | Engine features |
|---|---|---|
| `hero` | A skinned, animated fox runs laps on a lawn at golden hour. | glTF import (`renew-mesh`), the model bridge (`renew-model`): meshes, material and texture on the GPU, the node hierarchy as a fixed-point `renew-anim` skeleton, the run clip sampled into a skinning palette every frame. Four sun shadow cascades, height fog, bloom, ambient occlusion, depth of field that follows the fox, ACES tone mapping. |
| `toon` | The same shot cel-shaded. | Two-band toon shading with rim light on the fox's own texture, ink outlines on the fox and the land, the post chain's depth-and-normal outline pass. |
| `showroom` | Five glTF sample models on glossy pedestals: a lantern, a boom box, a sci-fi helmet, a toy car, a corset on a stand. | Every map the files carry (base colour, metallic-roughness, normal, occlusion, emissive). A high-dynamic-range studio panorama generated in code is the sky the metals reflect and the source of the ambient light. Two spot lights, one with soft shadows. |
| `effects` | A fire in the garden's urn on a snowy night. | `renew-particles` inside the renderer's frame: fire, smoke, sparks, snowfall and two light ribbons, depth-tested against the scene. Fifty-one lights: 24 street lamps, 24 fireflies, two shadowed spot lights and the fire's flickering point light. The camera rides a closed Catmull-Rom path from `renew-camera`. |
| `cycle` | A whole day over the generated landscape. | The sun sets, 24 street lamps fade in with their glow and emissive glass, the moon crosses, the sun rises. Sky, fog, ambient light and bloom follow the sun. Terrain, road, kerbs, lane dashes and scattered trees come from `renew-geom`. |
| `wrecking` | A 785 kg ball on a 4.46 m rope swings through a brick wall. | `renew-rigid` in Q47.16 fixed point at 64 ticks a second: 62 bricks, a distance joint that can go slack, continuous collision on the ball. 256 ticks end with the same digest in capture mode and headless. |
| `day` | The generated landscape in afternoon light. | Chunked terrain, a road swept along a path, Poisson-disc trees and rocks, PBR and cel-shaded props, cascaded shadows, height fog, bloom, ambient occlusion, FXAA. |
| `night` | The landscape at night. | Fifty lights (24 lamps, 24 fireflies, two shadowed spots), emissive bulbs, additive glow billboards. |
| `hud` | A heads-up display over the 3D frame. | `renew-canvas`: gradient bars, a clipped minimap that draws the road, cooldown sweeps, a crosshair. |
| `physics` | A steel ball through a brick wall. | 62 bricks and a ball in fixed point; 192 ticks end with the same digest in capture mode and headless. |
| `platformer` | A pixel-art level at night: a runner pushes crates, jumps across plank platforms, crosses a rope bridge over a chasm of crystals, climbs a ruin past a beetle and runs through a crystal cave. | `renew-render2d` at 400 x 225, scaled up by whole pixels with a sub-pixel camera that follows the runner: tile layers and sprites with normal maps, 2D point lights (torches, lanterns, crystals, fireflies) with soft occluder shadows, negative lights that keep the moonlight out of the cave, four parallax layers. A `renew-tilemap` map auto-tiled from two 47-tile blob sets; its outlines and one-way platforms become `renew-rigid2d` chains and boxes. The runner is the 2D character mover on a script of runs and jumps; it pushes crates and its weight sags a bridge of fifteen planks on revolute joints. Two creatures share one `renew-ai` behaviour tree: patrol, notice the runner, alert, chase. All art is drawn in code. |
| `drive` | A buggy does a burnout, launches and slides through the bends of the landscape's road; with `--pad` it slides round and round a cone on a skid pad beside the road. | `renew-vehicle`: a 1050 kg rear-drive buggy with magic-formula tyres, a five-speed gearbox, a locked rear axle and 0.38 m of suspension travel, driven by an autopilot (pure pursuit, speed planned from the road's curvature). Coil-over springs and wishbones stretch every frame and the front wheels steer. Smoke (`renew-particles`) and skid-mark ribbons follow each wheel's skid reading. The terrain is a height field and the road a triangle mesh in the `renew-rigid` world. A trackside camera hands over to a `renew-camera` chase rig; `--camera bend` holds a still camera on the first slide (marks and smoke fade there, so the loop closes) and `--camera cut` cuts from the chase to it. On the pad the driver holds the tail 29 degrees out with the throttle (a PI loop on the slip angle) and the circle with the steering (tracking the turning rate the circle wants); once settled, at 50 ticks a second, every lap takes 5.08 s. A still camera with a long lens watches the whole circle; `--camera sweep` swings it round the cone and back over three laps. |
| `character` | A wooden mannequin runs a course: stairs, a shuttle platform over a gap, a ramp, two crates to push, a hurdle. | `renew-character`: the kinematic controller and its movement layer over the `renew-rigid` world. Eight 0.2 m steps, a kinematic shuttle moved by `set_kinematic_target`, a 22 degree ramp, 30 kg crates. The figure is posed from the controller every frame: stride from distance walked, two-bone leg IK onto the floor, lean, landing dip, arms forward while pushing. A follow camera on critically damped springs; `--camera stairs` holds a still camera on the stairs. A warm low sun with crisp shadows and ACES tone mapping. |

## The sample models

`hero`, `toon` and `showroom` use models from the
[Khronos glTF Sample Assets](https://github.com/KhronosGroup/glTF-Sample-Assets). They are not in
this repository. Fetch them once using either script (about 70 MB).

```sh
bash samples/showcase/fetch-assets.sh
```

```powershell
pwsh samples/showcase/fetch-assets.ps1
```

Each script downloads the files listed in [`assets.lock`](assets.lock) from one pinned commit into
`samples/showcase/assets/` (ignored by git) and checks each file's SHA-256. A run reads them from
there, or from `--assets DIR`. They go through the engine's glTF importer, which treats them as
untrusted bytes.

| Model | Author | Licence |
|---|---|---|
| [Fox](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/Fox) | Model: PixelMannen (CC0 1.0). Rigging and animation: &copy; 2014 tomkranis (CC BY 4.0). glTF conversion: &copy; 2017 @AsoboStudio and @scurest (CC BY 4.0). | Model CC0 1.0; rigging, animation and conversion CC BY 4.0 |
| [SciFi Helmet](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/SciFiHelmet) | Michael Pavlovic; glTF conversion: Norbert Nopper | CC0 1.0 |
| [Lantern](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/Lantern) | sbtron, © 2017 Microsoft | CC0 1.0 |
| [Boom Box](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/BoomBox) | Microsoft | CC0 1.0 |
| [Toy Car](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/ToyCar) | Car model: Guido Odendahl. Extensions and scene: Eric Chadwick. | CC0 1.0 |
| [Corset](https://github.com/KhronosGroup/glTF-Sample-Assets/tree/6927e3f720516e33929f0361d564a2c075f4b3d2/Models/Corset) | Microsoft, © 2017 UX3D | CC0 1.0 |

Each model's `LICENSE.md` is fetched with it. The renders of the Fox are adapted material under
CC BY 4.0: [licence text](https://creativecommons.org/licenses/by/4.0/).

## Running it

Cargo consumes options before the first `--`. The app reads `--shot`,
`--shot-every`, `--ticks`, `--tick-rate` and `--size` before the next
separator. Scene options follow it. To open a window instead of writing
images, enable the `renew-app/window` feature.

```sh
cargo run -p renew-sample-showcase --release --features renew-app/window -- --frames 300 -- --scene day
```

| Scene options | Available cameras |
|---|---|
| `--scene drive` | `--camera chase` (default), `bend` or `cut` |
| `--scene drive --pad` | `--camera still` (default) or `sweep` |
| `--scene character` | `--camera follow` (default) or `stairs` |

More capture and simulation examples follow. Fetch the [sample models](#the-sample-models)
before running either `hero` command.

```sh
# one picture: the frame after 64 ticks
cargo run -p renew-sample-showcase --release -- --shot hero.png --ticks 64 -- --scene hero
# one seamless loop: 4 seconds at 50 frames a second, hero_00000.png to hero_00199.png
cargo run -p renew-sample-showcase --release -- --shot hero.png --tick-rate 50 --shot-every 1 --ticks 200 -- --scene hero --loop 4
# the physics scenes without a GPU print the same digest as a capture run
cargo run -p renew-sample-showcase --release -- --headless --ticks 256 -- --scene wrecking
# so do the platformer, drive and character scenes
cargo run -p renew-sample-showcase --release -- --headless --tick-rate 50 --ticks 400 -- --scene platformer
```

`--loop` sets the period of `hero`, `toon`, `showroom`, `effects` and `cycle`. Everything in those
scenes moves on that period: the fox runs a whole number of strides per lap and one lap per period,
the exhibits turn and return, the camera path closes. The frames of one period therefore loop
without a seam. Particles do not repeat, so the `effects` loop cross-fades the frames after one
period into its first frames. `--steady` holds the camera still, in the physics scenes too.
`platformer`, `drive` and `character` play once from the first tick and ignore `--loop`. Their
loops do not fade. `drive --pad` circles a cone: once the slide has settled every lap is the
same, the tyre smoke is drawn from the same random numbers each lap (two smoke emitters a wheel
take turns, the idle one restarted with the same seed every 5.08 s) and the skid marks last
exactly two laps, so one lap's frames loop. `drive --camera bend` and `character --camera stairs`
hold a still camera on a stretch the car or the figure enters and leaves, so the last frame leads
into the first; the platformer's loop cuts back to an earlier moment; the character lap ends on
the shot it opens with. Their timings are in seconds, so they play the same at any tick rate; the
simulation, and so the digest, depends on the rate. Their digests change whenever the physics
crates do, so none is pinned here.

## The committed media

| File | Frames | Size |
|---|---|---|
| `hero.gif` | `--loop 4 --steady`, 200 frames at 50 a second, shown at 25 | 1.8 MB |
| `toon.gif` | `--loop 4 --steady`, the same | 1.0 MB |
| `showroom.gif` | `--loop 5 --steady`, 250 frames, shown at 20 a second | 4.5 MB |
| `effects.gif` | `--tick-rate 50 --shot-every 3 --ticks 270 -- --loop 3 --steady`: 33 frames to light the fire, 50 for the loop at 16.7 a second, the 5 after them faded into the loop's last frames; 720 wide | 3.9 MB |
| `cycle.gif` | `--loop 6 --steady --shot-every 2`, 150 frames, shown at 12.5 a second | 4.5 MB |
| `wrecking.gif` | `--shot-every 2 --ticks 280 -- --steady`, 128 frames at 32 a second, shown at 25; the 12 after them faded into the loop's last frames, under a still camera | 3.1 MB |
| `platformer.gif` | `--size 800x450 --tick-rate 60 --shot-every 3 --ticks 360`, frames 40 to 119 (80 at 20 a second), from the crates to the bridge; the loop cuts back to the start, no blend; 96 colours, no dither | 4.0 MB |
| `drive.gif` | `--size 1280x720 --tick-rate 50 --shot-every 2 --ticks 3400 -- --pad`, frames 1554 to 1680: one lap, 127 at 25 a second, once the slide has settled; the frame after the last is the first, so the loop has no seam and no blend; 680 wide in 192 colours | 3.8 MB |
| `character.gif` | `--size 1280x720 --tick-rate 50 --shot-every 2 --ticks 166 -- --camera stairs`, 83 frames at 25 a second, started at frame 15; the frame after the last is the first, so the loop has no seam and no blend | 1.1 MB |
| `day.webp`, `hud.webp` | 1280 x 720 stills at tick 64 | 0.1 MB |

The GIFs use ffmpeg (`palettegen` and `paletteuse`). Most are 800 pixels wide with an
ordered dither. The table lists exceptions, including the undithered platformer.
Where a loop needs a fade, it sits at the end under a still
camera, never on the first frame. The website's MP4 (H.264) and WebM (VP9) clips are encoded
at 1280 x 720 and 50 frames a second (64 for `wrecking`). The
[showcase page](https://renew-engine.github.io/renew/showcase.html) lists each capture command.

The model scenes view the world through a mirrored view matrix. The engine's projection puts world
+X on the left of the picture when looking down -Z; the extra mirror restores the usual layout, so
the lettering on the boom box reads the right way round.

## Contract

- The sample reads the sample models and nothing else from disk, and writes only what the app
  framework's flags ask for.
- The five headless scenes use fixed-point simulation. Rendering and cameras
  can use floating point. The other scenes report a zero digest.
- Keep the inputs and camera settings fixed to reproduce the shot. Compare simulation
  digests across runs. Pixel values can vary with the graphics driver.

The `[package.metadata.renew]` table in [Cargo.toml](Cargo.toml) is authoritative for manifest
metadata.
