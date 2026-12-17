//! A JPEG decoder that answers for every byte string.
//!
//! [`decode`] turns the bytes of a file into pixels; [`read_info`] reads
//! only the headers. Nothing here touches the filesystem, reads a clock or
//! keeps state between calls.
//!
//! # What it reads
//!
//! Baseline, extended-sequential and progressive DCT with Huffman coding, at
//! 8-bit precision and — for the extended and progressive processes — at
//! 12 bits, returned as 16-bit samples; one, three or four components (greyscale, YCbCr, RGB,
//! and CMYK or YCCK as Adobe writes them); every sampling factor from one to
//! four in each direction, with chroma brought up to full size by linear
//! interpolation; restart intervals; JFIF density and Exif orientation and
//! resolution.
//!
//! # What it refuses
//!
//! Arithmetic coding, lossless and hierarchical processes and 16-bit
//! precision are refused by name ([`Error::UnsupportedCoding`],
//! [`Error::UnsupportedPrecision`]). Structural damage — a segment that
//! overruns the file, a table that cannot be a prefix code, a scan naming a
//! component the frame does not have — is an [`Error`], never a panic.
//!
//! # Damaged and truncated files
//!
//! Once the frame header and one scan have been read, missing or corrupt
//! entropy-coded data does not fail the decode: what is there is decoded,
//! the rest is left at mid-grey (or at the coarser quality an interrupted
//! progressive file had reached), and [`Decoded::truncated`] or
//! [`Decoded::damaged`] says so. [`Options::strict`] turns both into
//! errors.
//!
//! # Limits
//!
//! [`Limits`] caps the dimensions and the working memory before anything is
//! allocated, so a few bytes of header cannot ask for gigabytes, and caps
//! the entropy-decoding work of all scans together
//! ([`Limits::max_passes`]), so a few bytes per scan cannot ask for minutes
//! of CPU time. Every block a scan visits is charged, whatever its band, so
//! decode time is at most a small multiple (about two) of the time
//! `max_passes` full passes over the largest frame the limits admit take,
//! whatever the number or shape of the scans.

#![deny(clippy::print_stdout, clippy::print_stderr)]
// Pixel and bit arithmetic narrows on purpose and after clamping; the
// alternative is a `try_from` on every sample.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_lossless
)]
// Colour and geometry are written in their own letters (r, g, b, x, y, u,
// v), and a row of pixels is clearer as `chunks_exact(4)` beside its
// neighbours than as a tuple of array references.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::chunks_exact_to_as_chunks
)]

mod bits;
#[cfg(test)]
mod build;
mod decode;
mod idct;
mod meta;
#[cfg(test)]
mod tests;

pub use decode::{decode, decode_with, read_info};

/// Caps applied before any allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The widest image accepted, in pixels.
    pub max_width: u32,
    /// The tallest image accepted, in pixels.
    pub max_height: u32,
    /// The most working memory a decode may use, in bytes: coefficients,
    /// sample planes and the output together.
    pub max_bytes: usize,
    /// The most entropy-decoding work all scans together may do, counted in
    /// passes over the frame.
    ///
    /// A scan is charged, for every block it covers, the coefficients of
    /// its spectral band plus 64 for visiting the block at all: a block an
    /// end-of-band run passes over still costs the loop, and a refinement
    /// touches the block's memory either way. A pass is every block of
    /// every component visited with the full band, 128 units per block. A
    /// baseline file costs one pass and the usual progressive scripts three
    /// to five (five at most among 246 real files); a file of
    /// one-coefficient scans gets about 31 of them per 16 passes. A scan
    /// that would go past the budget is not decoded: decoding stops there
    /// and the result is flagged [`Decoded::damaged`] (an error in strict
    /// mode). This is what bounds decode time per input byte: measured on a
    /// busy desktop, the worst scan shapes at the default 16 passes take
    /// under 0.5 s for a 4096 × 4096 grey frame and 4–9 s for a
    /// 16384 × 16384 one (with `max_bytes` raised to 1 GiB). Zero decodes
    /// no scan at all.
    pub max_passes: u32,
}

