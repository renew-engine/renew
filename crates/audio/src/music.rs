//! A music player on top of the engine: tracks with tempo, intro and
//! loop sections, layered stems, playlists with cross-fades,
//! beat-quantised transitions and stingers.
//!
//! Everything here runs on the game thread and uses only the engine's
//! public calls. What makes the timing exact is a clock: every track is
//! started on a frame of the player's **bus clock**
//! ([`AudioEngine::bus_clock`]), so the player knows the frame on which
//! each track's first sample sounds and can place the next bar line, the
//! end of a loop, or a stinger on an exact frame — and all the stems of a
//! track start on the same one. The bus clock, not the engine's, because
//! it measures what the music has actually played: it stands still while
//! the bus is paused and follows the bus's pitch, so a pause menu or a
//! slow-motion effect moves the schedule with the music instead of
//! leaving it behind.
//!
//! Frame numbers in a track's metadata (tempo offset, loop region,
//! length) are frames of the source as the engine plays it: for a loaded
//! sound, the sound as loaded (see `AudioEngine::sound`); for a stream,
//! the decoder's own frames. The beat grid is the grid of the source: a
//! loop that is not a whole number of beats long restarts the grid where
//! the loop restarts, as the audio does.

use std::sync::Arc;

use crate::engine::{
    AudioEngine, BusId, FadeCurve, MIN_FADE_FRAMES, PlayParams, SoundHandle, StartTime, VoiceHandle,
};
use crate::num::{Limit, finite_or};
use crate::stream::Decoder;

/// Where the beats of a track are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tempo {
    /// Beats per minute (held to 1..1000; a NaN is 120).
    pub bpm: f32,
    /// Beats in a bar (at least 1).
    pub beats_per_bar: u32,
    /// The source frame of the first downbeat.
    pub offset_frames: u64,
}

/// Makes a fresh decoder each time a streamed stem is started.
pub type DecoderFactory = Arc<dyn Fn() -> Option<Box<dyn Decoder>> + Send + Sync>;

/// What one stem of a track plays.
#[derive(Clone)]
pub enum MusicSource {
    /// A sound held in memory.
    Sound(SoundHandle),
    /// A stream, opened anew for every play.
    Stream(DecoderFactory),
}

/// One layer of a track.
#[derive(Clone)]
pub struct MusicStem {
    /// What the stem plays.
    pub source: MusicSource,
    /// The stem's starting volume.
    pub volume: f32,
}

/// A piece of music: one or more stems that play locked together.
#[derive(Clone)]
pub struct MusicTrack {
    /// The layers; all start on the same frame.
    pub stems: Vec<MusicStem>,
    /// The frame rate the metadata below is measured in.
    pub sample_rate: u32,
    /// Total length in frames, when known (needed to chain a playlist
    /// gaplessly or to transition at the end of a track).
    pub length_frames: Option<u64>,
    /// Beat grid, for quantised transitions.
    pub tempo: Option<Tempo>,
    /// Whether the track loops.
    pub looping: bool,
    /// The loop region, end exclusive; what precedes it is an intro
    /// played once. `None` loops the whole track.
    pub loop_region: Option<(u64, u64)>,
    /// Overall volume.
    pub volume: f32,
}

impl MusicTrack {
    /// A one-stem track over a loaded sound, taking its rate, length and
    /// loop points from the sound as loaded. `None` for an unknown handle.
    #[must_use]
    pub fn from_sound(audio: &AudioEngine, sound: SoundHandle) -> Option<Self> {
        let data = audio.sound(sound)?;
        Some(Self {
            stems: vec![MusicStem {
                source: MusicSource::Sound(sound),
                volume: 1.0,
            }],
            sample_rate: data.sample_rate,
            length_frames: Some(data.frames()),
            tempo: None,
            looping: false,
            loop_region: data.loop_region,
            volume: 1.0,
        })
    }

    /// A one-stem track over a stream. `sample_rate` and `length_frames`
    /// are the decoder's.
    #[must_use]
    pub fn from_stream(
        factory: DecoderFactory,
        sample_rate: u32,
        length_frames: Option<u64>,
    ) -> Self {
        Self {
            stems: vec![MusicStem {
                source: MusicSource::Stream(factory),
                volume: 1.0,
            }],
            sample_rate,
            length_frames,
            tempo: None,
            looping: false,
            loop_region: None,
            volume: 1.0,
        }
    }

