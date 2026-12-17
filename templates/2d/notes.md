## This project

A 2D sprite game: steer the blue square (WASD or arrows) into the ball and knock it into the gold
target. The canvas is 320x180 pixels, stretched over the window; +Y points **down** on the canvas
(the simulation uses canvas pixels as its unit, so it does too).

- `src/main.rs`, module `sim`: the deterministic simulation (fixed-point positions, collision through
  `renew_physics2d::collide`, a seeded `renew_rng::Rng`, `digest()`). Change the game here.
- `Game2d`: input to command, sprites (`renew-render2d`), drawn between the last two ticks.
- Capture and headless runs play by themselves (`autopilot`), so a screenshot shows play.

Useful engine crates for this project: `renew-render2d` (sprites, atlases), `renew-physics2d`
(shapes, `collide`, `sweep`, ray `cast`), `renew-fixed`, `renew-rng`, `renew-image` (decode PNG
files into atlas pixels).
