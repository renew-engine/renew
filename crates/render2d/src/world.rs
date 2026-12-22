//! The world path's shared device state: textures (atlases and texture
//! arrays, each with an optional normal map), the blend modes, and the
//! pipelines every sprite scene and tile layer draws with.
//!
//! Everything here speaks the rendering crate's general frame path, so
//! world-path draws share frames with the canvas, post and scene
//! renderers. The painter's-order [`crate::SpriteRenderer`] is untouched
//! and keeps its own pipeline.

use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendComponent, BlendFactor, BlendOp, BlendState,
    ColorTargetState, Device, Extent, Filter, Format, GraphicsPipeline, GraphicsPipelineDesc,
    Image, ImageDesc, ImageKind, ImageRegion, LayoutEntry, Sampler, SamplerInfo, Stages, StepMode,
    VertexAttr, VertexFormat, VertexLayout, Wrap,
};

use crate::Render2dError;

static WORLD_VS: &[u8] = include_bytes!("../shaders/world.vert.spv");
static WORLD_FS: &[u8] = include_bytes!("../shaders/world.frag.spv");
static NORMAL_FS: &[u8] = include_bytes!("../shaders/normal.frag.spv");
static TILE_VS: &[u8] = include_bytes!("../shaders/tile.vert.spv");
static TILE_FS: &[u8] = include_bytes!("../shaders/tile.frag.spv");

/// Bytes of one world-path sprite record: four corners, two UVs, the
/// tint, the four effect lanes and the smear, as `world.vert` declares.
pub(crate) const WORLD_STRIDE: usize = WORLD_STRIDE_BYTES as usize;

/// [`WORLD_STRIDE`] as the rendering crate's layouts take it.
const WORLD_STRIDE_BYTES: u32 = 22 * 4;

/// Push-constant bytes of a sprite draw: the view block.
pub(crate) const VIEW_PUSH_BYTES: u32 = 64;

/// The format of the normal buffer the lighting reads.
pub(crate) const NORMAL_FORMAT: Format = Format::Rgba8Unorm;

const WORLD_ATTRIBUTES: [VertexAttr; 9] = [
    attr(0, VertexFormat::Float32x2, 0),
    attr(1, VertexFormat::Float32x2, 8),
    attr(2, VertexFormat::Float32x2, 16),
    attr(3, VertexFormat::Float32x2, 24),
    attr(4, VertexFormat::Float32x2, 32),
    attr(5, VertexFormat::Float32x2, 40),
    attr(6, VertexFormat::Float32x4, 48),
    attr(7, VertexFormat::Float32x4, 64),
    attr(8, VertexFormat::Float32x2, 80),
];

const TILE_ATTRIBUTES: [VertexAttr; 2] = [
    attr(0, VertexFormat::Sint32x2, 0),
    attr(1, VertexFormat::Uint32, 8),
];

const fn attr(location: u32, format: VertexFormat, offset: u32) -> VertexAttr {
    VertexAttr {
        location,
        format,
        offset,
    }
}

/// How a sprite meets what is already in the target. The source is
/// premultiplied under every mode, as everywhere in this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    /// `src + dst * (1 - src.a)`: covers in proportion to its alpha.
    #[default]
    Alpha,
    /// `src + dst`, colour and alpha: light that adds and covers
    /// nothing (glows, sparks, fire).
    Additive,
    /// `dst * (src + 1 - src.a)`: darkens by the sprite's colour where
    /// it covers and leaves the target alone where it is transparent
    /// (shade, stains, tinted glass). The target's alpha is kept.
    Multiply,
    /// `src + dst * (1 - src)`: brightens without ever passing white
    /// (soft light, mist). Alpha composites as [`BlendMode::Alpha`].
    Screen,
    /// `dst - src`: removes light (darkness decals, negative glows).
    /// The target's alpha is kept.
    Subtract,
}

impl BlendMode {
    /// Every mode, in the order the pipelines are built.
    pub const ALL: [Self; 5] = [
        Self::Alpha,
        Self::Additive,
        Self::Multiply,
        Self::Screen,
        Self::Subtract,
    ];

    /// The mode's position in [`Self::ALL`].
    pub(crate) const fn index(self) -> usize {
        self.code() as usize
    }