    /// Add another stem that plays locked to the first.
    #[must_use]
    pub fn with_stem(mut self, source: MusicSource, volume: f32) -> Self {
        self.stems.push(MusicStem { source, volume });
        self
    }

    /// Set the beat grid.
    #[must_use]
    pub fn with_tempo(mut self, bpm: f32, beats_per_bar: u32, offset_frames: u64) -> Self {
        self.tempo = Some(Tempo {
            bpm,
            beats_per_bar,
            offset_frames,
        });
        self
    }

    /// Loop the whole track.
    #[must_use]
    pub fn looping(mut self, looping: bool) -> Self {
        self.looping = looping;
        self
    }

    /// Play `0..start` once as an intro, then loop `start..end`.
    #[must_use]
    pub fn with_intro_loop(mut self, start: u64, end: u64) -> Self {
        self.looping = true;
        self.loop_region = Some((start, end));
        self
    }

    /// Set the overall volume.
    #[must_use]
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    /// The loop as `(start, length)` in source frames, when the track
    /// loops over a region that exists.
    fn loop_span(&self) -> Option<(f64, f64)> {
        if !self.looping {
            return None;
        }
        let (start, end) = match (self.loop_region, self.length_frames) {
            (Some((start, end)), _) if end > start => (start, end),
            (_, Some(length)) if length > 0 => (0, length),
            _ => return None,
        };
        Some((start as f64, (end - start) as f64))
    }

    /// Where in the source the track is after `elapsed` source frames of
    /// playing: the intro once, then round the loop.
    fn position_after(&self, elapsed: f64) -> f64 {
        let elapsed = if elapsed.is_finite() {
            elapsed.max(0.0)
        } else {
            0.0
        };
        match self.loop_span() {
            Some((start, length)) if elapsed >= start + length => {
                start + (elapsed - start) % length
            }
            _ => elapsed,
        }
    }

    /// Source frames from position `from` until the next point of a grid
    /// of `period` frames anchored at `offset` — following the loop, on
    /// whose restart the grid restarts too.
    fn frames_to_grid(&self, from: f64, offset: f64, period: f64) -> f64 {
        let next_at_or_after =
            |point: f64| offset + ((point - offset) / period).ceil().max(0.0) * period;
        let ahead = next_at_or_after(from);
        match self.loop_span() {
            Some((start, length)) if ahead >= start + length => {
                // The loop ends before the next grid point: go round and
                // take the first one inside it (or the wrap itself, when
                // the loop holds none).
                let end = start + length;
                let inside = next_at_or_after(start);
                if inside < end {
                    (end - from) + (inside - start)
                } else {
                    end - from
                }
            }
            _ => ahead - from,
        }
    }
}

/// A track registered with a [`MusicPlayer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrackId(usize);

/// The musical moment a transition waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MusicSync {
    /// As soon as possible.
    Immediate,
    /// The next beat of the playing track.
    NextBeat,
    /// The next bar line of the playing track.
    NextBar,
    /// The end of the playing track, or of its current pass of the loop.
    TrackEnd,
}

/// How one track hands over to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    /// When the hand-over happens.
    pub sync: MusicSync,
    /// Fade-out of the outgoing track in seconds, starting at the sync
    /// point. Zero is a cut: the outgoing track is silent by the sync point.
    pub fade_out: f32,
    /// Fade-in of the incoming track in seconds, starting at the sync point.
    pub fade_in: f32,
}

impl Transition {
    /// Cut over at once.
    pub const CUT: Self = Self {
        sync: MusicSync::Immediate,
        fade_out: 0.0,
        fade_in: 0.0,
    };

    /// Cross-fade over `seconds`, starting at once.
    #[must_use]
    pub fn crossfade(seconds: f32) -> Self {
        Self {
            sync: MusicSync::Immediate,
            fade_out: seconds,
            fade_in: seconds,
        }
    }