impl Default for Limits {
    /// 16384 × 16384 pixels, 512 MiB and 16 passes.
    fn default() -> Self {
        Self {
            max_width: 16384,
            max_height: 16384,
            max_bytes: 512 << 20,
            max_passes: 16,
        }
    }
}

/// How to decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Dimension and memory caps.
    pub limits: Limits,
    /// Fail with [`Error::Truncated`] or [`Error::Damaged`] instead of
    /// returning a partial picture.
    pub strict: bool,
}

/// The shape of [`Decoded::pixels`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Layout {
    /// One byte per pixel.
    Gray8,
    /// Three bytes per pixel: red, green, blue.
    Rgb8,
    /// One 16-bit sample per pixel, little-endian: a 12-bit file's samples
    /// widened to the full 16-bit range.
    Gray16,
    /// Three 16-bit samples per pixel, little-endian: red, green, blue.
    Rgb16,
}

impl Layout {
    /// Samples per pixel.
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Gray8 | Self::Gray16 => 1,
            Self::Rgb8 | Self::Rgb16 => 3,
        }
    }

    /// Bytes per sample: one, or two for the 16-bit layouts.
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Gray8 | Self::Rgb8 => 1,
            Self::Gray16 | Self::Rgb16 => 2,
        }
    }
}

/// Which DCT process the file uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coding {
    /// Baseline sequential (SOF0).
    Baseline,
    /// Extended sequential (SOF1).
    ExtendedSequential,
    /// Progressive (SOF2).
    Progressive,
}

/// The colour model the samples were stored in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceColor {
    /// One luminance component.
    Gray,
    /// Luma and two chroma components (the usual case).
    YCbCr,
    /// Red, green and blue stored directly.
    Rgb,
    /// Four inks.
    Cmyk,
    /// Four inks with the first three stored as luma and chroma.
    Ycck,
}

/// The unit of a [`Density`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DensityUnit {
    /// No unit: the two numbers give only the pixel aspect ratio.
    Aspect,
    /// Pixels per inch.
    PerInch,
    /// Pixels per centimetre.
    PerCentimetre,
}

/// Pixel density as the file states it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Density {
    /// Horizontal density in `unit`.
    pub x: f32,
    /// Vertical density in `unit`.
    pub y: f32,
    /// What the numbers count.
    pub unit: DensityUnit,
}

/// What the headers say about a file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// Stored components: 1, 3 or 4.
    pub components: u8,
    /// Bits per sample in the file: 8 or 12.
    pub precision: u8,
    /// The DCT process.
    pub coding: Coding,
    /// The stored colour model.
    pub color: SourceColor,
    /// Horizontal and vertical sampling factor of each component; unused
    /// entries are `(0, 0)`.
    pub sampling: [(u8, u8); 4],
    /// Exif orientation, 1 to 8, where 1 is upright. The pixels are returned
    /// as stored; applying this is the caller's choice.
    pub orientation: Option<u8>,
    /// Pixel density from JFIF, or from Exif when JFIF gives none.
    pub density: Option<Density>,
    /// MCUs between restart markers as last defined before the first scan,
    /// zero when restarts are off.
    pub restart_interval: u16,
}

/// A decoded picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// What the headers said.
    pub info: Info,
    /// The shape of `pixels`.
    pub layout: Layout,
    /// `info.width * info.height * layout.channels() *
    /// layout.bytes_per_sample()` bytes, top row first.
    pub pixels: Vec<u8>,
    /// The file ended before its end-of-image marker; part of the picture
    /// may be missing or coarse.
    pub truncated: bool,
    /// Entropy-coded data was corrupt somewhere, or the scans went past
    /// [`Limits::max_passes`] and the rest were not decoded; part of the
    /// picture is wrong or coarse.
    pub damaged: bool,
}

