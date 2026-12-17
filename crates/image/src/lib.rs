//! Images in memory: decoding, encoding, conversion, resizing and mip
//! chains.
//!
//! One type, [`Image`], holds pixels in one of six [`PixelFormat`]s with an
//! sRGB flag. Around it:
//!
//! - **Decoding by content** — [`decode`] sniffs the bytes and reads PNG,
//!   JPEG, WebP, TGA, BMP, Radiance HDR, `OpenEXR`, QOI, DDS and KTX2. Every decoder
//!   validates its input exhaustively: malformed bytes are a named
//!   [`Error`], never a panic, and [`Limits`] caps what a header may ask
//!   for before anything is allocated.
//! - **Encoding** — [`encode_png`], [`encode_tga`], [`encode_bmp`],
//!   [`encode_hdr`], [`encode_exr`], [`encode_qoi`], and
//!   [`texture::encode_dds`].
//! - **Operations** — [`ops`]: format and transfer-curve conversion,
//!   premultiplication, flips, turns, crops, resizing in linear light, mip
//!   chains, channel packing, normal maps from height, cube maps and
//!   spherical harmonics.
//! - **Atlases** — [`atlas`]: a skyline rectangle packer with padding and
//!   edge extrusion.
//! - **Textures** — [`texture`]: mip chains, array layers, cube faces and
//!   block-compressed data as the GPU wants them; [`bc`] compresses to BC1,
//!   BC3, BC4 and BC5.
//!
//! Nothing here touches the filesystem, reads a clock or keeps state
//! between calls: bytes in, pixels or bytes out.
//!
//! # Conventions
//!
//! Rows run top to bottom. Sixteen-bit and float channels are
//! little-endian in every byte buffer. Float images are linear light;
//! integer images say which they are with [`Image::is_srgb`]. Alpha is
//! straight (not premultiplied) unless a caller premultiplies it.

#![deny(clippy::print_stdout, clippy::print_stderr)]
// Pixel arithmetic narrows on purpose and after clamping; the alternative
// is a `try_from` on every sample.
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

pub mod atlas;
pub mod bc;
mod codec;
mod error;
mod image;
pub mod ops;
pub mod texture;

pub use codec::bmp::encode_bmp;
pub use codec::exr::encode_exr;
pub use codec::hdr::encode_hdr;
pub use codec::qoi::encode_qoi;
pub use codec::tga::encode_tga;
pub use codec::{
    DecodeOptions, Decoded, FileFormat, Limits, decode, decode_with, encode_png, sniff,
};
pub use error::Error;
pub use image::{Image, ImageView, PixelFormat};