    /// Switch on the next bar line: the new track enters on the beat and
    /// the old one tails off over `fade_out` seconds.
    #[must_use]
    pub fn on_bar(fade_out: f32) -> Self {
        Self {
            sync: MusicSync::NextBar,
            fade_out,
            fade_in: 0.0,
        }
    }
}

struct Playing {
    track: TrackId,
    voices: Vec<VoiceHandle>,
    /// The frame of the player's bus clock on which the track's frame 0
    /// sounds.
    start: u64,
}

/// Plays tracks one after another or over each other, in time.
pub struct MusicPlayer {
    bus: BusId,
    tracks: Vec<MusicTrack>,
    current: Option<Playing>,
    playlist: Vec<TrackId>,
    playlist_index: usize,
    playlist_looping: bool,
    playlist_crossfade: f32,
    playlist_active: bool,
    paused: bool,
    /// How far ahead of the clock a start is scheduled, in seconds, so
    /// the command arrives before its frame does.
    lead: f32,
}

impl MusicPlayer {
    /// A player whose voices mix into `bus` and keep time by that bus's
    /// clock. Give the music a bus of its own: [`pause`](Self::pause)
    /// pauses the bus.
    #[must_use]
    pub fn new(bus: BusId) -> Self {
        Self {
            bus,
            tracks: Vec::new(),
            current: None,
            playlist: Vec::new(),
            playlist_index: 0,
            playlist_looping: false,
            playlist_crossfade: 0.0,
            playlist_active: false,
            paused: false,
            lead: 0.05,
        }
    }

    /// The bus the player mixes into, whose clock every frame number
    /// this type reports is measured on.
    #[must_use]
    pub fn bus(&self) -> BusId {
        self.bus
    }

    /// Set how far ahead of the clock starts are scheduled (default
    /// 50 ms, held to 0..5 s). It must exceed the device's buffer length.
    pub fn set_schedule_lead(&mut self, seconds: f32) {
        self.lead = finite_or(seconds, 0.05).limit(0.0, 5.0);
    }

    /// Register a track.
    pub fn add_track(&mut self, track: MusicTrack) -> TrackId {
        self.tracks.push(track);
        TrackId(self.tracks.len() - 1)
    }

    /// The registered track behind an id.
    #[must_use]
    pub fn track(&self, track: TrackId) -> Option<&MusicTrack> {
        self.tracks.get(track.0)
    }

    /// The track playing now (or scheduled to).
    #[must_use]
    pub fn current(&self) -> Option<TrackId> {
        self.current.as_ref().map(|playing| playing.track)
    }

    /// The frame of the player's bus clock
    /// ([`AudioEngine::bus_clock`] of [`bus`](Self::bus)) on which the
    /// current track's first frame sounds — the anchor for syncing
    /// anything else to the music.
    #[must_use]
    pub fn track_start_frame(&self) -> Option<u64> {
        self.current.as_ref().map(|playing| playing.start)
    }

    /// Pause the music: the player's bus fades out over `fade` seconds
    /// and holds. The bus clock stops with it, so everything scheduled —
    /// the next track of a playlist, a transition waiting for its bar —
    /// waits too and resumes in place.
    pub fn pause(&mut self, audio: &mut AudioEngine, fade: f32) {
        self.paused = true;
        audio.set_bus_paused(self.bus, true, fade);
    }

    /// Resume after [`pause`](Self::pause), fading in over `fade` seconds.
    pub fn resume(&mut self, audio: &mut AudioEngine, fade: f32) {
        self.paused = false;
        audio.set_bus_paused(self.bus, false, fade);
    }

    /// Whether [`pause`](Self::pause) is in effect.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Bus-clock frames per source frame for a track.
    fn scale(audio: &AudioEngine, track: &MusicTrack) -> f64 {
        f64::from(audio.config().sample_rate) / f64::from(track.sample_rate.max(1))
    }

    /// Source frames in one beat of a track's tempo.
    fn beat_frames(track: &MusicTrack, tempo: Tempo) -> f64 {
        let bpm = f64::from(finite_or(tempo.bpm, 120.0).limit(1.0, 1000.0));
        60.0 / bpm * f64::from(track.sample_rate.max(1))
    }

