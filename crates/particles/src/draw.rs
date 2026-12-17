//! The effects renderer: pipelines over the rendering crate that draw
//! what a [`Packer`] packed — particle quads in every orientation and
//! ribbons — with flipbooks, sun and ambient shading, soft particles
//! against scene depth, and alpha, additive and premultiplied blending
//! through one premultiplied pipeline.
//!
//! It produces plain [`Item`]s for a pass the caller composes, after
//! the opaque world: a scene renderer's transparent phase takes them
//! as they are.

use renew_rhi::{
    Binding, BindingDesc, BindingSource, Blend, Buffer, BufferUsage, DepthState, Device, Extent,
    Filter, FrameData, Item, Mesh, MeshShaders, PipelineDesc, RenderImage, RenderPipeline,
    SamplerDesc, Shaders, TargetFormat, TextureDesc, VertexAttribute, builtin,
};

use crate::effect::{EffectInstance, EffectPlayer};
use crate::emitter::EmitterInstance;
use crate::pack::{
    BILLBOARD_STRIDE, MESH_STRIDE, PackLimits, PackStats, Packer, RIBBON_STRIDE, VIEW_BLOCK_BYTES,
    ViewParams,
};
use crate::render::ParticleRenderError;
use crate::ribbon::{Ribbon, RibbonPool};

static BILLBOARD_VS: &[u8] = include_bytes!("../shaders/fx_billboard.vert.spv");
static BILLBOARD_FS: &[u8] = include_bytes!("../shaders/fx_billboard.frag.spv");
static RIBBON_VS: &[u8] = include_bytes!("../shaders/fx_ribbon.vert.spv");
static RIBBON_FS: &[u8] = include_bytes!("../shaders/fx_ribbon.frag.spv");
static MESH_VS: &[u8] = include_bytes!("../shaders/fx_mesh.vert.spv");
static MESH_FS: &[u8] = include_bytes!("../shaders/fx_mesh.frag.spv");

const BILLBOARD_LAYOUT: &[VertexAttribute] = &[VertexAttribute::Vec4; BILLBOARD_STRIDE / 16];
const RIBBON_LAYOUT: &[VertexAttribute] = &[VertexAttribute::Vec4; RIBBON_STRIDE / 16];
const MESH_INSTANCE_LAYOUT: &[VertexAttribute] = &[VertexAttribute::Vec4; MESH_STRIDE / 16];
/// The view block's size as the pipeline declares it.
const VIEW_BLOCK: u32 = 208;
const _: () = assert!(VIEW_BLOCK as usize == VIEW_BLOCK_BYTES);

/// One texture layer's pixels.
#[derive(Clone, Copy, Debug)]
pub struct AtlasDesc<'a> {
    /// The atlas size in pixels.
    pub extent: Extent,
    /// RGBA8, row-major from the top-left, **straight alpha**,
    /// `extent.width * extent.height * 4` bytes. Colour should bleed
    /// past the edge of its coverage, as filtering reads it there.
    pub rgba8: &'a [u8],
    /// Whether the colour channels are display-encoded (an authored
    /// picture) rather than linear values (a coverage mask).
    pub srgb: bool,
    /// Smooth filtering rather than nearest-texel.
    pub linear: bool,
}

impl<'a> AtlasDesc<'a> {
    /// A linear-valued, smoothly filtered atlas — what a white
    /// coverage atlas such as [`crate::library::atlas`] is.
    #[must_use]
    pub fn new(extent: Extent, rgba8: &'a [u8]) -> Self {
        Self {
            extent,
            rgba8,
            srgb: false,
            linear: true,
        }
    }
}

/// How effects meet the scene's depth.
#[derive(Clone, Copy, Debug)]
pub enum SceneDepth<'a> {
    /// No depth at all: effects draw over everything, for passes
    /// without a depth attachment.
    None,
    /// Test against the pass's depth attachment without writing it.
    /// Hard edges where particles meet geometry.
    Test,
    /// Sample this depth image — rendered earlier in the frame — test
    /// against it in the shader, and fade particles out as they near
    /// what is behind them. For passes **without** a depth attachment.
    Soft(&'a RenderImage),
}

struct Layer {
    atlas: Binding,
    /// The scene depth, or the atlas again where depth is not sampled:
    /// the pipeline declares the slot either way.
    depth: Binding,
    billboards: Buffer,
    ribbons: Buffer,
}

