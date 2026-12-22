# renew-audio

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/audio) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

An audio engine as arithmetic: voices, 3D positioning, a bus graph with
effects, synthesis, streaming and music, mixed into an interleaved
`&mut [f32]`. Nothing here touches a device, a file or a clock (the
platform crate carries the buffer to the speakers), so the whole engine
runs, and is tested, on a machine with no sound hardware.

## Shape

`engine(EngineConfig)` returns two halves:

- `AudioEngine` stays on the game thread. Every call becomes a command
  on a bounded lock-free queue. It owns the handles, mirrors the bus
  graph, pumps streams (`update()` once a frame) and hands back events.
- `AudioRenderer` goes to the audio callback: `device.start(move |out|
  renderer.fill(out))`. Kept on the calling thread instead, the same
  `fill` is the offline renderer, and `advance(frames)` lets time pass
  with no device at all.

```rust
let (mut audio, mut renderer) = engine(EngineConfig::new(channels, sample_rate));
let shot = audio.load_wav(bytes)?;
let voice = audio.play(shot, &PlayParams::new().volume(0.8).emitter(Emitter::at([4.0, 0.0, 2.0])));
audio.update();
while let Some(event) = audio.poll_event() { /* VoiceFinished, Marker, Looped, .. */ }
```

## Contract

- **The callback takes no lock, allocates nothing and cannot wait.**
  Commands, events and retired resources cross on single-producer
  single-consumer queues; everything that allocates happens on the game
  thread, and whatever the audio thread is done with is sent back to be
  freed there. `tests/engine_zero_alloc.rs` measures it.
- **The callback is total.** A release build aborts on a panic, so the
  renderer has none to give: for any commands, any parameters and any
  sample data it mixes every block, and every sample it writes is a
  finite number within ±1. Numbers are held to documented ranges where
  they enter (a NaN is ignored or takes a stated default; an effect's
  ranges come from `Effect::param_range`) and again on the audio
  thread; sample data is scrubbed at decode, at load and
  wherever it enters a stage with memory; an effect that produces
  something that is not a number is reset and its block silenced.
  `tests/hostile.rs` drives the renderer with a seeded storm of hostile
  calls to hold it to that.
- **No command is dropped.** When the queue is full — the callback has
  stalled — commands wait on the game side, in order, and a later
  setting of the same value replaces the one waiting. Only new work (a
  sound, a voice, an effect) is ever refused, and only after 65 536
  commands are already waiting.
- **No clocks.** Time is frames rendered (`AudioEngine::clock`). Mixing
  happens in blocks of `BLOCK_FRAMES` (128); commands apply at block
  boundaries; starts, stops and fades are exact to the frame. The same
  commands at the same points give the same samples.
- **Nothing clicks.** Every gain, pan, pitch, filter corner and effect
  parameter is ramped or smoothed. A stop is a fade of at least
  `MIN_FADE_FRAMES`; a voice cut short leaves a decaying offset on its
  bus, not a step; a voice that comes in mid-sound from being virtual
  ramps up from silence over a block.