    /// Where the playing track is in its source, in frames, at bus-clock
    /// frame `at`.
    fn source_position(audio: &AudioEngine, track: &MusicTrack, playing: &Playing, at: f64) -> f64 {
        track.position_after((at - playing.start as f64) / Self::scale(audio, track))
    }

    /// Beats since the current track's first downbeat (negative before
    /// it), for driving visuals in time. It follows the music through
    /// pauses, pitch changes and loops.
    #[must_use]
    pub fn beat_position(&self, audio: &AudioEngine) -> Option<f64> {
        let playing = self.current.as_ref()?;
        let track = self.tracks.get(playing.track.0)?;
        let tempo = track.tempo?;
        let now = audio.bus_clock(self.bus) as f64;
        let scale = Self::scale(audio, track);
        let elapsed = (now - playing.start as f64) / scale;
        let position = if elapsed < 0.0 {
            elapsed
        } else {
            track.position_after(elapsed)
        };
        Some((position - tempo.offset_frames as f64) / Self::beat_frames(track, tempo))
    }

    /// The frame of the player's bus clock of the next `sync` point that
    /// can still be scheduled. Without a playing track, or without the
    /// metadata the sync needs, this is simply the earliest schedulable
    /// frame.
    #[must_use]
    pub fn next_sync_frame(&self, audio: &AudioEngine, sync: MusicSync) -> u64 {
        let rate = f64::from(audio.config().sample_rate);
        let earliest = audio.bus_clock(self.bus) as f64 + f64::from(self.lead) * rate;
        let fallback = earliest.ceil() as u64;
        let Some(playing) = &self.current else {
            return fallback;
        };
        let Some(track) = self.tracks.get(playing.track.0) else {
            return fallback;
        };
        let scale = Self::scale(audio, track);
        // A track that has not started yet is measured from its start.
        let from_clock = earliest.max(playing.start as f64);
        let position = Self::source_position(audio, track, playing, from_clock);
        let ahead = match sync {
            MusicSync::Immediate => return fallback,
            MusicSync::NextBeat | MusicSync::NextBar => {
                let Some(tempo) = track.tempo else {
                    return fallback;
                };
                let beats = if sync == MusicSync::NextBar {
                    f64::from(tempo.beats_per_bar.max(1))
                } else {
                    1.0
                };
                let period = Self::beat_frames(track, tempo) * beats;
                track.frames_to_grid(position, tempo.offset_frames as f64, period)
            }
            MusicSync::TrackEnd => match (track.loop_span(), track.length_frames) {
                (Some((start, length)), _) => {
                    let end = start + length;
                    if position < end { end - position } else { 0.0 }
                }
                (None, Some(length)) => (length as f64 - position).max(0.0),
                (None, None) => return fallback,
            },
        };
        let at = from_clock + ahead * scale;
        if at.is_finite() {
            (at.round() as u64).max(fallback)
        } else {
            fallback
        }
    }

    /// Start `track`, handing over from whatever is playing as the
    /// transition says. Returns whether every stem could be started.
    pub fn play(
        &mut self,
        audio: &mut AudioEngine,
        track: TrackId,
        transition: Transition,
    ) -> bool {
        self.playlist_active = false;
        let at = self.next_sync_frame(audio, transition.sync);
        self.play_at(audio, track, at, transition.fade_out, transition.fade_in)
    }

    /// The bus-clock frame on which a playing track ends by itself, when
    /// it does and that is known.
    fn natural_end(&self, audio: &AudioEngine, playing: &Playing) -> Option<f64> {
        let track = self.tracks.get(playing.track.0)?;
        if track.looping {
            return None;
        }
        let length = track.length_frames?;
        Some(playing.start as f64 + length as f64 * Self::scale(audio, track))
    }

