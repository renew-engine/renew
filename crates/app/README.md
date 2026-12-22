# renew-app

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/app) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The runner a renew game starts from. It owns the window, the GPU device, the fixed-step loop, input,
audio and pacing, and runs the same game in a window, headless or in capture mode.

**At a glance**

- A game is one type implementing `Game`; plugins add the renderer, canvas, UI, audio, assets and world
- Three run modes: windowed, headless (prints a digest) and capture (writes PNGs)
- A fixed-timestep loop with catch-up limits, and input record and replay
- Command-line flags for every mode, with a JSON run report

`renew-app` owns the loop and the plumbing — window, device, fixed-step
schedule, input bookkeeping, audio output, pacing, the command line — so
that a game is its own code and nothing else. Module metadata (maturity,
dependencies) is in [`Cargo.toml`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/Cargo.toml).

## A game in one file

```toml
[dependencies]
renew-app = { path = "<engine>/crates/app" }
```

```rust
use renew_app::{App, AppError, Context, Game};

struct MyGame { /* simulation state, presentation state */ }

impl Game for MyGame {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // One deterministic tick. Everything that must replay goes here.
        Ok(())
    }
    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> {
        // Once per frame: menus, cameras, anything that is not simulation.
        Ok(())
    }
    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        // Draw, blending the last two simulation states by `alpha`.
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 { 0 } // of the simulation state
}

fn main() -> std::process::ExitCode {
    App::new("my-game")
        .title("My Game")
        .size(1280, 720)
        .tick_rate(60)
        .main(|ctx| Ok(MyGame { /* ctx.gpu is there unless headless */ }))
}
```

Start from [`examples/template.rs`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/template.rs): a complete
small game laid out the way a larger one is — a deterministic simulation
module, named actions, interpolation between ticks, a plugin, a resource.
The others are each one idea:

| Example | Features | |
|---|---|---|
| [`spinning_cube`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/spinning_cube.rs) | default | the smallest 3D game, drawing by hand through `ctx.gpu` |
| [`scene`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/scene.rs) | `render,canvas` | a lit, shadowed scene through `RenderPlugin`, with a heads-up display over it |
| [`hud`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/hud.rs) | `canvas` | 2D vector drawing through `CanvasPlugin` |
| [`menu`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/menu.rs) | `ui` | a panel of widgets through `UiPlugin` |
| [`sound`](https://github.com/renew-engine/renew/blob/v0.3.0/crates/app/examples/sound.rs) | `audio-engine` | a tone a second through `AudioPlugin`, on a sound card or the null device |

```text
cargo run -p renew-app --example template
cargo run -p renew-app --example template -- --headless --ticks 3600 --seed 7
cargo run -p renew-app --example template -- --shot out.png --ticks 600
cargo run -p renew-app --example spinning_cube -- --frames 300
```

## The frame

Every frame, in order. Stages are where systems registered with
`App::add_system` run; the game's own hook is part of the stage named
beside it.

| Stage | When | Game hook |
|---|---|---|
| `Startup` | once, context complete | then the game is constructed and `init` runs |
| `First`, `PreUpdate` | every frame | |
| `FixedPreUpdate`, `FixedUpdate`, `FixedPostUpdate` | once per tick the frame owes (0, 1 or several) | `fixed_update` |
| `Update`, `PostUpdate` | every frame | `update(dt)` |
| `PreRender`, `Render`, `PostRender` | every frame that has something to draw into | `render(alpha)` |
| `Last` | every frame | |
| `Shutdown` | once | after `shutdown` |

Within a stage systems run in ascending order (`add_system_at`), ties in
registration order. The game's hook sits between the negative orders and
zero, so a default-order system follows it.

Events (`Game::event`, `App::add_event_handler`) are delivered as they
arrive, before the frame.

## Three ways to run

The framework reads these flags; anything else is the game's
(`ctx.args()`, `ctx.arg_value("--level")`, `ctx.arg_flag("--demo")`).

| Flag | |
|---|---|
| *(none)* | **Windowed.** Real clock; resize, minimise, focus loss, suspend and swapchain loss are handled for you |
| `--headless` | **Headless.** No window, no GPU, null audio. One tick per frame on a synthetic clock; prints the digest |
| `--shot PATH` | **Capture.** GPU without a window. Runs the ticks, renders the last frame offscreen, writes a PNG |
| `--shot-every K` | with `--shot`: also write `stem_00000.png`, `stem_00001.png`, … every K ticks |
| `--ticks N` | stop after N ticks, exactly, in any mode (600 by default when headless or capturing) |
| `--frames N` | windowed: close after N presented frames |
| `--size WxH` | window size in logical pixels, or capture size in pixels |
| `--seed N` | `ctx.seed()`; decimal or `0x` hex |
| `--fullscreen`, `--windowed` | start-up state |
| `--tick-rate HZ`, `--fps-limit N`, `--no-vsync`, `--time-scale X`, `--mute` | |
| `--record PATH`, `--replay PATH` | write / feed the run's input as a `renew-trace` file |
| `--json`, `--log PATH`, `--help` | |
| `--` | everything after it is the game's, even if it looks like a flag |

A run ends with one line (or JSON):

```text
renew-app name=collect mode=headless ticks=3600 frames=3600 dropped=0 seed=7 digest=61f1ac8b113380ed
```

**Use this to verify your game.** Two headless runs with the same seed
must print the same digest; a windowed run given `--ticks N` stops on the
same tick as a headless one and must print the same digest too. `--shot`
is how a visual change is looked at without opening a window. A recording
made while playing (`--record`) replays headless to the digest the
session ended with — pauses included: a trace holds what the ticks were
given, and a replay plays its ticks back whether or not the game tries to
pause along the way. What it cannot hold is anything a game decides per
frame and lets change the simulation; keep those decisions in
`fixed_update`.

A recording is written as the run goes: the file is created before the
first tick (a path that cannot be written stops the run before it
starts), appended to every half second or so, and closed at the end —
or by the panic hook when the game crashes (each run closes its own
recording, whatever else runs in the process), or through the failing
tick when a hook returns an error, so the replay reproduces the failure.
Input that a trace cannot hold (a coordinate that is not a number) is
dropped before the simulation hears it, recording or not. Its
header carries the seed and the window's size and scale; a replay adopts
the seed (a contradicting `--seed` is refused) and, headless, rebuilds
the window the input was recorded against.

## The context

`ctx` is the same value in every hook. Its parts are public fields, so
disjoint ones can be borrowed together.

- **`ctx.time`** — `tick()`, `tick_rate()`, `fixed_dt_nanos()` (exact;
  build a fixed-point timestep from the rate), `delta()` (this frame,
  scaled), `real_delta()`, `alpha()`, `elapsed()`, `frame()`, `stats()`
  (smoothed fps and frame times), `set_time_scale`, `set_paused`,
  `step_once`, `dropped_ticks()`.
- **`ctx.input`** — keys, pointer, wheel, typed text, controllers
  (`pad_down`, `pad_axis`, `rumble`), and named actions
  (`bind(Binding::key(KeyCode::Space), Action::Jump)`, `held`,
  `just_pressed`). **Inside a tick the edges are per tick, elsewhere per
  frame**: a press on a frame with no tick waits for the next tick, and a
  frame with three ticks shows it to the first only. While the simulation
  is paused the per-tick view is not fed — that input is the menu's — and
  on resume it catches up with the net change: what was let go is
  released, what is now held is pressed, a tap in between leaves nothing.
  Controllers follow the same rules. Losing focus releases everything
  held, controllers included, and a controller is not heard while the
  window is unfocused; `App::controllers_when_unfocused` changes both —
  controllers are then heard and keep what they hold — for `ctx.input`
  and `ActionsPlugin`'s layer alike.
  `inject` feeds scripted events.
- **`ctx.window`** — `size()`, `scale_factor()`, `focused()`,
  `minimised()`, `set_fullscreen`, `hold_cursor`, `set_cursor_visible`,
  `set_cursor_shape`, `set_title`. A run without a window describes a
  virtual one of the configured size.
- **`ctx.gpu`** — `Some` unless headless: `device` (a shared handle),
  `target`, `format()` / `surface_format()`, `extent()`, `aspect()`,
  `render(&RenderDesc)` and `render_frame(&Frame)`, which submit to
  whichever target the run has, and `set_present_mode` for a vsync
  switch. A frame nobody drew is cleared to the clear colour.
- **`ctx.audio`** — `channels()`, `sample_rate()`, `start(fill)`. A run
  with no sound card, a muted one, and every headless or capture run get
  the **null device**, which still pulls the source — a frame's worth of
  samples per frame, discarded — so sound code runs the same everywhere.
- **`ctx.resources`** — one value per type: `insert`, `get`, `get_mut`,
  `get2_mut`, `require` (an error naming the type). `ctx.scope(|ctx,
  service: &mut T| …)` uses a resource together with the rest of the
  context.
- `ctx.quit()`, `ctx.fail(error)`, `ctx.seed()`, `ctx.mode()`,
  `ctx.info(..)` / `warn` / `error` (to the diagnostics sink).

## Plugins

Engine subsystems and game code compose the same way:

```rust
struct Scoreboard;
impl Plugin for Scoreboard {
    fn dependencies(&self) -> Vec<PluginId> { vec![PluginId::of::<Saves>()] }
    fn build(&self, app: &mut App) {
        app.insert_resource(Scores::default());
        app.add_system(Stage::PostUpdate, "scores", |ctx| { /* … */ Ok(()) });
    }
}
```

Plugins are built when the run starts, dependencies first, whatever order
they were added in. A missing dependency, a duplicate and a cycle are
refused by name before anything runs.

First-party plugins live in `renew_app::plugins`. Each leaves its
service in the resources; the ones for optional crates sit behind a cargo
feature so a headless build stays lean.

| Plugin | Feature | Resources | What the framework does for you |
|---|---|---|---|
| `ActionsPlugin` | — | the `renew_app::actions::Input` you insert | feeds it events, `update` at the start of each tick, rumble to the controllers |
| `WorldPlugin` | `world` | `renew_world::World`, `Schedule` | runs one whole tick of the schedule on every fixed step; folds the world's digest into the run's |
| `AssetsPlugin` | `assets` | `renew_assets::AssetServer` | creates it first at start-up, `update` at the start of each frame; loads inline in runs without a wall clock; mounts directories and asset packs (`Lz4PackCodec` reads LZ4-compressed packs) |
| `RenderPlugin` | `render` | `renew_render::Renderer`, `Frame`, `RenderExtensions` | clears the frame before you draw, submits it after, in a window or offscreen |
| `CanvasPlugin` | `canvas` | `CanvasLayer` (derefs to `renew_canvas::Canvas`) | begins the canvas each frame at the window's logical size and scale; shows it — as the frame's own pass, or over the scene when `RenderPlugin` is there too |
| `UiPlugin` | `ui` | `UiLayer` (derefs to `renew_ui::kit::Interface`; `.fonts`) | translates and feeds input, updates before `update`, paints onto the canvas; needs `CanvasPlugin` |
| `AudioPlugin` | `audio-engine` | `renew_audio::AudioEngine` | builds the engine for the run's output, starts its renderer on `ctx.audio`, `update` after the game |

The post chain needs no plugin of its own: the scene renderer drives it
from the settings on its frame.

The plugins compose: `RenderPlugin` + `CanvasPlugin` + `UiPlugin` is a
3D scene with a heads-up display and menus over it in one presented
frame, and every one of them runs headless — no renderer is created, the
canvas still records, the interface still lays out and reports clicks,
the sound engine still plays into the null device.

## Screens

A game with a title menu, a level and a pause overlay does not have to
write that switch by hand. `renew_app::screens::Screens` is a `Game`
made of a stack of `Screen`s; each hook that can change what is showing
returns a `Transition`:

```rust
impl Screen for Playing {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<Transition, AppError> {
        Ok(if ctx.input.key_pressed(KeyCode::Escape) {
            Transition::push(PauseMenu::default())   // Playing is paused, not left
        } else {
            Transition::None
        })
    }
}
App::new("game").main(|_ctx| Ok(Screens::new(Title::default())))
```

`Push`, `Pop`, `Replace`, `Reset` and `Quit`; `enter` / `exit` /
`pause` / `resume` as a screen joins, leaves, is covered and uncovered.
`Pop` and `Replace` act on the screen that returned them: a level under
a heads-up overlay that replaces itself with a game-over screen takes
the overlay with it.
Only the top screen is ticked, updated and drawn, unless the screen above
it answers `updates_below()` or `draws_below()` — a heads-up overlay does,
a pause menu does not. Popping the last screen ends the run.

## Pacing

- The simulation runs at the configured rate with an integer-nanosecond
  timestep. A frame runs as many ticks as have come due.
- **Catch-up limit**: one frame feeds the simulation at most
  `catch_up_limit_ms` of wall time (250 ms: 15 ticks at 60 Hz, 30 at
  120 Hz). Time banks across frames, so a tick longer than the limit
  still comes due. The rest of a longer stall is dropped and counted, in
  whole ticks, in `dropped_ticks` — never replayed in a burst.
- **Spiral guard**: ticks that cost nearly the time they simulate
  multiply the rest of the frame's cost. When a frame is slower than
  50 ms and at least half of it was ticks, three frames running, the
  per-frame allowance halves — the game slows down, the frame rate holds
  at about 20 per second or better — and it doubles back once frames
  have room for twice their ticks. A frame slow for other reasons
  (drawing, a load) is left alone.
- `frame_limit` caps frames per second; an unfocused window is held to
  `unfocused_frame_limit` (30) and a minimised or occluded one to 10 Hz.
- Time scale and pause act on how fast ticks come due, never on a tick's
  own timestep. Suspend and resume resynchronise the clock.

## Failure

Nothing in the framework panics. `App::run` returns an `AppError` that
says what went wrong and, for an error out of a hook or a system, which
stage and which system it surfaced in. `.context("loading the level")?`
turns any other error into one. Every `Shutdown` system runs even when
one fails. A headless or capture run that a pause keeps short of its
ticks fails (`AppError::Incomplete`) rather than reporting a digest it
was not asked for. `App::main` also writes a fatal error to the `--log`
file and, with `crash_reports`, to a report file — a release build has
no console to read it from.

`App::crash_reports(dir)` opts in to crash reports for everything else
— a panic in game code or in a dependency, on the thread running the
app while it runs, writes `<dir>/<name>-crash-<n>.txt` with the message,
backtrace, mode, tick and frame. The state behind it belongs to the run:
two apps in one process report their own crashes and nothing of each
other's. A panic on a thread that runs no app is printed, not reported.

## Features

| Feature | Default | |
|---|---|---|
| `window` | yes | the windowed run mode (implies `gpu`) |
| `gpu` | via `window` | a device and the capture run mode |
| `audio` | no | a real output device; the windowed project templates turn it on |
| `gamepad` | yes | controllers, in windowed runs |
| `world`, `assets`, `render`, `canvas`, `ui`, `audio-engine` | no | the first-party plugin of that name (`ui` implies `canvas`; `render` and `canvas` imply `gpu`) |

`default-features = false` is the headless runner alone: no windowing
library, no graphics stack, no audio stack in the dependency graph — what
a dedicated server or a simulation test links.

## Contract

- The tick is fixed and exact; how many run per frame depends on the
  wall clock, what one computes never does.
- A headless or capture run reads no clock: nothing measured reaches the
  game, and the same build, seed, flags and trace give the same digest.
- `--ticks N` is exact in every mode.
- The game's hooks and every system run on one thread, the thread that
  called `App::run`. In a windowed run that must be the main thread.
- Resources, the game and the context are dropped before the device.

## What is not here

- **A canvas over a frame the game presented by hand.** The canvas is
  laid over the scene renderer's frame, or shown as its own. A frame
  submitted through `ctx.gpu.render` has already been presented; the
  canvas is skipped on it and a warning is logged once.
- **Recording controllers.** `--record` holds keyboard, pointer
  (including the cursor leaving the window), text, touch, focus, resizes
  and scale changes; the trace format has no controller events.
- **Start-up fullscreen without a flash.** `--fullscreen` is applied on
  the first frame, after the window was shown.
- **Exclusive fullscreen, monitor selection, multiple windows.**
  Fullscreen is borderless on the window's monitor.
- **Saves and hot reload.** Compose them as plugins (`AssetsPlugin` and
  `screens` cover asset loading and screen switching).
- **A sleep in the platform crate.** The frame limiter calls
  `std::thread::sleep` directly; it is the one place this crate reaches
  past `renew-platform`.
- **Controllers outside a window.** They are polled in windowed runs;
  a headless run sees them only through `Input::inject_gamepad`.

## Using renew-app 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-app = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-app --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
