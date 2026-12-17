//! The audio-thread half of the engine: voices, buses and the master
//! output, mixed in fixed blocks.
//!
//! [`AudioRenderer::fill`] is what a device callback calls. It takes no
//! lock, allocates nothing and cannot wait: commands arrive on a
//! lock-free queue and are applied at block boundaries, every buffer it
//! touches was sized when the engine was built, and anything that must be
//! freed is sent back to the game thread. The same function, called
//! directly, is the offline renderer — given the same commands at the
//! same points it produces the same samples.
//!
//! # Total by construction
//!
//! A release build aborts on a panic, so this half is written to have
//! none: whatever commands arrive and whatever the samples hold, a block
//! is mixed and it is finite. Every number a command carries is held to
//! a range here as well as on the game thread; nothing is indexed or
//! divided that a command could have put out of range; sample data is
//! scrubbed where it enters a voice's filters and again where a bus's
//! block enters and leaves each effect; an effect whose output is not a
//! number is reset and its block silenced; and the last thing done to
//! every output sample is to make it a number within full scale.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::analysis::{db_to_gain, gain_to_db};
use crate::effects::{ANTI_DENORMAL, Effect, Limiter, LimiterParams, one_pole_coeff};
use crate::engine::{
    AudioEvent, BLOCK_FRAMES, Command, Ducking, EngineConfig, FadeCurve, FinishReason, Garbage,
    MAX_BUSES, MAX_EFFECTS, MAX_PITCH, MAX_SENDS, MIN_FADE_FRAMES, MIN_PITCH, NO_RAMP, Shared,
    Source, SpatialMode, StartTime, StreamMark, VoiceHandle, VoiceStart, When,
};
use crate::num::{BUS_LIMIT, GAIN_LIMIT, Limit, SAMPLE_LIMIT, finite_or, scrub, scrub_block};
use crate::resample::{MAX_RATIO, MIN_RATIO, Resampler, SincTables};
use crate::sound::SoundData;
use crate::spatial::{Emitter, Listener, OPEN_CUTOFF, Spatial, equal_power_pan, evaluate};
use crate::spsc::{Receiver, Sender};

const BLOCK: usize = BLOCK_FRAMES;
/// Length of the per-voice interaural delay line: a power of two that
/// holds a whole block plus the longest delay.
const ITD_LEN: usize = 256;
/// The longest interaural delay, in frames (0.66 ms even at 176.4 kHz).
const ITD_MAX: f32 = 120.0;
const NO_BUS: u8 = u8::MAX;
/// How much louder a virtual voice must be than a real one to displace
/// it (2 dB): without a margin two voices of like level would swap
/// every block.
const REAL_VOICE_MARGIN: f32 = 1.26;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FadeAction {
    None,
    Pause,
    Stop,
}

/// Where a voice is in its source.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about a source, not a state machine in disguise"
)]
struct SourceState {
    source: Source,
    cursor: u64,
    total: u64,
    looping: bool,
    loop_start: u64,
    loop_end: u64,
    next_marker: usize,
    /// A generator has returned `false`.
    exhausted: bool,
    /// A stream is currently starved.
    underrun: bool,
    /// A loop wrap has already been reported this block.
    looped: bool,
    /// The next point at which a stream's source position jumps.
    next_mark: Option<StreamMark>,
}

/// A stop that is waiting for its moment.
#[derive(Clone, Copy)]
struct PendingStop {
    fade_frames: u32,
    curve: Option<FadeCurve>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about a voice, not a state machine in disguise"
)]
struct Voice {
    active: bool,
    generation: u32,
    /// A finish the game has not been told about yet.
    finish: Option<(VoiceHandle, FinishReason)>,
    src: SourceState,
    channels: usize,
    rate_ratio: f64,
    resampler: Resampler,
    bus: u8,
    send_bus: u8,
    send_gain: f32,
    volume: f32,
    volume_target: f32,
    volume_step: f32,
    pitch: f32,
    pitch_target: f32,
    pitch_step: f32,
    pan: f32,
    fade: f32,
    fade_target: f32,
    fade_step: f32,
    fade_curve: FadeCurve,
    fade_action: FadeAction,
    paused: bool,
    /// The engine frame the voice starts on (`u64::MAX` while it waits
    /// for a bus clock).
    start_frame: u64,
    /// A start waiting for a bus's own clock to reach a time.
    start_bus: Option<(u8, f64)>,
    /// A stop waiting for an engine frame.
    stop_at: Option<(u64, PendingStop)>,
    /// A stop waiting for a bus's own clock.
    stop_bus: Option<(u8, f64, PendingStop)>,
    seek: Option<(u64, u64)>,
    priority: u8,
    seq: u64,
    /// The voice's own low-pass corner, in Hz.
    lowpass: f32,
    emitter: Option<Emitter>,
    spatial: Option<Spatial>,
    audibility: f32,
    real: bool,
    /// Has produced or skipped at least one frame since it was started.
    begun: bool,
    /// Rendered at least one segment since it last (re)started.
    started: bool,
    /// The next segment ramps in from silence rather than snapping.
    from_silence: bool,
    gains: [f32; 2],
    send_prev: f32,
    reverb_prev: f32,
    ratio_prev: f64,
    lp_k: f32,
    lp: [[f32; 2]; 2],
    itd: Vec<f32>,
    itd_pos: usize,
    ear_delay: [f32; 2],
    ear_k: [f32; 2],
    ear: [f32; 2],
    virtual_frac: f64,
    last: [f32; 2],
}

impl Voice {
    fn new() -> Self {
        Self {
            active: false,
            generation: 0,
            finish: None,
            src: SourceState {
                source: Source::None,
                cursor: 0,
                total: 0,
                looping: false,
                loop_start: 0,
                loop_end: 0,
                next_marker: 0,
                exhausted: false,
                underrun: false,
                looped: false,
                next_mark: None,
            },
            channels: 1,
            rate_ratio: 1.0,
            resampler: Resampler::new(BLOCK),
            bus: 0,
            send_bus: NO_BUS,
            send_gain: 0.0,
            volume: 1.0,
            volume_target: 1.0,
            volume_step: 0.0,
            pitch: 1.0,
            pitch_target: 1.0,
            pitch_step: 0.0,
            pan: 0.0,
            fade: 1.0,
            fade_target: 1.0,
            fade_step: 0.0,
            fade_curve: FadeCurve::Linear,
            fade_action: FadeAction::None,
            paused: false,
            start_frame: 0,
            start_bus: None,
            stop_at: None,
            stop_bus: None,
            seek: None,
            priority: 0,
            seq: 0,
            lowpass: OPEN_CUTOFF,
            emitter: None,
            spatial: None,
            audibility: 0.0,
            real: false,
            begun: false,
            started: false,
            from_silence: false,
            gains: [0.0; 2],
            send_prev: 0.0,
            reverb_prev: 0.0,
            ratio_prev: 1.0,
            lp_k: 1.0,
            lp: [[0.0; 2]; 2],
            itd: vec![0.0; ITD_LEN],
            itd_pos: 0,
            ear_delay: [0.0; 2],
            ear_k: [1.0; 2],
            ear: [0.0; 2],
            virtual_frac: 0.0,
            last: [0.0; 2],
        }
    }

    fn begin_stop(&mut self, stop: PendingStop) {
        if let Some(curve) = stop.curve {
            self.fade_curve = curve;
        }
        self.fade_target = 0.0;
        self.fade_step = 1.0 / stop.fade_frames.max(MIN_FADE_FRAMES) as f32;
        self.fade_action = FadeAction::Stop;
    }

    /// Advance the volume, pitch and fade ramps by `frames`; returns the
    /// action of a fade that completed.
    fn advance_ramps(&mut self, frames: f32) -> FadeAction {
        self.volume = approach(self.volume, self.volume_target, self.volume_step * frames);
        self.pitch = approach(self.pitch, self.pitch_target, self.pitch_step * frames);
        if self.fade != self.fade_target {
            self.fade = approach(self.fade, self.fade_target, self.fade_step * frames);
            if self.fade == self.fade_target {
                return core::mem::replace(&mut self.fade_action, FadeAction::None);
            }
        }
        FadeAction::None
    }

    /// Apply a pending seek to the source.
    fn apply_seek(&mut self) {
        let Some((frame, discard_to)) = self.seek.take() else {
            return;
        };
        match &mut self.src.source {
            Source::Sound(_) => {
                self.src.cursor = frame.min(self.src.total);
                self.src.next_marker = usize::MAX;
            }
            Source::Stream(stream) => {
                stream.reader.skip_to(discard_to);
                // Marks laid down before the seek describe audio that
                // has just been thrown away.
                while let Some(mark) = self.src.next_mark.take().or_else(|| stream.marks.pop()) {
                    if mark.at > discard_to {
                        self.src.next_mark = Some(mark);
                        break;
                    }
                }
                self.src.cursor = frame;
            }
            Source::Generator(_) | Source::None => {}
        }
        self.resampler.reset();
        self.virtual_frac = 0.0;
    }

    /// The source frames per output frame this voice reads at, before
    /// anything positional, held to what the reader can do.
    fn base_ratio(&self, bus_pitch: f32) -> f64 {
        let ratio = f64::from(self.pitch * bus_pitch) * self.rate_ratio;
        if ratio.is_nan() {
            1.0
        } else {
            ratio.limit(MIN_RATIO, MAX_RATIO)
        }
    }
}

/// Move `current` towards `target` by at most `step`; a step that is
/// zero, negative or not a number arrives at once.
fn approach(current: f32, target: f32, step: f32) -> f32 {
    if !(step > 0.0 && step.is_finite()) {
        target
    } else if current < target {
        (current + step).min(target)
    } else if current > target {
        (current - step).max(target)
    } else {
        // Equal — or `current` is not a number, which compares false
        // both ways and is replaced.
        target
    }
}

/// An effect parameter gliding to a value over a time. Each effect slot
/// has a table of these with one entry for every parameter the game side
/// can remember of it, allocated on the game thread when the effect is
/// added, so every parameter can glide at once.
#[derive(Clone, Copy)]
pub(crate) struct ParamRamp {
    active: bool,
    param: u32,
    current: f32,
    target: f32,
    /// Movement per frame.
    step: f32,
}

/// A table entry with nothing gliding.
pub(crate) const IDLE_RAMP: ParamRamp = ParamRamp {
    active: false,
    param: 0,
    current: 0.0,
    target: 0.0,
    step: 0.0,
};

struct Bus {
    exists: bool,
    parent: u8,
    volume: f32,
    volume_target: f32,
    volume_step: f32,
    duck: f32,
    duck_target: f32,
    duck_step: f32,
    mute: bool,
    gain_prev: f32,
    sends: [(u8, f32); MAX_SENDS],
    effects: [Option<Box<dyn Effect>>; MAX_EFFECTS],
    bypass: [bool; MAX_EFFECTS],
    /// How much of each effect is in the signal: 1 in, 0 bypassed. A
    /// change of bypass, an added effect and a removed one all cross-fade
    /// through this over one block.
    wet: [f32; MAX_EFFECTS],
    /// The effect is to be retired once it has faded out.
    remove: [bool; MAX_EFFECTS],
    /// Each effect's glide table (see [`ParamRamp`]), indexed by the
    /// ordinal the game side gave the parameter.
    ramps: [Box<[ParamRamp]>; MAX_EFFECTS],
    /// How many entries of each slot's table are gliding.
    gliding: [u16; MAX_EFFECTS],
    ducking: Option<Ducking>,
    /// Side-chain reduction currently applied, in dB (zero or positive).
    reduction_db: f32,
    /// Post-fader peak of the last block: what a side chain keyed here sees.
    level: f32,
    /// A decaying offset that absorbs the step left by a voice cut short.
    declick: [f32; 2],
    /// The bus is paused: its gain fades to nothing, then its voices hold.
    paused: bool,
    pause_gain: f32,
    /// How much `pause_gain` moves per block.
    pause_step: f32,
    /// Playback-rate multiplier for every voice under this bus.
    pitch: f32,
    pitch_target: f32,
    pitch_step: f32,
    /// The bus's own clock, in frames: it stands still while the bus is
    /// held and runs at the bus's pitch, so it measures what the voices
    /// on the bus have actually played.
    time: f64,
    /// The pitch voices on this bus were handed last block.
    rate_prev: f32,
}