    fn play_at(
        &mut self,
        audio: &mut AudioEngine,
        id: TrackId,
        at: u64,
        fade_out: f32,
        fade_in: f32,
    ) -> bool {
        if self.tracks.get(id.0).is_none() {
            return false;
        }
        if let Some(old) = self.current.take() {
            let ends_itself = self
                .natural_end(audio, &old)
                .is_some_and(|end| end <= at as f64 + 1.0);
            // A track that has already run out by the hand-over needs no
            // stop at all: fading its last frames would notch material
            // that is continuous across the join. Otherwise a cut ends
            // just before the sync point, so the outgoing track's next
            // downbeat is never heard under the incoming one; a real
            // fade starts at the sync point and tails off.
            if !ends_itself {
                let fade_frames =
                    finite_or(fade_out, 0.0).max(0.0) * audio.config().sample_rate as f32;
                let stop = if fade_frames < MIN_FADE_FRAMES as f32 {
                    at.saturating_sub(u64::from(MIN_FADE_FRAMES))
                } else {
                    at
                };
                for voice in old.voices {
                    audio.stop_at_on_bus(voice, self.bus, stop, fade_out);
                }
            }
        }
        let Some(track) = self.tracks.get(id.0) else {
            return false;
        };
        let mut params = PlayParams::new()
            .bus(self.bus)
            .priority(255)
            .start(StartTime::OnBus(self.bus, at))
            .fade_in(fade_in)
            .fade_curve(FadeCurve::EqualPower)
            .looping(track.looping);
        params.loop_region = if track.looping {
            track.loop_region
        } else {
            None
        };
        let mut voices = Vec::with_capacity(track.stems.len());
        let mut complete = true;
        for stem in &track.stems {
            let params = params.volume(track.volume * stem.volume);
            let voice = match &stem.source {
                MusicSource::Sound(sound) => audio.play(*sound, &params),
                MusicSource::Stream(factory) => {
                    factory().and_then(|decoder| audio.play_stream(decoder, &params))
                }
            };
            match voice {
                Some(voice) => voices.push(voice),
                None => complete = false,
            }
        }
        self.current = Some(Playing {
            track: id,
            voices,
            start: at,
        });
        complete
    }

    /// Stop the music, fading out over `fade` seconds.
    pub fn stop(&mut self, audio: &mut AudioEngine, fade: f32) {
        self.playlist_active = false;
        if let Some(old) = self.current.take() {
            for voice in old.voices {
                audio.stop(voice, fade);
            }
        }
    }

    /// Set the volume of one stem of the playing track, reaching it over
    /// `fade` seconds — bring a layer in or out without restarting.
    pub fn set_stem_volume(
        &mut self,
        audio: &mut AudioEngine,
        stem: usize,
        volume: f32,
        fade: f32,
    ) {
        if let Some(playing) = &self.current
            && let Some(voice) = playing.voices.get(stem)
            && let Some(track) = self.tracks.get(playing.track.0)
        {
            audio.set_volume(*voice, track.volume * volume, fade);
        }
    }

    /// Play `tracks` in order, each cross-fading into the next over
    /// `crossfade` seconds; with `looping` the list repeats. Tracks need
    /// a known length and must not loop themselves. With no cross-fade
    /// the hand-over is gapless: each track starts on the frame after
    /// the last frame of the one before. Each hand-over's cross-fade is
    /// held to half the shorter of the two tracks it joins.
    pub fn play_playlist(
        &mut self,
        audio: &mut AudioEngine,
        tracks: &[TrackId],
        looping: bool,
        crossfade: f32,
    ) {
        self.playlist = tracks.to_vec();
        self.playlist_index = 0;
        self.playlist_looping = looping;
        self.playlist_crossfade = finite_or(crossfade, 0.0).limit(0.0, 600.0);
        if let Some(first) = self.playlist.first().copied() {
            let at = self.next_sync_frame(audio, MusicSync::Immediate);
            self.play_at(audio, first, at, crossfade, 0.0);
            self.playlist_active = true;
        }
    }

    /// Play a one-shot over the music, entering on the next `sync` point
    /// of the playing track. `params` supplies everything but the start
    /// time (and the bus, when left at the master).
    pub fn stinger(
        &mut self,
        audio: &mut AudioEngine,
        sound: SoundHandle,
        sync: MusicSync,
        params: &PlayParams,
    ) -> Option<VoiceHandle> {
        let at = self.next_sync_frame(audio, sync);
        // Timed by the music's clock whichever bus it plays on.
        let mut params = params.start(StartTime::OnBus(self.bus, at));
        if params.bus == BusId::MASTER {
            params.bus = self.bus;
        }
        audio.play(sound, &params)
    }

