//! Sound as arithmetic: an audio engine that mixes voices, 3D
//! positioning, a bus graph with effects, synthesis and streams into an
//! interleaved buffer — and never touches a device.
//!
//! [`engine`] returns two halves. The [`AudioEngine`] stays with the game
//! and turns every call into a command on a bounded lock-free queue; the
//! [`AudioRenderer`] is handed to whatever owns the audio callback (or
//! kept, to render offline) and does the mixing in fixed blocks. Around
//! them: [`effects`] for the bus chains, [`synth`] and [`generators`] for
//! sound that is computed rather than recorded, [`Decoder`] for streams,
//! [`music`] for tracks that change on the beat, [`wave`] for WAV files in
//! every common flavour, Ogg Vorbis and MP3 loaded whole or streamed
//! ([`decode_encoded`], [`open_stream`]), and [`analysis`] for measuring
//! what came out.
//!
//! The older fixed-voice [`mixer()`] and the strict PCM16 reader
//! [`wav::parse`] are still here, unchanged.
//!
//! # Contract
//!
//! - **Nothing here touches a device, a file or a clock.** The renderer
//!   fills an interleaved `&mut [f32]` and stops; carrying that buffer to
//!   speakers is the platform crate's business. Sounds arrive as bytes
//!   the caller already holds. Time is the count of frames rendered, so
//!   an offline render given the same commands at the same points
//!   produces the same samples.
//! - **The callback path takes no lock, allocates nothing and cannot
//!   wait.** Commands, events and retired resources cross on
//!   single-producer single-consumer queues whose positions are atomics.
//!   Everything that allocates — loading, building an effect or a
//!   generator, decoding a stream ahead — happens on the game thread, and
//!   whatever the audio thread is finished with is sent back to be freed
//!   there. A gate measures the allocation half.
//! - **The callback is total.** For any commands, any parameters and any
//!   sample data, every block is mixed and every sample written is a
//!   finite number within full scale. Numbers are held to documented
//!   ranges where they enter and again on the audio thread; samples are
//!   scrubbed at decode, at load and at the input of every stage that
//!   keeps state; nothing on that thread indexes, divides or clamps with
//!   a bound a caller could have broken.
//! - **Nothing clicks by construction.** Gains, pans, pitches, filter
//!   corners and effect parameters move by ramps or one-pole smoothing;
//!   a stop is a short fade; a voice cut short leaves a decaying offset
//!   on its bus rather than a step.
//! - **Nothing a file claims is believed.** Both WAV readers check every
//!   declared length against the bytes actually present before using it,
//!   and refuse by name.
//! - **Handles are generational.** A handle to a finished voice or an
//!   unloaded sound is inert, never a different voice or sound.

// Diagnostics go through sinks; the standard output macros are banned
// in this crate by construction, not convention.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Signal processing converts between sample counts, table indices and
// floating-point time on nearly every line, and names its variables the
// way the mathematics does. These are allowed crate-wide rather than
// annotated several hundred times.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::suboptimal_flops,
    clippy::float_cmp,
    clippy::manual_midpoint
)]

pub mod analysis;
mod codec;
pub mod effects;
mod engine;
pub mod generators;
mod mixer;
pub mod music;
mod num;
mod render;
mod resample;
mod ring;
mod sound;
mod spatial;
mod spsc;
mod stream;
pub mod synth;
pub mod wav;
pub mod wave;

pub use codec::{
    AudioFormat, Mp3Decoder, OggVorbisDecoder, decode_encoded, decode_mp3, decode_ogg, open_stream,
    sniff,
};
pub use effects::Effect;
pub use engine::{
    AudioEngine, AudioError, AudioEvent, BLOCK_FRAMES, BusId, ContainerMode, Ducking, EngineConfig,
    EngineStats, FadeCurve, FinishReason, MAX_BUSES, MAX_EFFECTS, MAX_PITCH, MAX_SENDS,
    MIN_FADE_FRAMES, MIN_PITCH, Meter, PlayParams, Snapshot, SoundContainer, SoundHandle,
    SpatialMode, StartTime, VoiceHandle, engine,
};
pub use mixer::{MAX_SOUNDS, MAX_VOICES, Mixer, MixerConfig, MixerHandle, SoundId, mixer};
pub use render::AudioRenderer;
pub use sound::{Marker, SoundData};
pub use spatial::{
    Cone, DistanceLowpass, Emitter, Listener, Rolloff, distance_gain, equal_power_pan,
};
pub use stream::{Decoder, FnDecoder, MemoryDecoder};
pub use synth::{Generator, Param};
pub use wave::WavDecoder;
