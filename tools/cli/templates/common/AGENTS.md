# {{title}}: notes for coding assistants

This file describes how this project is built, run and tested, and the rules its engine expects. It
is written for any coding assistant working in this repository. An identical copy of `AGENTS.md` is
kept as `CLAUDE.md`, because some assistants read only that name; keep the two in step.

The project is a game on the renew engine (Rust, Vulkan): a `Game` type driven by `renew-app`,
created from the `{{template}}` template.

## Commands

| What | Command |
|---|---|
| Build | `cargo build` |
| Run in a window | `cargo run` |
| Run headless (no window, no GPU) for N ticks, print the digest | `cargo run -- --headless --ticks 600` |
| Same, as JSON | `cargo run -- --headless --ticks 600 --json` |
| Screenshot: simulate N ticks, render the last offscreen, write a PNG | `cargo run -- --shot shot.png --ticks 120 --size 1280x720` |
| A frame every K ticks | `cargo run -- --shot frames/f.png --ticks 600 --shot-every 60` |
| Tests | `cargo test` |
| Choose the seed | add `--seed 7` to any run |
| Record input / replay it | `--record session.trace` / `--replay session.trace` |
| Every framework flag | `cargo run -- --help` |

Flags after `--` that the framework does not know reach the game (`ctx.arg_flag("--demo")`,
`ctx.arg_value("--level")`). A headless run prints one line ending in `digest=<16 hex digits>`; with
`--json` it prints the run report as one JSON object.

A screenshot is the way to see what the game draws: run with `--shot`, then open the PNG. Headless
and capture runs use a synthetic clock (exactly one tick per frame), so the same flags give the same
picture.

## Engine documentation

{{engine_docs}}

## Conventions the engine expects

- **Fixed-step simulation.** Game state that matters for play changes only in
  `Game::fixed_update` (once per tick, `ctx.time.tick_rate()` ticks per second). `update` runs once
  per frame with a variable `dt` and is for presentation only; `render` draws and changes no state.
  Draw between the last two ticks with `alpha` when motion must look smooth.
- **Determinism.** Simulation code uses `renew_fixed` numbers (`Fixed`, `Vec2`, `Vec3`, `Quat`,
  `Angle`), never `f32`/`f64` arithmetic; takes randomness only from a `renew_rng::Rng` seeded from
  `ctx.seed()`; never reads a clock; iterates in a defined order (`Vec`, `BTreeMap`, never
  `HashMap`/`HashSet`). `Game::digest` hashes every piece of state that can change a future tick.
  Check that the same build, seed and inputs yield the same digest on your target devices.
- **Input** reaches the simulation through `ctx.input` inside `fixed_update` (the per-tick view);
  bind keys to actions with `ctx.input.bind(Binding::key(..), action)` and read `held` /
  `just_pressed`.
- **Coordinates.** Right-handed, **+Y up**, metres, seconds, kilograms. An object's local +Z is
  forward and -X is its right (the glTF convention); a camera looks down its local -Z. In a matrix
  product `a * b`, `b` applies first. Presentation angles are `f32` radians; simulation angles are
  `renew_fixed::Angle`. Colours are linear RGBA `f32` inside the engine. (2D canvases and sprite
  coordinates are pixels with +Y down, origin top-left.)
- **No panics in game code paths.** Return `Result<_, AppError>`; `.context("what")?` turns any
  error or `None` into one. `AppError::game(context, error)` wraps your own.
- **GPU work only when a device exists.** `ctx.gpu` is `None` in a headless run and renderer
  resources (`Renderer`, `Frame`, `CanvasLayer`) are absent there; check with `get_mut` / `if let`.

## Common mistakes

- Changing game state in `update` or `render`: it then depends on the frame rate, and headless runs
  and replays stop matching windowed play.
- Using `f32` maths, `HashMap`, `std::time` or an unseeded generator in simulation code: the digest
  stops repeating.
- Forgetting a field in `digest`: two runs can diverge while reporting the same digest.
- Requiring a GPU resource in a headless run: use `ctx.resources.get_mut::<T>()` and skip drawing when
  it is `None`.
- Treating 2D canvas coordinates as +Y up (they are +Y down).
- Putting framework flags after `--`: everything after a lone `--` goes to the game untouched.

## Model Context Protocol server

`.mcp.json` registers `renew-mcp` for this project (MCP clients that read that file pick it up). It
offers tools to build and test the project with summarised diagnostics, run it headless, capture a
screenshot (returned as an image), check determinism, process assets (textures, fonts, navigation
meshes, packs) and read the engine's crate documentation. Every path it takes is confined to this
project directory. Install it with `{{mcp_install}}`; README.md has the setup for other clients.

{{template_notes}}
