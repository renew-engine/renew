//! WAV in every flavour a game's sound folder contains, decoded whole or
//! streamed, plus a writer.
//!
//! [`wav::parse`](crate::wav::parse) stays the strict reader: PCM16 only,
//! every redundant header field cross-checked. This module is the wide
//! one — 8/16/24/32-bit PCM, 32/64-bit float, IMA and Microsoft ADPCM,
//! the extensible header, loop points from `smpl` and markers from
//! `cue ` — and it is lenient where real files are sloppy (a wrong RIFF
//! size, trailing bytes, a data chunk cut short) while still refusing to
//! read a byte that is not there. Every length a file declares is clamped
//! to the bytes present before it is used, and decoding allocates at most
//! a fixed multiple of the input size. Sample rates outside
//! 4 kHz..768 kHz are refused. Float samples are held to ±8 and a NaN
//! decodes as silence, so nothing a file contains can come out as a
//! value that is not a number.

use core::fmt;
use std::sync::Arc;

use crate::num::{SAMPLE_LIMIT, scrub};
use crate::sound::{Marker, SoundData};
use crate::stream::Decoder;

/// Why a WAV file could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveError {
    /// The file does not open with `RIFF`.
    NotRiff,
    /// A RIFF file whose form is not `WAVE`.
    NotWave,
    /// Too short to hold the structure it starts.
    Truncated {
        /// The byte offset at which more was needed.
        at: usize,
    },
    /// No `fmt ` chunk before the samples.
    MissingFormat,
    /// No `data` chunk.
    MissingData,
    /// An encoding or sample width this reader does not decode.
    UnsupportedFormat {
        /// The format tag.
        tag: u16,
        /// Bits per sample.
        bits: u16,
    },
    /// A channel count outside what the encoding supports.
    ChannelCount {
        /// The count found.
        channels: u16,
    },
    /// A sample rate below 4 kHz or beyond 768 kHz. Nothing recorded
    /// sits outside that range, and a file that declares one hertz is
    /// asking whoever converts it to the device rate for gigabytes.
    SampleRate {
        /// The rate found.
        rate: u32,
    },
    /// A block alignment too small for the encoding's block header.
    BlockAlign {
        /// The alignment found.
        block_align: u16,
    },
}

impl fmt::Display for WaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRiff => write!(f, "not a RIFF file"),
            Self::NotWave => write!(f, "a RIFF file, but not a WAVE one"),
            Self::Truncated { at } => write!(f, "the file ends inside a structure at byte {at}"),
            Self::MissingFormat => write!(f, "no `fmt ` chunk before the samples"),
            Self::MissingData => write!(f, "no `data` chunk"),
            Self::UnsupportedFormat { tag, bits } => {
                write!(f, "format tag {tag} at {bits} bits is not decoded")
            }
            Self::ChannelCount { channels } => write!(f, "{channels} channels is not supported"),
            Self::SampleRate { rate } => write!(f, "a sample rate of {rate} Hz is not supported"),
            Self::BlockAlign { block_align } => {
                write!(f, "a block alignment of {block_align} is too small")
            }
        }
    }
}

impl std::error::Error for WaveError {}

/// How a file's samples are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveEncoding {
    /// Unsigned 8-bit PCM.
    Pcm8,
    /// Signed 16-bit PCM.
    Pcm16,
    /// Signed 24-bit PCM.
    Pcm24,
    /// Signed 32-bit PCM.
    Pcm32,
    /// 32-bit IEEE float.
    Float32,
    /// 64-bit IEEE float.
    Float64,
    /// IMA (DVI) ADPCM, 4 bits per sample.
    ImaAdpcm,
    /// Microsoft ADPCM, 4 bits per sample.
    MsAdpcm,
}

/// What a WAV file says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveInfo {
    /// The sample encoding.
    pub encoding: WaveEncoding,
    /// Samples per frame.
    pub channels: u16,
    /// Frames per second.
    pub sample_rate: u32,
    /// Total frames.
    pub frames: u64,
    /// The first loop of the `smpl` chunk, end exclusive.
    pub loop_region: Option<(u64, u64)>,
    /// The `cue ` points, ascending.
    pub markers: Vec<Marker>,
}

#[derive(Debug, Clone)]
struct Layout {
    info: WaveInfo,
    data_start: usize,
    data_len: usize,
    block_align: usize,
    frames_per_block: usize,
    coefficients: Vec<(i32, i32)>,
}

/// The lowest sample rate a file may declare.
pub const MIN_SAMPLE_RATE: u32 = 4_000;
/// The highest sample rate a file may declare.
pub const MAX_SAMPLE_RATE: u32 = 768_000;

const TAG_PCM: u16 = 1;
const TAG_MS_ADPCM: u16 = 2;
const TAG_FLOAT: u16 = 3;
const TAG_IMA_ADPCM: u16 = 0x11;
const TAG_EXTENSIBLE: u16 = 0xFFFE;

const MS_DEFAULT_COEFFICIENTS: [(i32, i32); 7] = [
    (256, 0),
    (512, -256),
    (0, 0),
    (192, 64),
    (240, 0),
    (460, -208),
    (392, -232),
];
const MS_ADAPTATION: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];
const IMA_INDEX: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let chunk: &[u8; 2] = bytes.get(at..)?.first_chunk()?;
    Some(u16::from_le_bytes(*chunk))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let chunk: &[u8; 4] = bytes.get(at..)?.first_chunk()?;
    Some(u32::from_le_bytes(*chunk))
}

fn i16_at(bytes: &[u8], at: usize) -> i32 {
    u16_at(bytes, at).map_or(0, |value| i32::from(value as i16))
}

struct Format {
    encoding: WaveEncoding,
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    frames_per_block: usize,
    coefficients: Vec<(i32, i32)>,
}

