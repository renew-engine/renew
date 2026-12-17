//! The in-memory image and borrowed views of it.

use crate::Error;

/// How one pixel is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// One 8-bit channel.
    R8,
    /// Two 8-bit channels.
    Rg8,
    /// Four 8-bit channels: red, green, blue, alpha.
    Rgba8,
    /// One 16-bit channel, little-endian.
    R16,
    /// Four 16-bit channels, little-endian.
    Rgba16,
    /// Four 32-bit float channels, little-endian, always linear.
    Rgba32F,
}

impl PixelFormat {
    /// Channels per pixel.
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::R8 | Self::R16 => 1,
            Self::Rg8 => 2,
            Self::Rgba8 | Self::Rgba16 | Self::Rgba32F => 4,
        }
    }

    /// Bytes per channel.
    #[must_use]
    pub const fn bytes_per_channel(self) -> usize {
        match self {
            Self::R8 | Self::Rg8 | Self::Rgba8 => 1,
            Self::R16 | Self::Rgba16 => 2,
            Self::Rgba32F => 4,
        }
    }

    /// Bytes per pixel.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        self.channels() * self.bytes_per_channel()
    }

    /// Whether the channels are floating point.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::Rgba32F)
    }

    /// One pixel's stored channels as floats: integer formats normalised
    /// to 0..1, missing colour channels 0, missing alpha 1.
    #[inline]
    pub(crate) fn load(self, bytes: &[u8]) -> [f32; 4] {
        let wide = |at: usize| f32::from(u16::from_le_bytes([bytes[at], bytes[at + 1]])) / 65535.0;
        match self {
            Self::R8 => [f32::from(bytes[0]) / 255.0, 0.0, 0.0, 1.0],
            Self::Rg8 => [
                f32::from(bytes[0]) / 255.0,
                f32::from(bytes[1]) / 255.0,
                0.0,
                1.0,
            ],
            Self::Rgba8 => [
                f32::from(bytes[0]) / 255.0,
                f32::from(bytes[1]) / 255.0,
                f32::from(bytes[2]) / 255.0,
                f32::from(bytes[3]) / 255.0,
            ],
            Self::R16 => [wide(0), 0.0, 0.0, 1.0],
            Self::Rgba16 => [wide(0), wide(2), wide(4), wide(6)],
            Self::Rgba32F => {
                let float = |at: usize| {
                    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
                };
                [float(0), float(4), float(8), float(12)]
            }
        }
    }

    /// The inverse of [`Self::load`]: clamp, round and store the channels
    /// the format has.
    #[inline]
    pub(crate) fn store(self, value: [f32; 4], bytes: &mut [u8]) {
        let narrow = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let wide = |channel: f32| ((channel.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_le_bytes();
        match self {
            Self::R8 => bytes[0] = narrow(value[0]),
            Self::Rg8 => {
                bytes[0] = narrow(value[0]);
                bytes[1] = narrow(value[1]);
            }
            Self::Rgba8 => {
                for (target, channel) in bytes.iter_mut().zip(value) {
                    *target = narrow(channel);
                }
            }
            Self::R16 => bytes[..2].copy_from_slice(&wide(value[0])),
            Self::Rgba16 => {
                for (target, channel) in bytes.chunks_exact_mut(2).zip(value) {
                    target.copy_from_slice(&wide(channel));
                }
            }
            Self::Rgba32F => {
                for (target, channel) in bytes.chunks_exact_mut(4).zip(value) {
                    target.copy_from_slice(&channel.to_le_bytes());
                }
            }
        }
    }
}

/// An image in memory: dimensions, a pixel format, an sRGB flag and the
/// bytes, row-major from the top.
///
/// The sRGB flag says how the colour channels of an integer format are
/// encoded: `true` for the sRGB transfer curve (what almost every 8-bit
/// file holds), `false` for linear values (masks, normals, data). Alpha is
/// always linear, and float images are always linear whatever the flag.
/// In [`PixelFormat::Rg8`] only the first channel is ever treated as
/// sRGB-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    width: u32,
    height: u32,
    format: PixelFormat,
    srgb: bool,
    data: Vec<u8>,
}

/// `width * height * bytes_per_pixel`, or the error that says why not.
pub(crate) fn byte_len(width: u32, height: u32, format: PixelFormat) -> Result<usize, Error> {
    if width == 0 || height == 0 {
        return Err(Error::ZeroExtent { width, height });
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(format.bytes_per_pixel()))
        .filter(|bytes| *bytes <= isize::MAX as usize / 2)
        .ok_or(Error::TooLarge { width, height })
}

