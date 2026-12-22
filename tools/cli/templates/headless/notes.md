## This project

A deterministic simulation: 48 bodies falling and bouncing in a box, all in fixed-point arithmetic,
seeded from the run's seed. A headless run prints the digest of the final state; two runs with the
same seed and tick count print the same digest. The `view` feature (on by default) draws the bodies
in capture mode and in a window; `--no-default-features` builds a binary with no GPU, window or
audio code.

- `src/main.rs`, module `sim`: the simulation and its `digest()`. Change it here.
- module `view`: the sprites, compiled only with `view`.

Useful engine crates for this project: `renew-fixed` (Fixed, Vec2/Vec3, Quat, Transform3, Angle,
trigonometry), `renew-rng` (seeded streams), `renew-world` (entities, components, a per-tick
schedule), `renew-rigid` (3D rigid bodies), `renew-physics2d` (2D collision), `renew-nav`
(path finding, navigation meshes, crowds), `renew-save` (save files), `renew-replay` /
`renew-trace` (recording and replaying input).
