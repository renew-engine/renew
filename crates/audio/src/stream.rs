//! Streaming: the decoder seam long sounds are played through.
//!
//! A stream is never held decoded. The engine pulls frames from a
//! [`Decoder`] a little ahead of playback — on the game thread, from
//! `AudioEngine::update` — into a lock-free ring the audio thread reads,
//! so a decoder may allocate or take its time without the mixer ever
//! waiting on it.
//!
//! The trait is the whole coupling. A codec crate does not need to know
//! this one exists: whoever owns both wraps the codec's reader in a type
//! that implements [`Decoder`], or hands two closures to [`FnDecoder`].

use std::sync::Arc;

use crate::sound::SoundData;

/// A source of decoded frames that can be read forward and repositioned.
pub trait Decoder: Send {
    /// Samples per frame.
    fn channels(&self) -> u16;
    /// Frames per second.
    fn sample_rate(&self) -> u32;
    /// Total frames, when the container says.
    fn total_frames(&self) -> Option<u64>;
    /// Decode into `out` (interleaved, a whole number of frames) and
    /// return the frames written. Zero means the end of the stream.
    fn read(&mut self, out: &mut [f32]) -> usize;
    /// Move so that the next [`read`](Self::read) starts at `frame`;
    /// returns whether the stream could be repositioned.
    fn seek(&mut self, frame: u64) -> bool;
}

/// A [`Decoder`] made of two closures: the adaptor for a codec that
/// lives in a crate this one does not know.
pub struct FnDecoder<R, S> {
    channels: u16,
    sample_rate: u32,
    total_frames: Option<u64>,
    read: R,
    seek: S,
}

impl<R, S> FnDecoder<R, S>
where
    R: FnMut(&mut [f32]) -> usize + Send,
    S: FnMut(u64) -> bool + Send,
{
    /// Wrap `read` (fill interleaved frames, return frames written, zero
    /// at the end) and `seek` (reposition to a frame) as a decoder.
    pub fn new(
        channels: u16,
        sample_rate: u32,
        total_frames: Option<u64>,
        read: R,
        seek: S,
    ) -> Self {
        Self {
            channels,
            sample_rate,
            total_frames,
            read,
            seek,
        }
    }
}

impl<R, S> Decoder for FnDecoder<R, S>
where
    R: FnMut(&mut [f32]) -> usize + Send,
    S: FnMut(u64) -> bool + Send,
{
    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_frames(&self) -> Option<u64> {
        self.total_frames
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        (self.read)(out)
    }

    fn seek(&mut self, frame: u64) -> bool {
        (self.seek)(frame)
    }
}

/// A [`Decoder`] over a sound already in memory — for playing one asset
/// through the streaming path, and for tests.
pub struct MemoryDecoder {
    sound: Arc<SoundData>,
    frame: u64,
}

impl MemoryDecoder {
    /// A decoder reading `sound` from its first frame.
    #[must_use]
    pub fn new(sound: Arc<SoundData>) -> Self {
        Self { sound, frame: 0 }
    }
}

impl Decoder for MemoryDecoder {
    fn channels(&self) -> u16 {
        self.sound.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sound.sample_rate
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.sound.frames())
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let channels = usize::from(self.sound.channels.max(1));
        let total = self.sound.frames();
        let want = (out.len() / channels) as u64;
        let take = want.min(total.saturating_sub(self.frame)) as usize;
        let start = self.frame as usize * channels;
        out[..take * channels].copy_from_slice(&self.sound.samples[start..start + take * channels]);
        self.frame += take as u64;
        take
    }

    fn seek(&mut self, frame: u64) -> bool {
        self.frame = frame.min(self.sound.frames());
        true
    }
}
