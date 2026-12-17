# showcase

The pictures and loops on the engine's front page and website, made by the engine. One binary on
the app framework (`renew-app`) renders every scene headless through capture mode. The scene
renderer and its post-processing chain draw the 3D frame; particle effects and the 2D canvas draw
into the same submission.

| Scene | What it shows | Engine features |
|---|---|---|
| `hero` | A skinned, animated fox runs laps on a lawn at golden hour. | glTF import (`renew-mesh`), the model bridge (`renew-model`): meshes, material and texture on the GPU, the node hierarchy as a fixed-point `renew-anim` skeleton, the run clip sampled into a skinning palette every frame. Four sun shadow cascades, height fog, bloom, ambient occlusion, depth of field that follows the fox, ACES tone mapping. |
| `toon` | The same shot cel-shaded. | Two-band toon shading with rim light on the fox's own texture, ink outlines on the fox and the land, the post chain's depth-and-normal outline pass. |
| `showroom` | Five glTF sample models on glossy pedestals: a lantern, a boom box, a sci-fi helmet, a toy car, a corset on a stand. | Every map the files carry (base colour, metallic-roughness, normal, occlusion, emissive). A high-dynamic-range studio panorama generated in code is the sky the metals reflect and the source of the ambient light. Two spot lights, one with soft shadows. |
| `effects` | A fire in the garden's urn on a snowy night. | `renew-particles` inside the renderer's frame: fire, smoke, sparks, snowfall and two light ribbons, depth-tested against the scene. Fifty-one lights: 24 street lamps, 24 fireflies, two shadowed spot lights and the fire's flickering point light. The camera rides a closed Catmull-Rom path from `renew-camera`. |
| `cycle` | A whole day over the generated landscape. | The sun sets, 24 street lamps fade in with their glow and emissive glass, the moon crosses, the sun rises. Sky, fog, ambient light and bloom follow the sun. Terrain, road, kerbs, lane dashes and scattered trees come from `renew-geom`. |
| `wrecking` | A 785 kg ball on a 4.46 m rope swings through a brick wall. | `renew-rigid` in Q47.16 fixed point at 64 ticks a second: 62 bricks, a distance joint that can go slack, continuous collision on the ball. 256 ticks end with digest `287cc8b495be1624`, in capture mode and headless. |
| `day` | The generated landscape in afternoon light. | Chunked terrain, a road swept along a path, Poisson-disc trees and rocks, PBR and cel-shaded props, cascaded shadows, height fog, bloom, ambient occlusion, FXAA. |
| `night` | The landscape at night. | Fifty lights (24 lamps, 24 fireflies, two shadowed spots), emissive bulbs, additive glow billboards. |
| `hud` | A heads-up display over the 3D frame. | `renew-canvas`: gradient bars, a clipped minimap that draws the road, cooldown sweeps, a crosshair. |
| `physics` | A steel ball through a brick wall. | 62 bricks and a ball in fixed point; 192 ticks end with digest `657036584b5b2a90`. |

## The sample models

`hero`, `toon` and `showroom` use models from the
[Khronos glTF Sample Assets](https://github.com/KhronosGroup/glTF-Sample-Assets). They are not in
this repository. Fetch them once (about 70 MB):

```sh
samples/showcase/fetch-assets.sh          # or: pwsh samples/showcase/fetch-assets.ps1
```

The script downloads the files listed in [`assets.lock`](assets.lock) from one pinned commit into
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

Flags before `--` belong to the app framework (`--shot`, `--shot-every`, `--ticks`, `--tick-rate`,
`--size`); flags after it belong to the sample (`--scene`, `--loop SECONDS`, `--steady`,
`--assets DIR`). Rendering needs a GPU with Vulkan 1.3.

```sh
# one picture: the frame after 64 ticks
cargo run -p renew-sample-showcase --release -- --shot hero.png --ticks 64 -- --scene hero
# one seamless loop: 4 seconds at 50 frames a second, hero_00000.png to hero_00199.png
cargo run -p renew-sample-showcase --release -- --shot hero.png --tick-rate 50 --shot-every 1 --ticks 200 -- --scene hero --loop 4
# the physics scenes without a GPU print the same digest as a capture run
cargo run -p renew-sample-showcase --release -- --headless --ticks 256 -- --scene wrecking
```

`--loop` sets the period of `hero`, `toon`, `showroom`, `effects` and `cycle`. Everything in those
scenes moves on that period: the fox runs a whole number of strides per lap and one lap per period,
the exhibits turn and return, the camera path closes. The frames of one period therefore loop
without a seam. Particles do not repeat, so the `effects` loop cross-fades the frames after one
period into its first frames. `--steady` holds the camera still.

## The committed media

| File | Frames | Size |
|---|---|---|
| `hero.gif` | `--loop 4 --steady`, 200 frames at 50 a second, shown at 25 | 1.8 MB |
| `toon.gif` | `--loop 4 --steady`, the same | 1.0 MB |
| `showroom.gif` | `--loop 5 --steady`, 250 frames, shown at 20 a second | 4.5 MB |
| `effects.gif` | `--loop 4 --steady`, 330 frames: 100 to light the fire, 200 for the loop, 30 cross-faded into its start; shown at 20 a second | 5.0 MB |
| `cycle.gif` | `--loop 6 --steady --shot-every 2`, 150 frames, shown at 12.5 a second | 4.5 MB |
| `wrecking.gif` | `--ticks 256 --shot-every 2`, 128 frames at 32 a second, the last 16 cross-faded into the first; shown at 25 | 4.3 MB |
| `day.webp`, `hud.webp` | 1280 x 720 stills at tick 64 | 0.1 MB |

The GIFs are 800 pixels wide with an ordered dither, encoded with ffmpeg (`palettegen` and
`paletteuse`). The website's MP4 (H.264) and WebM (VP9) loops come from the same scenes rendered
without `--steady`, at 1280 x 720 and 50 frames a second (64 for `wrecking`), with the periods the
site lists beside each video.

The model scenes view the world through a mirrored view matrix. The engine's projection puts world
+X on the left of the picture when looking down -Z; the extra mirror restores the usual layout, so
the lettering on the boom box reads the right way round.

## Contract

- The sample reads the sample models and nothing else from disk, and writes only what the app
  framework's flags ask for.
- The physics scenes' simulation uses fixed point only; floats appear when poses go to the
  renderer. The other scenes have no simulation state, so their digest is zero.
- Every scene is a function of the tick count, so a given `--ticks` always frames the same picture.
  Pictures are not compared bit for bit: rendering is outside the engine's determinism guarantee.

The `[package.metadata.renew]` table in [Cargo.toml](Cargo.toml) is authoritative for manifest
metadata.
