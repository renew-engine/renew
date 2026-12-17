# renew-bench

The benchmark suite of the renew game engine: criterion timings over the engine's device-free
kernels and subsystems, paired with the allocation assertions that gate CI.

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

For the math and allocator kernels, both halves call the same kernel functions in `src/lib.rs`, so
what is timed and what is asserted cannot drift apart. Benches over other crates (jobs, ecs, rng,
frame, clock, particles, ui, ui-render, render2d, render3d) call those crates directly, and their
gates, where they have them, live in the crate that owns the behaviour.

## Subsystem timings

Seven benches time a subsystem at a size a game would recognise. Each file's header says what one
iteration does.

| Bench | What it times |
|---|---|
| `physics` | one fixed-point rigid-body step: 100 and 400 resting boxes (sleeping off), and a swinging chain of 32 jointed bodies; each iteration steps a clone of one settled world |
| `nav` | A* and jump-point search across a walled 256 x 256 grid; 100 and 400 crowd agents crossing a 64 x 64 grid, 32 ticks per sample |
| `anim` | one tick for 100 and 400 characters of 60 joints: two clips sampled, blended, taken to model space and written as a skinning palette |
| `canvas` | recording a 2,700-primitive page on the 2D canvas (CPU side; drawing needs a device) |
| `image` | decoding a 1024 x 1024 picture from PNG, QOI and TGA, a mip chain, a resize |
| `audio` | mixing one 1,024-frame stereo block at 48 kHz with 1, 16 and 64 voices, offline |
| `font` | laying out 2,000 characters, rasterising a glyph, building a distance field. The repository ships no font, so this bench reads the font file named by `RENEW_BENCH_FONT` and measures nothing when it is unset |

## Published results

`results/` keeps published runs, one JSON file per run with the machine, toolchain and method
beside every median and interquartile range, plus the chart the engine README shows. A result
describes one machine on one day. It is not a budget, and nothing gates on it.

## Running

- All benches: `cargo bench --workspace` (the canonical bench command).
- One file: `cargo bench -p renew-bench --bench physics`.
- Smoke run (each bench once, no statistics): `cargo bench --workspace -- --test`.
- The allocation assertions run with the normal test suite.

Inputs are seeded and identical across runs. The vector and box builders are bit-identical across
platforms too; the quaternion and matrix builders go through `sin_cos`, so their values are
deterministic per platform and can differ between platforms. The `[package.metadata.renew]` table
in [Cargo.toml](Cargo.toml) is authoritative for manifest metadata.
