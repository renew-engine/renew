//! The device half: one shader pair, two pipelines (source-over and
//! multiply), one instance buffer, one uniform buffer of pages, and the
//! textures draws sample. Everything that touches `renew_rhi` lives here.

use std::sync::Arc;

use renew_font::GlyphAtlas;
use renew_math::Vec2;
use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendComponent, BlendFactor, BlendState, Buffer,
    BufferUsage, BufferWrite, ColorTargetState, Device, Draw, DrawList, Extent, Facing, Filter,
    Format, GraphicsPipeline, GraphicsPipelineDesc, Image, ImageDesc, ImageRegion, LayoutEntry,
    PipelineError, Sampler, SamplerInfo, ScissorRect, Stages, StepMode, TargetError, VertexAttr,
    VertexFormat, VertexLayout, Viewport, Wrap,
};

use crate::canvas::{Canvas, ImageId, TextureRef};
use crate::instance::{Compositing, INSTANCE_STRIDE, PAGE_BYTES};
use crate::mask::MaskAtlas;

/// Vertex stage SPIR-V, compiled offline (the record lives beside the source).
static CANVAS_VS_SPV: &[u8] = include_bytes!("../shaders/canvas.vert.spv");
/// Fragment stage SPIR-V.
static CANVAS_FS_SPV: &[u8] = include_bytes!("../shaders/canvas.frag.spv");

const fn attr(location: u32) -> VertexAttr {
    VertexAttr {
        location,
        format: VertexFormat::Float32x4,
        offset: location * 16,
    }
}

/// The per-instance record: eleven four-float groups and the two flag
/// words. `canvas.vert`'s attribute list and `instance.rs`'s encoder
/// describe the same 184 bytes.
const INSTANCE_ATTRIBUTES: [VertexAttr; 12] = [
    attr(0),
    attr(1),
    attr(2),
    attr(3),
    attr(4),
    attr(5),
    attr(6),
    attr(7),
    attr(8),
    attr(9),
    attr(10),
    VertexAttr {
        location: 11,
        format: VertexFormat::Uint32x2,
        offset: 176,
    },
];

/// What can go wrong on the device half.
#[derive(Debug)]
#[non_exhaustive]
pub enum CanvasError {
    /// Shader, sampler, bind group or pipeline creation failed.
    Pipeline(PipelineError),
    /// Buffer or image creation, or an upload, failed.
    Target(TargetError),
    /// An image's byte count does not match its dimensions.
    ImageSize {
        /// Width asked for, in pixels.
        width: u32,
        /// Height asked for, in pixels.
        height: u32,
        /// Bytes supplied; `width * height * 4` were needed.
        bytes: usize,
    },
    /// The handle names an image that was removed or never existed.
    StaleImage,
}

impl core::fmt::Display for CanvasError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Pipeline(error) => write!(f, "building the canvas pipeline: {error}"),
            Self::Target(error) => write!(f, "building the canvas renderer's resources: {error}"),
            Self::ImageSize {
                width,
                height,
                bytes,
            } => write!(
                f,
                "an image of {width}x{height} pixels needs {} bytes of RGBA8, got {bytes}",
                u64::from(*width) * u64::from(*height) * 4
            ),
            Self::StaleImage => f.write_str("the image handle is stale"),
        }
    }
}

impl std::error::Error for CanvasError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pipeline(error) => Some(error),
            Self::Target(error) => Some(error),
            Self::ImageSize { .. } | Self::StaleImage => None,
        }
    }
}

impl From<PipelineError> for CanvasError {
    fn from(error: PipelineError) -> Self {
        Self::Pipeline(error)
    }
}

impl From<TargetError> for CanvasError {
    fn from(error: TargetError) -> Self {
        Self::Target(error)
    }
}

/// Pixels for a new canvas image, and how they are read.
#[derive(Clone, Copy, Debug)]
pub struct ImageSource<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 rows, top row first: `width * height * 4` bytes.
    pub rgba8: &'a [u8],
    /// How samples between texels are resolved. Linear by default.
    pub filter: Filter,
    /// What a sample outside the image reads. Clamped by default.
    pub wrap: Wrap,
    /// The bytes are display-encoded colour (decoded on sampling). True by
    /// default; false for data that is already linear.
    pub srgb: bool,
    /// The colour channels are already multiplied by alpha. False by
    /// default: straight-alpha pixels are multiplied once, at upload, so
    /// that filtering between an opaque texel and a transparent one never
    /// drags in the transparent texel's colour.
    pub premultiplied: bool,
}

impl<'a> ImageSource<'a> {
    /// Authored sRGB pixels with straight alpha, sampled linearly, clamped.
    #[must_use]
    pub const fn new(width: u32, height: u32, rgba8: &'a [u8]) -> Self {
        Self {
            width,
            height,
            rgba8,
            filter: Filter::Linear,
            wrap: Wrap::ClampToEdge,
            srgb: true,
            premultiplied: false,
        }
    }

