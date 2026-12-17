//! Pixel formats, device limits and the comparison vocabulary shared by
//! samplers and depth/stencil state.
//!
//! One [`Format`] names what an image stores wherever an image is named:
//! textures, render targets, pipeline targets and the offscreen surface.

use ash::vk;

use crate::vk::device::{Device, DeviceShared};

/// What one texel of an image stores.
///
/// `Unorm` channels read as `0.0..=1.0`; `Srgb` formats decode to linear
/// on read and encode on write; `Float` formats store the value written.
/// Block-compressed (`Bc*`) formats are sample-only and exist only where
/// [`Limits::bc_textures`] says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// One 8-bit normalised channel.
    R8Unorm,
    /// Two 8-bit normalised channels.
    Rg8Unorm,
    /// Four 8-bit normalised channels, stored as written.
    Rgba8Unorm,
    /// Four 8-bit channels with the sRGB transfer function on the colour
    /// channels.
    Rgba8Srgb,
    /// [`Rgba8Unorm`](Self::Rgba8Unorm) in the channel order desktop
    /// surfaces usually offer.
    Bgra8Unorm,
    /// [`Rgba8Srgb`](Self::Rgba8Srgb) in the channel order desktop
    /// surfaces usually offer.
    Bgra8Srgb,
    /// One 16-bit float channel.
    R16Float,
    /// Two 16-bit float channels.
    Rg16Float,
    /// Four 16-bit float channels: the usual HDR scene colour.
    Rgba16Float,
    /// One 32-bit float channel.
    R32Float,
    /// Four 32-bit float channels.
    Rgba32Float,
    /// Three unsigned small floats in 32 bits (11, 11 and 10 bits), no
    /// alpha: compact HDR colour.
    Rg11b10Float,
    /// Ten bits per colour channel and two of alpha, normalised.
    Rgb10a2Unorm,
    /// 32-bit float depth. Samples as a float and through comparison
    /// samplers.
    Depth32Float,
    /// Depth plus an 8-bit stencil, in whichever of the two packed
    /// layouts the adapter offers (chosen once at bring-up).
    DepthStencil,
    /// BC1 (four colours per 4x4 block, one-bit alpha), stored as written.
    Bc1RgbaUnorm,
    /// BC1 with the sRGB transfer function.
    Bc1RgbaSrgb,
    /// BC3 (BC1 colour plus interpolated alpha), stored as written.
    Bc3Unorm,
    /// BC3 with the sRGB transfer function.
    Bc3Srgb,
    /// BC4: one interpolated channel per block.
    Bc4Unorm,
    /// BC5: two interpolated channels per block (tangent-space normals).
    Bc5Unorm,
    /// BC7: high-quality colour and alpha, stored as written.
    Bc7Unorm,
    /// BC7 with the sRGB transfer function.
    Bc7Srgb,
}

impl Format {
    /// Whether this is a depth (or depth-stencil) format.
    #[must_use]
    pub const fn is_depth(self) -> bool {
        matches!(self, Self::Depth32Float | Self::DepthStencil)
    }

    /// Whether this format carries a stencil channel.
    #[must_use]
    pub const fn has_stencil(self) -> bool {
        matches!(self, Self::DepthStencil)
    }

    /// Whether this is a block-compressed format (4x4 texel blocks).
    #[must_use]
    pub const fn is_compressed(self) -> bool {
        matches!(
            self,
            Self::Bc1RgbaUnorm
                | Self::Bc1RgbaSrgb
                | Self::Bc3Unorm
                | Self::Bc3Srgb
                | Self::Bc4Unorm
                | Self::Bc5Unorm
                | Self::Bc7Unorm
                | Self::Bc7Srgb
        )
    }

