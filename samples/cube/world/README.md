# renew-sample-cube-world

[Cube driver](../README.md) · [Samples](../../README.md) · [Manifest](Cargo.toml)

The 0.3.0 simulation moves a player through a finite voxel grid and lets them
dig and place blocks. Test the rules or inspect the result of a scripted
build from the workspace root.

```sh
cargo test -p renew-sample-cube-world
cargo run -p renew-sample-cube -- --script build --ticks 900 --show
```

## One tick

[`Cube::new`](src/lib.rs) takes tuning, a grid and a starting position.
`Cube::step` consumes one `Intent` for movement, jumping and edits.
`look_at` changes the direction used for the next [block pick](src/ray.rs).
The simulation reads no clock and uses fixed-point arithmetic. The digest
includes the grid because editing a block can change the next step.

## Collision and reach

- The [grid](src/grid.rs) stores air, stone and brick. Movement gathers the
  cells crossed by the swept path and checks their boxes with
  [renew-physics3d](../../../crates/physics3d/README.md).
- `Grid::get` returns `None` outside the grid. The driver builds a solid
  shell on every face, and `Grid::set` refuses to clear boundary cells.
  This prevents digging through the floor and climbing over the walls.
- A ray from the player's eye selects the block in reach and its exposed
  face. The driver handles the text views, meshing, camera and optional
  rendering. The world has no inventory or level generator.
