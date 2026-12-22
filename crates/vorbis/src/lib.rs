//! Ogg container and Vorbis audio decoding, written from the Vorbis I
//! specification and RFC 3533.
//!
//! [`VorbisReader`] opens an Ogg Vorbis stream from any `Read + Seek`
//! source (a file, or `std::io::Cursor` over bytes in memory), reports
//! its format, tags and exact length, decodes it into caller buffers as
//! interleaved `f32` frames and seeks to any frame. [`decode`] does the
//! whole stream at once. [`PacketDecoder`] is the codec on its own, for
//! Vorbis carried in another container, and [`ogg`] the container on its
//! own.
//!
//! # Contract
//!
//! - **Every input is hostile.** Nothing a stream contains can make the
//!   decoder panic, loop without end, or allocate without bound: header
//!   fields are checked against the specification, every count is
//!   checked against the bytes present, codebooks share a fixed budget
//!   ([`MAX_CODEBOOK_ENTRIES`]) and packets are capped
//!   ([`MAX_PACKET_BYTES`]).
//! - **Damage is not an error.** A page that fails its checksum is
//!   skipped and the reader resynchronises on the next page; a packet
//!   whose pages were lost is dropped; a packet that ends early decodes
//!   as the specification says (silence where data is missing). Errors
//!   are reserved for streams that cannot be decoded at all and for
//!   failures of the byte source.
//! - **Exact length.** Granule positions decide how many frames a stream
//!   has: samples a stream marks for trimming at its start or end are
//!   never returned, so a file decodes to the clip that was encoded.
//! - **Sample-exact seeking.** [`VorbisReader::seek`] bisects over pages
//!   to a point before the target, primes the decoder and discards up to
//!   the target, so the frames after a seek are the frames a decode from
//!   the start would give at that position.
//! - **No allocation per packet.** All decoding memory is sized when a
//!   stream is opened.
//! - **No clocks, files or threads.** The caller supplies the bytes.
//!
//! Channels come in the Vorbis order: 1 mono; 2 left, right; 3 left,
//! centre, right; 4 front left, front right, rear left, rear right;
//! 5 front left, centre, front right, rear left, rear right; 6 as 5 plus
//! LFE; 7 front left, centre, front right, side left, side right, rear
//! centre, LFE; 8 front left, centre, front right, side left, side right,
//! rear left, rear right, LFE.

#![deny(clippy::print_stdout, clippy::print_stderr)]
// Signal processing converts between sample counts, table indices and
// floating-point values on nearly every line.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::suboptimal_flops
)]

mod bits;
mod codebook;
mod decoder;
mod error;
mod floor;
mod header;
mod mdct;
pub mod ogg;
mod reader;
mod residue;
mod tables;
#[cfg(test)]
mod testutil;

pub use decoder::PacketDecoder;
pub use error::{Header, VorbisError};
pub use header::{Comments, MAX_CODEBOOK_ENTRIES, VorbisInfo};
pub use ogg::MAX_PACKET_BYTES;
pub use reader::{MAX_TAIL_SCAN_BYTES, VorbisReader};

/// A whole stream decoded into memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// What the identification header says.
    pub info: VorbisInfo,
    /// The comment header.
    pub comments: Comments,
    /// Interleaved samples, `info.channels` per frame.
    pub samples: Vec<f32>,
}

/// Decode a whole Ogg Vorbis stream held in memory, refusing one of more
/// than `max_samples` samples (frames times channels).
///
/// # Errors
///
/// As [`VorbisReader::new`], and [`VorbisError::TooLong`] past the limit.
pub fn decode_limited(bytes: &[u8], max_samples: usize) -> Result<Decoded, VorbisError> {
    let mut reader = VorbisReader::new(std::io::Cursor::new(bytes))?;
    let channels = usize::from(reader.info().channels);
    let too_long = VorbisError::TooLong { limit: max_samples };
    let stated = usize::try_from(reader.total_frames().unwrap_or(0))
        .unwrap_or(usize::MAX)
        .saturating_mul(channels);
    if stated > max_samples {
        return Err(too_long);
    }
    // The stated length sizes the buffer only up to a fixed amount; past
    // that the buffer grows with what is really decoded.
    let mut samples = Vec::with_capacity(stated.min(RESERVE_SAMPLES));
    let mut block = vec![0.0_f32; 4096 * channels];
    loop {
        let frames = reader.read(&mut block)?;
        if frames == 0 {
            break;
        }
        if samples.len() + frames * channels > max_samples {
            return Err(too_long);
        }
        samples.extend_from_slice(&block[..frames * channels]);
    }
    Ok(Decoded {
        info: *reader.info(),
        comments: reader.comments().clone(),
        samples,
    })
}

/// The most samples [`decode`] returns: 2^27 (512 MiB of `f32`, about 23
/// minutes of 48 kHz stereo). Longer streams are read with a
/// [`VorbisReader`], or decoded whole with [`decode_limited`].
pub const MAX_DECODE_SAMPLES: usize = 1 << 27;

/// The most samples whole-stream decoding reserves up front from the
/// stream's stated length.
const RESERVE_SAMPLES: usize = 1 << 20;

/// Decode a whole Ogg Vorbis stream held in memory, up to
/// [`MAX_DECODE_SAMPLES`] samples.
///
/// # Errors
///
/// As [`VorbisReader::new`], and [`VorbisError::TooLong`] past the limit;
/// damage inside the audio is not an error.
pub fn decode(bytes: &[u8]) -> Result<Decoded, VorbisError> {
    decode_limited(bytes, MAX_DECODE_SAMPLES)
}