impl Bus {
    fn new(exists: bool) -> Self {
        Self {
            exists,
            parent: 0,
            volume: 1.0,
            volume_target: 1.0,
            volume_step: 0.0,
            duck: 1.0,
            duck_target: 1.0,
            duck_step: 0.0,
            mute: false,
            gain_prev: 1.0,
            sends: [(NO_BUS, 0.0); MAX_SENDS],
            effects: [const { None }; MAX_EFFECTS],
            bypass: [false; MAX_EFFECTS],
            wet: [0.0; MAX_EFFECTS],
            remove: [false; MAX_EFFECTS],
            ramps: std::array::from_fn(|_| Box::default()),
            gliding: [0; MAX_EFFECTS],
            ducking: None,
            reduction_db: 0.0,
            level: 0.0,
            declick: [0.0; 2],
            paused: false,
            pause_gain: 1.0,
            pause_step: 1.0,
            pitch: 1.0,
            pitch_target: 1.0,
            pitch_step: 0.0,
            time: 0.0,
            rate_prev: 1.0,
        }
    }

    /// Stop any glide of a parameter of the effect in `slot`.
    fn cancel_ramps(&mut self, slot: u8) {
        let slot = usize::from(slot);
        if let Some(table) = self.ramps.get_mut(slot) {
            for ramp in table.iter_mut() {
                ramp.active = false;
            }
        }
        if let Some(count) = self.gliding.get_mut(slot) {
            *count = 0;
        }
    }
}

/// A few events gathered while a voice renders, pushed afterwards.
struct EventBuf {
    items: [Option<AudioEvent>; 16],
    len: usize,
}

impl EventBuf {
    fn push(&mut self, event: AudioEvent) {
        if let Some(slot) = self.items.get_mut(self.len) {
            *slot = Some(event);
            self.len += 1;
        }
    }
}

/// Scratch buffers for one voice's block.
struct Work {
    a: [f32; BLOCK],
    b: [f32; BLOCK],
    l: [f32; BLOCK],
    r: [f32; BLOCK],
    pull: Vec<f32>,
}

/// What a voice needs to know about the engine while it renders.
struct Ctx<'a> {
    /// The pitch each bus hands its voices this block.
    bus_pitch: &'a [f32; MAX_BUSES],
    /// Each bus's own clock at the start of this block, and how far it
    /// moves per engine frame during it.
    bus_time: &'a [f64; MAX_BUSES],
    bus_rate: &'a [f64; MAX_BUSES],
    sounds: &'a [Option<Arc<SoundData>>],
    tables: &'a SincTables,
    rate: f32,
    mode: SpatialMode,
    reverb_bus: Option<u8>,
    clock: u64,
}

/// The mixing half of the engine. Give it to the device callback, or
/// call [`fill`](Self::fill) yourself to render offline.
pub struct AudioRenderer {
    config: EngineConfig,
    commands: Receiver<Command>,
    events: Sender<AudioEvent>,
    garbage: Sender<Garbage>,
    pending_garbage: Vec<Garbage>,
    shared: Arc<Shared>,
    sounds: Vec<Option<Arc<SoundData>>>,
    voices: Vec<Voice>,
    rank: Vec<u32>,
    buses: Vec<Bus>,
    order: [u8; MAX_BUSES],
    order_count: usize,
    reverb_bus: Option<u8>,
    /// Buses whose voices are held this block: paused (or under a paused
    /// bus) with the pause fade complete.
    held: [bool; MAX_BUSES],
    /// The playback-rate multiplier voices on each bus get this block:
    /// the product of the pitches from the bus up to the master.
    bus_pitch: [f32; MAX_BUSES],
    bus_time: [f64; MAX_BUSES],
    bus_rate: [f64; MAX_BUSES],
    /// The gain between each bus and the output, for ranking voices.
    bus_audible: [f32; MAX_BUSES],
    /// The same gain leaving out pauses and mutes: how loud a voice on the
    /// bus will be once it is let go again, which is what stealing ranks.
    bus_level: [f32; MAX_BUSES],
    listener: Listener,
    tables: SincTables,
    mix: Vec<f32>,
    work: Work,
    limiter: Option<Limiter>,
    /// Per-sample decay of the offset that hides a cut voice.
    declick_decay: f32,
    block: [f32; BLOCK * 2],
    block_pos: usize,
    clock: u64,
    seq: u64,
}

impl AudioRenderer {
    pub(crate) fn new(
        config: EngineConfig,
        commands: Receiver<Command>,
        events: Sender<AudioEvent>,
        garbage: Sender<Garbage>,
        shared: Arc<Shared>,
    ) -> Self {
        let mut buses: Vec<Bus> = (0..MAX_BUSES).map(|_| Bus::new(false)).collect();
        buses[0].exists = true;
        let rate = config.sample_rate as f32;
        let limiter = config.master_limiter.then(|| {
            Limiter::new(
                rate,
                LimiterParams {
                    ceiling_db: config.limiter_ceiling_db,
                    ..LimiterParams::default()
                },
            )
        });
        Self {
            config,
            commands,
            events,
            garbage,
            pending_garbage: Vec::with_capacity(config.max_voices + 64),
            shared,
            sounds: (0..config.max_sounds).map(|_| None).collect(),
            voices: (0..config.max_voices).map(|_| Voice::new()).collect(),
            rank: Vec::with_capacity(config.max_voices),
            buses,
            order: [0; MAX_BUSES],
            order_count: 1,
            reverb_bus: None,
            held: [false; MAX_BUSES],
            bus_pitch: [1.0; MAX_BUSES],
            bus_time: [0.0; MAX_BUSES],
            bus_rate: [1.0; MAX_BUSES],
            bus_audible: [1.0; MAX_BUSES],
            bus_level: [1.0; MAX_BUSES],
            listener: Listener::default(),
            tables: SincTables::new(),
            mix: vec![0.0; MAX_BUSES * 2 * BLOCK],
            work: Work {
                a: [0.0; BLOCK],
                b: [0.0; BLOCK],
                l: [0.0; BLOCK],
                r: [0.0; BLOCK],
                pull: vec![0.0; (BLOCK * MAX_RATIO as usize + 256) * 2],
            },
            limiter,
            // The same 0.68 ms whatever the rate.
            declick_decay: (-1.0 / (0.000_68 * rate.max(1.0))).exp().limit(0.0, 0.9999),
            block: [0.0; BLOCK * 2],
            block_pos: BLOCK,
            clock: 0,
            seq: 0,
        }
    }

    /// The configuration the engine was built with.
    #[must_use]
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Frames the master limiter delays the output by (zero without it).
    #[must_use]
    pub fn latency_frames(&self) -> usize {
        self.limiter.as_ref().map_or(0, Limiter::latency_frames)
    }

    /// Fill `out` — interleaved at the configured channel count — with
    /// the next frames of the mix. The whole buffer is written, and
    /// every sample written is a finite number within ±1.
    ///
    /// Takes no lock, allocates nothing, never waits and cannot panic. A
    /// mono device receives the average of left and right; channels
    /// beyond the second are silent.
    pub fn fill(&mut self, out: &mut [f32]) {
        let channels = usize::from(self.config.channels.max(1));
        let frames = out.len() / channels;
        let mut done = 0;
        while done < frames {
            if self.block_pos >= BLOCK {
                self.render_block();
                self.block_pos = 0;
            }
            let take = (BLOCK - self.block_pos).min(frames - done);
            let block = &self.block[self.block_pos * 2..(self.block_pos + take) * 2];
            let target = &mut out[done * channels..(done + take) * channels];
            for (frame, pair) in target
                .chunks_exact_mut(channels)
                .zip(block.as_chunks::<2>().0)
            {
                let (left, right) = (pair[0], pair[1]);
                if let [only] = frame {
                    *only = (left + right) * 0.5;
                } else if let [first, second, rest @ ..] = frame {
                    *first = left;
                    *second = right;
                    rest.fill(0.0);
                }
            }
            self.block_pos += take;
            done += take;
        }
        if let Some(tail) = out.get_mut(frames * channels..) {
            tail.fill(0.0);
        }
    }

    /// Mix `frames` frames and throw them away. For runs with no device
    /// — headless, muted, under test — where time must still pass for the
    /// engine: voices advance and finish, events are raised, streams are
    /// consumed, exactly as if something were listening.
    pub fn advance(&mut self, frames: usize) {
        let channels = usize::from(self.config.channels.max(1));
        let mut scratch = [0.0_f32; 512];
        let whole = (scratch.len() / channels).max(1) * channels;
        let mut left = frames.saturating_mul(channels);
        if whole > scratch.len() {
            // More channels than the scratch holds: mix block by block.
            let mut remaining = frames;
            while remaining > 0 {
                if self.block_pos >= BLOCK {
                    self.render_block();
                    self.block_pos = 0;
                }
                let take = (BLOCK - self.block_pos).min(remaining);
                self.block_pos += take;
                remaining -= take;
            }
            return;
        }
        while left > 0 {
            let take = left.min(whole);
            self.fill(&mut scratch[..take]);
            left -= take;
        }
    }

