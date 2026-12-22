# Core libraries

The minimal renew 0.3.0 build contains five libraries. For engine developers the boundary
matters most when a new feature would otherwise make an optional dependency mandatory.

| Crate | Reach for it when you need |
|---|---|
| [renew-diag](diag) | Records, severity levels and a sink for diagnostics |
| [renew-event](event) | Plain data shared by input producers and consumers |
| [renew-math](math) | Floating-point vectors, rotations and transforms for display |
| [renew-memory](memory) | An arena, fixed pool or allocation counter |
| [renew-platform](platform) | Operating system services such as clocks, files, windows or sockets |

For reproducible simulation use [renew-fixed](../fixed). Pass time and input into the simulation
from the caller. The platform layer handles devices and the wall clock.

Run `cargo run --bin renew -- check` at the repository root to verify the workspace structure.
[Browse all 57 crates](../README.md)
