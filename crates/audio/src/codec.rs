//! Compressed formats: Ogg Vorbis and MP3, decoded whole into a
//! [`SoundData`] or streamed through a [`Decoder`], beside WAV.
//!
//! The codecs live in `renew-vorbis` and `renew-mp3`; this module only
//! adapts them. Both treat their input as hostile and never panic, and
//! their stream readers allocate nothing once open, so a stream decoder
//! here is pumped like any other on the game thread.
//!
//! Vorbis files of more than two channels arrive in the Vorbis channel
//! order; decoded sounds are reordered to the WAV order every other
//! loader uses (front left, front right, centre, LFE, back left, back
//! right, side left, side right). The engine plays mono or stereo, so
//! the stream decoder and the engine's loaders fold those layouts to
//! stereo knowing exactly where each channel sits: centre and LFE to
//! both sides at -3 dB, side and back channels to their own side at
//! -3 dB, a back centre to both at -3 dB.

use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

use renew_mp3::{Mp3Error, Mp3Reader};
use renew_vorbis::{Comments, VorbisError, VorbisReader};

use crate::engine::{AudioEngine, AudioError, SoundHandle};
use crate::sound::{SoundData, stereo_fold};
use crate::stream::Decoder;
use crate::wave::{self, WavDecoder, WaveError};

/// The WAV format tag of MPEG Layer III data.
const TAG_MPEG_LAYER_3: u16 = 0x55;

/// The file formats this crate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    /// RIFF WAVE, in any flavour [`wave::decode`] reads (and MP3 data
    /// inside RIFF WAVE, format tag 0x55).
    Wav,
    /// Ogg carrying Vorbis.
    OggVorbis,
    /// MPEG-1, MPEG-2 or MPEG-2.5 Layer III, with or without ID3 tags.
    Mp3,
}

/// Recognise a file's format from its first bytes. `None` means no known
/// signature opens the file; the loaders then still look for MP3 frames
/// further in, since some MP3 files start with padding. `Some` is a
/// guess from the signature, and the decoder still checks everything.
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<AudioFormat> {
    match bytes {
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'A',
            b'V',
            b'E',
            ..,
        ] => Some(AudioFormat::Wav),
        [b'O', b'g', b'g', b'S', ..] => Some(AudioFormat::OggVorbis),
        [b'I', b'D', b'3', ..] => Some(AudioFormat::Mp3),
        // An MPEG audio frame sync: eleven set bits, a version other than
        // the reserved one and layer III.
        [0xff, second, ..]
            if second & 0xe0 == 0xe0 && second & 0x18 != 0x08 && second & 0x06 == 0x02 =>
        {
            Some(AudioFormat::Mp3)
        }
        _ => None,
    }
}

/// For more than two channels, the Vorbis channel at each position of
/// the WAV order (Vorbis I specification, section 4.3.9). Orders beyond
/// eight channels are left as they are.
fn wav_order(channels: usize) -> Option<&'static [usize]> {
    match channels {
        3 => Some(&[0, 2, 1]),
        5 => Some(&[0, 2, 1, 3, 4]),
        6 => Some(&[0, 2, 1, 5, 3, 4]),
        7 => Some(&[0, 2, 1, 6, 5, 3, 4]),
        8 => Some(&[0, 2, 1, 7, 5, 6, 3, 4]),
        _ => None,
    }
}

/// Reorder interleaved Vorbis frames into the WAV order, in place.
fn reorder_to_wav(samples: &mut [f32], channels: usize) {
    let Some(order) = wav_order(channels) else {
        return;
    };
    let mut frame = [0.0_f32; 8];
    for chunk in samples.chunks_exact_mut(channels) {
        frame[..channels].copy_from_slice(chunk);
        for (slot, &from) in chunk.iter_mut().zip(order) {
            *slot = frame[from];
        }
    }
}