fn parse_format(body: &[u8], at: usize) -> Result<Format, WaveError> {
    let truncated = WaveError::Truncated { at };
    let mut tag = u16_at(body, 0).ok_or(truncated)?;
    let channels = u16_at(body, 2).ok_or(truncated)?;
    let sample_rate = u32_at(body, 4).ok_or(truncated)?;
    let block_align = u16_at(body, 12).ok_or(truncated)?;
    let bits = u16_at(body, 14).ok_or(truncated)?;
    if tag == TAG_EXTENSIBLE {
        // The real tag is the first two bytes of the sub-format GUID.
        tag = u16_at(body, 24).ok_or(truncated)?;
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(WaveError::SampleRate { rate: sample_rate });
    }
    let unsupported = WaveError::UnsupportedFormat { tag, bits };
    let encoding = match (tag, bits) {
        (TAG_PCM, 8) => WaveEncoding::Pcm8,
        (TAG_PCM, 16) => WaveEncoding::Pcm16,
        (TAG_PCM, 24) => WaveEncoding::Pcm24,
        (TAG_PCM, 32) => WaveEncoding::Pcm32,
        (TAG_FLOAT, 32) => WaveEncoding::Float32,
        (TAG_FLOAT, 64) => WaveEncoding::Float64,
        (TAG_IMA_ADPCM, 4) => WaveEncoding::ImaAdpcm,
        (TAG_MS_ADPCM, 4) => WaveEncoding::MsAdpcm,
        _ => return Err(unsupported),
    };
    let adpcm = matches!(encoding, WaveEncoding::ImaAdpcm | WaveEncoding::MsAdpcm);
    let max_channels = if adpcm { 2 } else { 8 };
    if channels == 0 || channels > max_channels {
        return Err(WaveError::ChannelCount { channels });
    }
    let ch = usize::from(channels);
    let mut coefficients = Vec::new();
    let (block_align, frames_per_block) = match encoding {
        WaveEncoding::ImaAdpcm => {
            let align = usize::from(block_align);
            if align < 4 * ch + 4 * ch {
                return Err(WaveError::BlockAlign { block_align });
            }
            (align, (align - 4 * ch) / (4 * ch) * 8 + 1)
        }
        WaveEncoding::MsAdpcm => {
            let align = usize::from(block_align);
            if align < 7 * ch + ch {
                return Err(WaveError::BlockAlign { block_align });
            }
            let count = usize::from(u16_at(body, 20).unwrap_or(0));
            for index in 0..count.min(64) {
                let first = body.get(22 + index * 4..).map_or(0, |rest| i16_at(rest, 0));
                let second = body.get(24 + index * 4..).map_or(0, |rest| i16_at(rest, 0));
                coefficients.push((first, second));
            }
            if coefficients.is_empty() {
                coefficients.extend_from_slice(&MS_DEFAULT_COEFFICIENTS);
            }
            (align, (align - 7 * ch) * 2 / ch + 2)
        }
        _ => (ch * usize::from(bits / 8), 1),
    };
    Ok(Format {
        encoding,
        channels,
        sample_rate,
        block_align,
        frames_per_block,
        coefficients,
    })
}

fn parse(bytes: &[u8]) -> Result<Layout, WaveError> {
    if bytes.len() < 12 {
        return Err(WaveError::Truncated { at: bytes.len() });
    }
    if &bytes[0..4] != b"RIFF" {
        return Err(WaveError::NotRiff);
    }
    if &bytes[8..12] != b"WAVE" {
        return Err(WaveError::NotWave);
    }
    let mut format: Option<Format> = None;
    let mut data: Option<(usize, usize)> = None;
    let mut fact: Option<u64> = None;
    let mut loop_region = None;
    let mut markers = Vec::new();
    let mut cursor = 12_usize;
    while let Some(rest) = bytes.get(cursor..) {
        let (Some(id), Some(size)) = (rest.get(..4), u32_at(rest, 4)) else {
            break;
        };
        let body_start = cursor + 8;
        let size = size as usize;
        let body_end = body_start.saturating_add(size).min(bytes.len());
        let body = &bytes[body_start..body_end];
        match id {
            b"fmt " if format.is_none() => format = Some(parse_format(body, body_start)?),
            b"data" if data.is_none() => {
                if format.is_none() {
                    return Err(WaveError::MissingFormat);
                }
                data = Some((body_start, body.len()));
            }
            b"fact" => fact = u32_at(body, 0).map(u64::from),
            b"smpl" => {
                if u32_at(body, 28).unwrap_or(0) > 0
                    && let (Some(start), Some(end)) = (u32_at(body, 44), u32_at(body, 48))
                    && end >= start
                {
                    loop_region = Some((u64::from(start), u64::from(end) + 1));
                }
            }
            b"cue " => {
                let count = u32_at(body, 0).unwrap_or(0) as usize;
                for index in 0..count.min(body.len() / 24) {
                    let base = 4 + index * 24;
                    if let (Some(id), Some(frame)) = (u32_at(body, base), u32_at(body, base + 20)) {
                        markers.push(Marker {
                            frame: u64::from(frame),
                            id,
                        });
                    }
                }
            }
            _ => {}
        }
        let Some(next) = body_start
            .checked_add(size)
            .and_then(|end| end.checked_add(size & 1))
        else {
            break;
        };
        cursor = next;
    }
    let format = format.ok_or(WaveError::MissingFormat)?;
    let (data_start, data_len) = data.ok_or(WaveError::MissingData)?;
    let ch = usize::from(format.channels);
    let full_blocks = data_len / format.block_align;
    let rest = data_len % format.block_align;
    let partial = match format.encoding {
        WaveEncoding::ImaAdpcm if rest >= 8 * ch => (rest - 4 * ch) / (4 * ch) * 8 + 1,
        WaveEncoding::MsAdpcm if rest > 7 * ch => (rest - 7 * ch) * 2 / ch + 2,
        _ => 0,
    };
    let mut frames = (full_blocks * format.frames_per_block + partial) as u64;
    if let Some(declared) = fact
        && declared > 0
        && declared < frames
    {
        frames = declared;
    }
    markers.retain(|marker: &Marker| marker.frame <= frames);
    markers.sort_by_key(|marker| marker.frame);
    let loop_region = loop_region
        .map(|(start, end): (u64, u64)| (start.min(frames), end.min(frames)))
        .filter(|(start, end)| end > start);
    Ok(Layout {
        info: WaveInfo {
            encoding: format.encoding,
            channels: format.channels,
            sample_rate: format.sample_rate,
            frames,
            loop_region,
            markers,
        },
        data_start,
        data_len,
        block_align: format.block_align,
        frames_per_block: format.frames_per_block,
        coefficients: format.coefficients,
    })
}

