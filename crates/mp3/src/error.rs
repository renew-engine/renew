//! The crate's error type.

use core::fmt;

/// Everything that can go wrong while reading or decoding Layer III audio.
///
/// Variants that describe damage inside a frame (`ReservoirUnderflow`,
/// `CrcMismatch`, `MainDataOverrun`, `ForbiddenBlockType`,
/// `ForbiddenHuffmanTable`, `HuffmanOverrun`, `BigValuesTooLarge`) are not
/// returned by the decoding calls: the damaged part is concealed so the
/// timeline stays exact, and the cause is reported by
/// [`FrameDecoder::damage`](crate::FrameDecoder::damage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mp3Error {
    /// The underlying reader failed.
    Io {
        /// The kind of the I/O error.
        kind: std::io::ErrorKind,
    },
    /// No Layer III frame was found in the stream.
    NoAudioFrames {
        /// Bytes searched before giving up.
        searched: u64,
    },
    /// The stream is MPEG audio of a layer this crate does not decode.
    UnsupportedLayer {
        /// The layer found: 1 or 2.
        layer: u8,
    },
    /// The four bytes given to the frame decoder are not a Layer III header.
    NotAFrameHeader {
        /// The bytes that were offered as a header.
        bytes: [u8; 4],
    },
    /// The frame is shorter than its header and side information say.
    FrameTruncated {
        /// Bytes the frame needs.
        needed: usize,
        /// Bytes that were available.
        got: usize,
    },
    /// A free-format frame is longer than the decoder accepts.
    FrameTooLarge {
        /// The frame length in bytes.
        bytes: usize,
        /// The largest accepted frame length in bytes.
        max: usize,
    },
    /// The output buffer cannot hold one decoded frame.
    OutputTooSmall {
        /// Samples (frames times channels) one frame needs.
        needed: usize,
        /// Samples the buffer holds.
        got: usize,
    },
    /// Decoding the whole stream into memory would pass the limit asked
    /// for (see [`decode_limited`](crate::decode_limited)); a stream this
    /// long is meant to be read with an [`Mp3Reader`](crate::Mp3Reader).
    TooLong {
        /// The limit, in samples (PCM frames times channels).
        limit: usize,
    },
    /// The frame needs more bit-reservoir bytes than earlier frames
    /// provided (the first frame after a cut or after damage).
    ReservoirUnderflow {
        /// Bytes `main_data_begin` points back.
        needed: u16,
        /// Bytes held from earlier frames.
        available: u16,
    },
    /// The frame's CRC does not match its header and side information.
    CrcMismatch {
        /// The CRC stored in the frame.
        stored: u16,
        /// The CRC computed over the frame.
        computed: u16,
    },
    /// A granule's `part2_3_length` reaches past the frame's main data.
    MainDataOverrun {
        /// Granule index in the frame.
        granule: u8,
        /// Channel index.
        channel: u8,
        /// Bit position the granule claims to end at.
        end_bit: u32,
        /// Bits of main data available.
        available_bits: u32,
    },
    /// Window switching is on with block type 0, which the standard forbids.
    ForbiddenBlockType {
        /// Granule index in the frame.
        granule: u8,
        /// Channel index.
        channel: u8,
    },
    /// A region selects Huffman table 4 or 14, which do not exist.
    ForbiddenHuffmanTable {
        /// Granule index in the frame.
        granule: u8,
        /// Channel index.
        channel: u8,
        /// The table number selected.
        table: u8,
    },
    /// The big-value Huffman codes run past the granule's `part2_3_length`.
    HuffmanOverrun {
        /// Granule index in the frame.
        granule: u8,
        /// Channel index.
        channel: u8,
    },
    /// `big_values` exceeds 288, the most that fits in 576 lines.
    BigValuesTooLarge {
        /// Granule index in the frame.
        granule: u8,
        /// Channel index.
        channel: u8,
        /// The value in the side information.
        big_values: u16,
    },
}

