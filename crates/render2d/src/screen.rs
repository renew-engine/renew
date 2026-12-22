//! Screen passes: one image drawn over a rectangle of the target.
//!
//! The built-in pass is the pixel-perfect upscaler: a game renders its
//! world into a small target at its virtual resolution and this draws it
//! into the window at the scale [`crate::fit_screen`] chose, nearest for
//! integer scales or sharp-bilinear for fractional ones, shifted by the
//! sub-pixel camera fraction so motion stays smooth. The same pass runs
//! any fragment stage a game supplies, which is the hook for screen-space
//! effects (colour grading, scanlines, distortion, palette swaps): the
//! interface is documented in `shaders/screen.vert`.

use renew_math::{Rect, Vec2};
use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendState, ColorTargetState, Device, Draw, DrawList,
    Extent, Filter, Format, GraphicsPipeline, GraphicsPipelineDesc, Image, LayoutEntry, Sampler,
    SamplerInfo, Stages, Wrap,
};

use crate::Render2dError;
use crate::fit::ScreenFit;
use crate::world::f32_bytes;

static SCREEN_VS: &[u8] = include_bytes!("../shaders/screen.vert.spv");
static SCREEN_FS: &[u8] = include_bytes!("../shaders/screen.frag.spv");

/// How the upscaler samples between source texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpscaleFilter {
    /// Each target pixel takes the nearest source texel: exact at
    /// integer scales, uneven texel widths at fractional ones.
    #[default]
    Nearest,
    /// Each source texel keeps a solid core and only the one-pixel band
    /// where two texels meet is blended: crisp pixel art at any scale.
    SharpBilinear,
    /// Plain bilinear: soft, for painted art.
    Linear,
}

/// An image a [`ScreenPass`] can draw: the image bound with a sampler.
pub struct ScreenSource {
    group: BindGroup,
    extent: Extent,
    filter: Filter,
}

impl ScreenSource {
    /// The source image's size in texels.
    #[must_use]
    pub fn extent(&self) -> Extent {
        self.extent
    }
}

impl core::fmt::Debug for ScreenSource {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ScreenSource")
            .field("extent", &self.extent)
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

/// A full-target pass sampling one image: the upscaler, or a custom
/// screen effect.
pub struct ScreenPass {
    pipeline: GraphicsPipeline,
    layout: BindGroupLayout,
    nearest: Sampler,
    linear: Sampler,
    format: Format,
}

impl ScreenPass {
    /// The built-in upscaler for targets of `format`; it replaces what
    /// it covers (no blending).
    ///
    /// # Errors
    ///
    /// The rendering crate's errors building the pipeline or samplers.
    pub fn upscaler(device: &Device, format: Format) -> Result<Self, Render2dError> {
        Self::build(device, format, SCREEN_FS, None)
    }

    /// A pass running `fragment_spirv`, compiled against the interface in
    /// `shaders/screen.vert` (set 0 binding 0 a `sampler2D`, the 64-byte
    /// push block with eight effect parameters, the source UV at location
    /// 0), blending by `blend` or replacing when `None`.
    ///
    /// # Errors
    ///
    /// The rendering crate's errors; a fragment stage that does not match
    /// the interface is refused there as invalid SPIR-V or a layout
    /// mismatch.
    pub fn custom(
        device: &Device,
        format: Format,
        fragment_spirv: &[u8],
        blend: Option<BlendState>,
    ) -> Result<Self, Render2dError> {
        Self::build(device, format, fragment_spirv, blend)
    }

    fn build(
        device: &Device,
        format: Format,
        fragment: &[u8],
        blend: Option<BlendState>,
    ) -> Result<Self, Render2dError> {
        let layout =
            device.create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?;
        let target = match blend {
            Some(state) => ColorTargetState::blended(format, state),
            None => ColorTargetState::opaque(format),
        };
        let targets = [target];
        let pipeline = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(SCREEN_VS, fragment)
                .bind_groups(&[&layout])
                .push_constants(64)
                .color_targets(&targets),
        )?;
        let nearest = device.create_sampler_with(&SamplerInfo::nearest())?;
        let linear = device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        Ok(Self {
            pipeline,
            layout,
            nearest,
            linear,
            format,
        })
    }