    /// Render `frames` frames into a new buffer. Offline use only: this
    /// allocates the buffer it returns.
    #[must_use]
    pub fn render_to_vec(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * usize::from(self.config.channels.max(1))];
        self.fill(&mut out);
        out
    }

    fn retire(&mut self, garbage: Garbage) {
        if let Err(garbage) = self.garbage.push(garbage)
            && self.pending_garbage.len() < self.pending_garbage.capacity()
        {
            self.pending_garbage.push(garbage);
        }
        // With both full the value is dropped here: a deallocation on
        // this thread, which is the lesser evil against leaking it.
    }

    fn flush_pending(&mut self) {
        while let Some(garbage) = self.pending_garbage.pop() {
            if let Err(garbage) = self.garbage.push(garbage) {
                self.pending_garbage.push(garbage);
                break;
            }
        }
        for voice in &mut self.voices {
            if let Some((handle, reason)) = voice.finish
                && self
                    .events
                    .push(AudioEvent::VoiceFinished {
                        voice: handle,
                        reason,
                    })
                    .is_ok()
            {
                voice.finish = None;
            }
        }
    }

    /// Retire a voice. `cut` says it was audible up to the end of the
    /// previous block and is being removed before this one — a step the
    /// bus absorbs. A voice that ended by itself needs no such help.
    fn end_voice(&mut self, index: usize, reason: FinishReason, cut: bool) {
        let Some(voice) = self.voices.get_mut(index) else {
            return;
        };
        if !voice.active {
            return;
        }
        voice.active = false;
        voice.finish = Some((
            VoiceHandle {
                index: index as u32,
                generation: voice.generation,
            },
            reason,
        ));
        if cut && voice.real && voice.started {
            let bus = &mut self.buses[usize::from(voice.bus) % MAX_BUSES];
            bus.declick[0] = scrub(bus.declick[0] + voice.last[0], BUS_LIMIT);
            bus.declick[1] = scrub(bus.declick[1] + voice.last[1], BUS_LIMIT);
        }
        voice.real = false;
        voice.last = [0.0; 2];
        let source = core::mem::replace(&mut voice.src.source, Source::None);
        voice.src.next_mark = None;
        match source {
            Source::Generator(generator) => self.retire(Garbage::Generator(generator)),
            Source::Stream(stream) => self.retire(Garbage::Stream(stream)),
            Source::Sound(_) | Source::None => {}
        }
    }

    /// Whether `bus` is `ancestor` or mixes into it through its parents.
    fn bus_under(&self, bus: u8, ancestor: u8) -> bool {
        let mut cursor = usize::from(bus) % MAX_BUSES;
        for _ in 0..MAX_BUSES {
            if cursor == usize::from(ancestor) {
                return true;
            }
            if cursor == 0 {
                break;
            }
            cursor = usize::from(self.buses[cursor].parent) % MAX_BUSES;
        }
        false
    }

    fn bus_exists(&self, bus: u8) -> bool {
        self.buses
            .get(usize::from(bus))
            .is_some_and(|bus| bus.exists)
    }

    fn voice_mut(&mut self, handle: VoiceHandle) -> Option<&mut Voice> {
        self.voices
            .get_mut(handle.index as usize)
            .filter(|voice| voice.active && voice.generation == handle.generation)
    }

    fn start_voice(&mut self, start: VoiceStart) {
        let index = start.voice.index as usize;
        if index >= self.voices.len() {
            // Not a slot of this engine: free what came with it, off
            // this thread.
            match start.source {
                Source::Generator(generator) => self.retire(Garbage::Generator(generator)),
                Source::Stream(stream) => self.retire(Garbage::Stream(stream)),
                Source::Sound(_) | Source::None => {}
            }
            return;
        }
        if self.voices[index].active {
            self.end_voice(index, FinishReason::Stolen, true);
        }
        let params = start.params;
        let rate = self.config.sample_rate;
        let clock = self.clock;
        self.seq += 1;
        let seq = self.seq;
        let mut total = 0;
        let mut loop_region = params.loop_region;
        let mut next_marker = 0;
        let mut missing = false;
        if let Source::Sound(sound) = &start.source {
            match self.sounds.get(*sound as usize).and_then(Option::as_ref) {
                Some(data) => {
                    total = data.frames();
                    loop_region = loop_region.or(data.loop_region);
                    next_marker = data
                        .markers
                        .partition_point(|marker| marker.frame < params.start_frame);
                }
                None => missing = true,
            }
        } else {
            total = u64::MAX;
        }
        let (loop_start, loop_end) = match loop_region {
            Some((start, end)) if start < end.min(total) => (start, end.min(total)),
            _ => (0, total),
        };
        let bus = if self.bus_exists(params.bus.0) {
            params.bus.0
        } else {
            0
        };
        let send = params.send.filter(|(bus, _)| self.bus_exists(bus.0));
        let (start_frame, start_bus) = match params.start {
            StartTime::AfterFrames(frames) => (clock.saturating_add(frames), None),
            StartTime::AtFrame(frame) => (frame, None),
            StartTime::OnBus(clock_bus, frame) if self.bus_exists(clock_bus.0) => {
                (u64::MAX, Some((clock_bus.0, frame as f64)))
            }
            // Now — and a bus that does not exist has no clock to wait on.
            StartTime::Now | StartTime::OnBus(..) => (0, None),
        };
        let voice = &mut self.voices[index];
        voice.active = true;
        voice.generation = start.voice.generation;
        voice.finish = None;
        voice.src = SourceState {
            source: start.source,
            cursor: params.start_frame.min(total),
            total,
            looping: params.looping && loop_end > loop_start,
            loop_start,
            loop_end,
            next_marker,
            exhausted: false,
            underrun: false,
            looped: false,
            next_mark: None,
        };
        voice.channels = usize::from(start.channels.clamp(1, 2));
        voice.rate_ratio = f64::from(start.source_rate.max(1)) / f64::from(rate.max(1));
        voice.resampler.reset();
        voice.bus = bus;
        (voice.send_bus, voice.send_gain) = send.map_or((NO_BUS, 0.0), |(bus, gain)| {
            (bus.0, finite_or(gain, 0.0).limit(-GAIN_LIMIT, GAIN_LIMIT))
        });
        // A value that is not a number would poison every filter and
        // delay line downstream of the voice, so none gets in.
        voice.volume = finite_or(params.volume, 0.0).limit(-GAIN_LIMIT, GAIN_LIMIT);
        voice.volume_target = voice.volume;
        voice.volume_step = 0.0;
        voice.pitch = finite_or(params.pitch, 1.0).limit(MIN_PITCH, MAX_PITCH);
        voice.pitch_target = voice.pitch;
        voice.pitch_step = 0.0;
        voice.pan = finite_or(params.pan, 0.0).limit(-1.0, 1.0);
        voice.fade_curve = params.fade_curve;
        voice.fade_action = FadeAction::None;
        voice.fade_target = 1.0;
        if start.fade_in_frames > 0 {
            voice.fade = 0.0;
            voice.fade_step = 1.0 / start.fade_in_frames as f32;
        } else {
            voice.fade = 1.0;
            voice.fade_step = 0.0;
        }
        voice.paused = params.paused;
        voice.start_frame = start_frame;
        voice.start_bus = start_bus;
        voice.stop_at = None;
        voice.stop_bus = None;
        voice.seek = None;
        voice.priority = params.priority;
        voice.lowpass = finite_or(params.lowpass_hz, OPEN_CUTOFF).limit(20.0, OPEN_CUTOFF);
        voice.seq = seq;
        voice.emitter = params.emitter;
        voice.spatial = None;
        voice.audibility = 0.0;
        voice.real = false;
        voice.begun = false;
        voice.started = false;
        // A voice that fades in starts from nothing: its first block
        // ramps up from zero instead of opening at that block's level.
        voice.from_silence = start.fade_in_frames > 0;
        voice.gains = [0.0; 2];
        voice.send_prev = 0.0;
        voice.reverb_prev = 0.0;
        voice.ratio_prev = 1.0;
        voice.lp_k = 1.0;
        voice.lp = [[0.0; 2]; 2];
        voice.itd.fill(0.0);
        voice.itd_pos = 0;
        voice.ear = [0.0; 2];
        voice.virtual_frac = 0.0;
        voice.last = [0.0; 2];
        if missing {
            self.end_voice(index, FinishReason::Stopped, true);
        }
    }

    /// Stop a voice now: at once if it has never sounded or is paused,
    /// else through its fade.
    fn stop_voice(&mut self, index: usize, stop: PendingStop) {
        let Some(voice) = self.voices.get_mut(index) else {
            return;
        };
        if !voice.active {
            return;
        }
        if voice.paused || !voice.begun || !voice.started {
            self.end_voice(index, FinishReason::Stopped, true);
        } else {
            voice.begin_stop(stop);
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::LoadSound { index, data } => {
                let old = match self.sounds.get_mut(index as usize) {
                    Some(slot) => slot.replace(data),
                    None => Some(data),
                };
                if let Some(old) = old {
                    self.retire(Garbage::Sound(old));
                }
            }
            Command::UnloadSound { index } => {
                for voice in 0..self.voices.len() {
                    if self.voices[voice].active
                        && matches!(self.voices[voice].src.source, Source::Sound(sound) if sound == index)
                    {
                        self.end_voice(voice, FinishReason::Stopped, true);
                    }
                }
                if let Some(old) = self.sounds.get_mut(index as usize).and_then(Option::take) {
                    self.retire(Garbage::Sound(old));
                }
            }
            Command::Play(start) => self.start_voice(start),
            Command::Stop {
                voice,
                fade_frames,
                curve,
                at,
            } => {
                let clock = self.clock;
                let stop = PendingStop { fade_frames, curve };
                let on_bus = match at {
                    Some(When::Bus(bus, _)) => self.bus_exists(bus),
                    _ => false,
                };
                let mut now = false;
                if let Some(v) = self.voice_mut(voice) {
                    match at {
                        Some(When::Frame(frame)) if frame > clock => {
                            v.stop_at = Some((frame, stop));
                        }
                        Some(When::Bus(bus, frame)) if on_bus => {
                            v.stop_bus = Some((bus, frame as f64, stop));
                        }
                        _ => now = true,
                    }
                }
                if now {
                    self.stop_voice(voice.index as usize, stop);
                }
            }
            Command::Pause { voice, fade_frames } => {
                if let Some(v) = self.voice_mut(voice)
                    && !v.paused
                    && v.fade_action != FadeAction::Stop
                {
                    if v.started {
                        v.fade_target = 0.0;
                        v.fade_step = 1.0 / fade_frames.max(MIN_FADE_FRAMES) as f32;
                        v.fade_action = FadeAction::Pause;
                    } else {
                        v.paused = true;
                    }
                }
            }
            Command::Resume { voice, fade_frames } => {
                if let Some(v) = self.voice_mut(voice)
                    && v.fade_action != FadeAction::Stop
                {
                    if v.begun {
                        if v.paused && v.started {
                            v.fade = 0.0;
                        }
                        v.fade_action = FadeAction::None;
                        v.fade_target = 1.0;
                        v.fade_step = 1.0 / fade_frames.max(MIN_FADE_FRAMES) as f32;
                    } else if fade_frames > 0 {
                        // Started paused and never heard: the longer of
                        // its own fade-in and the one asked for now.
                        let step = 1.0 / fade_frames as f32;
                        if v.fade >= 1.0 || step < v.fade_step {
                            v.fade = 0.0;
                            v.fade_target = 1.0;
                            v.fade_step = step;
                            v.from_silence = true;
                        }
                    }
                    v.paused = false;
                }
            }
            Command::Seek {
                voice,
                frame,
                discard_to,
            } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.seek = Some((frame, discard_to));
                    if !v.started || v.paused {
                        v.apply_seek();
                    }
                }
            }
            Command::SetVolume {
                voice,
                volume,
                ramp_frames,
            } => {
                if let Some(v) = self.voice_mut(voice)
                    && volume.is_finite()
                {
                    let volume = volume.limit(-GAIN_LIMIT, GAIN_LIMIT);
                    v.volume_target = volume;
                    if ramp_frames == 0 {
                        v.volume = volume;
                    } else {
                        v.volume_step = (volume - v.volume).abs() / ramp_frames as f32;
                    }
                }
            }
            Command::SetPitch {
                voice,
                pitch,
                ramp_frames,
            } => {
                if let Some(v) = self.voice_mut(voice)
                    && pitch.is_finite()
                {
                    let pitch = pitch.limit(MIN_PITCH, MAX_PITCH);
                    v.pitch_target = pitch;
                    if ramp_frames == 0 {
                        v.pitch = pitch;
                    } else {
                        v.pitch_step = (pitch - v.pitch).abs() / ramp_frames as f32;
                    }
                }
            }
            Command::SetPan { voice, pan } => {
                if let Some(v) = self.voice_mut(voice)
                    && pan.is_finite()
                {
                    v.pan = pan.limit(-1.0, 1.0);
                }
            }
            Command::SetLooping { voice, looping } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.src.looping = looping && v.src.loop_end > v.src.loop_start;
                }
            }
            Command::SetSend { voice, bus, gain } => {
                let exists = self.bus_exists(bus);
                if let Some(v) = self.voice_mut(voice)
                    && exists
                    && gain.is_finite()
                {
                    v.send_bus = bus;
                    v.send_gain = gain.limit(-GAIN_LIMIT, GAIN_LIMIT);
                }
            }
            Command::SetEmitter { voice, emitter } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.emitter = emitter;
                }
            }
            Command::SetEmitterPosition {
                voice,
                position,
                velocity,
            } => {
                if let Some(emitter) = self.voice_mut(voice).and_then(|v| v.emitter.as_mut()) {
                    emitter.position = position;
                    emitter.velocity = velocity;
                }
            }
            Command::SetOcclusion { voice, occlusion } => {
                if let Some(emitter) = self.voice_mut(voice).and_then(|v| v.emitter.as_mut()) {
                    emitter.occlusion = occlusion;
                }
            }
            Command::SetLowpass { voice, cutoff } => {
                if let Some(v) = self.voice_mut(voice)
                    && cutoff.is_finite()
                {
                    v.lowpass = cutoff.limit(20.0, OPEN_CUTOFF);
                }
            }
            Command::SetListener(listener) => self.listener = listener,
            Command::SetReverbBus { bus } => {
                self.reverb_bus = bus.filter(|bus| usize::from(*bus) < MAX_BUSES);
            }
            Command::CreateBus { bus, parent } => {
                let clock = self.clock;
                if let Some(slot) = self.buses.get_mut(usize::from(bus))
                    && !slot.exists
                {
                    slot.exists = true;
                    slot.parent = parent.min(MAX_BUSES as u8 - 1);
                    // A new bus's clock starts level with the engine's.
                    slot.time = clock as f64;
                }
            }
            Command::SetBusOrder { order, count } => {
                self.order = order;
                self.order_count = usize::from(count).min(MAX_BUSES);
            }
            Command::SetBusVolume {
                bus,
                volume,
                ramp_frames,
            } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus))
                    && volume.is_finite()
                {
                    let volume = volume.limit(-GAIN_LIMIT, GAIN_LIMIT);
                    bus.volume_target = volume;
                    if ramp_frames == 0 {
                        bus.volume = volume;
                    } else {
                        bus.volume_step = (volume - bus.volume).abs() / ramp_frames as f32;
                    }
                }
            }
            Command::SetBusDuckGain {
                bus,
                gain,
                ramp_frames,
            } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus))
                    && gain.is_finite()
                {
                    let gain = gain.limit(-GAIN_LIMIT, GAIN_LIMIT);
                    bus.duck_target = gain;
                    if ramp_frames == 0 {
                        bus.duck = gain;
                    } else {
                        bus.duck_step = (gain - bus.duck).abs() / ramp_frames as f32;
                    }
                }
            }
            Command::SetBusPitch {
                bus,
                pitch,
                ramp_frames,
            } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus))
                    && pitch.is_finite()
                {
                    let pitch = pitch.limit(MIN_PITCH, MAX_PITCH);
                    bus.pitch_target = pitch;
                    if ramp_frames == 0 {
                        bus.pitch = pitch;
                    } else {
                        bus.pitch_step = (pitch - bus.pitch).abs() / ramp_frames as f32;
                    }
                }
            }
            Command::SetBusPaused {
                bus,
                paused,
                fade_frames,
            } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus)) {
                    bus.paused = paused;
                    bus.pause_step = BLOCK as f32 / fade_frames.max(BLOCK as u32) as f32;
                }
            }
            Command::StopBus { bus, fade_frames } => {
                let stop = PendingStop {
                    fade_frames,
                    curve: None,
                };
                for index in 0..self.voices.len() {
                    if self.voices[index].active && self.bus_under(self.voices[index].bus, bus) {
                        self.stop_voice(index, stop);
                    }
                }
            }
            Command::SetBusMute { bus, mute } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus)) {
                    bus.mute = mute;
                }
            }
            Command::SetBusSend { bus, target, gain } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus))
                    && usize::from(target) < MAX_BUSES
                    && gain.is_finite()
                {
                    let slot = bus
                        .sends
                        .iter()
                        .position(|send| send.0 == target)
                        .or_else(|| bus.sends.iter().position(|send| send.0 == NO_BUS));
                    if let Some(slot) = slot {
                        bus.sends[slot] = (target, gain.limit(-GAIN_LIMIT, GAIN_LIMIT));
                    }
                }
            }
            Command::SetBusDucking { bus, ducking } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus)) {
                    bus.ducking = ducking;
                }
            }
            Command::SetEffect {
                bus,
                slot,
                effect,
                ramps,
            } => {
                let (old, old_ramps) = match self
                    .buses
                    .get_mut(usize::from(bus))
                    .filter(|bus| usize::from(slot) < bus.effects.len())
                {
                    Some(bus) => {
                        let index = usize::from(slot);
                        bus.cancel_ramps(slot);
                        // In from nothing over its first block.
                        bus.wet[index] = 0.0;
                        bus.remove[index] = false;
                        bus.bypass[index] = false;
                        (
                            bus.effects[index].replace(effect),
                            core::mem::replace(&mut bus.ramps[index], ramps),
                        )
                    }
                    None => (Some(effect), ramps),
                };
                if let Some(old) = old {
                    self.retire(Garbage::Effect(old));
                }
                if !old_ramps.is_empty() {
                    self.retire(Garbage::Ramps(old_ramps));
                }
            }
            Command::RemoveEffect { bus, slot } => {
                if let Some(bus) = self.buses.get_mut(usize::from(bus))
                    && let Some(flag) = bus.remove.get_mut(usize::from(slot))
                {
                    // Out over the next block, then retired.
                    *flag = true;
                    bus.cancel_ramps(slot);
                }
            }
            Command::SetEffectParam {
                bus,
                slot,
                param,
                ramp,
                value,
                from,
                ramp_frames,
            } => {
                let Some(bus) = self.buses.get_mut(usize::from(bus)) else {
                    return;
                };
                let index = usize::from(slot);
                let (Some(Some(effect)), Some(table), Some(gliding)) = (
                    bus.effects.get_mut(index),
                    bus.ramps.get_mut(index),
                    bus.gliding.get_mut(index),
                ) else {
                    return;
                };
                if value.is_nan() {
                    return;
                }
                // The entry the game side gave this parameter. Only a
                // parameter it does not remember has none, and that one
                // was sent with no glide.
                let entry = table.get_mut(usize::from(ramp)).filter(|_| ramp != NO_RAMP);
                let Some(entry) = entry else {
                    effect.set_param(param, value);
                    return;
                };
                let existing = entry.active && entry.param == param;
                if ramp_frames == 0 {
                    if entry.active {
                        entry.active = false;
                        *gliding = gliding.saturating_sub(1);
                    }
                    effect.set_param(param, value);
                    return;
                }
                // A glide already under way carries on from where it is.
                let current = if existing {
                    entry.current
                } else {
                    finite_or(from, value)
                };
                if !entry.active {
                    *gliding = gliding.saturating_add(1);
                }
                *entry = ParamRamp {
                    active: true,
                    param,
                    current,
                    target: value,
                    step: (value - current).abs() / ramp_frames as f32,
                };
            }
            Command::SetEffectBypass { bus, slot, bypass } => {
                if let Some(flag) = self
                    .buses
                    .get_mut(usize::from(bus))
                    .and_then(|bus| bus.bypass.get_mut(usize::from(slot)))
                {
                    *flag = bypass;
                }
            }
        }
    }

    fn render_block(&mut self) {
        let mut budget = self.config.command_capacity;
        while budget > 0 {
            let Some(command) = self.commands.pop() else {
                break;
            };
            self.apply(command);
            budget -= 1;
        }
        self.flush_pending();

        // Which buses hold their voices — any bus on the way to the master
        // that is paused and has finished fading out — the pitch each bus
        // hands its voices (the product of the pitches on that way), and
        // how much of a voice on each bus reaches the output.
        for bus in &mut self.buses {
            bus.pitch = approach(bus.pitch, bus.pitch_target, bus.pitch_step * BLOCK as f32);
        }
        for bus in 0..MAX_BUSES {
            let mut held = false;
            let mut pitch = 1.0_f32;
            let mut audible = 1.0_f32;
            let mut level = 1.0_f32;
            let mut cursor = bus;
            for _ in 0..MAX_BUSES {
                let step = &self.buses[cursor];
                held |= step.paused && step.pause_gain <= 0.0;
                pitch *= step.pitch;
                audible *= step.gain_prev.abs();
                level *= (step.volume_target * step.duck_target).abs();
                if cursor == 0 {
                    break;
                }
                cursor = usize::from(step.parent) % MAX_BUSES;
            }
            let pitch = finite_or(pitch, 1.0).limit(MIN_PITCH, MAX_PITCH);
            self.held[bus] = held;
            self.bus_pitch[bus] = pitch;
            self.bus_audible[bus] = finite_or(audible, 0.0);
            self.bus_level[bus] = finite_or(level, 0.0);
            // The bus's clock moves at the pitch its voices play at,
            // averaged across the block as their own reading is.
            let state = &mut self.buses[bus];
            self.bus_time[bus] = state.time;
            self.bus_rate[bus] = if held {
                0.0
            } else {
                f64::from(state.rate_prev + pitch) * 0.5
            };
            state.rate_prev = pitch;
        }

        // Geometry and audibility for every live voice, then decide which
        // are real this block.
        let speed_of_sound = self.config.speed_of_sound;
        let ears = self.config.spatial_mode == SpatialMode::Headphones;
        let mut candidates = 0;
        self.rank.clear();
        for (index, voice) in self.voices.iter_mut().enumerate() {
            if !voice.active {
                continue;
            }
            voice.src.looped = false;
            let bus = usize::from(voice.bus) % MAX_BUSES;
            let mut distance = 1.0_f32;
            voice.spatial = voice.emitter.as_ref().map(|emitter| {
                let spatial = evaluate(&self.listener, emitter, speed_of_sound, ears);
                distance = 1.0 + (spatial.gain - 1.0) * emitter.spatial_blend.limit(0.0, 1.0);
                spatial
            });
            // A level that is not a number must not win a real slot.
            let level = finite_or(
                voice.volume_target.abs()
                    * voice.fade_curve.gain(voice.fade.max(voice.fade_target))
                    * self.bus_audible[bus]
                    * distance,
                0.0,
            );
            // What stealing ranks: the level the voice will have once it is
            // let go again. A pause (its own or its bus's) and a mute are
            // the game holding a voice it means to hear later, not a sign
            // that the voice does not matter.
            let resting = voice.paused || voice.fade_action == FadeAction::Pause;
            let fade = if resting {
                1.0
            } else {
                voice.fade_curve.gain(voice.fade.max(voice.fade_target))
            };
            let kept = finite_or(
                voice.volume_target.abs() * fade * self.bus_level[bus] * distance,
                0.0,
            );
            // A voice already being heard keeps its place against one
            // that is only marginally louder.
            voice.audibility = if voice.real {
                level * REAL_VOICE_MARGIN
            } else {
                level
            };
            self.shared.audibility[index].store(kept.to_bits(), Ordering::Relaxed);
            if !voice.paused && !self.held[bus] {
                candidates += 1;
                self.rank.push(index as u32);
            }
        }
        let cap = self.config.max_real_voices;
        if candidates > cap {
            let voices = &self.voices;
            self.rank.sort_unstable_by(|a, b| {
                let (a, b) = (&voices[*a as usize], &voices[*b as usize]);
                b.priority
                    .cmp(&a.priority)
                    .then(b.audibility.total_cmp(&a.audibility))
                    .then(b.seq.cmp(&a.seq))
            });
        }
        let mut real_count = 0_u32;
        for (position, index) in self.rank.iter().enumerate() {
            let now_real = position < cap;
            let voice = &mut self.voices[*index as usize];
            if now_real && !voice.real {
                // Promoted: restart the reader at the cursor and fade in.
                // A voice that has moved at all — heard before, or only
                // ever run unheard — comes in mid-content, so its first
                // segment ramps up from silence. Only one that has not yet
                // reached its start opens at its level, as any start does.
                voice.resampler.reset();
                voice.from_silence |= voice.started || voice.begun;
                voice.started = false;
                voice.lp = [[0.0; 2]; 2];
                voice.ear = [0.0; 2];
                voice.itd.fill(0.0);
            } else if !now_real && voice.real && voice.started {
                let bus = &mut self.buses[usize::from(voice.bus) % MAX_BUSES];
                bus.declick[0] = scrub(bus.declick[0] + voice.last[0], BUS_LIMIT);
                bus.declick[1] = scrub(bus.declick[1] + voice.last[1], BUS_LIMIT);
                voice.last = [0.0; 2];
                // The reader had pulled a little ahead of what was heard.
                // Give that back, so the voice carries on silently from
                // where it was heard and returns exactly on time.
                let ahead = voice.resampler.unread();
                let src = &mut voice.src;
                if matches!(src.source, Source::Sound(_)) {
                    let span = src.loop_end.saturating_sub(src.loop_start);
                    let wrapped = src.looping
                        && span > 0
                        && src.cursor >= src.loop_start
                        && src.cursor - src.loop_start < ahead;
                    src.cursor = if wrapped {
                        let short = (ahead - (src.cursor - src.loop_start)) % span;
                        src.loop_end - short
                    } else {
                        src.cursor.saturating_sub(ahead)
                    };
                    src.next_marker = usize::MAX;
                }
            }
            voice.real = now_real;
            real_count += u32::from(now_real);
        }
        let virtual_count = (candidates as u32).saturating_sub(real_count);

        for bus in 0..MAX_BUSES {
            if self.buses[bus].exists {
                self.mix[bus * 2 * BLOCK..(bus + 1) * 2 * BLOCK].fill(0.0);
            }
        }

        let rate = self.config.sample_rate as f32;
        for index in 0..self.voices.len() {
            if !self.voices[index].active
                || self.voices[index].paused
                || self.held[usize::from(self.voices[index].bus) % MAX_BUSES]
            {
                continue;
            }
            let mut events = EventBuf {
                items: [None; 16],
                len: 0,
            };
            let ctx = Ctx {
                bus_pitch: &self.bus_pitch,
                bus_time: &self.bus_time,
                bus_rate: &self.bus_rate,
                sounds: &self.sounds,
                tables: &self.tables,
                rate,
                mode: self.config.spatial_mode,
                reverb_bus: self.reverb_bus.filter(|bus| {
                    self.buses
                        .get(usize::from(*bus))
                        .is_some_and(|bus| bus.exists)
                }),
                clock: self.clock,
            };
            let voice = &mut self.voices[index];
            let handle = VoiceHandle {
                index: index as u32,
                generation: voice.generation,
            };
            let finished = if voice.real {
                render_voice(
                    voice,
                    handle,
                    &ctx,
                    &mut self.work,
                    &mut self.mix,
                    &mut events,
                )
            } else {
                advance_virtual(voice, handle, &ctx, &mut self.work.pull, &mut events)
            };
            self.shared.positions[index].store(voice.src.cursor, Ordering::Relaxed);
            for event in events.items.iter().take(events.len).flatten() {
                // A full queue drops markers and loop notices; finishes
                // are held and retried.
                let _ = self.events.push(*event);
            }
            if let Some(reason) = finished {
                self.end_voice(index, reason, false);
            }
        }

        self.process_buses();

        self.clock += BLOCK as u64;
        self.shared.clock.store(self.clock, Ordering::Relaxed);
        for bus in 0..MAX_BUSES {
            let state = &mut self.buses[bus];
            state.time += self.bus_rate[bus] * BLOCK as f64;
            self.shared.bus_time[bus].store(state.time.to_bits(), Ordering::Relaxed);
        }
        self.shared.real_voices.store(real_count, Ordering::Relaxed);
        self.shared
            .virtual_voices
            .store(virtual_count, Ordering::Relaxed);
    }

    fn process_buses(&mut self) {
        let rate = self.config.sample_rate as f32;
        let mut left = [0.0_f32; BLOCK];
        let mut right = [0.0_f32; BLOCK];
        let mut dry_left = [0.0_f32; BLOCK];
        let mut dry_right = [0.0_f32; BLOCK];
        let mut master_done = false;
        for position in 0..=self.order_count {
            // The master is always last, whatever order was published.
            let index = if position == self.order_count {
                if master_done {
                    break;
                }
                0
            } else {
                usize::from(self.order[position]) % MAX_BUSES
            };
            if !self.buses[index].exists || (index == 0 && position != self.order_count) {
                continue;
            }
            if index == 0 {
                master_done = true;
            }
            let base = index * 2 * BLOCK;
            left.copy_from_slice(&self.mix[base..base + BLOCK]);
            right.copy_from_slice(&self.mix[base + BLOCK..base + 2 * BLOCK]);

            let key_level = self.buses[index]
                .ducking
                .map(|ducking| self.buses[ducking.key.index() % MAX_BUSES].level);
            let bus = &mut self.buses[index];
            if bus.declick[0].abs() > 1.0e-5 || bus.declick[1].abs() > 1.0e-5 {
                for i in 0..BLOCK {
                    left[i] += bus.declick[0];
                    right[i] += bus.declick[1];
                    bus.declick[0] *= self.declick_decay;
                    bus.declick[1] *= self.declick_decay;
                }
            } else {
                bus.declick = [0.0; 2];
            }
            // Whatever the voices and child buses added up to, the
            // effects and everything after see ordinary numbers.
            scrub_block(&mut left, BUS_LIMIT);
            scrub_block(&mut right, BUS_LIMIT);

            // Parameters that are gliding move one block further.
            for slot in 0..MAX_EFFECTS {
                if bus.gliding[slot] == 0 {
                    continue;
                }
                let Some(effect) = bus.effects[slot].as_mut() else {
                    bus.cancel_ramps(slot as u8);
                    continue;
                };
                let mut left_gliding = 0_u16;
                for ramp in &mut bus.ramps[slot] {
                    if !ramp.active {
                        continue;
                    }
                    ramp.current = approach(ramp.current, ramp.target, ramp.step * BLOCK as f32);
                    effect.set_param(ramp.param, ramp.current);
                    if ramp.current == ramp.target {
                        ramp.active = false;
                    } else {
                        left_gliding = left_gliding.saturating_add(1);
                    }
                }
                bus.gliding[slot] = left_gliding;
            }

            for slot in 0..MAX_EFFECTS {
                let Some(effect) = bus.effects[slot].as_mut() else {
                    continue;
                };
                let target = if bus.bypass[slot] || bus.remove[slot] {
                    0.0
                } else {
                    1.0
                };
                let wet = bus.wet[slot];
                if wet <= 0.0 && target <= 0.0 {
                    continue;
                }
                let fading = wet != target;
                if fading {
                    dry_left = left;
                    dry_right = right;
                }
                effect.process(&mut left, &mut right);
                // An effect that has produced something that is not a
                // number has state that is not a number: its block is
                // dropped and it starts again clean.
                if firewall(&mut left) | firewall(&mut right) {
                    effect.reset();
                    left.fill(0.0);
                    right.fill(0.0);
                }
                if fading {
                    // In, out or bypassed: across one block, not at once.
                    let step = (target - wet) / BLOCK as f32;
                    let mut mix = wet;
                    for i in 0..BLOCK {
                        mix += step;
                        left[i] = dry_left[i] + (left[i] - dry_left[i]) * mix;
                        right[i] = dry_right[i] + (right[i] - dry_right[i]) * mix;
                    }
                    bus.wet[slot] = target;
                    if target <= 0.0 {
                        // Whatever is still in its delay lines must not
                        // come back when it is switched in again.
                        effect.reset();
                    }
                }
            }

            let mut side_chain = 1.0;
            if let (Some(ducking), Some(key)) = (bus.ducking, key_level) {
                let over = gain_to_db(key) - finite_or(ducking.threshold_db, -30.0);
                let ratio = finite_or(ducking.ratio, 4.0).max(1.0);
                let ceiling = finite_or(ducking.max_reduction_db, 12.0).limit(0.0, 120.0);
                let target = if over > 0.0 {
                    (over * (1.0 - 1.0 / ratio)).limit(0.0, ceiling)
                } else {
                    0.0
                };
                let seconds = if target > bus.reduction_db {
                    ducking.attack
                } else {
                    ducking.release
                };
                let seconds = finite_or(seconds, 0.1).limit(1.0e-3, 60.0);
                let coeff = 1.0 - (-(BLOCK as f32) / (seconds * rate.max(1.0))).exp();
                bus.reduction_db =
                    finite_or(bus.reduction_db + (target - bus.reduction_db) * coeff, 0.0)
                        .limit(0.0, ceiling);
                // Recovered: zero, not a value creeping towards it.
                if target <= 0.0 && bus.reduction_db < 1.0e-6 {
                    bus.reduction_db = 0.0;
                }
                side_chain = db_to_gain(-bus.reduction_db);
            } else {
                bus.reduction_db = 0.0;
            }

            bus.volume = approach(
                bus.volume,
                bus.volume_target,
                bus.volume_step * BLOCK as f32,
            );
            bus.duck = approach(bus.duck, bus.duck_target, bus.duck_step * BLOCK as f32);
            bus.pause_gain = approach(
                bus.pause_gain,
                if bus.paused { 0.0 } else { 1.0 },
                bus.pause_step,
            );
            let target = if bus.mute {
                0.0
            } else {
                finite_or(bus.volume * bus.duck * side_chain * bus.pause_gain, 0.0)
            };
            let step = (target - bus.gain_prev) / BLOCK as f32;
            let mut gain = bus.gain_prev;
            let mut peak = [0.0_f32; 2];
            let mut square = [0.0_f32; 2];
            for i in 0..BLOCK {
                gain += step;
                left[i] *= gain;
                right[i] *= gain;
                peak[0] = peak[0].max(left[i].abs());
                peak[1] = peak[1].max(right[i].abs());
                square[0] += left[i] * left[i];
                square[1] += right[i] * right[i];
            }
            bus.gain_prev = target;
            bus.level = finite_or(peak[0].max(peak[1]), 0.0);
            // Meters hold the largest value since the game last read
            // them: the bit pattern of a non-negative float orders as
            // the float does, so an atomic maximum is enough.
            let meter = &self.shared.meters[index];
            let rms = [
                (square[0] / BLOCK as f32).sqrt(),
                (square[1] / BLOCK as f32).sqrt(),
            ];
            for (cell, value) in meter.iter().zip([peak[0], peak[1], rms[0], rms[1]]) {
                cell.fetch_max(finite_or(value, 0.0).max(0.0).to_bits(), Ordering::Relaxed);
            }

            let sends = bus.sends;
            let parent = usize::from(bus.parent) % MAX_BUSES;
            // Effects that have finished fading out are handed back.
            for slot in 0..MAX_EFFECTS {
                if self.buses[index].remove[slot] && self.buses[index].wet[slot] <= 0.0 {
                    self.buses[index].remove[slot] = false;
                    self.buses[index].cancel_ramps(slot as u8);
                    if let Some(old) = self.buses[index].effects[slot].take() {
                        self.retire(Garbage::Effect(old));
                    }
                    let table = core::mem::take(&mut self.buses[index].ramps[slot]);
                    if !table.is_empty() {
                        self.retire(Garbage::Ramps(table));
                    }
                }
            }
            if index == 0 {
                if let Some(limiter) = &mut self.limiter {
                    limiter.process(&mut left, &mut right);
                }
                // The last word: every sample that leaves is a number,
                // and within full scale.
                for i in 0..BLOCK {
                    self.block[i * 2] = scrub(left[i], 1.0);
                    self.block[i * 2 + 1] = scrub(right[i], 1.0);
                }
                continue;
            }
            mix_add(&mut self.mix, parent as u8, 0, &left, &right, 1.0, 1.0);
            for (target, gain) in sends {
                if target != NO_BUS && usize::from(target) != index && gain != 0.0 {
                    mix_add(&mut self.mix, target, 0, &left, &right, gain, gain);
                }
            }
        }
    }
}

