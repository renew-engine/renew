//! Why a stream could not be read.

use core::fmt;

/// One of the three Vorbis header packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Header {
    /// The identification header (packet type 1).
    Identification,
    /// The comment header (packet type 3).
    Comment,
    /// The setup header (packet type 5).
    Setup,
}

impl fmt::Display for Header {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Identification => "identification header",
            Self::Comment => "comment header",
            Self::Setup => "setup header",
        })
    }
}

/// Why an Ogg Vorbis stream could not be opened, read or positioned.
///
/// Damage inside the audio data is not an error: a page that fails its
/// checksum is skipped and a packet that cannot be decoded is treated
/// the way the specification says (ignored, or decoded as silence), so
/// playback continues. Errors are reserved for what stops a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VorbisError {
    /// The byte source failed.
    Io {
        /// What kind of failure the source reported.
        kind: std::io::ErrorKind,
    },
    /// No Ogg page was found where the stream should start.
    NotOgg,
    /// The Ogg stream holds no logical stream that begins with a Vorbis
    /// identification header.
    NoVorbisStream,
    /// The stream ended before this header was complete.
    MissingHeader {
        /// The header that was expected.
        header: Header,
    },
    /// A header packet lacks its packet type or `vorbis` signature.
    BadSignature {
        /// The header that was expected.
        header: Header,
    },
    /// The packet ended inside a header field.
    HeaderTruncated {
        /// The header being read.
        header: Header,
    },
    /// A header's closing framing bit is not set.
    FramingBit {
        /// The header being read.
        header: Header,
    },
    /// A Vorbis version other than 0.
    UnsupportedVersion {
        /// The version declared.
        version: u32,
    },
    /// The identification header declares no channels.
    NoChannels,
    /// The identification header declares a sample rate of zero.
    ZeroSampleRate,
    /// Block sizes outside 64..=8192, or a short block longer than the
    /// long one.
    BlockSizes {
        /// The short block size declared.
        short: u32,
        /// The long block size declared.
        long: u32,
    },
    /// A codebook does not open with the sync pattern `BCV`.
    CodebookSync {
        /// The codebook's index in the setup header.
        book: u16,
    },
    /// A codebook's declared structure is not decodable.
    InvalidCodebook {
        /// The codebook's index in the setup header.
        book: u16,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A time-domain transform placeholder that is not zero.
    TimeDomainTransform,
    /// A floor configuration that is not decodable.
    InvalidFloor {
        /// The floor's index in the setup header.
        floor: u8,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A residue configuration that is not decodable.
    InvalidResidue {
        /// The residue's index in the setup header.
        residue: u8,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A channel mapping that is not decodable.
    InvalidMapping {
        /// The mapping's index in the setup header.
        mapping: u8,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A mode that is not decodable.
    InvalidMode {
        /// The mode's index in the setup header.
        mode: u8,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The setup header would need more table memory than the decoder
    /// allows ([`MAX_CODEBOOK_ENTRIES`](crate::MAX_CODEBOOK_ENTRIES)
    /// entries over all codebooks).
    SetupTooLarge,
    /// A header packet longer than
    /// [`MAX_PACKET_BYTES`](crate::MAX_PACKET_BYTES).
    PacketTooLarge,
    /// Decoding the whole stream into memory would pass the limit asked
    /// for (see [`decode_limited`](crate::decode_limited)); a stream this
    /// long is meant to be read with a [`VorbisReader`](crate::VorbisReader).
    TooLong {
        /// The limit, in samples (frames times channels).
        limit: usize,
    },
    /// The output buffer cannot hold one whole frame.
    OutputTooSmall {
        /// Samples one frame needs.
        needed: usize,
        /// Samples the buffer holds.
        got: usize,
    },
}

impl fmt::Display for VorbisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { kind } => write!(f, "the byte source failed: {kind}"),
            Self::NotOgg => write!(f, "no Ogg page at the start of the stream"),
            Self::NoVorbisStream => write!(f, "the Ogg stream carries no Vorbis audio"),
            Self::MissingHeader { header } => {
                write!(f, "the stream ends before the Vorbis {header}")
            }
            Self::BadSignature { header } => {
                write!(f, "the Vorbis {header} lacks its type and signature")
            }
            Self::HeaderTruncated { header } => {
                write!(f, "the Vorbis {header} ends inside a field")
            }
            Self::FramingBit { header } => {
                write!(f, "the Vorbis {header} has no framing bit")
            }
            Self::UnsupportedVersion { version } => {
                write!(f, "Vorbis version {version} is not Vorbis I")
            }
            Self::NoChannels => write!(f, "the stream declares no channels"),
            Self::ZeroSampleRate => write!(f, "the stream declares a sample rate of zero"),
            Self::BlockSizes { short, long } => {
                write!(f, "block sizes {short} and {long} are not legal")
            }
            Self::CodebookSync { book } => write!(f, "codebook {book} has no sync pattern"),
            Self::InvalidCodebook { book, reason } => write!(f, "codebook {book}: {reason}"),
            Self::TimeDomainTransform => {
                write!(f, "a time-domain transform placeholder is not zero")
            }
            Self::InvalidFloor { floor, reason } => write!(f, "floor {floor}: {reason}"),
            Self::InvalidResidue { residue, reason } => write!(f, "residue {residue}: {reason}"),
            Self::InvalidMapping { mapping, reason } => write!(f, "mapping {mapping}: {reason}"),
            Self::InvalidMode { mode, reason } => write!(f, "mode {mode}: {reason}"),
            Self::SetupTooLarge => {
                write!(f, "the setup header needs more table memory than allowed")
            }
            Self::PacketTooLarge => write!(f, "a header packet is longer than allowed"),
            Self::TooLong { limit } => write!(
                f,
                "the stream decodes to more than {limit} samples; read it as a stream instead"
            ),
            Self::OutputTooSmall { needed, got } => write!(
                f,
                "an output buffer of {got} samples cannot hold one frame of {needed}"
            ),
        }
    }
}

impl std::error::Error for VorbisError {}

impl From<std::io::Error> for VorbisError {
    fn from(error: std::io::Error) -> Self {
        Self::Io { kind: error.kind() }
    }
}

#[test]
fn diagnostics_locate_the_failed_header_or_field() {
    use VorbisError::*;
    let io = VorbisError::from(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
    assert_eq!(
        io,
        Io {
            kind: std::io::ErrorKind::UnexpectedEof
        }
    );
    for (error, detail) in [
        (io, "byte source"),
        (NotOgg, "no Ogg page"),
        (NoVorbisStream, "no Vorbis audio"),
        (
            MissingHeader {
                header: Header::Identification,
            },
            "before the Vorbis identification header",
        ),
        (
            BadSignature {
                header: Header::Comment,
            },
            "comment header lacks",
        ),
        (
            HeaderTruncated {
                header: Header::Setup,
            },
            "setup header ends",
        ),
        (
            FramingBit {
                header: Header::Comment,
            },
            "comment header has no framing bit",
        ),
        (UnsupportedVersion { version: 3 }, "version 3"),
        (NoChannels, "no channels"),
        (ZeroSampleRate, "rate of zero"),
        (
            BlockSizes {
                short: 16,
                long: 1024,
            },
            "16 and 1024",
        ),
        (CodebookSync { book: 4 }, "codebook 4"),
        (
            InvalidCodebook {
                book: 12,
                reason: "empty",
            },
            "codebook 12: empty",
        ),
        (TimeDomainTransform, "time-domain"),
        (
            InvalidFloor {
                floor: 5,
                reason: "missing book",
            },
            "floor 5: missing book",
        ),
        (
            InvalidResidue {
                residue: 7,
                reason: "missing book",
            },
            "residue 7: missing book",
        ),
        (
            InvalidMapping {
                mapping: 13,
                reason: "unknown type",
            },
            "mapping 13: unknown type",
        ),
        (
            InvalidMode {
                mode: 9,
                reason: "missing mapping",
            },
            "mode 9: missing mapping",
        ),
        (SetupTooLarge, "table memory"),
        (PacketTooLarge, "header packet"),
        (TooLong { limit: 1024 }, "1024 samples"),
        (
            OutputTooSmall { needed: 8, got: 4 },
            "4 samples cannot hold one frame of 8",
        ),
    ] {
        assert!(error.to_string().contains(detail), "{error}");
    }
}