    /// The mode as a small code, for batch keys.
    pub(crate) const fn code(self) -> u16 {
        match self {
            Self::Alpha => 0,
            Self::Additive => 1,
            Self::Multiply => 2,
            Self::Screen => 3,
            Self::Subtract => 4,
        }
    }

    /// The rendering crate's blend state for a premultiplied source.
    #[must_use]
    pub const fn state(self) -> BlendState {
        let keep_alpha = BlendComponent::add(BlendFactor::Zero, BlendFactor::One);
        match self {
            Self::Alpha => BlendState::PREMULTIPLIED,
            Self::Additive => BlendState::ADDITIVE,
            Self::Multiply => BlendState {
                color: BlendComponent::add(BlendFactor::DstColor, BlendFactor::OneMinusSrcAlpha),
                alpha: keep_alpha,
            },
            Self::Screen => BlendState {
                color: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcColor),
                alpha: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcAlpha),
            },
            Self::Subtract => BlendState {
                color: BlendComponent {
                    src: BlendFactor::One,
                    dst: BlendFactor::One,
                    op: BlendOp::ReverseSubtract,
                },
                alpha: keep_alpha,
            },
        }
    }
}

/// A texture for the world path: one image or a texture array of
/// `layers` same-sized images, authored sRGB bytes with straight alpha
/// (decoded on sample, premultiplied in the shader, as everywhere in
/// this crate), and optionally a normal map of the same shape.
///
/// A texture array lets sprites on different layers share one draw: a
/// batch breaks where the texture changes, never where only the layer
/// does.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct TextureSource<'a> {
    /// Size of one layer in texels; neither side may be zero.
    pub extent: Extent,
    /// Number of layers; `rgba8` holds them back to back, top row
    /// first in each.
    pub layers: u32,
    /// `extent.width * extent.height * 4 * layers` authored bytes.
    pub rgba8: &'a [u8],
    /// A tangent-space normal map with +Y up (the common convention),
    /// linear bytes, the same size as `rgba8`. Its alpha is ignored.
    pub normal: Option<&'a [u8]>,
    /// How samples between texel centres resolve; nearest by default.
    pub filter: Filter,
    /// What a sample outside the texture reads; clamped by default.
    pub wrap: Wrap,
    /// Build a mip chain so art drawn well below its size does not
    /// alias (a zoomed-out camera). The chain blends authored colour,
    /// so every region then owes a gutter in its own colour, as the
    /// linear filter already asks.
    pub mipmaps: bool,
    /// Spread the colour of visible texels into the fully transparent
    /// ones (their alpha stays zero) before upload, so linear filtering
    /// and mips fade the art to transparent in its own colour instead of
    /// through the black the transparent texels were authored with. On
    /// by default; it changes nothing a nearest, unmipped texture shows,
    /// and is skipped there.
    pub dilate: bool,
}

impl<'a> TextureSource<'a> {
    /// One layer of `extent` texels backed by authored `rgba8`, sampled
    /// nearest and clamped, no normal map, no mips.
    #[must_use]
    pub const fn new(extent: Extent, rgba8: &'a [u8]) -> Self {
        Self {
            extent,
            layers: 1,
            rgba8,
            normal: None,
            filter: Filter::Nearest,
            wrap: Wrap::ClampToEdge,
            mipmaps: false,
            dilate: true,
        }
    }

    /// A texture array of `layers` layers, all in `rgba8`.
    #[must_use]
    pub const fn layers(mut self, layers: u32) -> Self {
        self.layers = layers;
        self
    }

    /// Pair the texture with a tangent-space normal map (+Y up, linear
    /// bytes, same shape) for lit sprites.
    #[must_use]
    pub const fn normal_map(mut self, normal: &'a [u8]) -> Self {
        self.normal = Some(normal);
        self
    }