/// Hold a block to the bus limit; reports whether it contained anything
/// that was not a number (which is then silence).
fn firewall(buffer: &mut [f32]) -> bool {
    let mut poisoned = false;
    for sample in buffer {
        if sample.abs() <= BUS_LIMIT {
            continue;
        }
        if sample.is_finite() {
            *sample = BUS_LIMIT.copysign(*sample);
        } else {
            poisoned = true;
            *sample = 0.0;
        }
    }
    poisoned
}

/// Add a stereo segment into a bus's mix buffer with a gain ramp.
fn mix_add(mix: &mut [f32], bus: u8, offset: usize, left: &[f32], right: &[f32], g0: f32, g1: f32) {
    let base = (usize::from(bus) % MAX_BUSES) * 2 * BLOCK;
    let len = left
        .len()
        .min(right.len())
        .min(BLOCK.saturating_sub(offset));
    let Some(target) = mix.get_mut(base..base + 2 * BLOCK) else {
        return;
    };
    let (out_l, out_r) = target.split_at_mut(BLOCK);
    let (out_l, out_r) = (
        &mut out_l[offset..offset + len],
        &mut out_r[offset..offset + len],
    );
    if g0 == 1.0 && g1 == 1.0 {
        for i in 0..len {
            out_l[i] += left[i];
            out_r[i] += right[i];
        }
    } else {
        let step = (g1 - g0) / len.max(1) as f32;
        let mut gain = g0;
        for i in 0..len {
            gain += step;
            out_l[i] += left[i] * gain;
            out_r[i] += right[i] * gain;
        }
    }
}