impl fmt::Display for Mp3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Io { kind } => write!(f, "reading the stream failed: {kind}"),
            Self::NoAudioFrames { searched } => {
                write!(f, "no MPEG Layer III frame found in {searched} bytes")
            }
            Self::UnsupportedLayer { layer } => {
                write!(
                    f,
                    "the stream is MPEG audio Layer {layer}; only Layer III is decoded"
                )
            }
            Self::NotAFrameHeader { bytes } => {
                write!(f, "bytes {bytes:02x?} are not a Layer III frame header")
            }
            Self::FrameTruncated { needed, got } => {
                write!(f, "frame needs {needed} bytes but only {got} are present")
            }
            Self::FrameTooLarge { bytes, max } => {
                write!(f, "frame of {bytes} bytes exceeds the {max}-byte limit")
            }
            Self::OutputTooSmall { needed, got } => {
                write!(f, "output holds {got} samples but one frame needs {needed}")
            }
            Self::TooLong { limit } => write!(
                f,
                "the stream decodes to more than {limit} samples; read it as a stream instead"
            ),
            Self::ReservoirUnderflow { needed, available } => write!(
                f,
                "frame reaches {needed} bytes back into the bit reservoir but only {available} are held"
            ),
            Self::CrcMismatch { stored, computed } => {
                write!(
                    f,
                    "frame CRC {stored:04x} does not match computed {computed:04x}"
                )
            }
            Self::MainDataOverrun {
                granule,
                channel,
                end_bit,
                available_bits,
            } => write!(
                f,
                "granule {granule} channel {channel} ends at bit {end_bit} of {available_bits} bits of main data"
            ),
            Self::ForbiddenBlockType { granule, channel } => write!(
                f,
                "granule {granule} channel {channel} switches windows with the forbidden block type 0"
            ),
            Self::ForbiddenHuffmanTable {
                granule,
                channel,
                table,
            } => write!(
                f,
                "granule {granule} channel {channel} selects Huffman table {table}, which does not exist"
            ),
            Self::HuffmanOverrun { granule, channel } => write!(
                f,
                "granule {granule} channel {channel}: Huffman codes run past part2_3_length"
            ),
            Self::BigValuesTooLarge {
                granule,
                channel,
                big_values,
            } => write!(
                f,
                "granule {granule} channel {channel}: big_values {big_values} exceeds 288"
            ),
        }
    }
}

impl std::error::Error for Mp3Error {}

impl From<std::io::Error> for Mp3Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io { kind: error.kind() }
    }
}

#[test]
fn diagnostics_name_the_bad_value_and_the_limit_or_location() {
    use Mp3Error::*;
    let io = Mp3Error::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
    assert_eq!(
        io,
        Io {
            kind: std::io::ErrorKind::BrokenPipe
        }
    );
    for (error, detail) in [
        (io, "reading the stream failed"),
        (NoAudioFrames { searched: 9123 }, "9123 bytes"),
        (UnsupportedLayer { layer: 2 }, "Layer 2"),
        (
            NotAFrameHeader {
                bytes: [0xff, 0xf1, 0x04, 0],
            },
            "[ff, f1, 04, 00]",
        ),
        (
            FrameTruncated {
                needed: 37,
                got: 13,
            },
            "37 bytes but only 13",
        ),
        (
            FrameTooLarge {
                bytes: 512,
                max: 256,
            },
            "512 bytes exceeds the 256",
        ),
        (
            OutputTooSmall {
                needed: 1152,
                got: 8,
            },
            "8 samples but one frame needs 1152",
        ),
        (TooLong { limit: 1500 }, "1500 samples"),
        (
            ReservoirUnderflow {
                needed: 64,
                available: 2,
            },
            "64 bytes back into the bit reservoir but only 2",
        ),
        (
            CrcMismatch {
                stored: 0x1234,
                computed: 0xcafe,
            },
            "1234 does not match computed cafe",
        ),
        (
            MainDataOverrun {
                granule: 1,
                channel: 0,
                end_bit: 90,
                available_bits: 32,
            },
            "granule 1 channel 0 ends at bit 90 of 32",
        ),
        (
            ForbiddenBlockType {
                granule: 0,
                channel: 1,
            },
            "granule 0 channel 1 switches windows",
        ),
        (
            ForbiddenHuffmanTable {
                granule: 1,
                channel: 0,
                table: 14,
            },
            "granule 1 channel 0 selects Huffman table 14",
        ),
        (
            HuffmanOverrun {
                granule: 0,
                channel: 1,
            },
            "granule 0 channel 1: Huffman codes",
        ),
        (
            BigValuesTooLarge {
                granule: 1,
                channel: 1,
                big_values: 405,
            },
            "granule 1 channel 1: big_values 405",
        ),
    ] {
        assert!(error.to_string().contains(detail), "{error}");
    }
}
