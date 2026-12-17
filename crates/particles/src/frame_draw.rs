//! The effects renderer on the rendering crate's general frame path:
//! the same packed records and the same shaders as [`crate::EffectRenderer`],
//! drawn as [`Draw`]s — which is what a scene renderer's extension
//! point takes, so effects can live inside its transparent phase,
//! depth-tested against the scene and shaded into its colour target.
//!
//! Several views per frame are supported: each view's records and view
//! block are appended to the frame's streams, and its draws address
//! them by offset.

#![allow(
    clippy::cast_possible_truncation,
    reason = "record strides are small compile-time constants"
)]

use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendState, BufferWrite, ColorTargetState,
    DepthStencilState, Device, Draw, Format, GraphicsPipeline, GraphicsPipelineDesc, Image,
    ImageDesc, ImageRegion, LayoutEntry, Mesh, Sampler, SamplerInfo, Stages, StepMode, Stream,
    VertexAttr, VertexFormat, VertexLayout, Wrap, builtin, packed_vertex_attributes,
};

use crate::draw::AtlasDesc;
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

/// Views one frame may hold; a view beyond it draws nothing.
const MAX_VIEWS: usize = 16;
/// Room reserved per view block: the block, padded to the coarsest
/// uniform offset alignment a device may ask for.
const VIEW_SLOT: usize = 512;

/// How effects meet the scene's depth on the general frame path.
#[derive(Clone, Copy, Debug)]
pub enum FrameDepth<'a> {
    /// The pass has no depth attachment.
    None,
    /// The pass has a depth attachment of this format; quads and
    /// ribbons test against it without writing, mesh particles write.
    Test(Format),
    /// As [`Self::Test`], and the same depth image is sampled so quads
    /// and ribbons fade out near what is behind them. The pass must
    /// attach the image read-only.
    Soft(Format, &'a Image),
}

struct Layer {
    atlas: BindGroup,
    depth: BindGroup,
    billboards: Stream,
    ribbons: Stream,
}

#[derive(Clone, Copy)]
enum Batch {
    Ribbons {
        layer: usize,
        offset: u32,
        count: u32,
    },
    Meshes {
        mesh: usize,
        offset: u32,
        count: u32,
    },
    Quads {
        layer: usize,
        offset: u32,
        count: u32,
    },
}

/// Draws packed effects through the general frame path.
///
/// Each frame: [`Self::begin_frame`]; then for every view
/// [`Self::begin`], add what should be drawn, [`Self::flush`], and hand
/// that view's draws on with [`Self::for_each_mesh_draw`] (for a
/// depth-writing pass or phase) and [`Self::for_each_draw`] (for the
/// transparent one); finally give the frame every
/// [`Self::for_each_write`].
pub struct EffectDrawer {
    billboard: GraphicsPipeline,
    ribbon: GraphicsPipeline,
    mesh: GraphicsPipeline,
    layers: Vec<Layer>,
    meshes: Vec<(Mesh, Stream)>,
    views: Stream,
    view_group: BindGroup,
    view_offset: u32,
    view_count: usize,
    uniform_alignment: u32,
    batches: Vec<Batch>,
    packer: Packer,
    limits: PackLimits,
    soft: bool,
    dropped: u32,
    /// What a scene-depth bind group is rebuilt from.
    sampled_layout: BindGroupLayout,
    depth_sampler: Sampler,
}

impl core::fmt::Debug for EffectDrawer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EffectDrawer")
            .field("layers", &self.layers.len())
            .field("meshes", &self.meshes.len())
            .field("soft", &self.soft)
            .finish_non_exhaustive()
    }
}

fn build<'a>(
    device: &Device,
    stages: (&'a [u8], &'a [u8]),
    layouts: &'a [VertexLayout<'a>],
    groups: &'a [&'a BindGroupLayout],
    targets: &'a [ColorTargetState],
    depth_state: Option<DepthStencilState>,
) -> Result<GraphicsPipeline, ParticleRenderError> {
    let mut desc = GraphicsPipelineDesc::new(stages.0, stages.1)
        .vertex_layouts(layouts)
        .bind_groups(groups)
        .color_targets(targets);
    if let Some(state) = depth_state {
        desc = desc.depth(state);
    }
    device
        .create_graphics_pipeline(&desc)
        .map_err(ParticleRenderError::Pipeline)
}