/// Move a stream's source position across any loop or seek points the
/// reader has passed.
fn follow_stream_marks(
    src: &mut SourceState,
    handle: VoiceHandle,
    channels: usize,
    events: &mut EventBuf,
) {
    let Source::Stream(stream) = &mut src.source else {
        return;
    };
    let read = stream.reader.read_total();
    loop {
        if src.next_mark.is_none() {
            src.next_mark = stream.marks.pop();
        }
        match src.next_mark {
            Some(mark) if mark.at <= read => {
                src.cursor = mark
                    .frame
                    .saturating_add((read - mark.at) / channels.max(1) as u64);
                if mark.looped && !src.looped {
                    src.looped = true;
                    events.push(AudioEvent::Looped { voice: handle });
                }
                src.next_mark = None;
            }
            _ => break,
        }
    }
}

/// Supply source frames to a voice's reader.
fn pull(
    src: &mut SourceState,
    handle: VoiceHandle,
    ctx: &Ctx<'_>,
    scratch: &mut [f32],
    channels: usize,
    a: &mut [f32],
    b: &mut [f32],
    need: usize,
    events: &mut EventBuf,
) -> usize {
    let need = need.min(a.len()).min(b.len());
    match &mut src.source {
        Source::None => 0,
        Source::Sound(sound) => {
            let Some(data) = ctx.sounds.get(*sound as usize).and_then(Option::as_ref) else {
                return 0;
            };
            // The sound as it is now, not as it was when the voice
            // started: nothing here trusts a stored length.
            let stereo = data.channels >= 2;
            let width = if stereo { 2 } else { 1 };
            let total = src.total.min((data.samples.len() / width) as u64);
            let loop_end = src.loop_end.min(total);
            if src.next_marker == usize::MAX {
                src.next_marker = data
                    .markers
                    .partition_point(|marker| marker.frame < src.cursor);
            }
            let mut done = 0;
            let mut laps = 0;
            while done < need {
                let looping = src.looping && src.loop_start < loop_end;
                // Reaching the end of the region from inside it wraps; a
                // voice started past the region plays to the end first.
                let limit = if looping && src.cursor <= loop_end {
                    loop_end
                } else {
                    total
                };
                if src.cursor >= limit {
                    if looping && laps < 4096 {
                        laps += 1;
                        src.cursor = src.loop_start;
                        src.next_marker = data
                            .markers
                            .partition_point(|marker| marker.frame < src.cursor);
                        // One notice a block is enough to say it loops.
                        if !src.looped {
                            src.looped = true;
                            events.push(AudioEvent::Looped { voice: handle });
                        }
                        continue;
                    }
                    break;
                }
                let take = (need - done).min((limit - src.cursor).min(usize::MAX as u64) as usize);
                let from = src.cursor as usize;
                let Some(frames) = data.samples.get(from * width..(from + take) * width) else {
                    break;
                };
                if stereo {
                    for (i, frame) in frames.as_chunks::<2>().0.iter().enumerate() {
                        a[done + i] = frame[0];
                        b[done + i] = frame[1];
                    }
                } else {
                    a[done..done + take].copy_from_slice(frames);
                }
                let end = src.cursor + take as u64;
                while let Some(marker) = data.markers.get(src.next_marker) {
                    if marker.frame >= end {
                        break;
                    }
                    events.push(AudioEvent::Marker {
                        voice: handle,
                        id: marker.id,
                    });
                    src.next_marker += 1;
                }
                src.cursor = end;
                done += take;
            }
            done
        }
        Source::Generator(generator) => {
            if src.exhausted {
                return 0;
            }
            let need = need.min(scratch.len() / channels.max(1));
            let buffer = &mut scratch[..need * channels];
            if !generator.render(buffer, ctx.rate) {
                src.exhausted = true;
            }
            // A generator is code this crate did not write: what it made
            // is scrubbed before it enters the reader's history.
            scrub_block(buffer, SAMPLE_LIMIT);
            deinterleave(buffer, channels, a, b);
            src.cursor = src.cursor.saturating_add(need as u64);
            need
        }
        Source::Stream(stream) => {
            let need = need.min(scratch.len() / channels.max(1));
            let buffer = &mut scratch[..need * channels];
            let got = stream.reader.read(buffer) / channels.max(1);
            scrub_block(&mut buffer[..got * channels], SAMPLE_LIMIT);
            deinterleave(&buffer[..got * channels], channels, a, b);
            let starved = got < need;
            let finished = starved && stream.reader.ended() && stream.reader.available() < channels;
            src.cursor = src.cursor.saturating_add(got as u64);
            follow_stream_marks(src, handle, channels, events);
            if !starved {
                src.underrun = false;
                return need;
            }
            if finished {
                return got;
            }
            // Starved: play silence and say so once.
            a[got..need].fill(0.0);
            if channels == 2 {
                b[got..need].fill(0.0);
            }
            if !src.underrun {
                src.underrun = true;
                events.push(AudioEvent::StreamUnderrun { voice: handle });
            }
            need
        }
    }
}