/// One frame of a Vorbis layout, already in the WAV order, folded to
/// stereo. Every layout the Vorbis specification defines is folded by
/// where its channels sit; more than eight channels (whose layout the
/// specification leaves open) fold by the rule of
/// [`SoundData::to_stereo`].
pub(crate) fn layout_fold(frame: &[f32]) -> (f32, f32) {
    const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match *frame {
        // FL FR FC
        [fl, fr, c] => (fl + K * c, fr + K * c),
        // FL FR BL BR
        [fl, fr, bl, br] => (fl + K * bl, fr + K * br),
        // FL FR FC BL BR
        [fl, fr, c, bl, br] => (fl + K * (c + bl), fr + K * (c + br)),
        // FL FR FC LFE BL BR
        [fl, fr, c, lfe, bl, br] => (fl + K * (c + lfe + bl), fr + K * (c + lfe + br)),
        // FL FR FC LFE BC SL SR
        [fl, fr, c, lfe, bc, sl, sr] => {
            (fl + K * (c + lfe + bc + sl), fr + K * (c + lfe + bc + sr))
        }
        // FL FR FC LFE BL BR SL SR
        [fl, fr, c, lfe, bl, br, sl, sr] => {
            (fl + K * (c + lfe + bl + sl), fr + K * (c + lfe + br + sr))
        }
        _ => stereo_fold(frame),
    }
}

/// A sound decoded from Vorbis folded to stereo by its layout, when it
/// has more than two channels.
fn fold_layout(sound: SoundData) -> SoundData {
    let channels = usize::from(sound.channels);
    if channels <= 2 {
        return sound;
    }
    let mut samples = Vec::with_capacity(sound.samples.len() / channels * 2);
    for frame in sound.samples.chunks_exact(channels) {
        let (left, right) = layout_fold(frame);
        samples.push(left);
        samples.push(right);
    }
    SoundData {
        channels: 2,
        samples,
        ..sound
    }
}

/// The loop region a Vorbis file's tags declare, in frames, end
/// exclusive: `LOOPSTART` with `LOOPLENGTH` or `LOOPEND`, or `LOOPSTART`
/// alone to loop to the end. Held inside the sound; `None` when absent
/// or empty.
fn tagged_loop(comments: &Comments, frames: Option<u64>) -> Option<(u64, u64)> {
    let number = |key: &str| comments.get(key)?.trim().parse::<u64>().ok();
    let start = number("LOOPSTART")?;
    let end = match (number("LOOPLENGTH"), number("LOOPEND")) {
        (Some(length), _) => start.saturating_add(length),
        (None, Some(end)) => end,
        (None, None) => frames?,
    };
    let end = frames.map_or(end, |frames| end.min(frames));
    (start < end).then_some((start, end))
}

/// The samples `seconds` of audio take at `rate` and `channels`.
fn samples_in(seconds: f32, rate: u32, channels: u16) -> usize {
    let samples = f64::from(seconds.max(0.0)) * f64::from(rate) * f64::from(channels);
    if samples.is_nan() {
        0
    } else {
        samples.min(usize::MAX as f64) as usize
    }
}

/// Decode a whole Ogg Vorbis file into the WAV channel order, refusing
/// more than `seconds` of audio when a limit is given.
fn ogg_sound(bytes: &[u8], seconds: Option<f32>) -> Result<SoundData, AudioError> {
    let limit = match seconds {
        Some(seconds) => {
            let reader = VorbisReader::new(Cursor::new(bytes))?;
            let info = reader.info();
            samples_in(seconds, info.sample_rate, info.channels)
        }
        None => renew_vorbis::MAX_DECODE_SAMPLES,
    };
    let decoded = renew_vorbis::decode_limited(bytes, limit)?;
    let channels = decoded.info.channels;
    let mut samples = decoded.samples;
    reorder_to_wav(&mut samples, usize::from(channels));
    let mut data = SoundData::new(channels, decoded.info.sample_rate, samples);
    data.loop_region = tagged_loop(&decoded.comments, Some(data.frames()));
    Ok(data)
}

/// Decode a whole MP3 file, refusing more than `seconds` of audio when a
/// limit is given.
fn mp3_sound(bytes: &[u8], seconds: Option<f32>) -> Result<SoundData, AudioError> {
    let limit = match seconds {
        Some(seconds) => {
            let reader = Mp3Reader::new(Cursor::new(bytes))?;
            let info = reader.info();
            samples_in(seconds, info.sample_rate, info.channels)
        }
        None => renew_mp3::MAX_DECODE_SAMPLES,
    };
    let decoded = renew_mp3::decode_limited(bytes, limit)?;
    Ok(SoundData::new(
        decoded.info.channels,
        decoded.info.sample_rate,
        decoded.samples,
    ))
}

