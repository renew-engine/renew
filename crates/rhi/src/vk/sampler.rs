//! The full sampler description: separate filters, per-axis wrap modes,
//! anisotropy, level-of-detail control, border colour and comparison.

use std::rc::Rc;

use ash::vk;

use crate::error::PipelineError;
use crate::vk::device::Device;
use crate::vk::format::Compare;
use crate::vk::pipeline::{Filter, Sampler, SamplerInner, creation};

/// What a sampler returns for coordinates outside `0..=1` on one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    /// Tile the image.
    Repeat,
    /// Tile the image, mirroring every other tile.
    MirrorRepeat,
    /// Hold the edge texel.
    ClampToEdge,
    /// Return the sampler's [`BorderColor`].
    ClampToBorder,
}

impl Wrap {
    const fn to_vk(self) -> vk::SamplerAddressMode {
        match self {
            Self::Repeat => vk::SamplerAddressMode::REPEAT,
            Self::MirrorRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
            Self::ClampToEdge => vk::SamplerAddressMode::CLAMP_TO_EDGE,
            Self::ClampToBorder => vk::SamplerAddressMode::CLAMP_TO_BORDER,
        }
    }
}

/// The colour outside an image under [`Wrap::ClampToBorder`]. For a
/// depth image the red channel is the depth: black is the far plane
/// under reversed Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderColor {
    /// `(0, 0, 0, 0)`.
    TransparentBlack,
    /// `(0, 0, 0, 1)`.
    OpaqueBlack,
    /// `(1, 1, 1, 1)`.
    OpaqueWhite,
}

/// How to build a [`Sampler`] with every option.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct SamplerInfo {
    /// The filter when the image is minified.
    pub min: Filter,
    /// The filter when the image is magnified.
    pub mag: Filter,
    /// The filter between mip levels (`Linear` is trilinear filtering).
    pub mip: Filter,
    /// Wrapping along U.
    pub wrap_u: Wrap,
    /// Wrapping along V.
    pub wrap_v: Wrap,
    /// Wrapping along W (3D images).
    pub wrap_w: Wrap,
    /// The largest anisotropy ratio; `1.0` turns anisotropic filtering
    /// off. Clamped to [`Limits::max_anisotropy`](crate::Limits::max_anisotropy).
    pub anisotropy: f32,
    /// The smallest level of detail sampled (0 is the largest mip).
    pub lod_min: f32,
    /// The largest level of detail sampled.
    pub lod_max: f32,
    /// A bias added to the computed level of detail.
    pub lod_bias: f32,
    /// The colour outside the image under [`Wrap::ClampToBorder`].
    pub border: BorderColor,
    /// Compare the reference coordinate against the stored depth and
    /// return the result (`sampler2DShadow`); with linear filtering the
    /// hardware averages four comparisons.
    pub compare: Option<Compare>,
}

impl SamplerInfo {
    /// Linear filtering within and between mip levels, repeating, every
    /// mip level in use.
    #[must_use]
    pub const fn linear() -> Self {
        Self {
            min: Filter::Linear,
            mag: Filter::Linear,
            mip: Filter::Linear,
            wrap_u: Wrap::Repeat,
            wrap_v: Wrap::Repeat,
            wrap_w: Wrap::Repeat,
            anisotropy: 1.0,
            lod_min: 0.0,
            lod_max: 1000.0,
            lod_bias: 0.0,
            border: BorderColor::TransparentBlack,
            compare: None,
        }
    }

    /// Nearest filtering everywhere, clamped to the edge.
    #[must_use]
    pub const fn nearest() -> Self {
        Self::linear()
            .filters(Filter::Nearest, Filter::Nearest, Filter::Nearest)
            .wrap(Wrap::ClampToEdge)
    }

    /// A shadow-map sampler: linear comparison filtering, clamped to a
    /// border at the far plane, passing where the reference depth is
    /// greater than or equal to the stored one (lit, under reversed Z).
    #[must_use]
    pub const fn shadow() -> Self {
        Self::linear()
            .filters(Filter::Linear, Filter::Linear, Filter::Nearest)
            .wrap(Wrap::ClampToBorder)
            .border(BorderColor::OpaqueBlack)
            .compare(Compare::GreaterOrEqual)
    }

    /// Set the same wrapping on every axis.
    #[must_use]
    pub const fn wrap(self, all: Wrap) -> Self {
        self.wrap_uvw(all, all, all)
    }