/// Decode PCM or float frames starting at `frame` into `out`; returns frames written.
fn decode_plain(layout: &Layout, bytes: &[u8], frame: u64, out: &mut [f32]) -> usize {
    let channels = usize::from(layout.info.channels);
    let remaining = layout.info.frames.saturating_sub(frame) as usize;
    let frames = (out.len() / channels).min(remaining);
    let data = &bytes[layout.data_start..layout.data_start + layout.data_len];
    let width = layout.block_align / channels;
    let start = frame as usize * layout.block_align;
    let source = &data[start..start + frames * layout.block_align];
    let out = &mut out[..frames * channels];
    match layout.info.encoding {
        WaveEncoding::Pcm8 => {
            for (sample, byte) in out.iter_mut().zip(source) {
                *sample = (f32::from(*byte) - 128.0) / 128.0;
            }
        }
        WaveEncoding::Pcm16 => {
            for (sample, raw) in out.iter_mut().zip(source.chunks_exact(width)) {
                *sample = f32::from(i16::from_le_bytes([raw[0], raw[1]])) / 32_768.0;
            }
        }
        WaveEncoding::Pcm24 => {
            for (sample, raw) in out.iter_mut().zip(source.chunks_exact(width)) {
                let value = i32::from_le_bytes([0, raw[0], raw[1], raw[2]]) >> 8;
                *sample = value as f32 / 8_388_608.0;
            }
        }
        WaveEncoding::Pcm32 => {
            for (sample, raw) in out.iter_mut().zip(source.chunks_exact(width)) {
                let value = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                *sample = (f64::from(value) / 2_147_483_648.0) as f32;
            }
        }
        WaveEncoding::Float32 => {
            for (sample, raw) in out.iter_mut().zip(source.chunks_exact(width)) {
                let value = f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                *sample = scrub(value, SAMPLE_LIMIT);
            }
        }
        WaveEncoding::Float64 => {
            for (sample, raw) in out.iter_mut().zip(source.chunks_exact(width)) {
                let value = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]);
                // Judged after the narrowing: a finite double can still be
                // an infinite single.
                *sample = scrub(value as f32, SAMPLE_LIMIT);
            }
        }
        WaveEncoding::ImaAdpcm | WaveEncoding::MsAdpcm => return 0,
    }
    frames
}

/// Decode one IMA ADPCM block; returns the frames written to `out`.
fn decode_ima_block(block: &[u8], channels: usize, out: &mut [f32]) -> usize {
    if block.len() < 4 * channels {
        return 0;
    }
    let capacity = out.len() / channels;
    if capacity == 0 {
        return 0;
    }
    let mut predictor = [0_i32; 2];
    let mut index = [0_i32; 2];
    for channel in 0..channels {
        predictor[channel] = i16_at(block, channel * 4);
        index[channel] = i32::from(block[channel * 4 + 2]).clamp(0, 88);
        out[channel] = predictor[channel] as f32 / 32_768.0;
    }
    let data = &block[4 * channels..];
    let groups = data.len() / (4 * channels);
    let frames = (1 + groups * 8).min(capacity);
    for group in 0..groups {
        for channel in 0..channels {
            let chunk = &data[(group * channels + channel) * 4..][..4];
            for (k, byte) in chunk.iter().enumerate() {
                for (half, nibble) in [byte & 0x0F, byte >> 4].into_iter().enumerate() {
                    let step = IMA_STEP[index[channel] as usize];
                    let mut diff = step >> 3;
                    if nibble & 1 != 0 {
                        diff += step >> 2;
                    }
                    if nibble & 2 != 0 {
                        diff += step >> 1;
                    }
                    if nibble & 4 != 0 {
                        diff += step;
                    }
                    if nibble & 8 != 0 {
                        predictor[channel] -= diff;
                    } else {
                        predictor[channel] += diff;
                    }
                    predictor[channel] = predictor[channel].clamp(-32_768, 32_767);
                    index[channel] = (index[channel] + IMA_INDEX[usize::from(nibble)]).clamp(0, 88);
                    let frame = 1 + group * 8 + k * 2 + half;
                    if frame < frames {
                        out[frame * channels + channel] = predictor[channel] as f32 / 32_768.0;
                    }
                }
            }
        }
    }
    frames
}