    /// Resolve samples between texel centres by `filter`.
    #[must_use]
    pub const fn filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    /// Read samples outside the texture by `wrap`.
    #[must_use]
    pub const fn wrap(mut self, wrap: Wrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// Build a mip chain when `on`.
    #[must_use]
    pub const fn mipmaps(mut self, on: bool) -> Self {
        self.mipmaps = on;
        self
    }

    /// Spread colour into transparent texels when `on` (the default).
    #[must_use]
    pub const fn dilate(mut self, on: bool) -> Self {
        self.dilate = on;
        self
    }

    /// The byte count the size asks for, or `None` past `usize`.
    fn expected_bytes(&self) -> Option<usize> {
        (self.extent.width as usize)
            .checked_mul(self.extent.height as usize)?
            .checked_mul(4)?
            .checked_mul(self.layers as usize)
    }

    fn sampler(&self) -> SamplerInfo {
        let mip = if self.mipmaps {
            Filter::Linear
        } else {
            Filter::Nearest
        };
        SamplerInfo::nearest()
            .filters(self.filter, self.filter, mip)
            .wrap(self.wrap)
    }
}

/// A texture registered with a [`Renderer2d`]: a generational handle,
/// so a removed texture's id never names its successor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureId {
    index: u32,
    generation: u32,
}

impl TextureId {
    /// An id for tests that need one without a device.
    #[cfg(test)]
    pub(crate) const fn from_raw_for_tests(index: u32) -> Self {
        Self {
            index,
            generation: 0,
        }
    }
}

/// One registered texture's device state.
pub(crate) struct TextureEntry {
    pub group: BindGroup,
    pub extent: Extent,
    pub layers: u32,
    pub has_normal: bool,
    albedo: Image,
}

/// Refuse an index that would wrap to another texture in a public handle.
fn texture_index(index: usize) -> Result<u32, Render2dError> {
    u32::try_from(index).map_err(|_| Render2dError::TooMany { what: "textures" })
}

struct Slot {
    generation: u32,
    entry: Option<TextureEntry>,
}

/// The world path's shared device state: the registered textures and
/// every pipeline the sprite scenes and tile layers draw with, for
/// targets of one colour format.
///
/// Pipelines are built once at creation, one per blend mode and kind of
/// draw. Textures are added and removed at any time; a removed texture's
/// draws are skipped, never misdrawn. Holds `Rc`s into the device, so
/// it is `!Send` like everything on it.
pub struct Renderer2d {
    format: Format,
    pub(crate) texture_layout: BindGroupLayout,
    pub(crate) light_layout: BindGroupLayout,
    pub(crate) tile_layout: BindGroupLayout,
    pub(crate) sprite_pipelines: [GraphicsPipeline; 5],
    pub(crate) sprite_normal: GraphicsPipeline,
    pub(crate) tile_pipelines: [GraphicsPipeline; 5],
    pub(crate) tile_normal: GraphicsPipeline,
    /// The light set bound when a draw has no lighting: one white texel.
    pub(crate) unlit_group: BindGroup,
    flat_normal: Image,
    textures: Vec<Slot>,
    free: Vec<u32>,
}