    /// Whether reads decode from, and writes encode to, the sRGB transfer
    /// function.
    #[must_use]
    pub const fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8Srgb | Self::Bgra8Srgb | Self::Bc1RgbaSrgb | Self::Bc3Srgb | Self::Bc7Srgb
        )
    }

    /// Bytes per texel — or per 4x4 block for a compressed format. For
    /// [`DepthStencil`](Self::DepthStencil) this is the size of the depth
    /// channel as it is read back (four bytes).
    #[must_use]
    pub const fn texel_bytes(self) -> u32 {
        match self {
            Self::R8Unorm => 1,
            Self::Rg8Unorm | Self::R16Float => 2,
            Self::Rgba8Unorm
            | Self::Rgba8Srgb
            | Self::Bgra8Unorm
            | Self::Bgra8Srgb
            | Self::Rg16Float
            | Self::R32Float
            | Self::Rg11b10Float
            | Self::Rgb10a2Unorm
            | Self::Depth32Float
            | Self::DepthStencil => 4,
            Self::Rgba16Float | Self::Bc1RgbaUnorm | Self::Bc1RgbaSrgb | Self::Bc4Unorm => 8,
            Self::Rgba32Float
            | Self::Bc3Unorm
            | Self::Bc3Srgb
            | Self::Bc5Unorm
            | Self::Bc7Unorm
            | Self::Bc7Srgb => 16,
        }
    }

    /// The byte length of one mip level of one layer at the given size:
    /// tightly packed rows of texels, or rows of 4x4 blocks (sizes
    /// rounded up to whole blocks) for a compressed format.
    #[must_use]
    pub fn level_bytes(self, width: u32, height: u32, depth: u32) -> usize {
        let (columns, rows) = if self.is_compressed() {
            (u64::from(width.div_ceil(4)), u64::from(height.div_ceil(4)))
        } else {
            (u64::from(width), u64::from(height))
        };
        let bytes = columns
            .saturating_mul(rows)
            .saturating_mul(u64::from(depth))
            .saturating_mul(u64::from(self.texel_bytes()));
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }

    /// The Vulkan spelling, `None` when the adapter offers no packed
    /// depth-stencil layout for [`DepthStencil`](Self::DepthStencil).
    pub(crate) fn to_vk(self, shared: &DeviceShared) -> Option<vk::Format> {
        Some(match self {
            Self::R8Unorm => vk::Format::R8_UNORM,
            Self::Rg8Unorm => vk::Format::R8G8_UNORM,
            Self::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
            Self::Rgba8Srgb => vk::Format::R8G8B8A8_SRGB,
            Self::Bgra8Unorm => vk::Format::B8G8R8A8_UNORM,
            Self::Bgra8Srgb => vk::Format::B8G8R8A8_SRGB,
            Self::R16Float => vk::Format::R16_SFLOAT,
            Self::Rg16Float => vk::Format::R16G16_SFLOAT,
            Self::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
            Self::R32Float => vk::Format::R32_SFLOAT,
            Self::Rgba32Float => vk::Format::R32G32B32A32_SFLOAT,
            Self::Rg11b10Float => vk::Format::B10G11R11_UFLOAT_PACK32,
            Self::Rgb10a2Unorm => vk::Format::A2B10G10R10_UNORM_PACK32,
            Self::Depth32Float => vk::Format::D32_SFLOAT,
            Self::DepthStencil => return shared.caps.depth_stencil_format,
            Self::Bc1RgbaUnorm => vk::Format::BC1_RGBA_UNORM_BLOCK,
            Self::Bc1RgbaSrgb => vk::Format::BC1_RGBA_SRGB_BLOCK,
            Self::Bc3Unorm => vk::Format::BC3_UNORM_BLOCK,
            Self::Bc3Srgb => vk::Format::BC3_SRGB_BLOCK,
            Self::Bc4Unorm => vk::Format::BC4_UNORM_BLOCK,
            Self::Bc5Unorm => vk::Format::BC5_UNORM_BLOCK,
            Self::Bc7Unorm => vk::Format::BC7_UNORM_BLOCK,
            Self::Bc7Srgb => vk::Format::BC7_SRGB_BLOCK,
        })
    }

    /// The colour format with this Vulkan spelling, for the surface
    /// formats a swapchain can hand back.
    #[cfg_attr(not(feature = "present"), allow(dead_code))]
    pub(crate) fn from_vk_color(format: vk::Format) -> Option<Self> {
        Some(match format {
            vk::Format::R8G8B8A8_UNORM => Self::Rgba8Unorm,
            vk::Format::R8G8B8A8_SRGB => Self::Rgba8Srgb,
            vk::Format::B8G8R8A8_UNORM => Self::Bgra8Unorm,
            vk::Format::B8G8R8A8_SRGB => Self::Bgra8Srgb,
            vk::Format::R16G16B16A16_SFLOAT => Self::Rgba16Float,
            vk::Format::A2B10G10R10_UNORM_PACK32 => Self::Rgb10a2Unorm,
            _ => return None,
        })
    }

    /// The aspects an image of this format has.
    pub(crate) fn aspect(self) -> vk::ImageAspectFlags {
        match self {
            Self::Depth32Float => vk::ImageAspectFlags::DEPTH,
            Self::DepthStencil => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
            _ => vk::ImageAspectFlags::COLOR,
        }
    }

    /// The diagnostic name carried by a refusal.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::R8Unorm => "R8Unorm",
            Self::Rg8Unorm => "Rg8Unorm",
            Self::Rgba8Unorm => "Rgba8Unorm",
            Self::Rgba8Srgb => "Rgba8Srgb",
            Self::Bgra8Unorm => "Bgra8Unorm",
            Self::Bgra8Srgb => "Bgra8Srgb",
            Self::R16Float => "R16Float",
            Self::Rg16Float => "Rg16Float",
            Self::Rgba16Float => "Rgba16Float",
            Self::R32Float => "R32Float",
            Self::Rgba32Float => "Rgba32Float",
            Self::Rg11b10Float => "Rg11b10Float",
            Self::Rgb10a2Unorm => "Rgb10a2Unorm",
            Self::Depth32Float => "Depth32Float",
            Self::DepthStencil => "DepthStencil",
            Self::Bc1RgbaUnorm => "Bc1RgbaUnorm",
            Self::Bc1RgbaSrgb => "Bc1RgbaSrgb",
            Self::Bc3Unorm => "Bc3Unorm",
            Self::Bc3Srgb => "Bc3Srgb",
            Self::Bc4Unorm => "Bc4Unorm",
            Self::Bc5Unorm => "Bc5Unorm",
            Self::Bc7Unorm => "Bc7Unorm",
            Self::Bc7Srgb => "Bc7Srgb",
        }
    }
}

