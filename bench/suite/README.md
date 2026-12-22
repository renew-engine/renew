# renew-bench

[Benchmarks](../README.md) · [Manifest](Cargo.toml) · [Allocation test](tests/zero_alloc.rs)

The 0.3.0 suite has 19 Criterion targets. Run a focused benchmark and
the allocation test from the workspace root.

```sh
cargo bench -p renew-bench --bench physics
cargo test -p renew-bench --test zero_alloc
```

## Timings and gates

Wall time on hosted CI runners is too noisy to gate a build, so this crate splits the work in two:

- Timings (`benches/`) measure and never gate. `math` covers the vector, matrix, quaternion and
  AABB kernels on seeded array inputs; `alloc` covers the arena frame cycle, pool churn and heap
  round trips; `alloc_counted` reruns the heap kernel under the counting allocator, so its
  overhead is the difference between two runs; `particles` times the particle pool's step and
  instance pack at 1,024 and 4,096 particles (its allocation gate lives in the pool's own crate,
  which asserts exactly zero on every push); `render3d` times the 3D scene's geometry path:
  building 4,096 faces with and without a size hint, reading the extent back, and the
  clear-and-refill a steady-state frame runs.
- Allocation counts (`tests/zero_alloc.rs`) gate. The math kernels, the arena frame cycle and pool
  churn must allocate exactly zero. The assertion has no run-to-run variance and runs on every
  push as part of the ordinary test suite.

For the math and allocator kernels, both halves call the same kernel functions in [`src/lib.rs`](src/lib.rs), so
what is timed and what is asserted cannot drift apart. Benches over other crates (jobs, ecs, rng,
frame, clock, particles, ui, ui-render, render2d, render3d) call those crates directly, and their
gates, where they have them, live in the crate that owns the behaviour.

## Subsystem timings

Read each [benchmark header](benches/) for the work in one iteration.
The scheduling and storage targets are `jobs`, `frame`, `clock`, `rng` and
`ecs`. The [UI target](benches/ui.rs) covers layout and snapshot blending,
while [sprite](benches/sprite.rs) covers sprite construction and packing.
Seven more targets cover the following workloads.

| Bench | What it times |
|---|---|
| [`physics`](benches/physics.rs) | One fixed-point step for 100 or 400 resting boxes with sleeping off, or 32 jointed bodies in a swinging chain. Each iteration starts from a clone of a settled world. |
| [`nav`](benches/nav.rs) | A* and jump-point search across a walled 256 x 256 grid. Crowds of 100 or 400 agents cross a 64 x 64 grid over 32 ticks per sample. |
| [`anim`](benches/anim.rs) | One tick for 100 or 400 characters with 60 joints. Each tick samples two clips, blends them, converts to model space and writes a skinning palette. |
| [`canvas`](benches/canvas.rs) | Recording a page with 2,700 primitives on the 2D canvas. The benchmark measures CPU work before drawing. |
| [`image`](benches/image.rs) | Decoding a 1024 x 1024 picture from PNG, QOI and TGA, generating a mip chain and resizing the image. |
| [`audio`](benches/audio.rs) | Mixing one 1,024-frame stereo block offline at 48 kHz with 1, 16 and 64 voices. |
| [`font`](benches/font.rs) | Laying out 2,000 characters, rasterising a glyph and building a distance field. Set `RENEW_BENCH_FONT` to a readable `.ttf` or `.otf` file. The benchmark skips measurement when unset. |

## Published results

The [15 December 2026 run](results/2026-12-15.json) records the machine,
toolchain, method, medians and interquartile ranges. Its charts are available
in [light](results/medians-light.svg) and [dark](results/medians-dark.svg)
versions. The recorded values describe that machine and run. CI checks the
allocation assertions independently of timing.

## Running

- All benches: `cargo bench --workspace` (the canonical bench command).
- One file: `cargo bench -p renew-bench --bench physics`.
- Smoke run (each bench once, no statistics): `cargo run -p renew-cli --bin renew -- bench --smoke`.
- The allocation assertions run with the normal test suite.

Inputs are seeded and identical across runs. The vector and box builders are bit-identical across
platforms too; the quaternion and matrix builders go through `sin_cos`, so their values are
deterministic per platform and can differ between platforms. The `[package.metadata.renew]` table
in [Cargo.toml](Cargo.toml) is authoritative for manifest metadata.