    /// Advance the playlist. Call once per game frame, after
    /// `AudioEngine::update`.
    pub fn update(&mut self, audio: &mut AudioEngine) {
        if !self.playlist_active || self.playlist.is_empty() {
            return;
        }
        let Some(playing) = &self.current else {
            return;
        };
        let rate = f64::from(audio.config().sample_rate);
        let now = audio.bus_clock(self.bus) as f64;
        let candidate = if self.playlist_index + 1 < self.playlist.len() {
            Some(self.playlist_index + 1)
        } else if self.playlist_looping {
            Some(0)
        } else {
            None
        };
        // A cross-fade is held to half the shorter of the two tracks it
        // joins: the next track must start after this one has, and must
        // not be over before it has faded in. (Longer, every update would
        // find a hand-over already due and change track again.)
        let length_of = |id: TrackId| {
            self.tracks.get(id.0).and_then(|track| {
                track
                    .length_frames
                    .map(|length| length as f64 * Self::scale(audio, track))
            })
        };
        let next_track = candidate.and_then(|index| self.playlist.get(index).copied());
        let mut crossfade = f64::from(self.playlist_crossfade) * rate;
        for length in [length_of(playing.track), next_track.and_then(length_of)]
            .into_iter()
            .flatten()
        {
            crossfade = crossfade.min(length * 0.5);
        }
        let hand_over = if let Some(end) = self.natural_end(audio, playing) {
            // Start the next track a cross-fade before this one ends.
            (end - crossfade).max(playing.start as f64)
        } else {
            // Unknown length: wait for the voices to finish.
            if playing.voices.iter().any(|voice| audio.is_active(*voice)) {
                return;
            }
            now
        };
        // Schedule once the hand-over is within a quarter second.
        if hand_over - now > 0.25 * rate + f64::from(self.lead) * rate {
            return;
        }
        let (Some(next), Some(id)) = (candidate, next_track) else {
            self.playlist_active = false;
            return;
        };
        self.playlist_index = next;
        let at = (hand_over.round() as u64).max(self.next_sync_frame(audio, MusicSync::Immediate));
        let fade = (crossfade / rate) as f32;
        self.play_at(audio, id, at, fade, fade);
        self.playlist_active = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(length: u64, looping: bool, region: Option<(u64, u64)>) -> MusicTrack {
        MusicTrack {
            stems: Vec::new(),
            sample_rate: 48_000,
            length_frames: Some(length),
            tempo: None,
            looping,
            loop_region: region,
            volume: 1.0,
        }
    }

    #[test]
    fn positions_and_the_grid_follow_the_loop() {
        // An intro of 1000 frames, then a loop of 2500: not a whole
        // number of 1000-frame beats.
        let looped = track(3500, true, Some((1000, 3500)));
        assert_eq!(looped.position_after(500.0), 500.0);
        assert_eq!(looped.position_after(3400.0), 3400.0);
        assert_eq!(looped.position_after(3500.0), 1000.0);
        assert_eq!(looped.position_after(6200.0), 1200.0);
        // From 2800 the next beat (3000) is inside the loop...
        assert_eq!(looped.frames_to_grid(2800.0, 0.0, 1000.0), 200.0);
        // ...from 3100 it is not: go round to the wrap, and the first
        // beat inside the loop is its own start.
        assert_eq!(looped.frames_to_grid(3100.0, 0.0, 1000.0), 400.0);
        // A track that does not loop just counts on.
        let straight = track(3500, false, None);
        assert_eq!(straight.position_after(6200.0), 6200.0);
        assert_eq!(straight.frames_to_grid(3100.0, 0.0, 1000.0), 900.0);
    }

    #[test]
    fn hostile_metadata_is_answered_not_trusted() {
        for bad in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
            for region in [None, Some((10, 10)), Some((500, 20)), Some((0, u64::MAX))] {
                let hostile = track(0, true, region);
                assert!(hostile.position_after(bad).is_finite());
                let _ = hostile.frames_to_grid(bad, bad, 1000.0);
            }
        }
    }
}