/// Decode a WAV file, or the MP3 data a RIFF WAVE file may carry.
fn wav_sound(bytes: &[u8], seconds: Option<f32>) -> Result<SoundData, AudioError> {
    match wave::decode(bytes) {
        Err(WaveError::UnsupportedFormat {
            tag: TAG_MPEG_LAYER_3,
            ..
        }) => mp3_sound(bytes, seconds),
        other => Ok(other?),
    }
}

/// Without a file signature, a failed search says nothing about the
/// format. Keep errors that occurred after recognising the audio.
fn without_signature(error: AudioError) -> AudioError {
    match error {
        AudioError::Mp3(Mp3Error::NoAudioFrames { .. } | Mp3Error::UnsupportedLayer { .. }) => {
            AudioError::UnknownFormat
        }
        other => other,
    }
}

/// Decode a file in any format this crate reads, recognised from its
/// bytes, with an optional limit on MP3 and Vorbis length.
fn any_sound(bytes: &[u8], seconds: Option<f32>) -> Result<SoundData, AudioError> {
    match sniff(bytes) {
        Some(AudioFormat::Wav) => wav_sound(bytes, seconds),
        Some(AudioFormat::OggVorbis) => ogg_sound(bytes, seconds),
        Some(AudioFormat::Mp3) => mp3_sound(bytes, seconds),
        // No signature up front: MP3 frames may still follow padding.
        None => mp3_sound(bytes, seconds).map_err(without_signature),
    }
}

/// Decode a whole Ogg Vorbis file, up to `renew_vorbis::MAX_DECODE_SAMPLES`
/// samples. Channels beyond two come in the WAV order; `LOOPSTART` /
/// `LOOPLENGTH` / `LOOPEND` tags become the loop region.
///
/// # Errors
///
/// [`AudioError::Vorbis`] naming why the stream cannot be decoded (or
/// that it is too long to decode whole).
pub fn decode_ogg(bytes: &[u8]) -> Result<SoundData, AudioError> {
    ogg_sound(bytes, None)
}

/// Decode a whole MP3 file, up to `renew_mp3::MAX_DECODE_SAMPLES`
/// samples, with the encoder's delay and padding trimmed when the file
/// records them.
///
/// # Errors
///
/// [`AudioError::Mp3`] naming why the stream cannot be decoded (or that
/// it is too long to decode whole).
pub fn decode_mp3(bytes: &[u8]) -> Result<SoundData, AudioError> {
    mp3_sound(bytes, None)
}

/// Decode a whole file in any format this crate reads: WAV (and MP3 in
/// RIFF WAVE), Ogg Vorbis or MP3, recognised from its bytes, MP3 also
/// when padding precedes its first frame.
///
/// # Errors
///
/// [`AudioError::UnknownFormat`] for bytes in no known format, otherwise
/// the error of the format's decoder.
pub fn decode_encoded(bytes: &[u8]) -> Result<SoundData, AudioError> {
    any_sound(bytes, None)
}

/// A streaming decoder for a file in any format [`decode_encoded`] reads.
///
/// # Errors
///
/// [`AudioError::UnknownFormat`] for bytes in no known format, otherwise
/// the error of the format's decoder.
pub fn open_stream(bytes: Arc<[u8]>) -> Result<Box<dyn Decoder>, AudioError> {
    match sniff(&bytes) {
        Some(AudioFormat::Wav) => match WavDecoder::new(Arc::clone(&bytes)) {
            Err(WaveError::UnsupportedFormat {
                tag: TAG_MPEG_LAYER_3,
                ..
            }) => Ok(Box::new(Mp3Decoder::new(bytes)?)),
            other => Ok(Box::new(other?)),
        },
        Some(AudioFormat::OggVorbis) => Ok(Box::new(OggVorbisDecoder::new(bytes)?)),
        Some(AudioFormat::Mp3) => Ok(Box::new(Mp3Decoder::new(bytes)?)),
        None => Ok(Box::new(Mp3Decoder::new(bytes).map_err(without_signature)?)),
    }
}

/// Frames folded per pass when a stream has more than two channels.
const FOLD_FRAMES: usize = 512;

