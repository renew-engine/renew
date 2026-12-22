# Getting started with renew

renew is a free, open-source game engine in Rust with a deterministic fixed-point simulation. A game
is a type that implements `renew_app::Game`; the application framework (`renew-app`) owns the
window, the GPU device, the fixed-step loop, input, audio and three run modes: windowed, headless
(no window, no GPU) and capture (render offscreen and write a PNG).

## 1. Create a project

Use Rust 1.97 or newer and the `renew` command from `renew-cli`. Pick one of the
following commands to create a project. Use a fresh directory name for each game.

```sh
renew new my-game                     # the 3d template
renew new my-game --template 2d       # sprites and 2D collision
renew new my-game --template ui       # an interface over a 3D scene
renew new my-game --template headless # a deterministic simulation, no GPU needed
renew templates                       # the list, with descriptions
```

Inside or next to an engine checkout the project depends on the checkout by path; elsewhere it
depends on the engine's git repository at a pinned tag (`--engine git --rev v0.3.0` for this release).

## 2. Run it

```sh
cd my-game
cargo run                                   # a window
cargo run -- --headless --ticks 600         # 600 ticks, prints a digest of the simulation state
cargo run -- --shot shot.png --ticks 120    # the frame at tick 120, as a PNG
cargo test
```

The same through the `renew` tool, with JSON output for scripts:

```sh
renew compile --json            # build, with errors and warnings summarised
renew project-test --json       # tests, with the results summarised
renew headless --repeat 2       # run twice and compare the digests (determinism)
renew shot --out shot.png       # build and capture
```

## 3. Shape of a game

```rust
use renew_app::{App, AppError, Context, Game};

struct MyGame { /* simulation state, presentation state */ }

impl Game for MyGame {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> { Ok(()) } // one tick: the simulation
    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> { Ok(()) } // once a frame: presentation
    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> { Ok(()) } // draw
    fn digest(&self, ctx: &Context) -> u64 { 0 } // hash of the simulation state
}

fn main() -> std::process::ExitCode {
    App::new("my-game").main(|_ctx| Ok(MyGame {}))
}
```

Plugins add engine services as resources: `RenderPlugin` (3D scene renderer with post-processing),
`CanvasPlugin` (2D vector drawing), `UiPlugin` (widget toolkit), `AssetsPlugin` (asset server and
packs), `AudioPlugin` (mixer, effects, streaming), `WorldPlugin` (entities and a per-tick schedule),
`ActionsPlugin` (named input actions).

## 4. Rules that keep a simulation deterministic

Simulation state changes only in `fixed_update`; it uses `renew_fixed` numbers, a seeded
`renew_rng::Rng`, no clock, and ordered collections. `digest` covers all of it. Then the same seed
and input give the same digest on every machine, a recorded session (`--record`) replays exactly
(`--replay`), and `renew headless --repeat 2` reports `deterministic: true`.

Conventions: right-handed, +Y up, metres / seconds / kilograms, linear colour.

## 5. Assets

```sh
renew asset-import --from model.glb --out model.cooked --cooked   # a model, cooked for loading
renew texture --from albedo.png --out albedo.dds --mips --compress bc1
renew atlas --from sprites/ --out atlas.png --table atlas.json
renew font-bake --from font.ttf --out font.png --mode sdf --table font.json
renew navmesh-bake --from level.glb --out level-nav.obj
renew asset-pack --from assets/ --pack game.pack --codec lz4
renew asset-info --from anything.bin
```

## 6. Documentation

`renew doc` lists the engine crates with their purpose and maturity; `renew doc <crate>` prints one
crate's README and an API summary; `renew doc --search "<terms>"` searches them all.