/// Draws packed effects.
///
/// Owns its pipelines, its texture layers, the per-frame buffers the
/// packed records ride in, and the [`Packer`] that fills them. One
/// renderer serves one target. Each frame: [`Self::begin`], add what
/// should be drawn, then hand [`Self::for_each_item`]'s items to a
/// pass.
pub struct EffectRenderer {
    billboard: RenderPipeline,
    ribbon: RenderPipeline,
    mesh: RenderPipeline,
    layers: Vec<Layer>,
    meshes: Vec<(Mesh, Buffer)>,
    view_binding: Binding,
    view_block: [u8; VIEW_BLOCK_BYTES],
    packer: Packer,
    soft: bool,
}

impl core::fmt::Debug for EffectRenderer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EffectRenderer")
            .field("layers", &self.layers.len())
            .field("soft", &self.soft)
            .finish_non_exhaustive()
    }
}

impl EffectRenderer {
    /// Build the pipelines for a target of `format`, upload one atlas
    /// per layer, and allocate buffers for `limits` (whose layer and
    /// mesh counts are taken from `atlases` and `meshes`).
    ///
    /// `meshes` are what mesh particles draw, named by index. Each must
    /// carry the rendering crate's shared mesh vertex record
    /// (`renew_rhi::builtin::MESH_LAYOUT`). Mesh particles write depth
    /// under [`SceneDepth::Test`]; without the pass's depth their own
    /// faces are not sorted against each other.
    ///
    /// # Errors
    ///
    /// Each creation failure carries the variant naming what refused.
    #[allow(
        clippy::too_many_lines,
        reason = "one creation sequence, in the order the device needs it"
    )]
    pub fn new(
        device: &Device,
        format: TargetFormat,
        depth: SceneDepth<'_>,
        limits: &PackLimits,
        atlases: &[AtlasDesc<'_>],
        meshes: Vec<Mesh>,
    ) -> Result<Self, ParticleRenderError> {
        let limits = PackLimits {
            layers: u32::try_from(atlases.len()).unwrap_or(u32::MAX),
            meshes: u32::try_from(meshes.len()).unwrap_or(u32::MAX),
            ..*limits
        }
        .bounded();
        let pipeline = |shaders: Shaders<'static>, layout: &'static [VertexAttribute]| {
            let mut desc = PipelineDesc::new(shaders, format)
                .instance_input(layout)
                .blend(Blend::PremultipliedAlpha)
                .sampled_bindings(2)
                .uniform_block(VIEW_BLOCK);
            if matches!(depth, SceneDepth::Test) {
                desc = desc.depth_state(DepthState::test_only());
            }
            device
                .create_pipeline(&desc)
                .map_err(ParticleRenderError::Pipeline)
        };
        let billboard = pipeline(
            Shaders::new(BILLBOARD_VS, BILLBOARD_FS, 6),
            BILLBOARD_LAYOUT,
        )?;
        let ribbon = pipeline(Shaders::new(RIBBON_VS, RIBBON_FS, 6), RIBBON_LAYOUT)?;
        let mesh = {
            let mut desc = PipelineDesc::mesh(
                MeshShaders::new(MESH_VS, MESH_FS),
                format,
                builtin::MESH_LAYOUT,
            )
            .instance_input(MESH_INSTANCE_LAYOUT)
            .blend(Blend::PremultipliedAlpha)
            .uniform_block(VIEW_BLOCK);
            if matches!(depth, SceneDepth::Test) {
                desc = desc.depth_state(DepthState::read_write());
            }
            device
                .create_pipeline(&desc)
                .map_err(ParticleRenderError::Pipeline)?
        };

        let nearest = device
            .create_sampler(&SamplerDesc::atlas())
            .map_err(ParticleRenderError::Pipeline)?;
        let mut smooth_desc = SamplerDesc::atlas();
        smooth_desc.filter = Filter::Linear;
        let smooth = device
            .create_sampler(&smooth_desc)
            .map_err(ParticleRenderError::Pipeline)?;

        let mut layers = Vec::with_capacity(atlases.len());
        for atlas in atlases {
            let texture_desc = if atlas.srgb {
                TextureDesc::colour(atlas.extent, atlas.rgba8)
            } else {
                TextureDesc::new(atlas.extent, atlas.rgba8)
            };
            let texture = device
                .create_texture(&texture_desc)
                .map_err(ParticleRenderError::Texture)?;
            let sampler = if atlas.linear { &smooth } else { &nearest };
            let bind = |source: BindingSource<'_>, sampler| {
                device
                    .create_binding(&BindingDesc::new(source, sampler))
                    .map_err(ParticleRenderError::Pipeline)
            };
            let atlas_binding = bind(BindingSource::Texture(&texture), sampler)?;
            let depth_binding = match depth {
                SceneDepth::Soft(image) => bind(BindingSource::Image(image), &nearest)?,
                _ => bind(BindingSource::Texture(&texture), sampler)?,
            };
            let buffer = |bytes: usize| {
                device
                    .create_buffer(bytes.max(16), BufferUsage::PerFrame)
                    .map_err(ParticleRenderError::Buffer)
            };
            layers.push(Layer {
                atlas: atlas_binding,
                depth: depth_binding,
                billboards: buffer(limits.billboards as usize * BILLBOARD_STRIDE)?,
                ribbons: buffer(limits.ribbon_segments as usize * RIBBON_STRIDE)?,
            });
        }

        let mut mesh_slots = Vec::with_capacity(meshes.len());
        for mesh in meshes {
            let buffer = device
                .create_buffer(
                    (limits.mesh_instances as usize * MESH_STRIDE).max(16),
                    BufferUsage::PerFrame,
                )
                .map_err(ParticleRenderError::Buffer)?;
            mesh_slots.push((mesh, buffer));
        }

        let view_buffer = device
            .create_buffer(VIEW_BLOCK_BYTES, BufferUsage::PerFrame)
            .map_err(ParticleRenderError::Buffer)?;
        let view_binding = device
            .create_binding(&BindingDesc::uniform(&view_buffer))
            .map_err(ParticleRenderError::Pipeline)?;
        let packer = Packer::new(&limits);
        let soft = matches!(depth, SceneDepth::Soft(_));
        Ok(Self {
            billboard,
            ribbon,
            mesh,
            layers,
            meshes: mesh_slots,
            view_binding,
            view_block: packer.view().block(soft),
            packer,
            soft,
        })
    }

    /// Start a frame seen through `view`, forgetting the last one.
    pub fn begin(&mut self, view: &ViewParams) {
        self.packer.begin(view);
        self.view_block = view.block(self.soft);
    }

    /// Pack every live instance of a player.
    pub fn add_player(&mut self, player: &EffectPlayer) {
        self.packer.add_player(player);
    }

    /// Pack an effect instance.
    pub fn add_instance(&mut self, instance: &EffectInstance) {
        self.packer.add_instance(instance);
    }

    /// Pack one emitter.
    pub fn add_emitter(&mut self, emitter: &EmitterInstance) {
        self.packer.add_emitter(emitter);
    }

    /// Pack a standalone ribbon.
    pub fn add_ribbon(&mut self, ribbon: &Ribbon) {
        self.packer.add_ribbon(ribbon);
    }

    /// Pack every ribbon of a pool.
    pub fn add_ribbon_pool(&mut self, pool: &RibbonPool) {
        self.packer.add_ribbon_pool(pool);
    }

    /// What this frame packed and what it had to leave out.
    #[must_use]
    pub fn stats(&self) -> PackStats {
        self.packer.stats()
    }

    /// Hand each of this frame's draws to `push`, in draw order: every
    /// layer's ribbons (ground marks and trails), then mesh particles,
    /// then every layer's quads. Batches with nothing packed contribute
    /// nothing.
    pub fn for_each_item<'a>(&'a self, mut push: impl FnMut(Item<'a>)) {
        for (index, layer) in self.layers.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.ribbon_segments(index);
            if count > 0 {
                push(
                    Item::new(&self.ribbon)
                        .frame_data(FrameData::new(&layer.ribbons, bytes, count))
                        .bindings(&[&layer.atlas, &layer.depth, &self.view_binding])
                        .uniform_data(&self.view_block),
                );
            }
        }
        for (index, (mesh, buffer)) in self.meshes.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.mesh_instances(index);
            if count > 0 {
                push(
                    Item::new(&self.mesh)
                        .mesh(mesh)
                        .frame_data(FrameData::new(buffer, bytes, count))
                        .bindings(&[&self.view_binding])
                        .uniform_data(&self.view_block),
                );
            }
        }
        for (index, layer) in self.layers.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.billboards(index);
            if count > 0 {
                push(
                    Item::new(&self.billboard)
                        .frame_data(FrameData::new(&layer.billboards, bytes, count))
                        .bindings(&[&layer.atlas, &layer.depth, &self.view_binding])
                        .uniform_data(&self.view_block),
                );
            }
        }
    }
}