fn deinterleave(buffer: &[f32], channels: usize, a: &mut [f32], b: &mut [f32]) {
    if channels >= 2 {
        for ((frame, left), right) in buffer.as_chunks::<2>().0.iter().zip(a).zip(b) {
            *left = frame[0];
            *right = frame[1];
        }
    } else {
        for (sample, left) in buffer.iter().zip(a) {
            *left = *sample;
        }
    }
}

/// Turn starts and stops that wait on a bus's clock into engine frames
/// once that clock reaches them inside this block.
fn resolve_bus_times(voice: &mut Voice, ctx: &Ctx<'_>) {
    let frame_of = |bus: u8, time: f64| -> Option<u64> {
        let bus = usize::from(bus) % MAX_BUSES;
        let rate = ctx.bus_rate[bus];
        let now = ctx.bus_time[bus];
        if time <= now {
            return Some(ctx.clock);
        }
        if rate <= 0.0 || time >= now + rate * BLOCK as f64 {
            return None;
        }
        let offset = ((time - now) / rate).ceil().limit(0.0, (BLOCK - 1) as f64);
        Some(ctx.clock + offset as u64)
    };
    if let Some((bus, time)) = voice.start_bus
        && let Some(frame) = frame_of(bus, time)
    {
        voice.start_bus = None;
        voice.start_frame = frame;
    }
    if let Some((bus, time, stop)) = voice.stop_bus
        && let Some(frame) = frame_of(bus, time)
    {
        voice.stop_bus = None;
        voice.stop_at = Some((frame, stop));
    }
}

/// What a block holds for a voice before any of it is rendered: nothing
/// yet, a stop that arrived before the voice ever sounded, or frames
/// from an offset.
enum Opening {
    Waiting,
    StoppedUnheard,
    From(usize),
}

fn opening(voice: &mut Voice, ctx: &Ctx<'_>) -> Opening {
    resolve_bus_times(voice, ctx);
    let block_end = ctx.clock + BLOCK as u64;
    let stop_frame = voice.stop_at.map(|(frame, _)| frame);
    if voice.start_frame >= block_end {
        // Not started. A stop whose time comes first ends it unheard.
        if stop_frame.is_some_and(|frame| frame < block_end) && !voice.begun {
            return Opening::StoppedUnheard;
        }
        return Opening::Waiting;
    }
    let start = voice.start_frame.max(ctx.clock);
    if !voice.begun && stop_frame.is_some_and(|frame| frame <= start) {
        return Opening::StoppedUnheard;
    }
    Opening::From((start - ctx.clock) as usize)
}

/// Mix one block of a real voice. Returns why it finished, if it did.
fn render_voice(
    voice: &mut Voice,
    handle: VoiceHandle,
    ctx: &Ctx<'_>,
    work: &mut Work,
    mix: &mut [f32],
    events: &mut EventBuf,
) -> Option<FinishReason> {
    let block_end = ctx.clock + BLOCK as u64;
    let mut offset = match opening(voice, ctx) {
        Opening::Waiting => return None,
        Opening::StoppedUnheard => return Some(FinishReason::Stopped),
        Opening::From(offset) => offset.min(BLOCK),
    };
    voice.begun = true;
    while offset < BLOCK {
        let mut len = BLOCK - offset;
        if let Some((frame, stop)) = voice.stop_at {
            let now = ctx.clock + offset as u64;
            if frame <= now {
                voice.stop_at = None;
                voice.begin_stop(stop);
            } else if frame < block_end {
                len = ((frame - now) as usize).min(len);
            }
        }
        // A fade that completes inside the block ends its segment there,
        // so fades are exact to the frame rather than to the block.
        if voice.fade != voice.fade_target && voice.fade_step > 0.0 {
            let remaining =
                ((voice.fade - voice.fade_target).abs() / voice.fade_step).ceil() as usize;
            if remaining >= 1 && remaining < len {
                len = remaining;
            }
        }
        let len = len.max(1);
        if let Some(reason) = render_segment(voice, handle, ctx, work, mix, events, offset, len) {
            return Some(reason);
        }
        if voice.paused {
            break;
        }
        offset += len;
    }
    None
}

