//! The game-thread half of the audio engine, and the vocabulary both
//! halves share.
//!
//! [`engine`] returns two values. The [`AudioEngine`] stays with the game:
//! it owns the handles, mirrors the bus graph, pumps streams and turns
//! every call into a command on a bounded lock-free queue. The
//! [`AudioRenderer`](crate::AudioRenderer) goes to the audio callback (or
//! stays put, for offline rendering) and does the mixing. Events and
//! retired resources come back on queues of their own, so nothing is ever
//! freed on the audio thread.

use core::fmt;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::analysis::db_to_gain;
use crate::effects::Effect;
use crate::num::{GAIN_LIMIT, Limit, finite_or};
use crate::render::{AudioRenderer, IDLE_RAMP, ParamRamp};
use crate::sound::SoundData;
use crate::spatial::{Emitter, Listener};
use crate::spsc::{self, Receiver, RingReader, RingWriter, Sender};
use crate::stream::Decoder;
use crate::synth::Generator;
use crate::wave::{self, WaveError};

/// Frames mixed per internal block; commands take effect on block boundaries.
pub const BLOCK_FRAMES: usize = 128;
/// The most buses an engine holds, the master included.
pub const MAX_BUSES: usize = 32;
/// Effect slots per bus.
pub const MAX_EFFECTS: usize = 8;
/// Sends per bus.
pub const MAX_SENDS: usize = 4;
/// The shortest fade a stop, pause or resume uses, in frames: long
/// enough that cutting a voice never clicks.
pub const MIN_FADE_FRAMES: u32 = 96;
/// The slowest a voice or a bus may be pitched. A pitch of zero, or a
/// negative one, is held to this: it is not a pause and not reverse.
pub const MIN_PITCH: f32 = 1.0 / 64.0;
/// The fastest a voice or a bus may be pitched. The product of a voice's
/// pitch, its buses' pitches, Doppler and the ratio of the source rate
/// to the device rate is held to the same `1/64..=8`.
pub const MAX_PITCH: f32 = 8.0;
/// Commands that may wait on the game side for the audio thread before
/// new sounds and voices are refused.
const BACKLOG_LIMIT: usize = 1 << 16;
/// The lowest sample rate a sound or stream may have.
const MIN_SOUND_RATE: u32 = 1_000;
/// The highest sample rate a sound or stream may have.
const MAX_SOUND_RATE: u32 = 768_000;
/// The most frames a stream's ring holds, whatever its rate and the
/// configured buffer length ask for.
const MAX_STREAM_FRAMES: usize = 1 << 21;
/// The most parameters the game side remembers (for snapshots and
/// glides) of any one effect.
const MAX_EFFECT_PARAMS: usize = 256;
/// The glide-table entry of a parameter the game side does not remember.
pub(crate) const NO_RAMP: u16 = u16::MAX;

/// How 3D voices are rendered to two channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialMode {
    /// Equal-power panning from azimuth: right for loudspeakers.
    Speakers,
    /// Interaural time and level difference with head-shadow filtering:
    /// right for headphones.
    Headphones,
}

/// What an engine is built with.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct EngineConfig {
    /// Samples per frame in the buffers the renderer fills.
    pub channels: u16,
    /// Frames per second the device consumes.
    pub sample_rate: u32,
    /// Voices that may exist at once, virtual ones included.
    pub max_voices: usize,
    /// Voices actually mixed; the rest advance silently as virtual voices.
    /// A virtual sound or stream costs almost nothing. A virtual generator
    /// is moved on by `Generator::skip`: the built-in generators do that
    /// for a small fraction of what rendering costs, a generator that does
    /// not override it is rendered and the result discarded, so lowering
    /// this cap saves nothing on it.
    pub max_real_voices: usize,
    /// Sounds that may be loaded at once.
    pub max_sounds: usize,
    /// Commands that may wait between two blocks.
    pub command_capacity: usize,
    /// How 3D voices are rendered.
    pub spatial_mode: SpatialMode,
    /// Speed of sound for Doppler and interaural delay, in metres per second.
    pub speed_of_sound: f32,
    /// Whether a look-ahead limiter guards the master output.
    pub master_limiter: bool,
    /// The master limiter's ceiling, in dBFS.
    pub limiter_ceiling_db: f32,
    /// How much decoded audio a stream keeps ahead of playback, in seconds.
    pub stream_buffer_seconds: f32,
    /// Convert sounds to the device rate when they are loaded, so playing
    /// them at their natural pitch costs no interpolation.
    pub convert_on_load: bool,
    /// Seed for the engine's own randomness (containers).
    pub seed: u64,
    /// The longest compressed file (Ogg Vorbis, MP3) `load_ogg`,
    /// `load_mp3` and `load_encoded` decode into memory, in seconds;
    /// longer ones are refused with the codec's `TooLong` error and
    /// belong in a stream (`play_stream`).
    pub max_load_seconds: f32,
}

impl EngineConfig {
    /// The defaults for a device of `channels` and `sample_rate`: 256
    /// voices of which 64 are real, loudspeaker panning, limiter on.
    #[must_use]
    pub fn new(channels: u16, sample_rate: u32) -> Self {
        Self {
            channels: channels.max(1),
            sample_rate: sample_rate.max(1),
            max_voices: 256,
            max_real_voices: 64,
            max_sounds: 1024,
            command_capacity: 2048,
            spatial_mode: SpatialMode::Speakers,
            speed_of_sound: 343.0,
            master_limiter: true,
            limiter_ceiling_db: -0.3,
            stream_buffer_seconds: 2.0,
            convert_on_load: true,
            seed: 0x9E37_79B9_7F4A_7C15,
            max_load_seconds: 600.0,
        }
    }
}

/// A loaded sound. Generational: a handle to an unloaded sound plays nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SoundHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// A playing (or scheduled, or paused) voice. Generational: a handle to
/// a finished voice is inert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// A mixing bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BusId(pub(crate) u8);

impl BusId {
    /// The bus every other bus ends in.
    pub const MASTER: Self = Self(0);

    /// The bus's index, for tables kept beside the engine.
    #[must_use]
    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// When a voice starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartTime {
    /// At the next block boundary.
    Now,
    /// This many frames after the command is taken, sample-accurately.
    AfterFrames(u64),
    /// At this frame of the engine clock ([`AudioEngine::clock`]),
    /// sample-accurately; a frame already past starts at once.
    AtFrame(u64),
    /// At this frame of a bus's own clock ([`AudioEngine::bus_clock`]),
    /// which stands still while the bus is paused and runs at the bus's
    /// pitch — so the start keeps its place relative to what that bus
    /// has played, whatever happens to it in between. A bus that does
    /// not exist starts the voice at once.
    OnBus(BusId, u64),
}

/// The shape of a fade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeCurve {
    /// Straight in amplitude.
    Linear,
    /// Quarter sine: two of these crossing keep constant power.
    EqualPower,
    /// Smoothstep: gentle at both ends.
    SCurve,
}

impl FadeCurve {
    /// The gain at fade position `t` in `[0, 1]`.
    #[must_use]
    pub fn gain(self, t: f32) -> f32 {
        let t = t.limit(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EqualPower => (t * std::f32::consts::FRAC_PI_2).sin(),
            Self::SCurve => t * t * (3.0 - 2.0 * t),
        }
    }
}

/// Everything a voice is started with. Build with [`PlayParams::new`]
/// and the methods named after the fields.
///
/// Any values are accepted, and each is held where it enters the engine:
/// a volume or send gain that is not finite is silence and any is held to
/// ±64; a pitch that is not finite is 1 and any is held to
/// [`MIN_PITCH`]`..=`[`MAX_PITCH`]; a pan is held to -1..1 (not finite:
/// centre); a low-pass corner to 20 Hz..20 kHz (not finite: open); a
/// fade-in to 0..3600 s (not finite: none). In an emitter a velocity
/// coordinate that is not finite is 0, a distance, fraction, angle or
/// gain that is not finite takes the value [`Emitter::at`] gives it, and
/// each is held to its range (fractions 0..1, distances 1 mm..1e9 m,
/// angles 0..2π, gains 0..64); a position that is not finite is kept,
/// and the voice is silent until it is given a finite one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayParams {
    /// The bus the voice mixes into.
    pub bus: BusId,
    /// Linear gain.
    pub volume: f32,
    /// Stereo position for a 2D voice: −1 left .. 1 right. Mono sources
    /// pan with equal power (−3 dB at the centre); stereo sources balance.
    pub pan: f32,
    /// Playback rate: 2 is an octave up. Held to
    /// [`MIN_PITCH`]`..=`[`MAX_PITCH`] (1/64..8); zero is not a pause
    /// and a negative rate is not reverse.
    pub pitch: f32,
    /// Whether the voice loops.
    pub looping: bool,
    /// The loop region in source frames, end exclusive; defaults to the
    /// sound's own loop points, or the whole sound. Starting before the
    /// region plays the lead-in once (an intro) and then loops.
    pub loop_region: Option<(u64, u64)>,
    /// The source frame playback starts from.
    pub start_frame: u64,
    /// When the voice starts.
    pub start: StartTime,
    /// Fade-in time in seconds (0 starts at full level).
    pub fade_in: f32,
    /// The shape of this voice's fades.
    pub fade_curve: FadeCurve,
    /// Higher wins when voices compete for a real slot.
    pub priority: u8,
    /// Start paused; `resume` begins playback.
    pub paused: bool,
    /// Position in the world; `None` for a 2D voice.
    pub emitter: Option<Emitter>,
    /// An extra send to another bus, post-fader, with its gain.
    pub send: Option<(BusId, f32)>,
    /// The corner of the voice's own low-pass filter, in Hz (20 kHz and
    /// above leaves the voice untouched).
    pub lowpass_hz: f32,
}

impl Default for PlayParams {
    fn default() -> Self {
        Self {
            bus: BusId::MASTER,
            volume: 1.0,
            pan: 0.0,
            pitch: 1.0,
            looping: false,
            loop_region: None,
            start_frame: 0,
            start: StartTime::Now,
            fade_in: 0.0,
            fade_curve: FadeCurve::Linear,
            priority: 128,
            paused: false,
            emitter: None,
            send: None,
            lowpass_hz: 20_000.0,
        }
    }
}

impl PlayParams {
    /// A 2D one-shot on the master bus at unity gain.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the bus.
    #[must_use]
    pub fn bus(mut self, bus: BusId) -> Self {
        self.bus = bus;
        self
    }

