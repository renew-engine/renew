//! Texture and sampler descriptions: the plain data a caller hands over
//! to have pixels uploaded.

/// How a texture's bytes are laid out and what they mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    /// Four bytes per texel holding sRGB-encoded colour and linear alpha;
    /// sampling returns linear colour.
    Rgba8Srgb,
    /// Four bytes per texel holding linear values in `0..=1`.
    Rgba8Unorm,
    /// Four little-endian IEEE half floats per texel, linear.
    Rgba16Float,
    /// Four little-endian IEEE single floats per texel, linear.
    Rgba32Float,
}

impl TextureFormat {
    /// How many bytes one texel occupies.
    #[must_use]
    pub const fn bytes_per_texel(self) -> usize {
        match self {
            Self::Rgba8Srgb | Self::Rgba8Unorm => 4,
            Self::Rgba16Float => 8,
            Self::Rgba32Float => 16,
        }
    }
}

/// Which mip levels a texture is created with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mips {
    /// Only the full-size level.
    None,
    /// Every level down to one texel, filtered from the full-size level.
    #[default]
    Generate,
    /// The pixel bytes hold this many levels back to back, each half the
    /// size of the one before (never below one texel per axis).
    Provided(u32),
}

/// A two-dimensional texture to upload. Rows are tightly packed, the top
/// row first.
#[derive(Clone, Copy, Debug)]
pub struct TextureDesc<'a> {
    /// Width of the full-size level, texels.
    pub width: u32,
    /// Height of the full-size level, texels.
    pub height: u32,
    /// Byte layout and meaning.
    pub format: TextureFormat,
    /// Which mip levels exist.
    pub mips: Mips,
    /// The texel bytes.
    pub pixels: &'a [u8],
}

impl<'a> TextureDesc<'a> {
    /// An sRGB colour texture (base colour, emissive) with generated mips.
    #[must_use]
    pub const fn srgb(width: u32, height: u32, rgba8: &'a [u8]) -> Self {
        Self {
            width,
            height,
            format: TextureFormat::Rgba8Srgb,
            mips: Mips::Generate,
            pixels: rgba8,
        }
    }

    /// A linear data texture (normals, roughness, occlusion) with
    /// generated mips.
    #[must_use]
    pub const fn linear(width: u32, height: u32, rgba8: &'a [u8]) -> Self {
        Self {
            width,
            height,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::Generate,
            pixels: rgba8,
        }
    }

    /// The same texture with a different mip policy.
    #[must_use]
    pub const fn with_mips(mut self, mips: Mips) -> Self {
        self.mips = mips;
        self
    }
}

/// A cube texture to upload: six square faces in the order `+X`, `-X`,
/// `+Y`, `-Y`, `+Z`, `-Z`, each laid out like a [`TextureDesc`] level.
#[derive(Clone, Copy, Debug)]
pub struct CubeTextureDesc<'a> {
    /// Edge length of each face, texels.
    pub size: u32,
    /// Byte layout and meaning.
    pub format: TextureFormat,
    /// Which mip levels exist (`Provided` applies to every face).
    pub mips: Mips,
    /// The six faces' texel bytes.
    pub faces: [&'a [u8]; 6],
}

/// How texels are blended when a texture is magnified, minified or read
/// between mip levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Filter {
    /// The nearest texel or level.
    Nearest,
    /// A weighted blend of the neighbours.
    #[default]
    Linear,
}

/// What a sampler returns outside the `0..=1` coordinate range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Address {
    /// The texture tiles.
    #[default]
    Repeat,
    /// The texture tiles, every other tile mirrored.
    MirroredRepeat,
    /// The edge texel continues forever.
    ClampToEdge,
}

/// How a texture is read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerDesc {
    /// Filter when a texel covers more than a pixel.
    pub mag: Filter,
    /// Filter when a texel covers less than a pixel.
    pub min: Filter,
    /// Filter between mip levels.
    pub mip: Filter,
    /// Addressing along U.
    pub address_u: Address,
    /// Addressing along V.
    pub address_v: Address,
    /// Largest anisotropy ratio; one or less turns it off.
    pub anisotropy: f32,
}

impl Default for SamplerDesc {
    fn default() -> Self {
        Self::linear_repeat()
    }
}

impl SamplerDesc {
    /// Trilinear filtering, tiling.
    #[must_use]
    pub const fn linear_repeat() -> Self {
        Self {
            mag: Filter::Linear,
            min: Filter::Linear,
            mip: Filter::Linear,
            address_u: Address::Repeat,
            address_v: Address::Repeat,
            anisotropy: 1.0,
        }
    }

    /// Trilinear filtering, clamped at the edges.
    #[must_use]
    pub const fn linear_clamp() -> Self {
        Self {
            address_u: Address::ClampToEdge,
            address_v: Address::ClampToEdge,
            ..Self::linear_repeat()
        }
    }

    /// Unfiltered texels, clamped at the edges.
    #[must_use]
    pub const fn nearest_clamp() -> Self {
        Self {
            mag: Filter::Nearest,
            min: Filter::Nearest,
            mip: Filter::Nearest,
            address_u: Address::ClampToEdge,
            address_v: Address::ClampToEdge,
            anisotropy: 1.0,
        }
    }

    /// Unfiltered texels, tiling.
    #[must_use]
    pub const fn nearest_repeat() -> Self {
        Self {
            address_u: Address::Repeat,
            address_v: Address::Repeat,
            ..Self::nearest_clamp()
        }
    }
}