impl crate::vk::pipeline::TargetFormat {
    /// The general [`Format`] this target format names, `None` for the
    /// colour-free depth-only shape.
    #[must_use]
    pub fn format(self) -> Option<Format> {
        match self {
            Self::Rgba8Unorm => Some(Format::Rgba8Unorm),
            Self::Bgra8Unorm => Some(Format::Bgra8Unorm),
            Self::Rgba8Srgb => Some(Format::Rgba8Srgb),
            Self::Bgra8Srgb => Some(Format::Bgra8Srgb),
            Self::DepthOnly => None,
        }
    }
}

/// A comparison, used by depth tests, stencil tests and comparison
/// samplers. The operand order is *incoming* against *stored*: `Greater`
/// passes when the new fragment's value is greater than what is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    /// Never passes.
    Never,
    /// Passes when incoming < stored.
    Less,
    /// Passes when incoming == stored.
    Equal,
    /// Passes when incoming <= stored.
    LessOrEqual,
    /// Passes when incoming > stored.
    Greater,
    /// Passes when incoming != stored.
    NotEqual,
    /// Passes when incoming >= stored — the depth default under reversed Z.
    GreaterOrEqual,
    /// Always passes.
    Always,
}

impl Compare {
    pub(crate) const fn to_vk(self) -> vk::CompareOp {
        match self {
            Self::Never => vk::CompareOp::NEVER,
            Self::Less => vk::CompareOp::LESS,
            Self::Equal => vk::CompareOp::EQUAL,
            Self::LessOrEqual => vk::CompareOp::LESS_OR_EQUAL,
            Self::Greater => vk::CompareOp::GREATER,
            Self::NotEqual => vk::CompareOp::NOT_EQUAL,
            Self::GreaterOrEqual => vk::CompareOp::GREATER_OR_EQUAL,
            Self::Always => vk::CompareOp::ALWAYS,
        }
    }
}

