//! MPEG-1, MPEG-2 and MPEG-2.5 Layer III audio decoding, written from
//! ISO/IEC 11172-3 and ISO/IEC 13818-3.
//!
//! [`Mp3Reader`] streams a file from any `Read + Seek` into caller buffers
//! as interleaved `f32`, with sample-exact seeking and gapless trimming.
//! [`decode`] does a whole file in one call. [`FrameDecoder`] decodes
//! single frames for callers that find frames themselves.
//!
//! # Contract
//!
//! - Every input is treated as hostile. Nothing panics; every count read
//!   from the bitstream is bounded before it is used; memory is bounded
//!   (fixed buffers plus a frame index capped at 16384 entries).
//! - Damage inside a frame is concealed, never fatal: the frame still
//!   produces its full length of samples, so the timeline stays exact.
//!   [`FrameDecoder::damage`] names what was wrong.
//! - Channels and sampling rate are fixed by the first audio frame. A later
//!   frame with another channel count is converted; a frame at another
//!   rate is skipped as junk.
//! - Tags are never decoded as audio: ID3v2 (at the start or anywhere
//!   between frames), ID3v1 and APEv2 at the end, and the Xing/Info or
//!   VBRI information frame.
//! - Gapless: with a LAME tag the encoder delay plus the 529-sample decoder
//!   delay is trimmed from the start and the padding minus 529 from the end.
//! - Nothing here reads a clock, touches a file or spawns a thread.

#![deny(clippy::print_stdout, clippy::print_stderr)]
// Signal processing converts between sample counts, table indices and
// floating-point values on nearly every line, and names its variables the
// way the standard does. These are allowed crate-wide rather than
// annotated at each use.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::unreadable_literal,
    clippy::excessive_precision,
    clippy::suboptimal_flops,
    clippy::needless_range_loop,
    clippy::float_cmp
)]
// Format and tag names (ID3v2, APEv2, MPEG-2.5) are names, not code.
#![allow(clippy::doc_markdown)]

mod bits;
mod error;
mod frame;
mod header;
mod huffman;
mod layer3;
mod reader;
mod synth;
mod tables;
mod tables_data;
mod tags;

pub use error::Mp3Error;
pub use frame::{FrameDecoder, MAX_FRAME_BYTES};
pub use header::{ChannelMode, FrameHeader, MpegVersion};
pub use reader::{Mp3Info, Mp3Reader};

/// A whole decoded stream.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// Stream properties.
    pub info: Mp3Info,
    /// Interleaved samples (full scale ±1, not clamped), `info.channels` per PCM frame.
    pub samples: Vec<f32>,
}

/// Decodes a complete MP3 file held in memory, refusing one of more than
/// `max_samples` samples (PCM frames times channels).
///
/// # Errors
///
/// The errors of [`Mp3Reader::new`], and [`Mp3Error::TooLong`] past the
/// limit; damaged frames are concealed.
pub fn decode_limited(bytes: &[u8], max_samples: usize) -> Result<Decoded, Mp3Error> {
    let mut reader = Mp3Reader::new(std::io::Cursor::new(bytes))?;
    let info = *reader.info();
    let channels = usize::from(info.channels);
    let too_long = Mp3Error::TooLong { limit: max_samples };
    let stated = usize::try_from(info.total_frames.unwrap_or(0))
        .unwrap_or(usize::MAX)
        .saturating_mul(channels);
    if stated > max_samples {
        return Err(too_long);
    }
    // The stated length sizes the buffer only up to a fixed amount; past
    // that the buffer grows with what is really decoded.
    let mut samples = Vec::with_capacity(stated.min(RESERVE_SAMPLES));
    let mut chunk = vec![0.0f32; 4608 * channels];
    loop {
        let frames = reader.read(&mut chunk)?;
        if frames == 0 {
            break;
        }
        if samples.len() + frames * channels > max_samples {
            return Err(too_long);
        }
        samples.extend_from_slice(&chunk[..frames * channels]);
    }
    Ok(Decoded { info, samples })
}

/// The most samples [`decode`] returns: 2^27 (512 MiB of `f32`, about 23
/// minutes of 48 kHz stereo). Longer streams are read with an
/// [`Mp3Reader`], or decoded whole with [`decode_limited`].
pub const MAX_DECODE_SAMPLES: usize = 1 << 27;

/// The most samples whole-stream decoding reserves up front from the
/// stream's stated length.
const RESERVE_SAMPLES: usize = 1 << 20;

/// Decodes a complete MP3 file held in memory, up to
/// [`MAX_DECODE_SAMPLES`] samples.
///
/// # Errors
///
/// The errors of [`Mp3Reader::new`], and [`Mp3Error::TooLong`] past the
/// limit; damaged frames are concealed.
pub fn decode(bytes: &[u8]) -> Result<Decoded, Mp3Error> {
    decode_limited(bytes, MAX_DECODE_SAMPLES)
}
