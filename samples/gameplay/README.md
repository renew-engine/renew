# Gameplay digests

[Samples](../README.md) · [Source](src/main.rs) · [Manifest](Cargo.toml)

Run both 0.3.0 scripts from the workspace root. They use no window, network
connection or external assets.

```sh
cargo run -p renew-sample-gameplay
cargo test -p renew-sample-gameplay
```

The program prints one JSON object. Each field is a hexadecimal digest of a
subsystem's history across 192 ticks at 64 Hz. A difference that lasts one tick
still affects the final result.

| Script | JSON fields | What happens |
|---|---|---|
| Road | [`rigid`](../../crates/rigid/README.md), [`character`](../../crates/character/README.md), [`vehicle`](../../crates/vehicle/README.md) | A walker jumps while a car brakes into a turn on the same ground plane. |
| Yard | [`ai`](../../crates/ai/README.md), [`tilemap`](../../crates/tilemap/README.md), [`rigid2d`](../../crates/rigid2d/README.md) | Two builders compete for a turn. The winner paints tiles and drops a box. |

Compare the same field across runs of the same revision. The test runs both
scripts twice and checks that all six histories repeat, differ from one another
and contain data. To include this sample in a [workspace determinism report](../../tools/cli/README.md),
run `cargo run -p renew-cli --bin renew -- determinism --emit leg.json`.