/// What this adapter allows, read once at bring-up.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent adapter facts, each read on its own, not a state machine"
)]
pub struct Limits {
    /// The largest width or height of a 2D image.
    pub max_image_dimension: u32,
    /// The largest uniform block one bind-group entry may expose, in
    /// bytes. At least 16384; 65536 or more on desktop adapters.
    pub max_uniform_block_bytes: u32,
    /// The largest push-constant block, in bytes. At least 128.
    pub max_push_constant_bytes: u32,
    /// The largest anisotropy a sampler may ask for; `1.0` when the
    /// adapter has no anisotropic filtering.
    pub max_anisotropy: f32,
    /// How many colour targets one pass may carry. At least 4.
    pub max_color_targets: u32,
    /// Whether BC1/3/4/5/7 textures can be created.
    pub bc_textures: bool,
    /// Whether 4x multisampled colour and depth targets can be created.
    pub msaa4: bool,
    /// Whether depth clamp is available to pipelines.
    pub depth_clamp: bool,
    /// The alignment a uniform entry's byte offset must be a multiple of.
    pub uniform_offset_alignment: u32,
    /// The alignment a storage entry's byte offset must be a multiple of.
    pub storage_offset_alignment: u32,
    /// Whether the device bounds buffer reads (robust buffer access).
    /// The general path enables it whenever the adapter offers it — every
    /// desktop adapter does — because what the frame check cannot see
    /// without reading the data, the index values in a stream and
    /// base-vertex arithmetic, it bounds. When `false`, those reads are
    /// not bounded: an out-of-range index reads outside its buffer, with
    /// undefined results, exactly as on a device without the feature.
    pub robust_buffer_access: bool,
}

/// Bring-up facts the general path consults: the public limits plus the
/// choices made from them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caps {
    pub(crate) limits: Limits,
    /// The packed depth-stencil layout chosen for
    /// [`Format::DepthStencil`], `None` when the adapter offers neither.
    pub(crate) depth_stencil_format: Option<vk::Format>,
    /// Whether independent per-target blend state is available.
    pub(crate) independent_blend: bool,
    /// Whether depth-bias clamping is available.
    pub(crate) depth_bias_clamp: bool,
    /// The identity of the driver build's pipeline cache format.
    pub(crate) pipeline_cache_uuid: [u8; vk::UUID_SIZE],
    /// The largest width, height or depth of a 3D image.
    pub(crate) max_image_dimension_3d: u32,
    /// The largest width and height of a cube face.
    pub(crate) max_image_dimension_cube: u32,
    /// The most layers an array image may have.
    pub(crate) max_array_layers: u32,
    /// The largest magnitude of a sampler's LOD bias.
    pub(crate) max_sampler_lod_bias: f32,
    /// The most vertex attributes one pipeline may declare.
    pub(crate) max_vertex_attributes: u32,
    /// The largest stride of a vertex buffer slot.
    pub(crate) max_vertex_stride: u32,
    /// Per-stage ceilings: sampled images, uniform blocks, storage
    /// buffers.
    pub(crate) max_stage_samplers: u32,
    pub(crate) max_stage_uniform_blocks: u32,
    pub(crate) max_stage_storage_buffers: u32,
    /// The most uniform blocks with per-draw offsets in one pipeline.
    pub(crate) max_dynamic_uniform_blocks: u32,
    /// The largest viewport width and height magnitude.
    pub(crate) max_viewport: [f32; 2],
    /// The range every viewport edge must lie inside.
    pub(crate) viewport_bounds: [f32; 2],
}

