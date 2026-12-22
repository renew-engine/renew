# renew-sample-leap-world

[Leap driver](../README.md) · [Samples](../../README.md) · [Manifest](Cargo.toml)

This 0.3.0 library simulates a platforming character on solid boxes. Run
the tests or inspect the player's footing in a scripted level from the
workspace root.

```sh
cargo test -p renew-sample-leap-world
cargo run -p renew-sample-leap -- --script dash --ticks 120 --show
```

## Movement

[`Leap::new`](src/lib.rs) takes tuning, a starting position and a slice of
platforms. Each `step` consumes one `Intent`. The simulation uses no clock,
files or randomness. Replaying the same inputs reproduces the digest.

[Collision queries](../../../crates/physics2d/README.md) leave a small gap
between the player and a surface. Leap reads the normals reported by
`move_and_slide` to decide whether the player is grounded or against a wall.
A tick counter allows a jump for a few ticks after leaving a ledge.
`CHARACTER_HALF_EXTENTS` gives the text view the same dimensions the
collision code uses.

## Moving platforms

`add_orbit` attaches a deck to a rotating hub. The
[scene graph](../../../crates/scene/README.md) supplies the deck pose
to both collision detection and the digest.

The deck does not transfer its motion to the rider. It moves directly to
its next pose without sweeping, so the character's next move resolves any
overlap. The tests exercise both behaviours. The terminal level uses a
floor, a wall and a ledge because the text view draws axis-aligned boxes.