    /// The colour format of the passes this draws in.
    #[must_use]
    pub fn format(&self) -> Format {
        self.format
    }

    /// Bind `image` (a plain 2D image: a render target, a texture) for
    /// drawing, sampled by `filter` and clamped at its edges. Make one per
    /// image and keep it; it is rebuilt only when the image is.
    ///
    /// # Errors
    ///
    /// The rendering crate's error creating the bind group.
    pub fn source(
        &self,
        device: &Device,
        image: &Image,
        filter: Filter,
    ) -> Result<ScreenSource, Render2dError> {
        let sampler = match filter {
            Filter::Nearest => &self.nearest,
            Filter::Linear => &self.linear,
        };
        let group =
            device.create_bind_group(&self.layout, &[BindEntry::image(0, image, sampler)])?;
        Ok(ScreenSource {
            group,
            extent: image.extent(),
            filter,
        })
    }

    /// Draw `source_rect` (source texels) of `source` over `dest` (target
    /// pixels of a `target`-sized target), passing `params` to the
    /// fragment stage.
    pub fn draw(
        &self,
        source: &ScreenSource,
        dest: Rect,
        target: Vec2,
        source_rect: Rect,
        params: [f32; 8],
        list: &mut DrawList,
    ) {
        #[allow(clippy::cast_precision_loss, reason = "image sides sit far below 2^24")]
        let size = Vec2::new(source.extent.width as f32, source.extent.height as f32);
        let to_ndc = |p: Vec2| Vec2::new(2.0 * p.x / target.x - 1.0, 2.0 * p.y / target.y - 1.0);
        let d0 = to_ndc(dest.min);
        let d1 = to_ndc(dest.max);
        let s0 = Vec2::new(source_rect.min.x / size.x, source_rect.min.y / size.y);
        let s1 = Vec2::new(source_rect.max.x / size.x, source_rect.max.y / size.y);
        let bytes = f32_bytes::<16, 64>([
            d0.x, d0.y, d1.x, d1.y, s0.x, s0.y, s1.x, s1.y, params[0], params[1], params[2],
            params[3], params[4], params[5], params[6], params[7],
        ]);
        list.push_with(
            Draw::new(&self.pipeline)
                .bind(0, &source.group)
                .vertices(0, 6),
            &bytes,
        );
    }

    /// Draw a low-resolution `source` into a `window`-sized target where
    /// `fit` places it, shifted by the sub-pixel camera `fraction`
    /// ([`crate::subpixel_camera`]; zero when the source is exactly the
    /// virtual size). A source one texel larger than the virtual size on
    /// each axis supplies the edge the shift uncovers. Clear the pass to
    /// the letterbox colour; this covers only `fit.viewport`.
    ///
    /// `filter` should match the filter `source` was bound with:
    /// [`UpscaleFilter::Nearest`] and [`UpscaleFilter::SharpBilinear`]
    /// want a source bound nearest and linear respectively.
    pub fn upscale(
        &self,
        source: &ScreenSource,
        fit: &ScreenFit,
        window: Vec2,
        fraction: Vec2,
        filter: UpscaleFilter,
        list: &mut DrawList,
    ) {
        #[allow(clippy::cast_precision_loss, reason = "image sides sit far below 2^24")]
        let size = Vec2::new(source.extent.width as f32, source.extent.height as f32);
        let spare = (size - fit.virtual_size) * 0.5;
        let start = spare - fraction;
        let source_rect = Rect::from_min_size(start, fit.virtual_size);
        let mode = match filter {
            UpscaleFilter::SharpBilinear => 1.0,
            UpscaleFilter::Nearest | UpscaleFilter::Linear => 0.0,
        };
        self.draw(
            source,
            fit.viewport,
            window,
            source_rect,
            [mode, fit.scale.x, fit.scale.y, 0.0, 0.0, 0.0, 0.0, 0.0],
            list,
        );
    }
}

impl core::fmt::Debug for ScreenPass {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ScreenPass")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}