    /// With another filter (nearest for pixel art).
    #[must_use]
    pub const fn filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    /// With another behaviour outside the image.
    #[must_use]
    pub const fn wrap(mut self, wrap: Wrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// Bytes that are already linear rather than display-encoded.
    #[must_use]
    pub const fn linear_data(mut self) -> Self {
        self.srgb = false;
        self
    }

    /// Colour channels already multiplied by alpha.
    #[must_use]
    pub const fn premultiplied(mut self, premultiplied: bool) -> Self {
        self.premultiplied = premultiplied;
        self
    }
}

struct ImageSlot {
    generation: u32,
    group: Option<BindGroup>,
    image: Option<Image>,
    width: u32,
    height: u32,
    /// How pixels handed to [`CanvasRenderer::update_image`] are stored:
    /// multiplied by their alpha first, and through which transfer.
    upload: Upload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upload {
    /// Stored as given.
    AsIs,
    /// Straight alpha, linear values: multiply.
    Multiply,
    /// Straight alpha, display-encoded: decode, multiply, encode.
    MultiplyEncoded,
}

/// Append `rgba8` to `out` with colour multiplied by alpha. Encoded
/// colour is decoded first and encoded again, so that the product is
/// taken in linear light.
fn premultiply_into(out: &mut Vec<u8>, rgba8: &[u8], encoded: bool) {
    out.reserve(rgba8.len());
    let (pixels, _) = rgba8.as_chunks::<4>();
    for &[r, g, b, a] in pixels {
        match a {
            255 => out.extend_from_slice(&[r, g, b, a]),
            0 => out.extend_from_slice(&[0; 4]),
            _ => {
                let k = f32::from(a) / 255.0;
                let channel = |c: u8| {
                    let c = f32::from(c) / 255.0;
                    let v = if encoded {
                        renew_math::linear_to_srgb(renew_math::srgb_to_linear(c) * k)
                    } else {
                        c * k
                    };
                    // In 0..=255 by construction.
                    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
                };
                out.extend_from_slice(&[channel(r), channel(g), channel(b), a]);
            }
        }
    }
}

struct AtlasTexture {
    image: Image,
    group: BindGroup,
    width: u32,
    height: u32,
    /// Bytes per atlas texel this texture was built for: one or three.
    channels: usize,
}

/// Draws recorded [`Canvas`] frames.
///
/// Owns the pipelines, the per-frame buffers (grown when a frame needs
/// more, never shrunk), the image table and the glyph-atlas textures. One
/// renderer serves one render target format; like everything on the
/// device it is single-threaded.
pub struct CanvasRenderer {
    format: Format,
    pipeline: GraphicsPipeline,
    multiply: GraphicsPipeline,
    screen: GraphicsPipeline,
    texture_layout: BindGroupLayout,
    page_layout: BindGroupLayout,
    white: BindGroup,
    /// One transparent texel: what a removed image draws.
    clear: BindGroup,
    linear: Sampler,
    images: Vec<ImageSlot>,
    free: Vec<u32>,
    instances: Buffer,
    pages: Buffer,
    /// Triangle corners of strokes composited once, read by their cells.
    cells: Buffer,
    page_group: BindGroup,
    coverage: Option<AtlasTexture>,
    sdf: Option<AtlasTexture>,
    /// One texture per page of the canvas's mask atlas.
    masks: Vec<Option<AtlasTexture>>,
    /// The page generations the mask textures mirror.
    mask_generations: Vec<u32>,
    scratch: Vec<u8>,
    draw_calls: u32,
    viewport: Option<(Viewport, ScissorRect)>,
    /// How many texture slots of the last frame named an image that is gone.
    stale_slots: u32,
    /// Shared with the canvas whose glyph atlases the textures mirror.
    pairing: Option<Arc<()>>,
}

impl core::fmt::Debug for CanvasRenderer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CanvasRenderer")
            .field("format", &self.format)
            .field("images", &(self.images.len() - self.free.len()))
            .field("instance_capacity", &self.instances.capacity())
            .field("page_capacity", &self.pages.capacity())
            .field("draw_calls", &self.draw_calls)
            .finish_non_exhaustive()
    }
}

/// The scissor for a batch: its clip bounds (canvas pixels) moved into
/// the target by `origin`, held inside the canvas's rectangle and the
/// caller's viewport, rounded outwards. `None` when nothing is left.
fn scissor_of(
    bounds: [f32; 4],
    origin: Vec2,
    size: Vec2,
    viewport: Option<(Viewport, ScissorRect)>,
) -> Option<ScissorRect> {
    let mut x0 = bounds[0].max(0.0) + origin.x;
    let mut y0 = bounds[1].max(0.0) + origin.y;
    let mut x1 = bounds[2].min(size.x) + origin.x;
    let mut y1 = bounds[3].min(size.y) + origin.y;
    if let Some((_, limit)) = viewport {
        x0 = x0.max(limit.x as f32);
        y0 = y0.max(limit.y as f32);
        // Added in floats: a caller's rectangle may reach past u32.
        x1 = x1.min(limit.x as f32 + limit.width as f32);
        y1 = y1.min(limit.y as f32 + limit.height as f32);
    }
    let (x0, y0) = (x0.max(0.0).floor(), y0.max(0.0).floor());
    let (x1, y1) = (x1.ceil(), y1.ceil());
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    Some(ScissorRect::new(
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    ))
}

