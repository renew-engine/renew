# renew-sample-glide-world

[Glide driver](../README.md) · [Samples](../../README.md) · [Manifest](Cargo.toml)

Glide's 0.3.0 simulation keeps the bird, pipes, gravity and score in an
integer-only world. Test it or watch a scripted flight's final result
from the workspace root.

```sh
cargo test -p renew-sample-glide-world
cargo run -p renew-sample-glide -- --seed 7 --input-trace soar --frames 600
```

## Replay a flight

[`World::new`](src/lib.rs) takes a seed. Each `step` needs one boolean
indicating whether the player flapped. The driver resolves keyboard input
and trace data, owns the clock and handles presentation. The simulation
has no dependency on the platform crate.

The world digest covers the simulation state and random generator. The
tests compare repeated schedules, vary the seed and exercise scoring,
death and ticks after death. View accessors and pipe visitors leave that
digest unchanged. Whole-unit coordinates truncate toward zero, including
when a pipe has just moved past the left edge.

## Allocation checks

The world reuses scratch storage across ticks. An allocation test checks
steady-state steps while pipes are on screen. A 60,000-tick piloted run
also bounds entity capacity by the peak number of live entities plus two,
so a leak in pipe removal is visible even if the score still looks right.