    /// Set the wrapping per axis.
    #[must_use]
    pub const fn wrap_uvw(mut self, u: Wrap, v: Wrap, w: Wrap) -> Self {
        self.wrap_u = u;
        self.wrap_v = v;
        self.wrap_w = w;
        self
    }

    /// Set the minification, magnification and mip filters.
    #[must_use]
    pub const fn filters(mut self, min: Filter, mag: Filter, mip: Filter) -> Self {
        self.min = min;
        self.mag = mag;
        self.mip = mip;
        self
    }

    /// Set the largest anisotropy ratio (`1.0` = off).
    #[must_use]
    pub const fn anisotropy(mut self, max: f32) -> Self {
        self.anisotropy = max;
        self
    }

    /// Set the level-of-detail range and bias.
    #[must_use]
    pub const fn lod(mut self, min: f32, max: f32, bias: f32) -> Self {
        self.lod_min = min;
        self.lod_max = max;
        self.lod_bias = bias;
        self
    }

    /// Set the border colour.
    #[must_use]
    pub const fn border(mut self, color: BorderColor) -> Self {
        self.border = color;
        self
    }

    /// Make this a comparison sampler.
    #[must_use]
    pub const fn compare(mut self, op: Compare) -> Self {
        self.compare = Some(op);
        self
    }
}

impl Default for SamplerInfo {
    fn default() -> Self {
        Self::linear()
    }
}

const fn filter(filter: Filter) -> vk::Filter {
    match filter {
        Filter::Nearest => vk::Filter::NEAREST,
        Filter::Linear => vk::Filter::LINEAR,
    }
}

impl Device {
    /// Create a sampler from a full description.
    ///
    /// Numbers that are not finite are replaced by the neutral value
    /// (anisotropy 1, bias 0, the full LOD range), and anisotropy, LOD
    /// bias and the LOD range are clamped to what the adapter allows.
    ///
    /// # Errors
    ///
    /// Creation errors from the driver.
    pub fn create_sampler_with(&self, info: &SamplerInfo) -> Result<Sampler, PipelineError> {
        let shared = &self.shared;
        // Hostile numbers are sanitised here rather than handed to the
        // driver: a value that is not finite becomes the neutral one, and
        // everything is clamped to what the adapter states.
        let finite = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let anisotropy =
            finite(info.anisotropy, 1.0).clamp(1.0, shared.caps.limits.max_anisotropy.max(1.0));
        let bias_limit = shared.caps.max_sampler_lod_bias.max(0.0);
        let lod_bias = finite(info.lod_bias, 0.0).clamp(-bias_limit, bias_limit);
        let lod_min = finite(info.lod_min, 0.0).clamp(0.0, 1000.0);
        let lod_max = if info.lod_max.is_nan() {
            1000.0
        } else {
            info.lod_max
        }
        .clamp(lod_min, 1000.0);
        let mut create = vk::SamplerCreateInfo::default()
            .min_filter(filter(info.min))
            .mag_filter(filter(info.mag))
            .mipmap_mode(match info.mip {
                Filter::Nearest => vk::SamplerMipmapMode::NEAREST,
                Filter::Linear => vk::SamplerMipmapMode::LINEAR,
            })
            .address_mode_u(info.wrap_u.to_vk())
            .address_mode_v(info.wrap_v.to_vk())
            .address_mode_w(info.wrap_w.to_vk())
            .mip_lod_bias(lod_bias)
            .min_lod(lod_min)
            .max_lod(lod_max)
            .anisotropy_enable(anisotropy > 1.0)
            .max_anisotropy(anisotropy)
            .border_color(match info.border {
                BorderColor::TransparentBlack => vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
                BorderColor::OpaqueBlack => vk::BorderColor::FLOAT_OPAQUE_BLACK,
                BorderColor::OpaqueWhite => vk::BorderColor::FLOAT_OPAQUE_WHITE,
            });
        if let Some(compare) = info.compare {
            create = create.compare_enable(true).compare_op(compare.to_vk());
        }
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the sampler.
        let sampler = unsafe {
            shared
                .device
                .create_sampler(&create, Some(&shared.alloc_cbs()))
        }
        .map_err(|code| creation("vkCreateSampler", code))?;
        Ok(Sampler {
            inner: Rc::new(SamplerInner {
                shared: Rc::clone(shared),
                sampler,
                linear: [info.min, info.mag, info.mip].contains(&Filter::Linear),
            }),
        })
    }
}