    /// Set the linear gain.
    #[must_use]
    pub fn volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    /// Set the 2D pan.
    #[must_use]
    pub fn pan(mut self, pan: f32) -> Self {
        self.pan = pan;
        self
    }

    /// Set the playback rate.
    #[must_use]
    pub fn pitch(mut self, pitch: f32) -> Self {
        self.pitch = pitch;
        self
    }

    /// Loop the voice.
    #[must_use]
    pub fn looping(mut self, looping: bool) -> Self {
        self.looping = looping;
        self
    }

    /// Loop over `start..end` source frames.
    #[must_use]
    pub fn loop_region(mut self, start: u64, end: u64) -> Self {
        self.looping = true;
        self.loop_region = Some((start, end));
        self
    }

    /// Start playback from this source frame.
    #[must_use]
    pub fn start_frame(mut self, frame: u64) -> Self {
        self.start_frame = frame;
        self
    }

    /// Set when the voice starts.
    #[must_use]
    pub fn start(mut self, start: StartTime) -> Self {
        self.start = start;
        self
    }

    /// Fade in over `seconds`.
    #[must_use]
    pub fn fade_in(mut self, seconds: f32) -> Self {
        self.fade_in = seconds;
        self
    }

    /// Set the shape of the voice's fades.
    #[must_use]
    pub fn fade_curve(mut self, curve: FadeCurve) -> Self {
        self.fade_curve = curve;
        self
    }

    /// Set the priority.
    #[must_use]
    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Start paused.
    #[must_use]
    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    /// Place the voice in the world.
    #[must_use]
    pub fn emitter(mut self, emitter: Emitter) -> Self {
        self.emitter = Some(emitter);
        self
    }

    /// Also send the voice to `bus` at `gain`.
    #[must_use]
    pub fn send(mut self, bus: BusId, gain: f32) -> Self {
        self.send = Some((bus, gain));
        self
    }

    /// Low-pass the voice at `hz`.
    #[must_use]
    pub fn lowpass(mut self, hz: f32) -> Self {
        self.lowpass_hz = hz;
        self
    }
}

/// Why a voice finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// The source reached its end.
    Ended,
    /// `stop` was called (or its sound was unloaded).
    Stopped,
    /// A more important voice took its slot.
    Stolen,
}

/// Something the audio thread tells the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEvent {
    /// A voice is gone; its handle is now inert.
    VoiceFinished {
        /// The voice.
        voice: VoiceHandle,
        /// Why it finished.
        reason: FinishReason,
    },
    /// Playback crossed a marker in the voice's sound.
    Marker {
        /// The voice.
        voice: VoiceHandle,
        /// The marker's identifier.
        id: u32,
    },
    /// The voice wrapped from the end of its loop to the start.
    Looped {
        /// The voice.
        voice: VoiceHandle,
    },
    /// A stream ran out of decoded audio and played silence until more
    /// arrived: `update` is not being called often enough.
    StreamUnderrun {
        /// The voice.
        voice: VoiceHandle,
    },
}

/// Why an engine call was refused. New reasons may be added in later
/// releases, so a `match` on it needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioError {
    /// Every sound slot is in use.
    TooManySounds,
    /// Every bus slot is in use.
    TooManyBuses,
    /// The bus does not exist.
    UnknownBus,
    /// Every effect slot on the bus is in use.
    TooManyEffects,
    /// Every send slot on the bus is in use.
    TooManySends,
    /// The send would route a bus into itself.
    SendCycle,
    /// New work was refused: 65 536 commands are already waiting on the
    /// game side because the audio thread has not taken them (it has not
    /// run for a long while; see `AudioEngine::pending_commands`).
    QueueFull,
    /// The sound has no samples or an unusable format.
    EmptySound,
    /// The sound's (or stream's) sample rate is outside 1 kHz..768 kHz.
    UnsupportedRate,
    /// The bytes are not a readable WAV file.
    Wave(WaveError),
    /// The bytes are not a decodable Ogg Vorbis stream.
    Vorbis(renew_vorbis::VorbisError),
    /// The bytes are not a decodable MP3 stream.
    Mp3(renew_mp3::Mp3Error),
    /// The bytes are in none of the formats this crate reads.
    UnknownFormat,
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManySounds => write!(f, "every sound slot is in use"),
            Self::TooManyBuses => write!(f, "every bus slot is in use"),
            Self::UnknownBus => write!(f, "no such bus"),
            Self::TooManyEffects => write!(f, "every effect slot on the bus is in use"),
            Self::TooManySends => write!(f, "every send slot on the bus is in use"),
            Self::SendCycle => write!(f, "the send would route a bus into itself"),
            Self::QueueFull => write!(
                f,
                "the audio thread has not run for a long while; new work is refused"
            ),
            Self::EmptySound => write!(f, "the sound has no playable samples"),
            Self::UnsupportedRate => write!(f, "the sample rate is outside 1 kHz..768 kHz"),
            Self::Wave(error) => write!(f, "{error}"),
            Self::Vorbis(error) => write!(f, "{error}"),
            Self::Mp3(error) => write!(f, "{error}"),
            Self::UnknownFormat => write!(f, "the bytes are not WAV, Ogg Vorbis or MP3"),
        }
    }
}

impl std::error::Error for AudioError {}

impl From<WaveError> for AudioError {
    fn from(error: WaveError) -> Self {
        Self::Wave(error)
    }
}

/// Side-chain ducking: a bus is turned down while another is loud.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ducking {
    /// The bus whose level drives the ducking.
    pub key: BusId,
    /// Key level above which ducking starts, in dBFS.
    pub threshold_db: f32,
    /// Key dB above the threshold per dB of reduction left over
    /// (4 means 12 dB over ducks by 9 dB).
    pub ratio: f32,
    /// Time to duck, in seconds.
    pub attack: f32,
    /// Time to recover, in seconds.
    pub release: f32,
    /// The most the bus is ever turned down, in dB.
    pub max_reduction_db: f32,
}

impl Ducking {
    /// Ducking keyed from `key` with dialogue-over-music defaults.
    #[must_use]
    pub fn keyed_from(key: BusId) -> Self {
        Self {
            key,
            threshold_db: -30.0,
            ratio: 4.0,
            attack: 0.05,
            release: 0.4,
            max_reduction_db: 12.0,
        }
    }
}

/// The level of a bus since its meter was last read, after its fader
/// (see `AudioEngine::meter`, which resets it).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Meter {
    /// Largest absolute sample since the last read, left and right.
    pub peak: [f32; 2],
    /// Largest root-mean-square level of one block since the last read,
    /// left and right.
    pub rms: [f32; 2],
}

/// A named mix state: bus volumes and effect parameters that can be
/// applied or blended over time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Volume per bus.
    pub bus_volumes: Vec<(BusId, f32)>,
    /// Effect parameter values as (bus, slot, parameter, value).
    pub effect_params: Vec<(BusId, usize, u32, f32)>,
}

impl Snapshot {
    /// An empty snapshot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a bus volume.
    #[must_use]
    pub fn bus_volume(mut self, bus: BusId, volume: f32) -> Self {
        self.bus_volumes.push((bus, volume));
        self
    }

    /// Add an effect parameter value.
    #[must_use]
    pub fn effect_param(mut self, bus: BusId, slot: usize, param: u32, value: f32) -> Self {
        self.effect_params.push((bus, slot, param, value));
        self
    }
}

/// How a [`SoundContainer`] picks its next sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerMode {
    /// Any sound, never the same one twice running.
    Random,
    /// Every sound once in random order, then reshuffle.
    Shuffle,
    /// In order, wrapping.
    RoundRobin,
}

/// A set of interchangeable sounds played with variation — footsteps,
/// impacts, anything that should not sound identical twice.
#[derive(Debug, Clone)]
pub struct SoundContainer {
    /// The sounds to choose from.
    pub sounds: Vec<SoundHandle>,
    /// How the next one is chosen.
    pub mode: ContainerMode,
    /// Random pitch offset range, in semitones either way.
    pub pitch_variation: f32,
    /// Random attenuation range, in dB (the sound is never made louder).
    pub volume_variation_db: f32,
    /// The most voices of this container alive at once (0 for no limit);
    /// the oldest is stopped to make room.
    pub max_instances: usize,
    next: usize,
    last: Option<usize>,
    bag: Vec<usize>,
    /// How many sounds there were when `bag` was filled.
    bag_len: usize,
    live: Vec<VoiceHandle>,
}

impl SoundContainer {
    /// A container over `sounds`.
    #[must_use]
    pub fn new(sounds: Vec<SoundHandle>, mode: ContainerMode) -> Self {
        Self {
            sounds,
            mode,
            pitch_variation: 0.0,
            volume_variation_db: 0.0,
            max_instances: 0,
            next: 0,
            last: None,
            bag: Vec::new(),
            bag_len: 0,
            live: Vec::new(),
        }
    }

    /// Vary pitch by up to `semitones` either way.
    #[must_use]
    pub fn with_pitch_variation(mut self, semitones: f32) -> Self {
        self.pitch_variation = semitones;
        self
    }

    /// Attenuate by up to `db` at random.
    #[must_use]
    pub fn with_volume_variation(mut self, db: f32) -> Self {
        self.volume_variation_db = db;
        self
    }

    /// Limit the voices alive at once.
    #[must_use]
    pub fn with_max_instances(mut self, count: usize) -> Self {
        self.max_instances = count;
        self
    }
}

/// Counters describing the engine right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineStats {
    /// Voices being mixed.
    pub real_voices: u32,
    /// Voices advancing silently because the real-voice cap was reached.
    pub virtual_voices: u32,
    /// Voice handles in use on the game side.
    pub active_handles: u32,
    /// Streams being decoded.
    pub streams: u32,
}

/// A point in a stream's ring at which its source position jumps: a
/// loop wrapping round.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamMark {
    /// The ring's absolute sample count at the jump.
    pub(crate) at: u64,
    /// The source frame the sample there came from.
    pub(crate) frame: u64,
    /// The jump is a loop wrapping (worth an event).
    pub(crate) looped: bool,
}

/// The audio thread's end of a stream.
pub(crate) struct StreamSource {
    pub(crate) reader: RingReader,
    pub(crate) marks: Receiver<StreamMark>,
}

/// When a stop takes effect.
#[derive(Debug, Clone, Copy)]
pub(crate) enum When {
    /// At an engine-clock frame.
    Frame(u64),
    /// At a frame of a bus's own clock.
    Bus(u8, u64),
}

/// What a voice plays.
pub(crate) enum Source {
    None,
    Sound(u32),
    Generator(Box<dyn Generator>),
    Stream(StreamSource),
}

