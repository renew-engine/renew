# Gameplay digests

Run `cargo run -p renew-sample-gameplay` to print a JSON object with six hexadecimal
digests. The sample has no window, network or asset dependencies.

Each script runs for 192 ticks at 64 Hz. The road script puts a car and a walker on the same
ground plane. The yard script lets two builders compete for a turn, paint tiles and stack
boxes. Each digest includes the history of one subsystem across the whole run, so a change
that lasts a single tick still affects the result.

`renew determinism --emit FILE` runs this sample alongside the other simulations. Compare
reports from the same revision, compiler and build profile on different targets.