/// Decode one Microsoft ADPCM block; returns the frames written to `out`.
fn decode_ms_block(
    block: &[u8],
    channels: usize,
    coefficients: &[(i32, i32)],
    out: &mut [f32],
) -> usize {
    let header = 7 * channels;
    let capacity = out.len() / channels;
    // A block's first frame is its older header sample, so a file whose
    // declared length ends one frame into a block still has that frame.
    if block.len() < header || capacity == 0 {
        return 0;
    }
    let mut coefficient = [(0_i32, 0_i32); 2];
    let mut delta = [0_i32; 2];
    let mut newer = [0_i32; 2];
    let mut older = [0_i32; 2];
    for channel in 0..channels {
        let pick = usize::from(block[channel]);
        coefficient[channel] = coefficients.get(pick).copied().unwrap_or((256, 0));
        delta[channel] = i16_at(block, channels + 2 * channel).clamp(-0x00FF_FFFF, 0x00FF_FFFF);
        newer[channel] = i16_at(block, 3 * channels + 2 * channel);
        older[channel] = i16_at(block, 5 * channels + 2 * channel);
        out[channel] = older[channel] as f32 / 32_768.0;
        if capacity > 1 {
            out[channels + channel] = newer[channel] as f32 / 32_768.0;
        }
    }
    let data = &block[header..];
    let frames = (2 + data.len() * 2 / channels).min(capacity);
    for nibble_index in 0..data.len() * 2 {
        let frame = 2 + nibble_index / channels;
        if frame >= frames {
            break;
        }
        let channel = nibble_index % channels;
        let byte = data[nibble_index / 2];
        let nibble = if nibble_index % 2 == 0 {
            byte >> 4
        } else {
            byte & 0x0F
        };
        let signed = if nibble >= 8 {
            i32::from(nibble) - 16
        } else {
            i32::from(nibble)
        };
        // Every operand here is the file's to choose — the coefficients,
        // the first delta, and through the nibbles how fast the delta
        // grows — so the arithmetic is done wide and the delta is held
        // to a range no product of it can leave.
        let (c1, c2) = coefficient[channel];
        let predicted = (i64::from(newer[channel]) * i64::from(c1)
            + i64::from(older[channel]) * i64::from(c2))
            >> 8;
        let stepped = predicted + i64::from(signed) * i64::from(delta[channel]);
        let sample = stepped.clamp(-32_768, 32_767) as i32;
        older[channel] = newer[channel];
        newer[channel] = sample;
        let adapted =
            (i64::from(MS_ADAPTATION[usize::from(nibble)]) * i64::from(delta[channel])) >> 8;
        delta[channel] = adapted.clamp(16, 0x00FF_FFFF) as i32;
        out[frame * channels + channel] = sample as f32 / 32_768.0;
    }
    frames
}

fn decode_block(layout: &Layout, bytes: &[u8], block: usize, out: &mut [f32]) -> usize {
    let channels = usize::from(layout.info.channels);
    let data = &bytes[layout.data_start..layout.data_start + layout.data_len];
    let start = block * layout.block_align;
    if start >= data.len() {
        return 0;
    }
    let end = (start + layout.block_align).min(data.len());
    match layout.info.encoding {
        WaveEncoding::ImaAdpcm => decode_ima_block(&data[start..end], channels, out),
        WaveEncoding::MsAdpcm => {
            decode_ms_block(&data[start..end], channels, &layout.coefficients, out)
        }
        _ => 0,
    }
}

/// Read a WAV file's description without decoding its samples.
///
/// # Errors
///
/// A [`WaveError`] naming what was wrong with the file.
pub fn info(bytes: &[u8]) -> Result<WaveInfo, WaveError> {
    parse(bytes).map(|layout| layout.info)
}

/// Decode a whole WAV file into memory.
///
/// # Errors
///
/// A [`WaveError`] naming what was wrong with the file.
pub fn decode(bytes: &[u8]) -> Result<SoundData, WaveError> {
    let layout = parse(bytes)?;
    let channels = usize::from(layout.info.channels);
    let frames = layout.info.frames as usize;
    let mut samples = vec![0.0_f32; frames * channels];
    if layout.frames_per_block == 1 {
        decode_plain(&layout, bytes, 0, &mut samples);
    } else {
        let per_block = layout.frames_per_block * channels;
        for (block, out) in samples.chunks_mut(per_block).enumerate() {
            decode_block(&layout, bytes, block, out);
        }
    }
    Ok(SoundData {
        channels: layout.info.channels,
        sample_rate: layout.info.sample_rate,
        samples,
        loop_region: layout.info.loop_region,
        markers: layout.info.markers,
    })
}

/// A WAV file played as a stream: frames are decoded as they are asked
/// for, so only the file's bytes are held.
pub struct WavDecoder {
    bytes: Arc<[u8]>,
    layout: Layout,
    frame: u64,
    block: Vec<f32>,
    cached: Option<usize>,
    cached_frames: usize,
}

impl WavDecoder {
    /// A streaming decoder over a whole WAV file's bytes.
    ///
    /// # Errors
    ///
    /// A [`WaveError`] naming what was wrong with the file.
    pub fn new(bytes: Arc<[u8]>) -> Result<Self, WaveError> {
        let layout = parse(&bytes)?;
        let block = if layout.frames_per_block > 1 {
            vec![0.0; layout.frames_per_block * usize::from(layout.info.channels)]
        } else {
            Vec::new()
        };
        Ok(Self {
            bytes,
            layout,
            frame: 0,
            block,
            cached: None,
            cached_frames: 0,
        })
    }

    /// What the file says about itself.
    #[must_use]
    pub fn info(&self) -> &WaveInfo {
        &self.layout.info
    }
}

impl Decoder for WavDecoder {
    fn channels(&self) -> u16 {
        self.layout.info.channels
    }

    fn sample_rate(&self) -> u32 {
        self.layout.info.sample_rate
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.layout.info.frames)
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let channels = usize::from(self.layout.info.channels);
        if self.layout.frames_per_block == 1 {
            let frames = decode_plain(&self.layout, &self.bytes, self.frame, out);
            self.frame += frames as u64;
            return frames;
        }
        let want = out.len() / channels;
        let mut done = 0;
        while done < want && self.frame < self.layout.info.frames {
            let block = (self.frame / self.layout.frames_per_block as u64) as usize;
            if self.cached != Some(block) {
                self.cached_frames =
                    decode_block(&self.layout, &self.bytes, block, &mut self.block);
                self.cached = Some(block);
            }
            let offset = (self.frame % self.layout.frames_per_block as u64) as usize;
            let left = (self.layout.info.frames - self.frame) as usize;
            let take = (self.cached_frames.saturating_sub(offset))
                .min(want - done)
                .min(left);
            if take == 0 {
                break;
            }
            out[done * channels..(done + take) * channels]
                .copy_from_slice(&self.block[offset * channels..(offset + take) * channels]);
            done += take;
            self.frame += take as u64;
        }
        done
    }

    fn seek(&mut self, frame: u64) -> bool {
        self.frame = frame.min(self.layout.info.frames);
        true
    }
}