/// Everything the renderer needs to start a voice.
pub(crate) struct VoiceStart {
    pub(crate) voice: VoiceHandle,
    pub(crate) source: Source,
    pub(crate) channels: u16,
    pub(crate) source_rate: u32,
    pub(crate) params: PlayParams,
    pub(crate) fade_in_frames: u32,
}

pub(crate) enum Command {
    LoadSound {
        index: u32,
        data: Arc<SoundData>,
    },
    UnloadSound {
        index: u32,
    },
    Play(VoiceStart),
    Stop {
        voice: VoiceHandle,
        fade_frames: u32,
        curve: Option<FadeCurve>,
        at: Option<When>,
    },
    Pause {
        voice: VoiceHandle,
        fade_frames: u32,
    },
    Resume {
        voice: VoiceHandle,
        fade_frames: u32,
    },
    Seek {
        voice: VoiceHandle,
        frame: u64,
        discard_to: u64,
    },
    SetVolume {
        voice: VoiceHandle,
        volume: f32,
        ramp_frames: u32,
    },
    SetPitch {
        voice: VoiceHandle,
        pitch: f32,
        ramp_frames: u32,
    },
    SetPan {
        voice: VoiceHandle,
        pan: f32,
    },
    SetLooping {
        voice: VoiceHandle,
        looping: bool,
    },
    SetSend {
        voice: VoiceHandle,
        bus: u8,
        gain: f32,
    },
    SetEmitter {
        voice: VoiceHandle,
        emitter: Option<Emitter>,
    },
    SetEmitterPosition {
        voice: VoiceHandle,
        position: [f32; 3],
        velocity: [f32; 3],
    },
    SetOcclusion {
        voice: VoiceHandle,
        occlusion: f32,
    },
    SetListener(Listener),
    SetReverbBus {
        bus: Option<u8>,
    },
    CreateBus {
        bus: u8,
        parent: u8,
    },
    SetBusOrder {
        order: [u8; MAX_BUSES],
        count: u8,
    },
    SetBusVolume {
        bus: u8,
        volume: f32,
        ramp_frames: u32,
    },
    SetBusDuckGain {
        bus: u8,
        gain: f32,
        ramp_frames: u32,
    },
    SetBusPaused {
        bus: u8,
        paused: bool,
        fade_frames: u32,
    },
    StopBus {
        bus: u8,
        fade_frames: u32,
    },
    SetLowpass {
        voice: VoiceHandle,
        cutoff: f32,
    },
    SetBusPitch {
        bus: u8,
        pitch: f32,
        ramp_frames: u32,
    },
    SetBusMute {
        bus: u8,
        mute: bool,
    },
    SetBusSend {
        bus: u8,
        target: u8,
        gain: f32,
    },
    SetBusDucking {
        bus: u8,
        ducking: Option<Ducking>,
    },
    SetEffect {
        bus: u8,
        slot: u8,
        effect: Box<dyn Effect>,
        /// Its glide table: one entry per parameter the game side can
        /// remember of it, allocated here so the audio thread never has to.
        ramps: Box<[ParamRamp]>,
    },
    RemoveEffect {
        bus: u8,
        slot: u8,
    },
    SetEffectParam {
        bus: u8,
        slot: u8,
        param: u32,
        /// The parameter's entry in the effect's glide table, or
        /// [`NO_RAMP`] for one the game side does not remember.
        ramp: u16,
        value: f32,
        /// Where the glide starts, when none is already under way.
        from: f32,
        ramp_frames: u32,
    },
    SetEffectBypass {
        bus: u8,
        slot: u8,
        bypass: bool,
    },
}

impl Command {
    /// For a command that only sets a value: what it sets. Two commands
    /// with the same key are the same setting, and only the later
    /// matters. Everything else returns `None` and is never reordered
    /// or merged.
    fn key(&self) -> Option<(u8, u64, u32)> {
        let voice =
            |handle: &VoiceHandle| (u64::from(handle.generation) << 32) | u64::from(handle.index);
        Some(match self {
            Self::SetVolume { voice: v, .. } => (1, voice(v), 0),
            Self::SetPitch { voice: v, .. } => (2, voice(v), 0),
            Self::SetPan { voice: v, .. } => (3, voice(v), 0),
            Self::SetLooping { voice: v, .. } => (4, voice(v), 0),
            Self::SetSend { voice: v, .. } => (5, voice(v), 0),
            Self::SetEmitterPosition { voice: v, .. } => (6, voice(v), 0),
            Self::SetOcclusion { voice: v, .. } => (7, voice(v), 0),
            Self::SetLowpass { voice: v, .. } => (8, voice(v), 0),
            Self::SetListener(_) => (9, 0, 0),
            Self::SetReverbBus { .. } => (10, 0, 0),
            Self::SetBusOrder { .. } => (11, 0, 0),
            Self::SetBusVolume { bus, .. } => (12, u64::from(*bus), 0),
            Self::SetBusDuckGain { bus, .. } => (13, u64::from(*bus), 0),
            Self::SetBusPitch { bus, .. } => (14, u64::from(*bus), 0),
            Self::SetBusPaused { bus, .. } => (15, u64::from(*bus), 0),
            Self::SetBusMute { bus, .. } => (16, u64::from(*bus), 0),
            Self::SetBusSend { bus, target, .. } => (17, u64::from(*bus), u32::from(*target)),
            Self::SetBusDucking { bus, .. } => (18, u64::from(*bus), 0),
            Self::SetEffectParam {
                bus, slot, param, ..
            } => (19, (u64::from(*bus) << 8) | u64::from(*slot), *param),
            Self::SetEffectBypass { bus, slot, .. } => {
                (20, (u64::from(*bus) << 8) | u64::from(*slot), 0)
            }
            _ => return None,
        })
    }

    /// Commands that start something new, which a long stall may refuse.
    fn is_new_work(&self) -> bool {
        matches!(
            self,
            Self::LoadSound { .. } | Self::Play(_) | Self::SetEffect { .. }
        )
    }
}

/// Things the audio thread hands back to be freed on the game thread.
#[expect(
    dead_code,
    reason = "carried only so that the drop happens on the game thread"
)]
pub(crate) enum Garbage {
    Sound(Arc<SoundData>),
    Generator(Box<dyn Generator>),
    Effect(Box<dyn Effect>),
    Ramps(Box<[ParamRamp]>),
    Stream(StreamSource),
}

/// State both halves read: the clock, meters, positions and counters.
pub(crate) struct Shared {
    pub(crate) clock: AtomicU64,
    pub(crate) meters: Vec<[AtomicU32; 4]>,
    pub(crate) positions: Vec<AtomicU64>,
    pub(crate) real_voices: AtomicU32,
    pub(crate) virtual_voices: AtomicU32,
    /// Each bus's own clock, as the bits of an `f64`.
    pub(crate) bus_time: Vec<AtomicU64>,
    /// How loud each voice is at the output — or will be, for one held by
    /// a pause or a mute — as the bits of an `f32`: what stealing ranks.
    pub(crate) audibility: Vec<AtomicU32>,
}

#[derive(Clone, Copy)]
struct VoiceSlot {
    generation: u32,
    active: bool,
    stream: bool,
    priority: u8,
    /// Order of allocation: the lowest is the oldest.
    seq: u64,
}

struct StreamState {
    voice: VoiceHandle,
    decoder: Box<dyn Decoder>,
    writer: RingWriter,
    channels: usize,
    looping: bool,
    loop_start: u64,
    loop_end: u64,
    position: u64,
    finished: bool,
    scratch: Vec<f32>,
    /// Where the source position jumps, for the audio thread to follow.
    marks: Sender<StreamMark>,
    /// Ring space kept back from ordinary decoding, in frames, so that
    /// after a seek the audio from the new position can be staged before
    /// the old is thrown away.
    reserve: usize,
    /// The loop's end was reached while every wrap decoded ahead was
    /// still waiting to be played: the wrap is owed before anything more
    /// is decoded.
    wrap_pending: bool,
}

impl StreamState {
    /// Decode ahead until the ring is full, the stream is done, or
    /// `budget` frames have been decoded in this call — so that starting
    /// a stream, or catching up after a stall, is spread over a few
    /// frames of the game rather than paid at once.
    fn pump(&mut self, mut budget: usize, into_reserve: bool) {
        let scratch_frames = self.scratch.len() / self.channels;
        let reserve = if into_reserve { 0 } else { self.reserve };
        let mut guard = 0;
        while !self.finished && budget > 0 && guard < 4096 {
            guard += 1;
            let free = (self.writer.free() / self.channels).saturating_sub(reserve);
            if free < 64 {
                break;
            }
            if self.wrap_pending {
                // Looping turned off meanwhile: carry on past the end.
                if self.looping {
                    if self.marks.is_full() {
                        break;
                    }
                    self.wrap_or_finish(false);
                }
                self.wrap_pending = false;
                continue;
            }
            let mut want = free.min(scratch_frames).min(budget);
            if self.looping && self.loop_end > self.position {
                want = want.min((self.loop_end - self.position).min(usize::MAX as u64) as usize);
            }
            let before = self.position;
            let got = if want == 0 {
                0
            } else {
                self.decoder
                    .read(&mut self.scratch[..want * self.channels])
                    .min(want)
            };
            if got > 0 {
                self.writer.write(&self.scratch[..got * self.channels]);
                self.position = self.position.saturating_add(got as u64);
                budget = budget.saturating_sub(got);
            }
            // Reaching the end of the region from inside it wraps; a stream
            // started past the region plays to its end first, as a sound does.
            let at_loop_end =
                self.looping && before < self.loop_end && self.position >= self.loop_end;
            if got == 0 || at_loop_end {
                let empty_loop = got == 0 && self.position <= self.loop_start;
                if self.looping && !empty_loop && self.marks.is_full() {
                    // Every wrap already decoded is still waiting to be
                    // played. One more would have no mark to say where it
                    // is, so decoding stops at the loop's end until the
                    // audio thread has caught up (a short loop region
                    // simply keeps less audio ahead), and the wrap is
                    // made first thing then.
                    self.wrap_pending = true;
                    break;
                }
                self.wrap_or_finish(empty_loop);
            }
        }
    }

    /// At the loop's end, go round; at the end of the source, finish.
    fn wrap_or_finish(&mut self, empty_loop: bool) {
        if self.looping && !empty_loop && self.decoder.seek(self.loop_start) {
            self.position = self.loop_start;
            // Tell the audio thread where the wrap is, so the voice's
            // position and its loop notice follow it. There is room: only
            // this side fills the queue.
            let _ = self.marks.push(StreamMark {
                at: self.writer.written(),
                frame: self.loop_start,
                looped: true,
            });
        } else {
            self.finished = true;
            self.writer.set_ended(true);
        }
    }
}