/// The most bytes one buffer this crate allocates may hold: 16 GiB, four
/// times a 16384 x 16384 RGBA32F texture. A larger request is refused as
/// [`Error::TooLarge`] here, on every platform, rather than left to the
/// system: some systems (macOS among them) grant any size up front and
/// fail only when the memory is touched, which ends the process instead
/// of returning an error.
pub(crate) const MAX_BUFFER_BYTES: usize = 1 << 34;

/// An empty buffer with room for `len` items, or [`Error::TooLarge`] for a
/// `width` × `height` picture when it would pass [`MAX_BUFFER_BYTES`] or
/// the system will not provide the memory: a size that fits in a `usize`
/// but not in memory is refused by name instead of aborting the process.
pub(crate) fn try_capacity<T>(len: usize, width: u32, height: u32) -> Result<Vec<T>, Error> {
    let too_large = Error::TooLarge { width, height };
    if len.saturating_mul(size_of::<T>()) > MAX_BUFFER_BYTES {
        return Err(too_large);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(|_| too_large)?;
    Ok(data)
}

/// `len` copies of `fill`, refused as [`try_capacity`] refuses.
pub(crate) fn try_filled<T: Clone>(
    len: usize,
    fill: T,
    width: u32,
    height: u32,
) -> Result<Vec<T>, Error> {
    let mut data = try_capacity(len, width, height)?;
    data.resize(len, fill);
    Ok(data)
}

impl Image {
    /// A zero-filled image (transparent black), flagged linear.
    ///
    /// # Errors
    ///
    /// [`Error::ZeroExtent`], or [`Error::TooLarge`] for a size past what a
    /// buffer can hold or what the system will allocate.
    pub fn new(width: u32, height: u32, format: PixelFormat) -> Result<Self, Error> {
        let len = byte_len(width, height, format)?;
        Ok(Self {
            width,
            height,
            format,
            srgb: false,
            data: try_filled(len, 0, width, height)?,
        })
    }

    /// An image over existing bytes: `width * height *
    /// format.bytes_per_pixel()` of them, top row first.
    ///
    /// # Errors
    ///
    /// [`Error::ZeroExtent`], [`Error::TooLarge`], or [`Error::DataLength`]
    /// when the buffer does not match.
    pub fn from_raw(
        width: u32,
        height: u32,
        format: PixelFormat,
        srgb: bool,
        data: Vec<u8>,
    ) -> Result<Self, Error> {
        let expected = byte_len(width, height, format)?;
        if data.len() != expected {
            return Err(Error::DataLength {
                expected,
                found: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            format,
            srgb: srgb && !format.is_float(),
            data,
        })
    }

    /// An image over a buffer this crate built to size.
    pub(crate) fn from_parts(
        width: u32,
        height: u32,
        format: PixelFormat,
        srgb: bool,
        mut data: Vec<u8>,
    ) -> Self {
        let expected = width as usize * height as usize * format.bytes_per_pixel();
        debug_assert_eq!(data.len(), expected);
        data.resize(expected, 0);
        Self {
            width,
            height,
            format,
            srgb: srgb && !format.is_float(),
            data,
        }
    }

    /// A linear float image from `width * height * 4` floats (RGBA).
    ///
    /// # Errors
    ///
    /// As [`Self::from_raw`], counting floats instead of bytes.
    pub fn from_f32(width: u32, height: u32, pixels: &[f32]) -> Result<Self, Error> {
        let expected = byte_len(width, height, PixelFormat::Rgba32F)?;
        if pixels.len() * 4 != expected {
            return Err(Error::DataLength {
                expected: expected / 4,
                found: pixels.len(),
            });
        }
        let data = pixels
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        Ok(Self {
            width,
            height,
            format: PixelFormat::Rgba32F,
            srgb: false,
            data,
        })
    }

    /// Pixels across.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Pixels down.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// How a pixel is stored.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Whether the colour channels are sRGB-encoded.
    #[must_use]
    pub const fn is_srgb(&self) -> bool {
        self.srgb
    }

    /// Relabel the colour channels as sRGB-encoded or linear without
    /// touching the pixels. Has no effect on a float image.
    pub const fn set_srgb(&mut self, srgb: bool) {
        self.srgb = srgb && !self.format.is_float();
    }

    /// Bytes per row.
    #[must_use]
    pub const fn stride(&self) -> usize {
        self.width as usize * self.format.bytes_per_pixel()
    }

    /// The pixel bytes, top row first.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The pixel bytes, writable. The length cannot change.
    #[must_use]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Give up the image for its bytes.
    #[must_use]
    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    /// Row `y`; empty when `y` is past the last row.
    #[must_use]
    pub fn row(&self, y: u32) -> &[u8] {
        let stride = self.stride();
        let start = y as usize * stride;
        self.data.get(start..start + stride).unwrap_or(&[])
    }

    /// Row `y`, writable; empty when `y` is past the last row.
    #[must_use]
    pub fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let stride = self.stride();
        let start = y as usize * stride;
        self.data.get_mut(start..start + stride).unwrap_or(&mut [])
    }

    /// Every row from the top.
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.data.chunks_exact(self.stride())
    }

    /// The stored channels of one pixel as floats: integer formats
    /// normalised to 0..1 with no transfer-curve decoding, missing colour
    /// channels 0 and missing alpha 1. Transparent black when out of range.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        let size = self.format.bytes_per_pixel();
        let start = (y as usize * self.width as usize + x as usize) * size;
        if x >= self.width {
            return [0.0; 4];
        }
        self.data
            .get(start..start + size)
            .map_or([0.0; 4], |bytes| self.format.load(bytes))
    }

    /// Store one pixel from floats, the inverse of [`Self::pixel`]. Out of
    /// range coordinates are ignored.
    pub fn set_pixel(&mut self, x: u32, y: u32, value: [f32; 4]) {
        let size = self.format.bytes_per_pixel();
        let start = (y as usize * self.width as usize + x as usize) * size;
        if x >= self.width {
            return;
        }
        let format = self.format;
        if let Some(bytes) = self.data.get_mut(start..start + size) {
            format.store(value, bytes);
        }
    }

    /// A view of the whole image.
    #[must_use]
    pub fn view(&self) -> ImageView<'_> {
        ImageView {
            image: self,
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    /// A view of the rectangle at `(x, y)` of `width` × `height` pixels.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfBounds`] when the rectangle is empty or leaves the
    /// image.
    pub fn view_rect(
        &self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<ImageView<'_>, Error> {
        let inside = width > 0
            && height > 0
            && x.checked_add(width)
                .is_some_and(|right| right <= self.width)
            && y.checked_add(height)
                .is_some_and(|bottom| bottom <= self.height);
        if !inside {
            return Err(Error::OutOfBounds);
        }
        Ok(ImageView {
            image: self,
            x,
            y,
            width,
            height,
        })
    }

    /// The image as sRGB-encoded [`PixelFormat::Rgba8`], whatever it was:
    /// single-channel images become grey, two-channel ones grey with
    /// alpha, and float images are clamped to 0..1 and encoded.
    #[must_use]
    pub fn to_rgba8(&self) -> Self {
        crate::ops::convert(self, PixelFormat::Rgba8, true)
    }

    /// The image as linear-light RGBA floats, four per pixel, with the
    /// same widening as [`Self::to_rgba8`].
    #[must_use]
    pub fn to_linear_f32(&self) -> Vec<f32> {
        crate::ops::convert(self, PixelFormat::Rgba32F, false).floats()
    }

    /// The floats of a float image (empty for any other format).
    pub(crate) fn floats(&self) -> Vec<f32> {
        if !self.format.is_float() {
            return Vec::new();
        }
        self.data
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect()
    }
}