impl Renderer2d {
    /// The pipelines for targets of `format`, a one-texel white light
    /// buffer for unlit frames, and an empty texture table.
    ///
    /// # Errors
    ///
    /// Whatever the rendering crate reports building the layouts,
    /// pipelines, sampler or the two one-texel images.
    #[allow(
        clippy::too_many_lines,
        reason = "one table of layouts and pipelines, read top to bottom"
    )]
    pub fn new(device: &Device, format: Format) -> Result<Self, Render2dError> {
        let texture_layout = device.create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::sampled(1, Stages::FRAGMENT),
        ])?;
        let light_layout =
            device.create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?;
        let tile_layout = device.create_bind_group_layout(&[
            LayoutEntry::uniform(0, Stages::VERTEX),
            LayoutEntry::storage(1, Stages::VERTEX),
            LayoutEntry::storage(2, Stages::VERTEX),
        ])?;

        let world_layouts = [VertexLayout {
            stride: WORLD_STRIDE_BYTES,
            step: StepMode::Instance,
            attributes: &WORLD_ATTRIBUTES,
        }];
        let tile_layouts = [VertexLayout {
            stride: 12,
            step: StepMode::Instance,
            attributes: &TILE_ATTRIBUTES,
        }];
        let sprite_sets = [&texture_layout, &light_layout];
        let tile_sets = [&texture_layout, &tile_layout, &light_layout];
        let texture_only = [&texture_layout];
        let tile_normal_sets = [&texture_layout, &tile_layout];

        let build = |vs: &[u8],
                     fs: &[u8],
                     layouts: &[VertexLayout<'_>],
                     sets: &[&BindGroupLayout],
                     push: u32,
                     target: ColorTargetState|
         -> Result<GraphicsPipeline, Render2dError> {
            let targets = [target];
            let mut desc = GraphicsPipelineDesc::new(vs, fs)
                .vertex_layouts(layouts)
                .bind_groups(sets)
                .color_targets(&targets);
            if push > 0 {
                desc = desc.push_constants(push);
            }
            Ok(device.create_graphics_pipeline(&desc)?)
        };

        let mut sprite = Vec::with_capacity(5);
        let mut tile = Vec::with_capacity(5);
        for mode in BlendMode::ALL {
            let target = ColorTargetState::blended(format, mode.state());
            sprite.push(build(
                WORLD_VS,
                WORLD_FS,
                &world_layouts,
                &sprite_sets,
                VIEW_PUSH_BYTES,
                target,
            )?);
            tile.push(build(
                TILE_VS,
                TILE_FS,
                &tile_layouts,
                &tile_sets,
                0,
                target,
            )?);
        }
        let normal_target = ColorTargetState::blended(NORMAL_FORMAT, BlendState::PREMULTIPLIED);
        let sprite_normal = build(
            WORLD_VS,
            NORMAL_FS,
            &world_layouts,
            &texture_only,
            VIEW_PUSH_BYTES,
            normal_target,
        )?;
        let tile_normal = build(
            TILE_VS,
            NORMAL_FS,
            &tile_layouts,
            &tile_normal_sets,
            0,
            normal_target,
        )?;

        let one = Extent {
            width: 1,
            height: 1,
        };
        let white = device.create_image(&ImageDesc::texture(Format::Rgba8Unorm, one))?;
        white.write(ImageRegion::level(&white, 0, 0), &[255, 255, 255, 255])?;
        let flat_normal =
            device.create_image(&ImageDesc::texture(Format::Rgba8Unorm, one).array(1))?;
        // Alpha 0 marks "no normal map" for the normal pass.
        flat_normal.write(ImageRegion::level(&flat_normal, 0, 0), &[128, 128, 255, 0])?;
        let linear = device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        let unlit_group =
            device.create_bind_group(&light_layout, &[BindEntry::image(0, &white, &linear)])?;

        let [s0, s1, s2, s3, s4] = take5(sprite)?;
        let [t0, t1, t2, t3, t4] = take5(tile)?;
        Ok(Self {
            format,
            texture_layout,
            light_layout,
            tile_layout,
            sprite_pipelines: [s0, s1, s2, s3, s4],
            sprite_normal,
            tile_pipelines: [t0, t1, t2, t3, t4],
            tile_normal,
            unlit_group,
            flat_normal,
            textures: Vec::new(),
            free: Vec::new(),
        })
    }

    /// The colour format of the passes this renderer's draws go in.
    #[must_use]
    pub fn format(&self) -> Format {
        self.format
    }

    /// Upload a texture (and its normal map, if any) and register it.
    ///
    /// # Errors
    ///
    /// [`Render2dError::TextureBytes`] when `rgba8` or the normal map is
    /// not exactly `width * height * 4 * layers` bytes, a zero extent or
    /// layer count included; the rendering crate's errors creating or
    /// filling the images otherwise.
    pub fn add_texture(
        &mut self,
        device: &Device,
        source: &TextureSource<'_>,
    ) -> Result<TextureId, Render2dError> {
        let expected = source.expected_bytes().ok_or(Render2dError::TooMany {
            what: "texture bytes",
        })?;
        if expected == 0 || source.rgba8.len() != expected {
            return Err(Render2dError::TextureBytes {
                expected,
                actual: source.rgba8.len(),
            });
        }
        if let Some(normal) = source.normal
            && normal.len() != expected
        {
            return Err(Render2dError::TextureBytes {
                expected,
                actual: normal.len(),
            });
        }
        let mut desc =
            ImageDesc::texture(Format::Rgba8Srgb, source.extent).array(source.layers.max(1));
        if source.mipmaps {
            desc = desc.full_mips();
        }
        let albedo = device.create_image(&desc)?;
        let layer_bytes = expected / source.layers as usize;
        let dilated;
        let colour = if source.dilate && (source.mipmaps || source.filter == Filter::Linear) {
            let mut bytes = source.rgba8.to_vec();
            for layer in bytes.chunks_exact_mut(layer_bytes) {
                dilate(
                    layer,
                    source.extent.width as usize,
                    source.extent.height as usize,
                );
            }
            dilated = bytes;
            &dilated[..]
        } else {
            source.rgba8
        };
        let regions: Vec<(ImageRegion, &[u8])> = colour
            .chunks_exact(layer_bytes)
            .zip(0u32..)
            .map(|(bytes, layer)| (ImageRegion::level(&albedo, 0, layer), bytes))
            .collect();
        albedo.write_many(&regions)?;
        if source.mipmaps {
            albedo.generate_mips()?;
        }
        let normal = match source.normal {
            Some(bytes) => {
                let mut ndesc = ImageDesc::texture(Format::Rgba8Unorm, source.extent)
                    .array(source.layers.max(1));
                if source.mipmaps {
                    ndesc = ndesc.full_mips();
                }
                let image = device.create_image(&ndesc)?;
                // Alpha 255 marks "a normal map is here" for the normal
                // pass, whatever the authored alpha was.
                let mut opaque = bytes.to_vec();
                for texel in opaque.as_chunks_mut::<4>().0 {
                    texel[3] = 255;
                }
                let regions: Vec<(ImageRegion, &[u8])> = opaque
                    .chunks_exact(layer_bytes)
                    .zip(0u32..)
                    .map(|(bytes, layer)| (ImageRegion::level(&image, 0, layer), bytes))
                    .collect();
                image.write_many(&regions)?;
                if source.mipmaps {
                    image.generate_mips()?;
                }
                Some(image)
            }
            None => None,
        };
        let sampler = device.create_sampler_with(&source.sampler())?;
        self.insert(device, albedo, normal.as_ref(), &sampler)
    }

    /// Register an image you already own (a render target drawn as a
    /// sprite: a minimap, a portal, a mirror) with an optional normal
    /// map and the sampler to read both with.
    ///
    /// The images must be texture arrays (`ImageDesc::array`, one layer
    /// is fine), because the world path samples every texture as one;
    /// render into such an image with `Target::subresource(&image, 0,
    /// layer)`. Authored colour images are `Rgba8Srgb`; a render target
    /// in any colour format works, read as the linear colour it holds.
    ///
    /// # Errors
    ///
    /// [`Render2dError::NotAnArray`] for an image that is not an array;
    /// the rendering crate's errors creating the sampler or bind group.
    pub fn register_image(
        &mut self,
        device: &Device,
        albedo: &Image,
        normal: Option<&Image>,
        sampler: &SamplerInfo,
    ) -> Result<TextureId, Render2dError> {
        if albedo.desc().kind != ImageKind::Array
            || normal.is_some_and(|image| image.desc().kind != ImageKind::Array)
        {
            return Err(Render2dError::NotAnArray);
        }
        let sampler = device.create_sampler_with(sampler)?;
        self.insert(device, albedo.clone(), normal, &sampler)
    }

    fn insert(
        &mut self,
        device: &Device,
        albedo: Image,
        normal: Option<&Image>,
        sampler: &Sampler,
    ) -> Result<TextureId, Render2dError> {
        let group = device.create_bind_group(
            &self.texture_layout,
            &[
                BindEntry::image(0, &albedo, sampler),
                BindEntry::image(1, normal.unwrap_or(&self.flat_normal), sampler),
            ],
        )?;
        let entry = TextureEntry {
            group,
            extent: albedo.extent(),
            layers: albedo.layers(),
            has_normal: normal.is_some(),
            albedo,
        };
        if let Some(index) = self.free.pop()
            && let Some(slot) = self.textures.get_mut(index as usize)
        {
            slot.entry = Some(entry);
            return Ok(TextureId {
                index,
                generation: slot.generation,
            });
        }
        let index = texture_index(self.textures.len())?;
        self.textures.push(Slot {
            generation: 0,
            entry: Some(entry),
        });
        Ok(TextureId {
            index,
            generation: 0,
        })
    }

    /// Replace a rectangle `[x, y, width, height]` of one layer of a
    /// texture's colour with authored bytes. Applied at the top of the
    /// next frame recorded on the device, without waiting for frames in
    /// flight, for a texture without mips. A mipmapped texture is written
    /// at once and its whole chain rebuilt from it, which waits for the
    /// device: give a texture that changes every frame no mips. The bytes
    /// are uploaded as given, without the dilation `add_texture` applies.
    ///
    /// # Errors
    ///
    /// [`Render2dError::StaleTexture`] for a removed texture,
    /// [`Render2dError::TextureBytes`] when `rgba8` is not `width *
    /// height * 4` bytes, the rendering crate's errors for a rectangle
    /// outside the texture.
    pub fn update_texture(
        &self,
        id: TextureId,
        layer: u32,
        rect: [u32; 4],
        rgba8: &[u8],
    ) -> Result<(), Render2dError> {
        let entry = self.texture(id).ok_or(Render2dError::StaleTexture)?;
        let [x, y, width, height] = rect;
        let expected = TextureSource::new(Extent { width, height }, rgba8)
            .expected_bytes()
            .ok_or(Render2dError::TooMany {
                what: "texture bytes",
            })?;
        if rgba8.len() != expected {
            return Err(Render2dError::TextureBytes {
                expected,
                actual: rgba8.len(),
            });
        }
        let region = ImageRegion::rect(0, layer, x, y, width, height);
        if entry.albedo.mip_levels() > 1 {
            // The mips are blitted from level 0, so level 0 must hold the
            // new texels first: a synchronous write, then the chain.
            entry.albedo.write(region, rgba8)?;
            entry.albedo.generate_mips()?;
        } else {
            entry.albedo.write_deferred(region, rgba8)?;
        }
        Ok(())
    }

    /// Forget a texture. Its id goes stale: draws naming it are skipped
    /// and counted, and a later texture never reuses the id.
    pub fn remove_texture(&mut self, id: TextureId) {
        if let Some(slot) = self.textures.get_mut(id.index as usize)
            && slot.generation == id.generation
            && slot.entry.is_some()
        {
            slot.entry = None;
            slot.generation = slot.generation.wrapping_add(1);
            self.free.push(id.index);
        }
    }

    /// The size of one layer of a texture, or `None` once removed.
    #[must_use]
    pub fn texture_extent(&self, id: TextureId) -> Option<Extent> {
        self.texture(id).map(|entry| entry.extent)
    }

    /// The number of layers of a texture, or `None` once removed.
    #[must_use]
    pub fn texture_layers(&self, id: TextureId) -> Option<u32> {
        self.texture(id).map(|entry| entry.layers)
    }

    /// Whether a texture carries a normal map; `None` once removed.
    #[must_use]
    pub fn has_normal_map(&self, id: TextureId) -> Option<bool> {
        self.texture(id).map(|entry| entry.has_normal)
    }

    /// The entry behind a live id.
    pub(crate) fn texture(&self, id: TextureId) -> Option<&TextureEntry> {
        let slot = self.textures.get(id.index as usize)?;
        if slot.generation == id.generation {
            slot.entry.as_ref()
        } else {
            None
        }
    }
}