fn render_segment(
    voice: &mut Voice,
    handle: VoiceHandle,
    ctx: &Ctx<'_>,
    work: &mut Work,
    mix: &mut [f32],
    events: &mut EventBuf,
    offset: usize,
    len: usize,
) -> Option<FinishReason> {
    let len = len.min(BLOCK.saturating_sub(offset));
    if len == 0 {
        return None;
    }
    let n = len as f32;
    let action = voice.advance_ramps(n);
    let mut gain = voice.volume * voice.fade_curve.gain(voice.fade);
    let mut pan = voice.pan;
    let bus_pitch = ctx.bus_pitch[usize::from(voice.bus) % MAX_BUSES];
    let mut ratio = voice.base_ratio(bus_pitch);
    let mut cutoff = voice.lowpass;
    let mut reverb = 0.0;
    let mut positional = false;
    if let (Some(emitter), Some(spatial)) = (&voice.emitter, &voice.spatial) {
        let blend = emitter.spatial_blend.limit(0.0, 1.0);
        positional = blend > 0.0;
        gain *= 1.0 + (spatial.gain - 1.0) * blend;
        pan += (spatial.pan - pan) * blend;
        ratio *= f64::from(1.0 + (spatial.pitch - 1.0) * blend);
        if positional {
            cutoff = cutoff.min(spatial.cutoff);
        }
        // Relative to the dry level the wet send rises with distance, so
        // the wet signal itself falls with the square root of the gain.
        let distance_gain = 1.0 + (spatial.distance_gain - 1.0) * blend;
        reverb = (emitter.reverb_send.max(0.0) / distance_gain.max(1.0e-4).sqrt()).min(64.0);
    }
    if voice.seek.is_some() {
        gain = 0.0;
    }
    // An emitter or listener at a position that is not a number must not
    // reach the mix: such a voice is silent until its geometry is sane.
    if !(gain.is_finite()
        && pan.is_finite()
        && ratio.is_finite()
        && cutoff.is_finite()
        && reverb.is_finite())
    {
        gain = 0.0;
        pan = 0.0;
        ratio = voice.base_ratio(1.0);
        cutoff = OPEN_CUTOFF;
        reverb = 0.0;
    }
    let gain = gain.limit(-GAIN_LIMIT, GAIN_LIMIT);
    let ratio = ratio.limit(MIN_RATIO, MAX_RATIO);
    let fresh = !voice.started;
    let r0 = if fresh { ratio } else { voice.ratio_prev };
    voice.ratio_prev = ratio;

    let channels = voice.channels;
    let Work {
        a,
        b,
        l,
        r,
        pull: scratch,
    } = work;
    let (a, b) = (&mut a[..len], &mut b[..len]);
    let (produced, finished) = {
        let src = &mut voice.src;
        voice
            .resampler
            .process(ctx.tables, channels, r0, ratio, a, b, |pa, pb, need| {
                pull(src, handle, ctx, scratch, channels, pa, pb, need, events)
            })
    };
    let produced = produced.min(len);
    a[produced..].fill(0.0);
    b[produced..].fill(0.0);

    let mono = channels == 1 || positional;
    if channels == 2 && mono {
        for i in 0..len {
            a[i] = (a[i] + b[i]) * 0.5;
        }
    }
    // Whatever the source held — a sound, a generator's output, a
    // decoder's — what goes on into filters with memory is a number of
    // sane size.
    scrub_block(a, SAMPLE_LIMIT * 2.0);
    if !mono {
        scrub_block(b, SAMPLE_LIMIT * 2.0);
    }

    // Distance and occlusion low-pass: two one-poles, coefficient ramped.
    let k = if cutoff >= OPEN_CUTOFF * 0.98 {
        1.0
    } else {
        one_pole_coeff(cutoff, ctx.rate)
    };
    let k0 = if fresh { k } else { voice.lp_k };
    voice.lp_k = k;
    let filtered = if mono { 1 } else { 2 };
    for channel in 0..filtered {
        let buffer: &mut [f32] = if channel == 0 { &mut *a } else { &mut *b };
        let state = &mut voice.lp[channel];
        if k < 1.0 || k0 < 1.0 {
            if fresh && !voice.from_silence {
                *state = [buffer[0]; 2];
            }
            let step = (k - k0) / n;
            let mut kk = k0;
            for sample in buffer.iter_mut() {
                kk += step;
                state[0] += (*sample - state[0]) * kk + ANTI_DENORMAL;
                state[1] += (state[0] - state[1]) * kk;
                *sample = state[1];
            }
        } else {
            *state = [buffer[len - 1]; 2];
        }
    }

    let (l, r) = (&mut l[..len], &mut r[..len]);
    let start_gains = |voice: &Voice, target: [f32; 2]| {
        if !fresh {
            voice.gains
        } else if voice.from_silence {
            [0.0; 2]
        } else {
            target
        }
    };
    let headphones = ctx.mode == SpatialMode::Headphones && positional;
    if let (true, Some(spatial)) = (mono && headphones, voice.spatial) {
        let (pl, pr) = equal_power_pan(pan * 0.6);
        let target = [gain * pl, gain * pr];
        let g0 = start_gains(voice, target);
        let d1 = [
            (spatial.delay[0] * ctx.rate).limit(0.0, ITD_MAX),
            (spatial.delay[1] * ctx.rate).limit(0.0, ITD_MAX),
        ];
        let coeff = |cutoff: f32| {
            if cutoff >= OPEN_CUTOFF * 0.98 {
                1.0
            } else {
                one_pole_coeff(cutoff, ctx.rate)
            }
        };
        let e1 = [coeff(spatial.ear_cutoff[0]), coeff(spatial.ear_cutoff[1])];
        let (d0, e0) = if fresh {
            (d1, e1)
        } else {
            (voice.ear_delay, voice.ear_k)
        };
        let mask = ITD_LEN - 1;
        let start = voice.itd_pos & mask;
        for (i, sample) in a.iter().enumerate() {
            voice.itd[(start + i) & mask] = *sample;
        }
        voice.itd_pos = (start + len) & mask;
        let outputs: [&mut [f32]; 2] = [l, r];
        for (ear, out) in outputs.into_iter().enumerate() {
            let gain_step = (target[ear] - g0[ear]) / n;
            let mut g = g0[ear];
            if d0[ear] == 0.0 && d1[ear] == 0.0 && e0[ear] >= 1.0 && e1[ear] >= 1.0 {
                // The near ear: no delay, no shadow.
                for (o, sample) in out.iter_mut().zip(a.iter()) {
                    g += gain_step;
                    *o = *sample * g;
                }
                voice.ear[ear] = a[len - 1];
                continue;
            }
            let k_step = (e1[ear] - e0[ear]) / n;
            let mut k = e0[ear];
            let mut state = voice.ear[ear];
            if d0[ear] == 0.0 && d1[ear] == 0.0 {
                // Undelayed but filtered: a source behind the listener.
                for (o, sample) in out.iter_mut().zip(a.iter()) {
                    k += k_step;
                    g += gain_step;
                    state += (*sample - state) * k + ANTI_DENORMAL;
                    *o = state * g;
                }
                voice.ear[ear] = state;
                continue;
            }
            // The far ear: a fractional delay that glides, in 16.16 fixed
            // point so the read index costs no float conversion.
            let from = (d0[ear].limit(0.0, ITD_MAX) * 65_536.0) as i64;
            let to = (d1[ear].limit(0.0, ITD_MAX) * 65_536.0) as i64;
            let delay_step = (to - from) / len as i64;
            let mut delay = from;
            let ring = &voice.itd[..ITD_LEN];
            for (i, o) in out.iter_mut().enumerate() {
                delay += delay_step;
                k += k_step;
                g += gain_step;
                let whole = ((delay >> 16).max(0) as usize).min(ITD_MAX as usize);
                let frac = (delay & 0xFFFF) as f32 * (1.0 / 65_536.0);
                let at = start + i + ITD_LEN - whole;
                let newer = ring[at & mask];
                let older = ring[(at + ITD_LEN - 1) & mask];
                state += (newer + (older - newer) * frac - state) * k + ANTI_DENORMAL;
                *o = state * g;
            }
            voice.ear[ear] = state;
        }
        voice.gains = target;
        voice.ear_delay = d1;
        voice.ear_k = e1;
    } else {
        let (pl, pr) = equal_power_pan(pan);
        let target = if mono {
            [gain * pl, gain * pr]
        } else {
            // A stereo source balances: the centre leaves both sides whole.
            let scale = std::f32::consts::SQRT_2;
            [gain * (pl * scale).min(1.0), gain * (pr * scale).min(1.0)]
        };
        let g0 = start_gains(voice, target);
        let step = [(target[0] - g0[0]) / n, (target[1] - g0[1]) / n];
        let mut g = g0;
        let right_in: &[f32] = if mono { &*a } else { &*b };
        for i in 0..len {
            g[0] += step[0];
            g[1] += step[1];
            l[i] = a[i] * g[0];
            r[i] = right_in[i] * g[1];
        }
        voice.gains = target;
    }

    mix_add(mix, voice.bus, offset, l, r, 1.0, 1.0);
    if voice.send_bus != NO_BUS && (voice.send_gain != 0.0 || voice.send_prev != 0.0) {
        let from = if fresh {
            voice.send_gain
        } else {
            voice.send_prev
        };
        mix_add(mix, voice.send_bus, offset, l, r, from, voice.send_gain);
    }
    voice.send_prev = voice.send_gain;
    if let Some(bus) = ctx.reverb_bus
        && (reverb != 0.0 || voice.reverb_prev != 0.0)
    {
        let from = if fresh { reverb } else { voice.reverb_prev };
        mix_add(mix, bus, offset, l, r, from, reverb);
    }
    voice.reverb_prev = reverb;
    voice.last = [l[len - 1], r[len - 1]];
    voice.started = true;
    voice.from_silence = false;

    if voice.seek.is_some() {
        voice.apply_seek();
        voice.src.exhausted = false;
    } else if finished {
        return Some(FinishReason::Ended);
    }
    match action {
        FadeAction::Stop => Some(FinishReason::Stopped),
        FadeAction::Pause => {
            voice.paused = true;
            None
        }
        FadeAction::None => None,
    }
}

/// Advance a voice that is not being mixed. Returns why it finished, if it did.
fn advance_virtual(
    voice: &mut Voice,
    handle: VoiceHandle,
    ctx: &Ctx<'_>,
    scratch: &mut [f32],
    events: &mut EventBuf,
) -> Option<FinishReason> {
    let block_end = ctx.clock + BLOCK as u64;
    let offset = match opening(voice, ctx) {
        Opening::Waiting => return None,
        Opening::StoppedUnheard => return Some(FinishReason::Stopped),
        Opening::From(offset) => offset.min(BLOCK - 1),
    };
    voice.begun = true;
    if let Some((frame, stop)) = voice.stop_at
        && frame < block_end
    {
        voice.stop_at = None;
        voice.begin_stop(stop);
    }
    let frames = (BLOCK - offset) as f32;
    let action = voice.advance_ramps(frames);
    if voice.seek.is_some() {
        voice.apply_seek();
    }
    // The same ratio a real voice would read at, held to the same range.
    let ratio = voice.base_ratio(ctx.bus_pitch[usize::from(voice.bus) % MAX_BUSES]);
    let advance = ratio * f64::from(frames) + voice.virtual_frac;
    let whole = advance as u64;
    voice.virtual_frac = advance - whole as f64;
    let channels = voice.channels.max(1);
    let src = &mut voice.src;
    let mut ended = false;
    match &mut src.source {
        Source::Sound(_) => {
            src.cursor = src.cursor.saturating_add(whole);
            src.next_marker = usize::MAX;
            let span = src.loop_end.saturating_sub(src.loop_start);
            if src.looping && span > 0 {
                if src.cursor >= src.loop_end {
                    src.cursor = src.loop_start + (src.cursor - src.loop_end) % span;
                }
            } else if src.cursor >= src.total {
                ended = true;
            }
        }
        Source::Stream(stream) => {
            let want = (whole as usize).saturating_mul(channels);
            let skipped = stream.reader.skip(want);
            src.cursor = src.cursor.saturating_add((skipped / channels) as u64);
            ended = skipped < want && stream.reader.ended();
            follow_stream_marks(src, handle, channels, events);
        }
        Source::Generator(generator) => {
            // A generator has no position to move: it is moved on without
            // being heard (`Generator::skip`, by default rendered and
            // thrown away), so a one-shot that never gets a real slot
            // still ends on time instead of waiting to be heard.
            if !src.exhausted && whole > 0 && !generator.skip(whole as usize, ctx.rate, scratch) {
                src.exhausted = true;
            }
            src.cursor = src.cursor.saturating_add(whole);
            ended = src.exhausted;
        }
        Source::None => ended = true,
    }
    if ended {
        return Some(FinishReason::Ended);
    }
    match action {
        FadeAction::Stop => Some(FinishReason::Stopped),
        FadeAction::Pause => {
            voice.paused = true;
            None
        }
        FadeAction::None => None,
    }
}

#[cfg(test)]
mod tests {
    //! The audio thread's own guard against commands the game half never
    //! sends: whatever arrives, the renderer stays within its tables and
    //! hands back what it does not keep.

    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::engine::{AudioEngine, PlayParams, StreamSource};

    fn pair() -> (AudioEngine, AudioRenderer) {
        let mut config = EngineConfig::new(2, 48_000);
        config.master_limiter = false;
        config.max_voices = 8;
        config.max_real_voices = 1;
        config.max_sounds = 4;
        crate::engine(config)
    }