fn vec4_attributes(count: usize, first_location: u32) -> Vec<VertexAttr> {
    (0..count)
        .zip(first_location..)
        .zip((0u32..).step_by(16))
        .map(|((_, location), offset)| VertexAttr {
            location,
            format: VertexFormat::Float32x4,
            offset,
        })
        .collect()
}

impl EffectDrawer {
    /// Build pipelines that render into a colour target of `color`,
    /// upload one atlas per layer, and allocate streams for `limits`
    /// (whose layer and mesh counts are taken from `atlases` and
    /// `meshes`). Meshes carry the rendering crate's shared mesh vertex
    /// record.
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
        color: Format,
        depth: FrameDepth<'_>,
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
        let pipeline_error = ParticleRenderError::Pipeline;
        let sampled = device
            .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])
            .map_err(pipeline_error)?;
        let uniform = device
            .create_bind_group_layout(&[LayoutEntry::uniform_dynamic(0, Stages::BOTH)])
            .map_err(pipeline_error)?;
        let targets = [ColorTargetState::blended(color, BlendState::PREMULTIPLIED)];
        let (test_only, test_write) = match depth {
            FrameDepth::None => (None, None),
            FrameDepth::Test(format) | FrameDepth::Soft(format, _) => (
                Some(DepthStencilState::read_only(format)),
                Some(DepthStencilState::new(format)),
            ),
        };
        let quad_attributes = vec4_attributes(BILLBOARD_STRIDE / 16, 0);
        let quad_groups = [&sampled, &sampled, &uniform];
        let billboard = build(
            device,
            (BILLBOARD_VS, BILLBOARD_FS),
            &[VertexLayout {
                stride: BILLBOARD_STRIDE as u32,
                step: StepMode::Instance,
                attributes: &quad_attributes,
            }],
            &quad_groups,
            &targets,
            test_only,
        )?;
        let ribbon_attributes = vec4_attributes(RIBBON_STRIDE / 16, 0);
        let ribbon = build(
            device,
            (RIBBON_VS, RIBBON_FS),
            &[VertexLayout {
                stride: RIBBON_STRIDE as u32,
                step: StepMode::Instance,
                attributes: &ribbon_attributes,
            }],
            &quad_groups,
            &targets,
            test_only,
        )?;
        let (vertex_attributes, vertex_stride) = packed_vertex_attributes(builtin::MESH_LAYOUT, 0);
        let first_instance_location = u32::try_from(vertex_attributes.len()).unwrap_or(u32::MAX);
        let instance_attributes = vec4_attributes(MESH_STRIDE / 16, first_instance_location);
        let mesh = build(
            device,
            (MESH_VS, MESH_FS),
            &[
                VertexLayout {
                    stride: vertex_stride,
                    step: StepMode::Vertex,
                    attributes: &vertex_attributes,
                },
                VertexLayout {
                    stride: MESH_STRIDE as u32,
                    step: StepMode::Instance,
                    attributes: &instance_attributes,
                },
            ],
            &[&uniform],
            &targets,
            test_write,
        )?;

        let nearest = device
            .create_sampler_with(&SamplerInfo::nearest())
            .map_err(pipeline_error)?;
        let smooth = device
            .create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))
            .map_err(pipeline_error)?;
        let stream = |bytes: usize| {
            device
                .create_stream(bytes.max(16))
                .map_err(ParticleRenderError::Buffer)
        };

        let mut layers = Vec::with_capacity(atlases.len());
        for atlas in atlases {
            let format = if atlas.srgb {
                Format::Rgba8Srgb
            } else {
                Format::Rgba8Unorm
            };
            let image = device
                .create_image(&ImageDesc::texture(format, atlas.extent))
                .map_err(ParticleRenderError::Texture)?;
            image
                .write(ImageRegion::level(&image, 0, 0), atlas.rgba8)
                .map_err(ParticleRenderError::Texture)?;
            let filter = if atlas.linear { &smooth } else { &nearest };
            let atlas_group = device
                .create_bind_group(&sampled, &[BindEntry::image(0, &image, filter)])
                .map_err(pipeline_error)?;
            let depth_group = match depth {
                FrameDepth::Soft(_, scene) => device
                    .create_bind_group(&sampled, &[BindEntry::image(0, scene, &nearest)])
                    .map_err(pipeline_error)?,
                _ => device
                    .create_bind_group(&sampled, &[BindEntry::image(0, &image, filter)])
                    .map_err(pipeline_error)?,
            };
            layers.push(Layer {
                atlas: atlas_group,
                depth: depth_group,
                billboards: stream(limits.billboards as usize * BILLBOARD_STRIDE)?,
                ribbons: stream(limits.ribbon_segments as usize * RIBBON_STRIDE)?,
            });
        }
        let mut mesh_slots = Vec::with_capacity(meshes.len());
        for mesh in meshes {
            mesh_slots.push((mesh, stream(limits.mesh_instances as usize * MESH_STRIDE)?));
        }
        let views = stream(MAX_VIEWS * VIEW_SLOT)?;
        let view_group = device
            .create_bind_group(
                &uniform,
                &[BindEntry::uniform(0, views.buffer(), 0, VIEW_BLOCK_BYTES)],
            )
            .map_err(pipeline_error)?;
        Ok(Self {
            billboard,
            ribbon,
            mesh,
            layers,
            meshes: mesh_slots,
            views,
            view_group,
            view_offset: 0,
            view_count: 0,
            uniform_alignment: device.limits().uniform_offset_alignment.max(16),
            batches: Vec::with_capacity(64),
            packer: Packer::new(&limits),
            limits,
            soft: matches!(depth, FrameDepth::Soft(..)),
            dropped: 0,
            sampled_layout: sampled,
            depth_sampler: nearest,
        })
    }

    /// Point soft particles at a (new) scene depth image and turn the
    /// soft fade on — for a host that learns the image after building
    /// the drawer, or whose image is replaced when the target resizes.
    /// The pass must attach that image read-only, or not at all.
    ///
    /// Call it when the image changes, not every frame: it builds one
    /// bind group per layer.
    ///
    /// # Errors
    ///
    /// The bind group could not be created.
    pub fn set_scene_depth(
        &mut self,
        device: &Device,
        scene_depth: &Image,
    ) -> Result<(), ParticleRenderError> {
        for layer in &mut self.layers {
            layer.depth = device
                .create_bind_group(
                    &self.sampled_layout,
                    &[BindEntry::image(0, scene_depth, &self.depth_sampler)],
                )
                .map_err(ParticleRenderError::Pipeline)?;
        }
        self.soft = true;
        Ok(())
    }

    /// Start a frame: forget every view packed last frame.
    pub fn begin_frame(&mut self) {
        for layer in &mut self.layers {
            layer.billboards.clear();
            layer.ribbons.clear();
        }
        for (_, stream) in &mut self.meshes {
            stream.clear();
        }
        self.views.clear();
        self.view_count = 0;
        self.batches.clear();
        self.dropped = 0;
    }

    /// Start packing one view of the frame.
    pub fn begin(&mut self, view: &ViewParams) {
        self.packer.begin(view);
        self.batches.clear();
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

    /// What the current view packed; `dropped` also counts records left
    /// out because the frame's streams were full.
    #[must_use]
    pub fn stats(&self) -> PackStats {
        let mut stats = self.packer.stats();
        stats.dropped += self.dropped;
        stats
    }

    /// Move the current view's packed records into the frame's streams.
    /// After this the view's draws can be read.
    pub fn flush(&mut self) {
        self.batches.clear();
        if self.view_count >= MAX_VIEWS {
            let stats = self.packer.stats();
            self.dropped += stats.particles + stats.ribbon_segments;
            return;
        }
        self.view_count += 1;
        let block = self.packer.view().block(self.soft);
        self.view_offset = self.views.push_aligned(&block, self.uniform_alignment);

        // A stream never grows past what was allocated for it: its
        // buffer is named by draws already handed out for earlier views.
        // The limits are per frame: every view of the frame shares one
        // stream per layer. A batch that does not fit whole is cut to
        // what does, dropping its first records (under distance sorting,
        // the farthest), so a later view keeps what room is left.
        let mut dropped = 0u32;
        let mut append = |stream: &mut Stream, bytes: &[u8], count: u32, limit: usize| {
            if count == 0 {
                return None;
            }
            let stride = bytes.len() / count as usize;
            let room = limit.saturating_sub(stream.len()) / stride.max(1);
            let kept = (count as usize).min(room);
            dropped += count - kept as u32;
            if kept == 0 {
                return None;
            }
            let offset = stream.push(&bytes[(count as usize - kept) * stride..]);
            Some((offset, kept as u32))
        };
        for (index, layer) in self.layers.iter_mut().enumerate() {
            let layer_index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.ribbon_segments(layer_index);
            let limit = self.limits.ribbon_segments as usize * RIBBON_STRIDE;
            if let Some((offset, count)) = append(&mut layer.ribbons, bytes, count, limit) {
                self.batches.push(Batch::Ribbons {
                    layer: index,
                    offset,
                    count,
                });
            }
        }
        for (index, (_, stream)) in self.meshes.iter_mut().enumerate() {
            let mesh_index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.mesh_instances(mesh_index);
            let limit = self.limits.mesh_instances as usize * MESH_STRIDE;
            if let Some((offset, count)) = append(stream, bytes, count, limit) {
                self.batches.push(Batch::Meshes {
                    mesh: index,
                    offset,
                    count,
                });
            }
        }
        for (index, layer) in self.layers.iter_mut().enumerate() {
            let layer_index = u32::try_from(index).unwrap_or(u32::MAX);
            let (bytes, count) = self.packer.billboards(layer_index);
            let limit = self.limits.billboards as usize * BILLBOARD_STRIDE;
            if let Some((offset, count)) = append(&mut layer.billboards, bytes, count, limit) {
                self.batches.push(Batch::Quads {
                    layer: index,
                    offset,
                    count,
                });
            }
        }
        self.dropped += dropped;
    }

    /// The current view's mesh-particle draws: solid things that write
    /// depth, for an opaque pass or phase.
    pub fn for_each_mesh_draw(&self, mut push: impl FnMut(Draw)) {
        for batch in &self.batches {
            if let Batch::Meshes {
                mesh,
                offset,
                count,
            } = *batch
            {
                let (geometry, stream) = &self.meshes[mesh];
                push(
                    Draw::new(&self.mesh)
                        .bind_dynamic(0, &self.view_group, &[self.view_offset])
                        .mesh(geometry)
                        .vertex_stream(1, stream.buffer(), offset)
                        .instances(0, count),
                );
            }
        }
    }

    /// The current view's ribbon and quad draws, in draw order: every
    /// layer's ribbons, then every layer's quads. For a transparent
    /// pass or phase.
    pub fn for_each_draw(&self, mut push: impl FnMut(Draw)) {
        for batch in &self.batches {
            let (pipeline, layer, buffer, offset, count) = match *batch {
                Batch::Ribbons {
                    layer,
                    offset,
                    count,
                } => (
                    &self.ribbon,
                    layer,
                    self.layers[layer].ribbons.buffer(),
                    offset,
                    count,
                ),
                Batch::Quads {
                    layer,
                    offset,
                    count,
                } => (
                    &self.billboard,
                    layer,
                    self.layers[layer].billboards.buffer(),
                    offset,
                    count,
                ),
                Batch::Meshes { .. } => continue,
            };
            let layer = &self.layers[layer];
            push(
                Draw::new(pipeline)
                    .bind(0, &layer.atlas)
                    .bind(1, &layer.depth)
                    .bind_dynamic(2, &self.view_group, &[self.view_offset])
                    .vertex_stream(0, buffer, offset)
                    .vertices(0, 6)
                    .instances(0, count),
            );
        }
    }

    /// Every buffer write this frame's draws read, for the frame's
    /// write list. Call once, after the last view was flushed.
    pub fn for_each_write<'a>(&'a self, mut push: impl FnMut(BufferWrite<'a>)) {
        if !self.views.is_empty() {
            push(self.views.write());
        }
        for layer in &self.layers {
            for stream in [&layer.ribbons, &layer.billboards] {
                if !stream.is_empty() {
                    push(stream.write());
                }
            }
        }
        for (_, stream) in &self.meshes {
            if !stream.is_empty() {
                push(stream.write());
            }
        }
    }
}