/// Why a file could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes do not start with a start-of-image marker.
    NotAJpeg,
    /// The file ended before there was anything to decode, or (strict mode)
    /// before its end-of-image marker.
    Truncated {
        /// The offset at which more bytes were needed.
        at: usize,
    },
    /// A marker segment whose length or contents are impossible.
    BadSegment {
        /// The marker code (the byte after `FF`).
        marker: u8,
        /// The offset of the segment's length field.
        at: usize,
    },
    /// A coding process this decoder does not implement: lossless,
    /// hierarchical or arithmetic.
    UnsupportedCoding {
        /// The start-of-frame marker code.
        marker: u8,
    },
    /// A sample precision this decoder does not read: 16 bits, or 12 bits
    /// in a baseline frame.
    UnsupportedPrecision {
        /// The precision the frame declared.
        bits: u8,
    },
    /// A frame header with an impossible field.
    BadFrame {
        /// Which field.
        what: &'static str,
    },
    /// A second frame header.
    DuplicateFrame,
    /// A quantisation table definition that is malformed.
    BadQuantTable {
        /// The offset of the segment's length field.
        at: usize,
    },
    /// A Huffman table definition that is malformed or not a prefix code.
    BadHuffmanTable {
        /// The offset of the segment's length field.
        at: usize,
    },
    /// A scan header with an impossible field.
    BadScan {
        /// Which field.
        what: &'static str,
    },
    /// A component uses a quantisation table that was never defined.
    MissingQuantTable {
        /// The table slot, 0 to 3.
        table: u8,
    },
    /// A scan uses a Huffman table that was never defined.
    MissingHuffmanTable {
        /// The table slot, 0 to 3.
        table: u8,
        /// Whether it is an AC table (otherwise DC).
        ac: bool,
    },
    /// A scan appeared before any frame header.
    ScanBeforeFrame,
    /// The file ended (or reached its end marker) without a frame and a
    /// scan.
    NoImageData,
    /// A width or height of zero.
    ZeroExtent {
        /// The declared width.
        width: u32,
        /// The declared height.
        height: u32,
    },
    /// The image is past the caller's [`Limits`], or a buffer the limits
    /// admit could not be allocated.
    LimitExceeded {
        /// The declared width.
        width: u32,
        /// The declared height.
        height: u32,
        /// The working memory the decode would need, in bytes.
        bytes: u64,
    },
    /// Strict mode only: entropy-coded data was corrupt, or the scans went
    /// past [`Limits::max_passes`].
    Damaged {
        /// The offset of the scan in which the damage was found.
        at: usize,
    },
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotAJpeg => write!(
                f,
                "the bytes do not start with a JPEG start-of-image marker"
            ),
            Self::Truncated { at } => write!(
                f,
                "the file ends at byte {at}, before its image data is complete"
            ),
            Self::BadSegment { marker, at } => {
                write!(f, "the FF{marker:02X} segment at byte {at} is malformed")
            }
            Self::UnsupportedCoding { marker } => write!(
                f,
                "frame type FF{marker:02X} (lossless, hierarchical or arithmetic coding) is not supported"
            ),
            Self::UnsupportedPrecision { bits } => {
                write!(
                    f,
                    "{bits}-bit samples are not supported in this kind of frame"
                )
            }
            Self::BadFrame { what } => write!(f, "the frame header is invalid: {what}"),
            Self::DuplicateFrame => write!(f, "the file has more than one frame header"),
            Self::BadQuantTable { at } => {
                write!(f, "the quantisation table at byte {at} is malformed")
            }
            Self::BadHuffmanTable { at } => {
                write!(f, "the Huffman table at byte {at} is malformed")
            }
            Self::BadScan { what } => write!(f, "a scan header is invalid: {what}"),
            Self::MissingQuantTable { table } => {
                write!(f, "quantisation table {table} is used but never defined")
            }
            Self::MissingHuffmanTable { table, ac } => write!(
                f,
                "{} Huffman table {table} is used but never defined",
                if *ac { "AC" } else { "DC" }
            ),
            Self::ScanBeforeFrame => write!(f, "a scan appears before any frame header"),
            Self::NoImageData => write!(f, "the file holds no frame and scan to decode"),
            Self::ZeroExtent { width, height } => {
                write!(f, "an image of {width}x{height} has no pixels")
            }
            Self::LimitExceeded {
                width,
                height,
                bytes,
            } => write!(
                f,
                "an image of {width}x{height} needing {bytes} bytes is past the decode limits"
            ),
            Self::Damaged { at } => {
                write!(
                    f,
                    "the entropy-coded data of the scan at byte {at} is corrupt"
                )
            }
        }
    }
}

impl std::error::Error for Error {}