/// A borrowed rectangle of an [`Image`].
#[derive(Clone, Copy, Debug)]
pub struct ImageView<'a> {
    image: &'a Image,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl<'a> ImageView<'a> {
    /// Pixels across.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Pixels down.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// How a pixel is stored.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.image.format
    }

    /// Whether the colour channels are sRGB-encoded.
    #[must_use]
    pub const fn is_srgb(&self) -> bool {
        self.image.srgb
    }

    /// Where the view starts in its image, as `(x, y)`.
    #[must_use]
    pub const fn origin(&self) -> (u32, u32) {
        (self.x, self.y)
    }

    /// Row `y` of the view; empty when `y` is past its last row.
    #[must_use]
    pub fn row(&self, y: u32) -> &'a [u8] {
        if y >= self.height {
            return &[];
        }
        let size = self.image.format.bytes_per_pixel();
        let full = self.image.row(self.y + y);
        let start = self.x as usize * size;
        full.get(start..start + self.width as usize * size)
            .unwrap_or(&[])
    }

    /// Every row of the view from the top.
    pub fn rows(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        (0..self.height).map(|y| self.row(y))
    }

    /// The stored channels of one pixel of the view, as [`Image::pixel`].
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        if x >= self.width || y >= self.height {
            return [0.0; 4];
        }
        self.image.pixel(self.x + x, self.y + y)
    }

    /// Copy the view into an image of its own.
    #[must_use]
    pub fn to_image(&self) -> Image {
        let mut data = Vec::with_capacity(
            self.width as usize * self.height as usize * self.image.format.bytes_per_pixel(),
        );
        for row in self.rows() {
            data.extend_from_slice(row);
        }
        Image {
            width: self.width,
            height: self.height,
            format: self.image.format,
            srgb: self.image.srgb,
            data,
        }
    }
}
