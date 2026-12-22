# Glide sound effects

[Glide](../README.md) · [Generator](../examples/make_sounds.rs) · [Decoder test](../tests/sounds_parse.rs)

The 0.3.0 game uses three mono PCM16 files at 22,050 Hz. The mixer resamples
them to the output device's rate. To hear them, run
`cargo run -p renew-sample-glide --features audio -- --window` from the
workspace root.

| File | Trigger | Bytes |
|---|---|---:|
| [flap.wav](flap.wav) | The world consumes a flap. | 4,012 |
| [score.wav](score.wav) | The bird clears a pipe. | 7,982 |
| [death.wav](death.wav) | The bird crashes. | 19,888 |

The checked-in recordings were generated on 4 August 2026. The generator
uses no clock or random input. The first command below overwrites all three
files. The second verifies that the decoder accepts them.

```sh
cargo run -p renew-sample-glide --example make_sounds
cargo test -p renew-sample-glide --test sounds_parse
```

When changing the generator, update the audio files and recorded sizes together.