- **No subnormal numbers.** Arithmetic on them can cost many times a
  normal operation, and no flush-to-zero mode is set (that would need
  `unsafe` and would change the caller's own arithmetic). So every
  recursion that decays towards zero stops at it or carries an
  anti-denormal offset, and every sample is flushed to exactly zero
  below 1e-30 (-600 dB) wherever it enters a stage with memory and where
  it leaves for the device.
- **A stalled renderer is visible.** `AudioEngine::pending_commands`
  counts commands waiting for the audio thread; growing while `clock`
  stands still means the output is gone.
- **Nothing a file claims is believed.** Both WAV readers check every
  declared length against the bytes present, and refuse by name; the
  Ogg Vorbis and MP3 decoders (`renew-vorbis`, `renew-mp3`) treat every
  byte as hostile, conceal damage inside the audio, and never panic.
- **Conventions.** Gains are linear, times are seconds unless a name
  says frames, positions are metres in a right-handed +Y-up world, and
  the listener's right is `forward x up`. The mix is stereo inside; a
  mono device gets the average and channels past the second stay silent.

## What is here

- **Voices** — one-shots and loops with loop regions (a lead-in before
  the region is an intro), pause / resume / stop with fades and three
  fade curves, seek, volume, pan, pitch through a windowed-sinc
  interpolator whose cut-off drops when pitching up, a per-voice
  low-pass, frame-exact delayed and scheduled starts and stops,
  equal-power cross-fades, priorities, a real-voice cap with virtual
  voices that keep their place (a virtual generator is moved on by
  `Generator::skip`, which the built-in generators make cheap), stealing
  when every handle is taken (the quietest first, a paused or muted
  voice ranked by the level it will have again), and `SoundContainer`
  (random, shuffle, round-robin; pitch and volume variation; an
  instance limit). The interpolator keeps at least 16 taps per unit of
  read ratio, so what could fold back lands above about 19 kHz (at a
  48 kHz output) at every pitch up to 8x.
- **3D** — `Listener` and `Emitter`: min/max distance with inverse,
  linear, logarithmic or custom-curve rolloff, spread, a 2D/3D blend,
  cones, Doppler, an occlusion amount, a distance low-pass and a reverb
  send. Loudspeakers get equal-power panning from azimuth; headphones
  get interaural time and level difference with head-shadow filtering.
- **Buses** — a tree under the master with volume, a separate duck gain,
  mute, solo, pause (voices hold their place), a pitch that applies to
  every voice underneath, stop-all, sends, effect chains (an effect
  added, removed or bypassed fades across a block), side-chain ducking
  keyed from another bus, snapshots that blend bus volumes and effect
  parameters over their time (every parameter of every effect can glide
  at once), and peak / RMS meters that hold the
  largest value since they were last read. Every bus has its own clock
  (`bus_clock`) that stops while the bus is paused and runs at its
  pitch; a voice can be started and stopped against it
  (`StartTime::OnBus`, `stop_at_on_bus`).
- **Effects** (`effects`) — biquad filters in seven shapes, parametric
  EQ, delay, a feedback-delay-network reverb with presets, compressor,
  look-ahead limiter (also on the master by default), distortion,
  chorus, and `Capture`, a tap that hands a bus's signal to the game
  thread. `Effect` is the trait for a game's own.
- **Synthesis** (`synth`, `generators`) — band-limited oscillators,
  white/pink/brown noise, ADSR, LFO, and `Generator`: a sample callback
  that runs as a voice's source, steered through lock-free `Param`s.
  Worked generators: a combustion engine from rpm and load, a formant
  murmur (free-running, or one syllable at a time from the game), tyre
  noise from speed and slip, wind, an enveloped tone.
- **Streaming** — `Decoder` (pull frames, seek) is pumped ahead on the
  game thread into a lock-free ring, so a stream is never held decoded.
  `WavDecoder` streams WAV, `OggVorbisDecoder` Ogg Vorbis (more than
  two channels folded to stereo by layout) and `Mp3Decoder` MP3, from
  bytes in memory or, with `from_reader`, any seekable source such as a
  file; `open_stream` picks one from the bytes. Any other codec plugs in by implementing the
  trait or wrapping two closures in `FnDecoder`. The compressed decoders
  allocate nothing once open, when reading or when seeking.
- **Music** (`music`) — tracks with tempo, intro + loop, layered stems
  that start on one frame, playlists that cross-fade or join
  gaplessly, transitions on the next beat, bar or end of the loop,
  stingers, pause and resume. It keeps time by its bus's clock, so a
  pause or a change of pitch moves the schedule with the music.
- **Formats** (`wave`) — WAV PCM 8/16/24/32, float 32/64, IMA and
  Microsoft ADPCM, the extensible header, `smpl` loop points and `cue `
  markers; fold-down and fold-up of channels; conversion to the device
  rate at load; writers for PCM16 and float. Ogg Vorbis
  (`load_ogg`, `decode_ogg`; channels beyond two in the WAV order, and
  folded to stereo at load by where each sits: centre and LFE to both
  sides, side and back channels to their own; `LOOPSTART` with
  `LOOPLENGTH` or `LOOPEND` tags become the loop region) and MP3
  (`load_mp3`, `decode_mp3`; MPEG-1, 2 and 2.5 Layer III, gapless when
  the file records its encoder delay and padding); `load_encoded` /
  `decode_encoded` recognise WAV, Ogg Vorbis and MP3 from their bytes
  (`sniff`), MP3 also after leading padding and inside RIFF WAVE. The
  `load_*` calls refuse a compressed file longer than
  `EngineConfig::max_load_seconds` (600 by default) with the codec's
  `TooLong` error: such a file belongs in a stream.
- **Analysis** (`analysis`) — peak, RMS, a single-frequency probe, a
  magnitude spectrum, zero-crossing count, largest step: what the tests
  judge the engine by, and what a level or spectrum display reads.
- The original fixed-voice `mixer()` and the strict PCM16 reader
  `wav::parse`, unchanged.

## What is not here

- Output is stereo. There is no 5.1/7.1 bed and no measured-HRTF
  convolution; headphone rendering is the time / level / shadow model.
  There is one listener.
- No per-voice effect chains beyond the built-in low-pass; effects live
  on buses. No reverse playback, time-stretching or pitch-shifting
  effect, and no loop counts (a loop runs until told to stop).
- The bus graph is built by calls; there is no saved mixer layout.
- No FLAC or Opus decoder, and no MP3 layers I and II. Streams play
  mono or stereo, so a multichannel Ogg Vorbis stream is folded to
  stereo (a loaded sound folds the same way at load).
  `SoundData::to_stereo` keeps its older rule for WAV files (odd channels
  right, even left, except 5.1).
- Compressed files are decoded on the calling thread: `load_*` all at
  once, streams in `update`. Nothing decodes in the audio callback, but
  nothing decodes on a worker either.
- Streams are decoded by `AudioEngine::update`; a game that stalls its
  main thread for longer than `stream_buffer_seconds` will hear a gap
  and get a `StreamUnderrun` event. At most 4096 passes of a stream's
  loop region are decoded ahead, so a region shorter than about 27
  frames keeps less than that buffer ahead. Virtual voices do not raise
  marker events.
- Images of content read faster than its rate that land between about
  20 kHz and the output's Nyquist are only partly removed (16–50 dB down
  near the top of that range). Removing them would need kernels twice as
  long on every pitched voice, or a lower top end.