impl core::fmt::Debug for Renderer2d {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Renderer2d")
            .field("format", &self.format)
            .field(
                "textures",
                &self.textures.iter().filter(|s| s.entry.is_some()).count(),
            )
            .finish_non_exhaustive()
    }
}

/// Give every fully transparent texel of one `width x height` RGBA8
/// layer the colour of the nearest visible texel (breadth first over
/// the eight neighbours), keeping its alpha at zero. A layer with no
/// visible texel is left alone.
fn dilate(rgba: &mut [u8], width: usize, height: usize) {
    let count = width * height;
    let mut filled: Vec<bool> = rgba.as_chunks::<4>().0.iter().map(|t| t[3] > 0).collect();
    let mut queue: std::collections::VecDeque<usize> = (0..count).filter(|&i| filled[i]).collect();
    while let Some(at) = queue.pop_front() {
        let (x, y) = (at % width, at / width);
        for dy in [-1isize, 0, 1] {
            for dx in [-1isize, 0, 1] {
                let (Some(nx), Some(ny)) = (x.checked_add_signed(dx), y.checked_add_signed(dy))
                else {
                    continue;
                };
                if nx >= width || ny >= height {
                    continue;
                }
                let next = ny * width + nx;
                if filled[next] {
                    continue;
                }
                filled[next] = true;
                let (from, to) = (at * 4, next * 4);
                let colour = [rgba[from], rgba[from + 1], rgba[from + 2]];
                rgba[to..to + 3].copy_from_slice(&colour);
                queue.push_back(next);
            }
        }
    }
}