/// An Ogg Vorbis file played as a stream: frames are decoded as the
/// engine asks for them, from bytes in memory ([`new`](Self::new)) or
/// any seekable source such as a file ([`from_reader`](Self::from_reader)).
/// More than two channels are folded to stereo by their layout.
pub struct OggVorbisDecoder<R = Cursor<Arc<[u8]>>> {
    reader: VorbisReader<R>,
    source_channels: usize,
    loop_region: Option<(u64, u64)>,
    /// Decoded frames waiting to be folded, for more than two channels.
    scratch: Vec<f32>,
}

impl OggVorbisDecoder {
    /// A streaming decoder over a whole Ogg Vorbis file's bytes.
    ///
    /// # Errors
    ///
    /// [`AudioError::Vorbis`] naming why the stream cannot be decoded.
    pub fn new(bytes: Arc<[u8]>) -> Result<Self, AudioError> {
        Self::from_reader(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> OggVorbisDecoder<R> {
    /// A streaming decoder reading an Ogg Vorbis stream from `source`,
    /// which is read as playback needs it; only the decoder's own
    /// buffers are held.
    ///
    /// # Errors
    ///
    /// [`AudioError::Vorbis`] naming why the stream cannot be decoded.
    pub fn from_reader(source: R) -> Result<Self, AudioError> {
        let reader = VorbisReader::new(source)?;
        let source_channels = usize::from(reader.info().channels);
        let loop_region = tagged_loop(reader.comments(), reader.total_frames());
        let scratch = if source_channels > 2 {
            vec![0.0; FOLD_FRAMES * source_channels]
        } else {
            Vec::new()
        };
        Ok(Self {
            reader,
            source_channels,
            loop_region,
            scratch,
        })
    }

    /// The file's tags.
    #[must_use]
    pub fn comments(&self) -> &Comments {
        self.reader.comments()
    }

    /// The loop region the file's `LOOPSTART` / `LOOPLENGTH` / `LOOPEND`
    /// tags declare, ready for `PlayParams::loop_region`.
    #[must_use]
    pub fn loop_region(&self) -> Option<(u64, u64)> {
        self.loop_region
    }
}

impl<R: Read + Seek + Send> Decoder for OggVorbisDecoder<R> {
    fn channels(&self) -> u16 {
        self.source_channels.min(2) as u16
    }

    fn sample_rate(&self) -> u32 {
        self.reader.info().sample_rate
    }

    fn total_frames(&self) -> Option<u64> {
        self.reader.total_frames()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let channels = self.source_channels;
        if channels <= 2 {
            // A source that fails ends the stream here.
            return self.reader.read(out).unwrap_or(0);
        }
        let want = out.len() / 2;
        let mut done = 0;
        while done < want {
            let take = (want - done).min(FOLD_FRAMES);
            let got = self
                .reader
                .read(&mut self.scratch[..take * channels])
                .unwrap_or(0);
            if got == 0 {
                break;
            }
            let block = &mut self.scratch[..got * channels];
            reorder_to_wav(block, channels);
            let (pairs, _) = out[done * 2..].as_chunks_mut::<2>();
            for (frame, pair) in block.chunks_exact(channels).zip(pairs) {
                let (left, right) = layout_fold(frame);
                *pair = [left, right];
            }
            done += got;
        }
        done
    }

    fn seek(&mut self, frame: u64) -> bool {
        self.reader.seek(frame).is_ok()
    }
}

/// An MP3 file played as a stream: frames are decoded as the engine asks
/// for them, from bytes in memory ([`new`](Self::new)) or any seekable
/// source such as a file ([`from_reader`](Self::from_reader)), gaplessly
/// trimmed when the file records its encoder delay and padding.
pub struct Mp3Decoder<R = Cursor<Arc<[u8]>>> {
    reader: Mp3Reader<R>,
}

impl Mp3Decoder {
    /// A streaming decoder over a whole MP3 file's bytes.
    ///
    /// # Errors
    ///
    /// [`AudioError::Mp3`] naming why the stream cannot be decoded.
    pub fn new(bytes: Arc<[u8]>) -> Result<Self, AudioError> {
        Self::from_reader(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> Mp3Decoder<R> {
    /// A streaming decoder reading an MP3 stream from `source`, which is
    /// read as playback needs it.
    ///
    /// # Errors
    ///
    /// [`AudioError::Mp3`] naming why the stream cannot be decoded.
    pub fn from_reader(source: R) -> Result<Self, AudioError> {
        Ok(Self {
            reader: Mp3Reader::new(source)?,
        })
    }
}

impl<R: Read + Seek + Send> Decoder for Mp3Decoder<R> {
    fn channels(&self) -> u16 {
        self.reader.info().channels
    }

    fn sample_rate(&self) -> u32 {
        self.reader.info().sample_rate
    }

    fn total_frames(&self) -> Option<u64> {
        self.reader.total_frames()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        // A source that fails ends the stream here.
        self.reader.read(out).unwrap_or(0)
    }

    fn seek(&mut self, frame: u64) -> bool {
        self.reader.seek(frame).is_ok()
    }
}

impl From<VorbisError> for AudioError {
    fn from(error: VorbisError) -> Self {
        Self::Vorbis(error)
    }
}

impl From<Mp3Error> for AudioError {
    fn from(error: Mp3Error) -> Self {
        Self::Mp3(error)
    }
}

impl AudioEngine {
    /// Decode an Ogg Vorbis file and load it (see [`decode_ogg`]); more
    /// than two channels are folded to stereo by their layout.
    ///
    /// # Errors
    ///
    /// [`AudioError::Vorbis`] when the bytes are refused, or when the file
    /// is longer than `EngineConfig::max_load_seconds` (`TooLong`: stream
    /// it instead); otherwise as [`load_sound`](Self::load_sound).
    pub fn load_ogg(&mut self, bytes: &[u8]) -> Result<SoundHandle, AudioError> {
        let limit = self.config().max_load_seconds;
        self.load_sound(fold_layout(ogg_sound(bytes, Some(limit))?))
    }

    /// Decode an MP3 file and load it (see [`decode_mp3`]).
    ///
    /// # Errors
    ///
    /// [`AudioError::Mp3`] when the bytes are refused, or when the file is
    /// longer than `EngineConfig::max_load_seconds` (`TooLong`: stream it
    /// instead); otherwise as [`load_sound`](Self::load_sound).
    pub fn load_mp3(&mut self, bytes: &[u8]) -> Result<SoundHandle, AudioError> {
        let limit = self.config().max_load_seconds;
        self.load_sound(mp3_sound(bytes, Some(limit))?)
    }

    /// Decode a WAV, Ogg Vorbis or MP3 file, recognised from its bytes
    /// (see [`decode_encoded`]), and load it.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownFormat`] for bytes in no known format, the
    /// format's own error when they are refused (an Ogg Vorbis or MP3 file
    /// longer than `EngineConfig::max_load_seconds` is `TooLong`),
    /// otherwise as [`load_sound`](Self::load_sound).
    pub fn load_encoded(&mut self, bytes: &[u8]) -> Result<SoundHandle, AudioError> {
        let limit = self.config().max_load_seconds;
        let sound = any_sound(bytes, Some(limit))?;
        let sound = if sniff(bytes) == Some(AudioFormat::OggVorbis) {
            fold_layout(sound)
        } else {
            sound
        };
        self.load_sound(sound)
    }
}

impl<R> core::fmt::Debug for OggVorbisDecoder<R> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OggVorbisDecoder")
            .field("reader", &self.reader)
            .field("loop_region", &self.loop_region)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_recognised_by_their_signatures() {
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), Some(AudioFormat::Wav));
        assert_eq!(sniff(b"RIFF\0\0\0\0AVI "), None);
        assert_eq!(sniff(b"OggS\0\x02"), Some(AudioFormat::OggVorbis));
        assert_eq!(sniff(b"ID3\x04\0"), Some(AudioFormat::Mp3));
        // MPEG-1 layer III, MPEG-2 layer III, MPEG-2.5 layer III.
        assert_eq!(sniff(&[0xff, 0xfb, 0x90, 0x00]), Some(AudioFormat::Mp3));
        assert_eq!(sniff(&[0xff, 0xf3, 0x90, 0x00]), Some(AudioFormat::Mp3));
        assert_eq!(sniff(&[0xff, 0xe3, 0x90, 0x00]), Some(AudioFormat::Mp3));
        // Layer II, and the reserved version.
        assert_eq!(sniff(&[0xff, 0xfd, 0x90, 0x00]), None);
        assert_eq!(sniff(&[0xff, 0xeb, 0x90, 0x00]), None);
        assert_eq!(sniff(b""), None);
        assert_eq!(decode_encoded(b"nothing"), Err(AudioError::UnknownFormat));
        assert!(matches!(
            open_stream(Arc::from(&b"nothing"[..])),
            Err(AudioError::UnknownFormat)
        ));
    }

    #[test]
    fn every_vorbis_layout_folds_each_channel_to_its_own_side() {
        const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
        // Per layout in the WAV order: where one channel at full scale lands.
        let layouts: [&[(f32, f32)]; 6] = [
            // 3.0: FL FR FC
            &[(1.0, 0.0), (0.0, 1.0), (K, K)],
            // 4.0: FL FR BL BR
            &[(1.0, 0.0), (0.0, 1.0), (K, 0.0), (0.0, K)],
            // 5.0: FL FR FC BL BR
            &[(1.0, 0.0), (0.0, 1.0), (K, K), (K, 0.0), (0.0, K)],
            // 5.1: FL FR FC LFE BL BR
            &[(1.0, 0.0), (0.0, 1.0), (K, K), (K, K), (K, 0.0), (0.0, K)],
            // 6.1: FL FR FC LFE BC SL SR
            &[
                (1.0, 0.0),
                (0.0, 1.0),
                (K, K),
                (K, K),
                (K, K),
                (K, 0.0),
                (0.0, K),
            ],
            // 7.1: FL FR FC LFE BL BR SL SR
            &[
                (1.0, 0.0),
                (0.0, 1.0),
                (K, K),
                (K, K),
                (K, 0.0),
                (0.0, K),
                (K, 0.0),
                (0.0, K),
            ],
        ];
        for expected in layouts {
            let n = expected.len();
            for (channel, &(left, right)) in expected.iter().enumerate() {
                let mut frame = vec![0.0; n];
                frame[channel] = 1.0;
                let (l, r) = layout_fold(&frame);
                assert!(
                    (l - left).abs() < 1e-6 && (r - right).abs() < 1e-6,
                    "{n} channels, channel {channel}: ({l}, {r}), wanted ({left}, {right})"
                );
            }
        }
    }

    #[test]
    fn vorbis_channels_move_to_the_wav_order() {
        // 5.1 in the Vorbis order: FL C FR RL RR LFE.
        let mut samples = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        reorder_to_wav(&mut samples, 6);
        // WAV: FL FR C LFE RL RR.
        assert_eq!(samples, vec![1.0, 3.0, 2.0, 6.0, 4.0, 5.0]);
        let mut stereo = vec![1.0, 2.0];
        reorder_to_wav(&mut stereo, 2);
        assert_eq!(stereo, vec![1.0, 2.0]);
    }

    #[test]
    fn loop_tags_become_a_region_within_the_sound() {
        let tags = |entries: &[&str]| Comments {
            vendor: String::new(),
            entries: entries.iter().map(|e| (*e).to_owned()).collect(),
        };
        let frames = Some(1000);
        assert_eq!(
            tagged_loop(&tags(&["LOOPSTART=100", "LOOPLENGTH=200"]), frames),
            Some((100, 300))
        );
        assert_eq!(
            tagged_loop(&tags(&["loopstart=100", "LOOPEND=900"]), frames),
            Some((100, 900))
        );
        assert_eq!(
            tagged_loop(&tags(&["LOOPSTART=100"]), frames),
            Some((100, 1000))
        );
        assert_eq!(
            tagged_loop(&tags(&["LOOPSTART=100", "LOOPLENGTH=5000"]), frames),
            Some((100, 1000))
        );
        assert_eq!(tagged_loop(&tags(&["LOOPSTART=2000"]), frames), None);
        assert_eq!(tagged_loop(&tags(&["LOOPSTART=x"]), frames), None);
        assert_eq!(tagged_loop(&tags(&["TITLE=y"]), frames), None);
    }
}

#[test]
fn degenerate_frames_have_no_samples() {
    assert_eq!(layout_fold(&[]), (0.0, 0.0));
    assert_eq!(samples_in(f32::INFINITY, 0, 2), 0);
    assert_eq!(samples_in(-0.2, 48_000, 2), 0);
}