/// Read the limits and optional features of `physical`, and derive the
/// feature set the device is created with.
///
/// Every optional feature here is one the general path can do without:
/// it is enabled when offered and reported through [`Limits`] when not.
pub(crate) fn probe(
    properties: &vk::PhysicalDeviceProperties,
    offered: &vk::PhysicalDeviceFeatures,
    depth_stencil_format: Option<vk::Format>,
) -> (Caps, vk::PhysicalDeviceFeatures) {
    let limits = &properties.limits;
    let on = |flag: vk::Bool32| flag == vk::TRUE;
    let enabled = vk::PhysicalDeviceFeatures::default()
        // Out-of-range vertex, index and block reads stay inside the
        // buffer they were aimed at: index values in a stream and
        // base-vertex arithmetic cannot be checked without reading the
        // data, so the device bounds them.
        .robust_buffer_access(on(offered.robust_buffer_access))
        .sampler_anisotropy(on(offered.sampler_anisotropy))
        .depth_clamp(on(offered.depth_clamp))
        .depth_bias_clamp(on(offered.depth_bias_clamp))
        .independent_blend(on(offered.independent_blend))
        .texture_compression_bc(on(offered.texture_compression_bc));
    let four = vk::SampleCountFlags::TYPE_4;
    let msaa4 = limits.framebuffer_color_sample_counts.contains(four)
        && limits.framebuffer_depth_sample_counts.contains(four);
    let caps = Caps {
        limits: Limits {
            max_image_dimension: limits.max_image_dimension2_d,
            max_uniform_block_bytes: limits.max_uniform_buffer_range,
            max_push_constant_bytes: limits.max_push_constants_size,
            max_anisotropy: if on(offered.sampler_anisotropy) {
                limits.max_sampler_anisotropy.max(1.0)
            } else {
                1.0
            },
            max_color_targets: limits
                .max_color_attachments
                .min(u32::try_from(crate::vk::frame::MAX_COLOR_TARGETS).unwrap_or(u32::MAX)),
            bc_textures: on(offered.texture_compression_bc),
            msaa4,
            depth_clamp: on(offered.depth_clamp),
            uniform_offset_alignment: u32::try_from(
                limits.min_uniform_buffer_offset_alignment.max(1),
            )
            .unwrap_or(256),
            storage_offset_alignment: u32::try_from(
                limits.min_storage_buffer_offset_alignment.max(1),
            )
            .unwrap_or(256),
            robust_buffer_access: on(offered.robust_buffer_access),
        },
        depth_stencil_format,
        independent_blend: on(offered.independent_blend),
        depth_bias_clamp: on(offered.depth_bias_clamp),
        pipeline_cache_uuid: properties.pipeline_cache_uuid,
        max_image_dimension_3d: limits.max_image_dimension3_d,
        max_image_dimension_cube: limits.max_image_dimension_cube,
        max_array_layers: limits.max_image_array_layers,
        max_sampler_lod_bias: limits.max_sampler_lod_bias,
        max_vertex_attributes: limits.max_vertex_input_attributes,
        max_vertex_stride: limits.max_vertex_input_binding_stride,
        max_stage_samplers: limits
            .max_per_stage_descriptor_samplers
            .min(limits.max_per_stage_descriptor_sampled_images),
        max_stage_uniform_blocks: limits.max_per_stage_descriptor_uniform_buffers,
        max_stage_storage_buffers: limits.max_per_stage_descriptor_storage_buffers,
        max_dynamic_uniform_blocks: limits.max_descriptor_set_uniform_buffers_dynamic,
        // Exact: the guaranteed limits are small powers of two, and every
        // real one is far inside f32's exact-integer range.
        #[allow(clippy::cast_precision_loss)]
        max_viewport: [
            limits.max_viewport_dimensions[0] as f32,
            limits.max_viewport_dimensions[1] as f32,
        ],
        viewport_bounds: limits.viewport_bounds_range,
    };
    (caps, enabled)
}