/// The five pipelines out of the vector that collected them.
fn take5(pipelines: Vec<GraphicsPipeline>) -> Result<[GraphicsPipeline; 5], Render2dError> {
    pipelines
        .try_into()
        .map_err(|_| Render2dError::TooMany { what: "pipelines" })
}

/// The bytes of `values`, native-endian, for push constants and records.
pub(crate) fn f32_bytes<const N: usize, const B: usize>(values: [f32; N]) -> [u8; B] {
    debug_assert_eq!(N * 4, B);
    let mut bytes = [0u8; B];
    for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        slot.copy_from_slice(&value.to_ne_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_layout_covers_the_stride() {
        let field = attr(1, VertexFormat::Float32x2, 8);
        assert_eq!(
            (field.location, field.offset + field.format.byte_len()),
            (1, 16)
        );
        assert!(matches!(
            take5(Vec::new()),
            Err(Render2dError::TooMany { what: "pipelines" })
        ));
        let end = WORLD_ATTRIBUTES
            .iter()
            .map(|a| a.offset + a.format.byte_len())
            .max()
            .unwrap();
        assert_eq!(end as usize, WORLD_STRIDE);
        let tile_end = TILE_ATTRIBUTES
            .iter()
            .map(|a| a.offset + a.format.byte_len())
            .max()
            .unwrap();
        assert_eq!(tile_end, 12);
    }

    #[test]
    fn every_blend_mode_has_its_own_index() {
        for (i, mode) in BlendMode::ALL.iter().enumerate() {
            assert_eq!(mode.index(), i);
        }
        assert_eq!(BlendMode::Alpha.state(), BlendState::PREMULTIPLIED);
        assert_eq!(BlendMode::Additive.state(), BlendState::ADDITIVE);
    }

    #[test]
    fn dilation_spreads_colour_and_keeps_alpha() {
        // Row of four: red visible, then three transparent black.
        let mut row = [255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        dilate(&mut row, 4, 1);
        assert_eq!(
            row,
            [255, 0, 0, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0]
        );
        let mut empty = [9u8; 8];
        empty[3] = 0;
        empty[7] = 0;
        dilate(&mut empty, 2, 1);
        assert_eq!(empty, [9, 9, 9, 0, 9, 9, 9, 0]);
    }

    #[test]
    fn texture_indices_cannot_alias_zero() {
        assert_eq!(texture_index(u32::MAX as usize).unwrap(), u32::MAX);
        #[cfg(target_pointer_width = "64")]
        assert!(matches!(
            texture_index(u32::MAX as usize + 1),
            Err(Render2dError::TooMany { what: "textures" })
        ));
    }

    #[test]
    fn texture_sources_name_their_bytes() {
        let extent = Extent {
            width: 2,
            height: 3,
        };
        let bytes = [0u8; 48];
        let source = TextureSource::new(extent, &bytes).layers(2);
        assert_eq!(source.expected_bytes(), Some(48));
        let huge = TextureSource::new(
            Extent {
                width: u32::MAX,
                height: u32::MAX,
            },
            &bytes,
        )
        .layers(u32::MAX);
        assert_eq!(huge.expected_bytes(), None);
        let info = source.filter(Filter::Linear).mipmaps(true).sampler();
        assert_eq!(info.min, Filter::Linear);
        assert_eq!(info.mip, Filter::Linear);
    }
}