fn header(format_tag: u16, channels: u16, sample_rate: u32, bits: u16, data_len: usize) -> Vec<u8> {
    let block_align = channels.saturating_mul(bits / 8);
    let data_len32 = u32::try_from(data_len).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + data_len);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&data_len32.saturating_add(36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&format_tag.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(
        &sample_rate
            .saturating_mul(u32::from(block_align))
            .to_le_bytes(),
    );
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len32.to_le_bytes());
    bytes
}

/// Encode interleaved samples as a 16-bit PCM WAV file (values outside
/// `[-1, 1]` are clamped).
#[must_use]
pub fn encode_pcm16(samples: &[f32], channels: u16, sample_rate: u32) -> Vec<u8> {
    let mut bytes = header(TAG_PCM, channels, sample_rate, 16, samples.len() * 2);
    for sample in samples {
        let value = (scrub(*sample, 1.0) * 32_767.0).round() as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Encode interleaved samples as a 32-bit float WAV file, unclamped.
#[must_use]
pub fn encode_f32(samples: &[f32], channels: u16, sample_rate: u32) -> Vec<u8> {
    let mut bytes = header(TAG_FLOAT, channels, sample_rate, 32, samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(
        tag: u16,
        channels: u16,
        bits: u16,
        block_align: u16,
        extra: &[u8],
        data: &[u8],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&(16 + extra.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&22_050_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(extra);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    #[test]
    fn every_pcm_width_and_float_decode_to_the_same_values() {
        let cases: [(u16, u16, Vec<u8>); 5] = [
            (TAG_PCM, 8, vec![128 + 64, 128 - 64]),
            (
                TAG_PCM,
                16,
                [16_384_i16.to_le_bytes(), (-16_384_i16).to_le_bytes()].concat(),
            ),
            (TAG_PCM, 24, vec![0, 0, 0x40, 0, 0, 0xC0]),
            (
                TAG_PCM,
                32,
                [
                    0x4000_0000_i32.to_le_bytes(),
                    (-0x4000_0000_i32).to_le_bytes(),
                ]
                .concat(),
            ),
            (
                TAG_FLOAT,
                32,
                [0.5_f32.to_le_bytes(), (-0.5_f32).to_le_bytes()].concat(),
            ),
        ];
        for (tag, bits, data) in cases {
            let bytes = wav(tag, 1, bits, bits / 8, &[], &data);
            let sound = decode(&bytes).expect("decodes");
            assert_eq!(sound.samples, [0.5, -0.5], "tag {tag} bits {bits}");
            assert_eq!(sound.sample_rate, 22_050);
        }
    }

    #[test]
    fn the_writers_round_trip_through_the_reader() {
        let samples = [0.0, 0.25, -0.25, 1.0, -1.0, 0.5];
        let sound = decode(&encode_f32(&samples, 2, 48_000)).expect("float");
        assert_eq!(sound.samples, samples);
        assert_eq!(sound.channels, 2);
        let sound = decode(&encode_pcm16(&samples, 2, 48_000)).expect("pcm");
        for (a, b) in sound.samples.iter().zip(samples) {
            assert!((a - b).abs() < 1.0 / 16_000.0);
        }
        // The strict reader accepts what the writer produces.
        assert!(crate::wav::parse(&encode_pcm16(&samples, 2, 48_000)).is_ok());
    }

    #[test]
    fn ms_adpcm_follows_its_predictor_and_delta() {
        // Predictor 0 is (256, 0): the prediction is the previous sample.
        // Nibble 1 adds one delta; nibble 0xF subtracts one.
        let mut block = vec![0_u8];
        block.extend_from_slice(&16_i16.to_le_bytes()); // delta
        block.extend_from_slice(&1000_i16.to_le_bytes()); // newer
        block.extend_from_slice(&900_i16.to_le_bytes()); // older
        block.push(0x1F);
        let bytes = wav(TAG_MS_ADPCM, 1, 4, 8, &[], &block);
        let sound = decode(&bytes).expect("ms adpcm");
        let values: Vec<i32> = sound
            .samples
            .iter()
            .map(|s| (s * 32_768.0).round() as i32)
            .collect();
        // 900, 1000, 1000 + 16, then delta stays at its floor of 16: 1016 - 16.
        assert_eq!(values, [900, 1000, 1016, 1000]);
    }

    /// The reference encoder, so the decoder is checked against a signal.
    fn ima_encode(samples: &[i16], block_frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut index = 0_i32;
        for block in samples.chunks(block_frames) {
            let mut predictor = i32::from(block[0]);
            out.extend_from_slice(&block[0].to_le_bytes());
            out.push(index as u8);
            out.push(0);
            let mut nibbles = Vec::new();
            for sample in &block[1..] {
                let step = IMA_STEP[index as usize];
                let mut diff = i32::from(*sample) - predictor;
                let mut nibble = 0_u8;
                if diff < 0 {
                    nibble = 8;
                    diff = -diff;
                }
                let mut delta = step >> 3;
                if diff >= step {
                    nibble |= 4;
                    diff -= step;
                    delta += step;
                }
                if diff >= step >> 1 {
                    nibble |= 2;
                    diff -= step >> 1;
                    delta += step >> 1;
                }
                if diff >= step >> 2 {
                    nibble |= 1;
                    delta += step >> 2;
                }
                predictor = if nibble & 8 != 0 {
                    predictor - delta
                } else {
                    predictor + delta
                }
                .clamp(-32_768, 32_767);
                index = (index + IMA_INDEX[usize::from(nibble)]).clamp(0, 88);
                nibbles.push(nibble);
            }
            for pair in nibbles.chunks(2) {
                out.push(pair[0] | (pair.get(1).copied().unwrap_or(0) << 4));
            }
        }
        out
    }

    #[test]
    fn ima_adpcm_reproduces_a_tone_and_streams_the_same_frames() {
        let block_frames = 8 * 63 + 1;
        let source: Vec<i16> = (0..block_frames * 4)
            .map(|n| ((n as f32 * 0.05).sin() * 12_000.0) as i16)
            .collect();
        let data = ima_encode(&source, block_frames);
        let bytes = wav(TAG_IMA_ADPCM, 1, 4, 256, &[], &data);
        let sound = decode(&bytes).expect("ima adpcm");
        assert_eq!(sound.samples.len(), source.len());
        let error: f32 = sound
            .samples
            .iter()
            .zip(&source)
            .skip(64)
            .map(|(a, b)| (a - f32::from(*b) / 32_768.0).abs())
            .fold(0.0, f32::max);
        assert!(error < 0.02, "worst error {error}");

        let mut stream = WavDecoder::new(bytes.into()).expect("stream");
        assert!(stream.seek(700));
        let mut out = vec![0.0_f32; 300];
        assert_eq!(stream.read(&mut out), 300);
        assert_eq!(&out[..], &sound.samples[700..1000]);
    }

    #[test]
    fn float_files_cannot_smuggle_in_infinities_or_absurd_rates() {
        let wild_f64: Vec<u8> = [1.0e300_f64, -1.0e300, f64::NAN, f64::INFINITY, 0.25]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let sound = decode(&wav(TAG_FLOAT, 1, 64, 8, &[], &wild_f64)).expect("float64");
        assert_eq!(sound.samples, [8.0, -8.0, 0.0, 8.0, 0.25]);
        let wild_f32: Vec<u8> = [3.0e38_f32, -3.0e38, f32::NAN, f32::NEG_INFINITY, -0.5]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let sound = decode(&wav(TAG_FLOAT, 1, 32, 4, &[], &wild_f32)).expect("float32");
        assert_eq!(sound.samples, [8.0, -8.0, 0.0, -8.0, -0.5]);

        // A file that declares 1 Hz or 50 Hz is refused by name, not
        // handed on to be stretched to the device rate.
        for rate in [0_u32, 1, 50, 3_999, 768_001, u32::MAX] {
            let mut bytes = encode_pcm16(&[0.0; 64], 1, 8_000);
            bytes[24..28].copy_from_slice(&rate.to_le_bytes());
            assert_eq!(info(&bytes).err(), Some(WaveError::SampleRate { rate }));
        }
        // The writers answer for any arguments too.
        assert!(decode(&encode_pcm16(&[f32::NAN, 9.0, -9.0], u16::MAX, u32::MAX)).is_err());
        let _ = encode_f32(&[f32::NAN], 0, 0);
    }

    #[test]
    fn ms_adpcm_survives_a_delta_and_coefficients_chosen_to_overflow() {
        // The largest starting delta and the nibble that triples it,
        // two hundred times over.
        let mut block = vec![0_u8];
        block.extend_from_slice(&i16::MAX.to_le_bytes());
        block.extend_from_slice(&i16::MIN.to_le_bytes());
        block.extend_from_slice(&i16::MIN.to_le_bytes());
        block.extend(std::iter::repeat_n(0x88_u8, 100));
        let bytes = wav(TAG_MS_ADPCM, 1, 4, 107, &[], &block);
        let sound = decode(&bytes).expect("ms adpcm");
        assert_eq!(sound.samples.len(), 202);
        assert!(sound.samples.iter().all(|sample| sample.abs() <= 1.0));

        // A coefficient table of the most negative pair, on the most
        // negative samples.
        let mut extra = vec![0_u8; 2];
        extra.extend_from_slice(&64_u16.to_le_bytes()); // samples per block (unused)
        extra.extend_from_slice(&1_u16.to_le_bytes()); // one coefficient pair
        extra.extend_from_slice(&i16::MIN.to_le_bytes());
        extra.extend_from_slice(&i16::MIN.to_le_bytes());
        let bytes = wav(TAG_MS_ADPCM, 1, 4, 107, &extra, &block);
        let sound = decode(&bytes).expect("ms adpcm with its own table");
        assert!(sound.samples.iter().all(|sample| sample.abs() <= 1.0));
    }

    fn chunk(id: [u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = id.to_vec();
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    fn ms_block(older: i16, newer: i16) -> Vec<u8> {
        let mut block = vec![0_u8];
        block.extend_from_slice(&16_i16.to_le_bytes());
        block.extend_from_slice(&newer.to_le_bytes());
        block.extend_from_slice(&older.to_le_bytes());
        // Two zero nibbles: the prediction (the newer sample) twice.
        block.push(0x00);
        block
    }

    fn stream_all(bytes: Vec<u8>, piece: usize) -> Vec<f32> {
        let mut stream = WavDecoder::new(bytes.into()).expect("stream");
        let channels = usize::from(stream.info().channels);
        let mut all = Vec::new();
        let mut out = vec![0.0_f32; piece * channels];
        loop {
            let got = stream.read(&mut out);
            if got == 0 {
                return all;
            }
            all.extend_from_slice(&out[..got * channels]);
        }
    }

    #[test]
    fn an_extensible_header_is_read_by_its_sub_format() {
        let mut extra = Vec::new();
        extra.extend_from_slice(&22_u16.to_le_bytes()); // extension size
        extra.extend_from_slice(&16_u16.to_le_bytes()); // valid bits
        extra.extend_from_slice(&4_u32.to_le_bytes()); // channel mask
        extra.extend_from_slice(&TAG_PCM.to_le_bytes()); // sub-format GUID...
        extra.extend_from_slice(&[0; 14]); // ...and the rest of it
        let data = [16_384_i16.to_le_bytes(), (-16_384_i16).to_le_bytes()].concat();
        let bytes = wav(TAG_EXTENSIBLE, 1, 16, 2, &extra, &data);
        let sound = decode(&bytes).expect("extensible pcm");
        assert_eq!(sound.samples, [0.5, -0.5]);
        assert_eq!(info(&bytes).expect("info").encoding, WaveEncoding::Pcm16);
    }

    #[test]
    fn adpcm_blocks_too_small_for_their_header_are_refused() {
        assert_eq!(
            decode(&wav(TAG_IMA_ADPCM, 1, 4, 7, &[], &[0; 14])).err(),
            Some(WaveError::BlockAlign { block_align: 7 })
        );
        assert_eq!(
            decode(&wav(TAG_MS_ADPCM, 2, 4, 15, &[], &[0; 30])).err(),
            Some(WaveError::BlockAlign { block_align: 15 })
        );
    }

    #[test]
    fn a_fact_chunk_shortens_adpcm_to_the_frames_it_declares() {
        // IMA: two blocks of 505 frames, declared to end one frame into
        // the second.
        let block_frames = 8 * 63 + 1;
        let source: Vec<i16> = (0..block_frames * 2)
            .map(|n| ((n as f32 * 0.05).sin() * 12_000.0) as i16)
            .collect();
        let full = wav(
            TAG_IMA_ADPCM,
            1,
            4,
            256,
            &[],
            &ima_encode(&source, block_frames),
        );
        let whole = decode(&full).expect("ima");
        assert_eq!(whole.samples.len(), 1010);
        let mut short = full.clone();
        short.extend(chunk(*b"fact", &506_u32.to_le_bytes()));
        let sound = decode(&short).expect("ima with fact");
        assert_eq!(sound.samples, whole.samples[..506]);
        assert_eq!(stream_all(short, 64), sound.samples);
        // A declaration of nothing, or of more than is there, is ignored.
        for declared in [0_u32, 5_000] {
            let mut bytes = full.clone();
            bytes.extend(chunk(*b"fact", &declared.to_le_bytes()));
            assert_eq!(info(&bytes).expect("info").frames, 1010, "{declared}");
        }

        // MS: four frames a block, declared to end one frame into the
        // second. That frame is the second block's first header sample.
        let mut bytes = wav(
            TAG_MS_ADPCM,
            1,
            4,
            8,
            &[],
            &[ms_block(100, 200), ms_block(300, 400)].concat(),
        );
        bytes.extend(chunk(*b"fact", &5_u32.to_le_bytes()));
        let sound = decode(&bytes).expect("ms with fact");
        let values: Vec<i32> = sound
            .samples
            .iter()
            .map(|s| (s * 32_768.0).round() as i32)
            .collect();
        assert_eq!(values, [100, 200, 200, 200, 300]);
        assert_eq!(stream_all(bytes, 3), sound.samples);
    }

    #[test]
    fn cue_points_become_sorted_markers_and_a_short_list_keeps_whole_entries() {
        let cue_point = |id: u32, frame: u32| {
            let mut entry = id.to_le_bytes().to_vec();
            entry.extend_from_slice(&[0; 16]);
            entry.extend_from_slice(&frame.to_le_bytes());
            entry
        };
        let mut body = 3_u32.to_le_bytes().to_vec();
        body.extend(cue_point(5, 30));
        body.extend(cue_point(2, 10));
        // Past the last frame: dropped.
        body.extend(cue_point(9, 500));
        let mut bytes = encode_pcm16(&[0.0; 100], 1, 8000);
        bytes.extend(chunk(*b"cue ", &body));
        assert_eq!(
            info(&bytes).expect("info").markers,
            [Marker { frame: 10, id: 2 }, Marker { frame: 30, id: 5 }]
        );

        // A list claiming two entries, cut four bytes short: the entry
        // that is not all there is not read.
        let mut body = 2_u32.to_le_bytes().to_vec();
        body.extend(cue_point(1, 4));
        body.extend(cue_point(2, 8));
        body.truncate(48);
        let mut bytes = encode_pcm16(&[0.0; 100], 1, 8000);
        bytes.extend(chunk(*b"cue ", &body));
        assert_eq!(
            info(&bytes).expect("info").markers,
            [Marker { frame: 4, id: 1 }]
        );
    }

    #[test]
    fn a_sampler_chunk_with_no_loops_or_a_backwards_loop_sets_no_region() {
        for (loops, start, end) in [(0_u32, 10_u32, 89_u32), (1, 50, 20)] {
            let mut smpl = vec![0_u8; 60];
            smpl[28..32].copy_from_slice(&loops.to_le_bytes());
            smpl[44..48].copy_from_slice(&start.to_le_bytes());
            smpl[48..52].copy_from_slice(&end.to_le_bytes());
            let mut bytes = encode_pcm16(&[0.0; 100], 1, 8000);
            bytes.extend(chunk(*b"smpl", &smpl));
            assert_eq!(info(&bytes).expect("info").loop_region, None);
        }
    }

    #[test]
    fn a_stream_reports_the_file_and_reads_in_any_size_of_piece() {
        let block_frames = 8 * 15 + 1;
        let source: Vec<i16> = (0..block_frames * 3)
            .map(|n| ((n as f32 * 0.1).sin() * 9_000.0) as i16)
            .collect();
        let bytes = wav(
            TAG_IMA_ADPCM,
            1,
            4,
            64,
            &[],
            &ima_encode(&source, block_frames),
        );
        let stream = WavDecoder::new(bytes.clone().into()).expect("stream");
        assert_eq!(stream.info(), &info(&bytes).expect("info"));
        assert_eq!(stream.info().frames, 363);
        let whole = decode(&bytes).expect("decode").samples;
        for piece in [1, 7, 121, 400] {
            assert_eq!(stream_all(bytes.clone(), piece), whole, "{piece}");
        }
    }

    #[test]
    fn every_refusal_reads_as_a_sentence_naming_its_numbers() {
        let cases = [
            (WaveError::NotRiff, "not a RIFF file".to_string()),
            (
                WaveError::NotWave,
                "a RIFF file, but not a WAVE one".to_string(),
            ),
            (
                WaveError::Truncated { at: 12 },
                "the file ends inside a structure at byte 12".to_string(),
            ),
            (
                WaveError::MissingFormat,
                "no `fmt ` chunk before the samples".to_string(),
            ),
            (WaveError::MissingData, "no `data` chunk".to_string()),
            (
                WaveError::UnsupportedFormat { tag: 85, bits: 0 },
                "format tag 85 at 0 bits is not decoded".to_string(),
            ),
            (
                WaveError::ChannelCount { channels: 9 },
                "9 channels is not supported".to_string(),
            ),
            (
                WaveError::SampleRate { rate: 50 },
                "a sample rate of 50 Hz is not supported".to_string(),
            ),
            (
                WaveError::BlockAlign { block_align: 3 },
                "a block alignment of 3 is too small".to_string(),
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn loop_points_and_refusals() {
        let mut bytes = encode_pcm16(&[0.0; 100], 1, 8000);
        let mut smpl = vec![0_u8; 60];
        smpl[28] = 1;
        smpl[44..48].copy_from_slice(&10_u32.to_le_bytes());
        smpl[48..52].copy_from_slice(&89_u32.to_le_bytes());
        bytes.extend_from_slice(b"smpl");
        bytes.extend_from_slice(&60_u32.to_le_bytes());
        bytes.extend_from_slice(&smpl);
        assert_eq!(info(&bytes).expect("info").loop_region, Some((10, 90)));
        assert_eq!(decode(b"RIFX").err(), Some(WaveError::Truncated { at: 4 }));
        assert_eq!(decode(b"OggS........").err(), Some(WaveError::NotRiff));
        // A data chunk that claims more than the file holds is clamped, not trusted.
        let mut short = encode_pcm16(&[0.5; 8], 1, 8000);
        short.truncate(short.len() - 6);
        assert_eq!(decode(&short).expect("clamped").samples.len(), 5);
    }
    #[test]
    fn damaged_files_are_refused_or_read_but_never_trusted() {
        // Every flavour the reader accepts, then each with bytes flipped,
        // lengths inflated and tails cut off. Whatever comes back, the
        // reader must not read past what is there, and a stream over the
        // same bytes must agree with itself after a seek.
        let tone: Vec<f32> = (0..600).map(|n| (n as f32 * 0.1).sin() * 0.5).collect();
        let adpcm_source: Vec<i16> = tone.iter().map(|s| (s * 20_000.0) as i16).collect();
        let mut ms_block = vec![1_u8, 0];
        ms_block.extend_from_slice(&[16, 0, 16, 0, 10, 0, 20, 0, 5, 0, 15, 0]);
        ms_block.extend_from_slice(&[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]);
        let files = [
            encode_pcm16(&tone, 2, 44_100),
            encode_f32(&tone, 1, 48_000),
            wav(TAG_PCM, 3, 24, 9, &[], &[0x55; 90]),
            wav(
                TAG_IMA_ADPCM,
                1,
                4,
                64,
                &[],
                &ima_encode(&adpcm_source, 8 * 15 + 1),
            ),
            wav(TAG_MS_ADPCM, 2, 4, 20, &[], &ms_block.repeat(4)),
            {
                // A longer one whose nibbles keep the delta moving.
                let busy: Vec<u8> = (0..2048_u32)
                    .map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8)
                    .collect();
                wav(TAG_MS_ADPCM, 1, 4, 256, &[], &busy)
            },
        ];
        let mut state = 0x1234_5678_u32;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for file in &files {
            assert!(decode(file).is_ok());
            for round in 0..400 {
                let mut bytes = file.clone();
                match round % 4 {
                    0 => bytes.truncate(random() as usize % bytes.len()),
                    1 => {
                        let at = random() as usize % bytes.len().min(64);
                        bytes[at] = random() as u8;
                    }
                    2 => {
                        // A length field that claims the moon. Every file
                        // above is longer than the 44 bytes this reaches.
                        let at = 4 + (random() as usize % 10) * 4;
                        bytes[at..at + 4].copy_from_slice(&random().to_le_bytes());
                    }
                    _ => {
                        for _ in 0..8 {
                            let at = random() as usize % bytes.len();
                            bytes[at] ^= 1 << (random() % 8);
                        }
                    }
                }
                let Ok(sound) = decode(&bytes) else {
                    continue;
                };
                assert!(
                    sound.samples.len() <= bytes.len() * 8,
                    "decoding is bounded by the input"
                );
                assert!(sound.samples.iter().all(|sample| sample.is_finite()));
                let mut stream = WavDecoder::new(bytes.into()).expect("decode accepted it");
                let channels = usize::from(sound.channels);
                let frames = sound.samples.len() / channels;
                let from = random() as usize % frames.max(1);
                assert!(stream.seek(from as u64));
                let mut out = vec![0.0_f32; 64 * channels];
                let got = stream.read(&mut out);
                assert_eq!(got, 64.min(frames - from));
                assert_eq!(
                    &out[..got * channels],
                    &sound.samples[from * channels..(from + got) * channels]
                );
            }
        }
    }
}