fn page_group(
    device: &Device,
    layout: &BindGroupLayout,
    pages: &Buffer,
    cells: &Buffer,
) -> Result<BindGroup, CanvasError> {
    Ok(device.create_bind_group(
        layout,
        &[
            BindEntry::uniform(0, pages, 0, PAGE_BYTES),
            BindEntry::storage(1, cells, 0, cells.capacity()),
        ],
    )?)
}

/// The cell buffer's first size: a few hundred stroke triangles.
const FIRST_CELL_BYTES: usize = 16 * 1024;

impl CanvasRenderer {
    /// A renderer for targets of `format`.
    ///
    /// # Errors
    ///
    /// Whatever the device reports while building the pipelines and the
    /// first buffers.
    pub fn new(device: &Device, format: Format) -> Result<Self, CanvasError> {
        let texture_layout =
            device.create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?;
        // The uniform pages, and the triangle corners stroke cells read.
        let page_layout = device.create_bind_group_layout(&[
            LayoutEntry::uniform_dynamic(0, Stages::BOTH),
            LayoutEntry::storage(1, Stages::FRAGMENT),
        ])?;
        let layouts = [VertexLayout {
            // The stride is a small constant.
            stride: INSTANCE_STRIDE as u32,
            step: StepMode::Instance,
            attributes: &INSTANCE_ATTRIBUTES,
        }];
        let groups = [
            &texture_layout,
            &texture_layout,
            &texture_layout,
            &page_layout,
        ];
        let build = |blend: BlendState| {
            device.create_graphics_pipeline(
                &GraphicsPipelineDesc::new(CANVAS_VS_SPV, CANVAS_FS_SPV)
                    .vertex_layouts(&layouts)
                    .bind_groups(&groups)
                    .color_targets(&[ColorTargetState::blended(format, blend)])
                    // Mirrored transforms reverse a quad's winding and
                    // must still draw.
                    .facing(Facing::Both),
            )
        };
        let pipeline = build(BlendState::PREMULTIPLIED)?;
        // dst * src + dst * (1 - src.a): darkens by the premultiplied
        // source, in proportion to its coverage; target alpha is kept.
        let multiply = build(BlendState {
            color: BlendComponent::add(BlendFactor::DstColor, BlendFactor::OneMinusSrcAlpha),
            alpha: BlendComponent::add(BlendFactor::Zero, BlendFactor::One),
        })?;
        // src + dst * (1 - src): lightens, saturating gently.
        let screen = build(BlendState {
            color: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcColor),
            alpha: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcAlpha),
        })?;

        let linear = device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        let white_image = device.create_image(&ImageDesc::texture(
            Format::Rgba8Unorm,
            Extent {
                width: 1,
                height: 1,
            },
        ))?;
        white_image.write(ImageRegion::level(&white_image, 0, 0), &[255; 4])?;
        let white = device.create_bind_group(
            &texture_layout,
            &[BindEntry::image(0, &white_image, &linear)],
        )?;

        let clear_image = device.create_image(&ImageDesc::texture(
            Format::Rgba8Unorm,
            Extent {
                width: 1,
                height: 1,
            },
        ))?;
        clear_image.write(ImageRegion::level(&clear_image, 0, 0), &[0; 4])?;
        let clear = device.create_bind_group(
            &texture_layout,
            &[BindEntry::image(0, &clear_image, &linear)],
        )?;

        let instances = device.create_buffer(INSTANCE_STRIDE * 1024, BufferUsage::PerFrame)?;
        let pages = device.create_buffer(PAGE_BYTES, BufferUsage::PerFrame)?;
        let cells = device.create_buffer(FIRST_CELL_BYTES, BufferUsage::PerFrame)?;
        let page_group = page_group(device, &page_layout, &pages, &cells)?;
        Ok(Self {
            format,
            pipeline,
            multiply,
            screen,
            texture_layout,
            page_layout,
            white,
            clear,
            linear,
            images: Vec::new(),
            free: Vec::new(),
            instances,
            pages,
            cells,
            page_group,
            coverage: None,
            sdf: None,
            masks: Vec::new(),
            mask_generations: Vec::new(),
            scratch: Vec::new(),
            draw_calls: 0,
            viewport: None,
            stale_slots: 0,
            pairing: None,
        })
    }

    /// Move the renderer to a new target of the same format: replace the
    /// per-frame buffers, which belong to the target they were last drawn
    /// with. Call it when that target has been replaced — an offscreen
    /// target recreated at another size — before the next frame. Images,
    /// glyph textures and pipelines are kept.
    ///
    /// # Errors
    ///
    /// What the device reports for a buffer it cannot create.
    pub fn retarget(&mut self, device: &Device) -> Result<(), CanvasError> {
        self.instances = device.create_buffer(self.instances.capacity(), BufferUsage::PerFrame)?;
        self.pages = device.create_buffer(self.pages.capacity(), BufferUsage::PerFrame)?;
        self.cells = device.create_buffer(self.cells.capacity(), BufferUsage::PerFrame)?;
        self.page_group = page_group(device, &self.page_layout, &self.pages, &self.cells)?;
        Ok(())
    }

    /// The target format this renderer's pipelines were built for.
    #[must_use]
    pub fn format(&self) -> Format {
        self.format
    }

    fn insert(
        &mut self,
        image: Image,
        group: BindGroup,
        premultiplied: bool,
        upload: Upload,
    ) -> ImageId {
        let extent = image.extent();
        let slot = ImageSlot {
            generation: 0,
            group: Some(group),
            image: Some(image),
            width: extent.width,
            height: extent.height,
            upload,
        };
        if let Some(index) = self.free.pop()
            && let Some(held) = self.images.get_mut(index as usize)
        {
            let generation = held.generation.wrapping_add(1);
            *held = ImageSlot { generation, ..slot };
            return ImageId {
                index,
                generation,
                premultiplied,
            };
        }
        let index = u32::try_from(self.images.len()).unwrap_or(u32::MAX);
        self.images.push(slot);
        ImageId {
            index,
            generation: 0,
            premultiplied,
        }
    }

    /// Upload pixels as an image the canvas can draw.
    ///
    /// Straight-alpha pixels are multiplied by their alpha here (in linear
    /// light), and the image is stored and sampled premultiplied. A
    /// linearly filtered image gets a full mip chain, so that it stays
    /// steady when drawn smaller than it is.
    ///
    /// # Errors
    ///
    /// [`CanvasError::ImageSize`] when the byte count does not match the
    /// dimensions (or either is zero); otherwise what the device reports.
    pub fn create_image(
        &mut self,
        device: &Device,
        source: &ImageSource<'_>,
    ) -> Result<ImageId, CanvasError> {
        let needed = u64::from(source.width) * u64::from(source.height) * 4;
        if needed == 0 || source.rgba8.len() as u64 != needed {
            return Err(CanvasError::ImageSize {
                width: source.width,
                height: source.height,
                bytes: source.rgba8.len(),
            });
        }
        let format = if source.srgb {
            Format::Rgba8Srgb
        } else {
            Format::Rgba8Unorm
        };
        let desc = ImageDesc::texture(
            format,
            Extent {
                width: source.width,
                height: source.height,
            },
        );
        // Pixel art asked for by `Filter::Nearest` keeps its one level:
        // its texels are meant to be seen.
        let mipped = source.filter == Filter::Linear && source.width.max(source.height) > 1;
        let image = device.create_image(&if mipped { desc.full_mips() } else { desc })?;
        let upload = match (source.premultiplied, source.srgb) {
            (true, _) => Upload::AsIs,
            (false, false) => Upload::Multiply,
            (false, true) => Upload::MultiplyEncoded,
        };
        if upload == Upload::AsIs {
            image.write(ImageRegion::level(&image, 0, 0), source.rgba8)?;
        } else {
            self.scratch.clear();
            premultiply_into(
                &mut self.scratch,
                source.rgba8,
                upload == Upload::MultiplyEncoded,
            );
            image.write(ImageRegion::level(&image, 0, 0), &self.scratch)?;
        }
        if image.mip_levels() > 1 {
            image.generate_mips()?;
        }
        let info = match source.filter {
            Filter::Nearest => SamplerInfo::nearest(),
            Filter::Linear => SamplerInfo::linear(),
        }
        .wrap(source.wrap);
        let sampler = device.create_sampler_with(&info)?;
        let group = device.create_bind_group(
            &self.texture_layout,
            &[BindEntry::image(0, &image, &sampler)],
        )?;
        Ok(self.insert(image, group, true, upload))
    }

    /// Make an image the caller already owns drawable: a render target, a
    /// video frame, another system's texture. `sampler` defaults to linear
    /// across whatever mip levels the image has, clamped. Say
    /// `premultiplied` when its colour already carries its alpha (anything
    /// rendered by this engine's blending does); an image registered as
    /// straight alpha is multiplied after filtering, which darkens edges
    /// between opaque and transparent texels.
    ///
    /// # Errors
    ///
    /// What the device reports while building the bind group.
    pub fn register_image(
        &mut self,
        device: &Device,
        image: &Image,
        sampler: Option<&Sampler>,
        premultiplied: bool,
    ) -> Result<ImageId, CanvasError> {
        let sampler = sampler.unwrap_or(&self.linear);
        let group = device
            .create_bind_group(&self.texture_layout, &[BindEntry::image(0, image, sampler)])?;
        Ok(self.insert(image.clone(), group, premultiplied, Upload::AsIs))
    }

    fn slot(&self, image: ImageId) -> Option<&ImageSlot> {
        self.images
            .get(image.index as usize)
            .filter(|slot| slot.generation == image.generation && slot.group.is_some())
    }

    /// Replace a rectangle of an image created by [`Self::create_image`]
    /// with new RGBA8 pixels (`width * height * 4` bytes), read the way
    /// the image's own pixels were; its mip levels are rebuilt.
    ///
    /// # Errors
    ///
    /// [`CanvasError::StaleImage`] for a removed image,
    /// [`CanvasError::ImageSize`] for a wrong byte count or a rectangle
    /// reaching outside the image; otherwise what the device reports.
    pub fn update_image(
        &mut self,
        image: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<(), CanvasError> {
        let slot = self.slot(image).ok_or(CanvasError::StaleImage)?;
        let needed = u64::from(width) * u64::from(height) * 4;
        let fits = u64::from(x) + u64::from(width) <= u64::from(slot.width)
            && u64::from(y) + u64::from(height) <= u64::from(slot.height);
        if needed == 0 || rgba8.len() as u64 != needed || !fits {
            return Err(CanvasError::ImageSize {
                width,
                height,
                bytes: rgba8.len(),
            });
        }
        let upload = slot.upload;
        let Some(texture) = slot.image.clone() else {
            return Ok(());
        };
        let region = ImageRegion::rect(0, 0, x, y, width, height);
        if upload == Upload::AsIs {
            texture.write(region, rgba8)?;
        } else {
            self.scratch.clear();
            premultiply_into(&mut self.scratch, rgba8, upload == Upload::MultiplyEncoded);
            texture.write(region, &self.scratch)?;
        }
        if texture.mip_levels() > 1 {
            texture.generate_mips()?;
        }
        Ok(())
    }

    /// Forget an image. Draws already recorded with its handle, and any
    /// later ones, draw nothing.
    pub fn remove_image(&mut self, image: ImageId) {
        if self.slot(image).is_none() {
            return;
        }
        if let Some(slot) = self.images.get_mut(image.index as usize) {
            slot.group = None;
            slot.image = None;
            self.free.push(image.index);
        }
    }

    /// The pixel size of a registered image.
    #[must_use]
    pub fn image_size(&self, image: ImageId) -> Option<Vec2> {
        self.slot(image)
            .map(|slot| Vec2::new(slot.width as f32, slot.height as f32))
    }

    /// Copy `texels` atlas texels (one or three bytes each) into `out`
    /// as the bytes the glyph texture stores: unchanged for one channel,
    /// widened to RGBA for three.
    fn pack_texels(out: &mut Vec<u8>, texels: &[u8], channels: usize) {
        if channels == 3 {
            let (triples, _) = texels.as_chunks::<3>();
            for [r, g, b] in triples {
                out.extend_from_slice(&[*r, *g, *b, 255]);
            }
        } else {
            out.extend_from_slice(texels);
        }
    }

    fn sync_atlas(
        device: &Device,
        layout: &BindGroupLayout,
        sampler: &Sampler,
        scratch: &mut Vec<u8>,
        atlas: &mut GlyphAtlas,
        texture: &mut Option<AtlasTexture>,
        whole: bool,
    ) -> Result<(), CanvasError> {
        let (width, height) = (atlas.width(), atlas.height());
        if width == 0 || height == 0 {
            return Ok(());
        }
        // One byte per texel for coverage and plain distance fields; a
        // multi-channel field has three, stored as RGBA.
        let channels = if atlas.channels() == 3 { 3usize } else { 1 };
        let stored = if channels == 3 { 4usize } else { 1 };
        let current = texture.as_ref().filter(|held| {
            held.width == width && held.height == height && held.channels == channels
        });
        let pixels = atlas.pixels();
        scratch.clear();
        if let Some(held) = current {
            if whole {
                // The texture last mirrored another canvas's atlas.
                Self::pack_texels(scratch, pixels, channels);
                held.image
                    .write(ImageRegion::level(&held.image, 0, 0), scratch)?;
            } else if let Some(dirty) = atlas.dirty_bounds()
                && dirty.width > 0
                && dirty.height > 0
            {
                // The changed rows, packed tightly for the upload.
                for row in dirty.y..dirty.y + dirty.height {
                    let start = (row * width + dirty.x) as usize * channels;
                    if let Some(span) = pixels.get(start..start + dirty.width as usize * channels) {
                        Self::pack_texels(scratch, span, channels);
                    }
                }
                if scratch.len() == (dirty.width * dirty.height) as usize * stored {
                    held.image.write(
                        ImageRegion::rect(0, 0, dirty.x, dirty.y, dirty.width, dirty.height),
                        scratch,
                    )?;
                }
            }
        } else {
            let format = if channels == 3 {
                Format::Rgba8Unorm
            } else {
                Format::R8Unorm
            };
            let image =
                device.create_image(&ImageDesc::texture(format, Extent { width, height }))?;
            Self::pack_texels(scratch, pixels, channels);
            image.write(ImageRegion::level(&image, 0, 0), scratch)?;
            let group =
                device.create_bind_group(layout, &[BindEntry::image(0, &image, sampler)])?;
            *texture = Some(AtlasTexture {
                image,
                group,
                width,
                height,
                channels,
            });
        }
        atlas.clear_dirty();
        Ok(())
    }

    /// Mirror one page of the canvas's path-mask atlas: recreate the
    /// texture when the page grew, send all of it when it was repacked or
    /// last mirrored another canvas, otherwise send the rows that changed.
    #[expect(
        clippy::too_many_arguments,
        reason = "the renderer's pieces, borrowed apart"
    )]
    fn sync_mask_page(
        device: &Device,
        layout: &BindGroupLayout,
        sampler: &Sampler,
        atlas: &MaskAtlas,
        page: usize,
        texture: &mut Option<AtlasTexture>,
        generation: &mut u32,
        whole: bool,
    ) -> Result<(), CanvasError> {
        let (width, height) = (atlas.width(), atlas.height(page));
        if width == 0 || height == 0 {
            return Ok(());
        }
        let pixels = atlas.pixels(page);
        let current = texture
            .as_ref()
            .filter(|held| held.width == width && held.height == height);
        if let Some(held) = current {
            if whole || *generation != atlas.generation(page) {
                held.image
                    .write(ImageRegion::level(&held.image, 0, 0), pixels)?;
            } else if let Some([_, y, w, h]) = atlas.dirty(page)
                && w > 0
                && h > 0
                && y + h <= height
            {
                // Whole rows: they are contiguous in the page image.
                let start = (y * width) as usize;
                if let Some(rows) = pixels.get(start..start + (h * width) as usize) {
                    held.image
                        .write(ImageRegion::rect(0, 0, 0, y, width, h), rows)?;
                }
            }
        } else {
            let image = device.create_image(&ImageDesc::texture(
                Format::R8Unorm,
                Extent { width, height },
            ))?;
            image.write(ImageRegion::level(&image, 0, 0), pixels)?;
            let group =
                device.create_bind_group(layout, &[BindEntry::image(0, &image, sampler)])?;
            *texture = Some(AtlasTexture {
                image,
                group,
                width,
                height,
                channels: 1,
            });
        }
        *generation = atlas.generation(page);
        Ok(())
    }

    /// Get the device ready to draw `canvas`: upload glyphs and path
    /// masks rasterised since the last call and grow the per-frame
    /// buffers if this frame needs more room. Call once per frame, after recording and before
    /// [`Self::writes`] and [`Self::draws`].
    ///
    /// # Errors
    ///
    /// What the device reports for an upload or a buffer it cannot grow.
    pub fn prepare(&mut self, device: &Device, canvas: &mut Canvas) -> Result<(), CanvasError> {
        // The glyph textures mirror one canvas's atlases. A canvas this
        // renderer did not prepare last is uploaded whole, not by its
        // changes — its changes are relative to somebody else's texture.
        let paired = match (&self.pairing, &canvas.text.pairing) {
            (Some(mine), Some(theirs)) => Arc::ptr_eq(mine, theirs),
            _ => false,
        };
        if !paired {
            let token = Arc::new(());
            canvas.text.pairing = Some(Arc::clone(&token));
            self.pairing = Some(token);
        }
        let whole = !paired;
        if let Some(atlas) = &mut canvas.text.coverage {
            Self::sync_atlas(
                device,
                &self.texture_layout,
                &self.linear,
                &mut self.scratch,
                atlas,
                &mut self.coverage,
                whole,
            )?;
        }
        if let Some(atlas) = &mut canvas.text.sdf {
            Self::sync_atlas(
                device,
                &self.texture_layout,
                &self.linear,
                &mut self.scratch,
                atlas,
                &mut self.sdf,
                whole,
            )?;
        }
        let pages = canvas.masks.page_count();
        if self.masks.len() < pages {
            self.masks.resize_with(pages, || None);
            self.mask_generations.resize(pages, 0);
        }
        for page in 0..pages {
            if let (Some(texture), Some(generation)) = (
                self.masks.get_mut(page),
                self.mask_generations.get_mut(page),
            ) {
                Self::sync_mask_page(
                    device,
                    &self.texture_layout,
                    &self.linear,
                    &canvas.masks,
                    page,
                    texture,
                    generation,
                    whole,
                )?;
            }
        }
        canvas.masks.clear_dirty();
        let needed = canvas.instance_bytes().len();
        if needed > self.instances.capacity() {
            let capacity = needed.checked_next_power_of_two().unwrap_or(needed);
            self.instances = device.create_buffer(capacity, BufferUsage::PerFrame)?;
        }
        let needed = canvas.all_page_bytes().len();
        let mut regroup = false;
        if needed > self.pages.capacity() {
            let capacity = needed.checked_next_power_of_two().unwrap_or(needed);
            self.pages = device.create_buffer(capacity, BufferUsage::PerFrame)?;
            regroup = true;
        }
        let needed = canvas.cell_bytes().len();
        if needed > self.cells.capacity() {
            let capacity = needed.checked_next_power_of_two().unwrap_or(needed);
            self.cells = device.create_buffer(capacity, BufferUsage::PerFrame)?;
            regroup = true;
        }
        if regroup {
            self.page_group = page_group(device, &self.page_layout, &self.pages, &self.cells)?;
        }
        Ok(())
    }

    /// This frame's buffer contents, for `Frame::writes`. The bytes are
    /// borrowed from `canvas`; nothing is copied until the frame renders.
    #[must_use]
    pub fn writes<'a>(&'a self, canvas: &'a Canvas) -> [BufferWrite<'a>; 3] {
        [
            BufferWrite::new(&self.instances, 0, canvas.instance_bytes()),
            BufferWrite::new(&self.pages, 0, canvas.all_page_bytes()),
            BufferWrite::new(&self.cells, 0, canvas.cell_bytes()),
        ]
    }

    fn group(&self, texture: TextureRef) -> &BindGroup {
        match texture {
            TextureRef::None => &self.white,
            // A removed image draws nothing rather than a blank box.
            TextureRef::Image(id) => self
                .slot(id)
                .and_then(|slot| slot.group.as_ref())
                .unwrap_or(&self.clear),
            TextureRef::GlyphCoverage => self
                .coverage
                .as_ref()
                .map_or(&self.clear, |atlas| &atlas.group),
            TextureRef::GlyphSdf => self.sdf.as_ref().map_or(&self.clear, |atlas| &atlas.group),
            TextureRef::PathMask(page) => self
                .masks
                .get(page as usize)
                .and_then(Option::as_ref)
                .map_or(&self.clear, |atlas| &atlas.group),
        }
    }

    /// Draw into part of the target instead of all of it: the rectangle,
    /// in physical pixels, that a canvas begun with
    /// [`Canvas::begin_frame_at`] at the same origin covers. Every draw
    /// then carries that viewport and a matching scissor. `None` (the
    /// default) draws to the whole target, or to whatever viewport the
    /// caller's own pass machinery applies.
    ///
    /// Offsets and sizes are held to 32 768 pixels (beyond any target a
    /// device can create), so that no arithmetic on them can overflow.
    pub fn set_viewport(&mut self, rect: Option<[u32; 4]>) {
        self.viewport = rect.map(|[x, y, width, height]| {
            const LIMIT: u32 = 32_768;
            let (x, y) = (x.min(LIMIT), y.min(LIMIT));
            let (width, height) = (width.min(LIMIT), height.min(LIMIT));
            (
                Viewport::new(x as f32, y as f32, width as f32, height as f32),
                ScissorRect::new(x, y, width, height),
            )
        });
    }

    /// Append the frame's draws to `list`, in painter's order: one per
    /// batch. Put the list in a pass over the scene, or in a pass of its
    /// own. [`Self::prepare`] must have seen this `canvas` first.
    pub fn draws(&mut self, canvas: &Canvas, list: &mut DrawList) {
        self.emit(canvas, &mut |draw| list.push(draw));
    }

    /// The frame's draws, in painter's order, handed one by one to `sink`:
    /// for composing into something other than a [`DrawList`] (a scene
    /// renderer's overlay phase, a list of your own).
    pub fn emit(&mut self, canvas: &Canvas, sink: &mut dyn FnMut(Draw)) {
        let mut count = 0u32;
        let mut stale = 0u32;
        let origin = canvas.origin();
        let size = canvas.physical_size();
        for batch in canvas.batches() {
            if batch.count == 0 {
                continue;
            }
            for texture in batch.textures {
                if let TextureRef::Image(id) = texture
                    && self.slot(id).is_none()
                {
                    stale += 1;
                }
            }
            let pipeline = match batch.compositing {
                Compositing::Over => &self.pipeline,
                Compositing::Multiply => &self.multiply,
                Compositing::Screen => &self.screen,
            };
            // A page offset is below the frame's page bytes, which fit a u32
            // long before a frame could hold that many gradients.
            let offset = batch.page.saturating_mul(PAGE_BYTES as u32);
            let draw = Draw::new(pipeline)
                .vertex_stream(0, &self.instances, 0)
                .vertices(0, 6)
                .instances(batch.first, batch.count)
                .bind(0, self.group(batch.textures[0]))
                .bind(1, self.group(batch.textures[1]))
                .bind(2, self.group(batch.textures[2]))
                .bind_dynamic(3, &self.page_group, &[offset]);
            // Nothing in the batch reaches outside the union of its clip
            // rectangles: scissor to it, inside the canvas's own rectangle.
            let Some(scissor) = scissor_of(batch.bounds, origin, size, self.viewport) else {
                continue;
            };
            let draw = draw.scissor(scissor);
            sink(match self.viewport {
                Some((viewport, _)) => draw.viewport(viewport),
                None => draw,
            });
            count += 1;
        }
        self.draw_calls = count;
        // Said once when it starts or changes, not every frame it persists.
        if stale != 0 && stale != self.stale_slots {
            renew_diag::warn!(
                "canvas: {stale} texture slot(s) this frame name an image that was removed; \n                 they draw nothing"
            );
        }
        self.stale_slots = stale;
    }

    /// How many draws the last [`Self::draws`] produced.
    #[must_use]
    pub fn draw_calls(&self) -> u32 {
        self.draw_calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attribute_list_packs_to_the_instance_stride() {
        let total: u32 = INSTANCE_ATTRIBUTES
            .iter()
            .map(|a| a.format.byte_len())
            .sum();
        assert_eq!(total as usize, INSTANCE_STRIDE);
        for (index, attribute) in INSTANCE_ATTRIBUTES.iter().enumerate() {
            assert_eq!(attribute.location as usize, index);
            assert_eq!(attribute.offset as usize, index * 16);
        }
    }

    #[test]
    fn a_batch_scissor_rounds_outwards_and_stays_inside_the_canvas() {
        let size = Vec2::new(800.0, 600.0);
        let whole = scissor_of([0.0, 0.0, 800.0, 600.0], Vec2::ZERO, size, None).unwrap();
        assert_eq!(
            (whole.x, whole.y, whole.width, whole.height),
            (0, 0, 800, 600)
        );
        let part = scissor_of([10.4, 20.6, 99.2, 50.0], Vec2::ZERO, size, None).unwrap();
        assert_eq!((part.x, part.y, part.width, part.height), (10, 20, 90, 30));
        let over = scissor_of(
            [-50.0, -50.0, 9000.0, 9000.0],
            Vec2::new(100.0, 40.0),
            size,
            None,
        );
        let over = over.unwrap();
        assert_eq!(
            (over.x, over.y, over.width, over.height),
            (100, 40, 800, 600)
        );
        assert!(scissor_of([10.0, 10.0, 10.0, 80.0], Vec2::ZERO, size, None).is_none());
    }

    #[test]
    fn a_viewport_reaching_past_u32_neither_overflows_nor_widens_the_scissor() {
        let size = Vec2::new(800.0, 600.0);
        let huge = Some((
            Viewport::new(10.0, 10.0, u32::MAX as f32, 5.0),
            ScissorRect::new(10, 10, u32::MAX, 5),
        ));
        let cut = scissor_of([0.0, 0.0, 800.0, 600.0], Vec2::ZERO, size, huge).unwrap();
        assert_eq!((cut.x, cut.y, cut.width, cut.height), (10, 10, 790, 5));
        let far = Some((
            Viewport::new(0.0, 0.0, 1.0, 1.0),
            ScissorRect::new(u32::MAX, u32::MAX, u32::MAX, u32::MAX),
        ));
        assert!(scissor_of([0.0, 0.0, 800.0, 600.0], Vec2::ZERO, size, far).is_none());
    }

    #[test]
    fn errors_say_what_went_wrong() {
        let size = CanvasError::ImageSize {
            width: 2,
            height: 2,
            bytes: 3,
        };
        assert!(size.to_string().contains("16 bytes"));
        assert!(std::error::Error::source(&size).is_none());
        let pipeline: CanvasError = PipelineError::InvalidSpirv {
            stage: "vertex",
            reason: "test fixture",
        }
        .into();
        assert!(
            pipeline
                .to_string()
                .starts_with("building the canvas pipeline")
        );
        assert!(std::error::Error::source(&pipeline).is_some());
        let target: CanvasError = TargetError::OutOfDeviceMemory {
            call: "vkAllocateMemory",
        }
        .into();
        assert!(
            target
                .to_string()
                .starts_with("building the canvas renderer's resources")
        );
        assert!(std::error::Error::source(&target).is_some());
        let stale = CanvasError::StaleImage;
        assert_eq!(stale.to_string(), "the image handle is stale");
        assert!(std::error::Error::source(&stale).is_none());
    }

    #[test]
    fn each_attribute_is_four_floats_at_its_own_sixteen_bytes() {
        // `attr` builds the table at compile time; called here it is
        // checked at run time as well.
        for location in 0..11 {
            let a = attr(location);
            assert_eq!(a.location, location);
            assert_eq!(a.offset, location * 16);
            assert_eq!(a.format, VertexFormat::Float32x4);
        }
    }

    #[test]
    fn premultiplying_scales_colour_by_alpha_in_linear_light() {
        let pixels = [200, 100, 50, 255, 9, 9, 9, 0, 200, 100, 50, 128];
        let mut linear = Vec::new();
        premultiply_into(&mut linear, &pixels, false);
        // Opaque kept, clear zeroed, the rest scaled directly.
        assert_eq!(&linear[..8], &[200, 100, 50, 255, 0, 0, 0, 0]);
        assert_eq!(&linear[8..], &[100, 50, 25, 128]);
        let mut encoded = Vec::new();
        premultiply_into(&mut encoded, &pixels, true);
        assert_eq!(&encoded[..8], &linear[..8]);
        // Display-encoded: decoded, scaled, encoded again, which leaves
        // more than a direct scale would.
        let want = |c: u8| {
            let v = renew_math::linear_to_srgb(
                renew_math::srgb_to_linear(f32::from(c) / 255.0) * (128.0 / 255.0),
            );
            (v * 255.0 + 0.5) as u8
        };
        assert_eq!(&encoded[8..], &[want(200), want(100), want(50), 128]);
        assert!(encoded[8] > linear[8]);
    }
}
