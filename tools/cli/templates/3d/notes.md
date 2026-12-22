## This project

A lit, shadowed 3D scene: a pyramid of crates (dynamic rigid bodies), a floor (a fixed plane) and a
blue pusher (a kinematic body you move with WASD or the arrows). The renderer plugin draws the scene
with a post-processing chain; the canvas plugin draws a small overlay on top.

- `src/main.rs`, module `sim`: the deterministic simulation (`renew-rigid` world, fixed-point
  numbers, `digest()`). Change the game here.
- `Game3d`: input to command, drawing (`render`), the overlay.
- Capture and headless runs play by themselves (`autopilot`), so a screenshot shows motion.

Useful engine crates for this project: `renew-render` (views, lights, materials, meshes),
`renew-post` (post settings), `renew-rigid` (bodies, colliders, joints, queries), `renew-mesh`
(model import: `renew_mesh::import::model`), `renew-fixed` (simulation numbers).
