# Renew Engine samples

Run these commands from the [workspace root](../README.md) with Rust 1.97 or newer.
All examples use the 0.3.0 workspace sources. For the smallest example of a fixed
timestep, start with [hello-engine](../hello-engine/README.md).

## Run without a graphics device

| Sample | What to look for | Command |
|---|---|---|
| [Chess](chess/README.md) | Count legal move sequences from the initial position. Depth four gives 197281. | `cargo run -p renew-sample-chess -- --count --depth 4` |
| [Leap](leap/README.md) | Read the player's position and footing against a text map. | `cargo run -p renew-sample-leap -- --script dash --ticks 120 --show` |
| [Cube](cube/README.md) | Compare block edits and the final world digest. | `cargo run -p renew-sample-cube -- --script build --ticks 900 --json` |
| [Glide](glide/README.md) | Replay a scripted flight with a fixed seed. | `cargo run -p renew-sample-glide -- --input-trace soar --frames 600` |
| [Input echo](input_echo/README.md) | Feed a recorded walk into the fixed-step input loop. | `cargo run -p renew-sample-input-echo -- --headless --input-trace walk` |
| [Gameplay](gameplay/README.md) | Compare six subsystem histories across two simulations. | `cargo run -p renew-sample-gameplay` |
| [Showcase](showcase/README.md) | Simulate a vehicle run and print its digest. | `cargo run -p renew-sample-showcase --release -- --headless --ticks 200 -- --scene drive` |

For the simulation code alone, see the [chess rules](chess/rules/README.md) and
the worlds for [Leap](leap/world/README.md), [Cube](cube/world/README.md) and
[Glide](glide/world/README.md). Each has its own test command.

## Draw a frame or play

[Hello triangle](hello_triangle/README.md) renders even in headless mode.
Use a Vulkan 1.3 device or compatible software driver for the following commands.
The first two write PNG files. The last two open a window.

```sh
cargo run -p renew-sample-hello-triangle -- --headless --frames 8 --capture triangle.png
cargo run -p renew-sample-showcase --release -- --shot day.png --ticks 64 -- --scene day
cargo run -p renew-sample-glide --features window -- --window
cargo run -p renew-sample-cube --features window -- --window
```

Cargo reads options before the first `--`. Showcase uses another `--` to separate
[app options](../crates/app/README.md) from scene options.
The landscape above uses generated assets. For the animated models, follow the
[showcase asset instructions](showcase/README.md#the-sample-models).