impl Device {
    /// What this adapter allows.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.shared.caps.limits
    }

    /// Whether an image of `format` can be created here — as a sampled
    /// texture, or as a render target when `render_target` is set.
    #[must_use]
    pub fn supports_format(&self, format: Format, render_target: bool) -> bool {
        crate::vk::image::format_features(&self.shared, format, render_target, 1).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{Compare, Format};
    use crate::vk::pipeline::TargetFormat;
    use ash::vk;

    const EVERY_FORMAT: [Format; 23] = [
        Format::R8Unorm,
        Format::Rg8Unorm,
        Format::Rgba8Unorm,
        Format::Rgba8Srgb,
        Format::Bgra8Unorm,
        Format::Bgra8Srgb,
        Format::R16Float,
        Format::Rg16Float,
        Format::Rgba16Float,
        Format::R32Float,
        Format::Rgba32Float,
        Format::Rg11b10Float,
        Format::Rgb10a2Unorm,
        Format::Depth32Float,
        Format::DepthStencil,
        Format::Bc1RgbaUnorm,
        Format::Bc1RgbaSrgb,
        Format::Bc3Unorm,
        Format::Bc3Srgb,
        Format::Bc4Unorm,
        Format::Bc5Unorm,
        Format::Bc7Unorm,
        Format::Bc7Srgb,
    ];

    #[test]
    fn a_refusal_names_the_format_as_the_caller_spelled_it() {
        // The diagnostic name is what a refusal carries, so it must be
        // the variant's own spelling and never another format's.
        for format in EVERY_FORMAT {
            assert_eq!(format.name(), format!("{format:?}"));
        }
    }

    #[test]
    fn texel_sizes_match_the_channel_layout() {
        assert_eq!(Format::R8Unorm.texel_bytes(), 1);
        assert_eq!(Format::Rg8Unorm.texel_bytes(), 2);
        assert_eq!(Format::R16Float.texel_bytes(), 2);
        assert_eq!(Format::Bgra8Srgb.texel_bytes(), 4);
        assert_eq!(Format::Rgba16Float.texel_bytes(), 8);
    }

    #[test]
    fn surface_formats_map_back_to_the_colour_formats_they_spell() {
        for (vk_format, format) in [
            (vk::Format::R8G8B8A8_UNORM, Format::Rgba8Unorm),
            (vk::Format::R8G8B8A8_SRGB, Format::Rgba8Srgb),
            (vk::Format::B8G8R8A8_UNORM, Format::Bgra8Unorm),
            (vk::Format::B8G8R8A8_SRGB, Format::Bgra8Srgb),
            (vk::Format::R16G16B16A16_SFLOAT, Format::Rgba16Float),
            (vk::Format::A2B10G10R10_UNORM_PACK32, Format::Rgb10a2Unorm),
        ] {
            assert_eq!(Format::from_vk_color(vk_format), Some(format));
        }
        // A surface format this crate has no name for is not guessed at.
        assert_eq!(Format::from_vk_color(vk::Format::R5G6B5_UNORM_PACK16), None);
        assert_eq!(Format::from_vk_color(vk::Format::D32_SFLOAT), None);
    }

    #[test]
    fn every_target_format_names_its_general_format() {
        assert_eq!(TargetFormat::Rgba8Unorm.format(), Some(Format::Rgba8Unorm));
        assert_eq!(TargetFormat::Bgra8Unorm.format(), Some(Format::Bgra8Unorm));
        assert_eq!(TargetFormat::Rgba8Srgb.format(), Some(Format::Rgba8Srgb));
        assert_eq!(TargetFormat::Bgra8Srgb.format(), Some(Format::Bgra8Srgb));
        assert_eq!(TargetFormat::DepthOnly.format(), None, "no colour at all");
    }

    #[test]
    fn every_comparison_is_its_own_operator() {
        let pairs = [
            (Compare::Never, vk::CompareOp::NEVER),
            (Compare::Less, vk::CompareOp::LESS),
            (Compare::Equal, vk::CompareOp::EQUAL),
            (Compare::LessOrEqual, vk::CompareOp::LESS_OR_EQUAL),
            (Compare::Greater, vk::CompareOp::GREATER),
            (Compare::NotEqual, vk::CompareOp::NOT_EQUAL),
            (Compare::GreaterOrEqual, vk::CompareOp::GREATER_OR_EQUAL),
            (Compare::Always, vk::CompareOp::ALWAYS),
        ];
        for (compare, op) in pairs {
            assert_eq!(compare.to_vk(), op, "{compare:?}");
        }
    }

    #[test]
    fn level_sizes_follow_texels_and_blocks() {
        assert_eq!(Format::Rgba8Unorm.level_bytes(4, 2, 1), 32);
        assert_eq!(Format::Rgba16Float.level_bytes(3, 3, 1), 72);
        assert_eq!(Format::R8Unorm.level_bytes(5, 1, 2), 10);
        // Compressed levels round up to whole 4x4 blocks.
        assert_eq!(Format::Bc1RgbaUnorm.level_bytes(4, 4, 1), 8);
        assert_eq!(Format::Bc7Unorm.level_bytes(5, 5, 1), 64);
        assert_eq!(Format::Bc3Unorm.level_bytes(1, 1, 1), 16);
    }

    #[test]
    fn the_format_classes_do_not_overlap() {
        assert!(Format::Depth32Float.is_depth() && !Format::Depth32Float.has_stencil());
        assert!(Format::DepthStencil.is_depth() && Format::DepthStencil.has_stencil());
        assert!(Format::Bc5Unorm.is_compressed() && !Format::Bc5Unorm.is_srgb());
        assert!(Format::Rgba8Srgb.is_srgb() && !Format::Rgba8Srgb.is_compressed());
        assert!(!Format::Rgba16Float.is_depth());
    }
}
