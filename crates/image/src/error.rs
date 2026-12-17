//! The one error type of the crate.

use crate::{FileFormat, PixelFormat};

/// Why an image could not be decoded, encoded or processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes match no file format this crate reads.
    UnknownFormat,
    /// The file ended in the middle of something.
    Truncated {
        /// The format being read.
        format: FileFormat,
        /// The offset at which more bytes were needed.
        at: usize,
    },
    /// A field of the file holds a value the format does not allow.
    Malformed {
        /// The format being read.
        format: FileFormat,
        /// Which field or structure.
        what: &'static str,
    },
    /// The file is valid but uses a feature this crate does not implement.
    Unsupported {
        /// The format being read.
        format: FileFormat,
        /// Which feature.
        what: &'static str,
    },
    /// A width or height of zero.
    ZeroExtent {
        /// The width asked for.
        width: u32,
        /// The height asked for.
        height: u32,
    },
    /// An image past the decode limits, past what a format's header can
    /// state, past what this machine can address, or larger than the
    /// system would allocate.
    TooLarge {
        /// The width asked for.
        width: u32,
        /// The height asked for.
        height: u32,
    },
    /// A pixel buffer whose length does not match its dimensions.
    DataLength {
        /// What the dimensions and format require, in bytes.
        expected: usize,
        /// What arrived.
        found: usize,
    },
    /// A rectangle that does not lie inside the image.
    OutOfBounds,
    /// Images that must share dimensions do not.
    SizeMismatch,
    /// The operation does not accept this pixel format.
    PixelFormat {
        /// The format that was passed.
        format: PixelFormat,
        /// The operation that refused it.
        operation: &'static str,
    },
    /// The rectangles do not fit in the largest atlas allowed.
    AtlasFull,
    /// A PNG could not be read.
    Png(renew_png::decode::DecodeError),
    /// A PNG could not be written.
    PngEncode(renew_png::EncodeError),
    /// A JPEG could not be read.
    Jpeg(renew_jpeg::Error),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownFormat => write!(f, "the bytes are not in any supported image format"),
            Self::Truncated { format, at } => {
                write!(
                    f,
                    "the {format:?} file ends at byte {at}, in the middle of its data"
                )
            }
            Self::Malformed { format, what } => {
                write!(f, "the {format:?} file is malformed: {what}")
            }
            Self::Unsupported { format, what } => {
                write!(f, "the {format:?} file uses an unsupported feature: {what}")
            }
            Self::ZeroExtent { width, height } => {
                write!(f, "an image of {width}x{height} has no pixels")
            }
            Self::TooLarge { width, height } => {
                write!(
                    f,
                    "an image of {width}x{height} is past the size limits or the memory available"
                )
            }
            Self::DataLength { expected, found } => {
                write!(
                    f,
                    "the dimensions need {expected} bytes and {found} arrived"
                )
            }
            Self::OutOfBounds => write!(f, "the rectangle does not lie inside the image"),
            Self::SizeMismatch => write!(f, "the images do not share dimensions"),
            Self::PixelFormat { format, operation } => {
                write!(f, "{operation} does not accept {format:?} images")
            }
            Self::AtlasFull => write!(f, "the rectangles do not fit in the largest atlas allowed"),
            Self::Png(cause) => write!(f, "the PNG could not be read: {cause:?}"),
            Self::PngEncode(cause) => write!(f, "the PNG could not be written: {cause}"),
            Self::Jpeg(cause) => write!(f, "the JPEG could not be read: {cause}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<renew_png::decode::DecodeError> for Error {
    fn from(cause: renew_png::decode::DecodeError) -> Self {
        Self::Png(cause)
    }
}

impl From<renew_png::EncodeError> for Error {
    fn from(cause: renew_png::EncodeError) -> Self {
        Self::PngEncode(cause)
    }
}

impl From<renew_jpeg::Error> for Error {
    fn from(cause: renew_jpeg::Error) -> Self {
        Self::Jpeg(cause)
    }
}