struct BusMirror {
    name: String,
    parent: u8,
    volume: f32,
    mute: bool,
    solo: bool,
    effective_mute: bool,
    sends: Vec<u8>,
    effects: [bool; MAX_EFFECTS],
}

/// The game-thread handle to the audio engine.
pub struct AudioEngine {
    config: EngineConfig,
    commands: Sender<Command>,
    events: Receiver<AudioEvent>,
    garbage: Receiver<Garbage>,
    shared: Arc<Shared>,
    sounds: Vec<Option<Arc<SoundData>>>,
    sound_generations: Vec<u32>,
    voices: Vec<VoiceSlot>,
    free_voices: Vec<u32>,
    streams: Vec<StreamState>,
    buses: Vec<BusMirror>,
    effect_values: Vec<(u8, u8, u32, f32)>,
    /// `(bus, slot, param, range)` for every parameter an effect stated
    /// a range for when it was added.
    effect_ranges: Vec<(u8, u8, u32, (f32, f32))>,
    pending: VecDeque<AudioEvent>,
    /// Commands the queue had no room for, in order, waiting for the
    /// audio thread to make some.
    backlog: VecDeque<Command>,
    random: u64,
    next_seq: u64,
}

/// What a voice is started with, every number held as the
/// [`PlayParams`] documentation states.
fn sanitized_params(params: &PlayParams) -> PlayParams {
    use crate::spatial::OPEN_CUTOFF;
    let mut sane = *params;
    sane.volume = finite_or(params.volume, 0.0).limit(-GAIN_LIMIT, GAIN_LIMIT);
    sane.pitch = finite_or(params.pitch, 1.0).limit(MIN_PITCH, MAX_PITCH);
    sane.pan = finite_or(params.pan, 0.0).limit(-1.0, 1.0);
    sane.lowpass_hz = finite_or(params.lowpass_hz, OPEN_CUTOFF).limit(20.0, OPEN_CUTOFF);
    sane.fade_in = finite_or(params.fade_in, 0.0).limit(0.0, 3600.0);
    sane.send = params
        .send
        .map(|(bus, gain)| (bus, finite_or(gain, 0.0).limit(-GAIN_LIMIT, GAIN_LIMIT)));
    sane.emitter = params.emitter.as_ref().map(Emitter::sanitized);
    sane
}

/// Build an engine: the half the game keeps and the half that mixes.
///
/// Hand the [`AudioRenderer`] to the device callback
/// (`move |out| renderer.fill(out)`), or keep it and call `fill`
/// yourself to render offline.
#[must_use]
pub fn engine(config: EngineConfig) -> (AudioEngine, AudioRenderer) {
    // The fields are public, so whatever `EngineConfig::new` made sure of
    // is made sure of again here.
    let mut config = config;
    config.channels = config.channels.clamp(1, 64);
    config.sample_rate = config.sample_rate.clamp(1_000, 768_000);
    config.speed_of_sound = crate::num::finite_or(config.speed_of_sound, 343.0).limit(1.0, 1.0e5);
    config.limiter_ceiling_db =
        crate::num::finite_or(config.limiter_ceiling_db, -0.3).limit(-60.0, 0.0);
    config.stream_buffer_seconds =
        crate::num::finite_or(config.stream_buffer_seconds, 2.0).limit(0.1, 30.0);
    config.command_capacity = config.command_capacity.min(1 << 20);
    config.max_voices = config.max_voices.clamp(1, 4096);
    config.max_real_voices = config.max_real_voices.clamp(1, config.max_voices);
    config.max_sounds = config.max_sounds.clamp(1, 1 << 20);
    config.command_capacity = config.command_capacity.max(64);
    let (command_tx, command_rx) = spsc::queue(config.command_capacity);
    let (event_tx, event_rx) = spsc::queue(config.max_voices * 4 + 256);
    let (garbage_tx, garbage_rx) = spsc::queue(config.max_voices * 2 + 256);
    let shared = Arc::new(Shared {
        clock: AtomicU64::new(0),
        meters: (0..MAX_BUSES)
            .map(|_| [const { AtomicU32::new(0) }; 4])
            .collect(),
        positions: (0..config.max_voices).map(|_| AtomicU64::new(0)).collect(),
        real_voices: AtomicU32::new(0),
        virtual_voices: AtomicU32::new(0),
        bus_time: (0..MAX_BUSES).map(|_| AtomicU64::new(0)).collect(),
        audibility: (0..config.max_voices).map(|_| AtomicU32::new(0)).collect(),
    });
    let renderer = AudioRenderer::new(
        config,
        command_rx,
        event_tx,
        garbage_tx,
        Arc::clone(&shared),
    );
    let master = BusMirror {
        name: "master".to_string(),
        parent: 0,
        volume: 1.0,
        mute: false,
        solo: false,
        effective_mute: false,
        sends: Vec::new(),
        effects: [false; MAX_EFFECTS],
    };
    let engine = AudioEngine {
        config,
        commands: command_tx,
        events: event_rx,
        garbage: garbage_rx,
        shared,
        sounds: Vec::new(),
        sound_generations: Vec::new(),
        voices: vec![
            VoiceSlot {
                generation: 0,
                active: false,
                stream: false,
                priority: 0,
                seq: 0,
            };
            config.max_voices
        ],
        free_voices: (0..config.max_voices as u32).rev().collect(),
        streams: Vec::new(),
        buses: vec![master],
        effect_values: Vec::new(),
        effect_ranges: Vec::new(),
        pending: VecDeque::new(),
        backlog: VecDeque::new(),
        random: config.seed | 1,
        next_seq: 0,
    };
    (engine, renderer)
}

impl AudioEngine {
    /// The configuration the engine was built with.
    #[must_use]
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Commands waiting on the game side because the audio thread has not
    /// taken them yet. Zero in steady state; it grows only while the
    /// renderer is not running (a stalled or lost device). A game that sees
    /// it grow across frames while [`clock`](Self::clock) stands still has
    /// lost its output and can rebuild the engine: nothing else frees what
    /// waits here, and new sounds, voices and effects are refused once
    /// 65 536 commands are waiting.
    #[must_use]
    pub fn pending_commands(&self) -> usize {
        self.backlog.len()
    }

    /// Queue a command for the audio thread. Nothing is dropped: when
    /// the queue is full — the callback has stalled, or the game is far
    /// ahead of it — the command waits here, in order, and goes across
    /// as room appears. While it waits, a later setting of the same
    /// value replaces it, so a stall cannot pile up a slider's history.
    /// Only new work (a sound, a voice, an effect) is ever refused, and
    /// only once `BACKLOG_LIMIT` commands are already waiting.
    fn send(&mut self, command: Command) -> bool {
        self.flush_backlog();
        if !self.backlog.is_empty() {
            return self.defer(command);
        }
        match self.commands.push(command) {
            Ok(()) => true,
            Err(command) => self.defer(command),
        }
    }

    fn flush_backlog(&mut self) {
        while let Some(command) = self.backlog.pop_front() {
            if let Err(command) = self.commands.push(command) {
                self.backlog.push_front(command);
                break;
            }
        }
    }