    /// Counts its own drops, so a test can see where it was freed.
    struct Counted(Arc<AtomicUsize>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// An effect that records the parameters it is given.
    struct Recorder {
        seen: Seen,
        _drops: Counted,
    }

    impl Effect for Recorder {
        fn process(&mut self, _left: &mut [f32], _right: &mut [f32]) {}

        fn set_param(&mut self, param: u32, value: f32) {
            self.seen.lock().expect("unpoisoned").push((param, value));
        }

        fn reset(&mut self) {
            self.seen.lock().expect("unpoisoned").push((u32::MAX, 0.0));
        }
    }

    type Seen = Arc<Mutex<Vec<(u32, f32)>>>;

    struct Silence {
        _drops: Counted,
    }

    impl crate::synth::Generator for Silence {
        fn render(&mut self, out: &mut [f32], _sample_rate: f32) -> bool {
            out.fill(0.0);
            true
        }
    }

    fn recorder() -> (Box<dyn Effect>, Seen, Arc<AtomicUsize>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let drops = Arc::new(AtomicUsize::new(0));
        let effect = Box::new(Recorder {
            seen: Arc::clone(&seen),
            _drops: Counted(Arc::clone(&drops)),
        });
        (effect, seen, drops)
    }

    fn handle(index: u32) -> VoiceHandle {
        VoiceHandle {
            index,
            generation: 0,
        }
    }

    fn start(index: u32, source: Source, priority: u8) -> Command {
        Command::Play(VoiceStart {
            voice: handle(index),
            source,
            channels: 1,
            source_rate: 48_000,
            params: PlayParams::new().priority(priority),
            fade_in_frames: 0,
        })
    }

    #[test]
    fn bus_commands_for_missing_buses_or_with_values_that_are_not_numbers_change_nothing() {
        let (_audio, mut renderer) = pair();
        for command in [
            Command::CreateBus { bus: 0, parent: 5 },
            Command::CreateBus {
                bus: 200,
                parent: 0,
            },
            Command::SetBusVolume {
                bus: 200,
                volume: 0.5,
                ramp_frames: 0,
            },
            Command::SetBusVolume {
                bus: 0,
                volume: f32::NAN,
                ramp_frames: 0,
            },
            Command::SetBusDuckGain {
                bus: 0,
                gain: f32::NAN,
                ramp_frames: 0,
            },
            Command::SetBusDuckGain {
                bus: 200,
                gain: 0.5,
                ramp_frames: 0,
            },
            Command::SetBusPitch {
                bus: 0,
                pitch: f32::NAN,
                ramp_frames: 0,
            },
            Command::SetBusPitch {
                bus: 200,
                pitch: 2.0,
                ramp_frames: 0,
            },
            Command::SetBusPaused {
                bus: 200,
                paused: true,
                fade_frames: 0,
            },
            Command::SetBusMute {
                bus: 200,
                mute: true,
            },
            Command::SetBusSend {
                bus: 200,
                target: 0,
                gain: 1.0,
            },
            Command::SetBusSend {
                bus: 0,
                target: 200,
                gain: 1.0,
            },
            Command::SetBusSend {
                bus: 0,
                target: 1,
                gain: f32::NAN,
            },
            Command::SetBusDucking {
                bus: 200,
                ducking: None,
            },
            Command::RemoveEffect { bus: 200, slot: 0 },
            Command::RemoveEffect { bus: 0, slot: 200 },
            Command::SetEffectBypass {
                bus: 200,
                slot: 0,
                bypass: true,
            },
            Command::SetEffectParam {
                bus: 200,
                slot: 0,
                param: 0,
                ramp: NO_RAMP,
                value: 1.0,
                from: 0.0,
                ramp_frames: 0,
            },
        ] {
            renderer.apply(command);
        }
        let master = &renderer.buses[0];
        assert_eq!(master.parent, 0);
        assert_eq!((master.volume, master.duck, master.pitch), (1.0, 1.0, 1.0));
        assert!(!master.paused && !master.mute);
        assert!(master.sends.iter().all(|send| send.0 == NO_BUS));
        assert_eq!(renderer.buses.iter().filter(|bus| bus.exists).count(), 1);
        assert!(renderer.pending_garbage.is_empty());
    }

    #[test]
    fn a_bus_with_every_send_slot_taken_ignores_one_more_target() {
        let (_audio, mut renderer) = pair();
        let targets = MAX_SENDS as u8 + 1;
        for bus in 1..=targets + 1 {
            renderer.apply(Command::CreateBus { bus, parent: 0 });
        }
        for target in 2..=targets + 1 {
            renderer.apply(Command::SetBusSend {
                bus: 1,
                target,
                gain: 0.5,
            });
        }
        let sends: Vec<u8> = renderer.buses[1].sends.iter().map(|send| send.0).collect();
        let expected: Vec<u8> = (2..2 + MAX_SENDS as u8).collect();
        assert_eq!(sends, expected);
        // A known target still has its gain changed.
        renderer.apply(Command::SetBusSend {
            bus: 1,
            target: 2,
            gain: 0.25,
        });
        assert_eq!(renderer.buses[1].sends[0], (2, 0.25));
    }

    #[test]
    fn an_effect_for_a_bus_that_does_not_exist_is_handed_back_to_be_freed() {
        let (mut audio, mut renderer) = pair();
        let (effect, _, drops) = recorder();
        renderer.apply(Command::SetEffect {
            bus: 200,
            slot: 0,
            effect,
            ramps: vec![IDLE_RAMP; 2].into_boxed_slice(),
        });
        assert_eq!(drops.load(Ordering::Relaxed), 0, "not freed on this thread");
        audio.update();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_parameter_for_an_empty_slot_or_that_is_not_a_number_is_ignored() {
        let (_audio, mut renderer) = pair();
        let param = |slot: u8, value: f32| Command::SetEffectParam {
            bus: 0,
            slot,
            param: 3,
            ramp: NO_RAMP,
            value,
            from: 0.0,
            ramp_frames: 0,
        };
        // Nothing in slot 1 to give it to.
        renderer.apply(param(1, 0.5));
        let (effect, seen, _) = recorder();
        renderer.apply(Command::SetEffect {
            bus: 0,
            slot: 0,
            effect,
            ramps: vec![IDLE_RAMP; 2].into_boxed_slice(),
        });
        renderer.apply(param(0, f32::NAN));
        renderer.apply(param(0, 0.5));
        assert_eq!(*seen.lock().expect("unpoisoned"), [(3, 0.5)]);
        // In over its first block; then bypassed, it fades out over the
        // next and is cleared.
        let _ = renderer.render_to_vec(BLOCK);
        renderer.apply(Command::SetEffectBypass {
            bus: 0,
            slot: 0,
            bypass: true,
        });
        let _ = renderer.render_to_vec(BLOCK);
        assert_eq!(
            *seen.lock().expect("unpoisoned"),
            [(3, 0.5), (u32::MAX, 0.0)]
        );
    }

    #[test]
    fn a_sound_loaded_over_another_or_into_no_slot_is_handed_back() {
        let (mut audio, mut renderer) = pair();
        let first = Arc::new(SoundData::new(1, 48_000, vec![0.5; 16]));
        let second = Arc::new(SoundData::new(1, 48_000, vec![0.25; 16]));
        let stray = Arc::new(SoundData::new(1, 48_000, vec![0.125; 16]));
        renderer.apply(Command::LoadSound {
            index: 0,
            data: Arc::clone(&first),
        });
        renderer.apply(Command::LoadSound {
            index: 0,
            data: Arc::clone(&second),
        });
        renderer.apply(Command::LoadSound {
            index: 1_000,
            data: Arc::clone(&stray),
        });
        // Unloading an empty slot has nothing to hand back.
        renderer.apply(Command::UnloadSound { index: 3 });
        audio.update();
        assert_eq!(Arc::strong_count(&first), 1);
        assert_eq!(Arc::strong_count(&stray), 1);
        assert_eq!(Arc::strong_count(&second), 2, "the replacement is kept");
    }

    #[test]
    fn a_voice_for_a_slot_this_engine_lacks_is_not_started_and_its_source_is_freed() {
        let (mut audio, mut renderer) = pair();
        let drops = Arc::new(AtomicUsize::new(0));
        let mut generator = Box::new(Silence {
            _drops: Counted(Arc::clone(&drops)),
        });
        let mut probe = [1.0_f32; 4];
        assert!(crate::synth::Generator::render(
            &mut *generator,
            &mut probe,
            48_000.0
        ));
        assert_eq!(probe, [0.0; 4]);
        renderer.apply(start(1_000, Source::Generator(generator), 0));
        let (_writer, reader) = crate::spsc::sample_ring(16);
        let (_marks_tx, marks) = crate::spsc::queue(4);
        renderer.apply(start(
            1_001,
            Source::Stream(StreamSource { reader, marks }),
            0,
        ));
        renderer.apply(start(1_002, Source::Sound(0), 0));
        renderer.apply(start(1_003, Source::None, 0));
        assert!(renderer.voices.iter().all(|voice| !voice.active));
        audio.update();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_voice_whose_sound_is_missing_ends_at_once_as_stopped() {
        let (_audio, mut renderer) = pair();
        renderer.apply(start(2, Source::Sound(3), 0));
        let voice = &renderer.voices[2];
        assert!(!voice.active);
        assert!(matches!(
            voice.finish,
            Some((handle, FinishReason::Stopped)) if handle.index == 2
        ));
    }

    #[test]
    fn a_voice_with_no_source_heard_or_unheard_is_silent_and_ends() {
        let (_audio, mut renderer) = pair();
        // Voice 0 takes the one real slot; voice 1 runs unheard.
        renderer.apply(start(0, Source::None, 200));
        renderer.apply(start(1, Source::None, 0));
        let out = renderer.render_to_vec(BLOCK);
        assert!(out.iter().all(|sample| *sample == 0.0));
        for index in [0, 1] {
            assert!(!renderer.voices[index].active, "voice {index}");
        }
    }

    #[test]
    fn stopping_or_ending_a_slot_that_is_out_of_range_or_free_does_nothing() {
        let (_audio, mut renderer) = pair();
        let stop = PendingStop {
            fade_frames: 0,
            curve: None,
        };
        renderer.stop_voice(1_000, stop);
        renderer.stop_voice(0, stop);
        renderer.end_voice(1_000, FinishReason::Stopped, true);
        renderer.end_voice(0, FinishReason::Stopped, true);
        assert!(renderer.voices.iter().all(|voice| voice.finish.is_none()));
    }

    #[test]
    fn the_event_buffer_keeps_the_first_sixteen_of_a_block() {
        let mut events = EventBuf {
            items: [None; 16],
            len: 0,
        };
        for index in 0..17 {
            events.push(AudioEvent::Looped {
                voice: handle(index),
            });
        }
        assert_eq!(events.len, 16);
        assert!(matches!(
            events.items[15],
            Some(AudioEvent::Looped { voice }) if voice.index == 15
        ));
    }

    #[test]
    fn cancelling_glides_for_a_slot_out_of_range_leaves_the_others_gliding() {
        let mut bus = Bus::new(true);
        bus.ramps[0] = vec![ParamRamp {
            active: true,
            ..IDLE_RAMP
        }]
        .into_boxed_slice();
        bus.gliding[0] = 1;
        bus.cancel_ramps(200);
        assert!(bus.ramps[0][0].active);
        assert_eq!(bus.gliding[0], 1);
        bus.cancel_ramps(0);
        assert!(!bus.ramps[0][0].active);
        assert_eq!(bus.gliding[0], 0);
    }

    #[test]
    fn a_glide_count_left_on_an_empty_slot_is_cleared_and_a_removal_there_completes() {
        let (_audio, mut renderer) = pair();
        renderer.buses[0].gliding[2] = 1;
        renderer.apply(Command::RemoveEffect { bus: 0, slot: 3 });
        assert!(renderer.buses[0].remove[3]);
        let _ = renderer.render_to_vec(BLOCK);
        assert_eq!(renderer.buses[0].gliding[2], 0);
        assert!(!renderer.buses[0].remove[3]);
        assert!(renderer.pending_garbage.is_empty());
    }
}
