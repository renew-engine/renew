# Game templates

The [renew CLI](https://github.com/renew-engine/renew/tree/main/tools/cli) embeds these files so it
can create a project even when the game lives outside the engine checkout. Pick one template per
project. This example pins the engine to the 0.3.0 source release.

```sh
renew new my-game --template headless --engine git --rev v0.3.0
cd my-game
cargo run --no-default-features -- --headless --ticks 192 --json
```

| Template | Starting point |
|---|---|
| [3d](3d/notes.md) | Push over a stack of rigid bodies in a lit scene |
| [2d](2d/notes.md) | Steer a sprite into a ball to hit a target |
| [ui](ui/notes.md) | Use buttons to set a spinning cube's speed |
| [headless](headless/notes.md) | Simulate 48 bodies and compare the final digest |

Each template contains a Cargo manifest pattern, an entry point and notes for the generated
`AGENTS.md` and `CLAUDE.md`. [Shared files](common) supply the rest of the project. See the [getting-started guide](GETTING-STARTED.md)
for test, capture and asset commands.