- No audio input, and no device handling: that is the platform crate.

## Testing

Nobody listens to a test run, so the engine is rendered offline and
measured: levels after gain and fades, the pan law, distance curves,
Doppler by counting zero crossings, filter response against the design,
the limiter's ceiling, loops and seeks without steps, frame-exact
starts, bar-exact music transitions. `tests/scene.rs` plays a scripted
twelve seconds — music, a pass-by, footsteps, speech that ducks the
music, a snapshot — checks it renders identically twice, and leaves
`audio_scene.wav` in the build's scratch directory. `tests/hostile.rs`
is the storm described under the contract; `tests/review.rs` and
`tests/review2.rs` hold one regression per defect a review found, each
rendering the scenario that was wrong. `tests/perf.rs` is an ignored
measurement, not a gate: on a
busy machine, 64 positioned voices with a reverb and a delay bus
measured 1.2–1.4% of one core at natural pitch (best of 120 short
runs; median 1.4–2.3%), 2.4–2.7% with every voice pitched (median
4.0–4.4%), and with headphone rendering 2.1–2.3% and 3.4–3.7% (median
3.1–6.0%); eight engine generators cost about 2.3% together at any
speed, idle included. On a busier machine: sixteen percussive notes
held open cost 1.3% (as much as with a sustain); 192 engine generators
under a real-voice cap of 8 cost 4.9% (64 real ones, 39%); eight voices
read at 7.9x cost 0.8–1.2%. And `tests/engine_stress.rs` runs the two halves against each
other on two threads until every voice started is accounted for. The
strict WAV reader carries byte-layout anchors, property tests and a
replayed fuzz corpus; the wide one is fed damaged files of every
flavour it reads. `tests/codecs.rs` checks recognition, the load limit and multichannel
folding on streams built in code, and loads, streams, seeks and plays
every Ogg Vorbis and MP3 file in `$RENEW_CODEC_CORPUS` against a
reference decode beside it (skipped when the variable is unset, since the
files are not part of the repository). `tests/codecs_zero_alloc.rs` holds
the compressed stream decoders to the allocation contract on streams
built in code, and on corpus files when present.

## Manifest

Machine-readable fields — maturity, dependencies, core status — live in
`Cargo.toml` under `[package.metadata.renew]`, which is authoritative.

## Using renew-audio 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-audio = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-audio --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