    fn defer(&mut self, command: Command) -> bool {
        if let Some(key) = command.key() {
            // Settings commute with each other but not with anything
            // else, so the search stops at the first command that is not
            // one.
            let oldest = self.backlog.len().saturating_sub(512);
            for index in (oldest..self.backlog.len()).rev() {
                match self.backlog[index].key() {
                    Some(other) if other == key => {
                        self.backlog[index] = command;
                        return true;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
        let limit = if command.is_new_work() {
            BACKLOG_LIMIT
        } else {
            BACKLOG_LIMIT * 4
        };
        if self.backlog.len() >= limit {
            return false;
        }
        self.backlog.push_back(command);
        true
    }

    fn frames(&self, seconds: f32) -> u32 {
        (seconds.max(0.0) * self.config.sample_rate as f32).round() as u32
    }

    fn next_random(&mut self) -> f32 {
        let mut x = self.random;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random = x;
        (x >> 40) as f32 / 16_777_216.0
    }

    // ---- sounds -------------------------------------------------------

    /// Load a decoded sound. More than two channels fold to stereo, and
    /// with `convert_on_load` the sound is resampled to the device rate
    /// (unless that would make it more than sixteen times longer, in
    /// which case it keeps its rate and is converted as it plays).
    /// Samples that are not numbers become silence and anything beyond
    /// ±8 is held there.
    ///
    /// # Errors
    ///
    /// [`AudioError::EmptySound`] for a sound with no frames,
    /// [`AudioError::UnsupportedRate`] for a sample rate outside
    /// 1 kHz..768 kHz, [`AudioError::TooManySounds`] when the bank is full, and
    /// [`AudioError::QueueFull`] when the command could not be queued.
    pub fn load_sound(&mut self, data: SoundData) -> Result<SoundHandle, AudioError> {
        if data.frames() == 0 || data.sample_rate == 0 {
            return Err(AudioError::EmptySound);
        }
        if !(MIN_SOUND_RATE..=MAX_SOUND_RATE).contains(&data.sample_rate) {
            return Err(AudioError::UnsupportedRate);
        }
        let mut data = if data.channels > 2 {
            data.to_stereo()
        } else {
            data
        };
        // Whatever the samples hold, what is mixed is a number of sane size.
        data.sanitize();
        // Converted when that costs a bounded amount of memory; a sound
        // far below the device rate keeps its own rate and is converted
        // as it plays.
        if self.config.convert_on_load && data.sample_rate != self.config.sample_rate {
            data = data.resampled(self.config.sample_rate);
        }
        let index = match self.sounds.iter().position(Option::is_none) {
            Some(index) => index,
            None if self.sounds.len() < self.config.max_sounds => {
                self.sounds.push(None);
                self.sound_generations.push(0);
                self.sounds.len() - 1
            }
            None => return Err(AudioError::TooManySounds),
        };
        let data = Arc::new(data);
        if !self.send(Command::LoadSound {
            index: index as u32,
            data: Arc::clone(&data),
        }) {
            return Err(AudioError::QueueFull);
        }
        self.sounds[index] = Some(data);
        Ok(SoundHandle {
            index: index as u32,
            generation: self.sound_generations[index],
        })
    }

    /// Decode a WAV file (any flavour [`wave::decode`] reads) and load it.
    ///
    /// # Errors
    ///
    /// [`AudioError::Wave`] when the bytes are refused, otherwise as
    /// [`load_sound`](Self::load_sound).
    pub fn load_wav(&mut self, bytes: &[u8]) -> Result<SoundHandle, AudioError> {
        self.load_sound(wave::decode(bytes)?)
    }

    /// Unload a sound; voices playing it stop.
    pub fn unload_sound(&mut self, sound: SoundHandle) {
        let index = sound.index as usize;
        if self.sound(sound).is_some() && self.send(Command::UnloadSound { index: sound.index }) {
            self.sounds[index] = None;
            self.sound_generations[index] = self.sound_generations[index].wrapping_add(1);
        }
    }

    /// The loaded data behind a handle (as converted at load).
    #[must_use]
    pub fn sound(&self, sound: SoundHandle) -> Option<&SoundData> {
        let index = sound.index as usize;
        if self.sound_generations.get(index) == Some(&sound.generation) {
            self.sounds.get(index)?.as_deref()
        } else {
            None
        }
    }

    // ---- voices -------------------------------------------------------

    /// Take a free voice handle, or — when every handle is in use — steal
    /// a voice of the lowest priority not above `priority`: among those,
    /// the one that is quietest at the output, and the oldest of equals.
    /// A paused voice, and one on a paused or muted bus, is ranked by the
    /// level it will have when it is let go again, not as silent.
    fn allocate_voice(&mut self, stream: bool, priority: u8) -> Option<VoiceHandle> {
        self.next_seq += 1;
        let seq = self.next_seq;
        let index = if let Some(index) = self.free_voices.pop() {
            index
        } else {
            let shared = &self.shared;
            let loudness = |index: usize| {
                shared
                    .audibility
                    .get(index)
                    .map_or(0.0, |cell| f32::from_bits(cell.load(Ordering::Relaxed)))
            };
            let victim = self
                .voices
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.active && slot.priority <= priority)
                .min_by(|(a_index, a), (b_index, b)| {
                    a.priority
                        .cmp(&b.priority)
                        .then(loudness(*a_index).total_cmp(&loudness(*b_index)))
                        .then(a.seq.cmp(&b.seq))
                })
                .map(|(index, _)| index as u32)?;
            let slot = &mut self.voices[victim as usize];
            let stolen = VoiceHandle {
                index: victim,
                generation: slot.generation,
            };
            slot.generation = slot.generation.wrapping_add(1);
            if slot.stream {
                self.streams.retain(|state| state.voice != stolen);
            }
            self.pending.push_back(AudioEvent::VoiceFinished {
                voice: stolen,
                reason: FinishReason::Stolen,
            });
            victim
        };
        let slot = &mut self.voices[index as usize];
        slot.active = true;
        slot.stream = stream;
        slot.priority = priority;
        slot.seq = seq;
        Some(VoiceHandle {
            index,
            generation: slot.generation,
        })
    }

    fn release_voice(&mut self, index: u32) {
        let slot = &mut self.voices[index as usize];
        if slot.active {
            slot.active = false;
            slot.generation = slot.generation.wrapping_add(1);
            self.free_voices.push(index);
        }
    }

    fn start(
        &mut self,
        source: Source,
        channels: u16,
        source_rate: u32,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        let params = sanitized_params(params);
        let stream = matches!(source, Source::Stream(_));
        let voice = self.allocate_voice(stream, params.priority)?;
        // Until the audio thread has measured it, a new voice counts as
        // being as loud as it was asked to be — not as silent, which
        // would make it the first to be stolen.
        if let Some(cell) = self.shared.audibility.get(voice.index as usize) {
            cell.store(params.volume.abs().to_bits(), Ordering::Relaxed);
        }
        let command = Command::Play(VoiceStart {
            voice,
            source,
            channels,
            source_rate,
            params,
            fade_in_frames: self.frames(params.fade_in),
        });
        if self.send(command) {
            Some(voice)
        } else {
            self.release_voice(voice.index);
            None
        }
    }

    /// Play a loaded sound. `None` when no voice handle is free, the
    /// sound is unknown, or new work is being refused because the audio
    /// thread has not run for a long while (see
    /// [`pending_commands`](Self::pending_commands)).
    pub fn play(&mut self, sound: SoundHandle, params: &PlayParams) -> Option<VoiceHandle> {
        let data = self.sound(sound)?;
        let (channels, rate) = (data.channels, data.sample_rate);
        self.start(Source::Sound(sound.index), channels, rate, params)
    }

    /// Play a generator as a voice. It renders at the device rate; the
    /// voice's pitch resamples what it produces.
    pub fn play_generator(
        &mut self,
        mut generator: Box<dyn Generator>,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        generator.prepare(self.config.sample_rate as f32);
        let channels = generator.channels().clamp(1, 2);
        let rate = self.config.sample_rate;
        self.start(Source::Generator(generator), channels, rate, params)
    }

    /// Play a decoder as a stream: frames are decoded a little ahead of
    /// playback by [`update`](Self::update), never all at once. Looping
    /// and the loop region are honoured sample-exactly by the pump. At
    /// most 4096 passes of a loop region are decoded ahead, so a region
    /// shorter than about 27 frames keeps less than the configured buffer
    /// ahead of playback (loops that short belong in a loaded sound).
    pub fn play_stream(
        &mut self,
        mut decoder: Box<dyn Decoder>,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        let channels = usize::from(decoder.channels());
        let rate = decoder.sample_rate();
        // A decoder is somebody else's code reading somebody else's
        // file: what it reports is checked before it sizes anything.
        if channels == 0 || channels > 2 || !(MIN_SOUND_RATE..=MAX_SOUND_RATE).contains(&rate) {
            return None;
        }
        let reserve = (rate as usize / 4).max(1024);
        let buffered = ((self.config.stream_buffer_seconds.limit(0.1, 30.0) * rate as f32)
            as usize)
            .clamp(4096, MAX_STREAM_FRAMES);
        let (writer, reader) = spsc::sample_ring((buffered + reserve) * channels);
        let total = decoder.total_frames();
        let (loop_start, loop_end) = match params.loop_region {
            Some((start, end)) if end > start => (start, end),
            _ => (0, total.unwrap_or(u64::MAX)),
        };
        // One mark per loop wrap decoded ahead: enough for a whole ring of
        // passes of the region (a region of 27 frames or more at the
        // default buffer), within bounds. A shorter region keeps fewer
        // passes ahead rather than losing track of where it is.
        let span = loop_end.saturating_sub(loop_start).max(1);
        let passes = ((buffered + reserve) as u64 / span).saturating_add(2);
        let (marks_tx, marks_rx) = spsc::queue(
            usize::try_from(passes)
                .unwrap_or(usize::MAX)
                .clamp(256, 4096),
        );
        if params.start_frame > 0 && !decoder.seek(params.start_frame) {
            return None;
        }
        let source = Source::Stream(StreamSource {
            reader,
            marks: marks_rx,
        });
        let voice = self.start(source, channels as u16, rate, params)?;
        let mut state = StreamState {
            voice,
            decoder,
            writer,
            channels,
            looping: params.looping,
            loop_start,
            loop_end,
            position: params.start_frame,
            finished: false,
            scratch: vec![0.0; 4096 * channels],
            marks: marks_tx,
            reserve,
            wrap_pending: false,
        };
        // A quarter of a second is ready at once; `update` fills the rest.
        state.pump(rate as usize / 4, false);
        self.streams.push(state);
        Some(voice)
    }

    /// Play the container's next sound with its variations applied.
    pub fn play_container(
        &mut self,
        container: &mut SoundContainer,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        let count = container.sounds.len();
        if count == 0 {
            return None;
        }
        let pick = match container.mode {
            ContainerMode::RoundRobin => {
                let pick = container.next % count;
                container.next = (pick + 1) % count;
                pick
            }
            ContainerMode::Random => {
                let mut pick = (self.next_random() * count as f32) as usize % count;
                if count > 1 && container.last == Some(pick) {
                    pick = (pick
                        + 1
                        + (self.next_random() * (count - 1) as f32) as usize % (count - 1))
                        % count;
                }
                pick
            }
            ContainerMode::Shuffle => {
                // The list is public and may have changed since the bag
                // was filled: a bag for another length is thrown away.
                if container.bag_len != count {
                    container.bag.clear();
                    container.bag_len = count;
                }
                if container.bag.is_empty() {
                    container.bag.extend(0..count);
                    for i in (1..count).rev() {
                        let j = (self.next_random() * (i + 1) as f32) as usize % (i + 1);
                        container.bag.swap(i, j);
                    }
                    // Never open a new pass with the sound that closed the last.
                    if count > 1 && container.bag.last() == container.last.as_ref() {
                        container.bag.swap(0, count - 1);
                    }
                }
                container.bag.pop().unwrap_or(0)
            }
        };
        let pick = pick.min(count - 1);
        container.last = Some(pick);
        let mut varied = *params;
        if container.pitch_variation > 0.0 {
            let semitones = (self.next_random() * 2.0 - 1.0) * container.pitch_variation.min(96.0);
            varied.pitch *= 2.0_f32.powf(semitones / 12.0);
        }
        if container.volume_variation_db > 0.0 {
            varied.volume *=
                db_to_gain(-self.next_random() * container.volume_variation_db.min(200.0));
        }
        if container.max_instances > 0 {
            container.live.retain(|voice| self.is_active(*voice));
            while container.live.len() >= container.max_instances {
                let oldest = container.live.remove(0);
                self.stop(oldest, 0.02);
            }
        }
        let sound = *container.sounds.get(pick)?;
        let voice = self.play(sound, &varied)?;
        if container.max_instances > 0 {
            container.live.push(voice);
        }
        Some(voice)
    }

    /// Fade `from` out while `to` fades in over `seconds`, with
    /// equal-power curves so the level holds through the middle.
    pub fn crossfade(
        &mut self,
        from: VoiceHandle,
        to: SoundHandle,
        params: &PlayParams,
        seconds: f32,
    ) -> Option<VoiceHandle> {
        let fade_frames = self.frames(seconds);
        self.send(Command::Stop {
            voice: from,
            fade_frames,
            curve: Some(FadeCurve::EqualPower),
            at: None,
        });
        let params = params.fade_in(seconds).fade_curve(FadeCurve::EqualPower);
        self.play(to, &params)
    }

    /// Stop a voice, fading out over `fade` seconds (a few milliseconds
    /// at least, so a stop never clicks).
    pub fn stop(&mut self, voice: VoiceHandle, fade: f32) {
        let fade_frames = self.frames(fade);
        self.send(Command::Stop {
            voice,
            fade_frames,
            curve: None,
            at: None,
        });
    }

    /// Begin stopping a voice at engine-clock `frame`, sample-accurately.
    pub fn stop_at(&mut self, voice: VoiceHandle, frame: u64, fade: f32) {
        let fade_frames = self.frames(fade);
        self.send(Command::Stop {
            voice,
            fade_frames,
            curve: None,
            at: Some(When::Frame(frame)),
        });
    }

    /// Begin stopping a voice when `bus`'s own clock
    /// ([`bus_clock`](Self::bus_clock)) reaches `frame` — the stop that
    /// matches a start made with [`StartTime::OnBus`].
    pub fn stop_at_on_bus(&mut self, voice: VoiceHandle, bus: BusId, frame: u64, fade: f32) {
        let fade_frames = self.frames(fade);
        self.send(Command::Stop {
            voice,
            fade_frames,
            curve: None,
            at: Some(When::Bus(bus.0, frame)),
        });
    }

    /// Pause a voice, fading out over `fade` seconds; its position holds.
    pub fn pause(&mut self, voice: VoiceHandle, fade: f32) {
        let fade_frames = self.frames(fade);
        self.send(Command::Pause { voice, fade_frames });
    }

    /// Resume a paused voice, fading in over `fade` seconds.
    pub fn resume(&mut self, voice: VoiceHandle, fade: f32) {
        let fade_frames = self.frames(fade);
        self.send(Command::Resume { voice, fade_frames });
    }

    /// Move a voice to source frame `frame` (a short dip hides the jump).
    pub fn seek(&mut self, voice: VoiceHandle, frame: u64) {
        let mut discard_to = 0;
        if let Some(stream) = self.streams.iter_mut().find(|stream| stream.voice == voice) {
            if !stream.decoder.seek(frame) {
                return;
            }
            stream.position = frame;
            stream.finished = false;
            stream.wrap_pending = false;
            stream.writer.set_ended(false);
            discard_to = stream.writer.written();
            // Stage the audio from the new position now, in the space
            // kept back for exactly this, so that it is there the moment
            // the audio thread throws the old away.
            let reserve = stream.reserve;
            stream.pump(reserve, true);
        }
        self.send(Command::Seek {
            voice,
            frame,
            discard_to,
        });
    }

    /// Turn looping on or off for a playing voice. A stream has already
    /// decoded up to `stream_buffer_seconds` ahead, so for a stream the
    /// change is heard after that much has played.
    pub fn set_looping(&mut self, voice: VoiceHandle, looping: bool) {
        if let Some(stream) = self.streams.iter_mut().find(|stream| stream.voice == voice) {
            stream.looping = looping;
        }
        self.send(Command::SetLooping { voice, looping });
    }

    /// Set a voice's gain, reaching it over `ramp` seconds. Held to ±64;
    /// a value that is not finite is ignored.
    pub fn set_volume(&mut self, voice: VoiceHandle, volume: f32, ramp: f32) {
        if !volume.is_finite() {
            return;
        }
        let ramp_frames = self.frames(ramp);
        self.send(Command::SetVolume {
            voice,
            volume: volume.limit(-GAIN_LIMIT, GAIN_LIMIT),
            ramp_frames,
        });
    }

    /// Set a voice's playback rate, reaching it over `ramp` seconds.
    /// Held to [`MIN_PITCH`]`..=`[`MAX_PITCH`]; to hold a voice still,
    /// [`pause`](Self::pause) it. A value that is not finite is ignored.
    pub fn set_pitch(&mut self, voice: VoiceHandle, pitch: f32, ramp: f32) {
        if !pitch.is_finite() {
            return;
        }
        let ramp_frames = self.frames(ramp);
        self.send(Command::SetPitch {
            voice,
            pitch: pitch.limit(MIN_PITCH, MAX_PITCH),
            ramp_frames,
        });
    }

    /// Set a 2D voice's pan, held to -1..1; a value that is not finite
    /// is ignored.
    pub fn set_pan(&mut self, voice: VoiceHandle, pan: f32) {
        if !pan.is_finite() {
            return;
        }
        self.send(Command::SetPan {
            voice,
            pan: pan.limit(-1.0, 1.0),
        });
    }

    /// Set (or with a gain of zero, silence) a voice's extra send. The
    /// gain is held to ±64; a value that is not finite is ignored.
    pub fn set_send(&mut self, voice: VoiceHandle, bus: BusId, gain: f32) {
        if !gain.is_finite() {
            return;
        }
        self.send(Command::SetSend {
            voice,
            bus: bus.0,
            gain: gain.limit(-GAIN_LIMIT, GAIN_LIMIT),
        });
    }

    /// Replace a voice's emitter; `None` makes it a 2D voice. Numbers
    /// that are not finite or out of range are replaced or held as
    /// the [`PlayParams`] documentation states for a voice's start.
    pub fn set_emitter(&mut self, voice: VoiceHandle, emitter: Option<&Emitter>) {
        self.send(Command::SetEmitter {
            voice,
            emitter: emitter.map(Emitter::sanitized),
        });
    }

    /// Move a voice's emitter, keeping its other settings. A velocity
    /// coordinate that is not finite is 0; a position that is not finite
    /// leaves the voice silent until it is given a finite one.
    pub fn set_emitter_position(
        &mut self,
        voice: VoiceHandle,
        position: [f32; 3],
        velocity: [f32; 3],
    ) {
        self.send(Command::SetEmitterPosition {
            voice,
            position,
            velocity: velocity.map(|c| finite_or(c, 0.0)),
        });
    }

    /// Set the corner of a voice's own low-pass filter, in Hz; the change
    /// glides. 20 kHz and above opens it fully; below 20 Hz is 20 Hz; a
    /// value that is not finite is ignored.
    pub fn set_lowpass(&mut self, voice: VoiceHandle, hz: f32) {
        if !hz.is_finite() {
            return;
        }
        self.send(Command::SetLowpass {
            voice,
            cutoff: hz.limit(20.0, crate::spatial::OPEN_CUTOFF),
        });
    }

    /// Set how occluded a voice's emitter is, 0 clear .. 1 blocked (held
    /// there; a value that is not a number is ignored).
    pub fn set_occlusion(&mut self, voice: VoiceHandle, occlusion: f32) {
        if occlusion.is_nan() {
            return;
        }
        self.send(Command::SetOcclusion {
            voice,
            occlusion: occlusion.limit(0.0, 1.0),
        });
    }

    /// Move the listener. A velocity coordinate that is not finite is 0;
    /// a direction holding one keeps the default facing; while the
    /// position is not finite, positioned voices are silent.
    pub fn set_listener(&mut self, listener: &Listener) {
        self.send(Command::SetListener(listener.sanitized()));
    }

    /// Whether the voice still exists (playing, scheduled or paused), as
    /// far as the events processed by [`update`](Self::update) say.
    #[must_use]
    pub fn is_active(&self, voice: VoiceHandle) -> bool {
        self.voices
            .get(voice.index as usize)
            .is_some_and(|slot| slot.active && slot.generation == voice.generation)
    }

    /// The source frame a voice last reported playing, while it is active.
    #[must_use]
    pub fn position(&self, voice: VoiceHandle) -> Option<u64> {
        if self.is_active(voice) {
            Some(self.shared.positions[voice.index as usize].load(Ordering::Relaxed))
        } else {
            None
        }
    }

    // ---- buses --------------------------------------------------------

    fn bus_exists(&self, bus: BusId) -> bool {
        bus.index() < self.buses.len()
    }

    /// Whether `to` is reachable from `from` through parents and sends.
    /// Each bus is visited once, however many routes lead to it.
    fn reaches(&self, from: u8, to: u8) -> bool {
        let mut visited = 0_u64;
        let mut stack = [0_u8; MAX_BUSES];
        let mut depth = 0;
        let mut push = |bus: u8, stack: &mut [u8; MAX_BUSES], depth: &mut usize| {
            let bit = 1_u64 << (u32::from(bus) % 64);
            if visited & bit == 0 && usize::from(bus) < self.buses.len() && *depth < MAX_BUSES {
                visited |= bit;
                stack[*depth] = bus;
                *depth += 1;
            }
        };
        push(from, &mut stack, &mut depth);
        while depth > 0 {
            depth -= 1;
            let bus = stack[depth];
            if bus == to {
                return true;
            }
            let mirror = &self.buses[usize::from(bus)];
            if bus != 0 {
                push(mirror.parent, &mut stack, &mut depth);
            }
            for target in &mirror.sends {
                push(*target, &mut stack, &mut depth);
            }
        }
        false
    }

    /// Send the processing order: every bus before the buses it feeds.
    fn publish_order(&mut self) {
        let count = self.buses.len();
        let mut depth = [0_u32; MAX_BUSES];
        for _ in 0..count {
            for index in 1..count {
                let bus = &self.buses[index];
                let mut deepest = depth[usize::from(bus.parent)];
                for target in &bus.sends {
                    deepest = deepest.max(depth[usize::from(*target)]);
                }
                depth[index] = deepest + 1;
            }
        }
        let mut order: Vec<u8> = (0..count as u8).collect();
        order.sort_by_key(|index| core::cmp::Reverse(depth[usize::from(*index)]));
        let mut packed = [0_u8; MAX_BUSES];
        packed[..count].copy_from_slice(&order);
        self.send(Command::SetBusOrder {
            order: packed,
            count: count as u8,
        });
    }

    /// Create a bus that mixes into `parent`.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownBus`] for a parent that does not exist and
    /// [`AudioError::TooManyBuses`] past [`MAX_BUSES`].
    pub fn create_bus(&mut self, name: &str, parent: BusId) -> Result<BusId, AudioError> {
        if !self.bus_exists(parent) {
            return Err(AudioError::UnknownBus);
        }
        if self.buses.len() >= MAX_BUSES {
            return Err(AudioError::TooManyBuses);
        }
        let bus = self.buses.len() as u8;
        if !self.send(Command::CreateBus {
            bus,
            parent: parent.0,
        }) {
            return Err(AudioError::QueueFull);
        }
        self.buses.push(BusMirror {
            name: name.to_string(),
            parent: parent.0,
            volume: 1.0,
            mute: false,
            solo: false,
            effective_mute: false,
            sends: Vec::new(),
            effects: [false; MAX_EFFECTS],
        });
        self.publish_order();
        self.refresh_mutes();
        Ok(BusId(bus))
    }

    /// Find a bus by the name it was created with (`"master"` for the master).
    #[must_use]
    pub fn bus(&self, name: &str) -> Option<BusId> {
        self.buses
            .iter()
            .position(|bus| bus.name == name)
            .map(|index| BusId(index as u8))
    }

    /// How many buses exist, the master included. Bus indices run from
    /// zero (the master) to one less than this.
    #[must_use]
    pub fn bus_count(&self) -> usize {
        self.buses.len()
    }

    /// The name a bus was created with and the bus it mixes into (the
    /// master's parent is itself) — what a mixer view needs to draw the
    /// tree.
    #[must_use]
    pub fn bus_info(&self, bus: BusId) -> Option<(&str, BusId)> {
        self.buses
            .get(bus.index())
            .map(|mirror| (mirror.name.as_str(), BusId(mirror.parent)))
    }

    /// The bus with the given index, if it exists.
    #[must_use]
    pub fn bus_at(&self, index: usize) -> Option<BusId> {
        (index < self.buses.len()).then_some(BusId(index as u8))
    }

    /// Set a bus's fader, reaching it over `ramp` seconds.
    pub fn set_bus_volume(&mut self, bus: BusId, volume: f32, ramp: f32) {
        if self.bus_exists(bus) && volume.is_finite() {
            let volume = volume.limit(-crate::num::GAIN_LIMIT, crate::num::GAIN_LIMIT);
            let ramp_frames = self.frames(ramp);
            if self.send(Command::SetBusVolume {
                bus: bus.0,
                volume,
                ramp_frames,
            }) {
                self.buses[bus.index()].volume = volume;
            }
        }
    }

    /// The fader value last set on a bus.
    #[must_use]
    pub fn bus_volume(&self, bus: BusId) -> Option<f32> {
        self.buses.get(bus.index()).map(|bus| bus.volume)
    }

    /// Set a second, independent gain on a bus, for scripted ducking that
    /// must not fight the user's volume setting. Reached over `ramp` seconds;
    /// held to ±64, and a value that is not finite is ignored.
    pub fn set_bus_duck_gain(&mut self, bus: BusId, gain: f32, ramp: f32) {
        if self.bus_exists(bus) && gain.is_finite() {
            let ramp_frames = self.frames(ramp);
            self.send(Command::SetBusDuckGain {
                bus: bus.0,
                gain: gain.limit(-GAIN_LIMIT, GAIN_LIMIT),
                ramp_frames,
            });
        }
    }

    /// Multiply the playback rate of every voice under a bus, reaching
    /// `pitch` over `ramp` seconds — slow motion for one part of the mix.
    /// Pitches multiply down the tree, so the master's applies to all.
    /// Held to [`MIN_PITCH`]`..=`[`MAX_PITCH`]; a value that is not finite
    /// is ignored.
    pub fn set_bus_pitch(&mut self, bus: BusId, pitch: f32, ramp: f32) {
        if self.bus_exists(bus) && pitch.is_finite() {
            let ramp_frames = self.frames(ramp);
            self.send(Command::SetBusPitch {
                bus: bus.0,
                pitch: pitch.limit(MIN_PITCH, MAX_PITCH),
                ramp_frames,
            });
        }
    }

    /// Pause or resume everything that plays through a bus (and the
    /// buses under it): the bus fades out over `fade` seconds and its
    /// voices then hold their positions, including voices started while
    /// it is paused. Pausing the master pauses the whole engine.
    pub fn set_bus_paused(&mut self, bus: BusId, paused: bool, fade: f32) {
        if self.bus_exists(bus) {
            let fade_frames = self.frames(fade);
            self.send(Command::SetBusPaused {
                bus: bus.0,
                paused,
                fade_frames,
            });
        }
    }

    /// Stop every voice that plays through a bus or the buses under it,
    /// fading out over `fade` seconds.
    pub fn stop_bus(&mut self, bus: BusId, fade: f32) {
        if self.bus_exists(bus) {
            let fade_frames = self.frames(fade);
            self.send(Command::StopBus {
                bus: bus.0,
                fade_frames,
            });
        }
    }

    /// Stop every voice, fading out over `fade` seconds.
    pub fn stop_all(&mut self, fade: f32) {
        self.stop_bus(BusId::MASTER, fade);
    }

    /// Mute or unmute a bus.
    pub fn set_bus_mute(&mut self, bus: BusId, mute: bool) {
        if self.bus_exists(bus) {
            self.buses[bus.index()].mute = mute;
            self.refresh_mutes();
        }
    }

    /// Solo or unsolo a bus: while any bus is soloed, only soloed buses,
    /// what feeds them and what they feed are heard.
    pub fn set_bus_solo(&mut self, bus: BusId, solo: bool) {
        if self.bus_exists(bus) {
            self.buses[bus.index()].solo = solo;
            self.refresh_mutes();
        }
    }

    fn refresh_mutes(&mut self) {
        let count = self.buses.len();
        let any_solo = self.buses.iter().any(|bus| bus.solo);
        for index in 0..count {
            let mut audible = !any_solo;
            if any_solo {
                // Soloed itself or under a soloed ancestor...
                let mut cursor = index;
                for _ in 0..MAX_BUSES {
                    if self.buses[cursor].solo {
                        audible = true;
                    }
                    if cursor == 0 {
                        break;
                    }
                    cursor = usize::from(self.buses[cursor].parent);
                }
                // ...or on the path a soloed bus takes to the master.
                for other in 0..count {
                    if self.buses[other].solo && self.reaches(other as u8, index as u8) {
                        audible = true;
                    }
                }
            }
            let mute = self.buses[index].mute || !audible;
            if mute != self.buses[index].effective_mute
                && self.send(Command::SetBusMute {
                    bus: index as u8,
                    mute,
                })
            {
                self.buses[index].effective_mute = mute;
            }
        }
    }

    /// Send a bus's output (post-fader) to another bus at `gain`; a
    /// second call for the same pair changes the gain.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownBus`], [`AudioError::SendCycle`] when the
    /// target already feeds this bus, and [`AudioError::TooManySends`].
    pub fn set_bus_send(&mut self, bus: BusId, target: BusId, gain: f32) -> Result<(), AudioError> {
        if !self.bus_exists(bus) || !self.bus_exists(target) {
            return Err(AudioError::UnknownBus);
        }
        let gain = if gain.is_finite() { gain } else { 0.0 };
        if self.reaches(target.0, bus.0) {
            return Err(AudioError::SendCycle);
        }
        let mirror = &mut self.buses[bus.index()];
        let added = !mirror.sends.contains(&target.0);
        if added {
            if mirror.sends.len() >= MAX_SENDS {
                return Err(AudioError::TooManySends);
            }
            mirror.sends.push(target.0);
        }
        if !self.send(Command::SetBusSend {
            bus: bus.0,
            target: target.0,
            gain,
        }) {
            if added {
                self.buses[bus.index()]
                    .sends
                    .retain(|other| *other != target.0);
            }
            return Err(AudioError::QueueFull);
        }
        self.publish_order();
        Ok(())
    }

    /// Duck a bus from another bus's level, or stop doing so.
    pub fn set_bus_ducking(&mut self, bus: BusId, ducking: Option<Ducking>) {
        if self.bus_exists(bus) && ducking.is_none_or(|d| self.bus_exists(d.key)) {
            let finite = crate::num::finite_or;
            let ducking = ducking.map(|d| Ducking {
                key: d.key,
                threshold_db: finite(d.threshold_db, -30.0).limit(-120.0, 0.0),
                ratio: finite(d.ratio, 4.0).limit(1.0, 100.0),
                attack: finite(d.attack, 0.05).limit(0.001, 60.0),
                release: finite(d.release, 0.4).limit(0.001, 60.0),
                max_reduction_db: finite(d.max_reduction_db, 12.0).limit(0.0, 120.0),
            });
            self.send(Command::SetBusDucking {
                bus: bus.0,
                ducking,
            });
        }
    }

    /// The bus emitters' `reverb_send` goes to (`None` turns those sends off).
    pub fn set_reverb_bus(&mut self, bus: Option<BusId>) {
        if bus.is_none_or(|bus| self.bus_exists(bus)) {
            self.send(Command::SetReverbBus {
                bus: bus.map(|bus| bus.0),
            });
        }
    }

    /// Append an effect to a bus's chain; returns its slot.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownBus`], [`AudioError::TooManyEffects`] past
    /// [`MAX_EFFECTS`], or [`AudioError::QueueFull`].
    pub fn add_effect(&mut self, bus: BusId, effect: Box<dyn Effect>) -> Result<usize, AudioError> {
        if !self.bus_exists(bus) {
            return Err(AudioError::UnknownBus);
        }
        let slot = self.buses[bus.index()]
            .effects
            .iter()
            .position(|used| !used)
            .ok_or(AudioError::TooManyEffects)?;
        // Where each of its parameters starts, so that a snapshot can
        // glide from there and a captured snapshot holds the whole effect.
        // And the range each is held to, so that a value is held to it
        // here, before it is recorded or sent.
        let mut initial = Vec::new();
        let mut ranges = Vec::new();
        let mut seen: Vec<u32> = Vec::new();
        effect.params(&mut |param, value| {
            // Each id once, and a bounded number of them.
            if seen.len() >= MAX_EFFECT_PARAMS || seen.contains(&param) {
                return;
            }
            seen.push(param);
            let range = effect
                .param_range(param)
                .filter(|(lo, hi)| lo.is_finite() && hi.is_finite() && lo <= hi);
            if let Some(range) = range {
                ranges.push((bus.0, slot as u8, param, range));
            }
            if value.is_finite() {
                let value = range.map_or(value, |(lo, hi)| value.limit(lo, hi));
                initial.push((bus.0, slot as u8, param, value));
            }
        });
        // One glide entry for every parameter that can ever be remembered
        // of this effect, so a snapshot glides all of them at once: an
        // effect that states ranges accepts only the ids it reported, one
        // that does not may be sent any id, of which a bounded number are
        // remembered.
        let entries = if ranges.is_empty() {
            MAX_EFFECT_PARAMS
        } else {
            seen.len()
        };
        if !self.send(Command::SetEffect {
            bus: bus.0,
            slot: slot as u8,
            effect,
            ramps: vec![IDLE_RAMP; entries].into_boxed_slice(),
        }) {
            return Err(AudioError::QueueFull);
        }
        self.buses[bus.index()].effects[slot] = true;
        self.forget_effect(bus, slot);
        self.effect_values.extend(initial);
        self.effect_ranges.extend(ranges);
        Ok(slot)
    }

    /// Drop the game side's record of the effect in `slot` of a bus.
    fn forget_effect(&mut self, bus: BusId, slot: usize) {
        self.effect_values
            .retain(|entry| !(entry.0 == bus.0 && usize::from(entry.1) == slot));
        self.effect_ranges
            .retain(|entry| !(entry.0 == bus.0 && usize::from(entry.1) == slot));
    }

    /// Remove the effect in `slot` of a bus.
    pub fn remove_effect(&mut self, bus: BusId, slot: usize) {
        if self.bus_exists(bus)
            && slot < MAX_EFFECTS
            && self.buses[bus.index()].effects[slot]
            && self.send(Command::RemoveEffect {
                bus: bus.0,
                slot: slot as u8,
            })
        {
            self.buses[bus.index()].effects[slot] = false;
            self.forget_effect(bus, slot);
        }
    }

    /// Set a parameter of the effect in `slot` (ids are the `pub const`s
    /// on the effect's type); the effect smooths the change. A value
    /// that is not a number is ignored, as is a slot with no effect in
    /// it. A value outside the parameter's range (as the effect states it
    /// in [`Effect::param_range`]) is held to that range here, so what a
    /// snapshot captures is what the effect uses; an id the effect does
    /// not know is ignored.
    pub fn set_effect_param(&mut self, bus: BusId, slot: usize, param: u32, value: f32) {
        self.set_effect_param_over(bus, slot, param, value, 0.0);
    }

    /// Glide a parameter of the effect in `slot` to `value` over
    /// `seconds`, from wherever it is now. Zero seconds is
    /// [`set_effect_param`](Self::set_effect_param).
    pub fn set_effect_param_over(
        &mut self,
        bus: BusId,
        slot: usize,
        param: u32,
        value: f32,
        seconds: f32,
    ) {
        if !self.bus_exists(bus)
            || slot >= MAX_EFFECTS
            || !self.buses[bus.index()].effects[slot]
            || !value.is_finite()
        {
            return;
        }
        let key = (bus.0, slot as u8, param);
        // Held to the range the effect stated. An effect that stated
        // ranges stated all of its parameters, so an id it gave none for
        // is one it does not have.
        let mut ranged = false;
        let mut range = None;
        for entry in &self.effect_ranges {
            if entry.0 == key.0 && entry.1 == key.1 {
                ranged = true;
                if entry.2 == param {
                    range = Some(entry.3);
                }
            }
        }
        let value = match range {
            Some((lo, hi)) => value.limit(lo, hi),
            None if ranged => return,
            None => value,
        };
        // Where this parameter is remembered, and its ordinal among what is
        // remembered of the same effect — which is its entry in the
        // effect's glide table. Entries of one effect are only ever added
        // at the end and forgotten all together, so an ordinal is stable.
        let mut known = None;
        let mut ordinal = 0_usize;
        let mut remembered = 0_usize;
        for (index, entry) in self.effect_values.iter().enumerate() {
            if entry.0 == key.0 && entry.1 == key.1 {
                if entry.2 == param && known.is_none() {
                    known = Some(index);
                    ordinal = remembered;
                }
                remembered += 1;
            }
        }
        let ramp = match known {
            Some(_) => u16::try_from(ordinal).unwrap_or(NO_RAMP),
            None if remembered < MAX_EFFECT_PARAMS => u16::try_from(remembered).unwrap_or(NO_RAMP),
            None => NO_RAMP,
        };
        // Without a known starting point there is nothing to glide from.
        let from = known.map_or(value, |index| self.effect_values[index].3);
        let ramp_frames = if known.is_some() {
            self.frames(seconds)
        } else {
            0
        };
        if self.send(Command::SetEffectParam {
            bus: bus.0,
            slot: slot as u8,
            param,
            ramp,
            value,
            from,
            ramp_frames,
        }) {
            match known {
                Some(index) => self.effect_values[index].3 = value,
                // An effect that states no ranges accepts any id: what is
                // remembered of it is bounded, what is sent is not.
                None if remembered < MAX_EFFECT_PARAMS => {
                    self.effect_values.push((key.0, key.1, key.2, value));
                }
                None => {}
            }
        }
    }

    /// Bypass or re-enable the effect in `slot`.
    pub fn set_effect_bypass(&mut self, bus: BusId, slot: usize, bypass: bool) {
        if self.bus_exists(bus) && slot < MAX_EFFECTS {
            self.send(Command::SetEffectBypass {
                bus: bus.0,
                slot: slot as u8,
                bypass,
            });
        }
    }

    /// The level of a bus since its meter was last read: the largest
    /// peak, and the largest block RMS, of every block mixed in between.
    /// Reading resets it.
    #[must_use]
    pub fn meter(&self, bus: BusId) -> Meter {
        let Some(cells) = self.shared.meters.get(bus.index()) else {
            return Meter::default();
        };
        // Taking the value resets it: what comes back is the largest
        // since this bus's meter was last read, so a game that looks once
        // a frame misses nothing in between.
        let read = |index: usize| f32::from_bits(cells[index].swap(0, Ordering::Relaxed));
        Meter {
            peak: [read(0), read(1)],
            rms: [read(2), read(3)],
        }
    }

    /// The current bus volumes and every effect parameter set so far.
    #[must_use]
    pub fn capture_snapshot(&self) -> Snapshot {
        Snapshot {
            bus_volumes: self
                .buses
                .iter()
                .enumerate()
                .map(|(index, bus)| (BusId(index as u8), bus.volume))
                .collect(),
            effect_params: self
                .effect_values
                .iter()
                .map(|entry| (BusId(entry.0), usize::from(entry.1), entry.2, entry.3))
                .collect(),
        }
    }

    /// Move the mix to a snapshot over `seconds`.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot, seconds: f32) {
        self.blend_snapshots(&[(snapshot, 1.0)], seconds);
    }

    /// Move the mix to a weighted blend of snapshots over `seconds`.
    /// Each value is the weighted mean over the snapshots that name it.
    /// Every effect parameter the snapshots name glides over that time,
    /// however many there are; over a time, one already at (or gliding
    /// to) its value is left alone rather than sent again.
    pub fn blend_snapshots(&mut self, parts: &[(&Snapshot, f32)], seconds: f32) {
        let mut volumes: Vec<(BusId, f32, f32)> = Vec::new();
        let mut params: Vec<((BusId, usize, u32), f32, f32)> = Vec::new();
        for (snapshot, weight) in parts {
            let weight = weight.max(0.0);
            for (bus, volume) in &snapshot.bus_volumes {
                match volumes.iter_mut().find(|entry| entry.0 == *bus) {
                    Some(entry) => {
                        entry.1 += volume * weight;
                        entry.2 += weight;
                    }
                    None => volumes.push((*bus, volume * weight, weight)),
                }
            }
            for (bus, slot, param, value) in &snapshot.effect_params {
                let key = (*bus, *slot, *param);
                match params.iter_mut().find(|entry| entry.0 == key) {
                    Some(entry) => {
                        entry.1 += value * weight;
                        entry.2 += weight;
                    }
                    None => params.push((key, value * weight, weight)),
                }
            }
        }
        for (bus, sum, weight) in volumes {
            if weight > 0.0 {
                self.set_bus_volume(bus, sum / weight, seconds);
            }
        }
        // A glide leaves a value already at (or on its way to) where the
        // snapshot puts it alone; a move over no time is always sent, so
        // it also cuts short a glide under way.
        let gliding = self.frames(seconds) > 0;
        for ((bus, slot, param), sum, weight) in params {
            if weight <= 0.0 {
                continue;
            }
            let value = sum / weight;
            let unchanged = gliding
                && slot < MAX_EFFECTS
                && self.effect_values.iter().any(|entry| {
                    (entry.0, usize::from(entry.1), entry.2) == (bus.0, slot, param)
                        && entry.3 == value
                });
            if !unchanged {
                self.set_effect_param_over(bus, slot, param, value, seconds);
            }
        }
    }

    // ---- clock, events, housekeeping ----------------------------------

    /// Frames mixed so far: the clock [`StartTime::AtFrame`] and
    /// [`stop_at`](Self::stop_at) are measured on.
    #[must_use]
    pub fn clock(&self) -> u64 {
        self.shared.clock.load(Ordering::Relaxed)
    }

    /// A bus's own clock, in frames: the clock [`StartTime::OnBus`] and
    /// [`stop_at_on_bus`](Self::stop_at_on_bus) are measured on. It
    /// stands still while the bus (or a bus above it) is paused and runs
    /// at the bus's pitch, so it counts what the voices on that bus have
    /// actually played — which is what anything keeping time with them
    /// must follow. It starts level with the engine clock. Zero for a
    /// bus that does not exist.
    #[must_use]
    pub fn bus_clock(&self, bus: BusId) -> u64 {
        if !self.bus_exists(bus) {
            return 0;
        }
        self.shared.bus_time.get(bus.index()).map_or(0, |cell| {
            let time = f64::from_bits(cell.load(Ordering::Relaxed));
            if time.is_finite() && time > 0.0 {
                time as u64
            } else {
                0
            }
        })
    }

    /// Housekeeping, once per game frame: decode streams ahead, collect
    /// events, release the handles of finished voices and free what the
    /// audio thread retired.
    pub fn update(&mut self) {
        self.flush_backlog();
        while let Some(event) = self.events.pop() {
            if let AudioEvent::VoiceFinished { voice, .. } = event {
                let known = self
                    .voices
                    .get(voice.index as usize)
                    .is_some_and(|slot| slot.active && slot.generation == voice.generation);
                if !known {
                    continue;
                }
                if self.voices[voice.index as usize].stream {
                    self.streams.retain(|stream| stream.voice != voice);
                }
                self.release_voice(voice.index);
            }
            if self.pending.len() >= 4096 {
                self.pending.pop_front();
            }
            self.pending.push_back(event);
        }
        while self.garbage.pop().is_some() {}
        for stream in &mut self.streams {
            // At most half a second of decoding per stream per call.
            let budget = stream.decoder.sample_rate() as usize / 2;
            stream.pump(budget, false);
        }
    }

    /// The next event collected by [`update`](Self::update), oldest first.
    pub fn poll_event(&mut self) -> Option<AudioEvent> {
        self.pending.pop_front()
    }

    /// Counters describing the engine right now.
    #[must_use]
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            real_voices: self.shared.real_voices.load(Ordering::Relaxed),
            virtual_voices: self.shared.virtual_voices.load(Ordering::Relaxed),
            active_handles: (self.voices.len() - self.free_voices.len()) as u32,
            streams: self.streams.len() as u32,
        }
    }
}
